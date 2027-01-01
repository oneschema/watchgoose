// SPDX-License-Identifier: MPL-2.0

use super::{
    command_line::quoted_words,
    human,
    page::{Lead, Page, Text},
    printable::Printable,
};
use serde_json::Value as Json;
use std::fmt;
use watchgoose_types::root_status::{
    FinishedRun, RunOutcome, Signal, Trigger, TriggerDefinition, TriggerRun,
};

const MOST_TRIGGERS: usize = 5;
const MOST_PATTERNS: usize = 3;
const LONGEST_COMMAND: usize = 140;
const LONGEST_EXPRESSION: usize = 60;

pub fn failure(trigger: &Trigger) -> Option<String> {
    let run = trigger.last_run.as_ref()?;
    match &run.outcome {
        RunOutcome::Exited(0) | RunOutcome::Replaced => None,
        RunOutcome::Exited(_)
        | RunOutcome::Signalled(_)
        | RunOutcome::NotStarted(_)
        | RunOutcome::Unknown(_)
        | RunOutcome::Other(_) => Some(outcome(&run.outcome)),
    }
}

pub fn write_triggers(
    page: &mut Page<'_>,
    label: Lead,
    indent: usize,
    triggers: &[Trigger],
) -> fmt::Result {
    let mut triggers: Vec<&Trigger> = triggers.iter().collect();
    triggers.sort_by_key(|trigger| failure(trigger).is_none());
    let hidden = triggers.len().saturating_sub(MOST_TRIGGERS);
    triggers.truncate(MOST_TRIGGERS);
    let names = triggers.iter().map(|trigger| Printable::new(&trigger.name).width());
    let widest = names.max().unwrap_or(0);
    let mut label = Some(label);
    for trigger in triggers {
        let name = Printable::new(&trigger.name);
        let lead = label.take().unwrap_or_else(|| Lead::indent(indent));
        let lead = lead
            .then(page.styles().heading, name.as_str())
            .space(widest - name.width() + 2);
        page.line(lead, &command(page, trigger.definition.as_ref()))?;
        page.line(Lead::indent(indent + widest + 2), &runs(page, trigger))?;
    }
    if hidden > 0 {
        page.plain(indent, &format!("and {} more", human::number(hidden as u64)))?;
    }
    Ok(())
}

fn command(page: &Page<'_>, definition: Option<&TriggerDefinition>) -> Text {
    match definition {
        Some(TriggerDefinition { command, .. }) => {
            let command = quoted_words(command);
            let command = shortened(command.as_str(), LONGEST_COMMAND);
            Text::new().words(page.styles().command, &command)
        }
        None => Text::new().plain(
            "its command can't be shown because the trigger contains non-UTF-8 text",
        ),
    }
}

fn runs(page: &Page<'_>, trigger: &Trigger) -> Text {
    let mut text = Text::new();
    if let Some(definition) = &trigger.definition {
        text = text.plain(&format!("runs for {}", files(definition))).separator();
    }
    if let Some(TriggerRun { started_ago_ms, files }) = trigger.running {
        let running = human::duration(started_ago_ms.into());
        text = text.plain(&format!("running for {running}, for {}", count(files)));
        text = text.separator();
    }
    match &trigger.last_run {
        Some(run) => {
            let FinishedRun { ended_ago_ms, took_ms: _, files, outcome: ended } = run;
            let ago = human::ago((*ended_ago_ms).into());
            text = text.plain(&format!("last ran {ago}, for {}", count(*files)));
            match failure(trigger) {
                Some(failure) => text
                    .separator()
                    .words(page.styles().warning, &format!("failed: {failure}")),
                None => text.separator().plain(&outcome(ended)),
            }
        }
        None if trigger.running.is_some() => text,
        None if trigger.was_restored => text.plain("hasn't run since the daemon started"),
        None => text.plain("hasn't run yet"),
    }
}

fn count(files: u64) -> String {
    human::count(files, "file", "files")
}

fn outcome(outcome: &RunOutcome) -> String {
    match outcome {
        // <llm-prose>
        // Windows error codes like `0xc0000005` are negative when signed, and users
        // recognize them in hex.
        // </llm-prose>
        RunOutcome::Exited(code @ ..0) => format!("exit code {code:#x}"),
        RunOutcome::Exited(code) => format!("exit code {code}"),
        RunOutcome::Signalled(Signal { number, name: Some(name) }) => {
            format!("ended by signal {number} ({name})")
        }
        RunOutcome::Signalled(Signal { number, name: None }) => {
            format!("ended by signal {number}")
        }
        RunOutcome::NotStarted(Some(error)) => {
            format!("it couldn't start: {error}")
        }
        RunOutcome::NotStarted(None) => "it couldn't start".to_owned(),
        RunOutcome::Replaced => {
            "stopped, because files changed. The next run includes its files".to_owned()
        }
        RunOutcome::Unknown(error) => {
            format!("how it ended isn't known: {}", error.message)
        }
        RunOutcome::Other(name) => {
            format!("this version of watchgoose doesn't know how it ended: {name}")
        }
    }
}

// --- Which files ---

fn files(definition: &TriggerDefinition) -> String {
    let TriggerDefinition { command: _, relative_root, expression } = definition;
    let files = match expression {
        None => "all files".to_owned(),
        Some(expression) => in_patterns(expression).unwrap_or_else(|| {
            let expression = shortened(&expression.to_string(), LONGEST_EXPRESSION);
            format!("files that match {expression}")
        }),
    };
    let directory =
        relative_root.as_ref().map(|directory| Printable::path(directory, None));
    let is_shallow = expression.as_ref().is_some_and(is_shallow);
    match (directory, is_shallow) {
        (None, false) => files,
        (None, true) => format!("{files} in the root directory only"),
        (Some(directory), false) => format!("{files} in {}", directory.as_str()),
        (Some(directory), true) => {
            format!("{files} in the directory {} only", directory.as_str())
        }
    }
}

// <llm-prose>
/// Whole-path patterns like `*.rs` match only files directly in the directory, though
/// many users expect them to match `src/main.rs` too.
// </llm-prose>
fn is_shallow(expression: &Json) -> bool {
    match whole_path_patterns(expression).as_deref() {
        Some([pattern]) => !pattern.contains('/') && !pattern.contains("**"),
        Some([..]) | None => false,
    }
}

fn in_patterns(expression: &Json) -> Option<String> {
    if let Some(included) = patterns(expression) {
        return Some(included);
    }
    if let Some(excluded) = excluded_patterns(expression) {
        return Some(format!("all files but {excluded}"));
    }
    match expression.as_array()?.as_slice() {
        [all, excluded, included] if all == "allof" => Some(format!(
            "{}, but not {}",
            patterns(included)?,
            excluded_patterns(excluded)?
        )),
        [..] => None,
    }
}

fn excluded_patterns(expression: &Json) -> Option<String> {
    match expression.as_array()?.as_slice() {
        [not, excluded] if not == "not" => patterns(excluded),
        [..] => None,
    }
}

fn patterns(expression: &Json) -> Option<String> {
    let patterns = whole_path_patterns(expression)?;
    let shown = patterns.iter().take(MOST_PATTERNS);
    let shown: Vec<String> =
        shown.map(|pattern| shortened(pattern, LONGEST_EXPRESSION)).collect();
    let hidden = patterns.len() - shown.len();
    let shown = shown.join(", ");
    Some(match hidden {
        0 => shown,
        hidden => format!("{shown} and {} more", human::number(hidden as u64)),
    })
}

fn whole_path_patterns(expression: &Json) -> Option<Vec<&str>> {
    let [any, terms @ ..] = expression.as_array()?.as_slice() else { return None };
    if any != "anyof" || terms.is_empty() {
        return None;
    }
    let patterns = terms.iter().map(|term| match term.as_array()?.as_slice() {
        [term, pattern, scope] if term == "match" && scope == "wholename" => {
            pattern.as_str()
        }
        [..] => None,
    });
    patterns.collect()
}

fn shortened(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}...", text[..end].trim_end()),
        None => text.to_owned(),
    }
}
