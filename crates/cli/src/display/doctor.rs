// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::Arg,
    human,
    page::{Lead, Options, Page, Text},
    theme::Level,
};
use crate::{
    doctor::{
        fix::{Change, Fix},
        problem::{Description, Problem, Reader, Severity},
        report::{
            Check, Finding, FixOutcome, FixReport, FixResult, Report, Subject, Topic,
        },
    },
    sysctl::Way,
};
use std::{cmp::Reverse, fmt};

pub fn write_report(
    out: &mut dyn fmt::Write,
    report: &Report,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let reader = options.into();
    let mut problems: Vec<_> = report.checks.iter().filter_map(find_problem).collect();
    problems.sort_by_key(|(_, level, _)| Reverse(*level));
    let unknown: Vec<_> = report.checks.iter().filter_map(why_unknown).collect();
    write_headline(&mut page, report.checks.len(), &problems, unknown.len())?;
    for (check, level, problem) in &problems {
        page.blank()?;
        write_problem(&mut page, check, *level, problem, reader)?;
    }
    if !unknown.is_empty() {
        page.blank()?;
        let heading = Text::new().words(page.styles().heading, "Couldn't check");
        page.line(page.marked(0, Level::Note), &heading)?;
        for (check, why) in &unknown {
            let subject = subject_in_parentheses(&page, check);
            let line = format!("{}{subject}: {why}.", check.topic.title());
            page.line(Lead::indent(2), &Text::new().prose(page.styles(), &line))?;
        }
    }
    let checks = report.checks.iter();
    let fixable = checks.clone().filter_map(|check| check.change(reader)).count();
    let all = checks.filter(|check| check.needs_fix()).count();
    if fixable > 0 {
        page.blank()?;
        let what = match (fixable, all) {
            (1, 1) => "this".to_owned(),
            (_, _) if fixable == all => "all of this".to_owned(),
            (_, _) => format!("{fixable} of these {all}"),
        };
        let command = page.watchy(&[Arg::Is("doctor"), Arg::Is("--fix")]);
        page.action(0, &format!("To fix {what}, run `{command}`."))?;
    }
    Ok(())
}

pub fn write_verbose_report(
    out: &mut dyn fmt::Write,
    report: &Report,
    options: &Options<'_>,
) -> fmt::Result {
    write_report(out, report, options)?;
    let mut page = Page::new(out, options);
    page.blank()?;
    for check in &report.checks {
        if let Finding::Fine(fine) = &check.finding {
            let found = fine.describe(options.into());
            let subject = subject_in_parentheses(&page, check);
            let line = format!("{}{subject}: {found}", check.topic.title());
            let text = Text::new().prose(page.styles(), &line);
            page.line(page.marked(0, Level::Fine), &text)?;
        }
    }
    Ok(())
}

fn subject_in_parentheses(page: &Page<'_>, check: &Check) -> String {
    match &check.subject {
        Some(Subject::Directory(path)) => {
            format!(" ({})", page.path(path).without_backticks())
        }
        Some(Subject::Process(process)) => human::in_parentheses(Some(*process)),
        None => String::new(),
    }
}

fn find_problem(check: &Check) -> Option<(&Check, Level, &Problem)> {
    let problem = check.problem()?;
    let level = match problem.severity() {
        Severity::Note => Level::Note,
        Severity::Warning => Level::Warning,
        Severity::Problem => Level::Problem,
    };
    Some((check, level, problem))
}

fn why_unknown(check: &Check) -> Option<(&Check, &str)> {
    match &check.finding {
        Finding::Unknown(why) => Some((check, why)),
        Finding::Fine(_) | Finding::Problem(_) => None,
    }
}

fn write_headline(
    page: &mut Page<'_>,
    checks: usize,
    problems: &[(&Check, Level, &Problem)],
    unknown: usize,
) -> fmt::Result {
    let count_of = |wanted: Level| {
        problems.iter().filter(|(_, level, _)| *level == wanted).count() as u64
    };
    let problems = human::count(count_of(Level::Problem), "problem", "problems");
    let warnings = human::count(count_of(Level::Warning), "warning", "warnings");
    let notes = count_of(Level::Note);
    let (level, found) = match (count_of(Level::Problem), count_of(Level::Warning)) {
        (0, 0) if unknown == 0 && notes == 0 => {
            (Level::Fine, "These checks found no problems".to_owned())
        }
        (0, 0) if unknown == 0 => (Level::Note, human::count(notes, "note", "notes")),
        (0, 0) => {
            (Level::Note, "No problems found, but not all could be checked".to_owned())
        }
        (_, 0) => (Level::Problem, problems),
        (0, _) => (Level::Warning, warnings),
        (_, _) => (Level::Problem, format!("{problems} and {warnings}")),
    };
    let checks = human::count(checks as u64, "check", "checks");
    let styles = page.styles();
    let headline = Text::new().words(styles.level(level), &found).separator();
    page.line(page.marked(0, level), &headline.words(styles.secondary, &checks))
}

fn write_problem(
    page: &mut Page<'_>,
    check: &Check,
    level: Level,
    problem: &Problem,
    reader: Reader<'_>,
) -> fmt::Result {
    let Description { what, meaning } = problem.describe(reader);
    let styles = page.styles();
    let title = Text::new().heading(styles, check.topic.title());
    page.line(page.marked(0, level), &title)?;
    page.line(Lead::indent(2), &Text::new().prose(styles, &what))?;
    if level > Level::Note {
        page.line(Lead::indent(2), &Text::new().prose(styles, meaning))?;
    }
    match &problem.fix(reader) {
        Fix::Automatic(change @ (Change::RestartDaemon(_) | Change::MakePrivate(_))) => {
            page.action(2, &format!("Watchy can {change}."))
        }
        Fix::Automatic(change @ Change::RaiseLimit(sysctl)) => {
            let action =
                format!("An administrator can {change}, now and after each reboot:");
            page.action_with_commands(2, &action, &sysctl.commands())
        }
        Fix::Suggestion { advice, commands } => {
            page.action_with_commands(2, advice, commands)
        }
    }
}

// --- Fixes ---

#[derive(Clone, Debug)]
pub struct Question<'a> {
    pub topic: Topic,
    pub change: &'a Change,
    pub way: Way,
}

pub fn write_question(
    out: &mut dyn fmt::Write,
    question: &Question<'_>,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    page.blank()?;
    let title = Text::new().heading(page.styles(), question.topic.title());
    page.line(page.marked(0, Level::Working), &title)?;
    match (question.change, question.way) {
        (change @ (Change::RestartDaemon(_) | Change::MakePrivate(_)), _) => {
            page.action(2, &format!("Watchy will {change}."))
        }
        (change @ Change::RaiseLimit(_), Way::Directly) => {
            page.action(2, &format!("Watchy will {change}, now and after each reboot."))
        }
        (change @ Change::RaiseLimit(sysctl), Way::WithSudo) => {
            let action = format!(
                "To {change}, watchy will run these commands, and `sudo` may ask for your \
                 password:"
            );
            page.action_with_commands(2, &action, &sysctl.commands())
        }
    }
}

pub fn write_fixes(
    out: &mut dyn fmt::Write,
    report: &FixReport,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    page.blank()?;
    if report.results.is_empty() {
        let nothing =
            Text::new().plain("There is nothing that watchy can fix by itself.");
        return page.line(page.marked(0, Level::Note), &nothing);
    }
    for FixResult { check, change, outcome } in &report.results {
        let (level, text) = match outcome {
            FixOutcome::Fixed => (Level::Fine, fixed(change)),
            FixOutcome::NoEffect => {
                (Level::Problem, "the change was made, but didn't help".to_owned())
            }
            FixOutcome::Failed(error) => {
                (Level::Problem, format!("the fix failed: {error}"))
            }
            FixOutcome::Declined => (Level::Note, "not changed".to_owned()),
            FixOutcome::LeftToAdministrator => {
                (Level::Warning, "an administrator has to run:".to_owned())
            }
        };
        let title = Text::new().heading(page.styles(), check.topic.title());
        let line = title.attached(page.styles().heading, ":").prose(page.styles(), &text);
        page.line(page.marked(0, level), &line)?;
        if *outcome == FixOutcome::LeftToAdministrator {
            page.commands(6, &change.commands())?;
        }
    }
    page.blank()?;
    write_report(out, &report.after, options)
}

fn fixed(change: &Change) -> String {
    match change {
        Change::RaiseLimit(sysctl) => format!("changed. {}", sysctl.effect()),
        Change::RestartDaemon(_) | Change::MakePrivate(_) => {
            "fixed, and checked again".to_owned()
        }
    }
}

impl<'a> From<&'a Options<'_>> for Reader<'a> {
    fn from(options: &'a Options<'_>) -> Self {
        Self { shell: options.shell, clock: &options.clock }
    }
}
