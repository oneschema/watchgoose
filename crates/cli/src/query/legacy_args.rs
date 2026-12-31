// SPDX-License-Identifier: MPL-2.0

use crate::{error::CommandError, value::Value};

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyArgs {
    pub expression: Option<Value>,
    pub rest: Vec<Value>,
}

impl LegacyArgs {
    pub fn parse(args: &[Value]) -> Self {
        let mut included = Vec::new();
        let mut excluded = Vec::new();
        let mut is_included = true;
        let mut is_negated = false;
        let mut term = "match";
        let mut rest = args;
        while let Some((arg, after)) = rest.split_first() {
            rest = after;
            match arg.as_str() {
                Some("--") => break,
                Some("-X") => is_included = false,
                Some("-I") => is_included = true,
                Some("!") => is_negated = true,
                Some("-P") => term = "ipcre",
                Some("-p") => term = "pcre",
                Some(_) | None => {
                    let mut expression = Value::Array(vec![
                        Value::text(term),
                        arg.clone(),
                        Value::text("wholename"),
                    ]);
                    if is_negated {
                        expression = Value::Array(vec![Value::text("not"), expression]);
                    }
                    let group = if is_included { &mut included } else { &mut excluded };
                    group.push(expression);
                    is_negated = false;
                    term = "match";
                }
            }
        }
        let any_of = |mut terms: Vec<Value>| {
            terms.insert(0, Value::text("anyof"));
            Value::Array(terms)
        };
        let included = (!included.is_empty()).then(|| any_of(included));
        let excluded = (!excluded.is_empty())
            .then(|| Value::Array(vec![Value::text("not"), any_of(excluded)]));
        let expression = match (included, excluded) {
            (Some(included), Some(excluded)) => {
                Some(Value::Array(vec![Value::text("allof"), excluded, included]))
            }
            (Some(only), None) | (None, Some(only)) => Some(only),
            (None, None) => None,
        };
        Self { expression, rest: rest.to_vec() }
    }
}

// <llm-prose>
/// [`LegacyArgs::parse`] doesn't check argument types, so run this first. `args` must be
/// the whole command (including its name) so errors report the right position.
// </llm-prose>
pub fn check_legacy_args(args: &[Value], start: usize) -> Result<(), CommandError> {
    match args[start..].iter().position(|arg| arg.as_string().is_none()) {
        Some(index) => Err(CommandError::query_parse(format!(
            "rule @ position {} is not a string value",
            start + index
        ))),
        None => Ok(()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_flag_is_about_the_next_pattern_only() {
        let parse = |args: &[&str]| {
            let args: Vec<Value> = args.iter().map(|arg| Value::text(*arg)).collect();
            LegacyArgs::parse(&args).expression.expect("there are patterns")
        };
        let term = |name: &str, pattern: &str| {
            Value::Array([name, pattern, "wholename"].map(Value::text).to_vec())
        };
        let not = |inner: Value| Value::Array(vec![Value::text("not"), inner]);
        let any_of = |mut terms: Vec<Value>| {
            terms.insert(0, Value::text("anyof"));
            Value::Array(terms)
        };
        for (args, first) in [
            (["!", "a", "b"], not(term("match", "a"))),
            (["-p", "a", "b"], term("pcre", "a")),
            (["-P", "a", "b"], term("ipcre", "a")),
        ] {
            let expected = any_of(vec![first, term("match", "b")]);
            assert_eq!(parse(&args), expected, "{args:?}");
        }
        let excluded = not(any_of(vec![term("match", "a"), term("match", "b")]));
        let included = any_of(vec![term("match", "c")]);
        assert_eq!(
            parse(&["-X", "a", "b", "-I", "c"]),
            Value::Array(vec![Value::text("allof"), excluded, included]),
        );
    }
}
