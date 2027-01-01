// SPDX-License-Identifier: MPL-2.0

use super::imp::reserve;
use crate::path::Name;

#[derive(Clone, Debug, Default)]
pub(super) struct Names {
    bytes: Vec<u8>,
    unused: usize,
}

impl Names {
    pub(super) fn add(&mut self, name: &Name) -> NameSlice {
        self.add_bytes(name.as_bytes())
    }

    fn add_bytes(&mut self, name: &[u8]) -> NameSlice {
        let slice = NameSlice {
            start: u32::try_from(self.bytes.len())
                .expect("a block has less than 4 GiB of names"),
            len: u16::try_from(name.len()).expect("a file name is shorter than 64 KiB"),
        };
        reserve(&mut self.bytes, name.len());
        self.bytes.extend_from_slice(name);
        slice
    }

    pub(super) fn get(&self, slice: NameSlice) -> &[u8] {
        &self.bytes[slice.start as usize..][..usize::from(slice.len)]
    }

    pub(super) fn release(&mut self, slice: NameSlice) {
        self.unused += usize::from(slice.len);
    }

    pub(super) fn has_many_gaps(&self) -> bool {
        self.unused > self.bytes.len() / 4
    }

    // <llm-prose>
    /// `slices` must include every `NameSlice` still in use, because any omitted slice
    /// would keep its old buffer offset.
    // </llm-prose>
    pub(super) fn compact<'a, I>(&mut self, slices: I)
    where
        I: Iterator<Item = &'a mut NameSlice>,
    {
        let mut compact = Self { bytes: Vec::with_capacity(self.used_len()), unused: 0 };
        for slice in slices {
            *slice = compact.add_bytes(self.get(*slice));
        }
        *self = compact;
    }

    pub(super) fn used_len(&self) -> usize {
        self.bytes.len() - self.unused
    }
}

// <llm-prose>
/// `packed(2)` makes this 6 bytes instead of 8, and every node has one.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
#[repr(Rust, packed(2))]
pub(super) struct NameSlice {
    start: u32,
    len: u16,
}

impl NameSlice {
    pub(super) const EMPTY: Self = Self { start: 0, len: 0 };

    pub(super) fn len(self) -> usize {
        usize::from(self.len)
    }
}
