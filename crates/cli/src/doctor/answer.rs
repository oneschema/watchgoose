// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Output format for `watchy doctor --json`.
//!
//! Existing fields keep their names and meanings. Lists hold objects instead of strings
//! so entries can gain new fields later.
// </llm-prose>

use super::{
    fix::{Change, Fix},
    problem::{Description, Reader, Severity},
    report::{Check, Finding, FixOutcome, FixReport, FixResult, Report, Subject, Topic},
};
#[cfg(test)]
use schemars::JsonSchema;
use serde::Serialize;
use watchy_types::{paths::PathBytes, units::ProcessId};

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct DoctorAnswer {
    pub checks: Vec<CheckAnswer>,
    // <llm-prose>
    /// When `--fix` runs, `checks` holds the results after those fixes.
    // </llm-prose>
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixes: Option<Vec<FixedAnswer>>,
}

impl DoctorAnswer {
    pub fn new(report: &Report, reader: Reader<'_>) -> Self {
        let checks = report.checks.iter().map(|check| CheckAnswer::new(check, reader));
        Self { checks: checks.collect(), fixes: None }
    }

    pub fn of_fixes(
        FixReport { results, after }: &FixReport,
        reader: Reader<'_>,
    ) -> Self {
        let fixes = results.iter().map(FixedAnswer::new).collect();
        Self { fixes: Some(fixes), ..Self::new(after, reader) }
    }
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct CheckAnswer {
    #[cfg_attr(test, schemars(with = "String"))]
    pub check: Topic,
    pub subject: Option<SubjectAnswer>,
    pub result: &'static str,
    pub what: String,
    pub meaning: Option<String>,
    pub fix: Option<FixAnswer>,
}

impl CheckAnswer {
    fn new(check: &Check, reader: Reader<'_>) -> Self {
        let (result, what, meaning, fix) = match &check.finding {
            Finding::Fine(fine) => ("fine", fine.describe(reader), None, None),
            Finding::Problem(problem) => {
                let result = match problem.severity() {
                    Severity::Note => "note",
                    Severity::Warning => "warning",
                    Severity::Problem => "problem",
                };
                let Description { what, meaning } = problem.describe(reader);
                let fix = FixAnswer::new(problem.fix(reader));
                (result, what, Some(meaning.to_owned()), Some(fix))
            }
            Finding::Unknown(why) => ("unknown", why.clone(), None, None),
        };
        let subject = check.subject.as_ref().map(SubjectAnswer::new);
        Self { check: check.topic, subject, result, what, meaning, fix }
    }
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct SubjectAnswer {
    pub directory: Option<PathBytes>,
    pub process_id: Option<ProcessId>,
}

impl SubjectAnswer {
    fn new(subject: &Subject) -> Self {
        match subject {
            Subject::Directory(path) => {
                let is_utf8 = str::from_utf8(&path.0).is_ok();
                Self { directory: is_utf8.then(|| path.clone()), process_id: None }
            }
            Subject::Process(process) => {
                Self { directory: None, process_id: Some(*process) }
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct FixAnswer {
    pub by: &'static str,
    pub advice: String,
    pub commands: Vec<CommandAnswer>,
}

impl FixAnswer {
    fn new(fix: Fix) -> Self {
        let (by, advice, commands) = match fix {
            Fix::Automatic(change) => {
                let (by, who) = match change {
                    Change::RaiseLimit(_) => ("administrator", "An administrator"),
                    Change::RestartDaemon(_) | Change::MakePrivate(_) => {
                        ("watchy", "Watchy")
                    }
                };
                (by, format!("{who} can {change}."), change.commands())
            }
            Fix::Suggestion { advice, commands } => ("user", advice, commands),
        };
        let commands = commands.iter();
        let commands = commands.map(|line| CommandAnswer { line: line.to_string() });
        Self { by, advice, commands: commands.collect() }
    }
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct CommandAnswer {
    pub line: String,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct FixedAnswer {
    #[cfg_attr(test, schemars(with = "String"))]
    pub check: Topic,
    pub subject: Option<SubjectAnswer>,
    pub result: &'static str,
    pub error: Option<String>,
}

impl FixedAnswer {
    fn new(FixResult { check, change: _, outcome }: &FixResult) -> Self {
        let error = match outcome {
            FixOutcome::Failed(error) => Some(error.clone()),
            FixOutcome::Fixed
            | FixOutcome::NoEffect
            | FixOutcome::Declined
            | FixOutcome::LeftToAdministrator => None,
        };
        Self {
            check: check.topic,
            subject: check.subject.as_ref().map(SubjectAnswer::new),
            result: outcome.id(),
            error,
        }
    }
}
