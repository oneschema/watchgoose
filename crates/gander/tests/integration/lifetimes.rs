// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! This test starts and ends watches, handles, and runtimes in random orders while tasks
//! on multiple threads use them.
//!
//! The test checks these invariants:
//!
//! - Every call returns, no matter what ends first.
//! - Calls fail only with errors that apply (for example, `Unwatched` only if `unwatch`
//!   was called for that root).
//! - A successful query includes a file that was written before the query started.
//! - Every watch drops its `HiddenPaths` function by the end of the round.
//!
//! Unlike `lifetime_model`, which runs on one thread, this test uses real threads to
//! reach bugs that need concurrency, such as a root's task reporting `Unwatched` or
//! `Crashed` while the runtime shuts down.
//!
//! - `WATCHGOOSE_LIFETIMES_SEED=N` runs only the round for that seed, repeating random
//!   choices but not thread timing.
//! - `WATCHGOOSE_LIFETIMES_SECONDS=N` runs random rounds for `N` seconds.
// </llm-prose>

use crate::helpers::test_dir;
use gander::{
    Changes, EndReason, Error, HiddenPaths, Ignore, LocalGander, LocalRoot, Query,
    SyncMode, Visibility, Wait, WatchOptions, WatchedFile, WatchedRoot,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Debug,
    fs,
    future::pending,
    panic,
    path::{Path, PathBuf},
    process::{Command, abort},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    runtime::{Builder, Handle, Runtime},
    select,
    sync::Notify,
    task::{JoinSet, yield_now},
};

const WANTED_CRASH: &str = "this test wants a crash";
// <llm-prose>
/// Calls normally take milliseconds, so one taking this long is stuck even on a busy
/// machine.
// </llm-prose>
const LIMIT: Duration = Duration::from_secs(30);

// --- Random choices ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seed(u64);

struct Random(u64);

impl Random {
    fn new(seed: Seed, stream: u64) -> Self {
        Self(seed.0 ^ stream.wrapping_mul(0xa076_1d64_78bd_642f))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, end: u64) -> u64 {
        self.next() % end
    }

    fn one_in(&mut self, count: u64) -> bool {
        self.below(count) == 0
    }

    // <llm-prose>
    /// We bias pauses far below the 2-millisecond maximum because the race windows are
    /// short.
    // </llm-prose>
    fn pause(&mut self) -> Duration {
        let magnitude = self.below(13);
        Duration::from_nanos(self.below(500 << magnitude))
    }

    fn patience(&mut self) -> Option<Duration> {
        self.one_in(3).then(|| self.pause())
    }

    fn take<T>(&mut self, items: &mut Vec<T>) -> Option<T> {
        let count = items.len() as u64;
        (count > 0).then(|| items.swap_remove(self.below(count) as usize))
    }
}

// --- Calls in progress ---

static CALLS: Mutex<BTreeMap<u64, Call>> = Mutex::new(BTreeMap::new());

struct Call {
    name: &'static str,
    seed: Seed,
    started: Instant,
}

// <llm-prose>
/// We use a separate thread instead of a Tokio timer because the runtime itself might get
/// stuck.
// </llm-prose>
struct Bounded(u64);

impl Bounded {
    fn new(seed: Seed, name: &'static str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        static WATCHDOG: OnceLock<()> = OnceLock::new();
        WATCHDOG.get_or_init(|| {
            thread::spawn(watch_calls);
        });
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let call = Call { name, seed, started: Instant::now() };
        CALLS.lock().expect("no panic").insert(number, call);
        Self(number)
    }
}

impl Drop for Bounded {
    fn drop(&mut self) {
        CALLS.lock().expect("no panic").remove(&self.0);
    }
}

fn watch_calls() {
    loop {
        thread::sleep(Duration::from_millis(500));
        let calls = CALLS.lock().expect("no panic");
        if !calls.values().any(|call| call.started.elapsed() > LIMIT) {
            continue;
        }
        for Call { name, seed, started } in calls.values() {
            eprintln!("STUCK {name} for {:?}, {seed:?}", started.elapsed());
        }
        let stacks = Command::new("eu-stack")
            .args(["-p", &std::process::id().to_string()])
            .output();
        if let Ok(stacks) = stacks {
            eprintln!("{}", String::from_utf8_lossy(&stacks.stdout));
        }
        abort();
    }
}

async fn bounded<F: Future>(seed: Seed, name: &'static str, call: F) -> F::Output {
    let _bounded = Bounded::new(seed, name);
    call.await
}

// <llm-prose>
/// We spin instead of using a Tokio timer because Tokio's timer is too coarse for these
/// short pauses.
// </llm-prose>
async fn dropped_after<F: Future>(pause: Option<Duration>, call: F) -> Option<F::Output> {
    let Some(pause) = pause else { return Some(call.await) };
    let end = Instant::now() + pause;
    select! {
        output = call => Some(output),
        () = async { while Instant::now() < end { yield_now().await } } => None,
    }
}

// --- What a round has ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    CurrentThread,
    MultiThread { workers: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Drop,
    Background,
    Timeout(Duration),
}

struct Theirs {
    handle: Handle,
    stop: Arc<Notify>,
    thread: thread::JoinHandle<()>,
}

impl Theirs {
    fn start(kind: Kind, blocking_threads: usize, end: End, seed: Seed) -> Self {
        let mut builder = match kind {
            Kind::CurrentThread => Builder::new_current_thread(),
            Kind::MultiThread { workers } => {
                let mut builder = Builder::new_multi_thread();
                builder.worker_threads(workers);
                builder
            }
        };
        let runtime: Runtime = builder
            .max_blocking_threads(blocking_threads)
            .enable_all()
            .build()
            .expect("runtime created");
        let handle = runtime.handle().clone();
        let stop = Arc::new(Notify::new());
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            runtime.block_on(stopped.notified());
            let _bounded = Bounded::new(seed, "end of the runtime");
            match end {
                End::Drop => drop(runtime),
                End::Background => runtime.shutdown_background(),
                End::Timeout(timeout) => runtime.shutdown_timeout(timeout),
            }
        });
        Self { handle, stop, thread }
    }
}

#[derive(Default)]
struct Held {
    gander: Option<LocalGander>,
    roots: Vec<LocalRoot>,
    files: Vec<WatchedFile>,
}

struct Round {
    seed: Seed,
    dirs: Vec<PathBuf>,
    held: Mutex<Held>,
    // <llm-prose>
    /// We set this before the watches' runtime starts shutting down so `check` can rely
    /// on it.
    // </llm-prose>
    runtime_ends: AtomicBool,
    callback: Option<HiddenPaths>,
    can_crash: bool,
    has_endless_waits: bool,
    names: AtomicU64,
    unwatched: Mutex<BTreeSet<PathBuf>>,
}

impl Round {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().expect("no panic")
    }

    fn gander(&self) -> Option<LocalGander> {
        self.held().gander.clone()
    }

    fn root(&self, random: &mut Random) -> Option<LocalRoot> {
        let held = self.held();
        let count = held.roots.len() as u64;
        (count > 0).then(|| held.roots[random.below(count) as usize].clone())
    }

    fn file(&self, random: &mut Random) -> Option<WatchedFile> {
        let held = self.held();
        let count = held.files.len() as u64;
        (count > 0).then(|| held.files[random.below(count) as usize].clone())
    }

    fn file_path(&self, random: &mut Random) -> PathBuf {
        self.dir(random).join(format!("f{}", random.below(4)))
    }

    fn dir(&self, random: &mut Random) -> &Path {
        &self.dirs[random.below(self.dirs.len() as u64) as usize]
    }

    fn check<T: Debug>(&self, name: &str, result: &Result<T, Error>) {
        let Err(error) = result else { return };
        let is_right = match error {
            Error::GanderStopped => self.runtime_ends.load(Ordering::SeqCst),
            Error::WatchEnded { reason: EndReason::Crashed, .. } => self.can_crash,
            Error::WatchEnded { root, reason: EndReason::Unwatched } => {
                self.unwatched.lock().expect("no panic").contains(root)
            }
            Error::TimedOut { .. } | Error::WatchedWithOtherRules { .. } => true,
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
            | _ => false,
        };
        assert!(is_right, "{name}: {error:?}, {:?}", self.seed);
    }

    async fn call<T, F>(
        &self,
        name: &'static str,
        patience: Option<Duration>,
        call: F,
    ) -> Option<T>
    where
        T: Debug,
        F: Future<Output = Result<T, Error>>,
    {
        let result = bounded(self.seed, name, dropped_after(patience, call)).await?;
        self.check(name, &result);
        result.ok()
    }
}

impl Round {
    async fn step(&self, random: &mut Random) {
        match random.below(22) {
            0..=2 => self.watch(random).await,
            3 => self.watch_entries(random).await,
            4 | 5 => self.watch_file(random).await,
            6 | 7 => self.query(random).await,
            8 | 9 => self.query_for_new_file(random).await,
            10 => self.ask_for_little(random).await,
            11 | 12 => self.wait(random).await,
            13 | 14 => self.subscribe(random).await,
            15 | 16 => self.ask_about_file(random).await,
            17 => self.give_up_root(random).await,
            18 => self.give_up_file(random),
            19 => self.change_file(random),
            20 => {
                let Some(gander) = self.gander() else { return };
                self.call("roots", random.patience(), gander.roots()).await;
            }
            _ => {
                if random.one_in(6) {
                    self.held().gander = None;
                }
                dropped_after(Some(random.pause()), pending::<()>()).await;
            }
        }
    }

    async fn watch(&self, random: &mut Random) {
        let Some(gander) = self.gander() else { return };
        let ignore = match &self.callback {
            Some(callback) => Ignore::Function(callback.clone()),
            None => Ignore::Project,
        };
        let watched = gander.watch_with(
            self.dir(random),
            WatchOptions { ignore, ..WatchOptions::default() },
        );
        if let Some(root) = self.call("watch", random.patience(), watched).await {
            self.held().roots.push(root);
        }
    }

    async fn watch_entries(&self, random: &mut Random) {
        let Some(gander) = self.gander() else { return };
        let watched = gander.watch_entries(self.dir(random));
        if let Some(root) = self.call("watch_entries", random.patience(), watched).await {
            self.held().roots.push(root);
        }
    }

    async fn watch_file(&self, random: &mut Random) {
        let Some(gander) = self.gander() else { return };
        let watched = gander.watch_file(self.file_path(random));
        if let Some(file) = self.call("watch_file", random.patience(), watched).await {
            self.held().files.push(file);
        }
    }

    async fn query(&self, random: &mut Random) {
        let Some(root) = self.root(random) else { return };
        let modes = [SyncMode::Normal, SyncMode::Events, SyncMode::None, SyncMode::Crawl];
        let sync = modes[random.below(4) as usize];
        let timeout = random.one_in(4).then(|| random.pause());
        let query = Query { sync, timeout, ..Query::default() };
        self.call("query", random.patience(), root.query(query)).await;
    }

    async fn query_for_new_file(&self, random: &mut Random) {
        let Some(root) = self.root(random) else { return };
        let number = self.names.fetch_add(1, Ordering::Relaxed);
        let name = format!("new{number}");
        let path = root.path().join(&name);
        fs::write(&path, "").expect("file written");
        let query = root.query(Query::default());
        if let Some(result) = self.call("query for a new file", None, query).await {
            let Changes::Fresh { files } = result.changes else {
                panic!("the query has no clock")
            };
            let is_there = files.iter().any(|file| file.path.to_string() == name);
            assert!(is_there, "{name} is in the result, {:?}", self.seed);
        }
        let _ = fs::remove_file(path);
    }

    async fn ask_for_little(&self, random: &mut Random) {
        let Some(root) = self.root(random) else { return };
        let patience = random.patience();
        match random.below(4) {
            0 => {
                self.call("sync", patience, root.sync(SyncMode::Events, None)).await;
            }
            1 => {
                self.call("stats", patience, root.stats()).await;
            }
            2 => {
                let forget = root.forget_deleted(Duration::ZERO);
                self.call("forget_deleted", patience, forget).await;
            }
            _ => {
                self.call("look_again", patience, root.look_again(Vec::new())).await;
            }
        }
    }

    async fn wait(&self, random: &mut Random) {
        let Some(root) = self.root(random) else { return };
        let Ok(view) = root.view() else { return };
        let after = view.clock();
        drop(view);
        let is_endless = self.has_endless_waits && random.one_in(3);
        let (timeout, patience) = if is_endless {
            (None, None)
        } else {
            (Some(random.pause()), random.patience())
        };
        let wait = Wait { after, settle: Duration::MAX, timeout };
        self.call("wait", patience, root.wait(wait)).await;
    }

    async fn subscribe(&self, random: &mut Random) {
        let Some(root) = self.root(random) else { return };
        let root = WatchedRoot::from(root);
        let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
        drop(root);
        for _ in 0..random.below(4) {
            let patience = Some(random.pause());
            self.call("next of a root", patience, subscription.next()).await;
        }
    }

    async fn ask_about_file(&self, random: &mut Random) {
        let Some(file) = self.file(random) else { return };
        if random.one_in(2) {
            self.call("query of a file", random.patience(), file.query()).await;
            return;
        }
        let mut subscription = file.subscribe(Duration::ZERO);
        drop(file);
        self.call("first of a file", random.patience(), subscription.next()).await;
        let patience = Some(random.pause());
        self.call("next of a file", patience, subscription.next()).await;
    }

    async fn give_up_root(&self, random: &mut Random) {
        let Some(root) = random.take(&mut self.held().roots) else { return };
        if random.one_in(2) {
            let path = root.path().to_owned();
            self.unwatched.lock().expect("no panic").insert(path);
            self.call("unwatch", random.patience(), root.unwatch()).await;
        }
    }

    fn give_up_file(&self, random: &mut Random) {
        let file = random.take(&mut self.held().files);
        drop(file);
    }

    fn change_file(&self, random: &mut Random) {
        let path = self.file_path(random);
        match random.below(3) {
            0 => {
                let _ = fs::remove_file(path);
            }
            1 => {
                let _ = fs::rename(&path, path.with_extension("old"));
            }
            _ => fs::write(path, "x").expect("file written"),
        }
    }
}

fn run_round(seed: Seed, base: &Path) {
    let mut random = Random::new(seed, 0);
    let kind = match random.below(3) {
        0 => Kind::CurrentThread,
        _ => Kind::MultiThread { workers: 1 + random.below(4) as usize },
    };
    let blocking_threads = [1, 2, 4, 64][random.below(4) as usize];
    let end = match random.below(4) {
        0 | 1 => End::Drop,
        2 => End::Background,
        _ => End::Timeout(random.pause()),
    };
    let theirs = Theirs::start(kind, blocking_threads, end, seed);
    let ours = Builder::new_multi_thread()
        .worker_threads(1 + random.below(4) as usize)
        .enable_all()
        .build()
        .expect("runtime created");

    let dirs: Vec<PathBuf> =
        (0..1 + random.below(3)).map(|dir| base.join(format!("d{dir}"))).collect();
    for dir in &dirs {
        for sub in 0..random.below(4) {
            fs::create_dir_all(dir.join(format!("s{sub}"))).expect("directory created");
        }
        fs::create_dir_all(dir).expect("directory created");
    }

    let gander = {
        let _entered = theirs.handle.enter();
        LocalGander::new()
    };
    let alive = Arc::new(());
    let can_crash = random.one_in(4);
    let callback = random.one_in(2).then(|| {
        let alive = alive.clone();
        let calls = AtomicU64::new(0);
        let own = random.one_in(3).then(|| gander.clone());
        let callback_seed = random.next();
        HiddenPaths::new(move |path| {
            let (_alive, _own) = (&alive, &own);
            let call = calls.fetch_add(1, Ordering::Relaxed);
            let mut random = Random::new(Seed(callback_seed), call);
            if random.one_in(20) {
                thread::sleep(random.pause());
            }
            assert!(!can_crash || path.is_root() || !random.one_in(40), "{WANTED_CRASH}");
            Visibility::Reported
        })
    });
    let has_endless_waits = random.one_in(2);
    let round = Arc::new(Round {
        seed,
        dirs,
        held: Mutex::new(Held { gander: Some(gander), ..Held::default() }),
        runtime_ends: AtomicBool::new(false),
        can_crash: can_crash && callback.is_some(),
        callback,
        has_endless_waits,
        names: AtomicU64::new(0),
        unwatched: Mutex::default(),
    });

    let mut tasks = JoinSet::new();
    let askers = 1 + random.below(24);
    let steps = 1 + random.below(30);
    for asker in 0..askers {
        let round = round.clone();
        let runtime = if random.one_in(4) { &theirs.handle } else { ours.handle() };
        let is_dropped = random.one_in(8).then(|| random.pause());
        let task = async move {
            let mut random = Random::new(seed, asker + 1);
            let all = async {
                for _ in 0..steps {
                    round.step(&mut random).await;
                }
            };
            dropped_after(is_dropped, all).await;
        };
        tasks.spawn_on(task, runtime);
    }

    thread::sleep(if random.one_in(2) {
        random.pause() * 8
    } else {
        Duration::from_millis(random.below(60))
    });
    let drops_handles = random.one_in(3);
    if drops_handles && !has_endless_waits {
        *round.held() = Held::default();
    }
    round.runtime_ends.store(true, Ordering::SeqCst);
    theirs.stop.notify_one();
    if random.one_in(2) {
        theirs.thread.join().expect("the runtime ends without a panic");
        end_tasks(&ours, seed, tasks);
    } else {
        end_tasks(&ours, seed, tasks);
        theirs.thread.join().expect("the runtime ends without a panic");
    }
    {
        let _bounded = Bounded::new(seed, "end of the callers' runtime");
        drop(ours);
    }
    drop(round);
    // <llm-prose>
    // Every watch must drop its `HiddenPaths` callback once the runtime ends, even when
    // the callback captured `LocalGander` and formed a cycle.
    // </llm-prose>
    let _bounded = Bounded::new(seed, "end of the watches");
    while Arc::strong_count(&alive) > 1 {
        thread::sleep(Duration::from_micros(50));
    }
}

fn end_tasks(ours: &Runtime, seed: Seed, mut tasks: JoinSet<()>) {
    ours.block_on(bounded(seed, "end of the callers", async {
        while let Some(ended) = tasks.join_next().await {
            if let Err(error) = ended
                && error.is_panic()
            {
                eprintln!("PANIC in {seed:?}: {error:?}");
                abort();
            }
        }
    }));
}

#[test]
fn every_call_ends_whoever_ends_first() {
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if info.payload_as_str() != Some(WANTED_CRASH) {
            default_hook(info);
        }
    }));
    let number = |name: &str| -> Option<u64> {
        Some(env::var(name).ok()?.parse().expect("the variable is a number"))
    };
    let dir = test_dir();
    let base = dir.path().canonicalize().expect("directory exists");
    if let Some(seed) = number("WATCHGOOSE_LIFETIMES_SEED") {
        run_round(Seed(seed), &base);
        return;
    }
    let Some(seconds) = number("WATCHGOOSE_LIFETIMES_SECONDS") else {
        for seed in 0..100 {
            run_round(Seed(seed), &base);
        }
        return;
    };
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let mut seeds = Random(now.expect("the clock is set").as_nanos() as u64);
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut rounds = 0;
    while Instant::now() < end {
        run_round(Seed(seeds.next()), &base);
        rounds += 1;
    }
    println!("{rounds} rounds");
}
