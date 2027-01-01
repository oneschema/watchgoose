// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Conversion between Windows names and gander's WTF-8 paths.
//!
//! Windows names are sequences of 16-bit code units that can contain unpaired surrogates.
//! Gander therefore stores Windows paths as WTF-8, which encodes each unpaired surrogate
//! in three bytes.
// </llm-prose>

pub fn is_valid(bytes: &[u8]) -> bool {
    units(bytes, |_| {}).is_some()
}

// <llm-prose>
/// Decodes WTF-8 `bytes` to 16-bit code units, or `None` if invalid.
// </llm-prose>
pub fn to_wide(bytes: &[u8]) -> Option<Vec<u16>> {
    let mut wide = Vec::with_capacity(bytes.len());
    units(bytes, |unit| wide.push(unit))?;
    Some(wide)
}

// <llm-prose>
/// Encodes 16-bit code units as WTF-8.
// </llm-prose>
pub fn from_wide(wide: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(wide.len());
    for unit in char::decode_utf16(wide.iter().copied()) {
        match unit {
            Ok(c) => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            Err(unpaired) => {
                let half = unpaired.unpaired_surrogate();
                bytes.extend_from_slice(&[
                    0xE0 | (half >> 12) as u8,
                    0x80 | ((half >> 6) & 0x3F) as u8,
                    0x80 | (half & 0x3F) as u8,
                ]);
            }
        }
    }
    bytes
}

fn units<F: FnMut(u16)>(bytes: &[u8], mut on_unit: F) -> Option<()> {
    let mut rest = bytes;
    let mut follows_high_half = false;
    // <llm-prose>
    // We take only the first chunk, because `std` ends an invalid chunk after the first
    // byte that can't continue a character, which would split an encoded surrogate.
    // </llm-prose>
    while let Some(chunk) = rest.utf8_chunks().next() {
        let valid = chunk.valid();
        valid.encode_utf16().for_each(&mut on_unit);
        if !valid.is_empty() {
            follows_high_half = false;
        }
        rest = &rest[valid.len()..];
        if rest.is_empty() {
            break;
        }
        let (half, after) = surrogate(rest)?;
        // <llm-prose>
        // A high surrogate followed by a low surrogate has its own four-byte encoding, so
        // accepting them separately would give one name two paths.
        // </llm-prose>
        let is_low_half = (0xDC00..=0xDFFF).contains(&half);
        if follows_high_half && is_low_half {
            return None;
        }
        follows_high_half = !is_low_half;
        on_unit(half);
        rest = after;
    }
    Some(())
}

fn surrogate(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let (encoded, rest) = bytes.split_first_chunk::<3>()?;
    match *encoded {
        [0xED, second @ 0xA0..=0xBF, third @ 0x80..=0xBF] => {
            let half = 0xD000 | (u16::from(second & 0x3F) << 6) | u16::from(third & 0x3F);
            Some((half, rest))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[hegel::test(test_cases = 5000)]
    fn every_name_survives_both_ways(tc: TestCase) {
        let unit = gs::sampled_from(vec![
            0x61, 0x2F, 0x7FF, 0x800, 0xD7FF, 0xD800, 0xD835, 0xDBFF, 0xDC00, 0xDD1E,
            0xDFFF, 0xE000, 0xFFFF,
        ]);
        let name: Vec<u16> = tc.draw(gs::vecs(unit).max_size(6));
        let bytes = from_wide(&name);
        assert!(is_valid(&bytes), "{bytes:x?}");
        assert_eq!(to_wide(&bytes), Some(name));
    }

    #[hegel::test(test_cases = 5000)]
    fn bytes_that_are_a_name_are_that_names_bytes(tc: TestCase) {
        let byte = gs::sampled_from(vec![
            0x61, 0x80, 0x8F, 0x9F, 0xA0, 0xAF, 0xB0, 0xBF, 0xC2, 0xE0, 0xED, 0xEE, 0xF0,
            0xF4,
        ]);
        let bytes: Vec<u8> = tc.draw(gs::vecs(byte).max_size(7));
        if let Some(name) = to_wide(&bytes) {
            assert_eq!(from_wide(&name), bytes);
        }
        assert_eq!(is_valid(&bytes), to_wide(&bytes).is_some(), "{bytes:x?}");
    }

    #[test]
    fn valid_utf8_becomes_utf16() {
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        assert_eq!(to_wide(b""), Some(Vec::new()));
        assert_eq!(to_wide(b"a"), Some(units("a")));
        assert_eq!(to_wide("dir/é/𝄞.txt".as_bytes()), Some(units("dir/é/𝄞.txt")));
    }

    #[test]
    fn half_surrogates_survive_both_ways() {
        for name in [
            &[0x61, 0xD800][..],
            &[0xDC00, 0x61],
            &[0xDC00, 0xD800],
            &[0xD800, 0xD800],
            &[0xD800, 0x61, 0xDC00],
            &[0xD834, 0xDD1E],
        ] {
            let bytes = from_wide(name);
            assert!(is_valid(&bytes), "{bytes:x?}");
            assert_eq!(to_wide(&bytes).as_deref(), Some(name), "{bytes:x?}");
        }
        assert_eq!(from_wide(&[0xD800]), [0xED, 0xA0, 0x80]);
        assert_eq!(from_wide(&[0xD834, 0xDD1E]), "𝄞".as_bytes());
    }

    #[test]
    fn bytes_that_no_name_has_are_refused() {
        for bytes in [
            &b"\xff"[..],
            b"a\xed\xa0",
            b"\xed\x9f",
            b"\xc0\x80",
            // <llm-prose>
            // A surrogate pair encoded as two separate halves.
            // </llm-prose>
            b"\xed\xa0\x80\xed\xb0\x80",
        ] {
            assert!(!is_valid(bytes), "{bytes:x?}");
            assert_eq!(to_wide(bytes), None, "{bytes:x?}");
        }
    }
}
