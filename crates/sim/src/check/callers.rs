// SPDX-License-Identifier: MPL-2.0

use crate::check::seen::{Seen, diff, visible};
use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};
use watchgoose_core::{
    engine::SyncMode,
    path::RelPath,
    store::{Delta, Doubts, Store, Tick},
};

#[derive(Clone, Debug, Default)]
pub(super) struct Caller {
    clock: Option<Tick>,
    pub(super) folded: BTreeMap<RelPath, Seen>,
    unreachable: BTreeSet<RelPath>,
}

impl Caller {
    pub(super) fn fold(
        &mut self,
        store: &Store,
        doubts: Doubts,
    ) -> Result<Folded, String> {
        let deltas = self.clock.and_then(|clock| store.deltas_since(clock, doubts));
        let news = match deltas {
            Some(deltas) => {
                let mut paths = BTreeSet::new();
                for (path, delta, _) in deltas {
                    paths.insert(path.clone());
                    self.unreachable.remove(&path);
                    match delta {
                        Delta::Present(state) => {
                            self.folded.insert(path, Seen::new(state));
                        }
                        Delta::Deleted { .. } => {
                            self.folded.remove(&path);
                            if is_unreachable(store, &path) {
                                self.unreachable.insert(path);
                            }
                        }
                    }
                }
                let view = store.iter().map(|(path, state, _)| {
                    let seen = Seen::new(state).reported_part(store, &path);
                    (path, seen)
                });
                let folded = self.folded.iter().map(|(path, seen)| {
                    (path.clone(), seen.clone().reported_part(store, path))
                });
                if !view.eq(folded) {
                    let name = "P2: folded deltas and full view";
                    return Err(diff(name, &self.folded, &visible(store)));
                }
                Folded::Delta(paths)
            }
            None => {
                self.folded = visible(store);
                self.unreachable.clear();
                Folded::Fresh
            }
        };
        self.clock = Some(store.now());
        match self.unreachable.iter().find(|path| !is_unreachable(store, path)) {
            Some(path) => Err(format!(
                "P5: {path:?} was unreachable, and the caller never heard what became of it"
            )),
            None => Ok(news),
        }
    }
}

pub(super) enum Folded {
    Fresh,
    Delta(BTreeSet<RelPath>),
}

// <llm-prose>
/// Models a caller that queries only after a wait, like a subscription, so it leaves out
/// doubts and relies on a check to announce them.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub(super) struct WaitingCaller {
    caller: Caller,
    heard_until: Tick,
    left_out: BTreeSet<RelPath>,
}

impl WaitingCaller {
    fn check_queries(&self, store: &Store) -> Result<(), String> {
        let clock = self.caller.clock.expect("the caller has folded a result");
        let deltas = store.since(clock).expect("the clock is new");
        let listed: BTreeSet<RelPath> = deltas.map(|(path, ..)| path).collect();
        match self.left_out.difference(&listed).next() {
            Some(path) => {
                Err(format!("P3: a query from {clock:?} lacks the doubt about {path:?}"))
            }
            None => Ok(()),
        }
    }

    pub(super) fn fold(
        &mut self,
        store: &Store,
        mode: SyncMode,
        named: &BTreeSet<RelPath>,
    ) -> Result<(), String> {
        let heard_until = mem::replace(&mut self.heard_until, store.now());
        let has_waited = store.last_news() > heard_until;
        let since = self.caller.clock.filter(|clock| store.since(*clock).is_some());
        let Some(since) = since else {
            self.left_out.clear();
            return self.caller.fold(store, Doubts::LeaveOut).map(drop);
        };
        let mut news = BTreeSet::new();
        for record in store.unsorted_records_since(since, Doubts::Include) {
            let path = record.path();
            if record.is_news_since(since) {
                if !has_waited {
                    return Err(format!(
                        "P3: the change of {path:?} didn't end the wait"
                    ));
                }
                self.left_out.remove(&path);
                news.insert(path);
                continue;
            }
            let state = store.get(&path).map(Seen::new);
            let folded = self.caller.folded.get(&path).cloned();
            let [state, folded] = [state, folded]
                .map(|seen| seen.map(|seen| seen.reported_part(store, &path)));
            if state != folded {
                return Err(format!("P2: the doubt about {path:?} hides a change"));
            }
            if named.contains(&path) {
                return Err(format!("P3: {path:?} had an event, but is only a doubt"));
            }
            self.left_out.insert(path);
        }
        let reported = match self.caller.fold(store, Doubts::LeaveOut)? {
            Folded::Delta(paths) => paths,
            Folded::Fresh => return Err(format!("P2: {since:?} is no longer valid")),
        };
        if reported != news {
            return Err(format!("P3: {news:?} changed, but {reported:?} was reported"));
        }
        self.check_queries(store)?;
        let Some(path) = self.left_out.first() else { return Ok(()) };
        if mode == SyncMode::Check || !store.has_doubts() {
            return Err(format!("P3: no check announces the doubt about {path:?}"));
        }
        Ok(())
    }
}

pub(super) fn is_unreachable(store: &Store, path: &RelPath) -> bool {
    path.ancestors()
        .find_map(|ancestor| store.get(&ancestor))
        .is_some_and(|closest| closest.error().is_some())
}
