// SPDX-License-Identifier: MPL-2.0

#[cfg(windows)]
pub(crate) mod real;
mod watch;

#[cfg(windows)]
pub(crate) use watch::{
    Batch, Budget, Dequeued, Kernel, Late, Outcome, Overlapped, Reclaim, Record, Watch,
    reclaimer,
};
