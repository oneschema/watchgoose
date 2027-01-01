// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::Arg,
    human, loss,
    page::{Lead, Options, Page, Text},
    printable::Printable,
    theme::Level,
    triggers::write_triggers,
    uncovered::PathGroup,
    verdict::{TreeVerdict, Verdict, recent_losses},
};
use owo_colors::Style;
use std::{fmt, time::Duration};
use watchgoose_types::{
    config::{IgnoreSource, RootConfig},
    paths::PathBytes,
    root_status::{
        CheckStatus, EventLosses, EventSource, EventStatus, FailingTree, LossReason,
        QueryStatus, RootState, RootStatus, TreeState, WatchedRoot,
    },
    uncovered::LookedAtBy,
};

const MOST_NAMES: usize = 5;
const TRIGGERS: &str = "Triggers";

pub fn write_root_status(
    out: &mut dyn fmt::Write,
    root: &RootStatus,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    write_headline(&mut page, root)?;
    match &root.state {
        RootState::NotWatched => write_not_watched(&mut page),
        RootState::Restoring => {
            let text = "The daemon has just started, and opens the directory again.";
            page.plain(2, text)
        }
        RootState::Ended(reason) => {
            page.plain(2, &format!("The reason: {reason}."))?;
            let watch = page.watchgoose(&[Arg::Is("watch"), Arg::Path(&root.path)]);
            page.action_with_commands(2, "To watch it again, run:", &[watch])
        }
        RootState::Watched(watched) => write_watched(&mut page, watched),
    }
}

pub fn write_headline(page: &mut Page<'_>, root: &RootStatus) -> fmt::Result {
    let styles = page.styles();
    let verdict = Verdict::new(root);
    let headline = Text::new()
        .word(styles.path, page.path(&root.path))
        .words(styles.level(verdict.level), &verdict.sentence);
    page.line(page.marked(0, verdict.level), &headline)
}

pub fn write_not_watched(page: &mut Page<'_>) -> fmt::Result {
    page.plain(2, "It isn't in a directory that watchgoose watches.")?;
    let watch = page.watchgoose(&[Arg::Is("watch"), Arg::Is("PATH")]);
    page.action_with_commands(2, "To watch a directory, run:", &[watch])
}

fn write_watched(page: &mut Page<'_>, root: &WatchedRoot) -> fmt::Result {
    page.line(Lead::indent(2), &size_and_age(root))?;
    let groups = [LookedAtBy::QueriesAndChecks, LookedAtBy::OnlyChecks];
    let mut groups: Vec<_> =
        groups.into_iter().filter_map(|by| PathGroup::new(root, by)).collect();
    match TreeVerdict::of_root(root) {
        TreeVerdict::FirstRead(_) => {
            page.plain(2, "Queries get their responses when this is done.")?;
            groups.clear();
        }
        TreeVerdict::Failing(failing) => {
            page.blank()?;
            write_failing(page, failing)?;
            groups.clear();
        }
        TreeVerdict::LacksChanges => {
            page.blank()?;
            write_losses(page, root, "Watchgoose has to read the whole tree again.")?;
        }
        TreeVerdict::WithoutEvents(reads) => {
            page.blank()?;
            let explanation = format!(
                "{} So watchgoose has read the whole tree in the last {} syncs, and \
                 every query is slow.",
                loss::explanation(&reads.reason),
                human::number(reads.syncs_in_a_row.into())
            );
            write_warning(page, "Events don't work", &explanation)?;
            write_loss_action(page, &reads.reason, &root.events.source)?;
        }
        TreeVerdict::WithoutJournal(error) => {
            page.blank()?;
            let explanation = format!(
                "The error is: {}. Without it, watchgoose can find a deletion late, and \
                 can miss a change that has no event.",
                error.message
            );
            let heading = "The change journal of the drive can't be used";
            write_warning(page, heading, &explanation)?;
        }
        TreeVerdict::UnknownProblem(name) => {
            page.blank()?;
            let explanation = format!(
                "The daemon calls it {name}. It's newer than this program, so update this \
                 program to see what it means."
            );
            write_warning(page, "Events have an unknown problem", &explanation)?;
        }
        TreeVerdict::Reliable if recent_losses(&root.events).is_some() => {
            page.blank()?;
            let consequence = "Watchgoose reads the whole tree again when this happens, \
                               so the next query can be slow.";
            write_losses(page, root, consequence)?;
        }
        TreeVerdict::Reliable => {}
    }

    let (urgent, quiet): (Vec<_>, Vec<_>) =
        groups.into_iter().partition(|group| group.level() >= Level::Warning);
    for group in urgent {
        page.blank()?;
        group.write(page)?;
    }
    page.blank()?;
    write_details(page, root)?;
    for group in quiet {
        page.blank()?;
        group.write(page)?;
    }
    Ok(())
}

pub fn write_failing(page: &mut Page<'_>, failing: &FailingTree) -> fmt::Result {
    page.plain(2, &format!("Watchgoose can't read it: {}.", failing.error.message))?;
    let watch = page.watchgoose(&[Arg::Is("watch")]);
    page.action(
        2,
        &format!(
            "Queries fail until this is fixed. If the watch has ended by then, run `{watch}` \
             again."
        ),
    )
}

pub fn size_and_age(root: &WatchedRoot) -> Text {
    let files = human::count(root.size.files, "file", "files");
    let directories = human::count(root.size.directories, "directory", "directories");
    let size = match root.tree {
        TreeState::FirstRead(_) => Text::new(),
        TreeState::Read(_) => {
            Text::new().plain(&format!("{files} in {directories}")).separator()
        }
        TreeState::Failing(_) => {
            let size = format!("{files} in {directories} when it was last read");
            Text::new().plain(&size).separator()
        }
    };
    size.plain(&format!("watched for {}", human::duration(root.watched_for_ms.into())))
}

fn write_warning(page: &mut Page<'_>, heading: &str, explanation: &str) -> fmt::Result {
    page.line(page.marked(2, Level::Warning), &Text::new().plain(heading))?;
    let explanation = Text::new().words(page.styles().secondary, explanation);
    page.line(Lead::indent(4), &explanation)
}

fn write_losses(
    page: &mut Page<'_>,
    root: &WatchedRoot,
    consequence: &str,
) -> fmt::Result {
    let Some(losses) = &root.events.losses else {
        return write_warning(page, "The system lost events", consequence);
    };
    let heading = format!("The system lost events {}", times(losses));
    let explanation = loss::explanation(&losses.last_reason);
    write_warning(page, &heading, &format!("{explanation} {consequence}"))?;
    write_loss_action(page, &losses.last_reason, &root.events.source)
}

fn write_loss_action(
    page: &mut Page<'_>,
    reason: &LossReason,
    source: &EventSource,
) -> fmt::Result {
    loss::action(reason, source).map_or(Ok(()), |action| page.action(4, action))
}

fn times(losses: &EventLosses) -> String {
    let ago = human::ago(losses.last_ago_ms.into());
    match losses.count {
        1 => format!("once, {ago}"),
        count => format!("{} times, most recently {ago}", human::number(count)),
    }
}

fn write_details(page: &mut Page<'_>, root: &WatchedRoot) -> fmt::Result {
    let mut before_triggers =
        vec![("Events", events(&root.events)), ("Queries", queries(root.queries))];
    if !root.uncovered.is_empty() {
        before_triggers.push(("Checks", checks(root.checks)));
    }
    if !root.subscriptions.is_empty() {
        let names = root.subscriptions.iter().map(|subscription| {
            let process = subscription.process_id;
            let process = process.map(|process| format!("(process {process})"));
            (Printable::new(&subscription.name), process)
        });
        before_triggers.push(("Subscriptions", names_in_short(names)));
    }
    let mut after_triggers = Vec::new();
    if !root.states.is_empty() {
        let names = root.states.iter().map(|state| (Printable::new(&state.name), None));
        after_triggers.push(("States", names_in_short(names)));
    }
    let ignored = ignored_by_choice(&root.config);
    if !ignored.is_empty() {
        let names = ignored.into_iter().map(|path| (Printable::path(path, None), None));
        after_triggers.push(("Ignored", names_in_short(names)));
    }
    if root.config.always_crawl.value {
        after_triggers
            .push(("Settings", Text::new().plain("each query reads the whole tree")));
    }
    let has_triggers = !root.triggers.is_empty();
    let triggers_width = if has_triggers { TRIGGERS.len() } else { 0 };
    let widest = Page::label_width(&before_triggers)
        .max(triggers_width)
        .max(Page::label_width(&after_triggers));
    page.table_with_labels(2, widest, &before_triggers)?;
    if has_triggers {
        let label = Lead::indent(2).then(page.styles().label, TRIGGERS);
        let label = label.space(widest - TRIGGERS.len() + 2);
        write_triggers(page, label, widest + 4, &root.triggers)?;
    }
    page.table_with_labels(2, widest, &after_triggers)
}

fn events(events: &EventStatus) -> Text {
    let source = match &events.source {
        EventSource::Inotify => "inotify",
        EventSource::FsEvents => "FSEvents",
        EventSource::EventPorts => "event ports",
        EventSource::ReadDirectoryChanges => "ReadDirectoryChangesW",
        EventSource::Other(name) => name,
    };
    let losses = match &events.losses {
        Some(losses) => format!("lost {}", times(losses)),
        None => "nothing lost".to_owned(),
    };
    Text::new().plain(source).separator().plain(&losses)
}

fn queries(queries: QueryStatus) -> Text {
    if queries.count == 0 {
        return Text::new().plain("none yet");
    }
    let mut text = Text::new().plain(&human::number(queries.count));
    if queries.running > 0 {
        let running = format!("{} running", human::number(queries.running));
        text = text.separator().plain(&running);
    }
    if let Some(times) = queries.times {
        let usual = human::duration(times.usual_us.into());
        let slowest = human::duration(times.slowest_us.into());
        text = text.separator().plain(&format!("usually {usual}"));
        text = text.separator().plain(&format!("slowest {slowest}"));
    }
    text
}

fn checks(checks: CheckStatus) -> Text {
    let mut text = match checks.last {
        Some(last) => {
            let ago = human::ago(last.started_ago_ms.into());
            let took = human::duration(last.took_us.into());
            Text::new()
                .plain(&format!("last {ago}"))
                .separator()
                .plain(&format!("took {took}"))
        }
        None => Text::new().plain("none yet"),
    };
    text = text.separator();
    match checks.next_due_ms.map(Duration::from) {
        Some(Duration::ZERO) => text.plain("next one is due now"),
        Some(due) => text.plain(&format!("next one in {}", human::duration(due))),
        None => text.plain("next one when somebody uses the root"),
    }
}

fn ignored_by_choice(config: &RootConfig) -> Vec<&PathBytes> {
    let rules = config.ignored.iter().filter(|rule| match rule.source {
        IgnoreSource::UserIgnoreDirs
        | IgnoreSource::ProjectIgnoreDirs
        | IgnoreSource::ProjectIgnoreVcs
        | IgnoreSource::Other(_) => true,
        IgnoreSource::DefaultIgnoreVcs => false,
    });
    rules.map(|rule| &rule.directory).collect()
}

fn names_in_short<I>(names: I) -> Text
where
    I: ExactSizeIterator<Item = (Printable, Option<String>)>,
{
    let hidden = names.len().saturating_sub(MOST_NAMES);
    let mut text = Text::new();
    for (name, note) in names.take(MOST_NAMES) {
        text = text.separator().word(Style::new(), name);
        if let Some(note) = note {
            text = text.plain(&note);
        }
    }
    if hidden > 0 {
        text = text.separator().plain(&format!("{} more", human::number(hidden as u64)));
    }
    text
}
