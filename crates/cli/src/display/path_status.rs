// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::Arg,
    human, loss,
    metadata::{self, Row, kind_name},
    page::{Lead, Options, Page, Text},
    printable::Printable,
    reason::{self, Action},
    root_status::{write_failing, write_not_watched},
    theme::Level,
    verdict::TreeVerdict,
};
use owo_colors::Style;
use std::{fmt, time::Duration};
use watchgoose_types::{
    config::{IgnoreRule, IgnoreSource},
    error::SystemError,
    path_status::{
        DirectoryContents, DiskEntry, Entry, IgnoredPath, InView, KnownPath, OnDisk,
        PathCoverage, PathState, PathStatus, UncoveredPath, WatchedPath,
    },
    paths::PathBytes,
    stat::{FileKind, Stat},
    uncovered::{LookedAtBy, UncoveredReason},
};

const MAY_CHANGE: &str = "may change without a report from the system";

pub fn write_path_status(
    out: &mut dyn fmt::Write,
    status: &PathStatus,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let path = &status.path;
    match &status.state {
        PathState::NotWatched => {
            write_headline(&mut page, path, Level::Note, "isn't watched")?;
            write_not_watched(&mut page)
        }
        PathState::Restoring(root) => {
            write_headline(&mut page, path, Level::Working, "isn't known yet")?;
            let text = Text::new().plain("The daemon has just started, and opens");
            let text = text.word(Style::new(), page.path(root)).plain("again.");
            page.line(Lead::indent(2), &text)
        }
        PathState::Ignored(ignored) => {
            write_headline(&mut page, path, Level::Note, "is ignored")?;
            write_ignored(&mut page, ignored)
        }
        PathState::Watched(watched) => write_watched(&mut page, path, watched),
    }
}

fn write_headline(
    page: &mut Page<'_>,
    path: &PathBytes,
    level: Level,
    sentence: &str,
) -> fmt::Result {
    let headline = Text::new()
        .word(page.styles().path, page.path(path))
        .words(page.styles().level(level), sentence);
    page.line(page.marked(0, level), &headline)
}

fn write_ignored(page: &mut Page<'_>, ignored: &IgnoredPath) -> fmt::Result {
    let text = Text::new().plain("Responses for");
    let text = text.word(Style::new(), page.path(&ignored.root));
    let text = text.plain("never mention it.");
    page.line(Lead::indent(2), &text)?;
    page.table(2, &[("Why", ignored_because(page, Text::new(), &ignored.rule))])?;
    write_disk(page, &ignored.on_disk)
}

fn write_disk(page: &mut Page<'_>, on_disk: &OnDisk) -> fmt::Result {
    let block = Block::of_disk(page, on_disk);
    let label_width = Page::label_width(&block.rows);
    block.write(page, label_width)
}

fn ignored_because(page: &Page<'_>, start: Text, rule: &IgnoreRule) -> Text {
    let setting = match &rule.source {
        IgnoreSource::UserIgnoreDirs => {
            "is in `ignore-dirs` of watchgoose's `config.toml`."
        }
        IgnoreSource::ProjectIgnoreDirs => {
            "is in `ignore_dirs` of the root's `.watchmanconfig`."
        }
        IgnoreSource::ProjectIgnoreVcs => {
            "is in `ignore_vcs` of the root's `.watchmanconfig`."
        }
        IgnoreSource::DefaultIgnoreVcs => {
            "is a directory of a version control system, and `ignore_vcs` in \
             `.watchmanconfig` isn't set."
        }
        IgnoreSource::Other(_) => {
            "is ignored for a reason that this version of watchgoose doesn't know:"
        }
    };
    let start = start.word(Style::new(), page.path(&rule.directory));
    let text = start.prose(page.styles(), setting);
    match &rule.source {
        IgnoreSource::Other(name) => text.plain(name),
        IgnoreSource::UserIgnoreDirs
        | IgnoreSource::ProjectIgnoreDirs
        | IgnoreSource::ProjectIgnoreVcs
        | IgnoreSource::DefaultIgnoreVcs => text,
    }
}

fn write_watched(
    page: &mut Page<'_>,
    path: &PathBytes,
    watched: &WatchedPath,
) -> fmt::Result {
    let root = page.path(&watched.root);
    let verdict = TreeVerdict::new(&watched.tree, watched.event_problem.as_ref());
    match (verdict, &watched.known) {
        (TreeVerdict::Failing(failing), _) => {
            if *path == watched.root {
                write_headline(page, path, Level::Problem, "can't be read")?;
            } else {
                let sentence = "is in a directory that can't be read";
                write_headline(page, path, Level::Problem, sentence)?;
                let text = Text::new().plain("The watched directory is");
                let text = text.word(Style::new(), root).attached(Style::new(), ".");
                page.line(Lead::indent(2), &text)?;
            }
            write_failing(page, failing)
        }
        (TreeVerdict::FirstRead(_), _) | (_, None) => {
            write_headline(page, path, Level::Working, "hasn't been read yet")?;
            let text =
                Text::new().plain("Watchgoose is still reading").word(Style::new(), root);
            page.line(Lead::indent(2), &text.plain("for the first time."))?;
            write_disk(page, &watched.on_disk)
        }
        (_, Some(known)) => {
            let (level, sentence) = known_headline(verdict, &watched.on_disk, known);
            write_headline(page, path, level, sentence)?;
            write_known(page, verdict, watched, known)
        }
    }
}

fn known_headline(
    verdict: TreeVerdict<'_>,
    on_disk: &OnDisk,
    known: &KnownPath,
) -> (Level, &'static str) {
    if is_missing(on_disk, known) {
        return (Level::Note, "doesn't exist");
    }
    if is_unknown(on_disk) || error_of(known).is_some() {
        return (Level::Warning, "can't be read");
    }
    if is_only_on_disk(on_disk, known) {
        return (Level::Note, "exists, but watchgoose hasn't seen it yet");
    }
    if has_changed(on_disk, known) {
        return (Level::Note, "has changed since watchgoose looked");
    }
    if verdict != TreeVerdict::Reliable {
        return (Level::Warning, MAY_CHANGE);
    }
    match &known.coverage {
        PathCoverage::Covered if rule_for_contents(known).is_some() => {
            (Level::Note, "is watched, but nothing in it is")
        }
        PathCoverage::Covered => {
            (Level::Fine, "is watched, and the system reports changes to it")
        }
        PathCoverage::Uncovered(uncovered) => {
            (reason::level(&uncovered.reason), MAY_CHANGE)
        }
    }
}

fn is_unseen(known: &KnownPath) -> bool {
    match known.in_view {
        InView::NeverSeen | InView::Deleted(_) => true,
        InView::Present(_) => false,
    }
}

fn is_missing(on_disk: &OnDisk, known: &KnownPath) -> bool {
    is_unseen(known) && *on_disk == OnDisk::Missing
}

fn is_only_on_disk(on_disk: &OnDisk, known: &KnownPath) -> bool {
    match (on_disk, &known.in_view) {
        (OnDisk::Present(_), InView::NeverSeen) => true,
        (OnDisk::Present(_), InView::Deleted(_) | InView::Present(_))
        | (OnDisk::Missing | OnDisk::Unknown(_), _) => false,
    }
}

fn has_changed(on_disk: &OnDisk, known: &KnownPath) -> bool {
    match on_disk {
        OnDisk::Present(disk) => match stat_in_view(known) {
            Some(view) => comparable(view, &disk.stat, known) != disk.stat,
            None => is_unseen(known),
        },
        OnDisk::Missing => !is_unseen(known),
        OnDisk::Unknown(_) => false,
    }
}

fn stat_in_view(known: &KnownPath) -> Option<&Stat> {
    let InView::Present(present) = &known.in_view else { return None };
    match &present.entry {
        Entry::File(stat) => Some(stat),
        Entry::Directory(directory) => directory.stat.as_ref(),
        Entry::Unreadable(_) => None,
    }
}

// <llm-prose>
/// When a directory's contents are ignored, watchgoose keeps only its kind, creation
/// time, device, and file ID up to date.
// </llm-prose>
fn comparable(view: &Stat, disk: &Stat, known: &KnownPath) -> Stat {
    match rule_for_contents(known) {
        Some(_) if disk.kind == FileKind::Dir => Stat {
            kind: view.kind,
            created: view.created,
            device: view.device,
            file: view.file,
            ..*disk
        },
        Some(_) | None => *view,
    }
}

fn is_unknown(on_disk: &OnDisk) -> bool {
    match on_disk {
        OnDisk::Unknown(_) => true,
        OnDisk::Missing | OnDisk::Present(_) => false,
    }
}

fn rule_for_contents(known: &KnownPath) -> Option<&IgnoreRule> {
    let InView::Present(present) = &known.in_view else { return None };
    let Entry::Directory(directory) = &present.entry else { return None };
    match &directory.contents {
        DirectoryContents::Ignored(rule) => Some(rule),
        DirectoryContents::Entries(_) | DirectoryContents::Unreadable(_) => None,
    }
}

fn error_of(known: &KnownPath) -> Option<&SystemError> {
    let InView::Present(present) = &known.in_view else { return None };
    match &present.entry {
        Entry::File(_) => None,
        Entry::Directory(directory) => match &directory.contents {
            DirectoryContents::Unreadable(error) => Some(error),
            DirectoryContents::Entries(_) | DirectoryContents::Ignored(_) => None,
        },
        Entry::Unreadable(error) => Some(error),
    }
}

fn write_known(
    page: &mut Page<'_>,
    verdict: TreeVerdict<'_>,
    watched: &WatchedPath,
    known: &KnownPath,
) -> fmt::Result {
    page.line(Lead::indent(2), &what_and_where(page, watched, known))?;
    let rows = consequences(page, verdict, watched, known);
    let block = Block::of_known(page, &watched.on_disk, known);
    let label_width = Page::label_width(&rows);
    let label_width = block
        .as_ref()
        .map_or(label_width, |block| label_width.max(Page::label_width(&block.rows)));
    if let Some(block) = block {
        block.write(page, label_width)?;
    }
    if !rows.is_empty() {
        page.blank()?;
        page.table_with_labels(2, label_width, &rows)?;
    }
    if is_missing(&watched.on_disk, known) {
        return Ok(());
    }
    let action = match &known.coverage {
        PathCoverage::Uncovered(uncovered) => Action::new(&uncovered.reason),
        PathCoverage::Covered => None,
    };
    let hint = match (action, verdict) {
        (Some(_), _) => "To see what you can do about it, run:",
        (None, TreeVerdict::Reliable) => return Ok(()),
        (None, _) => "To see more about the whole directory, run:",
    };
    page.blank()?;
    let root_status =
        page.watchgoose(&[Arg::Is("root-status"), Arg::Path(&watched.root)]);
    page.action_with_commands(2, hint, &[root_status])
}

fn what_and_where(page: &Page<'_>, watched: &WatchedPath, known: &KnownPath) -> Text {
    let root = page.path(&watched.root);
    let in_root =
        |text: &str| Text::new().plain(text).plain("in").word(Style::new(), root);
    match &known.in_view {
        InView::NeverSeen if is_only_on_disk(&watched.on_disk, known) => {
            in_root("It's").attached(Style::new(), ".")
        }
        InView::NeverSeen => in_root("It would be")
            .attached(Style::new(), ",")
            .plain("but watchgoose has never seen it."),
        InView::Deleted(deleted) => match deleted.found_ago_ms {
            Some(found_ago) => {
                let ago = human::ago(found_ago.into());
                in_root("It was").plain(&format!("until {ago}."))
            }
            None => in_root("It was").plain("and is gone."),
        },
        InView::Present(present) => {
            let mut facts = in_root(&describe(&present.entry));
            if let Some(entries) = entries_in(&present.entry) {
                let entries = match entries {
                    0 => "no entries".to_owned(),
                    _ => human::count(entries, "entry", "entries"),
                };
                facts =
                    facts.separator().plain(&format!("{entries} in watchgoose's view"));
            }
            match present.found_ago_ms.map(Duration::from) {
                Some(found_ago) if found_ago < Duration::from_secs(1) => {
                    facts.separator().plain("found or changed just now")
                }
                Some(found_ago) => {
                    let found_ago = human::duration(found_ago);
                    facts.separator().plain(&format!("no change found for {found_ago}"))
                }
                None => facts,
            }
        }
    }
}

fn consequences(
    page: &Page<'_>,
    verdict: TreeVerdict<'_>,
    watched: &WatchedPath,
    known: &KnownPath,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let ignored_contents = rule_for_contents(known);
    if let Some(rule) = ignored_contents {
        let start = Text::new().plain("ignored, because");
        rows.push(("Contents", ignored_because(page, start, rule)));
    }
    match verdict_rows(verdict) {
        _ if is_missing(&watched.on_disk, known) => {}
        Some(texts) => {
            let labels = ["Why", "Queries", "Subscriptions"];
            rows.extend(
                labels.into_iter().zip(texts.map(|text| Text::new().plain(&text))),
            );
        }
        None => match &known.coverage {
            PathCoverage::Covered if is_unknown(&watched.on_disk) => {}
            PathCoverage::Covered => {
                let (queries, subscriptions) = match ignored_contents {
                    Some(_) => (
                        "use reports about the directory itself, not about what is in it",
                        "hear about the directory itself after the system's report",
                    ),
                    None => (
                        "use the changes that the system has reported",
                        "hear about a change after the system's report",
                    ),
                };
                rows.push(("Queries", Text::new().plain(queries)));
                rows.push(("Subscriptions", Text::new().plain(subscriptions)));
            }
            PathCoverage::Uncovered(uncovered) => {
                rows.extend(uncovered_rows(page, watched, known, uncovered));
            }
        },
    }
    rows
}

fn verdict_rows(verdict: TreeVerdict<'_>) -> Option<[String; 3]> {
    match verdict {
        TreeVerdict::LacksChanges => Some([
            "The system lost events, and watchgoose hasn't read the tree again yet."
                .to_owned(),
            "read the whole tree again before they respond.".to_owned(),
            "hear about lost changes once the tree has been read again.".to_owned(),
        ]),
        TreeVerdict::WithoutEvents(reads) => Some([
            format!("Events don't work. {}", loss::explanation(&reads.reason)),
            "read the whole tree before they respond.".to_owned(),
            "can hear about a change late.".to_owned(),
        ]),
        TreeVerdict::WithoutJournal(error) => Some([
            format!("The change journal of the drive can't be used: {}.", error.message),
            "can miss a change.".to_owned(),
            "can hear about a change late, or not at all.".to_owned(),
        ]),
        TreeVerdict::UnknownProblem(name) => Some([
            format!("Events have a problem that this version doesn't know: {name}."),
            "may miss a change.".to_owned(),
            "may hear about a change late, or not at all.".to_owned(),
        ]),
        TreeVerdict::FirstRead(_) | TreeVerdict::Failing(_) | TreeVerdict::Reliable => {
            None
        }
    }
}

fn describe(entry: &Entry) -> String {
    match entry {
        Entry::File(stat) => format!("A {}", kind_name(stat.kind)),
        Entry::Directory(_) => "A directory".to_owned(),
        Entry::Unreadable(_) => "Something".to_owned(),
    }
}

fn entries_in(entry: &Entry) -> Option<u64> {
    let Entry::Directory(directory) = entry else { return None };
    match directory.contents {
        DirectoryContents::Entries(entries) => Some(entries),
        DirectoryContents::Ignored(_) | DirectoryContents::Unreadable(_) => None,
    }
}

struct Block {
    source: String,
    rows: Vec<Row>,
}

impl Block {
    fn of_disk(page: &Page<'_>, on_disk: &OnDisk) -> Self {
        match on_disk {
            OnDisk::Present(disk) => {
                let mut rows = target_row(disk);
                rows.extend(metadata::rows(page, &disk.stat));
                Self { source: "On the disk:".to_owned(), rows }
            }
            OnDisk::Missing => {
                Self { source: "Nothing is on the disk.".to_owned(), rows: Vec::new() }
            }
            OnDisk::Unknown(reason) => Self {
                source: format!("What is on the disk isn't known: {reason}."),
                rows: Vec::new(),
            },
        }
    }

    fn of_known(page: &Page<'_>, on_disk: &OnDisk, known: &KnownPath) -> Option<Self> {
        let of_disk = Self::of_disk(page, on_disk);
        let of_view = |source: String| match stat_in_view(known) {
            Some(view) => Self {
                source: format!("{source} In watchgoose's view:"),
                rows: metadata::rows(page, view),
            },
            None => Self { source, rows: Vec::new() },
        };
        let when_found = when_found(&known.coverage);
        let block = match (on_disk, &known.in_view) {
            (OnDisk::Missing, InView::NeverSeen) => return None,
            (OnDisk::Missing, InView::Deleted(deleted)) => Self {
                source: "When watchgoose last saw it:".to_owned(),
                rows: metadata::rows(page, deleted.last_known.as_ref()?),
            },
            (OnDisk::Missing, InView::Present(_)) => {
                of_view(format!("Nothing is on the disk now. {when_found}"))
            }
            (OnDisk::Unknown(_), _) => of_view(of_disk.source),
            (OnDisk::Present(_), InView::NeverSeen | InView::Deleted(_)) => {
                Self { source: format!("Only on the disk. {when_found}"), ..of_disk }
            }
            (OnDisk::Present(disk), InView::Present(_)) => match stat_in_view(known) {
                Some(view) if has_changed(on_disk, known) => {
                    let view = comparable(view, &disk.stat, known);
                    let mut rows = target_row(disk);
                    rows.extend(metadata::compared_rows(page, &view, &disk.stat));
                    let source =
                        format!("The disk differs from watchgoose's view. {when_found}");
                    Self { source, rows }
                }
                Some(_) if rule_for_contents(known).is_none() => Self {
                    source: "On the disk and in watchgoose's view:".to_owned(),
                    ..of_disk
                },
                Some(_) | None => of_disk,
            },
        };
        Some(block)
    }

    fn write(&self, page: &mut Page<'_>, label_width: usize) -> fmt::Result {
        page.blank()?;
        page.plain(2, &self.source)?;
        page.table_with_labels(2, label_width, &self.rows)
    }
}

fn target_row(disk: &DiskEntry) -> Vec<Row> {
    let target = disk.target.as_ref();
    let row = |target| {
        ("Points to", Text::new().word(Style::new(), Printable::path(target, None)))
    };
    target.map(row).into_iter().collect()
}

fn when_found(coverage: &PathCoverage) -> &'static str {
    match coverage {
        PathCoverage::Uncovered(UncoveredPath {
            looked_at_by: LookedAtBy::OnlyChecks,
            ..
        }) => "The next check looks here.",
        PathCoverage::Uncovered(UncoveredPath {
            looked_at_by: LookedAtBy::QueriesAndChecks,
            ..
        }) => "The next query looks here.",
        PathCoverage::Covered => "A query may still miss this change.",
    }
}

fn uncovered_rows(
    page: &Page<'_>,
    watched: &WatchedPath,
    known: &KnownPath,
    uncovered: &UncoveredPath,
) -> [(&'static str, Text); 3] {
    let UncoveredPath { reason, looked_at_by, directory } = uncovered;
    let mut why = Text::new();
    if let Some(directory) = directory {
        why = why.plain("The reason is its directory,");
        why = why.word(Style::new(), page.path(directory)).attached(Style::new(), ".");
    }
    let why = why.plain(&reason::explanation(reason, error_of(known)));
    let pause = human::duration(Duration::from(watched.checks.pause_ms));
    let queries = match (reason, looked_at_by) {
        (UncoveredReason::Unreadable, _) => {
            "lack what watchgoose can't read. It tries again before each response."
                .to_owned()
        }
        (_, LookedAtBy::QueriesAndChecks) => match rule_for_contents(known) {
            Some(_) => {
                "look at the directory itself before they respond, not at its entries."
            }
            None => "look here themselves before they respond.",
        }
        .to_owned(),
        (_, LookedAtBy::OnlyChecks) => {
            format!(
                "can miss a change until the next check. The pause between checks is {pause}."
            )
        }
    };
    let subscriptions = format!(
        "hear about a change after the next check. The pause between checks is {pause}."
    );
    [
        ("Why", why),
        ("Queries", Text::new().plain(&queries)),
        ("Subscriptions", Text::new().plain(&subscriptions)),
    ]
}
