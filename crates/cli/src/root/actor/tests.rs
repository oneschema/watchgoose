// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::{
    TestRoot, block, wait_until, watched_paths, write_unnoticed,
};
use std::slice;

const FAILED: SyncError = SyncError::TimedOut(Duration::from_secs(1));

// --- Looking for changes ---

#[test]
fn a_failure_is_followed_by_another_sync() {
    let test = TestRoot::new();
    let root = &test.root;
    {
        let mut hooks = root.hooks();
        hooks.requested_modes.clear();
        hooks.next_failure = Some(FAILED);
    }
    block(root.inspect(|actor| actor.look = Look::SyncAt(Instant::now())));
    wait_until("the root syncs again", || root.hooks().requested_modes.len() == 2);
    let modes = mem::take(&mut root.hooks().requested_modes);
    assert_eq!(modes, [SyncMode::Events, SyncMode::Events]);
}

#[test]
fn nobody_reads_the_tree_again_for_a_root_without_listeners() {
    let test = TestRoot::new();
    let root = &test.root;
    let is_lossy = || root.view_for_test().events_lost_since().is_some();
    write_unnoticed(&test.root);
    let lost = root.view_for_test().clock();
    block(root.inspect(RootActor::start_wait));
    wait_until("the loss is announced", || {
        block(root.inspect(move |actor| actor.announced >= lost))
    });
    assert!(is_lossy());
    let view = root.view_for_test();
    let unlogged = block(root.inspect(move |actor| actor.losses.note(&view)));
    assert_eq!(unlogged, Vec::<String>::new(), "the loss is in the log");
}

// --- Idle roots ---

pub(in crate::root) fn finish_jobs(root: &Arc<Root>) {
    wait_until("the jobs end", || !block(root.inspect(|actor| actor.is_busy())));
}

#[test]
fn a_root_that_keeps_failing_can_be_idle() {
    let test = TestRoot::new();
    let root = &test.root;
    let now = Instant::now();
    let age = root.idle_reap_age().expect("there is a default");
    block(root.inspect(move |actor| {
        actor.handle_failure(now, &FAILED);
        actor.ask_if_idle(now);
    }));
    finish_jobs(root);
    assert_eq!(watched_paths(&test.registry), slice::from_ref(&root.path()));
    block(root.inspect(move |actor| {
        actor.handle_failure(now + age, &FAILED);
        actor.ask_if_idle(now + age);
    }));
    block(root.closed());
    assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
}
