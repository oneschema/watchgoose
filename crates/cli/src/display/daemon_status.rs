// SPDX-License-Identifier: MPL-2.0

use super::{
    build::development_build,
    command_line::Arg,
    human,
    page::{Columns, Lead, Options, Page, Text},
    printable::Printable,
    theme::Level,
    verdict::Verdict,
};
use owo_colors::Style;
use std::{cmp::Reverse, fmt};
use watchy_types::{
    config::{ConfigFile, DaemonConfig},
    daemon_status::{DaemonStatus, LogTarget},
    limits::{Limit, LimitKind},
    paths::PathBytes,
    root_status::{RootState, RootStatus, TreeState},
};

const NARROWEST_TABLE: Columns = Columns(72);

pub fn write_stopped_daemon(
    out: &mut dyn fmt::Write,
    socket: &PathBytes,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    write_stopped_headline(&mut page)?;
    let socket = Text::new()
        .plain("Nothing answers at")
        .word(Style::new(), page.path(socket))
        .attached(Style::new(), ".");
    page.line(Lead::indent(2), &socket)?;
    let watch = page.watchy(&[Arg::Is("watch")]);
    page.action(2, &format!("`{watch}` starts the daemon when it needs it."))?;
    write_how_to_resume_triggers(&mut page, 2)
}

pub fn write_stopped_headline(page: &mut Page<'_>) -> fmt::Result {
    let styles = page.styles();
    let headline =
        Text::new().words(styles.heading, "watchy").words(styles.note, "isn't running");
    page.line(page.marked(0, Level::Note), &headline)
}

pub fn write_how_to_resume_triggers(page: &mut Page<'_>, indent: usize) -> fmt::Result {
    let start = page.watchy(&[Arg::Is("start")]);
    page.action(
        indent,
        &format!(
            "Saved triggers need a running daemon. To resume them now, run `{start}`."
        ),
    )
}

pub fn write_daemon_status(
    out: &mut dyn fmt::Write,
    daemon: &DaemonStatus,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let roots = with_verdicts(daemon);
    write_summary(&mut page, daemon, &roots)?;

    page.blank()?;
    write_details(&mut page, daemon)?;

    page.blank()?;
    if roots.is_empty() {
        return write_no_roots(&mut page, 2);
    }
    write_roots(&mut page, 2, &roots)?;
    if let [(worst_root, verdict), ..] = roots.as_slice()
        && verdict.level >= Level::Warning
    {
        page.blank()?;
        let status = page.watchy(&[Arg::Is("root-status"), Arg::Path(&worst_root.path)]);
        page.action_with_commands(2, "To see more about a root, run:", &[status])?;
    }
    Ok(())
}

pub fn write_summary(
    page: &mut Page<'_>,
    daemon: &DaemonStatus,
    roots: &[(&RootStatus, Verdict)],
) -> fmt::Result {
    let styles = page.styles();
    let count_of =
        |level| roots.iter().filter(|(_, verdict)| verdict.level == level).count() as u64;

    let mut headline = Text::new()
        .words(styles.heading, "watchy")
        .words(styles.heading, &daemon.daemon_version);
    let worst = roots.first().map_or(Level::Fine, |(_, verdict)| verdict.level);
    let worst = if worst >= Level::Warning { worst } else { Level::Fine };
    let running = if worst == Level::Fine { styles.fine } else { styles.heading };
    headline = headline.words(running, "is running");
    for (level, singular, plural) in
        [(Level::Problem, "problem", "problems"), (Level::Warning, "warning", "warnings")]
    {
        let count = count_of(level);
        if count > 0 {
            let count = human::count(count, singular, plural);
            headline = headline.separator().words(styles.level(level), &count);
        }
    }
    page.line(page.marked(0, worst), &headline)?;

    let uptime = human::duration(daemon.uptime_ms.into());
    let mut facts = Text::new().plain(&format!("up for {uptime}")).separator();
    if let Some(memory) = daemon.memory {
        facts =
            facts.plain(&format!("{} of memory", human::size(memory.now))).separator();
    }
    let process = format!("process {}", daemon.process_id);
    page.line(Lead::indent(2), &facts.plain(&process))?;
    let build = daemon.program_modified;
    let build = build.and_then(|time| development_build(time, page.clock()));
    build.map_or(Ok(()), |build| page.plain(2, &build))
}

pub fn write_list(
    out: &mut dyn fmt::Write,
    daemon: &DaemonStatus,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let roots = with_verdicts(daemon);
    if roots.is_empty() {
        write_no_roots(&mut page, 0)
    } else {
        write_roots(&mut page, 0, &roots)
    }
}

pub fn with_verdicts(daemon: &DaemonStatus) -> Vec<(&RootStatus, Verdict)> {
    let roots = daemon.roots.iter().map(|root| (root, Verdict::new(root)));
    let mut roots: Vec<_> = roots.collect();
    roots.sort_by_key(|(root, verdict)| (Reverse(verdict.level), &root.path));
    roots
}

fn write_no_roots(page: &mut Page<'_>, indent: usize) -> fmt::Result {
    page.plain(indent, "No directory is watched.")?;
    let watch = page.watchy(&[Arg::Is("watch"), Arg::Is("PATH")]);
    page.action_with_commands(indent, "To watch one, run:", &[watch])
}

fn write_details(page: &mut Page<'_>, daemon: &DaemonStatus) -> fmt::Result {
    let log = match &daemon.log {
        LogTarget::File(file) => file_text(page, Text::new(), file.as_ref()),
        LogTarget::Stderr => Text::new().plain("standard error, not a file"),
        LogTarget::Other(name) => Text::new().word(Style::new(), Printable::new(name)),
    };
    let mut rows = vec![
        ("Socket", file_text(page, Text::new(), daemon.socket.as_ref())),
        ("Log", log),
        ("Settings", settings(page, &daemon.config)),
    ];
    for limit in &daemon.limits {
        rows.push(limit_row(limit));
    }
    page.table(2, &rows)
}

fn settings(page: &Page<'_>, config: &DaemonConfig) -> Text {
    match &config.file {
        Some(ConfigFile { path, exists: true }) => {
            file_text(page, Text::new(), path.as_ref())
        }
        Some(ConfigFile { path, exists: false }) => {
            let text = Text::new().plain("all defaults, because there was no");
            file_text(page, text, path.as_ref())
        }
        None => Text::new().plain("all defaults"),
    }
}

fn file_text(page: &Page<'_>, text: Text, path: Option<&PathBytes>) -> Text {
    match path {
        Some(path) => text.word(Style::new(), page.path(path)),
        None => text.plain("a file whose path isn't UTF-8"),
    }
}

fn limit_row(limit: &Limit) -> (&'static str, Text) {
    let used = human::number(limit.used_by_watchy);
    let used = match limit.allowed {
        Some(allowed) => format!("{used} of {} used by watchy", human::number(allowed)),
        None => format!("{used} used by watchy"),
    };
    let label = match &limit.kind {
        LimitKind::InotifyWatches => "Watches",
        LimitKind::OpenDirectories => "Open directories",
        LimitKind::PortEvents => "Port events",
        LimitKind::Other(name) => return ("Limit", Text::new().plain(name).plain(&used)),
    };
    (label, Text::new().plain(&used))
}

pub fn write_roots(
    page: &mut Page<'_>,
    indent: usize,
    roots: &[(&RootStatus, Verdict)],
) -> fmt::Result {
    let styles = page.styles();
    let width = page.width();
    let fits_table =
        |path_width: usize| width >= NARROWEST_TABLE && path_width <= width.0 / 2;
    let path_widths = roots.iter().map(|(root, _)| page.path(&root.path).width());
    let widest_path = path_widths.filter(|width| fits_table(*width)).max().unwrap_or(0);
    let widest_files = roots.iter().map(|(root, _)| files(root).len()).max().unwrap_or(0);

    for (root, verdict) in roots {
        let path = page.path(&root.path);
        let files = files(root);
        let lead = page.marked(indent, verdict.level);
        let summary_style = match verdict.level {
            Level::Fine | Level::Note => Style::new(),
            Level::Working | Level::Warning | Level::Problem => {
                styles.level(verdict.level)
            }
        };
        if fits_table(path.width()) {
            let padding = widest_path - path.width() + 2;
            let lead = lead.then(styles.path, path.as_str()).space(padding);
            let lead = lead.right_aligned(Style::new(), &files, widest_files).space(2);
            page.line(lead, &Text::new().words(summary_style, &verdict.summary))?;
        } else {
            page.line(lead, &Text::new().word(styles.path, path))?;
            let text = Text::new().plain(&files).separator();
            page.line(
                Lead::indent(indent + 2),
                &text.words(summary_style, &verdict.summary),
            )?;
        }
    }
    Ok(())
}

fn files(root: &RootStatus) -> String {
    match &root.state {
        RootState::NotWatched | RootState::Restoring | RootState::Ended(_) => {
            String::new()
        }
        RootState::Watched(watched) => match &watched.tree {
            TreeState::FirstRead(_) => String::new(),
            TreeState::Read(_) | TreeState::Failing(_) => {
                human::count(watched.size.files, "file", "files")
            }
        },
    }
}
