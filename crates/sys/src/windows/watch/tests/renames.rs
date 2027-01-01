// SPDX-License-Identifier: MPL-2.0

use super::support::*;

#[test]
fn a_listing_has_the_id_of_the_file_that_replaced_another() {
    let (_dir, root) = temp_root();
    let (target, spare) = (root.join("x"), root.join("spare"));
    fs::write(&target, "x").expect("the file is written");
    let (mut sys, _late) = native(&root);
    sys.open_handles().expect("the root opens");
    let name = Name::new(b"x").expect("the name is valid");
    for is_held in [false, true] {
        for round in 0..100 {
            let replaced = id_at(&mut sys, "x");
            fs::write(&spare, "yy").expect("the file is written");
            let new = id_at(&mut sys, "spare");
            assert_ne!(new, replaced);
            let held = is_held.then(|| open_for_attributes(&target));
            fs::rename(&spare, &target).expect("the file is renamed");
            let (_, entries) = sys.list(&RelPath::root()).expect("the root is listed");
            drop(held);
            let listed = entries.iter().find(|entry| entry.name == name);
            let listed = listed.expect("the name is listed").id;
            assert_eq!(listed, Some(new), "round {round}, a handle is open: {is_held}");
        }
    }
    sys.close_handles();
}

#[derive(Clone, Copy, Debug)]
enum ChildChange {
    RenameOver,
    RenameOverSpelling,
    Create,
    Write,
    Delete,
    RenameOut,
    SetReadOnly,
    HardLink,
}

impl ChildChange {
    const ALL: [Self; 8] = [
        Self::RenameOver,
        Self::RenameOverSpelling,
        Self::HardLink,
        Self::Create,
        Self::Write,
        Self::Delete,
        Self::RenameOut,
        Self::SetReadOnly,
    ];

    fn apply(self, dir: &Path, spare: &Path) -> io::Result<()> {
        let (c, new) = (dir.join("c"), dir.join("n"));
        match self {
            Self::RenameOver => fs::rename(spare, c),
            Self::RenameOverSpelling => fs::rename(spare, dir.join("C")),
            Self::HardLink => fs::hard_link(spare, new),
            Self::Create => fs::write(new, "yy"),
            Self::Write => fs::write(c, "yy"),
            Self::Delete => fs::remove_file(c),
            Self::RenameOut => fs::rename(c, spare),
            Self::SetReadOnly => {
                let mut permissions = fs::metadata(&c)?.permissions();
                permissions.set_readonly(true);
                fs::set_permissions(c, permissions)
            }
        }
    }
}

// <llm-prose>
// Events alone can't catch a change overtaken by a rename, so this test requires a
// readable change journal.
// </llm-prose>
#[test]
fn a_change_that_a_rename_overtakes_is_in_the_view_after_the_next_sync() {
    let scale = std::env::var("WATCHGOOSE_TEST_SCALE")
        .map_or(1, |scale| scale.parse().expect("WATCHGOOSE_TEST_SCALE is a number"));
    let rounds = 50_u64 * scale;
    let (_dir, root) = temp_root();
    if skips_other_volumes(&root) {
        return;
    }
    let mut watcher = Watcher::new(&root);
    watcher.settle();
    watcher.expect_journal();
    let mut random = Random::new();
    let mut number = 0_u64;
    for change in ChildChange::ALL {
        // <llm-prose>
        // The other thread can hold a file open and make Windows refuse the directory
        // rename, so we count only rounds where both succeed.
        // </llm-prose>
        let mut compared = 0;
        while compared < rounds {
            number += 1;
            let is_made_again = number.is_multiple_of(2);
            let moves_down = number % 4 < 2;
            let old_name = format!("e{number}");
            let new_name =
                if moves_down { format!("g{number}/f") } else { format!("f{number}") };
            let [old, new, above, spare] =
                [&old_name, &new_name, &format!("g{number}"), "spare"]
                    .map(|name| root.join(name));
            fs::create_dir(&old).expect("the directory is made");
            fs::create_dir(&above).expect("the directory is made");
            fs::write(old.join("c"), "x").expect("the file is written");
            fs::write(&spare, "yy").expect("the file is written");
            watcher.settle();

            let seed = random.next();
            let (change_after, rename_after) = (seed % 2000, (seed >> 32) % 2000);
            let gate = Gate::new(2);
            let both_worked = thread::scope(|scope| {
                let changing = scope.spawn(|| {
                    gate.wait();
                    spin(change_after);
                    change.apply(&old, &spare)
                });
                gate.wait();
                spin(rename_after);
                let moved = fs::rename(&old, &new);
                if is_made_again && moved.is_ok() {
                    fs::create_dir(&old).expect("the directory is made again");
                }
                // <llm-prose>
                // Syncing before `changing` finishes lets gander read the moved directory
                // before the other thread's change lands there.
                // </llm-prose>
                watcher.sync(SyncMode::Events);
                changing.join().expect("no panic").and(moved)
            });
            watcher.sync(SyncMode::Events);
            if both_worked.is_ok() {
                compared += 1;
                let below = |view: BTreeMap<String, Option<Stat>>| {
                    let dirs = [format!("{old_name}/"), format!("{new_name}/")];
                    let is_below = |path: &String| {
                        dirs.iter().any(|dir| path.starts_with(dir.as_str()))
                    };
                    view.into_iter()
                        .filter(|(path, _)| is_below(path))
                        .collect::<BTreeMap<_, _>>()
                };
                assert_eq!(
                    below(watcher.view()),
                    below(view_from_scratch(&root)),
                    "{change:?}, round {number}: {:?}",
                    watcher.log
                );
            }
            for dir in [&old, &new, &above] {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
    watcher.expect_journal();
}
