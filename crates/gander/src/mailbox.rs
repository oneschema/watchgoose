// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! A channel for messages that a caller waits on, such as requests with replies.
// </llm-prose>

use std::thread;
use tokio::sync::{
    mpsc::{
        self, UnboundedReceiver, UnboundedSender,
        error::TryRecvError::{Disconnected, Empty},
    },
    oneshot,
};

// <llm-prose>
/// The channel is unbounded, so callers must limit queued messages themselves (for
/// example, by waiting for a reply).
///
/// Don't switch this to a bounded channel, because `Inbox::close` could then loop
/// forever. It waits for any sender that Tokio has already given room in the channel, and
/// that sender may need the thread `close` is running on.
// </llm-prose>
#[expect(clippy::disallowed_methods, reason = "`Inbox` makes this channel safe to use")]
pub fn mailbox<T>() -> (UnboundedSender<T>, Inbox<T>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (sender, Inbox(receiver))
}

pub async fn ask<M, T, F>(mailbox: &UnboundedSender<M>, message: F) -> Option<T>
where
    F: FnOnce(oneshot::Sender<T>) -> M,
{
    let (reply, answer) = oneshot::channel();
    mailbox.send(message(reply)).ok()?;
    answer.await.ok()
}

// <llm-prose>
/// Dropping `Inbox` drops every message, including any message currently being sent.
/// Tokio's own `UnboundedReceiver` can leave an in-flight message in the channel, which
/// leaves a caller waiting for its reply forever (see
/// <https://github.com/tokio-rs/tokio/issues/7714>). We can remove this wrapper once our
/// minimum Tokio version fixes that.
///
/// Note that Tokio can panic if `Inbox` is dropped while thread-local storage is being
/// destroyed, for example when a runtime lives in a `thread_local!`.
// </llm-prose>
#[derive(Debug)]
pub struct Inbox<T>(UnboundedReceiver<T>);

impl<T> Inbox<T> {
    pub async fn recv(&mut self) -> Option<T> {
        self.0.recv().await
    }

    pub fn try_recv(&mut self) -> Option<T> {
        self.0.try_recv().ok()
    }

    pub fn waiting(&self) -> usize {
        self.0.len()
    }

    // <llm-prose>
    /// Drops every message and makes later sends fail.
    // </llm-prose>
    pub fn close(&mut self) {
        self.0.close();
        // <llm-prose>
        // We can't stop on `Empty`, because another thread may still be inside `send`.
        // Only `Disconnected` guarantees no more messages can arrive.
        // </llm-prose>
        loop {
            // <llm-prose>
            // `try_recv` still works when the current task has exhausted its
            // `tokio::task::coop` budget, unlike `poll_recv`.
            // </llm-prose>
            match self.0.try_recv() {
                Ok(_) => {}
                Err(Disconnected) => return,
                // <llm-prose>
                // Another thread is still inside `send`. Only Tokio before 1.55 returns
                // `Empty` here instead of waiting.
                // </llm-prose>
                Err(Empty) => thread::yield_now(),
            }
        }
    }
}

impl<T> Drop for Inbox<T> {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::poll_fn,
        hint::spin_loop,
        sync::atomic::{AtomicUsize, Ordering},
        task::Poll,
    };
    use tokio::{sync::oneshot::error::TryRecvError, task::coop};

    #[test]
    fn a_message_sent_during_the_drop_is_dropped() {
        const ROUNDS: usize = 20_000;
        const DELAYS: usize = 64;
        let (jobs, next_job) = std::sync::mpsc::channel();
        let started = AtomicUsize::new(0);
        let sent = AtomicUsize::new(0);
        let wait_for = |counter: &AtomicUsize, round| {
            for spins in 1.. {
                if counter.load(Ordering::Acquire) == round {
                    return;
                }
                if spins % 1_000 == 0 { thread::yield_now() } else { spin_loop() }
            }
        };
        thread::scope(|scope| {
            scope.spawn(|| {
                for (round, job) in (1..).zip(next_job) {
                    let (sender, reply): (UnboundedSender<_>, oneshot::Sender<()>) = job;
                    wait_for(&started, round);
                    let _ = sender.send(reply);
                    sent.store(round, Ordering::Release);
                }
            });
            for round in 1..=ROUNDS {
                let (sender, inbox) = mailbox();
                let (reply, mut answer) = oneshot::channel();
                jobs.send((sender.clone(), reply)).expect("the other thread runs");
                started.store(round, Ordering::Release);
                for _ in 0..round % DELAYS {
                    spin_loop();
                }
                drop(inbox);
                wait_for(&sent, round);
                assert_eq!(answer.try_recv(), Err(TryRecvError::Closed), "{round}");
                drop(sender);
            }
            drop(jobs);
        });
    }

    #[tokio::test]
    async fn a_task_without_budget_can_drop_many_messages() {
        let (sender, inbox) = mailbox();
        let answers: Vec<_> = (0..1_000)
            .map(|_| {
                let (reply, answer) = oneshot::channel::<()>();
                sender.send(reply).expect("the inbox is open");
                answer
            })
            .collect();
        let mut inbox = Some(inbox);
        poll_fn(|cx| {
            while let Poll::Ready(budget) = coop::poll_proceed(cx) {
                budget.made_progress();
            }
            drop(inbox.take());
            Poll::Ready(())
        })
        .await;
        for mut answer in answers {
            assert_eq!(answer.try_recv(), Err(TryRecvError::Closed));
        }
    }

    #[test]
    fn a_message_can_send_another_one_while_it_is_dropped() {
        struct SendsAnother(UnboundedSender<Self>);

        impl Drop for SendsAnother {
            fn drop(&mut self) {
                let another = Self(self.0.clone());
                if let Err(error) = self.0.send(another) {
                    std::mem::forget(error);
                }
            }
        }

        let (sender, inbox) = mailbox();
        assert!(sender.send(SendsAnother(sender.clone())).is_ok(), "the inbox is open");
        drop(inbox);
        assert!(sender.is_closed());
    }
}
