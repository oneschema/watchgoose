// SPDX-License-Identifier: MPL-2.0

use std::fmt;
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectId {
    Sha1([u8; 20]),
    Sha256([u8; 32]),
}

impl ObjectId {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.len() {
            40 => parse_hex(text).map(Self::Sha1),
            64 => parse_hex(text).map(Self::Sha256),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha1(bytes) => bytes,
            Self::Sha256(bytes) => bytes,
        }
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.as_bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    for (byte, pair) in bytes.iter_mut().zip(pairs) {
        let digit = |digit: u8| char::from(digit).to_digit(16);
        let value = digit(pair[0])? * 16 + digit(pair[1])?;
        *byte = u8::try_from(value).expect("two hexadecimal digits fit in a byte");
    }
    Some(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitId(pub(crate) ObjectId);

impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision(String);

impl Revision {
    pub fn new(name: &str) -> Result<Self, InvalidRevision> {
        if name.is_empty() {
            return Err(InvalidRevision::Empty);
        }
        if name.contains('\0') {
            return Err(InvalidRevision::Nul);
        }
        Ok(Self(name.to_owned()))
    }

    pub(crate) fn working_copy() -> Self {
        Self("@".to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<CommitId> for Revision {
    fn from(id: CommitId) -> Self {
        Self(id.to_string())
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum InvalidRevision {
    #[error("the name of a commit can't be empty")]
    Empty,
    #[error("the name of a commit can't contain a NUL byte")]
    Nul,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for text in ["0123456789abcdef".repeat(4), "0123456789".repeat(4)] {
            let id = ObjectId::parse(&text).expect("the ID is valid");
            assert_eq!(id.to_string(), text);
        }
        for invalid in ["", "abc", &"g".repeat(40), &"é".repeat(20), &"0".repeat(41)] {
            assert_eq!(ObjectId::parse(invalid), None, "{invalid}");
        }
    }
}
