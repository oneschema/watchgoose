// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! This test starts and ends watches, handles, calls, the callback, and the runtime in
//! random orders.
//!
//! Everything runs on one thread and polls futures manually so failures can be reproduced
//! and shrunk. The test checks these invariants:
//!
//! - Once the runtime is idle, every call has returned except calls waiting for a change.
//! - Once the runtime has shut down and the callback has returned, every call has
//!   returned.
//! - `roots` lists exactly the opened roots that have neither crashed nor been unwatched.
//! - After `unwatch` returns `Ok`, that watch's callback isn't running and is never
//!   called again.
//! - Calls fail only with errors that apply (for example, `Unwatched` only if `unwatch`
//!   was called for that root).
// </llm-prose>

use crate::helpers::{PATIENCE, test_dir};
use gander::{
    EndReason, Error, HiddenPaths, Ignore, LocalGander, LocalRoot, Query, SyncMode,
    Visibility, Wait, WatchOptions, WatchedFile,
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::BTreeSet,
    fmt, fs, mem,
    panic::resume_unwind,
    path::PathBuf,
    pin::{Pin, pin},
    process::abort,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    runtime::{Builder, Handle, Runtime},
    select,
    sync::Notify,
    task::yield_now,
    time::sleep,
};
use watchgoose_sys::ResolvedRoot;

const CASES: u64 = if cfg!(target_os = "linux") { 1000 } else { 100 };
const MOST_STEPS: u8 = 40;
// <llm-prose>
/// We send more calls than a root's task takes from its mailbox at once.
// </llm-prose>
const BURST: usize = 20;

// --- The callback ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finish {
    Normally,
    WithPanic,
}

#[derive(Default)]
enum GateState {
    #[default]
    Open,
    Armed,
    Holds,
    Released(Finish),
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
    reached: Notify,
}

impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().expect("nothing panics with this lock")
    }

    fn arm(&self) {
        let mut state = self.state();
        if let GateState::Open = *state {
            *state = GateState::Armed;
        }
    }

    fn holds(&self) -> bool {
        match *self.state() {
            GateState::Holds => true,
            GateState::Open | GateState::Armed | GateState::Released(_) => false,
        }
    }

    fn release(&self, finish: Finish) -> bool {
        let mut state = self.state();
        match *state {
            GateState::Holds => {
                *state = GateState::Released(finish);
                self.changed.notify_all();
                while let GateState::Released(_) = *state {
                    state =
                        self.changed.wait(state).expect("nothing panics with this lock");
                }
                true
            }
            GateState::Armed => {
                *state = GateState::Open;
                false
            }
            GateState::Open | GateState::Released(_) => false,
        }
    }

    fn pass(&self) -> Finish {
        let mut state = self.state();
        let GateState::Armed = *state else { return Finish::Normally };
        *state = GateState::Holds;
        self.reached.notify_one();
        loop {
            state = self.changed.wait(state).expect("nothing panics with this lock");
            if let GateState::Released(finish) = *state {
                *state = GateState::Open;
                self.changed.notify_all();
                return finish;
            }
        }
    }
}

#[derive(Default)]
struct Callback {
    root: PathBuf,
    // <llm-prose>
    /// Gander first invokes the callback for the root itself while opening it.
    // </llm-prose>
    was_called: AtomicBool,
    has_panicked: AtomicBool,
    unwatch_was_called: AtomicBool,
    running: AtomicUsize,
    has_ended: AtomicBool,
    was_called_after_the_end: AtomicBool,
}

impl Callback {
    fn is_of_live_root(&self) -> bool {
        self.was_called.load(Ordering::SeqCst)
            && !self.has_panicked.load(Ordering::SeqCst)
            && !self.unwatch_was_called.load(Ordering::SeqCst)
    }
}

struct Running<'a>(&'a Callback);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

fn hidden_paths(callback: Arc<Callback>, gate: Arc<Gate>) -> HiddenPaths {
    HiddenPaths::new(move |_| {
        callback.running.fetch_add(1, Ordering::SeqCst);
        let _running = Running(&callback);
        callback.was_called.store(true, Ordering::SeqCst);
        if callback.has_ended.load(Ordering::SeqCst) {
            callback.was_called_after_the_end.store(true, Ordering::SeqCst);
        }
        if gate.pass() == Finish::WithPanic {
            callback.has_panicked.store(true, Ordering::SeqCst);
            resume_unwind(Box::new("this test wants a crash"));
        }
        Visibility::Reported
    })
}

// --- Calls ---

#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

enum Outcome {
    Nothing,
    Root(Root),
    File(WatchedFile),
    Unwatched(Arc<Callback>),
}

type CallFuture = Pin<Box<dyn Future<Output = Result<Outcome, Error>>>>;

struct Call {
    name: &'static str,
    waits: bool,
    future: CallFuture,
    woken: Arc<Woken>,
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

#[derive(Clone)]
struct Root {
    handle: LocalRoot,
    callback: Option<Arc<Callback>>,
}

// --- The model ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Watch,
    AskGander,
    AskRoot,
    AskFile,
    AskOften,
    PollCall,
    DropCall,
    RunBriefly,
    RunUntilIdle,
    DropHandle,
    HoldCallback,
    ReleaseCallback(Finish),
    Unwatch,
    DropNextDuringSync,
    ShutDown,
}

impl Step {
    fn draw(tc: &TestCase) -> Self {
        match tc.draw(gs::integers::<u8>().max_value(26)) {
            0 => Self::Watch,
            1 => Self::AskGander,
            2..=5 => Self::AskRoot,
            6 => Self::AskFile,
            7 => Self::AskOften,
            8 | 9 => Self::PollCall,
            10 => Self::DropCall,
            11 | 12 => Self::RunBriefly,
            13..=15 => Self::RunUntilIdle,
            16 => Self::DropHandle,
            17..=19 => Self::HoldCallback,
            20 => Self::ReleaseCallback(Finish::Normally),
            21 => Self::ReleaseCallback(Finish::WithPanic),
            22 | 23 => Self::Unwatch,
            24 | 25 => Self::DropNextDuringSync,
            _ => Self::ShutDown,
        }
    }
}

type Steps = Arc<Mutex<Vec<String>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shutdown {
    Waits,
    InBackground,
}

struct Model {
    dirs: [TempDir; 2],
    gate: Arc<Gate>,
    runtime: Option<Runtime>,
    handle: Handle,
    gander: Option<LocalGander>,
    roots: Vec<Root>,
    files: Vec<WatchedFile>,
    calls: Vec<Call>,
    callbacks: Vec<Arc<Callback>>,
    can_have_crashed: bool,
    unwatched: BTreeSet<PathBuf>,
    jobs: Option<mpsc::Receiver<()>>,
    writes: usize,
    steps: Steps,
}

impl Model {
    fn new(steps: Steps) -> Self {
        let mut builder = Builder::new_current_thread();
        // <llm-prose>
        // One blocking thread keeps jobs in order and stops other jobs from running while
        // the gate holds the callback.
        // </llm-prose>
        let builder = builder.enable_all().start_paused(true).max_blocking_threads(1);
        let runtime = builder.build().expect("runtime created");
        let handle = runtime.handle().clone();
        let gander = {
            let _entered = handle.enter();
            LocalGander::new()
        };
        let dirs = [(); 2].map(|()| test_dir());
        for dir in &dirs {
            fs::write(dir.path().join("file"), "").expect("file written");
        }
        Self {
            dirs,
            gate: Arc::default(),
            runtime: Some(runtime),
            handle,
            gander: Some(gander),
            roots: Vec::new(),
            files: Vec::new(),
            calls: Vec::new(),
            callbacks: Vec::new(),
            can_have_crashed: false,
            unwatched: BTreeSet::new(),
            jobs: None,
            writes: 0,
            steps,
        }
    }

    fn step(&mut self, tc: &TestCase) {
        let step = Step::draw(tc);
        self.note(tc, format!("{step:?}, with these calls: {:?}", self.calls));
        match step {
            Step::Watch => self.watch(tc),
            Step::AskGander => self.start_on_gander(tc),
            Step::AskRoot => self.start_on_root(tc),
            Step::AskFile => self.start_on_file(tc),
            Step::AskOften => self.start_burst(tc),
            Step::PollCall => self.poll_one(tc),
            Step::DropCall => self.drop_call(tc),
            Step::RunBriefly => self.run_briefly(tc),
            Step::RunUntilIdle => self.run_until_idle(),
            Step::DropHandle => self.drop_handle(tc),
            Step::HoldCallback => {
                self.gate.arm();
                self.write();
            }
            Step::ReleaseCallback(finish) => self.release(finish),
            Step::Unwatch => self.unwatch(tc),
            Step::DropNextDuringSync => self.drop_next_during_sync(tc),
            Step::ShutDown => self.shut_down(tc),
        }
    }

    fn note(&self, tc: &TestCase, step: String) {
        tc.note(&step);
        self.steps.lock().expect("no panic").push(step);
    }

    fn start_burst(&mut self, tc: &TestCase) {
        let Some(root) = draw_from(tc, &self.roots) else { return };
        for _ in 0..BURST {
            let handle = root.handle.clone();
            self.start("stats", false, async move { handle.stats().await });
        }
    }

    fn drop_call(&mut self, tc: &TestCase) {
        if !self.calls.is_empty() {
            drop(self.calls.swap_remove(draw_index(tc, self.calls.len())));
        }
    }

    fn drop_handle(&mut self, tc: &TestCase) {
        if !self.roots.is_empty() {
            drop(self.roots.swap_remove(draw_index(tc, self.roots.len())));
        } else if !self.files.is_empty() {
            drop(self.files.swap_remove(draw_index(tc, self.files.len())));
        }
        if tc.draw(gs::integers::<u8>().max_value(3)) == 0 {
            self.gander = None;
        }
    }

    fn run_briefly(&mut self, tc: &TestCase) {
        let turns = tc.draw(gs::integers::<u8>().max_value(6));
        if let Some(runtime) = &self.runtime {
            runtime.block_on(async {
                for _ in 0..turns {
                    yield_now().await;
                }
            });
        }
    }

    // --- Starting calls ---

    fn start<T, F>(&mut self, name: &'static str, waits: bool, call: F)
    where
        F: Future<Output = Result<T, Error>> + 'static,
    {
        self.start_with(name, waits, async move { call.await.map(|_| Outcome::Nothing) });
    }

    fn start_with<F>(&mut self, name: &'static str, waits: bool, call: F)
    where
        F: Future<Output = Result<Outcome, Error>> + 'static,
    {
        let woken = Arc::new(Woken(AtomicBool::new(true)));
        self.calls.push(Call { name, waits, future: Box::pin(call), woken });
    }

    fn watch(&mut self, tc: &TestCase) {
        let Some(gander) = self.gander.clone() else { return };
        let dir = self.dirs[draw_index(tc, 2)].path().to_owned();
        let root = ResolvedRoot::new(&dir).expect("the directory is there");
        let root = root.as_path().to_owned();
        let callback = Arc::new(Callback { root, ..Callback::default() });
        self.callbacks.push(callback.clone());
        let hidden = hidden_paths(callback.clone(), self.gate.clone());
        self.start_with("watch", false, async move {
            let options = WatchOptions {
                ignore: Ignore::Function(hidden),
                ..WatchOptions::default()
            };
            let handle = gander.watch_with(dir, options).await?;
            Ok(Outcome::Root(Root { handle, callback: Some(callback) }))
        });
    }

    fn start_on_gander(&mut self, tc: &TestCase) {
        let Some(gander) = self.gander.clone() else { return };
        let dir: PathBuf = self.dirs[draw_index(tc, 2)].path().to_owned();
        match tc.draw(gs::integers::<u8>().max_value(2)) {
            0 => self.start("roots", false, async move { gander.roots().await }),
            1 => self.start_with("watch_entries", false, async move {
                let handle = gander.watch_entries(dir).await?;
                Ok(Outcome::Root(Root { handle, callback: None }))
            }),
            _ => self.watch_file(tc),
        }
    }

    fn watch_file(&mut self, tc: &TestCase) {
        let Some(gander) = self.gander.clone() else { return };
        let path = self.dirs[draw_index(tc, 2)].path().join("file");
        self.start_with("watch_file", false, async move {
            gander.watch_file(path).await.map(Outcome::File)
        });
    }

    fn start_on_root(&mut self, tc: &TestCase) {
        let Some(Root { handle, .. }) = draw_from(tc, &self.roots) else { return };
        match tc.draw(gs::integers::<u8>().max_value(6)) {
            0 | 1 => {
                self.start(
                    "query",
                    false,
                    async move { handle.query(Query::default()).await },
                )
            }
            2 => self.start("sync", false, async move {
                handle.sync(SyncMode::Events, None).await
            }),
            3 => {
                let Ok(view) = handle.view() else { return };
                let after = view.clock();
                self.start("wait", true, async move {
                    let wait = Wait { after, settle: Duration::MAX, timeout: None };
                    handle.wait(wait).await
                });
            }
            4 => self.start("subscription", true, async move {
                let mut results = handle.subscribe(Query::default(), Duration::ZERO);
                drop(handle);
                results.next().await?;
                results.next().await
            }),
            5 => self.start("forget_deleted", false, async move {
                handle.forget_deleted(Duration::ZERO).await
            }),
            _ => self.unwatch(tc),
        }
    }

    fn unwatch(&mut self, tc: &TestCase) {
        if let Some(root) = draw_from(tc, &self.roots) {
            self.start_unwatch(root);
        }
    }

    fn start_unwatch(&mut self, Root { handle, callback }: Root) {
        self.unwatched.insert(handle.path().to_owned());
        self.start_with("unwatch", false, async move {
            if let Some(callback) = &callback {
                callback.unwatch_was_called.store(true, Ordering::SeqCst);
            }
            handle.unwatch().await?;
            Ok(callback.map_or(Outcome::Nothing, Outcome::Unwatched))
        });
    }

    fn start_on_file(&mut self, tc: &TestCase) {
        let Some(file) = draw_from(tc, &self.files) else { return self.watch_file(tc) };
        if tc.draw(gs::booleans()) {
            self.start("query of a file", false, async move { file.query().await });
        } else {
            let settles = vec![Duration::ZERO, Duration::MAX];
            let settle = tc.draw(gs::sampled_from(settles));
            self.start("subscription of a file", true, async move {
                let mut results = file.subscribe(settle);
                drop(file);
                results.next().await?;
                results.next().await
            });
        }
    }

    fn drop_next_during_sync(&mut self, tc: &TestCase) {
        let Some(Root { handle, .. }) = draw_from(tc, &self.roots) else { return };
        if self.runtime.is_none() || self.gate.holds() || !self.calls.is_empty() {
            return;
        }
        let mut results = handle.subscribe(Query::default(), Duration::ZERO);
        self.gate.arm();
        self.write();
        let mut next = Box::pin(results.next());
        let first_poll = {
            let _entered = self.handle.enter();
            next.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        };
        if first_poll.is_pending() {
            self.run_until_idle();
        }
        let was_dropped_during_sync = self.gate.holds();
        drop(next);
        self.release(Finish::Normally);
        self.run_until_idle();

        let Ok(before) = self.finish(handle.stats()) else { return };
        let Ok(_) = self.finish(results.next()) else { return };
        let Ok(after) = self.finish(handle.stats()) else { return };
        // <llm-prose>
        // Outside Linux, a late event can cause another sync.
        // </llm-prose>
        if was_dropped_during_sync && cfg!(target_os = "linux") {
            assert_eq!(
                before.syncs.worked, after.syncs.worked,
                "`next` uses the sync that it missed"
            );
        }
    }

    // --- Running ---

    fn finish<F: Future>(&mut self, call: F) -> F::Output {
        let mut call = pin!(call);
        for _ in 0..50 {
            let polled = {
                let _entered = self.handle.enter();
                call.as_mut().poll(&mut Context::from_waker(Waker::noop()))
            };
            if let Poll::Ready(output) = polled {
                return output;
            }
            self.run_until_idle();
        }
        panic!("the call returns once the runtime is idle");
    }

    fn poll_one(&mut self, tc: &TestCase) {
        if !self.calls.is_empty() {
            let index = draw_index(tc, self.calls.len());
            self.poll(index);
        }
    }

    fn poll(&mut self, index: usize) -> bool {
        let _entered = self.handle.enter();
        let call = &mut self.calls[index];
        call.woken.0.store(false, Ordering::SeqCst);
        let waker = Waker::from(call.woken.clone());
        let Poll::Ready(result) =
            call.future.as_mut().poll(&mut Context::from_waker(&waker))
        else {
            return false;
        };
        let call = self.calls.swap_remove(index);
        match result {
            Ok(Outcome::Nothing) => {}
            Ok(Outcome::Root(root)) => self.roots.push(root),
            Ok(Outcome::File(file)) => self.files.push(file),
            Ok(Outcome::Unwatched(callback)) => {
                let running = callback.running.load(Ordering::SeqCst);
                assert_eq!(running, 0, "`unwatch` waits for the end of a running sync");
                callback.has_ended.store(true, Ordering::SeqCst);
            }
            Err(error) => assert!(self.can_happen(&error), "{call:?}: {error:?}"),
        }
        true
    }

    fn can_happen(&self, error: &Error) -> bool {
        match error {
            Error::GanderStopped => self.runtime.is_none(),
            Error::WatchEnded { reason: EndReason::Crashed, .. } => self.can_have_crashed,
            Error::WatchEnded { root, reason: EndReason::Unwatched } => {
                self.unwatched.contains(root)
            }
            Error::WatchedWithOtherRules { .. } => true,
            Error::CantWatch { .. }
            | Error::WatchEnded {
                reason:
                    EndReason::RootUnavailable { .. }
                    | EndReason::NeedsFullCrawls { .. }
                    | EndReason::RefusedByDaemon { .. }
                    | EndReason::ByDaemon { .. },
                ..
            }
            | Error::CantConnect(_)
            | Error::DaemonGone { .. }
            | Error::DaemonFailed { .. }
            | Error::DaemonSeesSomethingElse { .. }
            | Error::RootUnavailable { .. }
            | Error::InvalidFilter { .. }
            | Error::Ignored { .. }
            | Error::TimedOut { .. }
            | _ => false,
        }
    }

    // <llm-prose>
    /// We poll only woken calls so a lost wakeup shows up.
    // </llm-prose>
    fn poll_woken(&mut self) -> bool {
        let mut has_polled = false;
        let mut index = 0;
        while index < self.calls.len() {
            if !self.calls[index].woken.0.load(Ordering::SeqCst) {
                index += 1;
                continue;
            }
            has_polled = true;
            if !self.poll(index) {
                index += 1;
            }
        }
        has_polled
    }

    fn run_until_idle(&mut self) {
        loop {
            if let Some(runtime) = &self.runtime {
                // <llm-prose>
                // Tokio's paused clock advances only when nothing can run, so the sleep
                // completes once work stops. While the gate holds a job, the clock
                // doesn't advance, so we also wait for `reached`.
                // </llm-prose>
                runtime.block_on(async {
                    while !self.gate.holds() {
                        select! {
                            () = sleep(Duration::from_millis(1)) => return,
                            () = self.gate.reached.notified() => {}
                        }
                    }
                    for _ in 0..50 {
                        yield_now().await;
                    }
                });
            }
            if !self.poll_woken() {
                break;
            }
        }
        // <llm-prose>
        // After shutdown, a job can still be running, so `end` checks the calls instead.
        // </llm-prose>
        if self.runtime.is_some() && !self.gate.holds() {
            let stuck: Vec<_> = self.calls.iter().filter(|call| !call.waits).collect();
            assert!(stuck.is_empty(), "these calls never return: {stuck:?}");
            self.check_roots();
        }
    }

    fn check_roots(&self) {
        let (Some(runtime), Some(gander)) = (&self.runtime, &self.gander) else { return };
        let live = self.callbacks.iter().filter(|callback| callback.is_of_live_root());
        let mut expected: Vec<_> = live.map(|callback| callback.root.clone()).collect();
        expected.sort();
        assert_eq!(runtime.block_on(gander.roots()), Ok(expected));
    }

    fn release(&mut self, finish: Finish) {
        if self.gate.release(finish) && finish == Finish::WithPanic {
            self.can_have_crashed = true;
        }
    }

    fn write(&mut self) {
        // <llm-prose>
        // Gander calls the callback only for names that are new to the watch.
        // </llm-prose>
        self.writes += 1;
        for dir in &self.dirs {
            for name in [format!("new{}", self.writes), "file".to_owned()] {
                fs::write(dir.path().join(name), "").expect("file written");
            }
        }
    }

    fn shut_down(&mut self, tc: &TestCase) {
        let how = if tc.draw(gs::booleans()) {
            Shutdown::Waits
        } else {
            Shutdown::InBackground
        };
        let Some(runtime) = self.runtime.take() else { return };
        match how {
            Shutdown::Waits => {
                self.release(Finish::Normally);
                drop(runtime);
            }
            Shutdown::InBackground => {
                // <llm-prose>
                // Because jobs run in order, all earlier jobs have finished once this one
                // drops `is_alive`.
                // </llm-prose>
                let (is_alive, jobs) = mpsc::channel();
                drop(runtime.spawn_blocking(move || drop(is_alive)));
                self.jobs = Some(jobs);
                runtime.shutdown_background();
            }
        }
    }

    fn end(mut self, tc: &TestCase) {
        self.note(tc, format!("the end, with these calls: {:?}", self.calls));
        if tc.draw(gs::booleans()) {
            self.shut_down(tc);
        }
        self.release(Finish::Normally);
        self.run_until_idle();
        if self.runtime.is_some() {
            for root in mem::take(&mut self.roots) {
                self.start_unwatch(root);
            }
            self.run_until_idle();
        }
        self.shut_down(tc);
        self.release(Finish::Normally);
        if let Some(jobs) = self.jobs.take() {
            jobs.recv().expect_err("nothing is sent");
        }
        self.run_until_idle();
        assert!(self.calls.is_empty(), "these calls never return: {:?}", self.calls);
    }
}

// <llm-prose>
/// If an assertion fails, the runtime can end only once the gate opens.
// </llm-prose>
impl Drop for Model {
    fn drop(&mut self) {
        self.gate.release(Finish::Normally);
    }
}

fn draw_index(tc: &TestCase, len: usize) -> usize {
    tc.draw(gs::integers::<usize>().max_value(len - 1))
}

fn draw_from<T: Clone>(tc: &TestCase, items: &[T]) -> Option<T> {
    (!items.is_empty()).then(|| items[draw_index(tc, items.len())].clone())
}

// <llm-prose>
/// Nothing else can stop a stuck thread, so this watchdog aborts the process.
// </llm-prose>
struct Limit(
    #[expect(dead_code, reason = "dropping it ends the limit")] mpsc::Sender<()>,
);

impl Limit {
    fn new(steps: Steps) -> Self {
        let (alive, is_over) = mpsc::channel::<()>();
        thread::spawn(move || {
            if is_over.recv_timeout(PATIENCE) == Err(mpsc::RecvTimeoutError::Timeout) {
                let steps = steps.lock().expect("no panic");
                eprintln!("the last of these steps never ends:\n{}", steps.join("\n"));
                abort();
            }
        });
        Self(alive)
    }
}

#[hegel::test(test_cases = CASES)]
fn every_call_returns_in_every_order(tc: TestCase) {
    let steps = Steps::default();
    let _limit = Limit::new(steps.clone());
    let mut model = Model::new(steps);
    model.watch(&tc);
    if tc.draw(gs::booleans()) {
        model.gate.arm();
    }
    model.run_until_idle();
    for _ in 0..tc.draw(gs::integers::<u8>().max_value(MOST_STEPS)) {
        model.step(&tc);
    }
    let callbacks = model.callbacks.clone();
    model.end(&tc);
    let is_late = |callback: &Arc<Callback>| {
        callback.was_called_after_the_end.load(Ordering::SeqCst)
    };
    assert!(!callbacks.iter().any(is_late), "the callback of an ended watch was called");
}
