// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Nothing here waits for a sync, because people inspect status when a sync is stuck.
//! Output omits all file names except the root's path so people can share it.
// </llm-prose>

use super::{Root, barrier::describe_loss};
use crate::{
    system::WATCHER,
    value::{Value, count, ms, precise_ms},
};
use std::{collections::BTreeMap, time::Duration};
use watchy::{
    CrawlReason, Uncovered,
    stats::{
        CheckStatus, FileSystem, JournalLosses, JournalStep, JournalUse, PastSync,
        RootStats, ViewSize, WindowsStats,
    },
};
use watchy_sys::CaseSensitivity;

impl Root {
    pub async fn status(&self) -> Value {
        let (recrawls, is_cancelled) = {
            let status = self.status.borrow();
            (status.recrawls, status.ended.is_some())
        };
        let uptime = i64::try_from(self.started.elapsed().as_secs()).unwrap_or(i64::MAX);
        let stats = self.watched.stats().await.ok();
        let describe = |to_value: fn(&RootStats) -> Value| {
            stats.as_ref().map_or(Value::Null, to_value)
        };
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
            ("watchy_syncs", describe(syncs)),
            ("watchy_checks", describe(checks)),
            ("watchy_uncovered", describe(uncovered)),
            ("watchy_view", describe(view_size)),
        ])
    }

    pub async fn watcher_info(&self) -> Value {
        let Ok(stats) = self.watched.stats().await else {
            return no_watcher_info();
        };
        let watcher = Value::object([
            ("total_event_count", Value::Int(stats.watcher.events.cast_signed())),
            ("watchy_watches", count(stats.watcher.watches)),
            ("watchy_lost_events", Value::Int(stats.losses.cast_signed())),
            ("watchy_uncovered", uncovered(&stats)),
            ("watchy_journal", journal(stats.watcher.journal)),
            ("watchy_volume", stats.watcher.windows.map_or(Value::Null, volume)),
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
        _ => "other",
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        caller::Caller,
        registry::testing::{TestRoot, block, parse_query, write_unnoticed},
    };
    use std::fs;
    use watchy::{Errno, ErrnoKind, LossReason, stats::SyncStats};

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
        assert_eq!(int(&before, &["watchy_view", "files"]), 2);
        assert_eq!(int(&before, &["watchy_view", "directories"]), 2);
        assert_eq!(int(&before, &["watchy_view", "deleted"]), 0);
        let rereads = &["watchy_syncs", "full_rereads"];
        let first = Value::object([("the first read of the tree", Value::Int(1))]);
        assert_eq!(field(&before, rereads), &first);

        fs::remove_file(root.path().join("dir/removed")).expect("file removed");
        let output = block(root.query(&parse_query(&[]), &Caller::internal()));
        output.expect("the query is valid");
        block(root.recrawl()).expect("the root can be read");
        let after = block(root.status());
        assert_eq!(int(&after, &["watchy_view", "files"]), 1);
        assert_eq!(int(&after, &["watchy_view", "deleted"]), 1);
        let count = |status| int(status, &["watchy_syncs", "count"]);
        assert!(count(&after) >= count(&before) + 2);
        let requested = "a client or a setting asked for it";
        assert_eq!(int(&after, &["watchy_syncs", "full_rereads", requested]), 1);

        let info = block(root.watcher_info());
        assert!(int(&info, &["watcher", "total_event_count"]) > 0);
        assert_eq!(int(&info, &["watcher", "watchy_watches"]), 2, "the root and `dir`");
        assert_eq!(int(&info, &["watcher", "watchy_lost_events"]), 0);
        assert_eq!(field(&info, &["view"]), field(&after, &["watchy_view"]));
        let journal = field(&info, &["watcher", "watchy_journal"]);
        assert_eq!(journal, &Value::object([("state", Value::text("not_needed"))]));
        assert_eq!(field(&info, &["watcher", "watchy_volume"]), &Value::Null);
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
        assert_eq!(int(&info, &["watcher", "watchy_lost_events"]), 1);
    }

    #[test]
    fn a_loss_counts_even_if_a_client_asks_to_read_the_whole_tree() {
        let test = TestRoot::new();
        write_unnoticed(&test.root);
        block(test.root.recrawl()).expect("the root can be read");
        let info = block(test.root.watcher_info());
        assert_eq!(int(&info, &["watcher", "watchy_lost_events"]), 1);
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
        for name in ["done_initial", "crawl-status", "watchy_syncs"] {
            assert_eq!(field(&status, &[name]), &Value::Null, "{name}");
        }
        let info = block(test.root.watcher_info());
        assert_eq!(field(&info, &["watcher"]), &Value::Null);
    }
}
