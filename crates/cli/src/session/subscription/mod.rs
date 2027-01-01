// SPDX-License-Identifier: MPL-2.0

mod imp;

pub(super) use imp::Subscription;
pub use imp::{FlushOutcome, NewSubscription, Policy, StatePolicy};

#[cfg(all(test, target_os = "linux"))]
mod tests;
