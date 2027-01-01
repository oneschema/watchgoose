// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    clock::Clock,
    fields::FieldList,
    query::{Audience, Position},
    registry::testing::{
        ClosedAbove, ReplacedAbove, TestRoot, block, wait_until, write_unnoticed,
    },
    root::Readiness,
    runtime::sleep_until_time,
    system::{CommandId, RunningCommand},
    trigger::{
        Origin,
        actor::{CommandState, Known, TriggerActor},
        definition::{Input, TriggerDefinition, TriggerSpec},
    },
    utf8::AcceptedStrings,
    value::{Value, object},
};
use rustix::{
    io::{Errno, retry_on_intr},
    process::{
        Resource, Rlimit, WaitId, WaitIdOptions, geteuid, getrlimit, setrlimit, waitid,
    },
};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    future::ready,
    io::Write,
    mem,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    pin::pin,
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::{
    select,
    sync::{oneshot, watch},
    task::spawn_blocking,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use watchgoose_types::root_status::RunOutcome;

const REPORT: &str = "{ echo \"$WATCHMAN_SINCE\"; echo \"$WATCHMAN_CLOCK\"; \
                      echo \"$WATCHGOOSE_WARNING\"; cat; } > \"$0\"";

pub(super) struct TestTrigger {
    pub(super) actor: TriggerActor,
    pub(super) output: PathBuf,
    test: TestRoot,
    _dir: tempfile::TempDir,
}

impl TestTrigger {
    fn new() -> Self {
        Self::with_expression(|_| ["suffix", "c"].map(Value::text).to_vec())
    }

    fn with_expression<F>(expression: F) -> Self
    where
        F: FnOnce(&TestRoot) -> Vec<Value>,
    {
        Self::with_script(REPORT, expression)
    }

    pub(super) fn with_script<F>(script: &str, expression: F) -> Self
    where
        F: FnOnce(&TestRoot) -> Vec<Value>,
    {
        Self::in_root(TestRoot::new(), script, expression)
    }

    fn in_root<F>(test: TestRoot, script: &str, expression: F) -> Self
    where
        F: FnOnce(&TestRoot) -> Vec<Value>,
    {
        Self::with_origin(Origin::New, test, script, expression)
    }

    fn with_origin<F>(origin: Origin, test: TestRoot, script: &str, expression: F) -> Self
    where
        F: FnOnce(&TestRoot) -> Vec<Value>,
    {
        let dir = tempfile::tempdir().expect("directory created");
        let output = dir.path().join("output");
        let command = ["sh", "-c", script].map(Value::text).to_vec();
        let command = command.into_iter().chain([Value::path(&output)]).collect();
        let definition = object([
            ("name", Value::text("t")),
            ("expression", Value::Array(expression(&test))),
            ("command", Value::Array(command)),
            ("stdin", Value::text("NAME_PER_LINE")),
        ]);
        let definition = TriggerDefinition::new(Value::Object(definition));
        let spec = TriggerSpec::parse(definition, &test.root);
        let spec = Arc::new(spec.expect("the trigger is valid"));
        let actor = block(async {
            TriggerActor::new(
                Arc::clone(&test.root),
                spec,
                origin,
                PathBuf::from("/unused"),
                CancellationToken::new(),
                None,
                watch::Sender::default(),
            )
        });
        Self { actor, output, test, _dir: dir }
    }

    fn spec_mut(&mut self) -> &mut TriggerSpec {
        Arc::get_mut(&mut self.actor.spec).expect("no job is running")
    }

    fn sync(&self) {
        block(self.test.root.sync_fully(None)).expect("the root can be read");
    }

    pub(super) fn write(&self, name: &str) {
        fs::write(self.test.root.path().join(name), "").expect("file written");
        self.sync();
    }

    pub(super) fn remove(&self, name: &str) {
        fs::remove_file(self.test.root.path().join(name)).expect("file removed");
        self.sync();
    }

    pub(super) fn remove_and_forget(&self, name: &str) {
        self.remove(name);
        block(self.test.root.forget_deleted(Duration::ZERO))
            .expect("the root is watched");
    }

    pub(super) fn evaluate_when_ready(&mut self) {
        block(self.actor.evaluate());
        self.wait_until_settled();
    }

    pub(super) fn look_again_after_exit(&mut self) {
        block(self.actor.look_again_after_exit());
        self.wait_until_settled();
    }

    fn wait_until_settled(&mut self) {
        let actor = &mut self.actor;
        while actor.ready_at.is_some() {
            block(sleep_until_time(actor.ready_at));
            block(actor.evaluate());
        }
    }

    pub(super) fn evaluate(&mut self) -> Option<Run> {
        self.evaluate_when_ready();
        self.running_command()?;
        Some(self.wait_for_exit())
    }

    pub(super) fn wait_for_exit(&mut self) -> Run {
        let actor = &mut self.actor;
        let exit = async {
            loop {
                actor.reap_if_exited();
                match &actor.command {
                    CommandState::Nothing => return,
                    CommandState::Starting(_) | CommandState::Running(_) => {}
                }
                actor.exits.next(actor.command.running()).await;
            }
        };
        block(async { timeout(Duration::from_secs(30), exit).await })
            .expect("the command exits");
        let output = fs::read_to_string(&self.output).expect("the command has run");
        let mut lines = output.lines().map(str::to_owned);
        let mut next = || lines.next().expect("three lines come before the files");
        let since = next();
        let clock = next();
        let warning = next();
        let files = lines.collect();
        Run { since, clock, warning, files }
    }

    pub(super) fn running_command(&self) -> Option<CommandId> {
        self.actor.still_running().0
    }

    #[track_caller]
    pub(super) fn assert_runs(&mut self, since: &str, names: &[&str]) -> String {
        let run = self.evaluate().expect("the command runs");
        let clock = run.clock.clone();
        let expected = Run {
            since: since.to_owned(),
            clock: clock.clone(),
            warning: String::new(),
            files: files_named(names),
        };
        assert_eq!(run, expected);
        clock
    }
}

pub(super) fn files_named(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Run {
    pub(super) since: String,
    clock: String,
    warning: String,
    pub(super) files: BTreeSet<String>,
}

#[test]
fn a_command_that_missed_a_deletion_starts_again() {
    let mut trigger = TestTrigger::new();
    trigger.write("a.c");
    trigger.write("b.c");
    let first = trigger.assert_runs("", &["a.c", "b.c"]);
    trigger.write("b.c");
    trigger.assert_runs(&first, &["b.c"]);

    trigger.remove_and_forget("b.c");
    let clock = trigger.assert_runs("", &["a.c"]);
    trigger.write("a.c");
    trigger.assert_runs(&clock, &["a.c"]);
}

#[test]
fn a_command_whose_files_are_all_gone_starts_again_with_the_next_one() {
    let mut trigger = TestTrigger::new();
    assert_eq!(trigger.evaluate(), None);
    let Known::Through(Position { since, .. }) = trigger.actor.known else {
        panic!("the trigger has looked for files: {:?}", trigger.actor.known);
    };
    let empty = Clock { tick: since, ..trigger.test.root.latest_clock() }.to_string();
    trigger.write("a.c");
    trigger.assert_runs(&empty, &["a.c"]);
    trigger.remove_and_forget("a.c");
    assert_eq!(trigger.evaluate(), None);
    trigger.write("other");
    assert_eq!(trigger.evaluate(), None);
    let spec = trigger.spec_mut();
    let program = mem::replace(&mut spec.program, "/missing".into());
    trigger.write("b.c");
    assert_eq!(trigger.evaluate(), None);
    let spec = trigger.spec_mut();
    spec.program = program;
    let clock = trigger.assert_runs("", &["b.c"]);
    trigger.write("c.c");
    trigger.assert_runs(&clock, &["c.c"]);
}

#[test]
fn a_command_of_an_earlier_trigger_starts_again_with_the_first_file() {
    for origin in [Origin::StateFile, Origin::Replacement] {
        let mut trigger =
            TestTrigger::with_origin(origin, TestRoot::new(), REPORT, |_| {
                ["suffix", "c"].map(Value::text).to_vec()
            });
        assert_eq!(trigger.evaluate(), None);
        trigger.write("b.c");
        let clock = trigger.assert_runs("", &["b.c"]);
        trigger.write("c.c");
        trigger.assert_runs(&clock, &["c.c"]);
    }
}

#[test]
fn a_command_that_starts_again_gets_only_files_that_are_there() {
    let mut trigger = TestTrigger::new();
    trigger.write("a.c");
    trigger.assert_runs("", &["a.c"]);
    trigger.remove_and_forget("a.c");
    assert_eq!(trigger.evaluate(), None);
    trigger.write("b.c");
    trigger.remove("b.c");
    assert_eq!(trigger.evaluate(), None);
    trigger.write("c.c");
    trigger.assert_runs("", &["c.c"]);
}

#[test]
fn a_command_gets_every_file_after_a_loss() {
    let mut trigger =
        TestTrigger::with_expression(|_| ["name", "old"].map(Value::text).to_vec());
    trigger.write("old");
    trigger.assert_runs("", &["old"]);
    assert_eq!(trigger.evaluate(), None);
    write_unnoticed(&trigger.test.root);
    trigger.sync();
    trigger.assert_runs("", &["old"]);
}

// <llm-prose>
// Forgetting a deletion from after the expression's clock makes every file count as
// changed since it.
// </llm-prose>
#[test]
fn a_command_gets_the_files_that_match_once_a_clock_is_forgotten() {
    let mut trigger = TestTrigger::with_expression(|test| {
        fs::write(test.root.path().join("old"), "").expect("file written");
        block(test.root.sync_fully(None)).expect("the root can be read");
        let clock = test.root.latest_clock().to_string();
        vec![Value::text("since"), Value::text(clock)]
    });
    trigger.write("deleted");
    trigger.assert_runs("", &["deleted"]);
    trigger.remove("deleted");
    trigger.evaluate().expect("the command hears of the deletion");
    block(trigger.test.root.forget_deleted(Duration::ZERO)).expect("the root is watched");
    trigger.assert_runs("", &["old"]);
}

#[test]
fn a_command_hears_that_files_may_be_missing() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let mut trigger = TestTrigger::new();
    let dir = trigger.test.root.path().join("dir");
    fs::create_dir(&dir).expect("directory created");
    trigger.write("dir/a.c");
    let first = trigger.assert_runs("", &["dir/a.c"]);
    let set_mode = |mode| {
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(&dir, permissions).expect("mode set");
    };
    set_mode(0);
    trigger.sync();
    let unreadable = trigger.evaluate().expect("the command runs");
    set_mode(0o700);
    trigger.sync();
    assert_eq!(unreadable.since, first);
    assert_eq!(unreadable.files, files_named(&["dir/a.c"]));
    let path = dir.display().to_string();
    assert!(unreadable.warning.contains(&path), "{}", unreadable.warning);
    trigger.assert_runs(&unreadable.clock, &["dir/a.c"]);
}

// <llm-prose>
// The loop retries on a slow machine because `a.c` counts as possibly changed for only
// about two seconds.
// </llm-prose>
#[test]
fn a_trigger_leaves_out_doubts() {
    let mut trigger = TestTrigger::new();
    trigger.test.create_linked("a.c");
    trigger.evaluate().expect("the command runs");
    loop {
        trigger.write("a.c");
        let run = trigger.evaluate().expect("the command runs");
        assert_eq!(run.files, files_named(&["a.c"]));
        trigger.sync();
        trigger.write("a.log");
        let run = trigger.evaluate();
        if trigger.test.has_doubt("a.c") {
            assert_eq!(run, None);
            break;
        }
    }
    trigger.write("b.c");
    let files = trigger.evaluate().expect("the command runs").files;
    if trigger.test.has_doubt("a.c") {
        assert_eq!(files, files_named(&["b.c"]));
    }
}

#[test]
fn a_trigger_waits_until_the_files_have_settled() {
    let test = TestRoot::with_config(r#"{"settle": 3600000}"#);
    let mut trigger = TestTrigger::in_root(test, "", |_| vec![Value::text("true")]);
    let root = trigger.test.root.clone();
    let changed = root.view().expect("the root is watched").last_news_at();
    let ready_at = changed.checked_add(Duration::from_secs(3600));
    block(trigger.actor.evaluate());
    assert_eq!(trigger.actor.ready_at, ready_at);
    assert_eq!(trigger.running_command(), None);

    let caller = Caller::trigger(CancellationToken::new(), AcceptedStrings::OnlyUtf8);
    let query = &trigger.actor.spec.query;
    let searched = root.changes_since(query, None, Audience::Trigger, &caller);
    let readiness = block(searched).expect("the root is watched").readiness;
    assert_eq!(readiness, Readiness::NotYet { ready_at });
}

#[test]
fn a_trigger_waits_until_the_root_can_be_read() {
    let test = TestRoot::with_config(r#"{"settle": 0}"#);
    let mut trigger = TestTrigger::in_root(test, "", |_| vec![Value::text("true")]);
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let closed = ClosedAbove::new(&trigger.test.root);
    block(trigger.actor.evaluate());
    assert_eq!(trigger.running_command(), None);
    assert!(trigger.actor.ready_at.is_some());
    drop(closed);
    trigger.evaluate_when_ready();
    assert!(trigger.running_command().is_some(), "it looks again by itself");
    block(trigger.actor.finish());
}

#[test]
fn a_trigger_waits_until_no_changes_are_missing() {
    let mut trigger = TestTrigger::with_expression(|_| vec![Value::text("true")]);
    write_unnoticed(&trigger.test.root);
    assert_eq!(trigger.evaluate(), None);
    trigger.sync();
    trigger.evaluate().expect("the command runs");
}

// <llm-prose>
// A trigger's first action after its predecessor ends is to request a sync, so we watch
// for that.
// </llm-prose>
#[test]
fn a_trigger_does_nothing_until_its_predecessor_has_ended() {
    let mut trigger = TestTrigger::new();
    let root = trigger.test.root.clone();
    let asked = root.hooks().sync_requested.clone();
    let (release, released) = oneshot::channel::<()>();
    let actor = &mut trigger.actor;
    block(async {
        // <llm-prose>
        // `TestRoot::new` ran a sync whose notification is still pending.
        // </llm-prose>
        asked.notified().await;
        actor.predecessor = Some(tokio::spawn(async {
            released.await.expect_err("nothing is sent");
        }));
        let mut follow = pin!(actor.follow(root.settles()));
        select! {
            biased;
            never = &mut follow => match never {},
            () = asked.notified() => panic!("the predecessor is still running"),
            () = ready(()) => {}
        }
        drop(release);
        let goes_on = async {
            select! {
                never = &mut follow => match never {},
                () = asked.notified() => {}
            }
        };
        timeout(Duration::from_secs(60), goes_on).await.expect("the trigger goes on");
    });
}

// <llm-prose>
// The command exits on its own and isn't reaped before `finish` runs.
// `docs/watchman-compatibility.md` says processes it left behind keep running.
// </llm-prose>
#[test]
fn a_process_that_a_finished_command_left_behind_goes_on() {
    let script = "(until [ -e \"$0.release\" ]; do :; done; echo alive > \"$0\") &";
    let mut trigger = TestTrigger::with_script(script, |_| vec![Value::text("true")]);
    trigger.write("a.c");
    trigger.evaluate_when_ready();
    let command = trigger.running_command().expect("the command runs");
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    retry_on_intr(|| waitid(WaitId::Pid(command), options)).expect("it is a child");

    let actor = &mut trigger.actor;
    block(actor.finish());
    assert_eq!(trigger.running_command(), None);
    let gone = waitid(WaitId::Pid(command), options);
    assert_eq!(gone.expect_err("it is reaped"), Errno::CHILD);
    let release = trigger.output.with_added_extension("release");
    fs::write(release, "").expect("file written");
    wait_until("the process goes on", || {
        fs::read(&trigger.output).is_ok_and(|output| output == b"alive\n")
    });
}

// <llm-prose>
// Hashing a 1 TiB sparse file takes minutes, and `root`'s reference count drops once the
// hashing job stops.
// </llm-prose>
#[test]
fn a_deleted_trigger_stops_hashing() {
    let test = TestRoot::new();
    let root = &test.root;
    let file = File::create(root.path().join("huge")).expect("file created");
    file.set_len(1 << 40).expect("size set");
    block(root.sync_fully(None)).expect("the root can be read");
    let references = Arc::strong_count(root);
    let (searched, has_searched) = mpsc::channel();
    root.hooks().after_search = Some(Box::new(move || {
        searched.send(()).expect("the test waits for this");
    }));
    let definition = object([
        ("name", Value::text("t")),
        ("command", Value::Array(vec![Value::text("true")])),
        ("stdin", Value::Array(vec![Value::text("content.sha1hex")])),
    ]);
    let definition = TriggerDefinition::new(Value::Object(definition));
    let spec = TriggerSpec::parse(definition, root).expect("the trigger is valid");
    let name = spec.name().clone();
    block(test.registry.set_trigger(root, spec)).expect("the root is watched");
    has_searched.recv_timeout(Duration::from_secs(30)).expect("the trigger searches");
    assert_eq!(block(test.registry.remove_trigger(root, &name)), Ok(true));
    wait_until("the hashing ends", || Arc::strong_count(root) <= references);
}

// <llm-prose>
// Canceling the first `finish` simulates `STOP_TIMEOUT` expiring partway through.
// </llm-prose>
#[test]
fn a_command_that_is_just_starting_is_stopped_too() {
    let mut trigger = TestTrigger::new();
    let (go_on, may_go_on) = mpsc::channel();
    let (started, has_started) = mpsc::channel();
    let actor = &mut trigger.actor;
    block(async {
        actor.command = CommandState::Starting(spawn_blocking(move || {
            may_go_on.recv().expect("the test sends this");
            let mut command = Command::new("sleep");
            command.arg("60");
            let running = RunningCommand::spawn(command).expect("the command starts");
            started.send(running.id()).expect("the test reads this");
            Ok(running)
        }));
        timeout(Duration::ZERO, actor.finish())
            .await
            .expect_err("the command is still starting");
        go_on.send(()).expect("the job waits for this");
        actor.finish().await;
    });
    let command = has_started.recv().expect("the command has started");
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG;
    let gone = waitid(WaitId::Pid(command), options);
    assert_eq!(gone.expect_err("it is reaped"), Errno::CHILD);
}

// <llm-prose>
// Changing `file` in `after_search` forces a sync and a second search, which then sees
// the checkout.
// </llm-prose>
#[test]
fn a_command_doesnt_run_for_half_a_checkout() {
    let test = TestRoot::with_config(r#"{"settle": 0}"#);
    let path = test.root.path().to_owned();
    fs::create_dir(path.join(".git")).expect("directory created");
    let mut trigger = TestTrigger::in_root(test, "", |_| vec![Value::text("true")]);
    let spec = trigger.spec_mut();
    spec.stdin = Input::Json;
    let query = Arc::get_mut(&mut spec.query).expect("nobody searches");
    let hash = Value::Array(vec![Value::text("content.sha1hex")]);
    query.fields = FieldList::parse(Some(&hash)).expect("the field exists");
    trigger.write("file");
    let lock = path.join(".git/index.lock");
    let begin_checkout = {
        let lock = lock.clone();
        move || {
            fs::write(lock, "").expect("file written");
            fs::write(path.join("file"), "changed").expect("file written");
        }
    };
    trigger.test.root.hooks().after_search = Some(Box::new(begin_checkout));
    block(trigger.actor.evaluate());
    assert!(lock.exists(), "the trigger has searched");
    assert_eq!(trigger.running_command(), None);
    fs::remove_file(lock).expect("file removed");
    trigger.sync();
    block(trigger.actor.evaluate());
    assert!(trigger.running_command().is_some());
    block(trigger.actor.finish());
}

// --- Failures to start ---

#[test]
fn a_command_never_runs_for_the_files_of_another_directory() {
    let mut trigger = TestTrigger::new();
    trigger.write("a.c");
    trigger.assert_runs("", &["a.c"]);
    let root = trigger.test.root.clone();
    let replaced = ReplacedAbove::new(&root);
    trigger.sync();
    assert_eq!(trigger.evaluate(), None);
    block(root.closed());
    let reason = root.end_reason().expect("the watch has ended");
    assert!(reason.contains("Watch it again under that name"), "{reason}");
    drop(replaced);
}

// <llm-prose>
// With no free file descriptors, the two `stdin` modes fail at different steps:
//
// - `NamePerLine` fails to create its temporary file.
// - `Nothing` fails to spawn the command.
// </llm-prose>
#[test]
fn a_command_that_cant_start_for_a_moment_is_tried_again() {
    for stdin in [Input::NamePerLine, Input::Nothing] {
        let test = TestRoot::with_config(r#"{"settle": 0}"#);
        let mut trigger =
            TestTrigger::in_root(test, "cat > \"$0\"", |_| vec![Value::text("true")]);
        let spec = trigger.spec_mut();
        spec.stdin = stdin;
        trigger.write("a.c");
        for _ in 0..2 {
            for pause in [1, 2, 4, 8, 16, 32, 60, 60] {
                let before = Instant::now();
                without_free_descriptors(|| block(trigger.actor.evaluate()));
                let pause = Duration::from_secs(pause);
                let ready_at = trigger.actor.ready_at.expect("it tries again");
                assert!(ready_at >= before + pause, "{stdin:?}");
                assert!(ready_at <= Instant::now() + pause, "{stdin:?}");
                assert_eq!(trigger.running_command(), None);
            }
            block(trigger.actor.evaluate());
            assert!(trigger.running_command().is_some(), "it still has the files");
            assert_eq!(trigger.actor.ready_at, None);
            block(trigger.actor.finish());
            trigger.write("b.c");
        }
    }
}

fn without_free_descriptors<F: FnOnce()>(run: F) {
    let limit = getrlimit(Resource::Nofile);
    setrlimit(Resource::Nofile, Rlimit { current: Some(0), ..limit })
        .expect("the limit can be lowered");
    run();
    setrlimit(Resource::Nofile, limit).expect("the limit can be raised again");
}

const HAS_SMALL_DISK: &str = "WATCHGOOSE_TEST_HAS_SMALL_DISK";

fn run_with_small_disk(name: &str) {
    let dir = tempfile::tempdir().expect("directory created");
    let mount = "mount -t tmpfs -o size=1m tmpfs \"$TMPDIR\"";
    let unshare = |script: &str| {
        let mut command = Command::new("unshare");
        command.args(["-rm", "sh", "-ec", script, "sh"]).env("TMPDIR", dir.path());
        command
    };
    let probe = unshare(mount).output().expect("unshare is installed");
    if !probe.status.success() {
        println!("skipped: this system doesn't let the test mount: {probe:?}");
        return;
    }
    let output = unshare(&format!("{mount} && exec \"$@\""))
        .arg(env::current_exe().expect("the test has a path"))
        .args(["--exact", "--nocapture", name])
        .env(HAS_SMALL_DISK, "1")
        .output()
        .expect("unshare is installed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}

#[test]
fn a_command_whose_input_doesnt_fit_on_the_disk_is_tried_again() {
    if env::var_os(HAS_SMALL_DISK).is_none() {
        run_with_small_disk(
            "trigger::tests::imp::a_command_whose_input_doesnt_fit_on_the_disk_is_tried_again",
        );
        return;
    }
    for stdin in [Input::Json, Input::NamePerLine] {
        let test = TestRoot::with_config(r#"{"settle": 0}"#);
        let script = "{ echo; echo; echo; cat; } > \"$0\"";
        let mut trigger =
            TestTrigger::in_root(test, script, |_| vec![Value::text("true")]);
        let spec = trigger.spec_mut();
        spec.stdin = stdin;
        let query = Arc::get_mut(&mut spec.query).expect("nobody searches");
        query.fields = FieldList::from_names(&["name"]).expect("the field exists");
        trigger.write("a.c");
        let filler = env::temp_dir().join("filler");
        let mut file = File::create(&filler).expect("file created");
        while file.write_all(&[0; 4096]).is_ok() {}
        for pause in [1, 2] {
            let before = Instant::now();
            block(trigger.actor.evaluate());
            let ready_at = trigger.actor.ready_at.expect("it tries again");
            assert!(ready_at >= before + Duration::from_secs(pause), "{stdin:?}");
            assert_eq!(trigger.running_command(), None);
            assert!(!trigger.output.exists(), "no command has run");
        }
        let last = trigger.actor.activity.borrow().last.clone().expect("it was tried");
        assert_eq!(
            last.outcome,
            RunOutcome::NotStarted(Some(
                "its input can't be written to a temporary file: No space left on device (os \
                 error 28)"
                    .to_owned()
            ))
        );
        trigger.write("b.c");
        drop(file);
        fs::remove_file(filler).expect("file removed");
        block(trigger.actor.evaluate());
        assert_eq!(trigger.actor.ready_at, None);
        let given: String = trigger.wait_for_exit().files.into_iter().collect();
        assert!(given.contains("a.c") && given.contains("b.c"), "{stdin:?}: {given}");
    }
}

#[test]
fn a_missing_program_isnt_tried_again() {
    let test = TestRoot::with_config(r#"{"settle": 0}"#);
    let mut trigger = TestTrigger::in_root(test, "", |_| vec![Value::text("true")]);
    let spec = trigger.spec_mut();
    spec.program = "/missing".into();
    block(trigger.actor.evaluate());
    assert_eq!(trigger.running_command(), None);
    assert_eq!(trigger.actor.ready_at, None);
    let last = trigger.actor.activity.borrow().last.clone().expect("it was tried");
    assert_eq!(
        last.outcome,
        RunOutcome::NotStarted(Some(format!(
            "can't run /missing in {}: No such file or directory (os error 2)",
            trigger.test.root.path().display()
        )))
    );
}
