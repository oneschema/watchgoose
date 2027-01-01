// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::Arg,
    daemon_status::{with_verdicts, write_roots, write_summary},
    human,
    page::{Lead, Options, Page, Text},
    root_status::{size_and_age, write_headline, write_root_status},
    theme::Level,
};
#[cfg(test)]
use schemars::JsonSchema;
use serde::Serialize;
use std::fmt;
use watchgoose_types::{
    daemon_status::DaemonStatus,
    root_status::{RootState, RootStatus},
};

const MOST_ROOTS: usize = 8;

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub enum Overview {
    #[serde(rename = "root_status")]
    Root(RootStatus),
    #[serde(rename = "daemon_status")]
    Daemon(Option<Box<DaemonStatus>>),
}

pub fn write_overview(
    out: &mut dyn fmt::Write,
    overview: &Overview,
    options: &Options<'_>,
) -> fmt::Result {
    match overview {
        Overview::Daemon(None) => {
            let mut page = Page::new(out, options);
            let styles = page.styles();
            let headline = Text::new()
                .words(styles.heading, "watchgoose")
                .words(styles.note, "isn't running");
            page.line(page.marked(0, Level::Note), &headline)?;
            let start = options.shell.start();
            page.action(2, &format!("To start it, run `{start}`."))?;
        }
        Overview::Root(root) => match &root.state {
            RootState::Watched(watched) => {
                let mut page = Page::new(out, options);
                write_headline(&mut page, root)?;
                page.line(Lead::indent(2), &size_and_age(watched))?;
                page.blank()?;
                suggest(&mut page, "To see more", "root-status")?;
            }
            RootState::NotWatched | RootState::Restoring | RootState::Ended(_) => {
                write_root_status(out, root, options)?;
            }
        },
        Overview::Daemon(Some(daemon)) => {
            write_daemon(&mut Page::new(out, options), daemon)?;
        }
    }
    suggest(&mut Page::new(out, options), "For all commands", "--help")
}

fn write_daemon(page: &mut Page<'_>, daemon: &DaemonStatus) -> fmt::Result {
    let roots = with_verdicts(daemon);
    write_summary(page, daemon, &roots)?;
    page.blank()?;
    if roots.is_empty() {
        page.plain(2, "No directory is watched.")?;
    } else {
        let shown = roots.len().min(MOST_ROOTS);
        write_roots(page, 2, &roots[..shown])?;
        if roots.len() > shown {
            let hidden = human::number((roots.len() - shown) as u64);
            page.plain(4, &format!("and {hidden} more"))?;
        }
    }
    page.blank()?;
    suggest(page, "To watch this directory", "watch")?;
    suggest(page, "To see more", "daemon-status")
}

fn suggest(page: &mut Page<'_>, purpose: &str, command: &'static str) -> fmt::Result {
    let command = page.watchgoose(&[Arg::Is(command)]);
    page.action(2, &format!("{purpose}, run `{command}`."))
}
