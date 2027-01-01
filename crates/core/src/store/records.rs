// SPDX-License-Identifier: MPL-2.0

use super::{
    Delta, Doubts, Forgotten, History, NodeId, Stamp, Store, Tick, UnixTime,
    imp::Walk,
    nodes::{Key, LastKnown, Present, Section, Status},
};
use crate::{
    path::{PathRef, RelPath},
    stat::{FileKind, Stat},
};

impl Store {
    // <llm-prose>
    /// Returns the store's record for `path`, even if deleted.
    ///
    /// Returns `None` if `path` is hidden or has nothing to report.
    // </llm-prose>
    pub fn record(&self, path: &RelPath) -> Option<Record<'_>> {
        self.reportable(self.known(path)?)
    }

    // <llm-prose>
    /// Returns records for `top` and everything below it in path order, with each
    /// directory before its contents.
    // </llm-prose>
    pub fn records(&self, top: &RelPath, which: Which) -> Records<'_> {
        let top = match which {
            Which::Existing => self.listed(top),
            Which::Everything => self.known(top),
        };
        Records(Walk::new(self, top, which))
    }

    // <llm-prose>
    /// Returns records for paths that changed after `tick`, newest changes first.
    ///
    /// If `tick` is older than `self.forgotten().through.tick`, some deleted paths can be
    /// missing.
    // </llm-prose>
    pub fn records_since(
        &self,
        tick: Tick,
        doubts: Doubts,
    ) -> Vec<(RelPath, Record<'_>)> {
        let mut records: Vec<(Tick, RelPath, Record<'_>)> = self
            .unsorted_records_since(tick, doubts)
            .map(|record| (record.changed_tick(), record.path(), record))
            .collect();
        records.sort_unstable_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
        records.into_iter().map(|(_, path, record)| (path, record)).collect()
    }

    // <llm-prose>
    /// Like `records_since`, but unsorted and without building paths, so it's much faster
    /// when many paths have changed.
    // </llm-prose>
    pub fn unsorted_records_since(
        &self,
        tick: Tick,
        doubts: Doubts,
    ) -> impl Iterator<Item = Record<'_>> {
        self.changed_nodes(tick, doubts).filter_map(|(id, _)| self.reportable(id))
    }

    pub fn forgotten(&self) -> Forgotten {
        Forgotten {
            through: self.times.stamp(self.forgotten_through),
            noticed_at: self.forgotten_at,
        }
    }

    // <llm-prose>
    /// Converts `time` to a tick for querying changes since that time.
    ///
    /// Every change found at or after `time`, including in future syncs, has a later tick
    /// than the one returned.
    // </llm-prose>
    pub fn last_tick_before(&self, time: UnixTime) -> Tick {
        self.times.last_tick_before(time).unwrap_or(self.now())
    }

    pub(super) fn known(&self, path: &RelPath) -> Option<NodeId> {
        path.components().try_fold(NodeId::ROOT, |parent, name| self.child(parent, name))
    }

    pub(super) fn child(&self, parent: NodeId, name: &[u8]) -> Option<NodeId> {
        let find = |section| self.find(Key { parent, section, name });
        find(Section::Listed).or_else(|| find(Section::Unlisted))
    }

    pub(super) fn reportable(&self, id: NodeId) -> Option<Record<'_>> {
        self.nodes.get(id).is_reportable().then_some(Record { store: self, id })
    }
}

// <llm-prose>
/// What a store knows about a single path, which may have been deleted.
///
/// A path reported as deleted may still exist if a directory above it can't be read (see
/// `Store::unreadable_paths`). If a later sync finds it is actually gone, the deletion is
/// reported again and `changed` returns that sync's tick.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    store: &'a Store,
    id: NodeId,
}

impl Record<'_> {
    pub fn path(self) -> RelPath {
        self.store.path_of(self.id)
    }

    pub fn exists(self) -> bool {
        self.store.nodes.get(self.id).status.present().is_some()
    }

    pub fn latest(self) -> Delta {
        match self.store.nodes.get(self.id).status.tombstone() {
            Some(last_known) => {
                Delta::Deleted { last_known: self.store.last_known(self.id, last_known) }
            }
            None => {
                let state = self.store.state(self.id);
                Delta::Present(state.expect("a path that isn't deleted has a state"))
            }
        }
    }

    // <llm-prose>
    /// Returns the path's metadata, or its last known metadata if it was deleted.
    ///
    /// Returns `None` if the metadata couldn't be read or if the path came and went
    /// before it could be read.
    // </llm-prose>
    pub fn stat(self) -> Option<Stat> {
        match self.latest() {
            Delta::Present(state) => state.stat().copied(),
            Delta::Deleted { last_known } => last_known,
        }
    }

    // <llm-prose>
    /// Equivalent to `self.stat().map(|stat| stat.kind)`, but faster.
    // </llm-prose>
    pub fn kind(self) -> Option<FileKind> {
        let node = self.store.nodes.get(self.id);
        let has_stat = match node.status {
            Status::Present(present) => present != Present::StatFailed,
            Status::Deleted(last_known) | Status::ListedAgain(last_known) => {
                last_known == LastKnown::Stat
            }
            Status::Structural | Status::Listed => false,
        };
        has_stat.then(|| node.stat.kind())
    }

    pub fn history(self) -> History {
        self.store.nodes.get(self.id).history
    }

    pub fn created(self) -> Stamp {
        self.store.times.stamp(self.store.nodes.get(self.id).history.created)
    }

    pub fn changed(self) -> Stamp {
        self.store.times.stamp(self.changed_tick())
    }

    // <llm-prose>
    /// Returns whether something may have been at this path at `tick`, and sometimes its
    /// file kind.
    ///
    /// `tick` must be older than `changed().tick`. `Absent` describes only `tick` itself,
    /// and something may have come and gone after it. Nothing is known if `tick` is older
    /// than `Store::forgotten().through.tick`.
    // </llm-prose>
    pub fn at(self, tick: Tick) -> Past {
        if tick < self.store.forgotten_through {
            return Past::Unknown { kind: None };
        }
        let node = self.store.nodes.get(self.id);
        let created = node.history.created;
        if node.status.tombstone().is_some() && self.store.deleted_at(self.id) <= tick {
            // <llm-prose>
            // The path was reported as deleted at or before `tick`, but a directory above
            // it may have been unreadable (see `Record`). Because it isn't certain the
            // path was really gone, we can't return `Past::Absent`.
            // </llm-prose>
            Past::Unknown { kind: None }
        } else if created <= tick {
            // <llm-prose>
            // The path existed at `tick`, normally with its current kind. If its metadata
            // couldn't be read for a while, its kind may have changed unnoticed, so we
            // omit it. Returning the wrong kind could keep the daemon from telling a
            // client to remove the path.
            // </llm-prose>
            let earlier = self.store.earlier.get(self.id);
            let is_kind_known = !earlier.is_some_and(|earlier| earlier.was_kind_unknown);
            let kind = self.kind().filter(|_| is_kind_known);
            Past::Unknown { kind }
        } else if self.had_predecessor() {
            Past::Unknown { kind: None }
        } else {
            Past::Absent
        }
    }

    // <llm-prose>
    /// Returns true if the path may have changed in `since < tick <= through`.
    ///
    /// Because the store keeps only the ticks of a path's last two changes, this returns
    /// true when both are after `through`, and also when `since` is older than
    /// `Store::forgotten().through.tick`.
    // </llm-prose>
    pub fn may_have_changed_between(self, since: Tick, through: Tick) -> bool {
        if since < self.store.forgotten_through {
            return true;
        }
        let latest = self.changed_tick();
        if latest <= through {
            return latest > since;
        }
        self.store.earlier.get(self.id).is_some_and(|earlier| earlier.changed > since)
    }

    // <llm-prose>
    /// Returns true if the path changed after `tick`, excluding any doubt that no check
    /// has announced.
    // </llm-prose>
    pub fn is_news_since(self, tick: Tick) -> bool {
        self.store.is_news_since(self.id, tick)
    }

    pub fn has_doubt(self) -> bool {
        self.store.doubts.get(self.id).is_some()
    }

    fn changed_tick(self) -> Tick {
        self.store.nodes.get(self.id).history.changed
    }

    fn had_predecessor(self) -> bool {
        self.store.earlier.get(self.id).is_some_and(|earlier| earlier.had_predecessor)
    }
}

// <llm-prose>
/// What `File::at` reports about a path at an earlier tick.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Past {
    Absent,
    // <llm-prose>
    /// Something may have been at the path. When `kind` is `Some`, something was
    /// definitely there with that file kind.
    // </llm-prose>
    Unknown {
        kind: Option<FileKind>,
    },
}

// <llm-prose>
/// Whether `View::files` includes deleted paths.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Existing,
    // <llm-prose>
    /// Existing paths and any deleted paths the view still remembers.
    // </llm-prose>
    Everything,
}

// <llm-prose>
/// Walks the records at and below a path.
///
/// This isn't an `Iterator` because it reuses one buffer for all paths, so each path is
/// valid only until the next call to `next`.
// </llm-prose>
#[derive(Debug)]
pub struct Records<'a>(Walk<'a>);

impl<'a> Records<'a> {
    #[expect(clippy::should_implement_trait, reason = "the paths are borrowed")]
    pub fn next(&mut self) -> Option<(PathRef<'_>, Record<'a>)> {
        let record = loop {
            let id = self.0.next_id()?;
            if let Some(record) = self.0.store.reportable(id) {
                break record;
            }
        };
        Some((self.0.path.as_ref(), record))
    }

    // <llm-prose>
    /// Skips everything below the path `next` just returned.
    // </llm-prose>
    pub fn skip_contents(&mut self) {
        self.0.skip_contents();
    }
}
