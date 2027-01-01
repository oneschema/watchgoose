// SPDX-License-Identifier: MPL-2.0

use super::{
    human,
    page::{Lead, Page, Text},
    reason::{self, Action},
    theme::Level,
};
use owo_colors::Style;
use std::{cmp::Reverse, fmt, time::Duration};
use watchgoose_types::{
    root_status::{UnreadablePaths, WatchedRoot},
    uncovered::{LookedAtBy, UncoveredExample, UncoveredGroup, UncoveredReason},
};

const FASTER_ANSWERS: &str = "To make responses faster, list directories in `ignore_dirs` of the \
                              root's `.watchmanconfig`. Only list those whose files no client \
                              needs, because changes in them are never reported.";

pub struct PathGroup<'a> {
    looked_at_by: LookedAtBy,
    root: &'a WatchedRoot,
    groups: Vec<&'a UncoveredGroup>,
}

impl<'a> PathGroup<'a> {
    pub fn new(root: &'a WatchedRoot, looked_at_by: LookedAtBy) -> Option<Self> {
        let groups = root.uncovered.iter();
        let mut groups: Vec<_> =
            groups.filter(|group| group.looked_at_by == looked_at_by).collect();
        groups.sort_by_key(|group| Reverse((reason::level(&group.reason), group.count)));
        if groups.is_empty() { None } else { Some(Self { looked_at_by, root, groups }) }
    }

    pub fn level(&self) -> Level {
        let level = reason::level(&self.groups[0].reason);
        if self.is_slow() { level.max(Level::Warning) } else { level }
    }

    pub fn write(&self, page: &mut Page<'_>) -> fmt::Result {
        let styles = page.styles();
        let total = self.groups.iter().fold(0, |sum: u64, g| sum.saturating_add(g.count));
        let noun = if total == 1 { "path" } else { "paths" };
        let heading = Text::new().number(styles, total).plain(noun);
        let heading = match self.groups.as_slice() {
            [group] => heading.plain(&self.predicate(group)),
            _ => heading.plain("may change without a report from the system"),
        };
        page.line(page.marked(2, self.level()), &heading)?;
        let explanation = self.explanation(total);
        page.line(Lead::indent(4), &Text::new().words(styles.secondary, &explanation))?;

        if let [group] = self.groups.as_slice() {
            write_examples(page, 4, group)?;
            self.write_action(page, 4, group)?;
        } else {
            self.write_reasons(page)?;
        }
        if self.is_slow() {
            page.action(4, FASTER_ANSWERS)?;
        }
        Ok(())
    }

    fn write_reasons(&self, page: &mut Page<'_>) -> fmt::Result {
        let widest = self.groups.iter().map(|group| human::number(group.count).len());
        let widest = widest.max().unwrap_or(0);
        for group in &self.groups {
            let number = human::number(group.count);
            let lead = page.marked(4, reason::level(&group.reason));
            let lead = lead.right_aligned(page.styles().count, &number, widest).space(2);
            page.line(lead, &Text::new().plain(&self.predicate(group)))?;
            let indent = 6 + widest + 2;
            write_examples(page, indent, group)?;
            self.write_action(page, indent, group)?;
        }
        Ok(())
    }

    fn write_action(
        &self,
        page: &mut Page<'_>,
        indent: usize,
        group: &UncoveredGroup,
    ) -> fmt::Result {
        let action = Action::new(&group.reason);
        action.map_or(Ok(()), |action| action.write(page, indent, &self.root.limits))
    }

    fn predicate(&self, group: &UncoveredGroup) -> String {
        let predicate = reason::predicate(&group.reason, group.count);
        match (&group.reason, common_error(&self.root.unreadable)) {
            (UncoveredReason::Unreadable, Some(error)) => format!("{predicate}: {error}"),
            (_, _) => predicate,
        }
    }

    fn explanation(&self, total: u64) -> String {
        let them = if total == 1 { "it" } else { "them" };
        let has_unreadable =
            self.groups.iter().any(|group| group.reason == UncoveredReason::Unreadable);
        let pause = human::duration(self.root.checks.pause_ms.into());
        match self.looked_at_by {
            LookedAtBy::QueriesAndChecks => {
                let mut text = match (has_unreadable, self.groups.len()) {
                    (false, _) => format!(
                        "Watchgoose looks at {them} itself before each response, so \
                         responses can take longer."
                    ),
                    (true, 1) => format!(
                        "Responses lack what watchgoose can't read. It looks at {them} \
                         again before each response."
                    ),
                    (true, _) => format!(
                        "Watchgoose looks at {them} before each response. Responses can \
                         take longer, and lack what watchgoose can't read."
                    ),
                };
                if !(self.root.subscriptions.is_empty() && self.root.triggers.is_empty())
                {
                    text.push_str(&format!(
                        " Subscriptions and triggers hear about such changes after the next \
                         check. The pause between checks is {pause}."
                    ));
                }
                text
            }
            LookedAtBy::OnlyChecks => format!(
                "Watchgoose only looks at {them} in a check, so responses can miss a \
                 change until then. The pause between checks is {pause}."
            ),
        }
    }

    fn is_slow(&self) -> bool {
        self.looked_at_by == LookedAtBy::QueriesAndChecks && has_slow_queries(self.root)
    }
}

const SLOW_QUERY: Duration = Duration::from_millis(100);

pub fn has_slow_queries(root: &WatchedRoot) -> bool {
    root.queries.times.is_some_and(|times| Duration::from(times.usual_us) >= SLOW_QUERY)
}

fn common_error(unreadable: &UnreadablePaths) -> Option<&str> {
    let mut messages = unreadable.examples.iter().map(|path| path.error.message.as_str());
    let first = messages.next()?;
    let is_only_one = unreadable.count == unreadable.examples.len() as u64;
    (is_only_one && messages.all(|message| message == first)).then_some(first)
}

fn write_examples(
    page: &mut Page<'_>,
    indent: usize,
    group: &UncoveredGroup,
) -> fmt::Result {
    for UncoveredExample { path } in &group.examples {
        page.line(
            Lead::indent(indent + 2),
            &Text::new().word(Style::new(), page.path(path)),
        )?;
    }
    let more = group.count.saturating_sub(group.examples.len() as u64);
    if more > 0 && !group.examples.is_empty() {
        let more = format!("and {} more", human::number(more));
        let more = Text::new().words(page.styles().secondary, &more);
        page.line(Lead::indent(indent + 2), &more)?;
    }
    Ok(())
}
