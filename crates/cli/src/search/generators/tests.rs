// SPDX-License-Identifier: MPL-2.0

use super::imp::{Level, MAX_BATCH_LEN};
use crate::{
    caller::Caller,
    glob::{Glob, GlobText},
    registry::testing::{TestRoot, block},
    root::Root,
    search::imp::tests::find,
    value::{Object, Value, object},
    wildmatch::{Options, SearchLimits},
};
use gander::{FileKind, RelPath, view::Tick};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
    time::Duration,
};
use watchgoose_sys::CaseSensitivity;

fn walk(top: &Path, dir: &Path, found: &mut BTreeMap<RelPath, FileKind>) {
    for entry in fs::read_dir(dir).expect("the directory can be read") {
        let path = entry.expect("nothing else is running").path();
        let below = path.strip_prefix(top).expect("the path is below the top");
        let below = below.to_str().expect("the name is UTF-8").as_bytes();
        let below = RelPath::new(below).expect("path is valid");
        let is_dir = path.is_dir();
        found.insert(below, if is_dir { FileKind::Dir } else { FileKind::File });
        if is_dir {
            walk(top, &path, found);
        }
    }
}

#[hegel::composite]
fn paths(tc: &TestCase, max_len: usize) -> RelPath {
    let names = gs::sampled_from(vec!["a", "a.c", "b"]);
    let names = tc.draw(gs::vecs(names).max_size(max_len));
    RelPath::new(names.join("/").as_bytes()).expect("path is valid")
}

struct Tree {
    root: Arc<Root>,
    existing: BTreeMap<RelPath, FileKind>,
    all: BTreeMap<RelPath, FileKind>,
}

impl Tree {
    fn draw(tc: &TestCase) -> Self {
        // <llm-prose>
        // Each thread reuses one watched root across test cases to avoid slow setup, so
        // every case clears earlier files and forgets their deletions.
        // </llm-prose>
        thread_local! {
            static SHARED: TestRoot = TestRoot::new();
        }
        let root = SHARED.with(|test| test.root.clone());
        let top = root.path();
        let mut old = BTreeMap::new();
        walk(top, top, &mut old);
        let sync = || block(root.sync_fully(None)).expect("the root can be read");
        for path in old.keys().filter(|path| Level::of((*path).into()) == Level(1)) {
            let path = top.join(path.as_path());
            let is_dir = path.is_dir();
            let removed =
                if is_dir { fs::remove_dir_all(path) } else { fs::remove_file(path) };
            removed.expect("the path was there");
        }
        sync();
        block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");

        let files = gs::vecs(gs::tuples!(paths(4), gs::booleans())).max_size(40);
        for (path, is_dir) in tc.draw(files) {
            // <llm-prose>
            // Random paths can clash (for example, `a/b` when `a` is a file), and `walk`
            // later records what was actually created.
            // </llm-prose>
            let path = top.join(path.as_path());
            let parent = path.parent().expect("the root isn't the top");
            let _ = fs::create_dir_all(parent);
            let _ = if is_dir { fs::create_dir(&path) } else { fs::write(&path, "") };
        }
        sync();
        let mut all = BTreeMap::new();
        walk(top, top, &mut all);
        for (path, kind) in all.iter().rev() {
            if tc.draw(gs::integers::<u8>()) < 50 {
                let path = top.join(path.as_path());
                let is_dir = *kind == FileKind::Dir;
                let _ = if is_dir { fs::remove_dir(path) } else { fs::remove_file(path) };
            }
        }
        sync();
        let mut existing = BTreeMap::new();
        walk(top, top, &mut existing);
        Self { root, existing, all }
    }

    fn find(&self, spec: &Object, since: Option<Tick>) -> BTreeSet<RelPath> {
        let found = find(&self.root, spec, since);
        let distinct: BTreeSet<_> = found.iter().cloned().collect();
        assert_eq!(found.len(), distinct.len(), "each file is listed once");
        distinct
    }
}

#[hegel::test(test_cases = 500)]
fn nested_paths_list_the_same_files_as_separate_queries(tc: TestCase) {
    let tree = Tree::draw(&tc);
    let depths = gs::integers::<i64>().min_value(-1).max_value(3);
    let starts = gs::vecs(gs::tuples!(paths(3), depths)).max_size(5);
    let starts = tc.draw(starts);
    let is_listed = |path: &RelPath, kind: FileKind| {
        starts.iter().any(|(start, depth)| {
            let Some(below) = path.strip_prefix(start) else { return false };
            let below = i64::try_from(below.components().count());
            let below = below.expect("the path is short");
            let is_dir = kind == FileKind::Dir;
            if below == 0 { !is_dir } else { *depth < 0 || below <= depth + 1 }
        })
    };
    let listed = |files: &BTreeMap<RelPath, FileKind>| -> BTreeSet<RelPath> {
        let files = files.iter().filter(|(path, kind)| is_listed(path, **kind));
        files.map(|(path, _)| path.clone()).collect()
    };
    let generators = starts.iter().map(|(start, depth)| {
        let start = str::from_utf8(start.as_bytes()).expect("path is UTF-8");
        Value::object([("path", Value::text(start)), ("depth", Value::Int(*depth))])
    });
    let spec = object([("path", Value::Array(generators.collect()))]);

    assert_eq!(tree.find(&spec, None), listed(&tree.existing));
    // <llm-prose>
    // Nothing changed since `now`, so only the `path` generators match here. In a `since`
    // query, they include deleted files too.
    // </llm-prose>
    let now = tree.root.latest_clock().tick;
    assert_eq!(tree.find(&spec, Some(now)), listed(&tree.all));
}

#[hegel::test(test_cases = 500)]
fn nested_globs_match_the_same_files_as_a_full_search(tc: TestCase) {
    let tree = Tree::draw(&tc);
    let suffixes = gs::sampled_from(vec!["", "*", "**", "**/*.c", "*/a"]);
    let globs = gs::vecs(gs::tuples!(paths(3), suffixes)).max_size(5);
    let mut globs: Vec<String> = tc
        .draw(globs)
        .into_iter()
        .map(|(start, suffix)| {
            let start = str::from_utf8(start.as_bytes()).expect("path is UTF-8");
            [start, suffix]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    if tc.draw(gs::booleans()) {
        // <llm-prose>
        // These match nothing and force the globs to be split across batches.
        // </llm-prose>
        let long = "**/".to_owned() + &"z".repeat(MAX_BATCH_LEN / 2);
        globs.splice(0..0, [long.clone(), long.clone()]);
        globs.push(long);
    }
    let options = Options {
        case: CaseSensitivity::Sensitive,
        include_dotfiles: false,
        no_escape: false,
    };
    let compile = |glob: &String| {
        let text = GlobText::new(glob.as_bytes(), options)?;
        text.compile()
    };
    let patterns: Result<Vec<_>, _> = globs.iter().map(compile).collect();
    let mut patterns = patterns.expect("the globs are short");
    let caller = Caller::internal();
    let limits = SearchLimits::new(&caller);
    let mut matches = |path: &RelPath| {
        patterns.iter_mut().any(|pattern: &mut Glob| {
            pattern.matches(path.as_bytes(), &limits).expect("nobody leaves")
        })
    };
    let expected = tree.existing.keys().filter(|path| matches(path)).cloned();
    let globs = globs.iter().map(|glob| Value::text(glob.as_str())).collect();
    let spec = object([("glob", Value::Array(globs))]);
    assert_eq!(tree.find(&spec, None), expected.collect());
}
