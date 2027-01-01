// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The root's task must call `EventSources::rearm` after each sync that succeeds, because
//! a sync can leave events unread and Tokio wakes a task only when a queue becomes
//! readable. If `rearm` returns `true`, another sync is needed.
// </llm-prose>

use std::{future::poll_fn, io, task::Poll};
#[cfg(unix)]
use std::{os::fd::OwnedFd, sync::Arc};
#[cfg(unix)]
use tokio::io::{Interest, unix::AsyncFd};
use watchgoose_sys::EventSource;
#[cfg(unix)]
use watchgoose_sys::{SourceKind, has_events};

#[derive(Debug, Default)]
pub(crate) struct EventSources(Vec<Source>);

impl EventSources {
    pub(crate) fn register(sources: Vec<EventSource>) -> io::Result<Self> {
        let sources = sources.into_iter().map(Source::register);
        sources.collect::<io::Result<_>>().map(Self)
    }

    pub(crate) async fn arrived(&self) -> io::Result<()> {
        let mut arrivals: Vec<_> =
            self.0.iter().map(|source| Box::pin(source.arrived())).collect();
        poll_fn(|context| {
            for arrival in &mut arrivals {
                if let Poll::Ready(result) = arrival.as_mut().poll(context) {
                    return Poll::Ready(result);
                }
            }
            Poll::Pending
        })
        .await
    }

    pub(crate) fn rearm(&self) -> bool {
        let mut has_events = false;
        for source in &self.0 {
            has_events |= source.rearm();
        }
        has_events
    }
}

#[cfg(windows)]
#[derive(Debug)]
enum Source {}

#[cfg(windows)]
impl Source {
    fn register(source: EventSource) -> io::Result<Self> {
        match source {}
    }

    async fn arrived(&self) -> io::Result<()> {
        match *self {}
    }

    fn rearm(&self) -> bool {
        match *self {}
    }
}

#[cfg(unix)]
#[derive(Debug)]
struct Source {
    fd: AsyncFd<Arc<OwnedFd>>,
    kind: SourceKind,
}

#[cfg(unix)]
impl Source {
    fn register(source: EventSource) -> io::Result<Self> {
        let EventSource { fd, kind } = source;
        let interest = match kind {
            SourceKind::Queue => Interest::READABLE,
            #[cfg(target_os = "linux")]
            SourceKind::MountTable => Interest::PRIORITY,
        };
        // <llm-prose>
        // SAFETY: `AsyncFd::register_with_interest` requires the file descriptor to be
        // open, to keep referring to the same file for the lifetime of the `AsyncFd`, and
        // to be the value `as_raw_fd` always returns. Here the `AsyncFd` owns an
        // `Arc<OwnedFd>`, which keeps that descriptor open and returns it consistently,
        // and we never replace the `Arc`.
        // </llm-prose>
        let fd = unsafe { AsyncFd::register_with_interest(fd, interest) }?;
        Ok(Self { fd, kind })
    }

    async fn arrived(&self) -> io::Result<()> {
        match self.kind {
            // <llm-prose>
            // Only `rearm` clears readiness, after confirming that the queue is empty.
            // </llm-prose>
            SourceKind::Queue => {
                self.fd.ready(Interest::READABLE).await?.retain_ready();
            }
            // <llm-prose>
            // Each mount-table change is signaled once, and any change made while the
            // sync reads the table is signaled again, so we can clear readiness here.
            // </llm-prose>
            #[cfg(target_os = "linux")]
            SourceKind::MountTable => {
                self.fd.ready(Interest::PRIORITY).await?.clear_ready();
            }
        }
        Ok(())
    }

    fn rearm(&self) -> bool {
        match self.kind {
            SourceKind::Queue => {
                // <llm-prose>
                // We treat a `has_events` error as waiting events because an extra sync
                // does less harm than a missed event.
                // </llm-prose>
                let is_waiting = |queue: &OwnedFd| has_events(queue).unwrap_or(true);
                // <llm-prose>
                // Using `try_io` avoids a lost wakeup: it clears readiness on
                // `WouldBlock`, and Tokio ignores that clear if a newer event arrived
                // after `try_io` started.
                // </llm-prose>
                let _ = self.fd.try_io(Interest::READABLE, |queue| {
                    if is_waiting(queue) {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::WouldBlock.into())
                    }
                });
                is_waiting(self.fd.get_ref())
            }
            #[cfg(target_os = "linux")]
            SourceKind::MountTable => false,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        io::{PipeReader, PipeWriter, Read, Write, pipe},
        os::fd::AsFd,
        sync::mpsc,
        thread,
        time::Duration,
    };
    use tokio::time::timeout;

    fn queue() -> (EventSources, PipeReader, PipeWriter) {
        let (reader, writer) = pipe().expect("pipe created");
        let fd = reader.as_fd().try_clone_to_owned().expect("descriptor cloned");
        let source = EventSource { fd: Arc::new(fd), kind: SourceKind::Queue };
        let sources = EventSources::register(vec![source]).expect("queue registered");
        (sources, reader, writer)
    }

    async fn wait_for_event(sources: &EventSources) {
        let arrived = timeout(Duration::from_secs(60), sources.arrived()).await;
        arrived.expect("an event arrives").expect("the runtime is running");
    }

    async fn stays_quiet(sources: &EventSources) -> bool {
        timeout(Duration::from_millis(50), sources.arrived()).await.is_err()
    }

    #[tokio::test]
    async fn events_left_behind_a_read_are_noticed() {
        let (sources, mut reader, mut writer) = queue();
        assert!(stays_quiet(&sources).await);
        writer.write_all(b"ab").expect("events queued");
        for _ in 0..2 {
            wait_for_event(&sources).await;
        }
        let mut event = [0];
        reader.read_exact(&mut event).expect("event read");
        assert!(sources.rearm(), "one event is left");
        wait_for_event(&sources).await;
        reader.read_exact(&mut event).expect("event read");
        assert!(!sources.rearm());
        assert!(stays_quiet(&sources).await);
        writer.write_all(b"c").expect("event queued");
        wait_for_event(&sources).await;
    }

    #[tokio::test]
    async fn an_event_between_the_read_and_rearming_is_noticed() {
        let (sources, mut reader, mut writer) = queue();
        let mut event = [0];
        for _ in 0..100 {
            writer.write_all(b"a").expect("event queued");
            wait_for_event(&sources).await;
            reader.read_exact(&mut event).expect("event read");
            writer.write_all(b"b").expect("event queued");
            assert!(sources.rearm());
            reader.read_exact(&mut event).expect("event read");
            assert!(!sources.rearm());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_wakeup_is_lost() {
        const EVENTS: usize = 20_000;
        let (sources, mut reader, mut writer) = queue();
        let (handled, is_handled) = mpsc::channel();
        let sender = thread::spawn(move || {
            for _ in 0..EVENTS {
                writer.write_all(b"a").expect("event queued");
                is_handled.recv().expect("the reader goes on");
            }
            writer
        });
        let mut left = EVENTS;
        while left > 0 {
            if !sources.rearm() {
                wait_for_event(&sources).await;
            }
            reader.read_exact(&mut [0]).expect("event read");
            left -= 1;
            handled.send(()).expect("the sender goes on");
        }
        sender.join().expect("no panic");
    }
}
