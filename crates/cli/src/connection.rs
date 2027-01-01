// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser::Sender,
    caller::Caller,
    events::{EventReceiver, EventSender, SessionEvent},
    heap,
    json::Style,
    native,
    pdu::{Encoding, Message, MessageDecoder, ReadError, encode_message},
    peer::{ClientId, Peer},
    session::{Host, Reply, Session, response},
    system::{Stream, finish, has_left},
    value::{Object, Value},
};
use std::{
    future::poll_fn,
    io,
    pin::{Pin, pin},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    select,
    task::block_in_place,
    time::sleep,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, warn};
use watchgoose_types::units::ProcessId;

const LEFT_CHECK_INTERVAL: Duration = Duration::from_secs(1);

pub struct Connection {
    stream: Stream,
    decoder: MessageDecoder,
    encoding: Encoding,
    session: Session,
    events: EventReceiver,
    leave: CancellationToken,
    disconnected: CancellationToken,
    had_large_message: bool,
    // <llm-prose>
    /// Cancels `disconnected` on drop so any job still running for this client ends too,
    /// since the daemon can drop a connection mid-command.
    // </llm-prose>
    _guard: DropGuard,
}

impl Connection {
    pub fn new(
        id: ClientId,
        host: Host,
        peer: Peer,
        stream: Stream,
        leave: CancellationToken,
    ) -> Self {
        let encoding = Encoding::Json(Style::Compact);
        let (sender, events) = EventSender::new();
        let disconnected = sender.disconnect_token();
        let mut caller =
            Caller::client(disconnected.clone(), encoding.accepted_strings());
        caller.pid = peer.pid;
        let mut session = Session::new(id, host, peer, caller, sender);
        session.daemon_exits = leave.clone();
        Self {
            stream,
            decoder: MessageDecoder::new(Sender::Client),
            encoding,
            session,
            events,
            leave,
            _guard: disconnected.clone().drop_guard(),
            disconnected,
            had_large_message: false,
        }
    }

    pub fn label(&self) -> String {
        let pid = self.session.peer.pid.unwrap_or(ProcessId(0));
        format!("client={}:pid={pid}", self.session.id)
    }

    pub async fn run(mut self) {
        debug!("accepted client");
        if let Err(error) = self.serve().await {
            debug!("the connection ends: {error}");
        }
        if self.leave.is_cancelled() {
            finish(&self.stream).await;
        }
        if self.events.has_overflowed() {
            warn!(
                "the client was disconnected, because too many bytes of messages were \
                 waiting for it"
            );
        }
        let has_free_memory = self.had_large_message || self.events.has_been_large();
        drop(self);
        if has_free_memory {
            block_in_place(heap::release);
        }
    }

    async fn serve(&mut self) -> io::Result<()> {
        loop {
            let request = select! {
                biased;
                () = self.disconnected.cancelled() => return Ok(()),
                () = self.leave.cancelled() => return self.handle_waiting_events().await,
                end = native::lease_end(&self.session) => {
                    return match end {
                        Some(message) => self.write(message, false).await,
                        None => Ok(()),
                    };
                }
                request = read_request(&mut self.stream, &mut self.decoder) => request,
                Some(event) = self.events.receive() => {
                    self.handle_event(event).await?;
                    continue;
                }
            };
            // <llm-prose>
            // We handle queued events before answering so the client receives every
            // message queued when it sent the request before reading the answer. We do
            // this even at EOF because the client may still be reading.
            // </llm-prose>
            self.handle_waiting_events().await?;
            match request {
                Ok(Some(request)) => self.answer(request).await?,
                Ok(None) => return Ok(()),
                Err(ReadError::Io(error)) => {
                    debug!("reading a request failed: {error}");
                    return Ok(());
                }
                Err(error) => {
                    self.encoding = self.decoder.encoding().unwrap_or(self.encoding);
                    warn!("invalid data from client: {error}");
                    let message = response([("error", Value::Text(error.to_string()))]);
                    return self.send(Value::Object(message)).await;
                }
            }
        }
    }

    async fn answer(&mut self, request: Message) -> io::Result<()> {
        let Message { value, duplicate_key, encoding } = request;
        self.encoding = encoding;
        self.session.caller.accepted = encoding.accepted_strings();
        self.session.duplicate_key = duplicate_key;
        let command = self.session.answer(&value);
        let reply = watch_client(&self.stream, &self.disconnected, command).await;
        let was_large = is_large(&value);
        self.had_large_message |= was_large;
        drop(value);
        if was_large {
            block_in_place(heap::release);
        }
        match reply {
            Reply::Messages(messages) => self.send_all(messages).await,
            Reply::Encoded(message) => {
                let is_large = message.len() >= heap::LARGE_LEN;
                self.had_large_message |= is_large;
                self.write(message, is_large).await
            }
        }
    }

    // <llm-prose>
    /// Drains only the events already queued, because newly arriving ones could otherwise
    /// prevent this from returning.
    // </llm-prose>
    async fn handle_waiting_events(&mut self) -> io::Result<()> {
        for _ in 0..self.events.len() {
            let Some(event) = self.events.receive().await else { break };
            self.handle_event(event).await?;
        }
        Ok(())
    }

    async fn handle_event(&mut self, event: SessionEvent) -> io::Result<()> {
        let handled = self.session.handle_event(event);
        let messages = watch_client(&self.stream, &self.disconnected, handled).await;
        self.send_all(messages).await
    }

    async fn send_all(&mut self, messages: Vec<Object>) -> io::Result<()> {
        for message in messages {
            self.send(Value::Object(message)).await?;
        }
        Ok(())
    }

    // <llm-prose>
    /// On error, the client may have received a partial message, so the connection must
    /// end.
    // </llm-prose>
    async fn send(&mut self, message: Value) -> io::Result<()> {
        let is_large = is_large(&message);
        self.had_large_message |= is_large;
        // <llm-prose>
        // Writing to a slow client can take a long time, so we drop `message` before
        // writing.
        // </llm-prose>
        let encode = || encode_message(&message, self.encoding);
        let bytes = if is_large { block_in_place(encode) } else { encode() }?;
        drop(message);
        self.write(bytes, is_large).await
    }

    async fn write(&self, bytes: Vec<u8>, is_large: bool) -> io::Result<()> {
        let write = write_all(&self.stream, &bytes);
        let written = self.disconnected.run_until_cancelled(write).await;
        drop(bytes);
        if is_large {
            block_in_place(heap::release);
        }
        written.unwrap_or_else(|| Err(io::ErrorKind::ConnectionAborted.into()))
    }
}

fn is_large(message: &Value) -> bool {
    message.memory_size() >= heap::LARGE_LEN
}

// <llm-prose>
/// Returns `None` if the client closed the connection between requests.
///
/// Dropping this future loses no bytes because every byte read is stored in `decoder`.
// </llm-prose>
async fn read_request(
    stream: &mut Stream,
    decoder: &mut MessageDecoder,
) -> Result<Option<Message>, ReadError> {
    loop {
        let decoded = if decoder.len() >= heap::LARGE_LEN {
            block_in_place(|| decoder.decode())
        } else {
            decoder.decode()
        };
        if let Some(message) = decoded? {
            return Ok(Some(message));
        }
        // <llm-prose>
        // `fill` allocates, so we wait until data is ready before calling it.
        // </llm-prose>
        stream.readable().await?;
        let read = poll_fn(|cx| {
            match decoder.fill(|buffer| read_now(stream, cx, buffer)) {
                // <llm-prose>
                // We must yield rather than retry here. Tokio also returns `Pending` when
                // the task's budget runs out while leaving the stream readable, so
                // `readable` would return immediately and the loop would never yield.
                // </llm-prose>
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Poll::Pending,
                result => Poll::Ready(result),
            }
        });
        match read.await {
            Ok(0) => return decoder.finish().map(|()| None),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

// <llm-prose>
/// Uses `poll_read` instead of `try_read` because only `poll_read` clears Tokio's
/// readiness after a read that doesn't fill the buffer. Without that, `client_left` would
/// think something happened on the connection.
// </llm-prose>
fn read_now(
    stream: &mut Stream,
    cx: &mut Context<'_>,
    buffer: &mut [u8],
) -> io::Result<usize> {
    let mut buffer = ReadBuf::new(buffer);
    match Pin::new(stream).poll_read(cx, &mut buffer) {
        Poll::Ready(read) => read.map(|()| buffer.filled().len()),
        Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
    }
}

async fn write_all(stream: &Stream, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        stream.writable().await?;
        match stream.try_write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(error)
                if [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted]
                    .contains(&error.kind()) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

// <llm-prose>
/// Awaits `work` to completion and cancels `disconnected` if the client leaves first.
///
/// We never drop `work` because a program can send `watch-del` and exit without reading
/// the answer. Operations that should stop early must check `disconnected` themselves.
// </llm-prose>
async fn watch_client<F: Future>(
    stream: &Stream,
    disconnected: &CancellationToken,
    work: F,
) -> F::Output {
    let mut work = pin!(work);
    select! {
        biased;
        output = &mut work => return output,
        () = client_left(stream) => disconnected.cancel(),
    }
    work.await
}

async fn client_left(stream: &Stream) {
    // <llm-prose>
    // We poll with a timer only when we have to, because a timer per waiting subscription
    // would keep an idle daemon busy. `readable` normally wakes when the client leaves,
    // but it also wakes if the client sends data or stops sending, which forces us to
    // poll.
    //
    // The initial `has_left` check catches a client that has already left, which
    // `readable` may miss.
    // </llm-prose>
    if has_left(stream) {
        return;
    }
    let _ = stream.readable().await;
    while !has_left(stream) {
        sleep(LEFT_CHECK_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::pair;
    #[cfg(unix)]
    use rustix::net::sockopt::set_socket_send_buffer_size;
    use std::{sync::mpsc, thread};
    #[cfg(unix)]
    use tokio::time::Instant;
    use tokio::{
        io::AsyncWriteExt,
        runtime::Builder,
        task::coop::{consume_budget, has_budget_remaining},
        time::timeout,
    };

    // <llm-prose>
    // After a task exhausts its Tokio budget, reads return `Pending` until it yields. If
    // `read_request` retried instead of yielding, polling `request` would never return,
    // so we run the test on another thread with a timeout.
    // </llm-prose>
    #[test]
    fn a_request_is_read_although_the_task_has_to_yield_first() {
        let (sender, result) = mpsc::channel();
        thread::spawn(move || {
            let runtime = Builder::new_current_thread().enable_all().build();
            let runtime = runtime.expect("the runtime can start");
            let _ = sender.send(runtime.block_on(read_after_the_budget_is_used_up()));
        });
        let request = result.recv_timeout(Duration::from_secs(60));
        assert_eq!(request, Ok(Some(Value::Array(Vec::new()))));
    }

    async fn read_after_the_budget_is_used_up() -> Option<Value> {
        let (mut stream, mut client) = pair().await;
        client.write_all(b"[]\n").await.expect("request sent");
        stream.readable().await.expect("the request has arrived");
        let mut decoder = MessageDecoder::new(Sender::Client);
        let mut request = pin!(read_request(&mut stream, &mut decoder));
        poll_fn(|cx| {
            while has_budget_remaining() {
                assert!(pin!(consume_budget()).poll(cx).is_ready());
            }
            assert!(request.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        request.await.expect("the request is valid").map(|request| request.value)
    }

    #[tokio::test]
    async fn a_command_is_cancelled_if_its_client_leaves() {
        let (stream, client) = pair().await;
        // <llm-prose>
        // We leave unread data in the buffer when the client disconnects. Mio reads 4 KiB
        // ahead on Windows so we write more than that, and on Unix `try_write` writes
        // only what fits in the socket buffer (small on macOS) because nobody is reading.
        // </llm-prose>
        client.writable().await.expect("the client is connected");
        client.try_write(&[b' '; 50_000]).expect("a part of the requests is sent");
        leave_during_a_command(stream, client).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_client_that_leaves_with_a_full_buffer_is_noticed() {
        for has_small_buffer in [true, false] {
            let (stream, client) = pair().await;
            if has_small_buffer {
                set_socket_send_buffer_size(&client, 4096).expect("size set");
            }
            client.writable().await.expect("the client is connected");
            let full = loop {
                if let Err(error) = client.try_write(&[b' '; 1000]) {
                    break error;
                }
            };
            assert_eq!(full.kind(), io::ErrorKind::WouldBlock);
            assert!(!has_left(&stream), "the client is still there");
            leave_during_a_command(stream, client).await;
        }
    }

    #[tokio::test]
    async fn a_client_that_leaves_without_unread_requests_is_noticed() {
        let (mut stream, mut client) = pair().await;
        client.write_all(b"[]\n").await.expect("request sent");
        let mut decoder = MessageDecoder::new(Sender::Client);
        let request = read_request(&mut stream, &mut decoder).await;
        assert!(request.expect("the request is valid").is_some());
        leave_during_a_command(stream, client).await;
    }

    async fn leave_during_a_command<C>(stream: Stream, client: C) {
        let disconnected = CancellationToken::new();
        let command = async {
            drop(client);
            disconnected.cancelled().await;
        };
        let watched = watch_client(&stream, &disconnected, command);
        timeout(Duration::from_secs(60), watched).await.expect("the command is told");
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_client_that_waits_doesnt_wake_the_daemon() {
        let (stream, _client) = pair().await;
        let mut left = pin!(client_left(&stream));
        let mut polls = 0;
        let counted = poll_fn(|cx| {
            polls += 1;
            left.as_mut().poll(cx)
        });
        let hour = Duration::from_secs(3600);
        timeout(hour, counted).await.expect_err("the client is there");
        assert_eq!(polls, 2, "the first poll, and the one at the timeout");
    }

    // <llm-prose>
    // With Tokio's clock paused, `elapsed` becomes non-zero if `client_left` has to wait
    // on its timer. On Windows, it takes a moment to learn that the client left, so Tokio
    // can advance the clock before then.
    // </llm-prose>
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_client_that_leaves_is_noticed_at_once() {
        let (mut stream, mut client) = pair().await;
        client.write_all(b"[]\n").await.expect("request sent");
        let mut decoder = MessageDecoder::new(Sender::Client);
        let request = read_request(&mut stream, &mut decoder).await;
        assert!(request.expect("the request is valid").is_some());
        let mut left = pin!(client_left(&stream));
        timeout(Duration::ZERO, &mut left).await.expect_err("the client is there");
        let started = Instant::now();
        drop(client);
        timeout(Duration::from_secs(60), left).await.expect("the client has left");
        assert_eq!(started.elapsed(), Duration::ZERO);
    }
}
