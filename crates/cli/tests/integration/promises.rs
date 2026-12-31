// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use hegel::{TestCase, generators as gs};
use rustix::process::geteuid;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, FileTimes},
    io::{self, Write},
    iter,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::mpsc::{self, TryRecvError},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
enum Step {
    Write { path: PathBuf, size: usize },
    MakeDir(PathBuf),
    Link(PathBuf),
    Remove(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
    SetMode { path: PathBuf, mode: u32 },
}

impl Step {
    fn run(&self, root: &Path) {
        let _ = match self {
            Self::Write { path, size } => fs::write(root.join(path), "x".repeat(*size)),
            Self::MakeDir(path) => fs::create_dir(root.join(path)),
            Self::Link(path) => symlink("target", root.join(path)),
            Self::Remove(path) => fs::remove_file(root.join(path))
                .or_else(|_| fs::remove_dir_all(root.join(path))),
            Self::Rename { from, to } => fs::rename(root.join(from), root.join(to)),
            Self::SetMode { path, mode } => {
                fs::set_permissions(root.join(path), fs::Permissions::from_mode(*mode))
            }
        };
    }
}

#[hegel::composite]
fn paths(tc: &TestCase) -> PathBuf {
    // <llm-prose>
    // We limit this to six paths so the same path is often deleted and recreated.
    // </llm-prose>
    let names = gs::sampled_from(vec!["a", "b.c"]);
    tc.draw(gs::vecs(names).min_size(1).max_size(2)).into_iter().collect()
}

#[hegel::composite]
fn sizes(tc: &TestCase) -> usize {
    tc.draw(gs::sampled_from(vec![0, 1, 5, 6]))
}

#[hegel::composite]
fn steps(tc: &TestCase) -> Step {
    match tc.draw(gs::integers::<u8>().max_value(11)) {
        0..=3 => Step::Write { path: tc.draw(paths()), size: tc.draw(sizes()) },
        4 | 5 => Step::MakeDir(tc.draw(paths())),
        6 => Step::Link(tc.draw(paths())),
        7 | 8 => Step::Remove(tc.draw(paths())),
        9 => Step::Rename { from: tc.draw(paths()), to: tc.draw(paths()) },
        _ => Step::SetMode {
            path: tc.draw(paths()),
            mode: tc.draw(gs::sampled_from(vec![0, 0o755])),
        },
    }
}

type Files = BTreeMap<FileName, FileInfo>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileInfo {
    kind: FileKind,
    size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    File,
    Dir,
    Symlink,
}

impl FileKind {
    fn from_letter(letter: &str) -> Self {
        match letter {
            "f" => Self::File,
            "d" => Self::Dir,
            "l" => Self::Symlink,
            _ => panic!("the test only creates files, directories and symlinks"),
        }
    }

    fn letter(self) -> &'static str {
        match self {
            Self::File => "f",
            Self::Dir => "d",
            Self::Symlink => "l",
        }
    }
}

#[derive(Clone, Debug)]
enum Filter {
    True,
    Name(&'static str),
    Suffix(&'static str),
    Type(FileKind),
    Size(&'static str, u64),
    Empty,
    AllOf(Vec<Self>),
    AnyOf(Vec<Self>),
    Not(Box<Self>),
}

// <llm-prose>
/// The daemon doesn't keep old sizes and doesn't always know old kinds.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
struct Known {
    kind: Option<FileKind>,
    size: Option<u64>,
}

impl From<&FileInfo> for Known {
    fn from(info: &FileInfo) -> Self {
        Self { kind: Some(info.kind), size: Some(info.size) }
    }
}

impl Filter {
    fn to_json(&self) -> Value {
        let join = |operator: &str, terms: &[Self]| {
            let terms = terms.iter().map(Self::to_json);
            iter::once(json!(operator)).chain(terms).collect()
        };
        match self {
            Self::True => json!("true"),
            Self::Name(name) => json!(["name", name, "wholename"]),
            Self::Suffix(suffix) => json!(["suffix", suffix]),
            Self::Type(kind) => json!(["type", kind.letter()]),
            Self::Size(operator, operand) => json!(["size", operator, operand]),
            Self::Empty => json!("empty"),
            Self::AllOf(terms) => join("allof", terms),
            Self::AnyOf(terms) => join("anyof", terms),
            Self::Not(term) => json!(["not", term.to_json()]),
        }
    }

    fn matches(&self, name: &str, known: Known) -> Option<bool> {
        match self {
            Self::True => Some(true),
            Self::Name(wanted) => Some(name == *wanted),
            Self::Suffix(suffix) => Some(name.ends_with(&format!(".{suffix}"))),
            Self::Type(kind) => known.kind.map(|known| known == *kind),
            Self::Size(operator, operand) => known.size.map(|size| match *operator {
                "eq" => size == *operand,
                "ne" => size != *operand,
                "gt" => size > *operand,
                "ge" => size >= *operand,
                "lt" => size < *operand,
                "le" => size <= *operand,
                _ => panic!("the test doesn't use {operator}"),
            }),
            Self::Empty => {
                let (kind, size) = known.kind.zip(known.size)?;
                Some(size == 0 && kind != FileKind::Symlink)
            }
            Self::AllOf(terms) => {
                let terms = terms.iter().map(|term| term.matches(name, known));
                terms.min_by_key(|truth| rank(*truth)).unwrap_or(Some(true))
            }
            Self::AnyOf(terms) => {
                let terms = terms.iter().map(|term| term.matches(name, known));
                terms.max_by_key(|truth| rank(*truth)).unwrap_or(Some(false))
            }
            Self::Not(term) => term.matches(name, known).map(|matches| !matches),
        }
    }
}

fn rank(truth: Option<bool>) -> u8 {
    match truth {
        Some(false) => 0,
        None => 1,
        Some(true) => 2,
    }
}

#[hegel::composite]
fn filters(tc: &TestCase, depth: u8) -> Filter {
    let last = if depth == 0 { 7 } else { 13 };
    let terms =
        |tc: &TestCase| tc.draw(gs::vecs(filters(depth - 1)).min_size(1).max_size(3));
    match tc.draw(gs::integers::<u8>().max_value(last)) {
        0 => Filter::Name(tc.draw(gs::sampled_from(vec!["a", "b.c"]))),
        1 => Filter::Suffix("c"),
        2 | 3 => {
            let kinds = vec![FileKind::File, FileKind::Dir, FileKind::Symlink];
            Filter::Type(tc.draw(gs::sampled_from(kinds)))
        }
        4..=6 => {
            let operators = vec!["eq", "ne", "gt", "ge", "lt", "le"];
            let operand = tc.draw(gs::sampled_from(vec![0, 1, 5, 6]));
            Filter::Size(tc.draw(gs::sampled_from(operators)), operand)
        }
        7 => Filter::Empty,
        8 | 9 => Filter::Not(Box::new(tc.draw(filters(depth - 1)))),
        10 | 11 => Filter::AnyOf(terms(tc)),
        _ => Filter::AllOf(terms(tc)),
    }
}

struct Earlier {
    clock: Value,
    results: Vec<Files>,
}

fn walk(root: &Path, dir: &Path, found: &mut Files) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // <llm-prose>
        // The daemon reports files in a directory it can't list as removed, so we skip
        // them too.
        // </llm-prose>
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return,
        Err(error) => panic!("nothing else is running: {error}"),
    };
    for entry in entries {
        let path = entry.expect("entry is readable").path();
        let metadata = fs::symlink_metadata(&path).expect("nothing else is running");
        let file_type = metadata.file_type();
        let kind = if file_type.is_dir() {
            FileKind::Dir
        } else if file_type.is_symlink() {
            FileKind::Symlink
        } else {
            FileKind::File
        };
        let name = path.strip_prefix(root).expect("path is below the root");
        let name = FileName::from(name.to_str().expect("name is UTF-8"));
        found.insert(name, FileInfo { kind, size: metadata.len() });
        if file_type.is_dir() {
            walk(root, &path, found);
        }
    }
}

fn fold(old: &Files, answer: &Value) -> Files {
    let mut files = if is_fresh(answer) { Files::new() } else { old.clone() };
    for file in answer["files"].as_array().expect("files is a list") {
        let name = file["name"].as_str().expect("name is a string");
        let name = FileName::from(name);
        if file["exists"] == json!(true) {
            let kind = file["type"].as_str().expect("type is a string");
            let kind = FileKind::from_letter(kind);
            let size = file["size"].as_u64().expect("size is a number");
            files.insert(name, FileInfo { kind, size });
        } else {
            files.remove(&name);
        }
    }
    files
}

// <llm-prose>
// Checks P1 and P2 of `docs/design.md`.
// </llm-prose>
#[hegel::test(test_cases = 200)]
fn queries_are_fresh_and_deltas_fold(tc: TestCase) {
    let mut chosen = vec![Filter::True];
    chosen.extend(tc.draw(gs::vecs(filters(2)).min_size(4).max_size(4)));
    thread_local! {
        static DAEMON: Daemon = Daemon::start();
    }
    let mut client = DAEMON.with(Daemon::connect);
    let mut sync_client = DAEMON.with(Daemon::connect);
    let root = watched_root(&mut client);
    let fields = json!(["name", "exists", "type", "size"]);
    // <llm-prose>
    // Each round syncs via `clock` and nothing changes the tree afterward, so skipping
    // the sync with `sync_timeout: 0` is safe here.
    // </llm-prose>
    let mut query = |filter: &Filter, since: Option<&Value>| {
        let expression = filter.to_json();
        let mut query =
            json!({"expression": expression, "fields": fields, "sync_timeout": 0});
        if let Some(since) = since {
            query["since"] = since.clone();
        }
        client.query(&root, &query)
    };
    let mut history: Vec<Earlier> = Vec::new();
    for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(5)) {
        for step in tc.draw(gs::vecs(steps()).max_size(6)) {
            step.run(&root);
        }
        let mut expected = Files::new();
        walk(&root, &root, &mut expected);
        if tc.draw(gs::integers::<u8>().max_value(4)) == 0 {
            // <llm-prose>
            // Dropping remembered deletions here makes some of the queries below return a
            // complete list.
            // </llm-prose>
            let answer = sync_client.send(&json!(["debug-ageout", root, 0]));
            assert_eq!(answer["ageout"], json!(true), "{answer}");
        }
        let answer = sync_client.send(&json!(["clock", root, {"sync_timeout": 60_000}]));
        assert_eq!(answer.get("error"), None, "{answer}");
        let full = query(&Filter::True, None);
        assert_eq!(fold(&Files::new(), &full), expected);

        let results: Vec<Files> = chosen
            .iter()
            .map(|filter| {
                let matching = expected.iter().filter(|(name, info)| {
                    filter.matches(&name.0, Known::from(*info)) == Some(true)
                });
                matching.map(|(name, info)| (name.clone(), info.clone())).collect()
            })
            .collect();
        for (filter, expected) in chosen.iter().zip(&results) {
            assert_eq!(
                fold(&Files::new(), &query(filter, None)),
                *expected,
                "{filter:?}"
            );
        }
        for Earlier { clock, results: old_results } in &history {
            for ((filter, old), new) in chosen.iter().zip(old_results).zip(&results) {
                let delta = query(filter, Some(clock));
                assert_eq!(&fold(old, &delta), new, "{filter:?} since {clock}: {delta}");
            }
        }
        history.push(Earlier { clock: full["clock"].clone(), results });
    }
    // <llm-prose>
    // Dropping `root` can't delete mode-0 directories, so we restore permissions top-down
    // first. A rename can still nest a mode-0 directory deeper than two levels, leaving
    // it behind.
    // </llm-prose>
    for path in ["a", "b.c", "a/a", "a/b.c", "b.c/a", "b.c/b.c"] {
        Step::SetMode { path: path.into(), mode: 0o755 }.run(&root);
    }
}

#[derive(Clone, Copy, Debug)]
enum History {
    Written,
    New,
    Replaced,
}

#[hegel::test(test_cases = 1000)]
fn a_path_is_only_listed_as_gone_if_it_could_have_matched(tc: TestCase) {
    thread_local! {
        static DAEMON: Daemon = Daemon::start();
    }
    let mut client = DAEMON.with(Daemon::connect);
    let root = watched_root(&mut client);
    let filter = tc.draw(filters(2));
    let write = |name: &str, size: usize| {
        Step::Write { path: name.into(), size }.run(&root);
    };
    let histories = [
        ("a", History::Written),
        ("b.c", History::New),
        ("replaced", History::Replaced),
        ("replaced.c", History::Replaced),
    ];
    for (name, history) in histories {
        match history {
            History::Written => write(name, tc.draw(sizes())),
            History::New => {}
            History::Replaced => symlink("x", root.join(name)).expect("it's new"),
        }
    }
    let clock = client.query(&root, &json!({}))["clock"].clone();
    // <llm-prose>
    // Syncing here makes the daemon see `replaced.c` gone, but not `replaced`.
    // </llm-prose>
    fs::remove_file(root.join("replaced.c")).expect("file removed");
    client.query(&root, &json!({}));
    fs::remove_file(root.join("replaced")).expect("file removed");
    let mut expected = BTreeMap::new();
    for (name, history) in histories {
        let size = tc.draw(sizes());
        write(name, size);
        let now = Known { kind: Some(FileKind::File), size: Some(size as u64) };
        let could_have_matched = match history {
            History::Written => {
                let earlier = Known { kind: Some(FileKind::File), size: None };
                filter.matches(name, earlier) != Some(false)
            }
            History::New => false,
            History::Replaced => {
                filter.matches(name, Known { kind: None, size: None }) != Some(false)
            }
        };
        if filter.matches(name, now) == Some(true) {
            expected.insert(FileName::from(name), true);
        } else if could_have_matched {
            expected.insert(FileName::from(name), false);
        }
    }
    let query = json!({
        "since": clock,
        "expression": filter.to_json(),
        "fields": ["name", "exists"],
    });
    let answer = client.query(&root, &query);
    assert_eq!(reported_existence(&answer), expected, "{filter:?}: {answer}");
}

#[test]
fn a_write_is_reported_even_if_size_and_mtime_are_the_same() {
    let (_daemon, mut client, root) = start_watching();
    let path = root.join("file");
    fs::write(&path, "one").expect("file written");
    let mtime = fs::metadata(&path).and_then(|m| m.modified()).expect("file exists");
    let fields = json!(["name", "content.sha1hex"]);
    let mut clock = client.query(&root, &json!({"fields": fields}))["clock"].clone();
    for contents in ["two", "six"] {
        fs::write(&path, contents).expect("file written");
        File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_times(FileTimes::new().set_modified(mtime)))
            .expect("time set");
        let answer = client.query(&root, &json!({"since": clock, "fields": fields}));
        assert_eq!(answer["files"][0]["name"], json!("file"), "{answer}");
        assert_eq!(answer["files"].as_array().map(Vec::len), Some(1), "{answer}");
        let expected = sha1_of(contents.as_bytes());
        assert_eq!(answer["files"][0]["content.sha1hex"], json!(expected), "{answer}");
        clock = answer["clock"].clone();
    }
}

#[test]
fn a_directory_that_cant_be_read_is_reported_until_it_can_be() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let (_daemon, mut client, root) = start_watching();
    let secret = root.join("secret");
    fs::create_dir(&secret).expect("directory created");
    fs::write(secret.join("file"), "").expect("file written");
    let query = json!({"fields": ["name"]});
    assert_eq!(names(&client.query(&root, &query)), set(&["secret", "secret/file"]));

    set_mode(&secret, 0);
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&["secret"]));
    let warning = answer["warning"].as_str().expect("there is a warning");
    let opendir = format!("opendir({}) -> ", secret.display());
    assert!(warning.contains(&opendir), "{warning}");

    // <llm-prose>
    // Mode `0o444` allows listing `secret`, while `lstat` on its entries fails. The files
    // are still there, so the warning must not call them deleted.
    // </llm-prose>
    set_mode(&secret, 0o444);
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&["secret", "secret/file"]));
    let warning = answer["warning"].as_str().expect("there is a warning");
    let lstat = format!("lstat({}) -> ", secret.join("file").display());
    assert!(warning.contains(&lstat), "{warning}");
    assert!(!warning.contains("deleted"), "{warning}");

    set_mode(&secret, 0o755);
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&["secret", "secret/file"]));
    assert_eq!(answer.get("warning"), None);
}

// <llm-prose>
// Once `secret` is readable again, the client must hear about both files because it may
// have seen them since.
// </llm-prose>
#[test]
fn a_client_hears_what_became_of_a_file_that_couldnt_be_read() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let (_daemon, mut client, root) = start_watching();
    let secret = root.join("secret");
    fs::create_dir(&secret).expect("directory created");
    for name in ["kept", "removed"] {
        fs::write(secret.join(name), "").expect("file written");
    }
    let mut changes_since = |clock: Option<&Value>| {
        let mut query = json!({
            "expression": ["type", "f"], "fields": ["name", "exists"],
        });
        if let Some(clock) = clock {
            query["since"] = clock.clone();
        }
        client.query(&root, &query)
    };
    let first = changes_since(None);
    let both = |exists| existence(&[("secret/kept", exists), ("secret/removed", exists)]);
    assert_eq!(reported_existence(&first), both(true));

    // <llm-prose>
    // Mode `0o300` blocks listing `secret` while still allowing deletions inside it.
    // </llm-prose>
    set_mode(&secret, 0o300);
    let unreadable = changes_since(Some(&first["clock"]));
    assert_eq!(reported_existence(&unreadable), both(false));

    fs::remove_file(secret.join("removed")).expect("file removed");
    set_mode(&secret, 0o755);
    let readable = changes_since(Some(&unreadable["clock"]));
    let expected = existence(&[("secret/kept", true), ("secret/removed", false)]);
    assert_eq!(reported_existence(&readable), expected);
}

#[test]
fn a_subscription_hears_about_a_directory_that_cant_be_read() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let (_daemon, mut client, root) = start_watching();
    let secret = root.join("secret");
    fs::create_dir(&secret).expect("directory created");
    // <llm-prose>
    // Nothing here ends in `.c`, yet the subscriber must hear when `secret` becomes
    // unreadable (it could hold one) and when it is readable again.
    // </llm-prose>
    let query = json!({"expression": ["suffix", "c"], "fields": ["name"]});
    let first = client.subscribe(&root, "s", &query);
    assert_eq!(first["files"], json!([]));
    assert_eq!(first.get("warning"), None, "{first}");

    set_mode(&secret, 0);
    let message = client.receive();
    let expected = format!(
        "opendir({}) -> Permission denied (os error 13). Marking this portion of the tree \
         deleted",
        secret.display()
    );
    assert_eq!(message["warning"], json!(expected), "{message}");
    assert_eq!(message["files"], json!([]));

    set_mode(&secret, 0o700);
    let message = client.receive();
    assert_eq!(message.get("warning"), None, "{message}");
    assert_eq!(message["files"], json!([]));
}

#[test]
fn an_unreadable_ignored_directory_is_no_problem() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"ignore_dirs": ["build"]}));
    let unreadable = |name: &str| {
        let path = root.join(name);
        fs::create_dir(&path).expect("directory created");
        set_mode(&path, 0);
        path
    };
    let ignored = unreadable("build");
    let answer = client.query(&root, &json!({}));
    assert_eq!(answer.get("warning"), None, "{answer}");

    // <llm-prose>
    // Warnings name at most 10 unreadable paths and count the rest, so 12 leaves 2 extra.
    // If ignored `build` were counted, it would be 3.
    // </llm-prose>
    let reported: Vec<_> = (0..12).map(|n| unreadable(&n.to_string())).collect();
    let answer = client.query(&root, &json!({}));
    let warning = answer["warning"].as_str().expect("there is a warning");
    assert!(warning.ends_with("\n2 more paths can't be read"), "{warning}");
    // <llm-prose>
    // Dropping `root` can't delete mode-0 directories and ignores the error.
    // </llm-prose>
    for path in reported.into_iter().chain([ignored]) {
        fs::remove_dir(path).expect("directory removed");
    }
}

fn rows_by_name(answer: &Value) -> BTreeMap<&str, &Value> {
    let files = answer["files"].as_array().expect("files is a list");
    files
        .iter()
        .map(|file| (file["name"].as_str().expect("it has a name"), file))
        .collect()
}

// <llm-prose>
// To verify that a hash or symlink's target matches the reported metadata, each path's
// contents are determined by another field:
//
// - At size 3, `log` contains `xxx` and `link` points to `xxx`.
// - At an mtime of 1,003 seconds, `same-size` contains `1003`.
// </llm-prose>
#[test]
fn contents_belong_to_the_reported_version() {
    let (_daemon, mut client, root) = start_watching();
    let mut log = File::create(root.join("log")).expect("file created");
    let replace = |name: &str| {
        fs::rename(root.join("temporary"), root.join(name)).expect("file renamed");
    };
    let replace_link = |len: usize| {
        symlink("x".repeat(len), root.join("temporary")).expect("symlink created");
        replace("link");
    };
    let replace_same_size = |seconds: u64| {
        let mtime = UNIX_EPOCH + Duration::from_secs(seconds);
        let mut file = File::create(root.join("temporary")).expect("file created");
        file.write_all(seconds.to_string().as_bytes()).expect("file written");
        file.set_times(FileTimes::new().set_modified(mtime)).expect("time set");
        replace("same-size");
    };
    replace_link(1);
    replace_same_size(1001);
    let query = json!({
        "expression": ["name", ["log", "link", "same-size"]],
        "fields": ["name", "size", "mtime", "content.sha1hex", "symlink_target"],
    });
    let count_errors = |answer: &Value| {
        let rows = rows_by_name(answer);
        assert!(rows.keys().eq(["link", "log", "same-size"].iter()), "{answer}");
        let mut errors = 0;
        for (name, file) in rows {
            let size = file["size"].as_u64().expect("size is a number");
            let text = "x".repeat(usize::try_from(size).expect("the file is small"));
            let (actual, expected) = match name {
                "log" => (&file["content.sha1hex"], sha1_of(text.as_bytes())),
                "link" => (&file["symlink_target"], text),
                _ => {
                    let contents = file["mtime"].to_string();
                    (&file["content.sha1hex"], sha1_of(contents.as_bytes()))
                }
            };
            if actual.get("error").is_some() {
                errors += 1;
            } else {
                assert_eq!(*actual, json!(expected), "{file}");
            }
        }
        errors
    };
    thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            for (len, seconds) in (1..=50).zip(1001..=1050).cycle() {
                if stopped.try_recv() == Err(TryRecvError::Disconnected) {
                    return;
                }
                log.write_all(b"x").expect("file written");
                replace_link(len);
                replace_same_size(seconds);
            }
        });
        for _ in 0..300 {
            // <llm-prose>
            // While the files keep changing, reading a hash or symlink's target can
            // return an error, so we ignore the error count.
            // </llm-prose>
            count_errors(&client.query(&root, &query));
        }
        drop(stop);
    });
    let answer = client.query(&root, &query);
    assert_eq!(count_errors(&answer), 0, "{answer}");
    let rows = rows_by_name(&answer);
    for name in ["log", "same-size"] {
        let contents = fs::read(root.join(name)).expect("the file can be read");
        assert_eq!(rows[name]["content.sha1hex"], json!(sha1_of(&contents)), "{answer}");
    }
    let target = fs::read_link(root.join("link")).expect("it is a symlink");
    assert_eq!(rows["link"]["symlink_target"], json!(target), "{answer}");
}

#[test]
fn a_file_that_changed_twice_can_stop_matching() {
    let (_daemon, mut client, root) = start_watching();
    fs::write(root.join("file"), "123456789").expect("file written");
    let clock = client.query(&root, &json!({}))["clock"].clone();
    // <llm-prose>
    // The daemon doesn't keep old sizes, so writing twice catches an implementation that
    // checks only the previous size (`1`) for `size > 5`.
    // </llm-prose>
    for contents in ["1", ""] {
        fs::write(root.join("file"), contents).expect("file written");
        client.query(&root, &json!({}));
    }
    let lost = json!([{"name": "file", "exists": false}]);
    for (expression, fields, expected) in [
        (json!(["size", "gt", 5]), json!(["name", "exists"]), &lost),
        (json!(["not", "empty"]), json!(["name", "exists"]), &lost),
        // <llm-prose>
        // The next two cases must omit `file`:
        //
        // - Without the `exists` field, the client would treat a listed file as a match.
        // - The `exists` term asks only for existing files, and the daemon could only
        //   list `file` as `exists: false`.
        // </llm-prose>
        (json!(["size", "gt", 5]), json!(["name", "size"]), &json!([])),
        (
            json!(["allof", ["size", "gt", 5], ["exists"]]),
            json!(["name", "exists"]),
            &json!([]),
        ),
    ] {
        let query = json!({"expression": expression, "fields": fields, "since": clock});
        let answer = client.query(&root, &query);
        assert_eq!(answer["files"], *expected, "{expression} {fields}");
    }
}

#[test]
fn a_since_from_before_a_forgotten_deletion_gets_everything() {
    let (_daemon, mut client, root) = start_watching();
    for name in ["kept", "removed"] {
        fs::write(root.join(name), "").expect("file written");
    }
    let clock = client.query(&root, &json!({}))["clock"].clone();
    client.subscribe(&root, "s", &json!({"fields": ["name"]}));
    client.set_paused("s", true);
    fs::remove_file(root.join("removed")).expect("file removed");
    client.query(&root, &json!({}));
    let answer = client.send(&json!(["debug-ageout", root, 0]));
    assert_eq!(answer["ageout"], json!(true), "{answer}");
    for since in [clock, json!(1)] {
        let answer = client.query(&root, &json!({"since": since, "fields": ["name"]}));
        assert!(is_fresh(&answer), "{since}: {answer}");
        assert_eq!(names(&answer), set(&["kept"]), "{since}");
    }
    client.set_paused("s", false);
    let message = client.receive();
    assert!(is_fresh(&message), "{message}");
    assert_eq!(names(&message), set(&["kept"]));
}

#[test]
fn many_deletions_arent_all_remembered() {
    let (_daemon, mut client, root) = start_watching();
    let dir = root.join("dir");
    fs::create_dir(&dir).expect("directory created");
    // <llm-prose>
    // The daemon remembers at most 10,000 deletions (or the number of remaining paths, if
    // larger), so 10,100 exceeds that limit.
    // </llm-prose>
    for number in 0..10_100 {
        fs::write(dir.join(number.to_string()), "").expect("file written");
    }
    let query = json!({"since": "n:cursor", "fields": ["name"]});
    let clock = client.query(&root, &query)["clock"].clone();
    fs::remove_dir_all(&dir).expect("directory deleted");
    client.query(&root, &json!({}));
    for since in [clock, json!(1), json!("n:cursor")] {
        let answer = client.query(&root, &json!({"since": since, "fields": ["name"]}));
        assert!(is_fresh(&answer), "{since}");
        assert_eq!(names(&answer), set(&[]), "{since}");
    }
}

// <llm-prose>
// A client using `sync_timeout: 0` before the first sync can receive `{era}:0` as its
// clock.
// </llm-prose>
#[test]
fn a_since_from_before_the_first_sync_gets_a_fresh_answer() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    fs::write(root.join("gone"), "").expect("file written");
    let time = SystemTime::now().duration_since(UNIX_EPOCH).expect("it's after 1970");
    fs::remove_file(root.join("gone")).expect("file removed");
    watch(&mut client, &root);
    let answer = client.query(&root, &json!({"since": time.as_secs()}));
    assert!(is_fresh(&answer), "{answer}");
    let clock = answer["clock"].as_str().expect("the clock is a string");
    let (era, _) = clock.rsplit_once(':').expect("a clock ends with its tick");
    let unsynced = client.query(&root, &json!({"since": format!("{era}:0")}));
    assert!(is_fresh(&unsynced), "{unsynced}");
    let quiet = client.query(&root, &json!({"since": clock}));
    assert!(!is_fresh(&quiet), "{quiet}");
}

#[test]
fn old_deletions_are_forgotten_by_themselves() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let config = json!({"gc_interval_seconds": 1, "gc_age_seconds": 0});
    let root = configured_root(&mut client, &config);
    fs::write(root.join("file"), "").expect("file written");
    let clock = client.query(&root, &json!({}))["clock"].clone();
    fs::remove_file(root.join("file")).expect("file removed");
    wait_until(RECEIVE_TIMEOUT, "the deletion is forgotten after a second", || {
        is_fresh(&client.query(&root, &json!({"since": clock})))
    });
}
