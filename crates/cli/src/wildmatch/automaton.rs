// SPDX-License-Identifier: MPL-2.0

use super::{
    Pattern,
    pattern::{ClassItem, Token},
};
use crate::{caller::Caller, error::CommandError};
use regex_automata::{
    Anchored, Input, MatchKind,
    hybrid::dfa::{Cache, DFA},
    nfa::thompson::{Builder, NFA, Transition},
    util::primitives::StateID,
};
use std::{cell::Cell, rc::Rc};
use watchgoose_sys::CaseSensitivity;

// <llm-prose>
/// When a pattern's DFA cache reaches this limit, `regex_automata` clears it and keeps
/// matching, so a hostile pattern gets slow but always gets an answer. A long pattern can
/// use up to about 200 bytes per byte of the pattern, because the cache must hold at
/// least a few states.
// </llm-prose>
const MAX_CACHE_LEN: usize = 1024 * 1024;

const FEW_STATES: &str = "the longest pattern has few enough states";

// <llm-prose>
/// Caps total automaton memory across a search, because a client can send many patterns
/// and an automaton can use hundreds of times as much memory as its pattern.
// </llm-prose>
#[derive(Debug)]
pub struct SearchLimits<'a> {
    caller: &'a Caller,
    memory: Rc<Cell<usize>>,
    unchecked_len: Cell<usize>,
}

impl<'a> SearchLimits<'a> {
    const MAX_MEMORY: usize = 64 * 1024 * 1024;
    // <llm-prose>
    /// A hostile pattern can take 0.1 ms per byte.
    // </llm-prose>
    const MAX_UNCHECKED_LEN: usize = 4096;

    pub fn new(caller: &'a Caller) -> Self {
        Self { caller, memory: Rc::default(), unchecked_len: Cell::new(0) }
    }

    pub(super) fn matches(
        &self,
        pattern: &Pattern,
        text: &[u8],
        automaton: &mut Option<Box<Automaton>>,
    ) -> Result<bool, CommandError> {
        let unchecked_len = self.unchecked_len.get() + text.len();
        self.unchecked_len.set(unchecked_len);
        if automaton.is_none() || unchecked_len > Self::MAX_UNCHECKED_LEN {
            self.caller.check()?;
            self.unchecked_len.set(0);
        }
        let used = automaton.get_or_insert_with(|| {
            Box::new(Automaton::new(pattern, self.memory.clone()))
        });
        let is_match = used.matches(text);
        if self.memory.get() > Self::MAX_MEMORY {
            *automaton = None;
        }
        Ok(is_match)
    }
}

#[derive(Debug)]
pub struct Automaton {
    dfa: DFA,
    cache: Cache,
    memory: usize,
    total_memory: Rc<Cell<usize>>,
}

impl Automaton {
    fn new(pattern: &Pattern, total_memory: Rc<Cell<usize>>) -> Self {
        let nfa = Compiler::compile(pattern);
        let config = DFA::config()
            // <llm-prose>
            // By default, `regex_automata` stops at its first preferred match instead of
            // checking whether any match reaches the end of the text.
            // </llm-prose>
            .match_kind(MatchKind::All)
            .cache_capacity(MAX_CACHE_LEN)
            .skip_cache_capacity_check(true);
        let dfa = DFA::builder().configure(config).build_from_nfa(nfa);
        let dfa = dfa.expect("the cache can be as large as it needs to be");
        let cache = dfa.create_cache();
        Self { dfa, cache, memory: 0, total_memory }
    }

    fn matches(&mut self, text: &[u8]) -> bool {
        let input = Input::new(text).anchored(Anchored::Yes);
        let longest = self.dfa.try_search_fwd(&mut self.cache, &input);
        let longest = longest.expect("a DFA without limits never gives up");
        let memory = self.memory_usage();
        self.total_memory.set(self.total_memory.get() - self.memory + memory);
        self.memory = memory;
        longest.is_some_and(|end| end.offset() == text.len())
    }

    fn memory_usage(&self) -> usize {
        let mut cache = self.cache.memory_usage();
        if self.cache.clear_count() > 0 {
            // <llm-prose>
            // Clearing a full cache doesn't free its memory, while `Cache::memory_usage`
            // only counts what has been filled again.
            // </llm-prose>
            cache = cache.max(MAX_CACHE_LEN);
        }
        size_of::<Self>() + self.dfa.get_nfa().memory_usage() + cache
    }
}

impl Drop for Automaton {
    fn drop(&mut self) {
        self.total_memory.set(self.total_memory.get() - self.memory);
    }
}

// <llm-prose>
/// The ranges are inclusive, sorted, and non-overlapping.
// </llm-prose>
#[derive(Clone)]
struct ByteSet(Vec<(u8, u8)>);

impl ByteSet {
    fn all() -> Self {
        Self(vec![(0, u8::MAX)])
    }

    fn of_literal(byte: u8, case: CaseSensitivity) -> Self {
        let upper = byte.to_ascii_uppercase();
        let lower = byte.to_ascii_lowercase();
        match case {
            CaseSensitivity::Insensitive if upper != lower => {
                Self(vec![(upper, upper), (lower, lower)])
            }
            CaseSensitivity::Insensitive | CaseSensitivity::Sensitive => {
                Self(vec![(byte, byte)])
            }
        }
    }

    fn of_class(items: &[ClassItem], negated: bool, case: CaseSensitivity) -> Self {
        let mut members = [false; 256];
        for item in items {
            match *item {
                ClassItem::Byte(byte) => members[usize::from(byte)] = true,
                ClassItem::Range(first, last) => {
                    (first..=last).for_each(|byte| members[usize::from(byte)] = true);
                }
                ClassItem::Named(class) => {
                    let bytes = (0..=u8::MAX).filter(|byte| class.contains(*byte));
                    bytes.for_each(|byte| members[usize::from(byte)] = true);
                }
            }
        }
        let is_member = |byte: u8| {
            let is_member = |byte: u8| members[usize::from(byte)];
            match case {
                CaseSensitivity::Sensitive => is_member(byte),
                CaseSensitivity::Insensitive => {
                    is_member(byte.to_ascii_lowercase())
                        || is_member(byte.to_ascii_uppercase())
                }
            }
        };
        let mut ranges: Vec<(u8, u8)> = Vec::new();
        for byte in (0..=u8::MAX).filter(|byte| is_member(*byte) != negated) {
            match ranges.last_mut() {
                Some((_, last)) if *last + 1 == byte => *last = byte,
                Some(_) | None => ranges.push((byte, byte)),
            }
        }
        Self(ranges)
    }

    fn contains(&self, byte: u8) -> bool {
        self.0.iter().any(|(first, last)| (*first..=*last).contains(&byte))
    }

    fn without(&self, byte: u8) -> Self {
        let mut ranges = Vec::with_capacity(self.0.len() + 1);
        for &(first, last) in &self.0 {
            if (first..=last).contains(&byte) {
                ranges.extend((first < byte).then(|| (first, byte - 1)));
                ranges.extend((byte < last).then(|| (byte + 1, last)));
            } else {
                ranges.push((first, last));
            }
        }
        Self(ranges)
    }
}

// <llm-prose>
/// Dotfile rules depend on whether the next byte is `.`, which an automaton can't look
/// ahead to see. We enter both `hidden` (for `.`) and `other` (for any other byte), and
/// the wrong branch fails when it reads that byte.
// </llm-prose>
#[derive(Clone, Copy)]
struct Entry {
    hidden: StateID,
    other: StateID,
}

// <llm-prose>
/// - `freely`: stars can match.
/// - `needing_dot`: stars can't match anything until an ordinary character has matched
///   (see "Dotfiles" in `wildmatch/mod.rs`).
// </llm-prose>
#[derive(Clone, Copy)]
struct Entries {
    freely: Entry,
    needing_dot: Entry,
}

impl Entries {
    // <llm-prose>
    /// At the start of the text, or after a star or `**/` that matches nothing, Watchman
    /// restricts stars only if the next byte is a dot.
    // </llm-prose>
    fn after_nothing(self) -> Entry {
        Entry { hidden: self.needing_dot.hidden, other: self.freely.other }
    }
}

struct Compiler<'p> {
    pattern: &'p Pattern,
    builder: Builder,
    fail: StateID,
}

impl Compiler<'_> {
    fn compile(pattern: &Pattern) -> NFA {
        let mut builder = Builder::new();
        builder.start_pattern().expect(FEW_STATES);
        let fail = builder.add_fail().expect(FEW_STATES);
        let end = Entry { hidden: fail, other: builder.add_match().expect(FEW_STATES) };
        let mut compiler = Compiler { pattern, builder, fail };
        let mut after = Entries { freely: end, needing_dot: end };
        let mut after_next = after;
        for index in (0..pattern.tokens.len()).rev() {
            let entries = compiler.token(index, after, after_next);
            after_next = after;
            after = entries;
        }
        let start = compiler.either(after.after_nothing());
        let mut builder = compiler.builder;
        builder.finish_pattern(start).expect(FEW_STATES);
        builder.build(start, start).expect(FEW_STATES)
    }

    fn token(&mut self, index: usize, after: Entries, after_next: Entries) -> Entries {
        let pattern = self.pattern;
        let case = pattern.options.case;
        let without_separator = |bytes: ByteSet| {
            if pattern.is_basename() { bytes } else { bytes.without(b'/') }
        };
        let after_slash = if pattern.tokens.get(index + 1) == Some(&Token::Literal(b'.'))
        {
            after.freely
        } else {
            Entry { hidden: self.fail, ..after.freely }
        };
        match pattern.tokens[index] {
            Token::Literal(byte) => {
                // <llm-prose>
                // A literal is an ordinary character, so it lifts the star restriction
                // even before a dot: `a?*` matches `a.b`.
                // </llm-prose>
                let next =
                    if pattern.is_separator(byte) { after_slash } else { after.freely };
                let next = self.either(next);
                let entry = self.take(ByteSet::of_literal(byte, case), next, None);
                Entries { freely: entry, needing_dot: entry }
            }
            Token::AnyByte => self.take_one(without_separator(ByteSet::all()), after),
            Token::Class { negated, first_item, end_item } => {
                let items = usize::from(first_item)..usize::from(end_item);
                let items = &pattern.class_items[items];
                let bytes = ByteSet::of_class(items, negated, case);
                self.take_one(without_separator(bytes), after)
            }
            // <llm-prose>
            // This arm matches both `*` and the following `/`, so it continues at
            // `after_next`:
            //
            // - Watchman allows a hidden name after `*/`, so `*/*` matches `a/.b`.
            // - This `/` isn't an ordinary character, so `*/*` doesn't match `.git/a`.
            // </llm-prose>
            Token::Star if pattern.is_whole_name(index) => {
                let mut star = |after_next: Entry| {
                    let again = self.builder.add_union(Vec::new()).expect(FEW_STATES);
                    let after_slash = self.either(after_next);
                    let entry = self.take(ByteSet::all(), again, Some(after_slash));
                    self.lead_to(again, entry);
                    entry
                };
                Entries {
                    freely: star(after_next.freely),
                    needing_dot: star(after_next.needing_dot),
                }
            }
            Token::Star => self.star(ByteSet::all().without(b'/'), after),
            Token::Globstar => self.star(ByteSet::all(), after),
            Token::GlobstarSlash => {
                // <llm-prose>
                // `**/` matches whole directories, so the next token can start only after
                // a slash.
                //
                // If a hidden name follows that slash, the next token must be `.`. In
                // that case `**/` can also continue into it as a hidden directory, and
                // otherwise the match fails.
                // </llm-prose>
                let again = self.builder.add_union(Vec::new()).expect(FEW_STATES);
                let at_slash = self.builder.add_union(Vec::new()).expect(FEW_STATES);
                let taking = self.take(ByteSet::all(), again, Some(at_slash));
                self.lead_to(again, taking);
                let can_be_hidden = after_slash.hidden != self.fail;
                let hidden = if can_be_hidden { taking.hidden } else { self.fail };
                self.lead_to(at_slash, Entry { hidden, ..taking });
                self.lead_to(at_slash, after_slash);
                let nothing = after.after_nothing();
                let freely = self.join(taking, nothing);
                Entries { freely, needing_dot: nothing }
            }
            Token::Never => {
                let entry = Entry { hidden: self.fail, other: self.fail };
                Entries { freely: entry, needing_dot: entry }
            }
        }
    }

    // <llm-prose>
    /// Unlike literals, `?` and `[...]` aren't ordinary characters, so stars stay
    /// restricted after them.
    // </llm-prose>
    fn take_one(&mut self, bytes: ByteSet, after: Entries) -> Entries {
        let mut one = |after: Entry| {
            let next = self.either(after);
            self.take(bytes.clone(), next, None)
        };
        Entries { freely: one(after.freely), needing_dot: one(after.needing_dot) }
    }

    fn star(&mut self, bytes: ByteSet, after: Entries) -> Entries {
        let again = self.builder.add_union(Vec::new()).expect(FEW_STATES);
        let taking = self.take(bytes, again, None);
        let freely = self.join(taking, after.after_nothing());
        self.lead_to(again, freely);
        let needing_dot = Entry { hidden: self.fail, other: self.fail };
        Entries { freely, needing_dot }
    }

    fn take(
        &mut self,
        bytes: ByteSet,
        next: StateID,
        after_slash: Option<StateID>,
    ) -> Entry {
        let to = |next: StateID| {
            move |&(start, end): &(u8, u8)| Transition { start, end, next }
        };
        let is_dot_special = !self.pattern.options.include_dotfiles;
        let is_hidden = is_dot_special && bytes.contains(b'.');
        let others = if is_dot_special { bytes.without(b'.') } else { bytes };
        let transitions: Vec<Transition> = match after_slash {
            None => others.0.iter().map(to(next)).collect(),
            Some(after_slash) => {
                let mut transitions: Vec<_> =
                    others.without(b'/').0.iter().map(to(next)).collect();
                transitions.push(Transition {
                    start: b'/',
                    end: b'/',
                    next: after_slash,
                });
                transitions.sort_by_key(|transition| transition.start);
                transitions
            }
        };
        let other = if transitions.is_empty() {
            self.fail
        } else {
            self.builder.add_sparse(transitions).expect(FEW_STATES)
        };
        let hidden = if is_hidden {
            self.builder
                .add_range(Transition { start: b'.', end: b'.', next })
                .expect(FEW_STATES)
        } else {
            self.fail
        };
        Entry { hidden, other }
    }

    fn join(&mut self, one: Entry, other: Entry) -> Entry {
        Entry {
            hidden: self.union(one.hidden, other.hidden),
            other: self.union(one.other, other.other),
        }
    }

    fn either(&mut self, entry: Entry) -> StateID {
        self.union(entry.hidden, entry.other)
    }

    fn union(&mut self, one: StateID, other: StateID) -> StateID {
        if one == self.fail || one == other {
            other
        } else if other == self.fail {
            one
        } else {
            self.builder.add_union(vec![one, other]).expect(FEW_STATES)
        }
    }

    fn lead_to(&mut self, from: StateID, entry: Entry) {
        self.builder.patch(from, entry.hidden).expect(FEW_STATES);
        self.builder.patch(from, entry.other).expect(FEW_STATES);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        utf8::AcceptedStrings,
        wildmatch::{Options, Scope, pattern::MAX_PATTERN_LEN},
    };
    use tokio_util::sync::CancellationToken;

    fn pattern(text: &str) -> Pattern {
        let options = Options {
            case: CaseSensitivity::Sensitive,
            include_dotfiles: false,
            no_escape: false,
        };
        let pattern = Pattern::new(text.as_bytes(), Scope::Path, options);
        pattern.expect("the pattern isn't too long")
    }

    // <llm-prose>
    // For each input byte, `regex_automata` visits each state and transition at most
    // once, so if their count grows linearly with the pattern's length, matching time
    // does too.
    // </llm-prose>
    #[test]
    fn the_size_of_an_automaton_grows_linearly() {
        let pieces = [
            "**/",
            "*/",
            "**/*/",
            "**/?/",
            "**/.",
            "*",
            "?*",
            "*?",
            "*[ab]*",
            "a*",
            "[a-c.]",
            "[!/]",
            "*.",
            ".*/",
            "**/*.*/",
            "a",
            "/",
            "[!--9]",
            "[[:punct:]]",
            "?",
        ];
        let texts = ["a/", "a", "/", "./", ".a/", "a/.", "aa/.b/", ".", "a.b/", "ab.c"];
        let cases = [CaseSensitivity::Sensitive, CaseSensitivity::Insensitive];
        for (piece, (scope, case)) in pieces.iter().flat_map(|piece| {
            [(piece, (Scope::Path, cases[0])), (piece, (Scope::Basename, cases[1]))]
        }) {
            for include_dotfiles in [false, true] {
                for len in [100, 1_000, MAX_PATTERN_LEN] {
                    let options = Options { case, include_dotfiles, no_escape: false };
                    let pattern = piece.repeat(len / piece.len());
                    let compiled = Pattern::new(pattern.as_bytes(), scope, options);
                    let compiled = compiled.expect("the pattern isn't too long");
                    let mut automaton = Automaton::new(&compiled, Rc::default());
                    let nfa_len = automaton.dfa.get_nfa().memory_usage();
                    assert!(nfa_len <= 200 * len, "{piece}, {len}: {nfa_len}");
                    for text in texts {
                        automaton.matches(text.repeat(200).as_bytes());
                    }
                    let cache_len = automaton.cache.memory_usage();
                    let most = MAX_CACHE_LEN.max(200 * len);
                    assert!(cache_len <= most, "{piece}, {len}: {cache_len}");
                }
            }
        }
    }

    // <llm-prose>
    // This pattern must track which of the last 40 bytes were `a`, so almost every byte
    // creates a new DFA state.
    // </llm-prose>
    #[test]
    fn a_full_cache_doesnt_stop_a_match() {
        let pattern = "*a".to_owned() + &"?".repeat(40);
        let mut automaton = Automaton::new(&self::pattern(&pattern), Rc::default());
        let mut random = 1_u32;
        let mut text: Vec<u8> = Vec::new();
        for _ in 0..100_000 {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            text.push(if random >> 31 == 0 { b'a' } else { b'b' });
        }
        for last in *b"ab" {
            let end = text.len() - 41;
            text[end] = last;
            assert_eq!(automaton.matches(&text), last == b'a');
        }
        assert!(automaton.cache.clear_count() > 0, "the cache was full");
        assert!(automaton.cache.memory_usage() <= MAX_CACHE_LEN);
        assert!(automaton.memory_usage() >= MAX_CACHE_LEN, "it still has the memory");
    }

    #[test]
    fn the_automata_of_a_search_share_a_limited_amount_of_memory() {
        let caller = Caller::internal();
        let limits = SearchLimits::new(&caller);
        let small = pattern("?*b*");
        let large = pattern(&"**/".repeat(MAX_PATTERN_LEN / 3));
        let mut automata: Vec<Option<Box<Automaton>>> = Vec::new();
        automata.resize_with(30_000, || None);
        let memory_of_all = |automata: &[Option<Box<Automaton>>]| {
            let sizes = automata.iter().flatten().map(|automaton| {
                automaton.dfa.get_nfa().memory_usage() + automaton.cache.memory_usage()
            });
            sizes.sum::<usize>()
        };
        for round in 0..2 {
            for index in 0..automata.len() {
                let slot = &mut automata[index];
                assert_eq!(limits.matches(&small, b"abc", slot), Ok(true));
                if index % 10_000 == 0 {
                    assert_eq!(limits.matches(&large, b"abc", &mut None), Ok(false));
                    assert!(memory_of_all(&automata) <= limits.memory.get());
                    assert!(limits.memory.get() <= SearchLimits::MAX_MEMORY);
                }
            }
            let kept = automata.iter().take_while(|slot| slot.is_some()).count();
            assert_eq!(kept, automata.iter().flatten().count(), "round {round}");
            assert!((1..automata.len()).contains(&kept), "round {round}: {kept}");
            assert!(memory_of_all(&automata) > SearchLimits::MAX_MEMORY / 2);
        }
        drop(automata);
        assert_eq!(limits.memory.get(), 0);
    }

    #[test]
    fn matching_ends_when_the_client_has_left() {
        let gone = CancellationToken::new();
        let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
        let limits = SearchLimits::new(&caller);
        let pattern = pattern("?*b*");
        let mut automaton = None;
        assert_eq!(limits.matches(&pattern, b"abc", &mut automaton), Ok(true));
        gone.cancel();
        limits
            .matches(&pattern, b"abc", &mut None)
            .expect_err("it checks before it builds");
        let results = (0..SearchLimits::MAX_UNCHECKED_LEN)
            .map(|_| limits.matches(&pattern, b"abc", &mut automaton));
        assert!(results.into_iter().any(|result| result.is_err()));
    }
}
