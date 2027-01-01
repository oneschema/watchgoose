// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    fields::{DEFAULT_FIELDS, FieldList},
    names::TriggerName,
    query::{Query, legacy_args::LegacyArgs},
    root::Root,
    system::{check_command, name_from},
    value::{Object, Value},
};
use gander::RelPath;
use std::{
    ffi::{OsStr, OsString},
    iter,
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::warn;

// <llm-prose>
/// `serde_bser` allows 128 nesting levels and `serde_json` (used by `watchgoose` for
/// JSON) allows 127, while `trigger-list` wraps each definition in two more levels. A
/// lower cap here keeps a client from creating a trigger and then failing to read
/// `trigger-list`.
// </llm-prose>
const MAX_DEFINITION_DEPTH: usize = 100;

const FIELDS: [&str; 10] = [
    "append_files",
    "chdir",
    "command",
    "expression",
    "max_files_stdin",
    "name",
    "relative_root",
    "stderr",
    "stdin",
    "stdout",
];

// <llm-prose>
/// Holds the raw trigger object, including unread keys, so `trigger-list` and the state
/// file preserve it unchanged.
// </llm-prose>
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerDefinition(Value);

impl TriggerDefinition {
    pub fn new(definition: Value) -> Self {
        Self(definition)
    }

    // <llm-prose>
    /// Refuses unknown fields only here, not when reading the state file, so triggers
    /// accepted by an earlier version keep working.
    // </llm-prose>
    pub fn from_request(definition: Value) -> Result<Self, CommandError> {
        let mut fields = definition.as_object().into_iter().flat_map(Object::keys);
        match fields.find(|field| !FIELDS.contains(&field.as_str())) {
            None => Ok(Self(definition)),
            Some(field) => Err(CommandError::validation(format!(
                "unknown trigger field `{field}`. Use `expression` to select files. The \
                 trigger hasn't changed"
            ))),
        }
    }

    pub fn from_patterns(name: &Value, args: LegacyArgs) -> Result<Self, CommandError> {
        if args.rest.is_empty() {
            return Err(CommandError::failed("no command was specified"));
        }
        let mut definition = Object::new();
        let mut set = |key: &str, value: Value| definition.insert(key.to_owned(), value);
        set("name", name.clone());
        set("append_files", Value::Bool(true));
        set("stdin", Value::Array(DEFAULT_FIELDS.into_iter().map(Value::text).collect()));
        set("command", Value::Array(args.rest));
        if let Some(expression) = args.expression {
            set("expression", expression);
        }
        Ok(Self(Value::Object(definition)))
    }

    pub fn name(&self) -> Option<TriggerName> {
        self.parse_name().ok()
    }

    fn parse_name(&self) -> Result<TriggerName, CommandError> {
        let name = self.0.get("name");
        let name = name
            .and_then(Value::as_str)
            .ok_or_else(|| CommandError::validation("invalid or missing name"))?;
        TriggerName::new(name).map_err(CommandError::validation)
    }

    pub fn is_same_as(&self, other: &Self) -> bool {
        self.0.is_same_as(&other.0)
    }

    pub fn log_dropped(&self, name: &TriggerName, root: &Path) {
        let command = self.0.get("command");
        let words = command.and_then(Value::as_str_list).unwrap_or_default().join(" ");
        warn!(
            "{}: the state file has two different triggers called {name}. The one with the \
             command `{words}` is dropped",
            root.display()
        );
    }
}

impl From<TriggerDefinition> for Value {
    fn from(definition: TriggerDefinition) -> Self {
        definition.0
    }
}

#[derive(Debug)]
pub struct TriggerSpec {
    pub(super) definition: TriggerDefinition,
    pub(super) name: TriggerName,
    pub(super) query: Arc<Query>,
    pub(super) program: OsString,
    pub(super) args: Vec<OsString>,
    pub(super) append_files: bool,
    pub(super) stdin: Input,
    pub(super) max_files_stdin: Option<usize>,
    pub(super) stdout: Option<Redirect>,
    pub(super) stderr: Option<Redirect>,
    pub(super) chdir: Option<PathBuf>,
}

impl TriggerSpec {
    pub fn parse(
        definition: TriggerDefinition,
        root: &Root,
    ) -> Result<Self, CommandError> {
        let name = definition.parse_name()?;
        if definition.0.depth() > MAX_DEFINITION_DEPTH {
            return Err(CommandError::validation(format!(
                "the definition of trigger {name} has more than {MAX_DEFINITION_DEPTH} lists \
                 and objects inside each other"
            )));
        }
        let empty = Object::new();
        let options = definition.0.as_object().unwrap_or(&empty);
        let mut query = Object::new();
        for key in ["expression", "relative_root"] {
            let value = options.get(key).filter(|value| **value != Value::Null);
            if let Some(value) = value {
                query.insert(key.to_owned(), value.clone());
            }
        }
        let mut query = Query::parse(&query, root.case())?;
        let invalid_command = || CommandError::validation("invalid command array");
        let command = options.get("command").and_then(Value::as_array);
        let command: Option<Vec<OsString>> = command
            .ok_or_else(invalid_command)?
            .iter()
            .map(|arg| Some(name_from(arg.as_string()?)?.into_owned()))
            .collect();
        let mut args = command.ok_or_else(invalid_command)?.into_iter();
        let program = args.next().ok_or_else(invalid_command)?;
        let args: Vec<OsString> = args.collect();
        let append_files = match options.get("append_files") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(|| {
                CommandError::validation("append_files must be a boolean")
            })?,
        };
        check_command(&program, &args, append_files)?;
        let stdin = Input::parse(options.get("stdin"))?;
        query.fields = match stdin {
            Input::Json => FieldList::parse(options.get("stdin"))?,
            // <llm-prose>
            // Non-JSON modes don't need extra fields because `Matches::names` already
            // provides the names.
            // </llm-prose>
            Input::Nothing | Input::NamePerLine => FieldList::from_names(&[])?,
        };
        let max_files_stdin = match options.get("max_files_stdin") {
            None => None,
            Some(value) => {
                let limit = value.as_unsigned().and_then(|n| usize::try_from(n).ok());
                let limit = limit.ok_or_else(|| {
                    CommandError::validation("max_files_stdin must be >= 0")
                })?;
                Some(limit).filter(|limit| *limit > 0)
            }
        };
        let chdir = match options.get("chdir") {
            None => None,
            Some(dir) => {
                let dir = dir
                    .as_path()
                    .ok_or_else(|| CommandError::validation("chdir must be a string"))?;
                Some(dir.into_owned())
            }
        };
        Ok(Self {
            name,
            query: Arc::new(query),
            program,
            args,
            append_files,
            stdin,
            max_files_stdin,
            stdout: Redirect::parse(options, "stdout")?,
            stderr: Redirect::parse(options, "stderr")?,
            chdir,
            definition,
        })
    }

    pub fn name(&self) -> &TriggerName {
        &self.name
    }

    pub fn definition(&self) -> &TriggerDefinition {
        &self.definition
    }

    pub fn words(&self) -> impl Iterator<Item = &OsStr> {
        iter::once(&self.program).chain(&self.args).map(OsString::as_os_str)
    }

    pub fn relative_root(&self) -> &RelPath {
        self.query.relative_root()
    }

    pub fn expression(&self) -> Option<&Value> {
        let expression = self.definition.0.get("expression");
        expression.filter(|expression| **expression != Value::Null)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Input {
    Nothing,
    Json,
    NamePerLine,
}

impl Input {
    fn parse(value: Option<&Value>) -> Result<Self, CommandError> {
        let Some(value) = value else { return Ok(Self::Nothing) };
        if value.as_array().is_some() {
            return Ok(Self::Json);
        }
        match value.as_str() {
            Some("/dev/null") => Ok(Self::Nothing),
            Some("NAME_PER_LINE") => Ok(Self::NamePerLine),
            Some(invalid) => {
                Err(CommandError::validation(format!("invalid stdin value {invalid}")))
            }
            None => Err(CommandError::validation("invalid value for stdin")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Redirect {
    pub(super) path: PathBuf,
    pub(super) append: bool,
}

impl Redirect {
    fn parse(definition: &Object, label: &str) -> Result<Option<Self>, CommandError> {
        let Some(value) = definition.get(label) else { return Ok(None) };
        let text = value.as_string().ok_or_else(|| {
            CommandError::validation(format!("{label} must be a string"))
        })?;
        let (path, append) = if let Some(path) = text.strip_prefix(b">>") {
            (path, true)
        } else if let Some(path) = text.strip_prefix(b">") {
            (path, false)
        } else {
            return Err(CommandError::validation(format!(
                "{label}: must be prefixed with either > or >>, got {}",
                String::from_utf8_lossy(text)
            )));
        };
        let path = name_from(path).ok_or_else(|| {
            CommandError::validation(format!("{label} must be the path of a file"))
        })?;
        Ok(Some(Self { path: path.into_owned().into(), append }))
    }
}
