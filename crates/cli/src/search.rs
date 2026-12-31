// SPDX-License-Identifier: MPL-2.0

mod generators;

use crate::{
    caller::Caller,
    error::CommandError,
    expr::{Automata, Horizon, Known},
    fields::Field,
    file::{Found, Version},
    filename::FileName,
    query::{
        Baseline, Query,
        generators::{Depth, NameGenerator, PathGenerator},
    },
    rows::{Matches, RenderContext, Rows},
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};
use watchy::{
    FileKind, PathRef, RelPath,
    view::{Doubts, Latest, Past, Stamp, Tick, UnixTime, View, Which},
};

#[derive(Debug)]
pub struct Search<'a> {
    query: &'a Query,
    horizon: Horizon,
    doubts: Doubts,
    known_through: Option<Tick>,
    reports_lost: bool,
    // <llm-prose>
    /// Paths that already have a row. Only queries with a generator can visit a file
    /// twice, so keeping this `None` otherwise saves noticeable search time.
    // </llm-prose>
    listed: Option<HashSet<RelPath>>,
    rows: Rows<'a>,
    context: &'a RenderContext<'a>,
    caller: &'a Caller,
    automata: Automata<'a>,
    pub(crate) checks: usize,
}

impl<'a> Search<'a> {
    // <llm-prose>
    /// Gathers everything the query needs from the snapshot and drops it without reading
    /// from disk, so disk I/O doesn't keep the snapshot alive.
    // </llm-prose>
    pub fn run(
        query: &'a Query,
        view: Arc<View>,
        baseline: Baseline<'_>,
        horizon: Horizon,
        context: &'a RenderContext<'a>,
        caller: &'a Caller,
    ) -> Result<Self, CommandError> {
        let known_through = match baseline {
            Baseline::Fresh => None,
            Baseline::Since(tick) => Some(tick),
            Baseline::Commit(_) => Some(horizon.now),
            Baseline::Unsent { since, .. } => Some(since.unwrap_or(horizon.now)),
        };
        // <llm-prose>
        // Without the `exists` field, a client couldn't tell files that stopped matching
        // from matches. With an `exists` term, the client has already said whether it
        // wants existing files.
        // </llm-prose>
        let reports_lost =
            query.fields.contains(Field::Exists) && !query.expr().mentions_exists();
        let mut search = Self {
            query,
            horizon,
            doubts: baseline.doubts(),
            known_through,
            reports_lost,
            listed: query.has_generator().then(HashSet::new),
            rows: Rows::new(&query.fields, caller.accepted),
            context,
            caller,
            automata: Automata::new(caller),
            checks: 0,
        };
        let is_empty = search.is_fresh() && query.empty_on_fresh_instance;
        if !is_empty && !query.omits_changed_files() {
            search.look(&view, baseline)?;
        }
        // <llm-prose>
        // `finish` does no matching and can take a long time, so we drop `automata` now.
        // </llm-prose>
        search.automata = Automata::new(caller);
        Ok(search)
    }

    pub fn finish(self) -> Result<Matches, CommandError> {
        let Self { query, known_through, mut rows, context, caller, .. } = self;
        // <llm-prose>
        // Watchman puts the latest changes first for `Since` and fresh answers without
        // generators. `Since` searches already visit files in that order.
        // </llm-prose>
        if known_through.is_none() && !query.has_generator() {
            rows.sort_by_change();
        }
        let changed_files = rows.read_contents(context, caller)?;
        Ok(rows.into_matches(changed_files))
    }

    fn look(&mut self, view: &View, baseline: Baseline<'_>) -> Result<(), CommandError> {
        let query = self.query;
        match baseline {
            Baseline::Since(tick) => {
                for (path, file) in view.changed_after_tick(tick, self.doubts) {
                    self.visit((&path).into(), file, Reason::Changed(tick))?;
                }
            }
            Baseline::Commit(differences) => {
                for (path, committed) in differences.iter() {
                    let reason = Reason::Differs { committed };
                    let file = view.file(path);
                    let file = file.map_or(Found::Copied(&NEVER_SEEN), Found::InView);
                    self.visit(path.into(), file, reason)?;
                }
            }
            Baseline::Unsent { held, since, doubts: _ } => {
                let since = since.unwrap_or(self.horizon.now);
                for (path, file) in view.changed_after_tick(since, self.doubts) {
                    if !held.contains(&path) {
                        self.visit((&path).into(), file, Reason::Changed(since))?;
                    }
                }
                for (path, since) in held.iter() {
                    if let Some(file) = view.file(path) {
                        self.visit(path.into(), file, Reason::Changed(since))?;
                    }
                }
            }
            Baseline::Fresh if query.has_generator() => {}
            Baseline::Fresh => {
                if query.matches_everything() {
                    self.rows.reserve(view.path_count());
                }
                let mut files = view.files(query.relative_root(), Which::Existing);
                while let Some((path, file)) = files.next() {
                    self.visit(path, file, Reason::Chosen)?;
                }
            }
        }
        let mut depths: BTreeMap<RelPath, Depth> = BTreeMap::new();
        for PathGenerator { path, depth } in query.path_generators() {
            let start = query.relative_root().join_path(path);
            let merged = depths.entry(start).or_insert(*depth);
            *merged = (*merged).max(*depth);
        }
        self.look_below(view, &depths)?;
        match query.name_generator() {
            None => {}
            Some(NameGenerator::Globs(globs)) => self.look_for_globs(view, globs)?,
            Some(NameGenerator::Suffixes(suffixes)) => {
                let mut files = view.files(query.relative_root(), Which::Existing);
                while let Some((path, file)) = files.next() {
                    self.check()?;
                    if query.name_of(path).is_some_and(|name| suffixes.matches(name)) {
                        self.visit(path, file, Reason::Chosen)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn is_fresh(&self) -> bool {
        self.known_through.is_none()
    }

    // <llm-prose>
    /// `Caller::check` locks a mutex, so we call it only every few files.
    // </llm-prose>
    fn check(&mut self) -> Result<(), CommandError> {
        const FILES_PER_CHECK: usize = 16;
        let is_due = self.checks.is_multiple_of(FILES_PER_CHECK);
        self.checks += 1;
        if is_due { self.caller.check() } else { Ok(()) }
    }

    fn visit<'f, F: Into<Found<'f>>>(
        &mut self,
        path: PathRef<'_>,
        file: F,
        reason: Reason,
    ) -> Result<(), CommandError> {
        self.check()?;
        let file = file.into();
        let query = self.query;
        let Some(name) = query.name_of(path) else { return Ok(()) };
        let mut is_match = |state: Known<'_>| -> Result<bool, CommandError> {
            let truth =
                query.expr().evaluate(name, state, &self.horizon, &mut self.automata)?;
            Ok(truth.is_possible())
        };
        if is_match(Known::State(file))? {
            let was_created_after = |since: Tick| file.created().tick > since;
            let is_new = match reason {
                Reason::Chosen => self.known_through.is_none_or(was_created_after),
                Reason::Changed(since) => was_created_after(since),
                Reason::Differs { committed } => committed.is_none(),
            };
            self.push(path, name, file, is_new);
            return Ok(());
        }
        // <llm-prose>
        // The file doesn't match now, so with `reports_lost` we report it as deleted
        // unless it couldn't have matched at the client's clock. Because we don't keep
        // old states, we err on the side of reporting a removal rather than leaving a
        // file in the client's list forever:
        //
        // - If the path was absent then, it couldn't have matched, though
        //   `Query::drops_changes` or `Query::starts_from_a_time` leaves us unsure.
        // - Otherwise it may have matched unless its path or file kind rules that out.
        // </llm-prose>
        let past = match reason {
            Reason::Chosen => None,
            Reason::Changed(_) if query.drops_changes => {
                self.reports_lost.then_some(Past::Unknown { kind: None })
            }
            Reason::Changed(since) => self.reports_lost.then(|| match file.at(since) {
                Past::Absent if query.starts_from_a_time() => {
                    Past::Unknown { kind: None }
                }
                past @ (Past::Absent | Past::Unknown { .. }) => past,
            }),
            Reason::Differs { committed } => committed
                .filter(|_| self.reports_lost)
                .map(|kind| Past::Unknown { kind: Some(kind) }),
        };
        let could_match = match past {
            None | Some(Past::Absent) => false,
            Some(Past::Unknown { kind }) => is_match(Known::Kind(kind))?,
        };
        if could_match {
            let lost = Version {
                state: Latest::Deleted { last_known: file.stat() },
                created: file.created(),
                changed: file.changed(),
            };
            self.push(path, name, Found::Copied(&lost), false);
        }
        Ok(())
    }

    fn push(
        &mut self,
        path: PathRef<'_>,
        name: FileName<'_>,
        file: Found<'_>,
        is_new: bool,
    ) {
        if let Some(listed) = &mut self.listed
            && !listed.insert(path.to_path())
        {
            return;
        }
        self.rows.push(path, name, file, is_new, self.context);
    }
}

#[derive(Clone, Copy, Debug)]
enum Reason {
    Chosen,
    Changed(Tick),
    Differs { committed: Option<FileKind> },
}

const NEVER_SEEN: Version = {
    let before_any_sync = Stamp { tick: Tick(0), found_by: UnixTime(0) };
    Version {
        state: Latest::Deleted { last_known: None },
        created: before_any_sync,
        changed: before_any_sync,
    }
};

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        clock::{Clock, ClockSpec},
        fields::FieldList,
        query::Freshness,
        registry::testing::{TestRoot, block},
        root::Root,
        value::{Object, Value, object},
    };
    use std::fs;
    use watchy_sys::CaseSensitivity;

    pub(super) fn find(
        root: &Arc<Root>,
        spec: &Object,
        since: Option<Tick>,
    ) -> Vec<RelPath> {
        let query = Query::parse(spec, CaseSensitivity::Sensitive);
        let mut query = query.expect("the query is valid");
        query.since = since.map(|tick| ClockSpec::Clock(Clock { era: root.era(), tick }));
        query.freshness = Freshness::AllowStale;
        query.fields = FieldList::from_names(&["name"]).expect("the field exists");
        let output = block(root.query(&Arc::new(query), &Caller::internal()));
        let Value::Array(names) = output.expect("the query can run").files.into() else {
            panic!("it is a list")
        };
        let path = |name: &Value| RelPath::new(name.as_string().expect("it is a name"));
        names.iter().map(|name| path(name).expect("path is valid")).collect()
    }

    #[test]
    fn a_time_includes_its_own_second() {
        let test = TestRoot::new();
        let root = &test.root;
        fs::write(root.path().join("file"), "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        let path = RelPath::new(b"file").expect("path is valid");
        let view = root.view_for_test();
        let file = view.file(&path).expect("the file exists");
        let times =
            [("oclock", file.changed().found_by), ("cclock", file.created().found_by)];
        drop(view);
        for (field, UnixTime(seen)) in times {
            for (secs, is_since) in [(seen, true), (seen + 1, false)] {
                let term = [Value::text("since"), Value::Int(secs), Value::text(field)];
                let term = Value::Array(term.to_vec());
                let not = Value::Array(vec![Value::text("not"), term.clone()]);
                for (expression, matches) in [(term, is_since), (not, !is_since)] {
                    let spec = object([("expression", expression)]);
                    let expected = if matches { vec![path.clone()] } else { vec![] };
                    assert_eq!(find(root, &spec, None), expected, "{spec:?}");
                }
            }
        }
    }

    #[test]
    fn the_latest_changes_come_first() {
        let test = TestRoot::new();
        let root = &test.root;
        let start = root.latest_clock().tick;
        for name in ["b", "c", "a", "d"] {
            fs::write(root.path().join(name), "").expect("file written");
            // <llm-prose>
            // Without a sync after `c`, two files can share a tick.
            // </llm-prose>
            if name != "c" {
                block(root.sync_fully(None)).expect("the root can be read");
            }
        }
        let view = root.view_for_test();
        let changed_at = |name: &str| {
            let path = RelPath::new(name.as_bytes()).expect("path is valid");
            let tick = view.file(&path).expect("the file exists").changed().tick;
            (tick, path)
        };
        let mut expected = ["a", "b", "c", "d"].map(changed_at);
        drop(view);
        expected.sort_unstable_by(|a, b| b.cmp(a));
        let expected = expected.map(|(_, path)| path);
        for since in [None, Some(start)] {
            assert_eq!(find(root, &Object::new(), since), expected, "{since:?}");
        }
    }
}
