// SPDX-License-Identifier: MPL-2.0

use super::samples::{
    HOME, bytes,
    daemon::{daemon, daemon_without_files, socket},
    options,
    path::{
        changed_paths, covered_path, deleted, directories, hiding_path, ignored_paths,
        linked_path, missing_path, path_outside, paths_in_unreliable_roots,
        paths_with_recent_changes, paths_with_unusual_metadata, unreadable_path,
        unwatched_path,
    },
    root::{
        busy_healthy_root, catching_up_root, ended, ended_root, extreme_root,
        failing_root, first_read_root, healthy_root, lossy_root, missing_root,
        restoring_root, root_of_a_newer_daemon, root_with_failed_triggers,
        root_with_triggers, root_without_events, root_without_journal, slow_root,
        trigger, troubled_root, unwatched_root,
    },
};
use crate::display::{
    answers::{
        InstallationAnswer, PartStatus, ServicePart, StartAnswer, StopAnswer,
        UnwatchAnswer, WatchAnswer, WatchmanPart, write_installation, write_start,
        write_stop, write_unwatch, write_watch,
    },
    daemon_status::{write_daemon_status, write_list},
    overview::{Overview, write_overview},
    page::{Columns, Options, WriteText},
    path_status::write_path_status,
    root_status::write_root_status,
    theme::{Styles, Symbols},
};
use owo_colors::Style;
use serde_json::{Value as Json, json};
use std::path::Path;
use watchy_types::{
    daemon_status::DaemonStatus,
    path_status::{InView, PathStatus},
    paths::PathBytes,
    root_status::{RootStatus, RunOutcome, Trigger, TriggerRun},
    stat::Timestamp,
    units::Millis,
};

pub const WIDTH: Columns = Columns(80);
pub const NARROW: Columns = Columns(40);

pub fn check<T>(name: &str, width: Columns, write: WriteText<T>, reports: &[T]) {
    let home = bytes(HOME);
    for (extension, styles) in [("txt", Styles::default()), ("ansi", Styles::colored())] {
        let symbols = Symbols::UNICODE;
        let options = Options { styles, symbols, ..options(width, Some(&home)) };
        let has_colors = options.styles.command != Style::new();
        let text = compare(&format!("{name}.{extension}"), &options, write, reports);
        assert!(!has_colors || !text.contains('`'), "colors replace backticks: {text}");
    }
}

fn check_ascii<T>(name: &str, write: WriteText<T>, reports: &[T]) {
    let home = bytes(HOME);
    let options = options(WIDTH, Some(&home));
    let text = compare(&format!("{name}.txt"), &options, write, reports);
    assert!(text.is_ascii(), "{text}");
}

fn compare<T>(
    file: &str,
    options: &Options<'_>,
    write: WriteText<T>,
    reports: &[T],
) -> String {
    let mut text = String::new();
    for (index, report) in reports.iter().enumerate() {
        if index > 0 {
            text.push_str("\n\n");
        }
        write(&mut text, report, options).expect("a String accepts all writes");
    }
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/display/snapshots");
    expectorate::assert_contents(directory.join(file), &text);
    text
}

// --- daemon-status ---

const DAEMON: WriteText<DaemonStatus> = write_daemon_status;

fn troubled_daemon() -> DaemonStatus {
    daemon(vec![
        healthy_root(),
        busy_healthy_root(),
        troubled_root(),
        slow_root(),
        first_read_root(),
        failing_root(),
        restoring_root(),
    ])
}

#[test]
fn daemon_healthy() {
    let status = daemon(vec![healthy_root(), busy_healthy_root()]);
    check("daemon-healthy", WIDTH, DAEMON, &[status]);
}

#[test]
fn daemon_troubled() {
    check("daemon-troubled", WIDTH, DAEMON, &[troubled_daemon()]);
    check_ascii("daemon-troubled-ascii", DAEMON, &[troubled_daemon()]);
}

#[test]
fn daemon_empty() {
    let modified = Some(Timestamp { secs: 1_798_500_000, nanos: 0 });
    let development =
        DaemonStatus { program_modified: modified, ..daemon_without_files() };
    check("daemon-empty", WIDTH, DAEMON, &[daemon_without_files(), development]);
}

#[test]
fn daemon_extreme() {
    let status = daemon(vec![extreme_root(), healthy_root()]);
    check("daemon-extreme", WIDTH, DAEMON, &[status]);
}

#[test]
fn daemon_narrow() {
    check("daemon-narrow", NARROW, DAEMON, &[troubled_daemon()]);
}

#[test]
fn list_of_roots() {
    let daemons = [daemon(vec![troubled_root(), healthy_root()]), daemon(vec![])];
    check("list", WIDTH, write_list, &daemons);
}

// --- watch, unwatch, start and stop ---

#[test]
fn watch() {
    let root = bytes("/home/user/dev/omicron");
    let answer = |path: &PathBytes, is_new| WatchAnswer {
        path: path.clone(),
        root: root.clone(),
        is_new,
    };
    let inside = bytes("/home/user/dev/omicron/nexus");
    let answers = [answer(&root, true), answer(&root, false), answer(&inside, false)];
    check("watch", WIDTH, write_watch, &answers);
    let unwatched = [None, Some(0), Some(1), Some(2)]
        .map(|deleted_triggers| UnwatchAnswer { root: root.clone(), deleted_triggers });
    check("unwatch", WIDTH, write_unwatch, &unwatched);
}

#[test]
fn start_and_stop() {
    let started = [true, false].map(|is_new| StartAnswer { socket: socket(), is_new });
    check("start", WIDTH, write_start, &started);
    let stopped = [true, false].map(|was_running| StopAnswer { was_running });
    check("stop", WIDTH, write_stop, &stopped);
}

#[test]
fn install_and_uninstall() {
    let watchman = |status, kind| WatchmanPart {
        status,
        file: Some(bytes("/home/user/.local/bin/watchman")),
        kind,
        reason: None,
    };
    let log = "To see its log, run `journalctl --user --unit=watchy.service`.";
    let service = |status| ServicePart {
        kind: "systemd user service",
        notes: vec![log.to_owned()],
        ..ServicePart::new(status)
    };
    let installed = [
        (PartStatus::Installed, PartStatus::Installed, "symlink"),
        (PartStatus::AlreadyInstalled, PartStatus::AlreadyInstalled, "symlink"),
        (PartStatus::Installed, PartStatus::Skipped, "symlink"),
        (PartStatus::Installed, PartStatus::Installed, "copy"),
    ];
    let installed = installed.map(|(of_service, of_watchman, kind)| InstallationAnswer {
        service: service(of_service),
        watchman: watchman(of_watchman, kind),
    });
    check("install", WIDTH, write_installation, &installed);
    let uninstalled = [PartStatus::Removed, PartStatus::Absent].map(|status| {
        let watchman = watchman(status, "symlink");
        InstallationAnswer { service: ServicePart::new(status), watchman }
    });
    check("uninstall", WIDTH, write_installation, &uninstalled);
}

// --- The overview ---

#[test]
fn overview() {
    let mut many = vec![troubled_root()];
    many.extend((0..100).map(|number| {
        let path = bytes(&format!("/home/user/dev/project-{number:02}"));
        RootStatus { path, ..healthy_root() }
    }));
    let overviews = [
        Overview::Daemon(None),
        Overview::Daemon(Some(Box::new(daemon(vec![])))),
        Overview::Daemon(Some(Box::new(daemon(many)))),
        Overview::Root(healthy_root()),
        Overview::Root(extreme_root()),
        Overview::Root(ended_root()),
    ];
    check("overview", WIDTH, write_overview, &overviews);
    for overview in &overviews {
        let mut text = String::new();
        let options = Options { symbols: Symbols::UNICODE, ..options(WIDTH, None) };
        write_overview(&mut text, overview, &options)
            .expect("a String accepts all writes");
        assert!(text.lines().count() <= 20, "it fits on a small screen: {text}");
    }
}

// --- root-status ---

const ROOT: WriteText<RootStatus> = write_root_status;

#[test]
fn root_healthy() {
    check("root-healthy", WIDTH, ROOT, &[healthy_root(), busy_healthy_root()]);
}

#[test]
fn root_troubled() {
    check("root-troubled", WIDTH, ROOT, &[troubled_root()]);
    check_ascii("root-troubled-ascii", ROOT, &[troubled_root()]);
}

#[test]
fn root_triggers() {
    let patterns = |patterns: &[&str]| {
        let terms = patterns.iter().map(|pattern| json!(["match", pattern, "wholename"]));
        let mut any = vec![json!("anyof")];
        any.extend(terms);
        json!(any)
    };
    let script = "echo \"$(date +%T) $# files:\" \"$@\" >> /tmp/triggers-demo.log\nit's";
    let demo = Trigger {
        last_run: ended(RunOutcome::Exited(0)),
        ..trigger("demo", &["sh", "-c", script, "~/x", ""], patterns(&["**/*.rs"]))
    };
    let mut format = Trigger {
        running: Some(TriggerRun { started_ago_ms: Millis(3000), files: 2 }),
        last_run: ended(RunOutcome::Replaced),
        ..trigger("format", &["cargo", "fmt"], patterns(&["a", "b", "c", "d", "e"]))
    };
    let definition = format.definition.as_mut().expect("it has one");
    definition.relative_root = Some(bytes("crates/cli"));
    let excluded = json!(["not", patterns(&["*.h"])]);
    let waiting = |name, expression| trigger(name, &["make"], expression);
    let first = vec![
        demo,
        format,
        waiting("both", json!(["allof", excluded, patterns(&["*.c", "*.h"])])),
        waiting("but", excluded),
    ];
    let mut in_directory = waiting("directory", patterns(&["*.rs"]));
    let definition = in_directory.definition.as_mut().expect("it has one");
    definition.relative_root = Some(bytes("crates/cli"));
    let jj = json!([
        "not",
        ["anyof", ["name", [".git", ".jj"], "wholename"], ["dirname", ".git"]]
    ]);
    let shallow = vec![
        waiting("shallow", patterns(&["*.rs"])),
        in_directory,
        waiting("two", patterns(&["*.rs", "*.c"])),
        waiting("deep", patterns(&["**"])),
        waiting("jj", jj),
    ];
    let long = "x".repeat(500);
    let long_words = vec!["make long"; 30];
    let second = vec![
        Trigger { was_restored: true, ..waiting("all", Json::Null) },
        waiting(
            "size",
            json!(["allof", ["size", "gt", 5], ["suffix", ["c", "h", long]]]),
        ),
        trigger("long", &long_words, Json::Null),
        Trigger { definition: None, ..waiting("hidden", Json::Null) },
        waiting("a\u{1b}[31m", Json::Null),
        waiting("sixth", Json::Null),
    ];
    let roots = [first, second, shallow].map(root_with_triggers);
    check("root-triggers", WIDTH, ROOT, &roots);
    check("root-failed-triggers", WIDTH, ROOT, &[root_with_failed_triggers()]);
}

#[test]
fn root_slow() {
    check("root-slow", WIDTH, ROOT, &[slow_root(), root_without_events()]);
}

#[test]
fn root_not_up_to_date() {
    let roots = [
        first_read_root(),
        catching_up_root(),
        failing_root(),
        missing_root(),
        ended_root(),
        restoring_root(),
        unwatched_root(),
    ];
    check("root-not-up-to-date", WIDTH, ROOT, &roots);
}

#[test]
fn root_unreliable() {
    let roots = [lossy_root(), root_without_journal(), root_of_a_newer_daemon()];
    check("root-unreliable", WIDTH, ROOT, &roots);
}

#[test]
fn root_extreme() {
    check("root-extreme", WIDTH, ROOT, &[extreme_root()]);
}

#[test]
fn root_narrow() {
    check("root-narrow", NARROW, ROOT, &[healthy_root(), troubled_root()]);
}

// --- path-status ---

const PATH: WriteText<PathStatus> = write_path_status;

#[test]
fn path_covered() {
    check("path-covered", WIDTH, PATH, &[covered_path()]);
}

#[test]
fn path_changed() {
    check("path-changed", WIDTH, PATH, &changed_paths());
}

#[test]
fn path_uncovered() {
    let paths = [linked_path(), unwatched_path(), hiding_path(), unreadable_path()];
    check("path-uncovered", WIDTH, PATH, &paths);
    check_ascii("path-uncovered-ascii", PATH, &paths);
}

#[test]
fn path_directories() {
    check("path-directories", WIDTH, PATH, &directories());
}

#[test]
fn path_recent() {
    check("path-recent", WIDTH, PATH, &paths_with_recent_changes());
}

#[test]
fn path_metadata() {
    check("path-metadata", WIDTH, PATH, &paths_with_unusual_metadata());
}

#[test]
fn path_unreliable() {
    check("path-unreliable", WIDTH, PATH, &paths_in_unreliable_roots());
}

#[test]
fn path_unknown() {
    let mut paths = vec![path_outside()];
    paths.extend(ignored_paths());
    paths.extend([deleted(), InView::NeverSeen].map(missing_path));
    check("path-unknown", WIDTH, PATH, &paths);
}

#[test]
fn path_narrow() {
    check("path-narrow", NARROW, PATH, &[covered_path(), linked_path()]);
}

#[test]
fn path_hostile() {
    let mut path = covered_path();
    path.path = bytes("/tmp/\u{1b}[2J\n\u{9b}31m\u{202e}txt.exe");
    check("path-hostile", WIDTH, PATH, &[path]);
}
