// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{runtime, set_of, test_dir},
    mirror::changed_paths,
};
use gander::{Changes, LocalGander};
use std::fs;

#[test]
fn queries_go_quiet_after_a_change() {
    let dir = test_dir();
    fs::create_dir(dir.path().join("src")).expect("directory created");
    fs::write(dir.path().join("src/main.rs"), "").expect("file written");
    fs::write(dir.path().join("old"), "").expect("file written");
    runtime().block_on(async {
        let root = LocalGander::new().watch(dir.path()).await.expect("root watched");
        let clock = root.clock().await.expect("query answered");
        fs::write(dir.path().join("src/lib.rs"), "").expect("file written");
        fs::rename(dir.path().join("old"), dir.path().join("new")).expect("renamed");
        fs::write(dir.path().join("src/main.rs"), "fn main() {}").expect("file written");
        let mut clock = root.since(clock).await.expect("query answered").clock;
        // <llm-prose>
        // - The first stat of a directory whose entries changed generates an extra event
        //   on Windows (`windows-first-look-event` in `docs/platform-defects.md`), so the
        //   next query may report `src` once more.
        // - While the root's timestamps remain too recent to trust, any query can report
        //   `"."` again.
        // </llm-prose>
        for may_be_listed in [set_of(&[".", "src"]), set_of(&["."])] {
            let result = root.since(clock).await.expect("query answered");
            clock = result.clock;
            let listed = changed_paths(&result.changes).into_iter().collect();
            assert!(may_be_listed.is_superset(&listed), "{listed:?}");
            let Changes::Delta { removed, .. } = result.changes else {
                panic!("the clock is from this root")
            };
            assert_eq!(removed, []);
        }
    });
}
