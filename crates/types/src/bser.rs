// SPDX-License-Identifier: MPL-2.0

use serde_bser::de::{Bunser, SliceRead};
use thiserror::Error;

pub const MAGIC_V2: [u8; 2] = [0, 2];
pub const V2_PREFIX_LEN: usize = MAGIC_V2.len() + size_of::<u32>();

// <llm-prose>
/// Maximum request length in bytes.
///
/// This limit prevents a client from exhausting the daemon's memory. Decoding a request
/// can take more than 20 times as much memory as the request itself.
// </llm-prose>
pub const MAX_REQUEST_LEN: usize = 32 * 1024 * 1024;

const TAG_INT8: u8 = 0x03;
const TAG_INT16: u8 = 0x04;
const TAG_INT32: u8 = 0x05;
const TAG_INT64: u8 = 0x06;

// <llm-prose>
/// Decodes a BSER message length.
///
/// `bytes` must start immediately after the magic number (and capabilities in version 2).
/// Returns `Ok(None)` if incomplete.
// </llm-prose>
pub fn decode_len(bytes: &[u8]) -> Result<Option<MessageLen>, InvalidLen> {
    let Some(tag) = bytes.first() else { return Ok(None) };
    let prefix = match *tag {
        TAG_INT8 => 2,
        TAG_INT16 => 3,
        TAG_INT32 => 5,
        TAG_INT64 => 9,
        tag => return Err(InvalidLen::NotAnInteger { tag }),
    };
    if bytes.len() < prefix {
        return Ok(None);
    }
    let len = Bunser::new(SliceRead::new(bytes)).check_next_int();
    let len = len.expect("the integer is complete");
    let body = usize::try_from(len).map_err(|_| InvalidLen::Negative)?;
    Ok(Some(MessageLen { prefix, body }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageLen {
    // <llm-prose>
    /// Size of the encoded length in bytes, including its type code.
    // </llm-prose>
    pub prefix: usize,
    pub body: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidLen {
    #[error("the message's length has type code {tag:#04x}, which isn't an integer")]
    NotAnInteger { tag: u8 },
    #[error("the message's length is negative")]
    Negative,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_can_be_incomplete_or_invalid() {
        let negative = [&[TAG_INT64][..], &(-1_i64).to_ne_bytes()].concat();
        assert_eq!(decode_len(&negative), Err(InvalidLen::Negative));
        assert_eq!(decode_len(b"\x02"), Err(InvalidLen::NotAnInteger { tag: 2 }));
        for incomplete in [&b""[..], b"\x03", b"\x05\x00"] {
            assert_eq!(decode_len(incomplete), Ok(None));
        }
        let complete = MessageLen { prefix: 2, body: 7 };
        assert_eq!(decode_len(b"\x03\x07rest"), Ok(Some(complete)));
    }
}
