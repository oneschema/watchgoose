// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Parses raw inotify events from the Linux kernel.
// </llm-prose>

use crate::{
    inotify::{InotifyEvent, Wd},
    path::Name,
};
use thiserror::Error;

const HEADER_BYTES: usize = 16;

const IN_MODIFY: u32 = 0x2;
const IN_ATTRIB: u32 = 0x4;
const IN_CLOSE_WRITE: u32 = 0x8;
const IN_MOVED_FROM: u32 = 0x40;
const IN_MOVED_TO: u32 = 0x80;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_DELETE_SELF: u32 = 0x400;
const IN_MOVE_SELF: u32 = 0x800;
const IN_UNMOUNT: u32 = 0x2000;
const IN_Q_OVERFLOW: u32 = 0x4000;
const IN_IGNORED: u32 = 0x8000;
const IN_ONLYDIR: u32 = 0x0100_0000;

const NAME_CHANGED: u32 = IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO;
// <llm-prose>
// We include `IN_CLOSE_WRITE` because writes through `mmap` generate no events.
// </llm-prose>
const CONTENT_CHANGED: u32 = IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE;
const SELF_MOVED: u32 = IN_DELETE_SELF | IN_MOVE_SELF;

// <llm-prose>
/// The mask passed to `inotify_add_watch` for each directory. `IN_ONLYDIR` makes the call
/// fail on non-directories.
// </llm-prose>
pub const WATCH_MASK: u32 = NAME_CHANGED | CONTENT_CHANGED | SELF_MOVED | IN_ONLYDIR;

// <llm-prose>
/// A malformed inotify event. It and any events after it in the same read are lost.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum MalformedEvent {
    #[error("inotify returned an event that is cut off")]
    Truncated,
    #[error("inotify returned an event with an invalid file name")]
    InvalidName,
    #[error("inotify returned an event with an unexpected mask: {0:#x}")]
    UnknownMask(u32),
}

// <llm-prose>
/// Appends the events in `bytes` to `events` in order.
///
/// On error, events before the malformed one are still appended. The caller should
/// process them because the kernel won't deliver them again.
// </llm-prose>
pub fn parse_events(
    mut bytes: &[u8],
    events: &mut Vec<InotifyEvent>,
) -> Result<(), MalformedEvent> {
    while !bytes.is_empty() {
        let (event, rest) = RawEvent::split_from(bytes)?;
        events.push(event.interpret()?);
        bytes = rest;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct RawEvent<'a> {
    wd: Wd,
    mask: u32,
    name: &'a [u8],
}

impl<'a> RawEvent<'a> {
    fn split_from(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), MalformedEvent> {
        let (header, rest) =
            bytes.split_at_checked(HEADER_BYTES).ok_or(MalformedEvent::Truncated)?;
        let (fields, _) = header.as_chunks::<4>();
        let name_len = u32::from_ne_bytes(fields[3]) as usize;
        let (padded_name, rest) =
            rest.split_at_checked(name_len).ok_or(MalformedEvent::Truncated)?;
        let end = padded_name.iter().position(|b| *b == 0).unwrap_or(name_len);
        let event = Self {
            wd: Wd(i32::from_ne_bytes(fields[0])),
            mask: u32::from_ne_bytes(fields[1]),
            name: &padded_name[..end],
        };
        Ok((event, rest))
    }

    fn interpret(self) -> Result<InotifyEvent, MalformedEvent> {
        let has = |bits: u32| self.mask & bits != 0;
        let wd = self.wd;
        if has(IN_Q_OVERFLOW) {
            return Ok(InotifyEvent::Overflow);
        }
        if has(IN_IGNORED) {
            return Ok(InotifyEvent::Ignored { wd });
        }
        if has(IN_UNMOUNT) {
            return Ok(InotifyEvent::Unmounted { wd });
        }
        if has(SELF_MOVED) {
            return Ok(InotifyEvent::SelfMoved { wd });
        }
        if has(CONTENT_CHANGED) && self.name.is_empty() {
            return Ok(InotifyEvent::SelfChanged { wd });
        }
        let name = || Name::new(self.name).map_err(|_| MalformedEvent::InvalidName);
        if has(NAME_CHANGED) {
            return Ok(InotifyEvent::NameChanged { wd, name: name()? });
        }
        if has(CONTENT_CHANGED) {
            return Ok(InotifyEvent::ChildChanged { wd, name: name()? });
        }
        Err(MalformedEvent::UnknownMask(self.mask))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    fn encode(wd: i32, mask: u32, name: &[u8], padding: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(wd.to_ne_bytes());
        bytes.extend(mask.to_ne_bytes());
        bytes.extend(0u32.to_ne_bytes());
        let name_len = u32::try_from(name.len() + padding).expect("name is short");
        bytes.extend(name_len.to_ne_bytes());
        bytes.extend(name);
        bytes.extend(vec![0; padding]);
        bytes
    }

    #[hegel::test(test_cases = 5000)]
    fn any_bytes_are_parsed_or_rejected(tc: TestCase) {
        let bytes = tc.draw(gs::vecs(gs::integers::<u8>()).max_size(80));
        let _ = parse_events(&bytes, &mut Vec::new());
    }

    #[test]
    fn a_batch_keeps_its_order() {
        // <llm-prose>
        // `0x4000_0000` is `IN_ISDIR`, which the parser must ignore.
        // </llm-prose>
        let mut bytes = encode(1, IN_CREATE | 0x4000_0000, b"dir", 13);
        bytes.extend(encode(-1, IN_Q_OVERFLOW, b"", 0));
        bytes.extend(encode(2, IN_MODIFY, b"file", 12));
        bytes.extend(encode(2, IN_ATTRIB, b"", 0));
        bytes.extend(encode(3, IN_DELETE_SELF, b"", 0));
        bytes.extend(encode(3, IN_IGNORED, b"", 0));
        let mut events = Vec::new();
        parse_events(&bytes, &mut events).expect("events are well-formed");
        let expected = [
            InotifyEvent::NameChanged { wd: Wd(1), name: name(b"dir") },
            InotifyEvent::Overflow,
            InotifyEvent::ChildChanged { wd: Wd(2), name: name(b"file") },
            InotifyEvent::SelfChanged { wd: Wd(2) },
            InotifyEvent::SelfMoved { wd: Wd(3) },
            InotifyEvent::Ignored { wd: Wd(3) },
        ];
        assert_eq!(events, expected);

        let ends = [0, 32, 48, 80, 96, 112, 128];
        assert_eq!(bytes.len(), ends[expected.len()]);
        for len in 0..bytes.len() {
            let whole = ends.iter().filter(|end| (1..=len).contains(*end)).count();
            let result =
                if ends.contains(&len) { Ok(()) } else { Err(MalformedEvent::Truncated) };
            let mut events = Vec::new();
            assert_eq!(parse_events(&bytes[..len], &mut events), result, "{len} bytes");
            assert_eq!(events, expected[..whole], "{len} bytes");
        }
    }

    fn name(bytes: &[u8]) -> Name {
        Name::new(bytes).expect("name is valid")
    }

    #[test]
    fn each_mask_has_its_event() {
        const IN_OPEN: u32 = 0x20;
        let wd = Wd(1);
        let name_changed = || Ok(InotifyEvent::NameChanged { wd, name: name(b"a") });
        let child_changed = || Ok(InotifyEvent::ChildChanged { wd, name: name(b"a") });
        let invalid = || Err(MalformedEvent::InvalidName);
        // <llm-prose>
        // These masks are literal values from `linux/inotify.h` so a wrong constant fails
        // the test.
        // </llm-prose>
        for (mask, name, expected) in [
            (0x2, "a", child_changed()),
            (0x4, "a", child_changed()),
            (0x8, "a", child_changed()),
            (0x2, "", Ok(InotifyEvent::SelfChanged { wd })),
            (0x4, "", Ok(InotifyEvent::SelfChanged { wd })),
            (0x8, "", Ok(InotifyEvent::SelfChanged { wd })),
            (0x40, "a", name_changed()),
            (0x80, "a", name_changed()),
            (0x100, "a", name_changed()),
            (0x200, "a", name_changed()),
            (0x400, "", Ok(InotifyEvent::SelfMoved { wd })),
            (0x800, "", Ok(InotifyEvent::SelfMoved { wd })),
            (0x2000, "", Ok(InotifyEvent::Unmounted { wd })),
            (0x4000, "", Ok(InotifyEvent::Overflow)),
            (0x8000, "", Ok(InotifyEvent::Ignored { wd })),
            (0x100, "", invalid()),
            (0x100, "..", invalid()),
            (0x2, "a/b", invalid()),
            (0, "a", Err(MalformedEvent::UnknownMask(0))),
            (IN_OPEN, "a", Err(MalformedEvent::UnknownMask(IN_OPEN))),
        ] {
            let mut events = Vec::new();
            let bytes = encode(1, mask, name.as_bytes(), 1);
            let parsed = parse_events(&bytes, &mut events);
            assert_eq!(parsed, expected.clone().map(|_| ()), "{mask:#x} {name:?}");
            assert_eq!(events, Vec::from_iter(expected.ok()), "{mask:#x} {name:?}");
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(26)]
    fn splitting_never_panics_and_always_makes_progress() {
        let bytes: [u8; 24] = kani::any();
        let len: usize = kani::any_where(|len| *len <= 24);
        if let Ok((_, rest)) = RawEvent::split_from(&bytes[..len]) {
            assert!(rest.len() + HEADER_BYTES <= len);
        }
    }
}
