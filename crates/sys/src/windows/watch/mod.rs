// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Windows system calls behind `watchgoose_core::windows`.
//!
//! Each request has no event object and no completion routine, so the thread changing a
//! file queues the packet on the port inside its own system call. The barrier relies on
//! this, and nothing ever waits on the port.
// </llm-prose>

mod native;
#[cfg(test)]
mod tests;

pub use native::{
    LatePackets, NativeWindows, RequestMemory, lost_request_blocks, request_memory,
};
