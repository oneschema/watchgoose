// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The Windows `Platform` implementation, built on `ReadDirectoryChangesW`.
//!
//! Gander holds a handle on the root and asks the kernel for changes below it. Completed
//! requests arrive as a _packet_ on an I/O completion port. The thread changing a file
//! queues the packet inside its own system call, except when the kernel holds an event
//! back (see `Action::RenamedOld`).
//!
//! The kernel can report that events were lost, and gander then runs a crawl. If a
//! request fails in another way, the watch is _dead_ and every barrier fails until
//! `open_root` reopens the root. Because an event can have a wrong path or be missing,
//! gander also reads the volume's change journal (see `docs/design.md`).
// </llm-prose>

mod journal;
mod platform;

pub use journal::{JournalBatch, JournalId, JournalRecord, JournalState, Usn};
pub use platform::{
    Action, OpenedRoot, Packet, Windows, WindowsEntry, WindowsEvent, WindowsRoot,
    WindowsSys,
};
