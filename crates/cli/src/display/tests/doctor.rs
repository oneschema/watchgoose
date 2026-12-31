// SPDX-License-Identifier: MPL-2.0

use super::{
    samples::{
        HOME, bytes, clock,
        daemon::daemon,
        in_home,
        root::{
            ended_root, failing_root, first_read_root, healthy_root, restoring_root,
            root_config, root_with_failed_triggers, slow_root, troubled_root,
        },
    },
    snapshots::{NARROW, WIDTH, check},
};
use crate::{
    display::{
        command_line::Shell,
        doctor::{
            Question, write_fixes, write_question, write_report, write_verbose_report,
        },
    },
    doctor::{
        facts::{
            Daemon, DaemonProcess, Facts, Inotify, InotifyLimitFacts, Known, OtherDaemon,
            Project, Root,
        },
        fix::Change,
        problem::{Builds, LimitUse, Problem, Reader},
        programs::{Program, ProgramKind, Programs},
        report::{Check, Finding, Fine, FixOutcome, FixReport, FixResult, Report, Topic},
        restart::{ManualRestart, Restart},
    },
    registry::{NewerState, SavedPath, SavedPaths},
    sysctl::{InotifyLimit, Way},
    system::DirectoryState,
};
use std::{path::PathBuf, slice::from_ref};
use watchy_types::{
    config::{DaemonConfig, IgnoreRule, IgnoreSource, IgnoredPart},
    daemon_status::DaemonStatus,
    hello::{Incompatible, InstanceId},
    root_status::{RootState, RootStatus},
    stat::Timestamp,
    units::{Millis, ProcessId},
};

const STARTED_BY_WATCHY: DaemonProcess = DaemonProcess {
    id: Some(ProcessId(41_327)),
    instance_id: Some(InstanceId(String::new())),
    was_replaced: false,
    is_restartable: true,
};

const MODIFIED: Timestamp = Timestamp { secs: 1_798_590_000, nanos: 0 };

fn running(status: DaemonStatus) -> Daemon {
    Daemon::Running {
        status: Box::new(status),
        process: STARTED_BY_WATCHY,
        save_warning: None,
    }
}

fn root(status: &RootStatus) -> Root {
    let settings = match &status.state {
        RootState::Watched(watched) => watched.config.clone(),
        RootState::NotWatched | RootState::Restoring | RootState::Ended(_) => {
            root_config()
        }
    };
    Root {
        path: status.path.clone(),
        state: Some(status.state.clone()),
        opened: Ok(Ok(())),
        project: Ok(Ok(Project {
            unknown_settings: Vec::new(),
            mistake: None,
            settings,
        })),
    }
}

fn program(path: &str, kind: ProgramKind) -> Option<Program> {
    Some(Program { path: PathBuf::from(path), kind })
}

fn limit(used: u64, allowed: u64) -> Known<InotifyLimitFacts> {
    Ok(InotifyLimitFacts { used, allowed, configured: None })
}

fn healthy() -> Facts {
    with_roots(vec![healthy_root()])
}

fn with_roots(roots: Vec<RootStatus>) -> Facts {
    let this = "/home/user/.local/bin/watchy";
    let status = daemon(roots.clone());
    Facts {
        program_modified: Ok(None),
        program_version: "0.1.0",
        config: Ok(Ok(status.config.clone())),
        daemon: running(status),
        other_daemons: Some(Ok(Vec::new())),
        state_directory: Some(Ok(DirectoryState::Private)),
        saved_watches: Ok(SavedPaths::Paths(
            roots
                .iter()
                .map(|root| SavedPath { path: root.path.clone(), has_triggers: false })
                .collect(),
        )),
        inotify: Some(Inotify {
            is_host_limit: false,
            watches: limit(27_300, 524_288),
            instances: limit(12, 128),
        }),
        programs: Ok(Programs {
            this: PathBuf::from(this),
            watchy: program(this, ProgramKind::ThisProgram),
            watchman: program("/home/user/.local/bin/watchman", ProgramKind::ThisProgram),
        }),
        site_spawner: Ok(Ok(())),
        lost_restriction: Ok(None),
        roots: roots.iter().map(root).collect(),
    }
}

fn changed<F: FnOnce(&mut Facts)>(change: F) -> Facts {
    let mut facts = healthy();
    change(&mut facts);
    facts
}

fn inotify<F: FnOnce(&mut Inotify)>(change: F) -> Facts {
    changed(|facts| change(facts.inotify.as_mut().expect("the sample has it")))
}

fn stopped() -> Facts {
    changed(|facts| {
        facts.daemon = Daemon::NotRunning;
        for root in &mut facts.roots {
            root.state = None;
        }
    })
}

fn reports(facts: &[Facts]) -> Vec<Report> {
    facts.iter().map(Facts::check).collect()
}

fn problems(facts: &Facts) -> Vec<Problem> {
    let checks = facts.check().checks;
    checks.iter().filter_map(Check::problem).cloned().collect()
}

fn changes(facts: &Facts) -> Vec<Change> {
    let clock = clock();
    let reader = Reader { shell: Shell { socket: None, home: None }, clock: &clock };
    facts.check().checks.iter().filter_map(|check| check.change(reader)).collect()
}

#[test]
fn all_is_well() {
    let facts = [healthy(), stopped()];
    for facts in &facts {
        assert_eq!(problems(facts), []);
        assert!(facts.check().is_all_well(), "{:?}", facts.check());
    }
    check("doctor-healthy", WIDTH, write_report, &reports(&facts));
    check("doctor-verbose", WIDTH, write_verbose_report, &reports(&facts));
}

fn saved_only(has_triggers: bool, change: fn(&mut Root)) -> Facts {
    changed(|facts| {
        facts.daemon = running(daemon(Vec::new()));
        facts.roots[0].state = None;
        change(&mut facts.roots[0]);
        let Ok(SavedPaths::Paths(saved)) = &mut facts.saved_watches else {
            panic!("the sample has saved watches")
        };
        saved[0].has_triggers = has_triggers;
    })
}

#[test]
fn saved_watches_that_didnt_return() {
    let invalid = |root: &mut Root| {
        root.project = Ok(Err("ignore_vcs must be an array of strings".to_owned()));
    };
    let mut other_file = saved_only(true, invalid);
    if let Daemon::Running { process, .. } = &mut other_file.daemon {
        process.is_restartable = false;
    }
    let facts = [
        saved_only(true, invalid),
        saved_only(true, |_| {}),
        saved_only(false, |root| {
            root.opened = Ok(Err("Permission denied (os error 13)".to_owned()));
        }),
        other_file,
    ];
    let is_well: Vec<_> = facts.iter().map(|it| it.check().is_all_well()).collect();
    assert_eq!(is_well, [false, false, false, true]);
    check("doctor-saved-only", WIDTH, write_report, &reports(&facts));
}

#[test]
fn saved_triggers_need_a_daemon() {
    let mut facts = saved_only(true, |_| {});
    facts.daemon = Daemon::NotRunning;
    assert!(facts.check().is_all_well(), "a stopped daemon can be what the user wants");
    check("doctor-stopped-triggers", WIDTH, write_report, &reports(from_ref(&facts)));
}

#[test]
fn the_daemon() {
    let daemon_is = |daemon: Daemon| changed(|facts| facts.daemon = daemon);
    let other_build = |was_replaced| {
        daemon_is(Daemon::Incompatible {
            error: Incompatible::OtherBuild {
                program_version: "0.1.0".to_owned(),
                daemon_version: "0.1.0".to_owned(),
            },
            process: DaemonProcess { was_replaced, ..STARTED_BY_WATCHY },
            program_modified: Some(Timestamp { secs: 1_798_500_000, nanos: 0 }),
        })
    };
    let file_differs = changed(|facts| {
        let program_modified = Some(Timestamp { secs: 1_798_500_000, nanos: 0 });
        facts.daemon = running(DaemonStatus { program_modified, ..daemon(Vec::new()) });
        facts.program_modified = Ok(Some(MODIFIED));
    });
    let started_otherwise = daemon_is(Daemon::Running {
        status: Box::new(daemon(Vec::new())),
        process: DaemonProcess {
            was_replaced: true,
            is_restartable: false,
            ..STARTED_BY_WATCHY
        },
        save_warning: None,
    });
    let older = DaemonStatus { daemon_version: "0.0.9".to_owned(), ..daemon(Vec::new()) };
    let newer =
        DaemonStatus { daemon_version: "0.10.0".to_owned(), ..daemon(Vec::new()) };
    let facts = [
        daemon_is(Daemon::NotListening(Some(ProcessId(41_327)))),
        daemon_is(Daemon::Silent {
            why: "it didn't answer within 5 seconds".to_owned(),
            process: Some(ProcessId(41_327)),
        }),
        daemon_is(Daemon::CantConnect("Permission denied (os error 13)".to_owned())),
        daemon_is(Daemon::SeesOtherFiles),
        daemon_is(Daemon::OtherProgram {
            socket: PathBuf::from("/tmp/sock"),
            answer: "unknown command watchy-hello".to_owned(),
        }),
        other_build(true),
        other_build(false),
        file_differs,
        started_otherwise,
        daemon_is(running(older)),
        daemon_is(running(newer)),
        changed(|facts| {
            let other = |process, socket| OtherDaemon {
                process: ProcessId(process),
                program: bytes("/opt/old/watchy"),
                socket,
            };
            let socket = Some(bytes("/tmp/my `test`/sock"));
            facts.other_daemons = Some(Ok(vec![other(8, socket), other(10, None)]));
        }),
    ];
    check("doctor-daemon", WIDTH, write_report, &reports(&facts));
}

fn safe_restart() -> Restart {
    let restart = Restart::new(&healthy());
    let Restart::Safe(instance) = &restart else { panic!("it's safe: {restart:?}") };
    let DaemonProcess { instance_id, .. } = STARTED_BY_WATCHY;
    assert_eq!(Some(instance), instance_id.as_ref());
    restart
}

#[test]
fn only_an_older_daemon_is_restarted() {
    let found = |version: &str, was_replaced, is_restartable| {
        let status =
            DaemonStatus { daemon_version: version.to_owned(), ..daemon(Vec::new()) };
        let process = DaemonProcess { was_replaced, is_restartable, ..STARTED_BY_WATCHY };
        let daemon =
            Daemon::Running { status: Box::new(status), process, save_warning: None };
        problems(&changed(|facts| facts.daemon = daemon))
    };
    let other = |version: &str, restart| {
        [Problem::OtherVersion { daemon: version.to_owned(), program: "0.1.0", restart }]
    };
    assert_eq!(found("0.1.0", false, true), []);
    assert_eq!(found("0.1.0", true, true), [Problem::ProgramReplaced(safe_restart())]);
    assert_eq!(found("0.0.9", false, true), other("0.0.9", safe_restart()));
    assert_eq!(found("0.10.0", false, true), other("0.10.0", Restart::OlderProgram));
    assert_eq!(
        found("1.0.0-dev", false, true),
        other("1.0.0-dev", Restart::UnknownOrder(ManualRestart::WithWatchy))
    );

    let manual = || Restart::Manual(ManualRestart::AsStarted);
    assert_eq!(found("0.1.0", false, false), []);
    assert_eq!(found("0.1.0", true, false), [Problem::ProgramReplaced(manual())]);
    assert_eq!(found("0.0.9", false, false), other("0.0.9", manual()));
    assert_eq!(found("0.10.0", false, false), other("0.10.0", Restart::OlderProgram));
    assert_eq!(
        found("1.0.0-dev", false, false),
        other("1.0.0-dev", Restart::UnknownOrder(ManualRestart::AsStarted))
    );
}

#[test]
fn new_settings_restart_a_development_build_only_with_the_same_build() {
    let found = |version: &'static str, daemon_modified, program_modified| {
        problems(&changed(|facts| {
            config_in(facts).settings.settle_ms.value = Millis(30);
            facts.daemon = running(DaemonStatus {
                daemon_version: version.to_owned(),
                program_modified: daemon_modified,
                ..daemon(Vec::new())
            });
            facts.program_version = version;
            facts.program_modified = Ok(program_modified);
        }))
    };
    let file = healthy().config.expect("known").expect("valid").file;
    let settings_changed =
        |restart| Problem::SettingsChanged { file: file.clone(), restart };
    let unknown = Restart::UnknownOrder(ManualRestart::WithWatchy);
    let other = Timestamp { secs: MODIFIED.secs - 60, nanos: 0 };
    for version in ["0.3.0", "0.3.0-dev"] {
        let safe = [settings_changed(safe_restart())];
        assert_eq!(found(version, None, None), safe, "{version}");
        assert_eq!(found(version, Some(MODIFIED), Some(MODIFIED)), safe, "{version}");
        let other_build = found(version, Some(other), Some(MODIFIED));
        let expected = settings_changed(unknown.clone());
        assert!(other_build.contains(&expected), "{version}: {other_build:?}");
    }
}

type Obstacle = (fn(&mut Facts), Restart);

#[test]
fn every_reason_to_restart_is_checked_in_the_same_way() {
    let with = |version: &str, change: fn(&mut Facts)| {
        let mut status = daemon(Vec::new());
        status.config.settings.settle_ms.value = Millis(30);
        status.daemon_version = version.to_owned();
        changed(|facts| {
            facts.daemon = running(status);
            change(facts);
        })
    };
    let obstacles: [Obstacle; 6] = [
        (
            |facts| {
                facts.saved_watches = Ok(SavedPaths::Newer(NewerState {
                    path: "/state".into(),
                    found: "format 2".to_owned(),
                }));
            },
            Restart::WatchesOfNewerVersion,
        ),
        (
            |facts| facts.site_spawner = Ok(Err("it's gone".to_owned())),
            Restart::CantStart("it's gone".to_owned()),
        ),
        (
            |facts| facts.config = Ok(Err("a mistake".to_owned())),
            Restart::InvalidSettings,
        ),
        (|facts| facts.program_version = "0.0.8", Restart::OlderProgram),
        (
            |facts| {
                if let Daemon::Running { process, .. } = &mut facts.daemon {
                    process.instance_id = None;
                }
            },
            Restart::Manual(ManualRestart::WithWatchy),
        ),
        (
            |facts| {
                if let Daemon::Running { save_warning, .. } = &mut facts.daemon {
                    *save_warning = Some("The disk is full".to_owned());
                }
            },
            Restart::CantSave,
        ),
    ];
    for version in ["0.0.9", "0.1.0"] {
        let facts = with(version, |_| {});
        let Restart::Safe(safe) = safe_restart() else { panic!("it's safe") };
        let offered = changes(&facts);
        assert!(!offered.is_empty(), "{version}");
        for change in offered {
            assert_eq!(change, Change::RestartDaemon(safe.clone()));
        }
        for (obstruct, expected) in &obstacles {
            let facts = with(version, *obstruct);
            assert_eq!(Restart::new(&facts), *expected);
            assert_eq!(changes(&facts), [], "{version} {expected:?}");
        }
    }
}

type Reason = (fn(&mut Facts), fn(Restart) -> Problem, Restart);

fn change_build(facts: &mut Facts) {
    facts.program_modified = Ok(Some(MODIFIED));
}

fn other_development_build() -> Incompatible {
    let version = || "0.1.0".to_owned();
    Incompatible::OtherBuild { program_version: version(), daemon_version: version() }
}

#[test]
fn no_advice_to_restart_leaves_out_an_obstacle() {
    let unknown = Restart::UnknownOrder(ManualRestart::WithWatchy);
    let reasons: [Reason; 3] = [
        (
            change_build,
            |restart| {
                let builds = Builds {
                    daemon_version: "0.1.0".to_owned(),
                    daemon_modified: None,
                    program_version: "0.1.0",
                    program_modified: Some(MODIFIED),
                };
                Problem::OtherBuild { builds, restart }
            },
            unknown.clone(),
        ),
        (
            |facts| {
                facts.daemon = Daemon::Incompatible {
                    error: other_development_build(),
                    process: STARTED_BY_WATCHY,
                    program_modified: None,
                };
            },
            |restart| {
                let error = other_development_build();
                Problem::Incompatible { error, builds: None, restart }
            },
            unknown,
        ),
        (
            |facts| {
                let config = config_in(facts);
                config.settings.settle_ms.value = Millis(30);
                config.file = None;
            },
            |restart| {
                let used = daemon(Vec::new()).config.file;
                Problem::OtherSettingsFile { used, ours: None, restart }
            },
            Restart::WithOtherConfigFile,
        ),
    ];
    for (reason, problem, expected) in reasons {
        let check = |facts: &Facts, restart| {
            let found = problems(facts);
            let expected = problem(restart);
            assert!(found.contains(&expected), "{expected:?} is in {found:?}");
            assert_eq!(changes(facts), []);
        };
        let mut facts = changed(reason);
        check(&facts, expected);
        // <llm-prose>
        // We use the outer `Err` (checking the program named by `start-daemon-with`
        // didn't finish) instead of `Ok(Err(..))` (we found a problem with that program).
        // With `Ok(Err(..))`, `check_settings` returns `Problem::CantStart` before
        // comparing the settings, so `Problem::SettingsChanged` or
        // `Problem::OtherSettingsFile` wouldn't be reported.
        // </llm-prose>
        facts.site_spawner = Err("it hangs".to_owned());
        check(&facts, Restart::CantStart("it hangs".to_owned()));
        facts.saved_watches = Ok(SavedPaths::Newer(NewerState {
            path: "/state".into(),
            found: "format 2".to_owned(),
        }));
        check(&facts, Restart::WatchesOfNewerVersion);
        if let Daemon::Running { save_warning, .. } = &mut facts.daemon {
            *save_warning = Some("The disk is full".to_owned());
            check(&facts, Restart::CantSave);
        }
    }
}

#[test]
fn what_stands_in_the_way_of_a_restart() {
    let blocked = |change: fn(&mut Facts)| {
        changed(|facts| {
            change_build(facts);
            change(facts);
        })
    };
    let facts = [
        blocked(|facts| facts.config = Ok(Err("in config.toml, line 1".to_owned()))),
        blocked(|facts| {
            facts.site_spawner = Ok(Err(
                "`start-daemon-with` in /home/user/.config/watchy/config.toml names /x, which \
                 isn't a program that you can run"
                    .to_owned(),
            ));
        }),
    ];
    check("doctor-blocked-restart", WIDTH, write_report, &reports(&facts));
}

fn config_in(facts: &mut Facts) -> &mut DaemonConfig {
    let config = facts.config.as_mut().expect("known").as_mut();
    config.expect("valid")
}

#[test]
fn files_and_settings() {
    let directory = |state| changed(|facts| facts.state_directory = Some(Ok(state)));
    let path = || PathBuf::from("/home/user/.local/state/watchy/user-state");
    let cant_save = |warning: &str| Daemon::Running {
        status: Box::new(daemon(Vec::new())),
        process: STARTED_BY_WATCHY,
        save_warning: Some(warning.to_owned()),
    };
    let facts = [
        directory(DirectoryState::OthersCanRead(path())),
        directory(DirectoryState::OthersCanWrite(path())),
        directory(DirectoryState::OfAnotherUser(path())),
        changed(|facts| {
            facts.saved_watches = Err("the file ends too early".to_owned());
        }),
        changed(|facts| {
            let config = config_in(facts);
            config.settings.settle_ms.value = Millis(30);
            facts.daemon = cant_save(
                "The watches and triggers can't be saved to /home/user/state: No space left \
                 on device (os error 28). They work, but if the daemon restarts, the latest \
                 changes to them are lost. The daemon keeps trying to save them",
            );
        }),
        changed(|facts| {
            facts.daemon = cant_save(
                "The watches and triggers can't be saved to /home/user/state: another program \
                 has changed it. They work, but if the daemon restarts, the latest changes to \
                 them are lost. Restart the daemon to use the watches that are in the file",
            );
        }),
        changed(|facts| {
            facts.saved_watches = Ok(SavedPaths::Newer(NewerState {
                path: "/home/user/.local/state/watchy/state".into(),
                found: "format 2".to_owned(),
            }));
        }),
        changed(|facts| {
            facts.config =
                Ok(Err("in /home/user/.config/watchy/config.toml, line 1".to_owned()));
        }),
        changed(|facts| {
            let config = config_in(facts);
            config.settings.settle_ms.value = Millis(30);
        }),
        changed(|facts| {
            let config = config_in(facts);
            config.settings.settle_ms.value = Millis(30);
            let file = config.file.as_mut().expect("the sample has one");
            file.path = Some(in_home("other.toml"));
        }),
    ];
    check("doctor-files", WIDTH, write_report, &reports(&facts));
}

#[test]
fn a_missing_state_file_is_only_fine_if_there_is_nothing_to_save() {
    let with = |roots, is_restartable| {
        let mut facts = with_roots(roots);
        facts.saved_watches = Ok(SavedPaths::NoFile);
        if let Daemon::Running { process, .. } = &mut facts.daemon {
            process.is_restartable = is_restartable;
        }
        facts
    };
    let found = |facts: &Facts| {
        let checks = facts.check().checks.into_iter();
        let mut saved = checks.filter(|check| check.topic == Topic::SavedWatches);
        saved.next().expect("the check is there").finding
    };
    let gone = with(vec![healthy_root()], true);
    assert_eq!(found(&gone), Problem::StateFileGone.into());
    assert_eq!(found(&with(vec![ended_root()], true)), Fine::Nothing.into());
    let other = with(vec![healthy_root()], false);
    assert_eq!(found(&other), Fine::NoStateFile.into());
    check("doctor-no-state-file", WIDTH, write_verbose_report, &reports(&[gone, other]));
}

fn refused(used: u64, allowed: u64, configured: Option<u64>) -> Facts {
    let mut facts = with_roots(vec![troubled_root()]);
    let inotify = facts.inotify.as_mut().expect("the sample has it");
    inotify.watches = Ok(InotifyLimitFacts { used, allowed, configured });
    facts
}

#[test]
fn limits() {
    let in_container = inotify(|inotify| {
        inotify.is_host_limit = true;
        inotify.instances = limit(12, 14);
    });
    let facts = [
        refused(8192, 8192, None),
        in_container,
        refused(8192, 8192, Some(1_048_576)),
        refused(8192, 1_048_576, Some(1_048_576)),
    ];
    check("doctor-limits", WIDTH, write_report, &reports(&facts));
}

#[test]
fn a_limit_is_nearly_used_up_from_four_fifths_on() {
    let with = |watches| inotify(|inotify| inotify.watches = limit(watches, 1000));
    assert_eq!(problems(&with(799)), []);
    let facts = InotifyLimitFacts { used: 800, allowed: 1000, configured: None };
    let limit = InotifyLimit::Watches;
    let limit = LimitUse { limit, facts, refused: 0, is_host_limit: false };
    assert_eq!(problems(&with(800)), [Problem::LimitNearlyReached(limit)]);
}

fn new_watch_limit(facts: &Facts) -> Option<u64> {
    changes(facts).into_iter().find_map(|change| match change {
        Change::RaiseLimit(sysctl) => Some(sysctl.value),
        Change::RestartDaemon(_) | Change::MakePrivate(_) => None,
    })
}

#[test]
fn the_new_limit_has_room_for_what_was_refused_and_is_only_set_once() {
    let mut facts = refused(27_300, 524_288, None);
    if let Some(RootState::Watched(watched)) = &mut facts.roots[0].state {
        watched.uncovered[0].count = 2_000_000;
    }
    assert_eq!(new_watch_limit(&facts), Some(2 * (27_300 + 2_000_000)));

    let first = new_watch_limit(&refused(8192, 8192, None));
    assert_eq!(first, Some(1_048_576));
    for allowed in [8192, 1_048_576] {
        assert_eq!(new_watch_limit(&refused(8192, allowed, first)), None, "{allowed}");
    }
}

#[test]
fn programs() {
    const THIS: &str = "/opt/new/watchy";
    let with = |watchy: Option<Program>, watchman| {
        changed(|facts| {
            let this = PathBuf::from(THIS);
            facts.programs = Ok(Programs { this, watchy, watchman });
        })
    };
    let this = || program(THIS, ProgramKind::ThisProgram);
    let watchman = |kind| program("/usr/bin/watchman", kind);
    let facts = [
        with(this(), None),
        with(this(), watchman(ProgramKind::Watchman)),
        with(this(), watchman(ProgramKind::OtherWatchy)),
        with(this(), watchman(ProgramKind::Other)),
        with(
            program("/usr/bin/watchy", ProgramKind::OtherWatchy),
            watchman(ProgramKind::SameAsWatchy),
        ),
        Facts {
            daemon: Daemon::NotRunning,
            ..with(program("/usr/bin/watchy", ProgramKind::OtherWatchy), this())
        },
        with(program("/usr/bin/watchy", ProgramKind::Other), this()),
        with(None, this()),
    ];
    check("doctor-programs", WIDTH, write_report, &reports(&facts));
}

#[test]
fn watched_directories() {
    let with = |status: RootStatus, change: fn(&mut Root)| {
        let mut facts = with_roots(vec![status]);
        change(&mut facts.roots[0]);
        facts
    };
    let same = |_: &mut Root| {};
    let facts = [
        with(failing_root(), same),
        with(ended_root(), same),
        with(restoring_root(), same),
        with(first_read_root(), same),
        with(slow_root(), same),
        with(root_with_failed_triggers(), same),
        with(healthy_root(), |root| {
            root.opened = Err("it took more than 2 seconds".to_owned());
        }),
        with(healthy_root(), |root| {
            root.project = Ok(Err(
                "in /home/user/dev/omicron/.watchmanconfig, ignore_vcs must be an array of strings"
                    .to_owned(),
            ));
        }),
        with(healthy_root(), |root| {
            let project = root.project.as_mut().expect("known").as_mut().expect("valid");
            project.mistake =
                Some("ignore_dirs has an empty path, which is ignored".to_owned());
        }),
        with(healthy_root(), |root| {
            let project = root.project.as_mut().expect("known").as_mut().expect("valid");
            project.unknown_settings =
                vec!["ignore-dirs".to_owned(), "x`. Run `evil".to_owned()];
        }),
        with(healthy_root(), |root| {
            let mut config = root_config();
            config.ignored.push(IgnoreRule {
                directory: bytes("out"),
                part: IgnoredPart::Directory,
                source: IgnoreSource::ProjectIgnoreDirs,
            });
            let project = root.project.as_mut().expect("known").as_mut().expect("valid");
            project.settings = config;
        }),
    ];
    check("doctor-directories", WIDTH, write_report, &reports(&facts));
}

#[test]
fn the_users_own_rules_are_no_change_of_the_project() {
    let mut status = healthy_root();
    if let RootState::Watched(watched) = &mut status.state {
        watched.config.ignored.push(IgnoreRule {
            directory: bytes("out"),
            part: IgnoredPart::Directory,
            source: IgnoreSource::UserIgnoreDirs,
        });
    }
    let mut facts = with_roots(vec![status]);
    let project = facts.roots[0].project.as_mut().expect("known").as_mut();
    project.expect("valid").settings = root_config();
    assert_eq!(problems(&facts), []);
}

#[test]
fn what_cant_be_checked_is_never_fine() {
    let unknown = || "it took more than 2 seconds".to_owned();
    let mut facts = healthy();
    facts.program_modified = Err(unknown());
    facts.other_daemons = Some(Err(unknown()));
    facts.state_directory = Some(Err(unknown()));
    let inotify = facts.inotify.as_mut().expect("the sample has it");
    inotify.watches = Err(unknown());
    inotify.instances = Err(unknown());
    facts.programs = Err(unknown());
    facts.config = Err(unknown());
    facts.roots[0].project = Err(unknown());
    let report = facts.check();
    assert!(!report.is_all_well());
    let unknown = report.checks.iter().filter(|check| match check.finding {
        Finding::Unknown(_) => true,
        Finding::Fine(_) | Finding::Problem(_) => false,
    });
    assert_eq!(unknown.count(), 9, "{report:?}");
    let fine = report.checks.iter().filter(|check| check.is_fine());
    let fine: Vec<_> = fine.map(|check| check.topic).collect();
    assert_eq!(fine, [Topic::Daemon, Topic::SavedWatches], "{report:?}");
    check("doctor-unknown", WIDTH, write_report, &[report]);
}

#[test]
fn settings_arent_fine_if_a_look_at_them_didnt_finish() {
    let looks: [fn(&mut Facts); 2] = [
        |facts| facts.lost_restriction = Err("it hangs".to_owned()),
        |facts| facts.site_spawner = Err("it hangs".to_owned()),
    ];
    for look in looks {
        let checks = changed(look).check().checks;
        let settings = checks.iter().find(|check| check.topic == Topic::Settings);
        let finding = settings.map(|check| &check.finding);
        assert_eq!(finding, Some(&Finding::Unknown("it hangs".to_owned())));
    }
}

#[test]
fn many_troubles() {
    let mut facts = with_roots(vec![troubled_root(), healthy_root()]);
    let status = DaemonStatus {
        daemon_version: "0.0.9".to_owned(),
        ..daemon(vec![troubled_root(), healthy_root()])
    };
    facts.daemon = running(status);
    let limits = facts.inotify.as_mut().expect("the sample has it");
    limits.watches = limit(8192, 8192);
    let report = facts.check();
    check("doctor-troubled", WIDTH, write_report, from_ref(&report));
    check("doctor-narrow", NARROW, write_report, from_ref(&report));

    let home = bytes(HOME);
    let clock = clock();
    let shell = Shell { socket: None, home: Some(&home) };
    let reader = Reader { shell, clock: &clock };
    let checks = report.checks.iter();
    let fixable = checks.filter_map(|check| Some((check, check.change(reader)?)));
    let fixable: Vec<_> = fixable.collect();
    let mut questions = Vec::new();
    for (check, change) in &fixable {
        for way in [Way::Directly, Way::WithSudo] {
            questions.push(Question { topic: check.topic, change, way });
        }
    }
    check("doctor-questions", WIDTH, write_question, &questions);

    let outcomes = [
        FixOutcome::Fixed,
        FixOutcome::NoEffect,
        FixOutcome::Failed("the daemon is still running after 60 seconds".to_owned()),
        FixOutcome::Declined,
        FixOutcome::LeftToAdministrator,
    ];
    let results = outcomes.into_iter().flat_map(|outcome| {
        let checks = match outcome {
            FixOutcome::LeftToAdministrator => &fixable[1..],
            FixOutcome::Fixed
            | FixOutcome::NoEffect
            | FixOutcome::Failed(_)
            | FixOutcome::Declined => &fixable[..],
        };
        checks.iter().map(move |(check, change)| FixResult {
            check: (*check).clone(),
            change: change.clone(),
            outcome: outcome.clone(),
        })
    });
    let after = healthy().check();
    let fixes = [
        FixReport { results: results.collect(), after: after.clone() },
        FixReport { results: Vec::new(), after },
    ];
    check("doctor-fixes", WIDTH, write_fixes, &fixes);
}
