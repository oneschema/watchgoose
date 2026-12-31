// SPDX-License-Identifier: MPL-2.0

use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct StopRequest {
    requests: mpsc::Sender<()>,
}

impl StopRequest {
    #[expect(
        clippy::disallowed_methods,
        reason = "`send_and_wait` waits for the receiver's end"
    )]
    pub fn new() -> (Self, mpsc::Receiver<()>) {
        let (requests, received) = mpsc::channel(1);
        (Self { requests }, received)
    }

    pub fn send(&self) {
        // <llm-prose>
        // A failure means only that another stop request is already waiting or the daemon
        // has already closed the socket.
        // </llm-prose>
        let _ = self.requests.try_send(());
    }

    pub async fn send_and_wait(&self) {
        self.send();
        self.requests.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{pin::pin, time::Duration};
    use tokio::{join, time::timeout};

    #[tokio::test]
    async fn a_stop_request_waits_until_the_daemon_has_stopped() {
        let (request, mut daemon) = StopRequest::new();
        let mut waiting = pin!(request.send_and_wait());
        for _ in 0..2 {
            timeout(Duration::ZERO, &mut waiting).await.expect_err("the daemon runs");
        }
        daemon.recv().await.expect("the request arrives");
        timeout(Duration::ZERO, &mut waiting).await.expect_err("the daemon runs");
        drop(daemon);
        waiting.await;
    }

    #[tokio::test]
    async fn stopping_a_daemon_that_has_already_stopped_works() {
        let (request, daemon) = StopRequest::new();
        drop(daemon);
        request.send_and_wait().await;
    }

    #[tokio::test]
    async fn requests_to_stop_that_come_together_all_return() {
        let (request, daemon) = StopRequest::new();
        let mut waiting =
            pin!(async { join!(request.send_and_wait(), request.send_and_wait()) });
        timeout(Duration::ZERO, &mut waiting).await.expect_err("the daemon runs");
        drop(daemon);
        waiting.await;
    }
}
