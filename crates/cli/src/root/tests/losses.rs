// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::MovedAway;

#[test]
fn answers_have_a_warning_until_a_sync_works() {
    let test = TestRoot::new();
    let root = &test.root;
    let warning = |root: &Root| root.warning(&root.view_for_test(), &[]);
    for mode in [SyncMode::Events, SyncMode::Crawl] {
        let away = MovedAway::new(root);
        let expected = warning(root).expect("there is a warning");
        assert!(expected.contains("No such file or directory"), "{expected}");
        block(root.update(SyncMode::None, None)).expect("the root has been read");
        assert_eq!(warning(root), Some(expected));
        drop(away);
        block(root.update(mode, None)).expect("the root can be read");
        assert_eq!(warning(root), None, "{mode:?}");
    }
}

#[test]
fn a_success_from_before_a_failure_doesnt_end_it() {
    let test = TestRoot::new();
    let root = &test.root;
    let mode = SyncMode::Events;
    let view = block(root.sync_library(mode, None)).expect("the root can be read");
    let _away = MovedAway::new(root);
    let late = |reply| Message::Synced { mode, view, reply };
    block(root.ask(late)).expect("the root is watched");
    assert!(root.warning(&root.view_for_test(), &[]).is_some());
}
