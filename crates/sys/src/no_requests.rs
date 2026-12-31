// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! No-op stand-ins for Windows's request memory, so callers don't have to distinguish
//! between operating systems.
// </llm-prose>

#[derive(Clone, Debug)]
pub struct RequestMemory;

#[derive(Debug)]
pub struct LatePackets;

impl LatePackets {
    pub fn poll(&mut self) -> usize {
        0
    }

    pub fn is_done(&self) -> bool {
        true
    }
}

pub fn request_memory<F: Fn() + Send + Sync + 'static>(
    _on_late: F,
) -> (RequestMemory, LatePackets) {
    (RequestMemory, LatePackets)
}

pub fn lost_request_blocks() -> usize {
    0
}
