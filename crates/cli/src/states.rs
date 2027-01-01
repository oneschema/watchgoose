// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    names::StateName,
    value::{Object, Value},
};
use gander::view::Tick;
use std::collections::BTreeSet;
use watchgoose_types::root_status::{self, StatePhase};

// <llm-prose>
/// The states of one root, whether entering, asserted, or leaving.
///
/// A client can enter a state while an older one with the same name is still ending.
/// Subscribers track only a set of names, so the older state's end would seem to end the
/// newer one too. We therefore hold back the newer announcement until the older state is
/// removed.
// </llm-prose>
#[derive(Default)]
pub struct States {
    // <llm-prose>
    /// Assertions are oldest first, which `begin` and `announce_first` rely on.
    // </llm-prose>
    assertions: Vec<Assertion>,
    next_id: StateId,
}

impl States {
    pub fn begin(&mut self, name: &StateName) -> Result<StateId, CommandError> {
        let last = self.assertions.iter().rev().find(|a| a.name == *name);
        match last.map(|assertion| &assertion.phase) {
            Some(Phase::PendingEnter | Phase::Asserted { .. }) => {
                return Err(CommandError::failed(format!(
                    "state {name} is already Asserted or PendingEnter"
                )));
            }
            Some(Phase::PendingLeave) | None => {}
        }
        let id = self.next_id;
        self.next_id = StateId(id.0 + 1);
        let name = name.clone();
        self.assertions.push(Assertion { id, name, phase: Phase::PendingEnter });
        Ok(id)
    }

    // <llm-prose>
    /// Moves the state to `Asserted` after `state-enter` syncs. Returns `entry` if the
    /// caller must announce it immediately, and otherwise holds it for a later `remove`.
    // </llm-prose>
    pub fn finish_begin(&mut self, id: StateId, entry: Entry) -> Option<Entry> {
        let assertion = self.assertions.iter_mut().find(|a| a.id == id)?;
        let name = assertion.name.clone();
        assertion.phase = Phase::Asserted { unannounced: Some(entry) };
        self.announce_first(&name)
    }

    // <llm-prose>
    /// Marks the state `PendingLeave` before `state-leave` syncs. The state is already
    /// announced, because `state-enter` is answered only after announcing it.
    // </llm-prose>
    pub fn begin_leaving(&mut self, id: StateId) {
        if let Some(assertion) = self.assertions.iter_mut().find(|a| a.id == id) {
            assertion.phase = Phase::PendingLeave;
        }
    }

    // <llm-prose>
    /// Removes a state that ended or failed to begin. If a newer state's `Entry` is
    /// returned, the caller must announce it, and any end announcement for the removed
    /// state must go first.
    // </llm-prose>
    pub fn remove(&mut self, id: StateId) -> Option<Entry> {
        let index = self.assertions.iter().position(|a| a.id == id)?;
        let removed = self.assertions.remove(index);
        self.announce_first(&removed.name)
    }

    fn announce_first(&mut self, name: &StateName) -> Option<Entry> {
        let first = self.assertions.iter_mut().find(|a| a.name == *name)?;
        match &mut first.phase {
            Phase::Asserted { unannounced } => unannounced.take(),
            Phase::PendingEnter | Phase::PendingLeave => None,
        }
    }

    pub fn name(&self, id: StateId) -> Option<&StateName> {
        self.assertions.iter().find(|a| a.id == id).map(|a| &a.name)
    }

    pub fn announced(&self) -> BTreeSet<StateName> {
        let announced = self.assertions.iter().filter(|a| a.phase.was_announced());
        announced.map(|assertion| assertion.name.clone()).collect()
    }

    pub fn to_status(&self) -> Vec<root_status::AssertedState> {
        let to_status = |assertion: &Assertion| root_status::AssertedState {
            name: assertion.name.to_string(),
            phase: match assertion.phase {
                Phase::PendingEnter => StatePhase::Entering,
                Phase::Asserted { .. } => StatePhase::Asserted,
                Phase::PendingLeave => StatePhase::Leaving,
            },
        };
        self.assertions.iter().map(to_status).collect()
    }

    pub fn to_values(&self) -> Vec<Value> {
        let to_value = |assertion: &Assertion| {
            let phase = match assertion.phase {
                Phase::PendingEnter => "PendingEnter",
                Phase::Asserted { .. } => "Asserted",
                Phase::PendingLeave => "PendingLeave",
            };
            Value::object([
                ("name", Value::text(assertion.name.to_string())),
                ("state", Value::text(phase)),
            ])
        };
        self.assertions.iter().map(to_value).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateId(u64);

struct Assertion {
    id: StateId,
    name: StateName,
    phase: Phase,
}

enum Phase {
    PendingEnter,
    Asserted { unannounced: Option<Entry> },
    PendingLeave,
}

impl Phase {
    fn was_announced(&self) -> bool {
        match self {
            Self::PendingEnter => false,
            Self::Asserted { unannounced } => unannounced.is_none(),
            Self::PendingLeave => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Departure {
    Left { metadata: Option<Value> },
    Abandoned,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StateChange {
    pub transition: Transition,
    pub name: StateName,
    pub tick: Tick,
    pub payload: Object,
}

// <llm-prose>
/// A state's start announcement paired with the callback that answers `state-enter`. We
/// invoke `answer` only after telling subscribers.
// </llm-prose>
#[must_use]
pub struct Entry {
    pub change: StateChange,
    pub answer: Box<dyn FnOnce() + Send>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    Enter,
    Leave,
}

impl Transition {
    pub fn key(self) -> &'static str {
        match self {
            Self::Enter => "state-enter",
            Self::Leave => "state-leave",
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn entry() -> Entry {
        let change = StateChange {
            transition: Transition::Enter,
            name: StateName::new("a").expect("the name is short"),
            tick: Tick(1),
            payload: Object::new(),
        };
        Entry { change, answer: Box::new(|| {}) }
    }

    #[test]
    fn a_state_is_announced_once_the_one_before_it_has_ended() {
        let a = StateName::new("a").expect("the name is short");
        let mut states = States::default();
        let first = states.begin(&a).expect("state begins");
        assert_eq!(states.announced(), BTreeSet::new());
        assert!(states.finish_begin(first, entry()).is_some());
        assert_eq!(states.announced(), BTreeSet::from([a.clone()]));
        states.begin(&a).expect_err("the state is asserted");

        states.begin_leaving(first);
        let second = states.begin(&a).expect("the first one is ending");
        assert!(states.finish_begin(second, entry()).is_none());
        states.begin(&a).expect_err("the second one is waiting");
        assert!(states.remove(first).is_some());
        assert_eq!(states.announced(), BTreeSet::from([a]));
        assert!(states.remove(second).is_none());
        assert_eq!(states.announced(), BTreeSet::new());
    }
}
