// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Some clients match on error text, so we copy Watchman's messages where it has them.
//! Don't fix their capitalization or quoting, even when it looks wrong.
// </llm-prose>

use super::{Expr, IntComparison, Moment, PatternId, SeenEvent, Target, imp::Operator};
use crate::{
    clock::ClockSpec,
    error::CommandError,
    fields::TimeField,
    filename::{DirName, NameSet, SuffixSet},
    pcre::PcrePattern,
    value::Value,
    wildmatch::{Options, Pattern, Scope},
};
use gander::FileKind;
use watchgoose_sys::CaseSensitivity;

pub const TERMS: &[&str] = &[
    "allof", "anyof", "dirname", "empty", "exists", "false", "idirname", "imatch",
    "iname", "ipcre", "match", "name", "not", "pcre", "since", "size", "suffix", "true",
    "type",
];

impl Expr {
    pub fn parse(value: &Value, case: CaseSensitivity) -> Result<Self, CommandError> {
        Self::parse_term(value, case, &mut PatternId(0))
    }

    fn parse_term(
        value: &Value,
        case: CaseSensitivity,
        next: &mut PatternId,
    ) -> Result<Self, CommandError> {
        let term = value.as_array();
        let name = match term {
            Some([]) => None,
            Some([first, ..]) => Some(first.as_str().ok_or_else(|| {
                CommandError::query_parse(
                    "first element of an expression must be a string",
                )
            })?),
            None => value.as_str(),
        };
        let name = name.ok_or_else(|| {
            CommandError::query_parse("expected array or string for an expression")
        })?;
        match name {
            "allof" => Self::parse_list(name, term, case, next).map(Self::AllOf),
            "anyof" => Self::parse_list(name, term, case, next).map(Self::AnyOf),
            "not" => match term {
                Some([_, inner]) => {
                    Ok(Self::Not(Box::new(Self::parse_term(inner, case, next)?)))
                }
                Some(_) | None => {
                    Err(CommandError::query_parse("must use [\"not\", expr]"))
                }
            },
            "true" => Ok(Self::True),
            "false" => Ok(Self::False),
            "exists" => Ok(Self::Exists),
            "empty" => Ok(Self::Empty),
            "name" => Self::parse_name(name, term, case),
            "iname" => Self::parse_name(name, term, CaseSensitivity::Insensitive),
            "match" => Self::parse_match(name, term, case, next),
            "imatch" => Self::parse_match(name, term, CaseSensitivity::Insensitive, next),
            "pcre" => Self::parse_pcre(name, term, case),
            "ipcre" => Self::parse_pcre(name, term, CaseSensitivity::Insensitive),
            "suffix" => Self::parse_suffix(name, term),
            "dirname" => Self::parse_dirname(name, term, case),
            "idirname" => Self::parse_dirname(name, term, CaseSensitivity::Insensitive),
            "type" => Self::parse_type(term),
            "size" => IntComparison::parse(expect_array(name, term)?).map(Self::Size),
            "since" => Self::parse_since(term),
            unknown => Err(CommandError::query_parse(format!(
                "unknown expression term '{unknown}'"
            ))),
        }
    }

    fn parse_list(
        name: &str,
        term: Option<&[Value]>,
        case: CaseSensitivity,
        next: &mut PatternId,
    ) -> Result<Vec<Self>, CommandError> {
        match term {
            Some([_, terms @ ..]) if !terms.is_empty() => {
                terms.iter().map(|term| Self::parse_term(term, case, next)).collect()
            }
            Some(_) | None => {
                Err(CommandError::query_parse(format!("must use [\"{name}\", expr...]")))
            }
        }
    }

    fn parse_name(
        name: &str,
        term: Option<&[Value]>,
        case: CaseSensitivity,
    ) -> Result<Self, CommandError> {
        let term = expect_array(name, term)?;
        if !(2..=3).contains(&term.len()) {
            return Err(wrong_count(name));
        }
        let target = Target::parse(term, name)?;
        let wanted = string_or_list(name, &term[1])?;
        Ok(Self::Name { names: NameSet::new(&wanted, case), target })
    }

    fn parse_match(
        name: &str,
        term: Option<&[Value]>,
        case: CaseSensitivity,
        next: &mut PatternId,
    ) -> Result<Self, CommandError> {
        let term = term.unwrap_or_default();
        let pattern = term.get(1).and_then(Value::as_string).ok_or_else(|| {
            CommandError::query_parse(format!(
                "First parameter to \"{name}\" term must be a pattern string"
            ))
        })?;
        let target = Target::parse(term, name)?;
        let flag = |key: &str| {
            let Some(options) = term.get(3) else { return Ok(false) };
            let options = options.as_object().ok_or_else(|| {
                CommandError::query_parse(format!(
                    "Third parameter to \"{name}\" term must be an optional object"
                ))
            })?;
            options.get(key).map_or(Ok(false), |value| {
                value.as_bool().ok_or_else(|| {
                    CommandError::query_parse(format!(
                        "{key} option for \"{name}\" term must be a boolean"
                    ))
                })
            })
        };
        let options = Options {
            case,
            include_dotfiles: flag("includedotfiles")?,
            no_escape: flag("noescape")?,
        };
        let scope = match target {
            Target::Basename => Scope::Basename,
            Target::WholeName => Scope::Path,
        };
        if term.len() > 4 {
            return Err(CommandError::query_parse(format!(
                "too many parameters passed to \"{name}\" expression"
            )));
        }
        let pattern =
            Pattern::new(pattern, scope, options).map_err(CommandError::query_parse)?;
        let id = *next;
        next.0 += 1;
        Ok(Self::Match { pattern, target, id })
    }

    fn parse_pcre(
        name: &str,
        term: Option<&[Value]>,
        case: CaseSensitivity,
    ) -> Result<Self, CommandError> {
        let term = term.unwrap_or_default();
        let pattern = term.get(1).and_then(Value::as_str).ok_or_else(|| {
            CommandError::query_parse(format!(
                "First parameter to \"{name}\" term must be a pattern string"
            ))
        })?;
        let target = Target::parse(term, name)?;
        let pattern = PcrePattern::new(pattern, case).map_err(|error| {
            CommandError::query_parse(format!("invalid {name}: {error}"))
        })?;
        Ok(Self::Pcre { pattern: Box::new(pattern), target })
    }

    fn parse_suffix(name: &str, term: Option<&[Value]>) -> Result<Self, CommandError> {
        let [_, suffixes] = expect_array(name, term)? else {
            return Err(wrong_count(name));
        };
        let suffixes = string_or_list(name, suffixes)?;
        Ok(Self::Suffix(SuffixSet::new(&suffixes)))
    }

    fn parse_dirname(
        name: &str,
        term: Option<&[Value]>,
        case: CaseSensitivity,
    ) -> Result<Self, CommandError> {
        let term = expect_array(name, term)?;
        if !(2..=3).contains(&term.len()) {
            return Err(wrong_count(name));
        }
        let dir = term[1].as_string().ok_or_else(|| {
            CommandError::query_parse(format!("Argument 2 to '{name}' must be a string"))
        })?;
        let depth = match term.get(2) {
            Some(depth) => {
                let depth = depth.as_array().ok_or_else(|| wrong_count(name))?;
                let comparison = IntComparison::parse(depth)?;
                if depth.first().and_then(Value::as_str) != Some("depth") {
                    return Err(CommandError::query_parse(format!(
                        "Third parameter to '{name}' should be a relational depth term"
                    )));
                }
                comparison
            }
            None => IntComparison { operator: Operator::Ge, operand: 0 },
        };
        Ok(Self::DirName { dir: DirName::new(dir), depth, case })
    }

    fn parse_type(term: Option<&[Value]>) -> Result<Self, CommandError> {
        let term = term.ok_or_else(|| {
            CommandError::query_parse("\"type\" term requires a type string parameter")
        })?;
        let letter = term.get(1).and_then(Value::as_str).ok_or_else(|| {
            CommandError::query_parse(
                "First parameter to \"type\" term must be a type string",
            )
        })?;
        Ok(Self::Type(match letter {
            "b" => FileKind::BlockDevice,
            "c" => FileKind::CharDevice,
            "d" => FileKind::Dir,
            "D" => FileKind::Door,
            "f" => FileKind::File,
            "p" => FileKind::Fifo,
            "l" => FileKind::Symlink,
            "s" => FileKind::Socket,
            invalid => {
                return Err(CommandError::query_parse(format!(
                    "invalid type string '{invalid}'"
                )));
            }
        }))
    }

    fn parse_since(term: Option<&[Value]>) -> Result<Self, CommandError> {
        let term = term.ok_or_else(|| {
            CommandError::query_parse("\"since\" term must be an array")
        })?;
        if !(2..=3).contains(&term.len()) {
            return Err(CommandError::query_parse(
                "\"since\" term has invalid number of parameters",
            ));
        }
        let since = ClockSpec::parse(&term[1]).map_err(|_| {
            CommandError::query_parse("invalid clockspec for \"since\" term")
        })?;
        let field = match term.get(2) {
            None => "oclock",
            Some(field) => field.as_str().ok_or_else(|| {
                CommandError::query_parse(
                    "field name for \"since\" term must be a string",
                )
            })?,
        };
        let since = match since {
            ClockSpec::Clock(clock) => Moment::Clock(clock),
            ClockSpec::Timestamp(time) => Moment::Time(time),
            ClockSpec::Cursor(_) => {
                return Err(CommandError::query_parse(
                    "named cursors are not allowed in \"since\" terms",
                ));
            }
            ClockSpec::SourceControl(_) => {
                return Err(CommandError::query_parse(
                    "source control clocks are not allowed in \"since\" terms",
                ));
            }
        };
        let file_time = |file_time_field| match since {
            Moment::Time(since) => Ok(Self::FileTime { field: file_time_field, since }),
            Moment::Clock(_) => Err(CommandError::query_parse(format!(
                "field \"{field}\" requires a timestamp value for comparison in \
                 \"since\" term"
            ))),
        };
        match field {
            "oclock" => Ok(Self::Seen { event: SeenEvent::Changed, since }),
            "cclock" => Ok(Self::Seen { event: SeenEvent::Created, since }),
            "mtime" => file_time(TimeField::Modified),
            "ctime" => file_time(TimeField::Changed),
            invalid => Err(CommandError::query_parse(format!(
                "invalid field name \"{invalid}\" for \"since\" term"
            ))),
        }
    }
}

fn expect_array<'a>(
    name: &str,
    term: Option<&'a [Value]>,
) -> Result<&'a [Value], CommandError> {
    term.ok_or_else(|| {
        CommandError::query_parse(format!("Expected array for '{name}' term"))
    })
}

fn wrong_count(name: &str) -> CommandError {
    CommandError::query_parse(format!("Invalid number of arguments for '{name}' term"))
}

fn string_or_list<'a>(
    name: &str,
    argument: &'a Value,
) -> Result<Vec<&'a [u8]>, CommandError> {
    argument.as_string_or_list().ok_or_else(|| {
        CommandError::query_parse(format!(
            "Argument 2 to '{name}' must be either a string or an array of string"
        ))
    })
}

impl Target {
    fn parse(term: &[Value], name: &str) -> Result<Self, CommandError> {
        let Some(scope) = term.get(2) else { return Ok(Self::Basename) };
        match scope.as_str() {
            Some("basename") => Ok(Self::Basename),
            Some("wholename") => Ok(Self::WholeName),
            Some(invalid) => Err(CommandError::query_parse(format!(
                "Invalid scope '{invalid}' for {name} expression"
            ))),
            None => Err(CommandError::query_parse(match name {
                "name" | "iname" => format!("Argument 3 to '{name}' must be a string"),
                _ => format!(
                    "Second parameter to \"{name}\" term must be an optional scope string"
                ),
            })),
        }
    }
}

impl IntComparison {
    fn parse(term: &[Value]) -> Result<Self, CommandError> {
        let [_, operator, operand] = term else {
            return Err(CommandError::query_parse(
                "integer comparator must have 3 elements",
            ));
        };
        let operator = operator.as_str().ok_or_else(|| {
            CommandError::query_parse("integer comparator op must be a string")
        })?;
        let operand = operand.as_int().ok_or_else(|| {
            CommandError::query_parse("integer comparator operand must be an integer")
        })?;
        let operator = match operator {
            "eq" => Operator::Eq,
            "ne" => Operator::Ne,
            "gt" => Operator::Gt,
            "ge" => Operator::Ge,
            "lt" => Operator::Lt,
            "le" => Operator::Le,
            unknown => {
                return Err(CommandError::query_parse(format!(
                    "integer comparator opname `{unknown}' is invalid"
                )));
            }
        };
        Ok(Self { operator, operand })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{
        super::{Automata, Horizon, Known, imp::Truth},
        *,
    };
    use crate::{caller::Caller, clock::Era, filename::FileName};
    use gander::{
        RelPath,
        view::{Forgotten, Tick},
    };
    use std::time::SystemTime;
    use watchgoose_types::{request::WatchId, units::Unsigned};

    fn parse_pcre(pattern: &str) -> Result<Expr, CommandError> {
        let term = ["pcre", pattern].into_iter().map(Value::text).collect();
        Expr::parse(&Value::Array(term), CaseSensitivity::Sensitive)
    }

    #[test]
    fn only_known_types_are_accepted() {
        let parse = |letter: &str| {
            let term = Value::Array(["type", letter].map(Value::text).to_vec());
            Expr::parse(&term, CaseSensitivity::Sensitive)
        };
        for letter in ["b", "c", "d", "D", "f", "l", "p", "s"] {
            parse(letter).expect("the type is known");
        }
        let error = parse("x").expect_err("there is no such type").to_string();
        assert!(error.ends_with("invalid type string 'x'"), "{error}");
    }

    #[test]
    fn every_advertised_term_is_known() {
        for name in TERMS {
            let parsed = Expr::parse(&Value::text(*name), CaseSensitivity::Sensitive);
            let error = parsed.err().map(|error| error.to_string()).unwrap_or_default();
            assert!(!error.contains("unknown expression term"), "{error}");
        }
    }

    #[test]
    fn a_term_has_its_own_case_and_depth() {
        let term = |name, text| {
            Value::Array([name, text].into_iter().map(Value::text).collect())
        };
        let depth = vec![Value::text("depth"), Value::text("eq"), Value::Int(1)];
        let deep = vec![Value::text("dirname"), Value::text("src"), Value::Array(depth)];
        let deep = Value::Array(deep);
        let era = Era::new(SystemTime::now(), WatchId(Unsigned(1)));
        let horizon = Horizon { era, now: Tick(1), forgotten: Forgotten::default() };
        let caller = Caller::internal();
        for (term, path, expected) in [
            (term("name", "A"), "a", Truth::No),
            (term("iname", "A"), "a", Truth::Yes),
            (term("pcre", "^A$"), "a", Truth::No),
            (term("ipcre", "^A$"), "a", Truth::Yes),
            (term("dirname", "SRC"), "src/a", Truth::No),
            (term("idirname", "SRC"), "src/a", Truth::Yes),
            (deep.clone(), "src/a", Truth::No),
            (deep, "src/b/a", Truth::Yes),
        ] {
            let expr = Expr::parse(&term, CaseSensitivity::Sensitive);
            let expr = expr.expect("the expression is valid");
            let path = RelPath::new(path.as_bytes()).expect("path is valid");
            let name = FileName::new((&path).into(), &RelPath::root());
            let name = name.expect("it is below");
            let state = Known::Kind(Some(FileKind::File));
            let mut automata = Automata::new(&caller);
            let matches = expr.evaluate(name, state, &horizon, &mut automata);
            assert_eq!(matches, Ok(expected), "{term:?} {path}");
        }
    }

    #[test]
    fn pcre_errors_are_about_the_pattern_that_the_client_sent() {
        let error = parse_pcre("ab(c").expect_err("the parenthesis isn't closed");
        assert_eq!(
            error.to_string(),
            "watchman::QueryParseError: failed to parse query: invalid pcre: code 114 \
             missing closing parenthesis at offset 4 in ab(c",
        );
        let long = vec!["a".repeat(100); 1000].join("|");
        // <llm-prose>
        // PCRE2 may accept this pattern depending on how it was built, as it does on
        // illumos.
        // </llm-prose>
        if let Err(error) = parse_pcre(&long) {
            let error = error.to_string();
            let reason = error.strip_suffix(&format!(" in {long}"));
            let reason = reason.expect("the error ends with the pattern");
            assert!(reason.contains("is too large at offset "), "{reason}");
        }
    }
}
