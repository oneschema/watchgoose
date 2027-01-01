// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    clock::{Clock, Era},
    error::CommandError,
    fields::TimeField,
    file::Found,
    filename::{DirName, FileName, NameSet, SuffixSet},
    pcre::PcrePattern,
    wildmatch::{Automaton, Pattern, SearchLimits},
};
use gander::{
    FileKind, Stat,
    view::{Forgotten, Stamp, Tick, UnixTime},
};
use watchgoose_sys::CaseSensitivity;

#[derive(Clone, Debug)]
pub enum Expr {
    AllOf(Vec<Expr>),
    AnyOf(Vec<Expr>),
    Not(Box<Expr>),
    True,
    False,
    Name { names: NameSet, target: Target },
    Match { pattern: Pattern, target: Target, id: PatternId },
    Pcre { pattern: Box<PcrePattern>, target: Target },
    Suffix(SuffixSet),
    DirName { dir: DirName, depth: IntComparison, case: CaseSensitivity },
    Type(FileKind),
    Size(IntComparison),
    Empty,
    Exists,
    Seen { event: SeenEvent, since: Moment },
    FileTime { field: TimeField, since: UnixTime },
}

impl Expr {
    pub fn mentions_exists(&self) -> bool {
        match self {
            Self::AllOf(terms) | Self::AnyOf(terms) => {
                terms.iter().any(Self::mentions_exists)
            }
            Self::Not(term) => term.mentions_exists(),
            Self::Exists => true,
            Self::True
            | Self::False
            | Self::Name { .. }
            | Self::Match { .. }
            | Self::Pcre { .. }
            | Self::Suffix(_)
            | Self::DirName { .. }
            | Self::Type(_)
            | Self::Size(_)
            | Self::Empty
            | Self::Seen { .. }
            | Self::FileTime { .. } => false,
        }
    }

    pub fn is_true(&self) -> bool {
        match self {
            Self::True => true,
            Self::AllOf(_)
            | Self::AnyOf(_)
            | Self::Not(_)
            | Self::False
            | Self::Name { .. }
            | Self::Match { .. }
            | Self::Pcre { .. }
            | Self::Suffix(_)
            | Self::DirName { .. }
            | Self::Type(_)
            | Self::Size(_)
            | Self::Empty
            | Self::Exists
            | Self::Seen { .. }
            | Self::FileTime { .. } => false,
        }
    }

    // <llm-prose>
    /// `Query` needs these clocks because if watchgoose has forgotten a deletion that
    /// happened after one, that `since` term matches every existing file, so the client
    /// needs a complete list.
    // </llm-prose>
    pub fn clocks(&self) -> Vec<Clock> {
        match self {
            Self::AllOf(terms) | Self::AnyOf(terms) => {
                terms.iter().flat_map(Self::clocks).collect()
            }
            Self::Not(term) => term.clocks(),
            Self::Seen { since: Moment::Clock(clock), .. } => vec![*clock],
            Self::Seen { since: Moment::Time(_), .. }
            | Self::True
            | Self::False
            | Self::Exists
            | Self::Name { .. }
            | Self::Match { .. }
            | Self::Pcre { .. }
            | Self::Suffix(_)
            | Self::DirName { .. }
            | Self::Type(_)
            | Self::Size(_)
            | Self::Empty
            | Self::FileTime { .. } => Vec::new(),
        }
    }

    pub fn evaluate(
        &self,
        name: FileName<'_>,
        state: Known<'_>,
        horizon: &Horizon,
        automata: &mut Automata<'_>,
    ) -> Result<Truth, CommandError> {
        Ok(match self {
            Self::AllOf(terms) => {
                let mut all = Truth::Yes;
                for term in terms {
                    all = all.min(term.evaluate(name, state, horizon, automata)?);
                    if all == Truth::No {
                        break;
                    }
                }
                all
            }
            Self::AnyOf(terms) => {
                let mut any = Truth::No;
                for term in terms {
                    any = any.max(term.evaluate(name, state, horizon, automata)?);
                    if any == Truth::Yes {
                        break;
                    }
                }
                any
            }
            Self::Not(term) => match term.evaluate(name, state, horizon, automata)? {
                Truth::No => Truth::Yes,
                Truth::Unknown => Truth::Unknown,
                Truth::Yes => Truth::No,
            },
            Self::True => Truth::Yes,
            Self::False => Truth::No,
            Self::Name { names, target } => Truth::from(names.contains(target.of(name))),
            Self::Match { pattern, target, id } => {
                Truth::from(automata.matches(*id, pattern, target.of(name))?)
            }
            Self::Pcre { pattern, target } => {
                let matches = pattern.is_match(target.of(name)).map_err(|error| {
                    CommandError::query_exec(format!(
                        "matching `{name}` against the pcre pattern `{}` failed: {error}. \
                         Change the pattern so that it backtracks less",
                        pattern.text(),
                    ))
                })?;
                Truth::from(matches)
            }
            Self::Suffix(suffixes) => Truth::from(suffixes.matches(name)),
            Self::DirName { dir, depth, case } => {
                Truth::from(name.depth_below(dir, *case).is_some_and(|below| {
                    depth.includes(i64::try_from(below).unwrap_or(i64::MAX))
                }))
            }
            Self::Type(wanted) => {
                state.kind().map_or(Truth::Unknown, |kind| Truth::from(kind == *wanted))
            }
            Self::Size(comparison) => state.about_existing(|stat| {
                comparison.includes(i64::try_from(stat.size).unwrap_or(i64::MAX))
            }),
            Self::Empty => state.about_existing(|stat| match stat.kind {
                FileKind::File | FileKind::Dir => stat.size == 0,
                FileKind::Symlink
                | FileKind::Fifo
                | FileKind::Socket
                | FileKind::CharDevice
                | FileKind::BlockDevice
                | FileKind::Door
                | FileKind::Unknown => false,
            }),
            Self::Exists => match state {
                Known::State(file) => Truth::from(file.exists()),
                Known::Kind(_) => Truth::Unknown,
            },
            Self::Seen { event, since } => match state {
                Known::State(file) => {
                    let seen = match event {
                        SeenEvent::Changed => file.changed(),
                        SeenEvent::Created => file.created(),
                    };
                    let truth = since.is_before(seen, file, horizon);
                    let may_be_later = *event == SeenEvent::Changed && file.has_doubt();
                    if truth == Truth::No && may_be_later {
                        Truth::Unknown
                    } else {
                        truth
                    }
                }
                Known::Kind(_) => Truth::Unknown,
            },
            Self::FileTime { field, since } => match state {
                Known::State(file) => file.stat().map_or(Truth::Unknown, |stat| {
                    Truth::from(field.of(&stat).secs >= since.0)
                }),
                Known::Kind(_) => Truth::Unknown,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternId(pub(super) usize);

// <llm-prose>
/// Holds the automata for `match` terms for one search rather than on `Expr`, because
/// matching mutates them and a subscription would otherwise keep them in memory.
// </llm-prose>
#[derive(Debug)]
pub struct Automata<'a> {
    by_id: Vec<Option<Box<Automaton>>>,
    pub limits: SearchLimits<'a>,
}

impl<'a> Automata<'a> {
    pub fn new(caller: &'a Caller) -> Self {
        Self { by_id: Vec::new(), limits: SearchLimits::new(caller) }
    }

    fn matches(
        &mut self,
        id: PatternId,
        pattern: &Pattern,
        text: &[u8],
    ) -> Result<bool, CommandError> {
        if self.by_id.len() <= id.0 {
            self.by_id.resize_with(id.0 + 1, || None);
        }
        pattern.matches(text, &mut self.by_id[id.0], &self.limits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Basename,
    WholeName,
}

impl Target {
    fn of(self, name: FileName<'_>) -> &[u8] {
        match self {
            Self::Basename => name.basename(),
            Self::WholeName => name.as_bytes(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeenEvent {
    Changed,
    Created,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    Clock(Clock),
    Time(UnixTime),
}

impl Moment {
    // <llm-prose>
    /// Client timestamps have only whole seconds, so `>=` includes changes seen during
    /// that second.
    // </llm-prose>
    fn is_before(self, seen: Stamp, file: Found<'_>, horizon: &Horizon) -> Truth {
        Truth::from(match self {
            Self::Time(time) => seen.found_by >= time,
            // <llm-prose>
            // We use `remembers` so a clock with an unreached tick matches nothing.
            // Treating it as unusable would match every existing file now, and those
            // files would later stop matching without having changed.
            // </llm-prose>
            Self::Clock(clock) if horizon.remembers(clock) => seen.tick > clock.tick,
            Self::Clock(_) => file.exists(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntComparison {
    pub(super) operator: Operator,
    pub(super) operand: i64,
}

impl IntComparison {
    fn includes(self, value: i64) -> bool {
        match self.operator {
            Operator::Eq => value == self.operand,
            Operator::Ne => value != self.operand,
            Operator::Gt => value > self.operand,
            Operator::Ge => value >= self.operand,
            Operator::Lt => value < self.operand,
            Operator::Le => value <= self.operand,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operator {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

// <llm-prose>
/// Whether a file matches an expression or term.
///
/// `Unknown` means watchgoose lacks the information to decide, such as a file's old size,
/// and a search counts it as a possible match. `AllOf` takes `min` and `AnyOf` takes
/// `max`, so the variants must stay in this order.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Truth {
    No,
    Unknown,
    Yes,
}

impl Truth {
    pub fn is_possible(self) -> bool {
        self != Self::No
    }
}

impl From<bool> for Truth {
    fn from(value: bool) -> Self {
        if value { Self::Yes } else { Self::No }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Known<'a> {
    State(Found<'a>),
    Kind(Option<FileKind>),
}

impl Known<'_> {
    fn kind(self) -> Option<FileKind> {
        match self {
            Self::State(file) => file.kind(),
            Self::Kind(kind) => kind,
        }
    }

    // <llm-prose>
    /// Deleted files match neither `size` nor `empty` in Watchman, even though
    /// `Found::stat` still returns their last metadata.
    // </llm-prose>
    fn about_existing<F: FnOnce(&Stat) -> bool>(self, predicate: F) -> Truth {
        match self {
            Self::State(file) if file.exists() => {
                file.stat().map_or(Truth::Unknown, |stat| Truth::from(predicate(&stat)))
            }
            Self::State(_) => Truth::No,
            Self::Kind(_) => Truth::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Horizon {
    pub era: Era,
    pub now: Tick,
    pub forgotten: Forgotten,
}

impl Horizon {
    pub fn resolve(&self, clock: Clock) -> Option<Tick> {
        let is_known = self.remembers(clock) && clock.tick <= self.now;
        is_known.then_some(clock.tick)
    }

    fn remembers(&self, clock: Clock) -> bool {
        clock.era == self.era && clock.tick >= self.forgotten.through.tick
    }

    // <llm-prose>
    /// Reports whether every change since `time` can still be listed.
    ///
    /// This returns `false` for the newest forgotten deletion's second because `UnixTime`
    /// has only whole seconds.
    // </llm-prose>
    pub fn covers(&self, time: UnixTime) -> bool {
        let Stamp { tick, found_by } = self.forgotten.through;
        tick == Tick(0) || time > found_by
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{file::testing::empty_version, value::Value};
    use gander::RelPath;
    use std::time::SystemTime;
    use watchgoose_types::{request::WatchId, units::Unsigned};

    #[test]
    fn a_directory_can_be_empty() {
        let era = Era::new(SystemTime::now(), WatchId(Unsigned(1)));
        let horizon = Horizon { era, now: Tick(1), forgotten: Forgotten::default() };
        let caller = Caller::internal();
        let path = RelPath::new(b"path").expect("path is valid");
        let name = FileName::new((&path).into(), &RelPath::root()).expect("it is below");
        for (kind, expected) in [
            (FileKind::Dir, Truth::Yes),
            (FileKind::File, Truth::Yes),
            (FileKind::Fifo, Truth::No),
        ] {
            let version = empty_version(kind);
            let state = Known::State(Found::Copied(&version));
            let mut automata = Automata::new(&caller);
            let is_empty = Expr::Empty.evaluate(name, state, &horizon, &mut automata);
            assert_eq!(is_empty, Ok(expected), "{kind:?}");
        }
    }

    #[test]
    fn each_match_term_has_its_own_pattern() {
        let match_term = |pattern: &str| {
            Value::Array(vec![Value::text("match"), Value::text(pattern)])
        };
        let not = Value::Array(vec![Value::text("not"), match_term("?*x*")]);
        let list = vec![Value::text("allof"), match_term("?*b*"), not, match_term("*?d")];
        let expr = Expr::parse(&Value::Array(list), CaseSensitivity::Sensitive);
        let expr = expr.expect("the expression is valid");
        let era = Era::new(SystemTime::now(), WatchId(Unsigned(1)));
        let horizon = Horizon { era, now: Tick(1), forgotten: Forgotten::default() };
        let caller = Caller::internal();
        let mut automata = Automata::new(&caller);
        for (path, expected) in [
            ("abcd", Truth::Yes),
            ("axcd", Truth::No),
            ("abxd", Truth::No),
            ("abcx", Truth::No),
            ("abcd", Truth::Yes),
        ] {
            let path = RelPath::new(path.as_bytes()).expect("path is valid");
            let name = FileName::new((&path).into(), &RelPath::root());
            let name = name.expect("it is below");
            let state = Known::Kind(Some(FileKind::File));
            let matches = expr.evaluate(name, state, &horizon, &mut automata);
            assert_eq!(matches, Ok(expected), "{path}");
        }
    }

    #[test]
    fn a_time_can_match_an_earlier_change() {
        let era = Era::new(SystemTime::now(), WatchId(Unsigned(1)));
        let horizon = Horizon { era, now: Tick(2), forgotten: Forgotten::default() };
        let caller = Caller::internal();
        let path = RelPath::new(b"path").expect("path is valid");
        let name = FileName::new((&path).into(), &RelPath::root()).expect("it is below");
        let mut version = empty_version(FileKind::File);
        version.changed = Stamp { tick: Tick(2), found_by: UnixTime(200) };
        let now = Known::State(Found::Copied(&version));
        let earlier = Known::Kind(Some(FileKind::File));
        for (secs, state, expected) in [
            (150, now, Truth::Yes),
            (200, now, Truth::Yes),
            (201, now, Truth::No),
            (150, earlier, Truth::Unknown),
        ] {
            let term = Value::Array(vec![Value::text("since"), Value::Int(secs)]);
            let not = Value::Array(vec![Value::text("not"), term.clone()]);
            let opposite = match expected {
                Truth::Yes => Truth::No,
                Truth::Unknown => Truth::Unknown,
                Truth::No => Truth::Yes,
            };
            for (term, expected) in [(term, expected), (not, opposite)] {
                let expr = Expr::parse(&term, CaseSensitivity::Sensitive);
                let expr = expr.expect("the expression is valid");
                let mut automata = Automata::new(&caller);
                let matches = expr.evaluate(name, state, &horizon, &mut automata);
                assert_eq!(matches, Ok(expected), "{term:?} {state:?}");
            }
        }
    }

    #[test]
    fn forgotten_changes_make_a_clock_useless() {
        let era_of = |watch| Era::new(SystemTime::now(), WatchId(Unsigned(watch)));
        let era = era_of(1);
        let through = Stamp { tick: Tick(5), found_by: UnixTime(100) };
        let forgotten = Forgotten { through, noticed_at: Tick(9) };
        let horizon = Horizon { era, now: Tick(9), forgotten };
        let resolve = |tick: u64| horizon.resolve(Clock { era, tick: Tick(tick) });
        assert_eq!(resolve(4), None);
        assert_eq!(resolve(5), Some(Tick(5)));
        assert_eq!(resolve(9), Some(Tick(9)));
        assert_eq!(resolve(10), None);
        assert_eq!(horizon.resolve(Clock { era: era_of(2), tick: Tick(9) }), None);

        assert!(!horizon.covers(UnixTime(99)));
        assert!(!horizon.covers(UnixTime(100)));
        assert!(horizon.covers(UnixTime(101)));
    }
}
