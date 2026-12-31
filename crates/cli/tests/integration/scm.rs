// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use hegel::{TestCase, generators as gs};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap, env, fs, path::Path, process::Command, sync::mpsc, thread,
};
use tempfile::TempDir;

fn commit(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn init(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "core.excludesFile", "/dev/null"]);
    for name in ["a", "b", "c"] {
        fs::write(root.join(name), name).expect("file written");
    }
    commit(root, "one")
}

fn all_files() -> Value {
    json!(["allof", ["type", "f"], ["not", ["dirname", ".git"]]])
}

fn since_main() -> Value {
    json!({"scm": {"mergebase-with": "main"}})
}

fn query_since(client: &mut Client, root: &Path, since: &Value) -> Value {
    let query = json!({
        "since": since, "expression": all_files(), "fields": ["name", "exists"],
    });
    client.query(root, &query)
}

fn write(root: &Path, name: &str, contents: &str) {
    fs::write(root.join(name), contents).expect("file written");
}

#[test]
fn a_query_lists_what_differs_from_the_merge_base() {
    let (_daemon, mut client, root) = start_watching();
    let first = init(&root);
    git(&root, &["switch", "-q", "-c", "work"]);
    write(&root, "a", "changed");
    write(&root, "untracked", "");
    git(&root, &["mv", "b", "renamed"]);

    let answer = query_since(&mut client, &root, &since_main());
    let differing = [("a", true), ("b", false), ("renamed", true), ("untracked", true)];
    assert_eq!(reported_existence(&answer), existence(&differing), "{answer}");
    assert!(is_fresh(&answer), "the query has no clock: {answer}");
    let scm = json!({"mergebase": first, "mergebase-with": "main"});
    assert_eq!(answer["clock"]["scm"], scm, "{answer}");

    write(&root, "c", "changed");
    let answer = query_since(&mut client, &root, &answer["clock"]);
    let changed = reported_existence(&answer);
    assert_eq!(changed.get(&"c".into()), Some(&true), "{answer}");
    assert_eq!(answer["clock"]["scm"], scm, "{answer}");
    let quiet = query_since(&mut client, &root, &answer["clock"]);
    assert_eq!([&answer, &quiet].map(is_fresh), [false, false]);
    assert_eq!(changed, existence(&[("c", true)]), "{answer}");
    assert_eq!(quiet["files"], json!([]), "{quiet}");

    commit(&root, "mine");
    git(&root, &["switch", "-q", "main"]);
    for index in 0..50 {
        write(&root, &format!("theirs{index}"), "");
    }
    let second = commit(&root, "theirs");
    git(&root, &["switch", "-q", "work"]);
    git(&root, &["rebase", "-q", "main"]);
    let answer = query_since(&mut client, &root, &quiet["clock"]);
    assert_eq!(answer["clock"]["scm"]["mergebase"], json!(second), "{answer}");
    assert!(!is_fresh(&answer), "{answer}");
    let mut differing = existence(&differing);
    differing.extend(existence(&[("c", true)]));
    assert_eq!(reported_existence(&answer), differing, "{answer}");
}

// <llm-prose>
// The comparison can't tell that this is a repository, because the daemon hides `.jj`'s
// contents.
// </llm-prose>
#[test]
fn the_directory_of_jj_isnt_new() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    fs::create_dir_all(root.join(".jj/repo/store")).expect("directories created");
    write(&root, ".jj/.gitignore", "/*\n");
    write(&root, "new", "");
    let query = json!({"since": since_main(), "fields": ["name"]});
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&["new"]), "{answer}");
}

#[test]
fn an_ordinary_file_called_jj_is_new() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    write(&root, ".jj", "");
    let query = json!({"since": since_main(), "fields": ["name"]});
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&[".jj"]), "{answer}");
}

#[test]
fn an_unknown_clock_with_the_same_merge_base_gives_everything() {
    let (_daemon, mut client, root) = start_watching();
    let base = init(&root);
    let scm = json!({"mergebase": base, "mergebase-with": "main"});
    let since = json!({"clock": "c:1:2:3:4", "scm": scm});
    let answer = query_since(&mut client, &root, &since);
    assert!(is_fresh(&answer), "{answer}");
    let all = [("a", true), ("b", true), ("c", true)];
    assert_eq!(reported_existence(&answer), existence(&all), "{answer}");
}

#[test]
fn a_file_that_became_a_directory_is_gone_for_a_query_about_files() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    fs::remove_file(root.join("a")).expect("file removed");
    fs::create_dir(root.join("a")).expect("directory created");
    let answer = query_since(&mut client, &root, &since_main());
    assert_eq!(reported_existence(&answer), existence(&[("a", false)]), "{answer}");
}

#[test]
fn a_file_that_was_deleted_before_the_watch_is_listed() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    init(&root);
    fs::remove_file(root.join("a")).expect("file removed");
    watch(&mut client, &root);
    let answer = query_since(&mut client, &root, &since_main());
    assert_eq!(reported_existence(&answer), existence(&[("a", false)]), "{answer}");
}

#[test]
fn the_daemon_can_be_started_from_a_hook_of_another_repository() {
    let other = temp_root();
    init(&other);
    commit(&other, "two");
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.env("GIT_DIR", other.join(".git")).env("GIT_WORK_TREE", &*other);
    let daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let first = init(&root);
    let answer = query_since(&mut client, &root, &since_main());
    assert_eq!(answer["clock"]["scm"]["mergebase"], json!(first), "{answer}");
}

const IN_A_HOOK: &str = "WATCHY_TEST_IN_A_HOOK";

#[test]
fn the_tests_leave_the_repository_of_a_hook_alone() {
    if env::var_os(IN_A_HOOK).is_some() {
        init(&temp_root());
        return;
    }
    let other = temp_root();
    let commit = init(&other);
    let program = env::current_exe().expect("the test has a path");
    let again = Command::new(program)
        .args(["--exact", "--nocapture"])
        .arg("scm::the_tests_leave_the_repository_of_a_hook_alone")
        .env(IN_A_HOOK, "1")
        .env("GIT_DIR", other.join(".git"))
        .output()
        .expect("the test runs");
    let stdout = String::from_utf8_lossy(&again.stdout);
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    assert_eq!(git(&other, &["rev-parse", "HEAD"]), commit);
}

#[test]
fn variables_of_the_users_shell_dont_make_ignored_files_new() {
    for variable in [
        "GIT_GLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
        "GIT_LITERAL_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_TRACE",
        "GIT_TRACE2",
        "GIT_TRACE_SETUP",
    ] {
        let dir = TempDir::new().expect("directory created");
        let mut command = command(dir.path());
        command.env(variable, "1");
        let daemon = Daemon::start_with(dir, command);
        let mut client = daemon.connect();
        let root = watched_root(&mut client);
        write(&root, ".gitignore", "ignored");
        init(&root);
        write(&root, "ignored", "");
        let answer = query_since(&mut client, &root, &since_main());
        assert_eq!(answer["files"], json!([]), "{variable}: {answer}");
        assert_eq!(answer.get("warning"), None, "{variable}: {answer}");
    }
}

#[test]
fn questions_that_have_no_answer_are_errors() {
    let (_daemon, mut client, root) = start_watching();
    let query = |since: Value| json!(["query", root, {"since": since}]);
    let mut error = |since| {
        let answer = client.send(&query(since));
        answer["error"].as_str().map(str::to_owned).unwrap_or_else(|| answer.to_string())
    };
    let expected = "This root does not support SCM-aware queries.";
    assert!(error(since_main()).contains(expected));
    init(&root);
    for (scm, expected) in [
        (json!({"mergebase-with": "nothing"}), "no commit is called `nothing`"),
        (json!({"mergebase-with": ""}), "can't be empty"),
        (json!({"mergebase-with": 1}), "invalid value for 'since'"),
        (json!({}), "invalid value for 'since'"),
        (json!("main"), "invalid value for 'since'"),
        (
            json!({"mergebase-with": "main", "saved-state": {}}),
            "saved states aren't supported",
        ),
    ] {
        let error = error(json!({ "scm": scm }));
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn an_answer_has_the_warnings_of_the_comparison() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    fs::create_dir(root.join("sub")).expect("directory created");
    git(&root.join("sub"), &["init", "-q"]);
    let missing = "1".repeat(40);
    let entry = format!("160000,{missing},sub");
    git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&root, &["commit", "-q", "-m", "with a submodule"]);
    let answer = query_since(&mut client, &root, &since_main());
    assert_eq!(answer["files"], json!([]), "{answer}");
    let warning = answer["warning"].as_str().expect("there is a warning");
    assert!(warning.contains(&missing), "{warning}");
}

#[test]
fn a_subscription_hears_of_each_new_merge_base() {
    let (_daemon, mut client, root) = start_watching();
    let first = init(&root);
    git(&root, &["switch", "-q", "-c", "work"]);
    write(&root, "a", "changed");
    let query = json!({
        "since": since_main(), "expression": all_files(), "fields": ["name", "exists"],
    });
    let message = client.subscribe(&root, "work", &query);
    assert_eq!(reported_existence(&message), existence(&[("a", true)]), "{message}");
    assert_eq!(message["clock"]["scm"]["mergebase"], json!(first), "{message}");

    let base_of = |message: &Value| message["clock"]["scm"]["mergebase"].clone();
    write(&root, "new", "");
    let message = client.receive();
    assert_eq!(base_of(&message), json!(first), "{message}");
    assert_eq!(reported_existence(&message).get(&"new".into()), Some(&true), "{message}");

    let second = commit(&root, "two");
    git(&root, &["branch", "-f", "main", "work"]);
    write(&root, "last", "");
    let mut base = json!(first);
    client.receive_until(|message| {
        assert_eq!(message["since"]["scm"]["mergebase"], base, "{message}");
        base = base_of(message);
        assert!([json!(first), json!(second)].contains(&base), "{message}");
        let has_file = reported_existence(message).get(&"last".into()) == Some(&true);
        base == json!(second) && has_file
    });
}

#[test]
fn a_merge_base_that_moves_during_a_dropped_state_is_announced() {
    let (daemon, mut client, root) = start_watching();
    init(&root);
    write(&root, "a", "changed");
    let query = json!({
        "since": since_main(), "expression": all_files(), "fields": ["name"],
        "drop": ["rebase"],
    });
    client.subscribe(&root, "all", &query);
    let mut other = daemon.connect();
    let answer = other.send(&json!(["state-enter", root, "rebase"]));
    assert_eq!(answer["state-enter"], json!("rebase"), "{answer}");
    client.receive_until(|message| message["state-enter"] == json!("rebase"));
    let second = json!(commit(&root, "two"));
    let answer = other.send(&json!(["state-leave", root, "rebase"]));
    assert_eq!(answer["state-leave"], json!("rebase"), "{answer}");
    let base_of = |message: &Value| message["clock"]["scm"]["mergebase"].clone();
    client.receive_until(|message| {
        assert_ne!(base_of(message), second, "the state goes on: {message}");
        message["state-leave"] == json!("rebase")
    });
    client.receive_until(|message| base_of(message) == second);
}

#[test]
fn a_new_merge_base_is_announced_although_no_file_differs() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    write(&root, "a", "changed");
    let query = json!({
        "since": since_main(), "expression": all_files(), "fields": ["name"],
    });
    let message = client.subscribe(&root, "all", &query);
    assert_eq!(names(&message), set(&["a"]), "{message}");
    let second = commit(&root, "two");
    let message = client.receive();
    assert_eq!(message["clock"]["scm"]["mergebase"], json!(second), "{message}");
    assert_eq!(message["files"], json!([]), "{message}");
}

#[test]
fn a_subscription_goes_on_if_its_branch_is_deleted() {
    let (_daemon, mut client, root) = start_watching();
    init(&root);
    git(&root, &["switch", "-q", "-c", "work"]);
    let query = json!({
        "since": since_main(), "expression": all_files(), "fields": ["name"],
    });
    let first = client.subscribe(&root, "all", &query);
    git(&root, &["branch", "-q", "-D", "main"]);
    for name in ["new", "later"] {
        write(&root, name, "");
        let message = client.receive_until(|message| message["files"] != json!([]));
        assert_eq!(message["files"], json!([name]), "{message}");
        assert_eq!(message["clock"]["scm"], first["clock"]["scm"], "{message}");
        let warning = message["warning"].as_str().expect("there is a warning");
        assert!(warning.contains("no commit is called `main`"), "{message}");
    }
}

// <llm-prose>
/// Writing a Git command name to `hang` in the returned directory makes the daemon's
/// `git` create `hangs` and never exit. Writing one to `fail` makes that command fail.
// </llm-prose>
fn start_with_git_that_can_fail() -> (Daemon, TempDir) {
    let programs = TempDir::new().expect("directory created");
    let path = env::var("PATH").expect("the path is UTF-8");
    let script = format!(
        "#!/bin/sh\n\
         is_told_to() {{\n\
         [ -e \"{dir}/$1\" ] && case \"$2\" in *\" $(cat \"{dir}/$1\") \"*) ;; *) false;; esac\n\
         }}\n\
         if is_told_to hang \" $* \"; then touch '{dir}/hangs'; exec sleep 1000; fi\n\
         if is_told_to fail \" $* \"; then echo 'told to fail' >&2; exit 1; fi\n\
         PATH='{path}' exec git \"$@\"\n",
        dir = programs.path().display()
    );
    let git = programs.path().join("git");
    fs::write(&git, script).expect("file written");
    set_mode(&git, 0o755);
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.env("PATH", format!("{}:{path}", programs.path().display()));
    (Daemon::start_with(dir, command), programs)
}

fn wait_until_git_hangs(programs: &TempDir) {
    let hangs = programs.path().join("hangs");
    wait_until(RECEIVE_TIMEOUT, "the daemon runs the command that hangs", || {
        hangs.exists()
    });
}

// <llm-prose>
// `rev-parse` runs while looking up the merge base, and `ls-tree` runs during a
// comparison.
// </llm-prose>
#[test]
fn a_subscription_that_waits_for_git_hears_why_its_watch_has_ended() {
    for command in ["rev-parse", "ls-tree"] {
        let (daemon, programs) = start_with_git_that_can_fail();
        let mut client = daemon.connect();
        let root = watched_root(&mut client);
        init(&root);
        write(&root, "a", "changed");
        let query = json!({"since": since_main(), "fields": ["name"]});
        client.subscribe(&root, "all", &query);
        write(programs.path(), "hang", command);
        commit(&root, "two");
        wait_until_git_hangs(&programs);
        let answer = daemon.connect().send(&json!(["watch-del", root]));
        assert_eq!(answer["watch-del"], json!(true), "{answer}");
        let message = client.receive_until(|message| message["canceled"] == json!(true));
        assert!(message["reason"].is_string(), "{command}: {message}");
        assert_eq!(message.get("error"), None, "{command}: {message}");
    }
}

#[test]
fn a_flush_that_waits_for_git_hears_why_the_watch_has_ended() {
    let (daemon, programs) = start_with_git_that_can_fail();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    init(&root);
    write(&root, "a", "changed");
    let query = json!({"since": since_main(), "fields": ["name"]});
    client.subscribe(&root, "all", &query);
    client.set_paused("all", true);
    write(programs.path(), "hang", "rev-parse");
    thread::scope(|scope| {
        let flush = json!(["flush-subscriptions", root, {"sync_timeout": 30_000}]);
        let client = &mut client;
        let flushing = scope.spawn(move || client.send(&flush));
        wait_until_git_hangs(&programs);
        daemon.connect().send(&json!(["watch-del", root]));
        let message = flushing.join().expect("there is a message");
        assert_eq!(message["canceled"], json!(true), "{message}");
        assert_eq!(message["reason"], json!("watch-del"), "{message}");
        assert_eq!(message.get("error"), None, "{message}");
    });
}

#[derive(Clone, Debug)]
enum Step {
    Write(&'static str, u8),
    Remove(&'static str),
    Rename(&'static str, &'static str),
    Commit,
    Switch(&'static str),
    Rebase,
    MoveMain,
}

const NAMES: [&str; 5] = ["a", "b", "c", "d", "e"];

#[hegel::composite]
fn steps(tc: &TestCase) -> Step {
    let name = |tc: &TestCase| tc.draw(gs::sampled_from(NAMES.to_vec()));
    match tc.draw(gs::integers::<u8>().max_value(13)) {
        0..=4 => Step::Write(name(tc), tc.draw(gs::integers::<u8>().max_value(2))),
        5 => Step::Remove(name(tc)),
        6 => Step::Rename(name(tc), name(tc)),
        7 | 8 => Step::Commit,
        9 | 10 => Step::Switch(tc.draw(gs::sampled_from(vec!["main", "one", "two"]))),
        11 => Step::Rebase,
        _ => Step::MoveMain,
    }
}

impl Step {
    fn run(&self, root: &Path) {
        match self {
            Self::Write(name, byte) => write(root, name, &byte.to_string()),
            Self::Remove(name) => drop(fs::remove_file(root.join(name))),
            Self::Rename(from, to) => {
                drop(fs::rename(root.join(from), root.join(to)));
            }
            Self::Commit => drop(commit(root, "step")),
            Self::Switch(branch) => drop(git(root, &["switch", "-qf", branch])),
            Self::Rebase => {
                // <llm-prose>
                // A soft reset to `main` keeps the files and changes the merge base like
                // a rebase.
                // </llm-prose>
                git(root, &["reset", "-q", "--soft", "main"]);
            }
            Self::MoveMain => drop(git(root, &["update-ref", "refs/heads/main", "HEAD"])),
        }
    }
}

// <llm-prose>
/// Loads the merge base's files from Git whenever the merge base changes, as a real
/// client would from a build cache. This also runs when the answer is fresh, because the
/// answer only lists files that differ.
// </llm-prose>
#[derive(Clone, Default)]
struct Mirror {
    base: Option<String>,
    files: BTreeMap<String, String>,
}

impl Mirror {
    // <llm-prose>
    /// `sent` is the merge base named in the request, which can be `None` even when
    /// `self.base` is set.
    // </llm-prose>
    fn apply(&mut self, root: &Path, answer: &Value, sent: Option<&str>) {
        let base = answer["clock"]["scm"]["mergebase"].as_str();
        let base = base.unwrap_or_else(|| panic!("the clock has a base: {answer}"));
        if sent != Some(base) {
            let listing = git(root, &["ls-tree", "-r", "--name-only", base]);
            let read = |name: &str| {
                let contents = git(root, &["show", &format!("{base}:{name}")]);
                (name.to_owned(), sha1_of(contents.as_bytes()))
            };
            self.files = listing.lines().map(read).collect();
        } else if is_fresh(answer) {
            self.files.clear();
        }
        self.base = Some(base.to_owned());
        for file in answer["files"].as_array().expect("there is a list") {
            let name = file["name"].as_str().expect("the name is UTF-8");
            if file["exists"] == json!(true) {
                let hash = file["content.sha1hex"].as_str().unwrap_or("changed again");
                self.files.insert(name.to_owned(), hash.to_owned());
            } else {
                self.files.remove(name);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Ask {
    has_clock: bool,
    has_base: bool,
    is_empty_if_fresh: bool,
}

impl Ask {
    const NORMALLY: Self =
        Self { has_clock: true, has_base: true, is_empty_if_fresh: false };
}

#[hegel::composite]
fn asks(tc: &TestCase) -> Ask {
    Ask {
        has_clock: tc.draw(gs::booleans()),
        has_base: tc.draw(gs::booleans()),
        is_empty_if_fresh: tc.draw(gs::booleans()),
    }
}

fn forget(since: &mut Value, key: &str) {
    since.as_object_mut().expect("this is an object").remove(key);
}

#[hegel::test(test_cases = 40, suppress_health_check = hegel::HealthCheck::all())]
fn a_client_can_follow_the_files_while_they_change(tc: TestCase) {
    thread_local! {
        static DAEMON: Daemon = Daemon::start();
    }
    let mut client = DAEMON.with(Daemon::connect);
    let root = temp_root();
    init(&root);
    git(&root, &["branch", "one"]);
    git(&root, &["branch", "two"]);
    watch(&mut client, &root);
    let mut mirror = Mirror::default();
    let mut since = since_main();
    let mut follow = |client: &mut Client, ask: Ask| {
        let mut query = json!({
            "since": since, "expression": all_files(),
            "fields": ["name", "exists", "content.sha1hex"],
            "empty_on_fresh_instance": ask.is_empty_if_fresh,
        });
        if !ask.has_clock {
            forget(&mut query["since"], "clock");
        }
        if !ask.has_base {
            forget(&mut query["since"]["scm"], "mergebase");
        }
        let mut answer = client.query(&root, &query);
        if ask.is_empty_if_fresh && is_fresh(&answer) {
            assert_eq!(answer["files"], json!([]), "{answer}");
            forget(&mut query["since"]["scm"], "mergebase");
            query["empty_on_fresh_instance"] = json!(false);
            answer = client.query(&root, &query);
        }
        let sent = query["since"]["scm"]["mergebase"].as_str();
        mirror.apply(&root, &answer, sent);
        since = answer["clock"].clone();
        (mirror.base.clone(), mirror.files.clone())
    };
    let rounds =
        tc.draw(gs::vecs(gs::vecs(steps()).max_size(12)).min_size(1).max_size(4));
    for steps in rounds {
        let ask = tc.draw(asks());
        let (done, is_done) = mpsc::channel::<()>();
        thread::scope(|scope| {
            let root = &*root;
            scope.spawn(move || {
                steps.iter().for_each(|step| step.run(root));
                drop(done);
            });
            while is_done.try_recv() == Err(mpsc::TryRecvError::Empty) {
                follow(&mut client, Ask::NORMALLY);
            }
        });
        let (base, followed) = follow(&mut client, ask);
        assert_eq!(base, Some(git(&root, &["merge-base", "main", "HEAD"])));
        assert_eq!(followed, files_on_disk(&root));
    }
}

fn files_on_disk(root: &Path) -> BTreeMap<String, String> {
    let on_disk = NAMES.iter().filter_map(|name| {
        let contents = fs::read(root.join(name)).ok()?;
        Some(((*name).to_owned(), sha1_of(&contents)))
    });
    on_disk.collect()
}

#[derive(Clone, Debug)]
enum Action {
    Change(Step),
    LetGitFail(&'static str),
    RepairGit,
    SetPaused(bool),
    Resume(usize),
}

#[hegel::composite]
fn actions(tc: &TestCase) -> Action {
    match tc.draw(gs::integers::<u8>().max_value(11)) {
        0..=6 => Action::Change(tc.draw(steps())),
        7 | 8 => {
            let commands = vec!["rev-parse", "merge-base", "ls-tree"];
            Action::LetGitFail(tc.draw(gs::sampled_from(commands)))
        }
        9 => Action::RepairGit,
        10 => Action::SetPaused(tc.draw(gs::booleans())),
        _ => Action::Resume(tc.draw(gs::integers::<usize>())),
    }
}

struct Follower {
    client: Client,
    root: TempPath,
    mirror: Mirror,
    saved: Vec<(Value, Mirror)>,
}

impl Follower {
    fn send(&mut self, request: &Value) -> Value {
        let mut message = self.client.send(request);
        while message["unilateral"] == json!(true) {
            assert_eq!(message.get("canceled"), None, "{message}");
            let since = message["since"]["scm"]["mergebase"].as_str();
            assert_eq!(since, self.mirror.base.as_deref(), "{message}");
            let sent = self.mirror.base.clone();
            self.mirror.apply(&self.root, &message, sent.as_deref());
            self.saved.push((message["clock"].clone(), self.mirror.clone()));
            message = self.client.receive();
        }
        message
    }

    fn subscribe(&mut self, since: &Value) -> Value {
        let query = json!({
            "since": since, "expression": all_files(),
            "fields": ["name", "exists", "content.sha1hex"],
        });
        self.send(&json!(["subscribe", &*self.root, "all", query]))
    }

    fn flush(&mut self) {
        let answer = self
            .send(&json!(["flush-subscriptions", &*self.root, {"sync_timeout": 60_000}]));
        assert_eq!(answer.get("error"), None, "{answer}");
    }
}

#[hegel::test(test_cases = 40, suppress_health_check = hegel::HealthCheck::all())]
fn a_subscriber_can_follow_the_files_while_git_fails(tc: TestCase) {
    thread_local! {
        static DAEMON: (Daemon, TempDir) = start_with_git_that_can_fail();
    }
    let (mut client, fail) = DAEMON
        .with(|(daemon, programs)| (daemon.connect(), programs.path().join("fail")));
    let _ = fs::remove_file(&fail);
    let root = watched_root(&mut client);
    init(&root);
    git(&root, &["branch", "one"]);
    git(&root, &["branch", "two"]);
    let mut follower =
        Follower { client, root, mirror: Mirror::default(), saved: Vec::new() };
    let answer = follower.subscribe(&since_main());
    assert_eq!(answer["subscribe"], json!("all"), "{answer}");
    follower.flush();
    let rounds =
        tc.draw(gs::vecs(gs::vecs(actions()).max_size(12)).min_size(1).max_size(4));
    for actions in rounds {
        for action in actions {
            match action {
                Action::Change(step) => step.run(&follower.root),
                Action::LetGitFail(command) => {
                    fs::write(&fail, command).expect("file written");
                }
                Action::RepairGit => drop(fs::remove_file(&fail)),
                Action::SetPaused(is_paused) => {
                    let changes = json!({"all": is_paused});
                    let answer = follower
                        .send(&json!(["debug-set-subscriptions-paused", changes]));
                    assert_eq!(answer.get("error"), None, "{answer}");
                }
                Action::Resume(pick) => {
                    let pick = pick % follower.saved.len();
                    let (clock, mirror) = follower.saved[pick].clone();
                    let answer = follower.subscribe(&clock);
                    if answer.get("error").is_none() {
                        follower.mirror = mirror;
                    } else {
                        assert!(fail.exists(), "{answer}");
                    }
                }
            }
        }
        follower.flush();
        let Follower { root, mirror, .. } = &follower;
        assert_eq!(mirror.files, files_on_disk(root));
        if !fail.exists() {
            assert_eq!(mirror.base, Some(git(root, &["merge-base", "main", "HEAD"])));
        }
    }
}
