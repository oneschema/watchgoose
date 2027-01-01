// SPDX-License-Identifier: MPL-2.0

mod actor;
mod command;
mod definition;

pub use actor::{
    EndedRun, ListedTrigger, Origin, Run, StillRunning, StoppingTrigger, Trigger,
};
pub use definition::{TriggerDefinition, TriggerSpec};

#[cfg(all(test, target_os = "linux"))]
mod tests;
