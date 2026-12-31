// SPDX-License-Identifier: MPL-2.0

use crate::registry::testing::TestRoot;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Announcing {
    WhenTold,
    ByItself,
}

// <llm-prose>
/// Pre-creates roots because a query since a time in seconds can list changes only if the
/// root was watched in an earlier second.
// </llm-prose>
pub(super) struct SpareRoots {
    announcing: Announcing,
    roots: VecDeque<(Instant, TestRoot)>,
}

impl SpareRoots {
    const AGE: Duration = Duration::from_secs(2);
    const COUNT: usize = 4;

    pub(super) fn new(announcing: Announcing) -> Self {
        Self { announcing, roots: VecDeque::new() }
    }

    pub(super) fn take(&mut self, is_old: bool) -> TestRoot {
        const CONFIG: &str = r#"{"settle":0}"#;
        let new = || match self.announcing {
            Announcing::WhenTold => TestRoot::with_config(CONFIG),
            Announcing::ByItself => TestRoot::looking_for_changes(CONFIG),
        };
        if self.roots.len() < Self::COUNT {
            self.roots.push_back((Instant::now(), new()));
        }
        let has_old =
            self.roots.front().is_some_and(|(born, _)| born.elapsed() > Self::AGE);
        if is_old && has_old {
            let (_, root) = self.roots.pop_front().expect("there is one");
            return root;
        }
        new()
    }
}
