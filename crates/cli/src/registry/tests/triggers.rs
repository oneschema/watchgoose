// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::trigger_spec;
use std::sync::Barrier;

#[test]
fn two_clients_can_define_the_same_trigger() {
    let dir = tempfile::tempdir().expect("directory created");
    let registry = registry_with_config(UserConfig::default());
    let root = block(registry.resolve(dir.path(), IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let name = TriggerName::new("t").expect("the name is short");
    for _ in 0..200 {
        let begin = Barrier::new(2);
        let define = || {
            let spec = trigger_spec(&root, "t", "true");
            begin.wait();
            block(registry.set_trigger(&root, spec)).expect("it can start")
        };
        let dispositions = thread::scope(|scope| {
            let clients = [scope.spawn(define), scope.spawn(define)];
            clients.map(|client| client.join().expect("no panic"))
        });
        assert!(dispositions.contains(&Disposition::Created), "{dispositions:?}");
        assert!(dispositions.contains(&Disposition::AlreadyDefined), "{dispositions:?}");
        assert_eq!(block(registry.remove_trigger(&root, &name)), Ok(true));
    }
    block(registry.shut_down());
}

#[test]
fn triggers_that_have_stopped_are_forgotten() {
    let dir = tempfile::tempdir().expect("directory created");
    let registry = registry_with_config(UserConfig::default());
    for name in ["a", "b", "c"] {
        let path = dir.path().join(name);
        fs::create_dir(&path).expect("directory created");
        let root = block(registry.resolve(&path, IfNotWatched::Watch));
        let root = root.expect("the root can be watched");
        let spec = trigger_spec(&root, "t", "true");
        block(registry.set_trigger(&root, spec)).expect("the trigger starts");
        assert_eq!(block(registry.end_watch(&root, "the test ends it")), Ok(true));
        while block(registry.inspect(|actor| actor.running_jobs())) > 0 {
            thread::yield_now();
        }
    }
}
