// SPDX-License-Identifier: MPL-2.0

use watchgoose_types::root_status::{EventSource, LossReason};

const RAISE_QUEUE: &str = "To give the system more room for events, raise the sysctl \
                           `fs.inotify.max_queued_events`. In a container, this is only possible \
                           on the host. The new value applies to watches that begin after that.";

pub fn explanation(reason: &LossReason) -> String {
    match reason {
        LossReason::EventsDropped => {
            "Too many events were waiting, and the system dropped some.".to_owned()
        }
        LossReason::TooManyEvents | LossReason::TooManyPaths => {
            "Too many files changed at the same time.".to_owned()
        }
        LossReason::OutOfMemory => "The system had no memory for some events.".to_owned(),
        LossReason::TimedOut => "Events arrived too late.".to_owned(),
        LossReason::LossUnknown(error) => {
            format!(
                "Watchgoose can't find out whether events are missing: {}.",
                error.message
            )
        }
        LossReason::SystemCall(error) => {
            format!("Events couldn't be read: {}.", error.message)
        }
        LossReason::Other(name) => {
            format!("The reason isn't known to this version of watchgoose: {name}.")
        }
    }
}

pub fn action(reason: &LossReason, source: &EventSource) -> Option<&'static str> {
    let is_queue_full = match reason {
        LossReason::EventsDropped => true,
        LossReason::TooManyEvents
        | LossReason::TooManyPaths
        | LossReason::OutOfMemory
        | LossReason::TimedOut
        | LossReason::LossUnknown(_)
        | LossReason::SystemCall(_)
        | LossReason::Other(_) => false,
    };
    (is_queue_full && *source == EventSource::Inotify).then_some(RAISE_QUEUE)
}
