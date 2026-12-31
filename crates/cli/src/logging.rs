// SPDX-License-Identifier: MPL-2.0

use crate::{
    events::{EventSender, SessionEvent},
    peer::ClientId,
    value::{Value, object},
};
use jiff::Timestamp;
use std::{
    cmp,
    collections::BTreeMap,
    fmt::{Debug, Write as _},
    future::pending,
    io::{self, Write as _},
    mem,
    num::ParseIntError,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::Handle,
    select,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    task::{JoinSet, block_in_place},
};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id},
    subscriber::set_global_default,
};
use tracing_subscriber::{
    layer::{Context, Layer, SubscriberExt},
    registry::LookupSpan,
};
use watchy::mailbox::{Inbox, ask, mailbox};

// <llm-prose>
/// This must be larger than the longest log line, because the `log` command can produce
/// one about as long as a request (32 MiB).
// </llm-prose>
const MAX_UNHANDLED_BYTES: usize = 64 * 1024 * 1024;
const MAX_UNWRITTEN_BYTES: usize = 16 * 1024 * 1024;
pub const FINISH_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Error,
    Debug,
}

impl Level {
    // <llm-prose>
    /// Watchman logs normal events, such as startup, at the `error` level, which is why
    /// `INFO` maps to `Error`.
    // </llm-prose>
    fn new(metadata: &Metadata<'_>) -> Self {
        if *metadata.level() <= tracing::Level::INFO { Self::Error } else { Self::Debug }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Debug => "debug",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Threshold {
    Off,
    #[default]
    Errors,
    Everything,
}

impl Threshold {
    fn includes(self, level: Level) -> bool {
        match (self, level) {
            (Self::Off, Level::Error | Level::Debug) | (Self::Errors, Level::Debug) => {
                false
            }
            (Self::Errors, Level::Error)
            | (Self::Everything, Level::Error | Level::Debug) => true,
        }
    }

    // <llm-prose>
    /// Negative numbers are Watchman's `fatal` and `abort` levels, so they map to
    /// `Errors`.
    // </llm-prose>
    pub fn from_number(text: &str) -> Result<Self, ParseIntError> {
        Ok(match text.parse::<i32>()? {
            0 => Self::Off,
            2.. => Self::Everything,
            _ => Self::Errors,
        })
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "off" => Some(Self::Off),
            "error" | "fatal" | "abort" => Some(Self::Errors),
            "debug" => Some(Self::Everything),
            _ => None,
        }
    }

    pub fn number(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Errors => 1,
            Self::Everything => 2,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogOutput {
    stderr: Threshold,
    log: Arc<OnceLock<Log>>,
}

impl LogOutput {
    pub fn install(stderr: Threshold) -> Self {
        let output = Self { stderr, log: Arc::default() };
        set_global_default(tracing_subscriber::registry().with(output.clone()))
            .expect("the subscriber is only set here, once");
        output
    }

    pub fn send_to(&self, log: Log) {
        self.log.set(log).expect("the log is started once");
    }

    // <llm-prose>
    /// Flushes pending log lines, waiting at most `limit`. Call this before exiting.
    // </llm-prose>
    pub fn finish(&self, limit: Duration) {
        if let Some(log) = self.log.get() {
            log.finish(limit);
        }
    }

    fn wants(&self, level: Level) -> bool {
        let threshold = self.log.get().map_or(self.stderr, |log| *log.wanted.borrow());
        threshold.includes(level)
    }

    fn write(&self, level: Level, line: String) {
        match self.log.get() {
            Some(log) => log.write(level, line),
            None => write_to_stderr(&line),
        }
    }
}

impl<S> Layer<S> for LogOutput
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let mut label = FieldText::new("label");
        attributes.record(&mut label);
        if let Some(label) = label.text {
            let span = context.span(id).expect("the registry has every new span");
            span.extensions_mut().insert(SpanLabel(label));
        }
    }

    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        let level = Level::new(event.metadata());
        if !self.wants(level) {
            return;
        }
        let mut message = FieldText::new("message");
        event.record(&mut message);
        let label = context.event_scope(event).into_iter().flatten().find_map(|span| {
            span.extensions().get().map(|SpanLabel(label)| label.clone())
        });
        let line = format_line(
            SystemTime::now(),
            label.as_deref().unwrap_or_default(),
            message.text.as_deref().unwrap_or_default(),
        );
        self.write(level, line);
    }
}

struct SpanLabel(String);

struct FieldText {
    name: &'static str,
    text: Option<String>,
}

impl FieldText {
    fn new(name: &'static str) -> Self {
        Self { name, text: None }
    }
}

impl Visit for FieldText {
    fn record_str(&mut self, field: &Field, value: &str) {
        // <llm-prose>
        // The default `Visit::record_str` would wrap the string in quotes.
        // </llm-prose>
        self.record_debug(field, &format_args!("{value}"));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == self.name {
            self.text = Some(format!("{value:?}"));
        }
    }
}

pub fn print_line(label: &str, message: &str) {
    write_to_stderr(&format_line(SystemTime::now(), label, message));
}

fn format_line(now: SystemTime, label: &str, message: &str) -> String {
    let time = Timestamp::try_from(now).unwrap_or(Timestamp::MAX);
    format!("{time:.3}: [{label}] {}\n", message.trim_end())
}

fn write_to_stderr(text: &str) {
    let _ = io::stderr().write_all(text.as_bytes());
}

#[derive(Clone, Debug)]
pub struct Log {
    messages: mpsc::UnboundedSender<Message>,
    wanted: watch::Receiver<Threshold>,
    room: Arc<Semaphore>,
    lost_lines: Arc<AtomicU64>,
}

impl Log {
    pub fn start(runtime: &Handle, stderr: Threshold) -> Self {
        let (log, task) = Self::new(stderr);
        runtime.spawn(task.run());
        log
    }

    fn new(stderr: Threshold) -> (Self, LogTask) {
        let (sender, inbox) = mailbox();
        let (wanted_sender, wanted) = watch::channel(stderr);
        let log = Self {
            messages: sender,
            wanted,
            room: Arc::new(Semaphore::new(MAX_UNHANDLED_BYTES)),
            lost_lines: Arc::default(),
        };
        let task = LogTask {
            inbox,
            wanted: wanted_sender,
            stderr_threshold: stderr,
            stderr: StderrQueue::default(),
            subscribers: BTreeMap::new(),
            finishing: Vec::new(),
        };
        (log, task)
    }

    // <llm-prose>
    /// Once this returns, every line logged afterward uses the new threshold.
    // </llm-prose>
    pub async fn set_stderr_threshold(&self, threshold: Threshold) {
        let message = |done| Message::SetStderrThreshold { threshold, done };
        let _ = ask(&self.messages, message).await;
    }

    // <llm-prose>
    /// Once this returns, the client receives every line logged afterward that
    /// `threshold` includes.
    // </llm-prose>
    pub async fn subscribe(
        &self,
        client: ClientId,
        threshold: Threshold,
        events: EventSender,
    ) {
        let subscriber = LogSubscriber { threshold, events };
        let message = |done| Message::Subscribe { client, subscriber, done };
        let _ = ask(&self.messages, message).await;
    }

    // <llm-prose>
    /// Once this returns, every matching line logged before the call is in the client's
    /// queue, and no more will be added.
    // </llm-prose>
    pub async fn unsubscribe(&self, client: ClientId) {
        let _ = ask(&self.messages, |done| Message::Unsubscribe { client, done }).await;
    }

    pub fn forget(&self, client: ClientId) {
        let (done, _) = oneshot::channel();
        let _ = self.messages.send(Message::Unsubscribe { client, done });
    }

    fn finish(&self, limit: Duration) {
        let (done, finished) = std_mpsc::sync_channel(1);
        let _ = self.messages.send(Message::Finish { done });
        // <llm-prose>
        // The panic hook can call this on a Tokio worker thread where `LogTask` may be
        // waiting to run. Using `block_in_place` moves the thread's tasks to another
        // worker.
        // </llm-prose>
        let _ = block_in_place(|| finished.recv_timeout(limit));
    }

    // <llm-prose>
    /// Calls `finish`, then writes one final line from this thread because `LogTask` uses
    /// the blocking pool and all of its threads may be blocked.
    // </llm-prose>
    pub fn finish_with(&self, label: &str, message: &str) {
        self.finish(FINISH_TIMEOUT);
        if self.wanted.borrow().includes(Level::Error) {
            block_in_place(|| print_line(label, message));
        }
    }

    fn write(&self, level: Level, line: String) {
        let room = u32::try_from(line.len())
            .ok()
            .and_then(|len| self.room.clone().try_acquire_many_owned(len).ok());
        let Some(room) = room else {
            self.lost_lines.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let text = match self.lost_lines.swap(0, Ordering::Relaxed) {
            0 => line,
            lost => format!(
                "{lost} log lines are missing here, because they came too fast\n{line}"
            ),
        };
        let _ = self.messages.send(Message::Line { level, text, _room: room });
    }
}

enum Message {
    Line { level: Level, text: String, _room: OwnedSemaphorePermit },
    SetStderrThreshold { threshold: Threshold, done: oneshot::Sender<()> },
    Subscribe { client: ClientId, subscriber: LogSubscriber, done: oneshot::Sender<()> },
    Unsubscribe { client: ClientId, done: oneshot::Sender<()> },
    Finish { done: std_mpsc::SyncSender<()> },
}

struct LogSubscriber {
    threshold: Threshold,
    events: EventSender,
}

struct LogTask {
    inbox: Inbox<Message>,
    wanted: watch::Sender<Threshold>,
    stderr_threshold: Threshold,
    stderr: StderrQueue,
    subscribers: BTreeMap<ClientId, LogSubscriber>,
    finishing: Vec<std_mpsc::SyncSender<()>>,
}

impl LogTask {
    async fn run(mut self) {
        loop {
            select! {
                message = self.inbox.recv() => match message {
                    Some(message) => self.handle(message),
                    None => return,
                },
                () = self.stderr.finish_write() => {}
            }
            if self.stderr.is_empty() {
                for done in self.finishing.drain(..) {
                    let _ = done.send(());
                }
            }
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Line { level, text, _room } => self.pass_on(level, &text),
            Message::SetStderrThreshold { threshold, done } => {
                self.stderr_threshold = threshold;
                self.update_wanted();
                let _ = done.send(());
            }
            Message::Subscribe { client, subscriber, done } => {
                self.subscribers.insert(client, subscriber);
                self.update_wanted();
                let _ = done.send(());
            }
            Message::Unsubscribe { client, done } => {
                self.subscribers.remove(&client);
                self.update_wanted();
                let _ = done.send(());
            }
            Message::Finish { done } => self.finishing.push(done),
        }
    }

    fn pass_on(&mut self, level: Level, line: &str) {
        self.subscribers.retain(|_, subscriber| {
            if !subscriber.threshold.includes(level) {
                return true;
            }
            let line = SessionEvent::Log(object([
                ("level", Value::text(level.label())),
                ("log", Value::text(line)),
                ("unilateral", Value::Bool(true)),
            ]));
            subscriber.events.send(line).is_ok()
        });
        if self.stderr_threshold.includes(level) {
            self.stderr.push(line);
        }
    }

    fn update_wanted(&self) {
        let thresholds = self.subscribers.values().map(|subscriber| subscriber.threshold);
        self.wanted.send_replace(thresholds.fold(self.stderr_threshold, cmp::max));
    }
}

// <llm-prose>
/// Queues stderr writes onto Tokio's blocking pool, because writing can block (for
/// example, on a full pipe with no reader).
// </llm-prose>
#[derive(Default)]
struct StderrQueue {
    waiting: String,
    // <llm-prose>
    /// At most one write runs at a time so lines stay in order.
    // </llm-prose>
    write: JoinSet<()>,
    writing_bytes: usize,
    lost_lines: u64,
}

impl StderrQueue {
    fn push(&mut self, line: &str) {
        if self.writing_bytes + self.waiting.len() + line.len() > MAX_UNWRITTEN_BYTES {
            self.lost_lines += 1;
            return;
        }
        let lost = mem::take(&mut self.lost_lines);
        if lost > 0 {
            writeln!(
                self.waiting,
                "{lost} log lines are missing here, because stderr wasn't read"
            )
            .expect("a String accepts all writes");
        }
        self.waiting.push_str(line);
        if self.write.is_empty() {
            self.start_write();
        }
    }

    fn start_write(&mut self) {
        let text = mem::take(&mut self.waiting);
        self.writing_bytes = text.len();
        self.write.spawn_blocking(move || write_to_stderr(&text));
    }

    async fn finish_write(&mut self) {
        if self.write.join_next().await.is_none() {
            return pending().await;
        }
        self.writing_bytes = 0;
        if !self.waiting.is_empty() {
            self.start_write();
        }
    }

    fn is_empty(&self) -> bool {
        self.write.is_empty()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn a_line_can_be_logged_at_any_time() {
        let day = Duration::from_secs(24 * 60 * 60);
        let ten_thousand_years = 10_000 * 366 * day;
        for (now, expected) in [
            (UNIX_EPOCH - day, "1969-12-31T00:00:00.000Z"),
            (UNIX_EPOCH + day - Duration::from_nanos(1), "1970-01-01T23:59:59.999Z"),
            (UNIX_EPOCH + day, "1970-01-02T00:00:00.000Z"),
            (UNIX_EPOCH + ten_thousand_years, "9999-12-30T22:00:00.999Z"),
        ] {
            let line = format_line(now, "label", "message\n");
            assert_eq!(line, format!("{expected}: [label] message\n"));
        }
    }

    #[test]
    fn lines_that_come_too_fast_are_counted() {
        let (log, mut task) = Log::new(Threshold::Errors);
        let mut receive = || match task.inbox.try_recv() {
            Some(Message::Line { text, .. }) => Some(text),
            Some(_) | None => None,
        };
        let half = "x".repeat(MAX_UNHANDLED_BYTES / 2);
        for line in [&half, &half, "lost", "lost too"] {
            log.write(Level::Error, line.to_owned());
        }
        assert!(receive() == Some(half.clone()), "the first line fits");
        log.write(Level::Error, "after".to_owned());
        assert!(receive() == Some(half), "the second line fits");
        let expected = "2 log lines are missing here, because they came too fast\nafter";
        assert_eq!(receive().as_deref(), Some(expected));
        assert_eq!(receive(), None);
    }
}
