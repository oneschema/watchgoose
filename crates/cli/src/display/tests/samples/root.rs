// SPDX-License-Identifier: MPL-2.0

use super::{
    DAY, HOUR, MINUTE, all_reasons, by_default, bytes, checks, denied, gone, group,
    in_home, lacking_changes, limit_reached, ms, target_rule, up_to_date, vcs_rule,
    watch_limit,
};
use serde_json::{Value as Json, json};
use std::time::Duration;
use watchgoose_types::{
    config::{RootConfig, Setting, SettingSource},
    limits::{Limit, LimitKind},
    paths::PathBytes,
    root_status::{
        AssertedState, EventLosses, EventProblem, EventSource, EventStatus, FailingTree,
        FinishedRun, FirstRead, LossReason, QueryStatus, QueryTimes, ReadTree, RootState,
        RootStatus, RunOutcome, Signal, StatePhase, Subscription, TreeSize, TreeState,
        Trigger, TriggerDefinition, UnreadablePath, UnreadablePaths, WatchedRoot,
        WholeTreeReads,
    },
    uncovered::UncoveredReason,
    units::{Millis, ProcessId},
};

pub fn root_config() -> RootConfig {
    RootConfig {
        always_crawl: by_default(false),
        content_hash_max_items: by_default(131_072),
        content_hash_warming: by_default(false),
        gc_age_ms: by_default((12 * HOUR).into()),
        gc_interval_ms: by_default(Some(DAY.into())),
        idle_timeout_ms: by_default(Some((5 * DAY).into())),
        ignored: vec![vcs_rule()],
        settle_ms: by_default(Millis(20)),
        suppress_recrawl_warnings: by_default(false),
    }
}

fn watched() -> WatchedRoot {
    WatchedRoot {
        tree: up_to_date(),
        watched_for_ms: (3 * HOUR).into(),
        size: TreeSize { files: 149_798, directories: 21_034, deleted: 12 },
        events: EventStatus {
            source: EventSource::Inotify,
            registered: 21_035,
            received: 912_345,
            losses: None,
            problem: None,
        },
        queries: QueryStatus {
            count: 1204,
            running: 0,
            times: Some(QueryTimes { usual_us: ms(1).into(), slowest_us: ms(38).into() }),
        },
        checks: checks(),
        uncovered: Vec::new(),
        unreadable: UnreadablePaths { count: 0, examples: Vec::new() },
        subscriptions: Vec::new(),
        triggers: Vec::new(),
        states: Vec::new(),
        config: root_config(),
        limits: vec![watch_limit()],
    }
}

pub fn root(path: PathBytes, watched: WatchedRoot) -> RootStatus {
    RootStatus { path, state: RootState::Watched(Box::new(watched)) }
}

pub fn healthy_root() -> RootStatus {
    root(in_home("dev/omicron"), watched())
}

fn busy() -> WatchedRoot {
    let mut config = root_config();
    config.ignored.insert(0, target_rule());
    WatchedRoot {
        size: TreeSize { files: 3204, directories: 411, deleted: 0 },
        subscriptions: vec![
            Subscription { name: "jj".to_owned(), process_id: Some(ProcessId(4123)) },
            Subscription { name: "language server".to_owned(), process_id: None },
        ],
        triggers: vec![trigger(
            "build",
            &["make", "-C", "/home/user/dev/nextest"],
            json!(["anyof", ["match", "**/*.rs", "wholename"]]),
        )],
        states: vec![AssertedState {
            name: "hg.update".to_owned(),
            phase: StatePhase::Asserted,
        }],
        uncovered: vec![group(
            UncoveredReason::SeveralLinks,
            312,
            &["dev/nextest/fixtures/a", "dev/nextest/fixtures/b"],
        )],
        config,
        ..watched()
    }
}

pub fn busy_healthy_root() -> RootStatus {
    root(in_home("dev/nextest"), busy())
}

fn troubled() -> WatchedRoot {
    let mut watched = busy();
    watched.watched_for_ms = (26 * HOUR).into();
    watched.size = TreeSize { files: 81_002, directories: 6204, deleted: 0 };
    watched.events.losses = Some(EventLosses {
        count: 3,
        last_ago_ms: (2 * MINUTE).into(),
        last_reason: LossReason::EventsDropped,
    });
    watched.queries = QueryStatus {
        count: 87,
        running: 1,
        times: Some(QueryTimes { usual_us: ms(45).into(), slowest_us: ms(2345).into() }),
    };
    watched.uncovered = vec![
        group(limit_reached(), 1204, &["dev/illumos-gate/usr/src/uts"]),
        group(UncoveredReason::Unreadable, 1, &["dev/illumos-gate/private"]),
        group(UncoveredReason::SeveralLinks, 300, &["dev/illumos-gate/proto/bin/sh"]),
        group(UncoveredReason::Unsettled, 12, &["dev/illumos-gate/new"]),
    ];
    watched.unreadable = UnreadablePaths {
        count: 1,
        examples: vec![UnreadablePath {
            path: in_home("dev/illumos-gate/private"),
            error: denied(),
        }],
    };
    let kind = LimitKind::InotifyWatches;
    watched.limits = vec![Limit { kind, used_by_watchgoose: 8190, allowed: Some(8192) }];
    watched
}

pub fn troubled_root() -> RootStatus {
    root(in_home("dev/illumos-gate"), troubled())
}

pub fn slow_root() -> RootStatus {
    let mut slow = watched();
    slow.uncovered = vec![group(UncoveredReason::NoEvents, 48_211, &[])];
    slow.queries.times =
        Some(QueryTimes { usual_us: ms(1900).into(), slowest_us: ms(12_400).into() });
    root(bytes("/net/files/photos"), slow)
}

pub fn root_without_events() -> RootStatus {
    let mut deaf = watched();
    let reason = LossReason::EventsDropped;
    deaf.events.problem =
        Some(EventProblem::ReadsWholeTree(WholeTreeReads { reason, syncs_in_a_row: 14 }));
    deaf.config.always_crawl = Setting { value: true, source: SettingSource::User };
    root(in_home("dev/busy"), deaf)
}

pub fn lossy_root() -> RootStatus {
    let mut lossy = troubled();
    lossy.tree = lacking_changes();
    root(in_home("dev/illumos-gate"), lossy)
}

pub fn root_of_a_newer_daemon() -> RootStatus {
    let mut root_status = watched();
    root_status.events.source = EventSource::Other("fanotify".to_owned());
    root_status.events.problem = Some(EventProblem::Other("queue_shared".to_owned()));
    let reason = UncoveredReason::Other("snapshot".to_owned());
    root_status.uncovered = vec![group(reason, 2, &["dev/newer/a", "dev/newer/b"])];
    root(in_home("dev/newer"), root_status)
}

pub fn root_without_journal() -> RootStatus {
    let mut root_status = watched();
    root_status.events.source = EventSource::ReadDirectoryChanges;
    root_status.events.problem = Some(EventProblem::JournalUnusable(denied()));
    root(bytes(r"D:\src"), root_status)
}

pub fn missing_root() -> RootStatus {
    let mut missing = watched();
    missing.tree = TreeState::Failing(gone());
    root(in_home("dev/moved"), missing)
}

pub fn first_read_root() -> RootStatus {
    let running_for_ms = Some(Millis(12_000));
    let mut reading = watched();
    reading.tree = TreeState::FirstRead(FirstRead { running_for_ms });
    reading.watched_for_ms = Millis(12_000);
    reading.queries = QueryStatus { count: 0, running: 0, times: None };
    root(in_home("dev/linux"), reading)
}

pub fn catching_up_root() -> RootStatus {
    let mut reading = watched();
    reading.tree = TreeState::Read(ReadTree {
        sync_running_for_ms: Some(Millis(3000)),
        lacks_changes: true,
    });
    root(in_home("dev/linux"), reading)
}

pub fn failing_root() -> RootStatus {
    let mut failing = watched();
    let failing_for_ms = Some((3 * MINUTE).into());
    failing.tree = TreeState::Failing(FailingTree { error: denied(), failing_for_ms });
    root(in_home("dev/propolis"), failing)
}

pub fn ended_root() -> RootStatus {
    let state = RootState::Ended("the directory was deleted".to_owned());
    RootStatus { path: in_home("dev/old"), state }
}

pub fn unwatched_root() -> RootStatus {
    RootStatus { path: bytes("/etc"), state: RootState::NotWatched }
}

pub fn restoring_root() -> RootStatus {
    RootStatus { path: in_home("dev/usb"), state: RootState::Restoring }
}

pub fn trigger(name: &str, command: &[&str], expression: Json) -> Trigger {
    Trigger {
        name: name.to_owned(),
        definition: Some(TriggerDefinition {
            command: command.iter().map(|word| bytes(word)).collect(),
            relative_root: None,
            expression: Some(expression).filter(|expression| !expression.is_null()),
        }),
        was_restored: false,
        running: None,
        last_run: None,
    }
}

pub fn ended(outcome: RunOutcome) -> Option<FinishedRun> {
    let ended_ago_ms = Millis(12_000);
    Some(FinishedRun { ended_ago_ms, took_ms: Millis(150), files: 1, outcome })
}

pub fn root_with_triggers(triggers: Vec<Trigger>) -> RootStatus {
    root(in_home("dev/omicron"), WatchedRoot { triggers, ..watched() })
}

pub fn root_with_failed_triggers() -> RootStatus {
    let rust = || json!(["anyof", ["match", "**/*.rs", "wholename"]]);
    let failed = |name, outcome| Trigger {
        last_run: ended(outcome),
        ..trigger(name, &["cargo", "fmt"], rust())
    };
    let kill = Signal { number: 9, name: Some("SIGKILL".to_owned()) };
    let error = "can't run cargo in /home/user/dev/omicron: No such file or directory (os \
                 error 2)";
    root_with_triggers(vec![
        trigger("fine", &["true"], Json::Null),
        failed("exit", RunOutcome::Exited(101)),
        failed("windows", RunOutcome::Exited(0xc000_0005_u32 as i32)),
        failed("signal", RunOutcome::Signalled(kill)),
        failed("start", RunOutcome::NotStarted(Some(error.to_owned()))),
        failed("unknown", RunOutcome::Unknown(denied())),
        failed("newer", RunOutcome::Other("out_of_memory".to_owned())),
    ])
}

pub fn extreme_root() -> RootStatus {
    let mut extreme = watched();
    extreme.watched_for_ms = Duration::MAX.into();
    extreme.size = TreeSize { files: u64::MAX, directories: u64::MAX, deleted: u64::MAX };
    extreme.events.losses = Some(EventLosses {
        count: u64::MAX,
        last_ago_ms: Millis(0),
        last_reason: LossReason::SystemCall(denied()),
    });
    extreme.queries = QueryStatus {
        count: u64::MAX,
        running: u64::MAX,
        times: Some(QueryTimes {
            usual_us: Duration::ZERO.into(),
            slowest_us: Duration::MAX.into(),
        }),
    };
    extreme.triggers = (1..=1000)
        .map(|n| trigger(&format!("trigger-{n}"), &["x"; 200], json!(["true"])))
        .collect();
    let reasons = all_reasons().into_iter();
    extreme.uncovered = reasons.map(|reason| group(reason, u64::MAX, &[])).collect();
    extreme.checks.pause_ms = Duration::MAX.into();
    root(bytes(&format!("/{}", "very-long-name/".repeat(12))), extreme)
}
