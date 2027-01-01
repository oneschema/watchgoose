// SPDX-License-Identifier: MPL-2.0

use super::{
    disk::{Difference, Disk, Entry, Moment, TreePath},
    interest::{Expected, Interest},
    steps::{Generator, StateLabel},
};
use crate::value::{Object, Value, object};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct Listing {
    pub(super) interest: Interest,
    pub(super) clock: Value,
    pub(super) moment: Moment,
    pub(super) looks_itself: bool,
    has_looked: bool,
    files: BTreeMap<TreePath, Row>,
    unheard: BTreeSet<TreePath>,
    // <llm-prose>
    /// Paths that have a possibly undropped change, which an answer is still allowed to
    /// report.
    // </llm-prose>
    unsent: BTreeMap<TreePath, Moment>,
    pub(super) dropped: BTreeMap<TreePath, Moment>,
    // <llm-prose>
    /// An answer may report paths here with `new: false` even though the client never had
    /// them.
    // </llm-prose>
    ever_dropped: BTreeSet<TreePath>,
    drops: BTreeSet<StateLabel>,
    // <llm-prose>
    /// Set after resuming without a state that was in `drop`. Answers may then not report
    /// that a file stopped matching (see "Dropped states" in
    /// `docs/watchman-compatibility.md`). If the expression checks only names, this can
    /// happen only to files in `ever_dropped`.
    // </llm-prose>
    can_keep_dropped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    kind: String,
    size: Option<i64>,
    sha1: Sha1Field,
    is_new: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Sha1Field {
    NotAsked,
    Failed,
    Read(Option<String>),
}

impl Row {
    fn describes(&self, entry: &Entry) -> bool {
        let has_right_hash = match &self.sha1 {
            Sha1Field::NotAsked | Sha1Field::Failed => true,
            Sha1Field::Read(sha1) => *sha1 == entry.sha1(),
        };
        self.has_metadata_of(entry) && has_right_hash
    }

    fn has_metadata_of(&self, entry: &Entry) -> bool {
        let has_right_size = match entry {
            Entry::File { contents } => {
                self.size == Some(i64::try_from(contents.len()).expect("files are small"))
            }
            Entry::Dir | Entry::Symlink => true,
        };
        self.kind == entry.letter() && has_right_size
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Promise {
    Queried,
    // <llm-prose>
    /// A subscription has delivered everything, except changes to hard-linked files can
    /// arrive late.
    // </llm-prose>
    Announced,
}

impl Listing {
    pub(super) fn new(interest: Interest, looks_itself: bool) -> Self {
        Self {
            interest,
            clock: Value::Null,
            moment: Moment::default(),
            looks_itself,
            has_looked: false,
            files: BTreeMap::new(),
            unheard: BTreeSet::new(),
            unsent: BTreeMap::new(),
            dropped: BTreeMap::new(),
            ever_dropped: BTreeSet::new(),
            drops: BTreeSet::new(),
            can_keep_dropped: false,
        }
    }

    pub(super) fn of_commit(interest: Interest, committed: &Disk) -> Self {
        let mut listing = Self::new(interest, false);
        listing.look(committed);
        listing.has_looked = false;
        listing
    }

    pub(super) fn option(&self) -> Object {
        object([("empty_on_fresh_instance", Value::Bool(self.looks_itself))])
    }

    pub(super) fn has_dropped_since(&self, moment: Moment) -> bool {
        self.dropped.values().any(|changed| *changed > moment)
    }

    pub(super) fn resume(&mut self, drops: &BTreeSet<StateLabel>) {
        self.can_keep_dropped |= !self.drops.is_subset(drops);
        self.drops = drops.clone();
    }

    // <llm-prose>
    /// Builds a listing at `clock` from when a `drop` state began. A query from that
    /// clock drops nothing, so it must report later changes.
    // </llm-prose>
    pub(super) fn at_boundary(&self, clock: Value, moment: Moment, disk: &Disk) -> Self {
        let mut listing = Self { clock, ..self.clone() };
        let later = listing.dropped.extract_if(.., |path, changed| {
            *changed > moment && disk.has_changed_since(path, moment)
        });
        let later = later.map(|(path, _)| path);
        let is_reported = |path: &TreePath| !path.is_made() && !disk.is_linked(path);
        listing.unheard.extend(later.filter(is_reported));
        listing
    }

    pub(super) fn look(&mut self, disk: &Disk) {
        self.has_looked = true;
        self.unheard.clear();
        let expected = self.interest.files_on(disk).into_iter();
        let files = expected.map(|(name, Expected { entry, .. })| {
            let size = match &entry {
                Entry::File { contents } => Some(contents.len()),
                Entry::Dir | Entry::Symlink => None,
            };
            let sha1 = if self.interest.has_hashes {
                Sha1Field::Read(entry.sha1())
            } else {
                Sha1Field::NotAsked
            };
            let size = size.map(|size| i64::try_from(size).expect("files are small"));
            (name, Row { kind: entry.letter().to_owned(), size, sha1, is_new: true })
        });
        self.files = files.collect();
    }

    pub(super) fn note_changed(
        &mut self,
        difference: &Difference,
        disk: &Disk,
        now: Moment,
    ) {
        self.note_unsent(difference, now);
        for path in &difference.paths {
            // <llm-prose>
            // A trigger's command can write `made` before the test reads the disk, so an
            // earlier answer may already have included it.
            // </llm-prose>
            if !disk.is_linked(path) && !path.is_made() {
                self.unheard.insert(path.clone());
            }
        }
    }

    // <llm-prose>
    /// An in-flight request's answer may or may not include these changes.
    // </llm-prose>
    pub(super) fn note_overlapping(&mut self, difference: &Difference) {
        for path in &difference.paths {
            self.unheard.remove(path);
        }
    }

    pub(super) fn note_unsent(&mut self, difference: &Difference, now: Moment) {
        let paths = difference.paths.iter().chain(&difference.tried);
        self.unsent.extend(paths.map(|path| (path.clone(), now)));
    }

    pub(super) fn note_dropped(&mut self, difference: &Difference, now: Moment) {
        // <llm-prose>
        // Once a path comes or goes, the daemon may no longer have an older change to it.
        // </llm-prose>
        for path in &difference.came_or_went {
            self.unheard.remove(path);
        }
        if !self.interest.term.is_about_names() {
            // <llm-prose>
            // The file may match only because of the dropped change.
            // </llm-prose>
            self.unheard.retain(|path| !difference.paths.contains(path));
        }
        for path in &difference.paths {
            self.dropped.insert(path.clone(), now);
        }
        let dirs = difference.came_or_went.iter().filter_map(TreePath::parent);
        for path in difference.tried.iter().cloned().chain(dirs) {
            self.dropped.entry(path).or_insert(now);
        }
        self.ever_dropped.extend(self.dropped.keys().cloned());
    }

    pub(super) fn leaked_in(&self, message: &Object, disk: &Disk) -> Vec<TreePath> {
        if message["is_fresh_instance"] == Value::Bool(true) {
            return Vec::new();
        }
        let expected = self.interest.files_on(disk);
        let rows = rows(message).into_iter().filter(|(_, row)| row.is_some());
        let leaked = rows.filter_map(|(name, _)| {
            let Expected { path, entry, .. } = expected.get(&name)?;
            let dropped = self.dropped.get(path)?;
            let is_leaked = *entry != Entry::Dir
                && !disk.has_other_spelling_changed(path, *dropped)
                && !self.unsent.contains_key(path)
                && !path.is_made()
                && !disk.is_linked(path);
            is_leaked.then(|| path.clone())
        });
        leaked.collect()
    }

    pub(super) fn fold(&mut self, message: &Object, disk: &Disk) {
        // <llm-prose>
        // When the merge base changes, the answer's files apply on top of that commit's
        // tree even if `is_fresh_instance` is true. A client that asked for no files
        // reads the disk instead.
        // </llm-prose>
        let has_new_base = merge_base(&self.clock) != merge_base(&message["clock"]);
        self.clock = message["clock"].clone();
        let rows = rows(message);
        if message["is_fresh_instance"] == Value::Bool(true)
            && (self.looks_itself || !has_new_base)
        {
            self.files.clear();
            self.unheard.clear();
            if self.looks_itself {
                assert!(rows.is_empty(), "the client asked for no files: {message:?}");
                self.look(disk);
                return;
            }
        }
        self.list_directories(rows.keys(), disk);
        for (name, row) in rows {
            let path = self.interest.path_of(&name);
            self.unheard.remove(&path);
            if let Some(changed) = self.unsent.get(&path).copied()
                && changed <= disk.synced()
            {
                self.unsent.remove(&path);
                let dropped = self.dropped.get(&path);
                if dropped.is_some_and(|moment| disk.has_changed_since(&path, *moment)) {
                    self.dropped.remove(&path);
                }
            }
            let is_unknown = !self.has_looked
                && !path.is_made()
                && !self.files.contains_key(&name)
                && !self.ever_dropped.contains(&path);
            match row {
                Some(Row { is_new: false, .. })
                    if is_unknown && self.interest.term.is_true() =>
                {
                    panic!("{name} is new for this client: {message:?}\n{self:#?}")
                }
                Some(row) => self.files.insert(name, row),
                None => self.files.remove(&name),
            };
        }
    }

    pub(super) fn list_directories<'a, I>(&mut self, names: I, disk: &Disk)
    where
        I: Iterator<Item = &'a TreePath>,
    {
        if !self.has_looked {
            return;
        }
        let Self { interest, files, .. } = self;
        let on_disk = |name: &TreePath| disk.tree().get(&interest.path_of(name));
        let is_gone = |file: &TreePath, dir: Option<&TreePath>| {
            file.ancestor_in(dir).is_some_and(|name| on_disk(&name).is_none())
        };
        files.retain(|file, _| !is_gone(file, None));
        for name in names {
            let is_dir = on_disk(name) == Some(&Entry::Dir);
            files.retain(|file, _| {
                file.below(name).is_none() || (is_dir && !is_gone(file, Some(name)))
            });
        }
    }

    #[track_caller]
    pub(super) fn check(&self, disk: &Disk, promise: Promise, may_be_made: bool) {
        let mistakes = self.mistakes(disk, promise, may_be_made);
        assert!(mistakes.is_empty(), "{mistakes:#?}\n{self:#?}\n{disk:#?}");
    }

    pub(super) fn mistakes(
        &self,
        disk: &Disk,
        promise: Promise,
        may_be_made: bool,
    ) -> Vec<String> {
        // <llm-prose>
        // If any state drops changes, a trigger's command may have written `made` during
        // one, so we don't check it.
        // </llm-prose>
        let may_be_made = may_be_made || self.can_keep_dropped || !self.drops.is_empty();
        let expected = self.interest.files_on(disk);
        let mut mistakes = Vec::new();
        for name in self.files.keys().filter(|name| !expected.contains_key(name)) {
            let path = self.interest.path_of(name);
            let is_excused = self.dropped.contains_key(&path)
                || (may_be_made && path.is_made())
                || (self.can_keep_dropped
                    && (self.ever_dropped.contains(&path)
                        || !self.interest.term.is_about_names()));
            if !is_excused {
                mistakes.push(format!("{name} is listed, but doesn't match"));
            }
        }
        for (name, Expected { path, entry, is_certain }) in &expected {
            if may_be_made && path.is_made() {
                continue;
            }
            if *is_certain && self.unheard.contains(path) {
                mistakes.push(format!("{name} has changed, but wasn't reported"));
            }
            let was_dropped = self.dropped.get(path);
            if was_dropped.is_some_and(|moment| !disk.has_changed_since(path, *moment)) {
                continue;
            }
            match self.files.get(name) {
                None if *is_certain => mistakes.push(format!("{name} is missing")),
                None => {}
                Some(row) if row.describes(entry) => {}
                // <llm-prose>
                // A subscription's hash for a hard-linked file may be stale, because a
                // write that leaves metadata unchanged shows up only through an event,
                // which may name another link.
                // </llm-prose>
                Some(row)
                    if promise == Promise::Announced
                        && disk.is_linked(path)
                        && row.has_metadata_of(entry) => {}
                Some(row) => mistakes.push(format!("{name} is {entry:?}, not {row:?}")),
            }
        }
        mistakes
    }

    pub(super) fn differences(&self, other: &Self, disk: &Disk) -> Vec<String> {
        let is_excused = |name: &TreePath| {
            let path = self.interest.path_of(name);
            // <llm-prose>
            // The documentation doesn't specify when a directory counts as changed.
            // </llm-prose>
            disk.tree().get(&path) == Some(&Entry::Dir)
                || self.dropped.contains_key(&path)
                || disk.has_other_spelling_changed(&path, Moment(0))
        };
        let only_in = |one: &Self, other: &Self| {
            let names = one.files.keys().filter(|name| !other.files.contains_key(name));
            let names = names.filter(|name| !is_excused(name));
            names.map(|name| format!("{name} is only in {one:#?}")).collect::<Vec<_>>()
        };
        only_in(self, other).into_iter().chain(only_in(other, self)).collect()
    }

    pub(super) fn check_chosen(
        &self,
        answer: &Object,
        disk: &Disk,
        generator: Generator,
    ) {
        let rows = rows(answer);
        let is_fresh = answer["is_fresh_instance"] == Value::Bool(true);
        let expected = self.interest.files_on(disk);
        for (name, Expected { path, entry, is_certain }) in &expected {
            let is_picked = generator.picks(name, entry);
            let is_needed = is_picked || (!is_fresh && self.unheard.contains(path));
            match rows.get(name) {
                Some(Some(row)) => {
                    assert!(row.describes(entry), "{name}: {entry:?}, {row:?}");
                    assert!(is_picked || !is_fresh, "{name} isn't picked: {answer:?}");
                }
                Some(None) | None => {
                    assert!(!is_needed || !is_certain, "{name} is needed: {answer:?}");
                }
            }
        }
        for (name, _) in rows.iter().filter(|(_, row)| row.is_some()) {
            assert!(expected.contains_key(name), "{name} doesn't match: {answer:?}");
        }
    }
}

fn merge_base(clock: &Value) -> Option<&Value> {
    clock.get("scm")?.get("mergebase")
}

fn rows(message: &Object) -> BTreeMap<TreePath, Option<Row>> {
    let files = message["files"].as_table();
    let table = files.expect("every query asks for several fields");
    let mut rows = BTreeMap::new();
    for cells in table.rows() {
        let cell = |name: &str| {
            let index = table.columns.iter().position(|column| column == name);
            index.map(|index| &cells[index])
        };
        let name = cell("name").and_then(Value::as_path).expect("each file has a name");
        let name = TreePath::new(name.to_str().expect("names are UTF-8"));
        let sha1 = match cell("content.sha1hex") {
            None => Sha1Field::NotAsked,
            Some(Value::Null) => Sha1Field::Read(None),
            Some(Value::Object(_)) => Sha1Field::Failed,
            Some(sha1) => {
                let sha1 = sha1.as_str().expect("a hash is text");
                Sha1Field::Read(Some(sha1.to_owned()))
            }
        };
        let row = (cell("exists") == Some(&Value::Bool(true))).then(|| Row {
            kind: cell("type").and_then(Value::as_str).expect("it has a type").to_owned(),
            size: cell("size").and_then(Value::as_int),
            sha1,
            is_new: cell("new") == Some(&Value::Bool(true)),
        });
        let earlier = rows.insert(name.clone(), row);
        assert!(earlier.is_none(), "{name} is in the response once: {message:?}");
    }
    rows
}
