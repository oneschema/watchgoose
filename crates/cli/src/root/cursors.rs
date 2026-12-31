// SPDX-License-Identifier: MPL-2.0

use crate::names::CursorName;
use std::collections::BTreeMap;
use watchy::view::Tick;

const MAX_CURSORS: usize = 1024;

#[derive(Debug, Default)]
pub(super) struct Cursors(BTreeMap<CursorName, Tick>);

impl Cursors {
    pub(super) fn get(&self, name: &CursorName) -> Option<Tick> {
        self.0.get(name).copied()
    }

    // <llm-prose>
    /// Concurrent queries can share a cursor name and finish out of order, so a cursor
    /// never moves back.
    // </llm-prose>
    pub(super) fn advance(&mut self, name: &CursorName, tick: Tick) {
        let tick = self.get(name).map_or(tick, |known| known.max(tick));
        self.0.insert(name.clone(), tick);
        if self.0.len() > MAX_CURSORS {
            let others = self.0.iter().filter(|(other, _)| *other != name);
            let oldest = others.min_by_key(|(_, tick)| **tick);
            if let Some(oldest) = oldest.map(|(name, _)| name.clone()) {
                self.0.remove(&oldest);
            }
        }
    }

    // <llm-prose>
    /// Once the library forgets deletions up to `forgotten`, queries with an older cursor
    /// must be answered as if the name were new.
    // </llm-prose>
    pub(super) fn forget_before(&mut self, forgotten: Tick) {
        self.0.retain(|_, tick| *tick >= forgotten);
    }

    pub(super) fn ticks(&self) -> BTreeMap<CursorName, Tick> {
        self.0.clone()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_that_was_unused_for_longest_is_forgotten() {
        let name = |number: usize| {
            CursorName::new(&format!("n:{number}")).expect("the name is short")
        };
        let mut cursors = Cursors::default();
        for (number, tick) in (0..MAX_CURSORS).zip(1..) {
            cursors.advance(&name(number), Tick(tick));
        }
        cursors.advance(&name(0), Tick(5000));
        cursors.advance(&name(MAX_CURSORS), Tick(0));
        assert_eq!(cursors.0.len(), MAX_CURSORS);
        assert_eq!(cursors.get(&name(0)), Some(Tick(5000)));
        assert_eq!(cursors.get(&name(1)), None);
        assert_eq!(cursors.get(&name(2)), Some(Tick(3)));
        assert_eq!(cursors.get(&name(MAX_CURSORS)), Some(Tick(0)));
    }

    #[test]
    fn a_query_that_finishes_late_doesnt_move_a_cursor_back() {
        let name = CursorName::new("n:build").expect("the name is short");
        let mut cursors = Cursors::default();
        cursors.advance(&name, Tick(12));
        cursors.advance(&name, Tick(10));
        assert_eq!(cursors.get(&name), Some(Tick(12)));
    }
}
