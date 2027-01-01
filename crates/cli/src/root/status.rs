// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Nothing here waits for a sync, because people inspect status when a sync is stuck.
//! Output omits all file names except the root's path so people can share it.
// </llm-prose>

use super::{Root, actor::Message, barrier::describe_loss};
use crate::{
    system::WATCHER,
    value::{Value, count, ms, precise_ms},
};
use gander::{
    CrawlReason, Uncovered,
    stats::{
        CheckStatus, FileSystem, JournalLosses, JournalStep, JournalUse, PastSync,
        RootStats, ViewSize, WindowsStats,
    },
};
use std::{collections::BTreeMap, time::Duration};
use watchgoose_sys::CaseSensitivity;

impl Root {
    pub async fn status(&self) -> Value {
        let (recrawls, is_cancelled) = {
            let status = self.status.borrow();
            (status.recrawls, status.ended.is_some())
        };
        let uptime = i64::try_from(self.started.elapsed().as_secs()).unwrap_or(i64::MAX);
        let stats = self.stats().await;
        let describe = |to_value: fn(&RootStats) -> Value| {
            stats.as_ref().map_or(Value::Null, to_value)
        };
        let queries = self.ask(|reply| Message::DescribeQueries { reply }).await;
        let (running, past) = queries.unwrap_or((Value::Null, Value::Null));
        Value::object([
            ("path", Value::path(self.path())),
            ("watcher", Value::text(WATCHER)),
            ("uptime", Value::Int(uptime)),
            ("case_sensitive", Value::Bool(self.case == CaseSensitivity::Sensitive)),
            (
                "done_initial",
                describe(|stats| Value::Bool(stats.syncs.last_crawl.is_some())),
            ),
            ("cancelled", Value::Bool(is_cancelled)),
            ("crawl-status", describe(crawl_status)),
            (
                "recrawl_info",
                Value::object([("count", Value::Int(recrawls.cast_signed()))]),
            ),
            ("queries", running),
            ("watchgoose_queries", past),
            ("watchgoose_syncs", describe(syncs)),
            ("watchgoose_checks", describe(checks)),
            ("watchgoose_uncovered", describe(uncovered)),
            ("watchgoose_view", describe(view_size)),
        ])
    }

    pub async fn watcher_info(&self) -> Value {
        let Some(stats) = self.stats().await else {
            return no_watcher_info();
        };
        let watcher = Value::object([
            ("total_event_count", Value::Int(stats.watcher.events.cast_signed())),
            ("watchgoose_watches", count(stats.watcher.watches)),
            ("watchgoose_lost_events", Value::Int(stats.losses.cast_signed())),
            ("watchgoose_uncovered", uncovered(&stats)),
            ("watchgoose_journal", journal(stats.watcher.journal)),
            ("watchgoose_volume", stats.watcher.windows.map_or(Value::Null, volume)),
        ]);
        Value::object([("watcher", watcher), ("view", view_size(&stats))])
    }
}

pub fn no_watcher_info() -> Value {
    Value::object([("watcher", Value::Null), ("view", Value::Null)])
}

// <llm-prose>
/// This phrasing matches Watchman's `crawl-status` field.
// </llm-prose>
fn crawl_status(stats: &RootStats) -> Value {
    Value::Text(match (stats.syncs.last_crawl, stats.syncs.running_for) {
        (None, Some(running_for)) => {
            format!("crawling for {} ms", running_for.as_millis())
        }
        (None, None) => "needs a first crawl".to_owned(),
        (Some(PastSync { ended_ago, took }), _) => format!(
            "crawl completed {}ms ago, and took {}ms",
            ended_ago.as_millis(),
            took.as_millis()
        ),
    })
}

fn syncs(stats: &RootStats) -> Value {
    let took = |took: Option<Duration>| took.map_or(Value::Null, precise_ms);
    let elapsed = |time: Option<Duration>| time.map_or(Value::Null, ms);
    let crawls = stats.syncs.crawls.iter().map(|(reason, crawls)| {
        let reason = match reason {
            CrawlReason::FirstSync => "the first read of the tree".to_owned(),
            CrawlReason::Requested => "a client or a setting asked for it".to_owned(),
            CrawlReason::EventsLost(failure) => describe_loss(failure),
            CrawlReason::RootChanged => {
                "the root was replaced, or access to it may have changed".to_owned()
            }
            CrawlReason::Other(name) => name.clone(),
            _ => "another reason".to_owned(),
        };
        (reason, *crawls)
    });
    Value::object([
        ("count", Value::Int(stats.syncs.worked.cast_signed())),
        ("failed", Value::Int(stats.syncs.failed.cast_signed())),
        ("full_rereads", sums(crawls)),
        ("last_took_ms", took(stats.syncs.last.map(|sync| sync.took))),
        ("slowest_took_ms", took(stats.syncs.slowest)),
        ("ms_since_last", elapsed(stats.syncs.last.map(|sync| sync.ended_ago))),
        ("running_for_ms", elapsed(stats.syncs.running_for)),
    ])
}

fn checks(stats: &RootStats) -> Value {
    let CheckStatus { last, next_due_in, pause: _ } = stats.checks;
    let since_last = last.map(|last| last.started_ago);
    Value::object([
        ("ms_since_last", since_last.map_or(Value::Null, ms)),
        ("last_took_ms", last.map_or(Value::Null, |last| ms(last.took))),
        ("ms_until_next", next_due_in.map_or(Value::Null, ms)),
    ])
}

fn uncovered(stats: &RootStats) -> Value {
    let paths = stats.uncovered.iter();
    sums(paths.map(|(reason, paths)| (name_of(reason).to_owned(), *paths as u64)))
}

fn journal(journal: JournalUse) -> Value {
    match journal {
        JournalUse::NotNeeded => Value::object([("state", Value::text("not_needed"))]),
        JournalUse::Reading => Value::object([("state", Value::text("reading"))]),
        JournalUse::Unusable { step, error } => {
            let step = match step {
                JournalStep::Ask => "ask",
                JournalStep::Read => "read",
            };
            Value::object([
                ("state", Value::text("unusable")),
                ("failed_step", Value::text(step)),
                ("error", Value::text(error.to_string())),
            ])
        }
    }
}

fn volume(stats: WindowsStats) -> Value {
    let WindowsStats { file_system, listings_without_ids, journal_losses } = stats;
    let file_system = match file_system {
        FileSystem::Ntfs => "NTFS".to_owned(),
        FileSystem::Refs => "ReFS".to_owned(),
        FileSystem::Other => "other".to_owned(),
        FileSystem::Unknown(error) => format!("unknown: {error}"),
    };
    let JournalLosses { made_again, dropped_records, behind, failed, came_back } =
        journal_losses;
    let losses = [
        ("made_again", made_again),
        ("dropped_records", dropped_records),
        ("behind", behind),
        ("failed", failed),
        ("came_back", came_back),
    ];
    Value::object([
        ("file_system", Value::Text(file_system)),
        ("listings_without_ids", Value::Bool(listings_without_ids)),
        (
            "journal_losses",
            Value::object(losses.map(|(name, n)| (name, Value::Int(n.cast_signed())))),
        ),
    ])
}

fn view_size(stats: &RootStats) -> Value {
    let ViewSize { files, directories, deleted } = stats.view;
    Value::object([
        ("files", count(files)),
        ("directories", count(directories)),
        ("deleted", count(deleted)),
    ])
}

fn sums<I: Iterator<Item = (String, u64)>>(counts: I) -> Value {
    let mut sums = BTreeMap::new();
    for (name, count) in counts {
        *sums.entry(name).or_insert(0_u64) += count;
    }
    let sums = sums.into_iter().map(|(name, sum)| (name, Value::Int(sum.cast_signed())));
    Value::Object(sums.collect())
}

fn name_of(reason: &Uncovered) -> &str {
    match reason {
        Uncovered::Refused(_) => "refused",
        Uncovered::NoEvents => "no_events",
        Uncovered::Unreadable => "unreadable",
        Uncovered::SeveralLinks => "several_links",
        Uncovered::MountPoint => "mount_point",
        Uncovered::Unsettled => "unsettled",
        Uncovered::Unregistered => "unregistered",
        Uncovered::KeepsChanging => "keeps_changing",
        Uncovered::UnreportedDeletes => "unreported_deletes",
        Uncovered::Other(name) => name,
        _ => "other",
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        caller::Caller,
        registry::testing::{TestRoot, block, parse_query, write_unnoticed},
        root::queries::MAX_UNREAD,
        utf8::AcceptedStrings,
    };
    use gander::{Errno, ErrnoKind, LossReason, stats::SyncStats};
    use std::{fs, pin::pin, thread};
    use tokio::select;
    use tokio_util::sync::CancellationToken;
    use watchgoose_types::units::ProcessId;

    fn field<'a>(value: &'a Value, path: &[&str]) -> &'a Value {
        path.iter().fold(value, |value, key| {
            let object = value.as_object().expect("it is an object");
            object.get(*key).unwrap_or_else(|| panic!("{key} is in {object:?}"))
        })
    }

    fn int(value: &Value, path: &[&str]) -> i64 {
        field(value, path).as_int().expect("it is a number")
    }

    #[test]
    fn the_numbers_follow_what_happens() {
        let test = TestRoot::new();
        let root = &test.root;
        fs::create_dir(root.path().join("dir")).expect("directory created");
        for name in ["dir/kept", "dir/removed"] {
            fs::write(root.path().join(name), "").expect("file written");
        }
        block(root.sync_fully(None)).expect("the root can be read");
        let before = block(root.status());
        assert_eq!(int(&before, &["watchgoose_view", "files"]), 2);
        assert_eq!(int(&before, &["watchgoose_view", "directories"]), 2);
        assert_eq!(int(&before, &["watchgoose_view", "deleted"]), 0);
        assert_eq!(int(&before, &["watchgoose_queries", "count"]), 0);
        let rereads = &["watchgoose_syncs", "full_rereads"];
        let first = Value::object([("the first read of the tree", Value::Int(1))]);
        assert_eq!(field(&before, rereads), &first);

        fs::remove_file(root.path().join("dir/removed")).expect("file removed");
        let mut caller = Caller::internal();
        caller.pid = Some(ProcessId(7));
        let output = block(root.query(&parse_query(&[]), &caller));
        output.expect("the query is valid");
        block(root.recrawl()).expect("the root can be read");
        let after = block(root.status());
        assert_eq!(int(&after, &["watchgoose_view", "files"]), 1);
        assert_eq!(int(&after, &["watchgoose_view", "deleted"]), 1);
        assert_eq!(int(&after, &["watchgoose_queries", "count"]), 1);
        let count = |status| int(status, &["watchgoose_syncs", "count"]);
        assert!(count(&after) >= count(&before) + 2);
        let requested = "a client or a setting asked for it";
        assert_eq!(int(&after, &["watchgoose_syncs", "full_rereads", requested]), 1);
        assert_eq!(field(&after, &["queries"]), &Value::Array(Vec::new()));
        let [recent] = field(&after, &["watchgoose_queries", "recent"])
            .as_array()
            .expect("it is a list")
        else {
            panic!("there was one query: {after:?}");
        };
        assert_eq!(int(recent, &["files"]), 2, "`dir` and `dir/kept`");
        assert_eq!(int(recent, &["client-pid"]), 7);
        for time in ["took_ms", "waited_for_sync_ms"] {
            let Value::Real(_) = field(recent, &[time]) else {
                panic!("{time} has a fraction: {recent:?}");
            };
        }

        let info = block(root.watcher_info());
        assert!(int(&info, &["watcher", "total_event_count"]) > 0);
        assert_eq!(
            int(&info, &["watcher", "watchgoose_watches"]),
            2,
            "the root and `dir`"
        );
        assert_eq!(int(&info, &["watcher", "watchgoose_lost_events"]), 0);
        assert_eq!(field(&info, &["view"]), field(&after, &["watchgoose_view"]));
        let journal = field(&info, &["watcher", "watchgoose_journal"]);
        assert_eq!(journal, &Value::object([("state", Value::text("not_needed"))]));
        assert_eq!(field(&info, &["watcher", "watchgoose_volume"]), &Value::Null);
    }

    #[test]
    fn an_unusable_journal_has_its_error() {
        let error = Errno::new(ErrnoKind::Denied, 5);
        let unusable = JournalUse::Unusable { step: JournalStep::Read, error };
        let expected = Value::object([
            ("state", Value::text("unusable")),
            ("failed_step", Value::text("read")),
            ("error", Value::text(error.to_string())),
        ]);
        assert_eq!(journal(unusable), expected);
        let reading = Value::object([("state", Value::text("reading"))]);
        assert_eq!(journal(JournalUse::Reading), reading);
    }

    #[test]
    fn lost_events_are_counted() {
        let test = TestRoot::new();
        write_unnoticed(&test.root);
        block(test.root.sync_fully(None)).expect("the root can be read");
        let info = block(test.root.watcher_info());
        assert_eq!(int(&info, &["watcher", "watchgoose_lost_events"]), 1);
    }

    #[test]
    fn a_loss_counts_even_if_a_client_asks_to_read_the_whole_tree() {
        let test = TestRoot::new();
        write_unnoticed(&test.root);
        block(test.root.recrawl()).expect("the root can be read");
        let info = block(test.root.watcher_info());
        assert_eq!(int(&info, &["watcher", "watchgoose_lost_events"]), 1);
    }

    #[test]
    fn reasons_with_the_same_text_are_added_up() {
        let failed = CrawlReason::EventsLost;
        let crawls = [
            (failed(LossReason::TooManyEvents), 5),
            (failed(LossReason::TooManyPaths), 2),
        ];
        let stats = RootStats {
            syncs: SyncStats { crawls: BTreeMap::from(crawls), ..SyncStats::default() },
            ..RootStats::default()
        };
        let text = describe_loss(&LossReason::TooManyPaths);
        assert_eq!(field(&syncs(&stats), &["full_rereads", &text]), &Value::Int(7));
    }

    #[test]
    fn a_root_whose_watch_has_ended_has_no_numbers() {
        let test = TestRoot::new();
        assert_eq!(
            block(test.registry.end_watch(&test.root, "the test ends it")),
            Ok(true)
        );
        let status = block(test.root.status());
        for name in ["done_initial", "crawl-status", "queries", "watchgoose_syncs"] {
            assert_eq!(field(&status, &[name]), &Value::Null, "{name}");
        }
        let info = block(test.root.watcher_info());
        assert_eq!(field(&info, &["watcher"]), &Value::Null);
    }

    #[test]
    fn queries_that_nobody_asks_about_are_recorded_too() {
        let test = TestRoot::new();
        let query = parse_query(&[("sync_timeout", Value::Int(0))]);
        let started = 2 * MAX_UNREAD + 10;
        for _ in 0..started {
            let output = block(test.root.query(&query, &Caller::internal()));
            output.expect("the query is valid");
        }
        let status = block(test.root.status());
        assert_eq!(field(&status, &["watchgoose_queries", "count"]), &count(started));
        assert_eq!(int(&status, &["watchgoose_queries", "not_recorded"]), 0);
    }

    #[test]
    fn a_query_shows_what_it_waits_for() {
        let test = TestRoot::new();
        let root = &test.root;
        let held = root.hold_syncs();
        fs::write(root.path().join("file"), "").expect("file written");
        thread::scope(|scope| {
            let waiting =
                scope.spawn(|| block(root.query(&parse_query(&[]), &Caller::internal())));
            held.wait_for_sync();
            let running = loop {
                let status = block(root.status());
                match field(&status, &["queries"]).as_array() {
                    Some([running]) => break running.clone(),
                    Some(_) | None => thread::yield_now(),
                }
            };
            let state = field(&running, &["state"]);
            assert_eq!(state, &Value::text("WaitingForCookieSync"));
            drop(held);
            let output = waiting.join().expect("no panic");
            output.expect("the query is valid");
        });
    }

    #[test]
    fn a_query_whose_client_leaves_has_ended() {
        let test = TestRoot::new();
        let root = &test.root;
        let gone = CancellationToken::new();
        let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
        let week = Value::Int(7 * 24 * 60 * 60 * 1000);
        let settle = [("settle_period", week.clone()), ("settle_timeout", week)];
        let query = parse_query(&settle);
        block(async {
            let mut waiting = pin!(root.query(&query, &caller));
            let running = async {
                loop {
                    let status = root.status().await;
                    if let Some([running]) = field(&status, &["queries"]).as_array() {
                        break running.clone();
                    }
                }
            };
            let running = select! {
                _ = &mut waiting => panic!("the query waits for a week"),
                running = running => running,
            };
            assert_eq!(field(&running, &["state"]), &Value::text("WaitingForSettle"));
            assert_eq!(int(&running, &["cookie-sync-duration-milliseconds"]), 0);
            gone.cancel();
            waiting.await.map(drop).expect_err("the client has left");
        });
        let status = block(root.status());
        assert_eq!(field(&status, &["queries"]), &Value::Array(Vec::new()));
        let recent = field(&status, &["watchgoose_queries", "recent"]).as_array();
        let recent = recent.expect("it is a list");
        assert_eq!(recent.len(), 1);
        assert_eq!(field(&recent[0], &["files"]), &Value::Null);
        assert_eq!(field(&recent[0], &["waited_for_sync_ms"]), &Value::Real(0.0));
    }
}
