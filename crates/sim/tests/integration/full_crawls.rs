// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{NANOSECOND, rel},
    platforms::{inotify::inotify, macos::macos, ports::ports},
};
use watchgoose_core::{
    directory_fds::DirectoryFds,
    engine::{Engine, SyncMode},
    full_crawls::FullCrawls,
    platform::Platform,
    store::{HiddenPaths, Store, Visibility},
};
use watchgoose_sim::{
    fs::{CaseRule, Op},
    world::{SharedWorld, World},
};

fn check<P: Platform>(platform: fn(SharedWorld) -> P, visibility: Visibility) {
    let world = World::new(CaseRule::Sensitive, NANOSECOND);
    // <llm-prose>
    // `SimFs::has_remote_dirs` makes the first created directory remote.
    // </llm-prose>
    world.borrow_mut().fs.has_remote_dirs = true;
    let made = [
        Op::Mkdir("root/remote".into()),
        Op::Create("root/remote/file".into()),
        Op::Mkdir("root/z".into()),
    ];
    world.borrow_mut().apply_all(&made);
    let hidden =
        HiddenPaths::new(
            move |path| {
                if path.is_root() { Visibility::Reported } else { visibility }
            },
        );
    let mut store = Store::with_hidden(Some(hidden));
    let mut engine = Engine::new(platform(world.clone()));
    engine.set_full_crawls(FullCrawls::Refuse);
    engine.sync(SyncMode::Normal, &mut store).expect("the root is there");
    let is_opened = visibility == Visibility::Reported;
    assert_eq!(engine.refused_dir(), is_opened.then(|| rel("remote")).as_ref());
    let world = world.borrow();
    assert_eq!(world.looks.listings, 1, "only the root was listed");
    if is_opened {
        // <llm-prose>
        // An error from a later call would hide the refusal.
        // </llm-prose>
        assert_eq!(world.log().lines().last(), Some("  fstatfs"), "{}", world.log());
    }
    assert_eq!(store.get(&rel("remote/file")), None);
}

#[test]
fn a_refused_directory_is_never_listed() {
    for visibility in [Visibility::Reported, Visibility::ContentsHidden] {
        check(inotify, visibility);
        check(ports, visibility);
        check(|world| macos(world, DirectoryFds::at_most(10)), visibility);
    }
}
