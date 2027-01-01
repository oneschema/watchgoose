// SPDX-License-Identifier: MPL-2.0

use super::{
    generators::{NameGenerator, PathGenerator, parse_paths},
    legacy_args::LegacyArgs,
};
use crate::{
    clock::{ClockSpec, InvalidClock},
    error::CommandError,
    expr::{Expr, Horizon},
    fields::{FieldList, LEGACY_FIELDS},
    filename::{ClientPath, FileName},
    held::HeldChanges,
    names::RequestId,
    value::{Object, Value},
};
use gander::{
    PathRef, RelPath,
    view::{Doubts, Tick},
};
use std::time::Duration;
use watchgoose_scm::Differences;
use watchgoose_sys::CaseSensitivity;

pub const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct Query {
    pub since: Option<ClockSpec>,
    pub freshness: Freshness,
    pub settle: Option<Settle>,
    pub fields: FieldList,
    pub empty_on_fresh_instance: bool,
    pub request_id: Option<RequestId>,
    expr: Expr,
    paths: Option<Vec<PathGenerator>>,
    names: Option<NameGenerator>,
    relative_root: RelPath,
    omit_changed_files: bool,
    // <llm-prose>
    /// When a subscription drops changes, its client can still list a file that was
    /// already gone at the client's clock.
    // </llm-prose>
    pub drops_changes: bool,
}

impl Query {
    pub fn parse(spec: &Object, default: CaseSensitivity) -> Result<Self, CommandError> {
        check_bench(spec)?;
        let is_sensitive =
            flag(spec, "case_sensitive", default == CaseSensitivity::Sensitive)?;
        let case = if is_sensitive {
            CaseSensitivity::Sensitive
        } else {
            CaseSensitivity::Insensitive
        };
        for ignored in [
            "always_include_directories",
            "dedup_results",
            "fail_if_no_saved_state",
            "scope_fresh_instance_threshold",
        ] {
            flag(spec, ignored, false)?;
        }
        let settle = Settle::parse(spec)?;
        let sync_timeout =
            milliseconds(spec, "sync_timeout")?.unwrap_or(DEFAULT_SYNC_TIMEOUT);
        milliseconds(spec, "lock_timeout")?;
        let since = parse_since(spec)?;
        let request_id = match spec.get("request_id").map(Value::as_str) {
            None | Some(Some("")) => None,
            Some(Some(id)) => Some(RequestId::new(id)),
            Some(None) => {
                return Err(CommandError::query_parse("'request_id' must be a string"));
            }
        };
        let names = NameGenerator::parse(spec, case)?;
        Ok(Self {
            since,
            freshness: Freshness::from_timeout(sync_timeout),
            settle,
            fields: FieldList::parse(spec.get("fields"))?,
            empty_on_fresh_instance: flag(spec, "empty_on_fresh_instance", false)?,
            request_id,
            expr: spec
                .get("expression")
                .map_or(Ok(Expr::True), |expr| Expr::parse(expr, case))?,
            paths: parse_paths(spec)?,
            names,
            relative_root: parse_relative_root(spec)?,
            omit_changed_files: flag(spec, "omit_changed_files", false)?,
            drops_changes: false,
        })
    }

    pub fn from_patterns(
        args: &[Value],
        case: CaseSensitivity,
    ) -> Result<Self, CommandError> {
        let mut spec = Object::new();
        if let Some(expression) = LegacyArgs::parse(args).expression {
            spec.insert("expression".to_owned(), expression);
        }
        let mut query = Self::parse(&spec, case)?;
        query.fields = FieldList::from_names(&LEGACY_FIELDS)?;
        Ok(query)
    }

    // <llm-prose>
    /// Watchman ignores generators in subscriptions. Because an answer lists matching
    /// files from a generator even if they haven't changed, every message would list them
    /// all again.
    // </llm-prose>
    pub fn without_generators(self) -> Self {
        Self { paths: None, names: None, ..self }
    }

    // <llm-prose>
    /// A client that passed a timestamp may already know about a file created after the
    /// start of that second.
    // </llm-prose>
    pub fn starts_from_a_time(&self) -> bool {
        match &self.since {
            Some(ClockSpec::Timestamp(_)) => true,
            Some(
                ClockSpec::Clock(_) | ClockSpec::Cursor(_) | ClockSpec::SourceControl(_),
            )
            | None => false,
        }
    }

    pub fn relative_root(&self) -> &RelPath {
        &self.relative_root
    }

    // <llm-prose>
    /// Checks whether a clock in the expression (see `Expr::clocks`) may have become too
    /// old to use since `since`.
    ///
    /// We don't record when each clock became too old, so this can return true even when
    /// none did. The client then gets an unnecessary complete list.
    // </llm-prose>
    pub fn has_lost_a_clock_since(&self, since: Tick, horizon: &Horizon) -> bool {
        since < horizon.forgotten.noticed_at
            && self.has_lost_a_clock_after(Tick(0), horizon)
    }

    // <llm-prose>
    /// A subscription or trigger needs a complete list if watchgoose has forgotten a
    /// deletion newer than `oldest`, or if a clock in the expression became too old to
    /// use since the last search (when watchgoose had forgotten deletions up to
    /// `forgotten`).
    ///
    /// The second check can't use `oldest` because a subscription that drops changes
    /// advances `oldest` without searching.
    // </llm-prose>
    pub fn needs_complete_list(
        &self,
        oldest: Option<Tick>,
        forgotten: Tick,
        horizon: &Horizon,
    ) -> bool {
        oldest.is_some_and(|oldest| oldest < horizon.forgotten.through.tick)
            || self.has_lost_a_clock_after(forgotten, horizon)
    }

    fn has_lost_a_clock_after(&self, forgotten_then: Tick, horizon: &Horizon) -> bool {
        let lost = forgotten_then..horizon.forgotten.through.tick;
        let mut clocks = self.expr.clocks().into_iter();
        clocks.any(|clock| clock.era == horizon.era && lost.contains(&clock.tick))
    }

    pub fn expr(&self) -> &Expr {
        &self.expr
    }

    // <llm-prose>
    /// Searches use this to reserve room for all files. Note that it ignores generators,
    /// so callers must check for them separately.
    // </llm-prose>
    pub fn matches_everything(&self) -> bool {
        self.expr.is_true() && self.relative_root.is_root()
    }

    pub fn omits_changed_files(&self) -> bool {
        self.omit_changed_files
    }

    pub fn path_generators(&self) -> &[PathGenerator] {
        self.paths.as_deref().unwrap_or_default()
    }

    pub fn name_generator(&self) -> Option<&NameGenerator> {
        self.names.as_ref()
    }

    pub fn has_generator(&self) -> bool {
        self.paths.is_some() || self.names.is_some()
    }

    pub fn name_of<'a>(&self, path: PathRef<'a>) -> Option<FileName<'a>> {
        FileName::new(path, &self.relative_root)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    // <llm-prose>
    /// Changes up to this tick have been passed on or intentionally dropped, except any
    /// that a subscription still holds in `HeldChanges`.
    // </llm-prose>
    pub since: Tick,
    // <llm-prose>
    /// Watchgoose had forgotten deletions up to this tick at the last search. See
    /// `Query::needs_complete_list`.
    // </llm-prose>
    pub forgotten: Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settle {
    pub period: Duration,
    pub timeout: Duration,
}

impl Settle {
    fn parse(spec: &Object) -> Result<Option<Self>, CommandError> {
        let period = milliseconds(spec, "settle_period")?;
        let timeout = milliseconds(spec, "settle_timeout")?;
        match (period, timeout) {
            (Some(period), Some(timeout)) => Ok(Some(Self { period, timeout })),
            (Some(_), None) => Err(CommandError::query_parse(
                "settle_period specified without settle_timeout",
            )),
            (None, Some(_)) => Err(CommandError::query_parse(
                "settle_timeout specified without settle_period",
            )),
            (None, None) => Ok(None),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    AllowStale,
    Within(Duration),
}

impl Freshness {
    pub fn from_timeout(timeout: Duration) -> Self {
        if timeout.is_zero() { Self::AllowStale } else { Self::Within(timeout) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    Client,
    Trigger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Baseline<'a> {
    Fresh,
    Since(Tick),
    Commit(&'a Differences),
    Unsent { held: &'a HeldChanges, since: Option<Tick>, doubts: Doubts },
}

impl Baseline<'_> {
    pub fn oldest(&self) -> Option<Tick> {
        match self {
            Self::Fresh | Self::Commit(_) => None,
            Self::Since(tick) => Some(*tick),
            Self::Unsent { held, since, .. } => {
                held.oldest().into_iter().chain(*since).min()
            }
        }
    }

    pub fn doubts(&self, audience: Audience) -> Doubts {
        match (self, audience) {
            (Self::Unsent { doubts, .. }, _) => *doubts,
            (Self::Fresh | Self::Since(_) | Self::Commit(_), Audience::Trigger) => {
                Doubts::LeaveOut
            }
            (Self::Fresh | Self::Since(_) | Self::Commit(_), Audience::Client) => {
                Doubts::Include
            }
        }
    }
}

pub(super) fn flag(
    spec: &Object,
    name: &str,
    default: bool,
) -> Result<bool, CommandError> {
    spec.get(name).map_or(Ok(default), |value| {
        value
            .as_bool()
            .ok_or_else(|| CommandError::query_parse(format!("{name} must be a boolean")))
    })
}

fn milliseconds(spec: &Object, name: &str) -> Result<Option<Duration>, CommandError> {
    let Some(value) = spec.get(name) else { return Ok(None) };
    value.as_unsigned().map(|value| Some(Duration::from_millis(value))).ok_or_else(|| {
        CommandError::query_parse(format!("{name} must be an integer value >= 0"))
    })
}

// <llm-prose>
/// Watchman uses `bench` to repeat a query for timing. Watchgoose runs it only once,
/// though we still reject out-of-range integers.
// </llm-prose>
fn check_bench(spec: &Object) -> Result<(), CommandError> {
    match spec.get("bench").and_then(Value::as_int) {
        Some(count) if u32::try_from(count).is_err() => {
            Err(CommandError::query_parse(format!(
                "bench must be a boolean or an integer value between 0 and {}",
                u32::MAX
            )))
        }
        Some(_) | None => Ok(()),
    }
}

fn parse_since(spec: &Object) -> Result<Option<ClockSpec>, CommandError> {
    let since = spec.get("since").filter(|since| **since != Value::Null);
    since.map(ClockSpec::parse).transpose().map_err(|error| match error {
        InvalidClock::Malformed => CommandError::query_parse("invalid value for 'since'"),
        InvalidClock::Name(_) | InvalidClock::Revision(_) | InvalidClock::SavedState => {
            CommandError::query_parse(error.to_string())
        }
    })
}

fn parse_relative_root(spec: &Object) -> Result<RelPath, CommandError> {
    let Some(path) = spec.get("relative_root") else { return Ok(RelPath::root()) };
    let path = path
        .as_string()
        .ok_or_else(|| CommandError::query_parse("'relative_root' must be a string"))?;
    parse_rel_path("relative_root", &ClientPath::with_forward_slashes(path))
}

pub(super) fn parse_rel_path(
    what: &str,
    path: &ClientPath<'_>,
) -> Result<RelPath, CommandError> {
    path.normalize().map_err(|error| {
        CommandError::query_parse(format!(
            "'{what}' has an invalid path `{path}`: {error}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_that_do_nothing_are_still_checked() {
        let parse = |name: &str, value: &Value| {
            let spec = [(name.to_owned(), value.clone())].into_iter().collect();
            Query::parse(&spec, CaseSensitivity::Sensitive)
        };
        let yes = Value::Bool(true);
        let word = Value::text("yes");
        let above_u32 = Value::Int(1 << 32);
        for (name, accepted, refused) in [
            ("bench", vec![&yes, &Value::Int(3)], vec![&Value::Int(-1), &above_u32]),
            ("lock_timeout", vec![&Value::Int(0)], vec![&Value::Int(-1), &word]),
            ("fail_if_no_saved_state", vec![&yes], vec![&word]),
            ("always_include_directories", vec![&yes], vec![&word]),
        ] {
            for value in accepted {
                assert!(parse(name, value).is_ok(), "{name}: {value:?}");
            }
            for value in refused {
                let error = parse(name, value).expect_err("the value is wrong");
                let expected = format!("failed to parse query: {name} must be ");
                assert!(error.to_string().contains(&expected), "{error}");
            }
        }
    }
}
