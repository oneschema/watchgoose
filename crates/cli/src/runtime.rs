// SPDX-License-Identifier: MPL-2.0

use crate::heap;
use std::{
    future::pending,
    io, mem,
    ops::Deref,
    sync::mpsc,
    thread::{self, available_parallelism},
    time::{Duration, Instant},
};
use tokio::{
    runtime::{Builder, Handle},
    sync::oneshot,
    task::spawn_blocking,
    time::{sleep_until, timeout},
};
use tracing::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workers {
    One,
    // <llm-prose>
    /// One worker per core, with a minimum of two. A second worker lets timers fire even
    /// if a task never yields, which shutdown timeouts rely on.
    // </llm-prose>
    OnePerCore,
}

// <llm-prose>
// One thread in the blocking pool would prevent the panic described at `start_pool`, but
// four keep one stuck job from holding up all others.
// </llm-prose>
const POOL_THREADS: usize = 4;

// <llm-prose>
// `start_pool` needs its threads to stay, while Tokio ends idle ones after 10 seconds. We
// avoid `Duration::MAX` because some systems reject very long waits.
// </llm-prose>
const KEEP_ALIVE: Duration = Duration::from_secs(365 * 24 * 60 * 60);

// <llm-prose>
/// Starts a multi-thread runtime even for `Workers::One`, because the roots' tasks must
/// keep running between calls to `block_on`.
// </llm-prose>
pub fn start(workers: Workers) -> io::Result<Handle> {
    let worker_threads = match workers {
        Workers::One => 1,
        Workers::OnePerCore => {
            available_parallelism().map_or(2, |cores| cores.get().max(2))
        }
    };
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(worker_threads).thread_name("watchgoose-tokio").enable_all();
    builder.thread_keep_alive(KEEP_ALIVE);
    let runtime = builder.build()?;
    let handle = runtime.handle().clone();
    // <llm-prose>
    // We leak the runtime so it never shuts down, since threads may still use it at exit
    // and `Handle::block_on` can panic after shutdown.
    // </llm-prose>
    mem::forget(runtime);
    if workers == Workers::OnePerCore {
        start_pool(&handle)?;
    }
    Ok(handle)
}

// <llm-prose>
// `spawn_blocking` and `block_in_place` panic if no non-worker pool thread exists and the
// system refuses to start one. Once one exists, they queue jobs instead.
// </llm-prose>
fn start_pool(runtime: &Handle) -> io::Result<()> {
    // <llm-prose>
    // We probe with plain threads first because they return an error where
    // `spawn_blocking` would panic.
    // </llm-prose>
    let tries: Vec<_> =
        (0..POOL_THREADS).map(|_| thread::Builder::new().spawn(thread::park)).collect();
    for thread in tries.iter().flatten() {
        thread.thread().unpark();
    }
    for thread in tries {
        thread?.join().expect("a parked thread ends normally");
    }
    // <llm-prose>
    // We keep each job blocked until all are submitted. Otherwise one thread could finish
    // them sequentially, and Tokio wouldn't start any others.
    // </llm-prose>
    let hold: Vec<mpsc::Sender<()>> = (0..POOL_THREADS)
        .map(|_| {
            let (hold, held) = mpsc::channel();
            runtime.spawn_blocking(move || held.recv());
            hold
        })
        .collect();
    drop(hold);
    Ok(())
}

// <llm-prose>
/// Dropping the returned future doesn't cancel `run`. It still runs to completion on the
/// blocking pool.
// </llm-prose>
pub async fn blocking<T, F>(run: F) -> T
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let span = Span::current();
    let job = spawn_blocking(move || span.in_scope(run));
    job.await.expect("the runtime runs until the process exits")
}

// <llm-prose>
/// Returns `None` without calling `run` if no pool thread starts it within `limit`. Once
/// `run` starts, `limit` doesn't bound how long it runs.
// </llm-prose>
pub async fn blocking_in_time<T, F>(limit: Duration, run: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let span = Span::current();
    let (starts, mut has_started) = oneshot::channel();
    let job = spawn_blocking(move || {
        starts.send(()).ok()?;
        Some(span.in_scope(run))
    });
    if timeout(limit, &mut has_started).await.is_err() {
        // <llm-prose>
        // `close` makes a later job fail to send and bail out. If one sent just before
        // `close`, `try_recv` succeeds and we wait for it.
        // </llm-prose>
        has_started.close();
        has_started.try_recv().ok()?;
    }
    job.await.expect("the runtime runs until the process exits")
}

// <llm-prose>
/// Frees large values such as a view on the blocking pool inside a Tokio runtime, because
/// dropping them can be slow.
// </llm-prose>
#[derive(Debug)]
pub struct FreeOnPool<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> FreeOnPool<T> {
    pub fn new(value: T) -> Self {
        Self(Some(value))
    }
}

impl<T: Send + 'static> Deref for FreeOnPool<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("only `drop` takes the value")
    }
}

impl<T: Send + 'static> Drop for FreeOnPool<T> {
    fn drop(&mut self) {
        let value = self.0.take();
        let free = move || {
            drop(value);
            heap::release();
        };
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(free)),
            Err(_) => free(),
        }
    }
}

pub async fn sleep_until_time(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time.into()).await,
        None => pending().await,
    }
}

#[cfg(all(test, unix))]
pub mod testing {
    #[cfg(target_os = "linux")]
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    #[cfg(target_os = "linux")]
    use std::thread;

    #[cfg(target_os = "linux")]
    pub fn allow_no_new_threads() {
        let limits = getrlimit(Resource::Nproc);
        setrlimit(Resource::Nproc, Rlimit { current: Some(1), ..limits })
            .expect("the limit can be lowered");
        thread::Builder::new().spawn(|| {}).expect_err("no thread can be started");
    }

    #[cfg(not(target_os = "linux"))]
    pub fn allow_no_new_threads() {
        panic!("tests only do this on Linux");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::{testing::allow_no_new_threads, *};
    use rustix::{
        process::geteuid,
        thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity},
    };
    use tokio::{
        task::{JoinSet, block_in_place},
        time::sleep,
    };

    #[test]
    fn a_job_that_cant_start_in_time_never_runs() {
        let mut builder = Builder::new_multi_thread();
        let runtime = builder.worker_threads(1).max_blocking_threads(1).enable_all();
        let runtime = runtime.build().expect("the runtime can start");
        let (release, released) = mpsc::channel::<()>();
        let busy = runtime.spawn_blocking(move || released.recv());
        let (runs, has_run) = mpsc::channel();
        let job = move || runs.send(()).expect("the test waits for this");
        let limit = Duration::from_millis(1);
        assert_eq!(runtime.block_on(blocking_in_time(limit, job)), None);
        drop(release);
        let busy = runtime.block_on(busy).expect("the job doesn't panic");
        busy.expect_err("nothing is sent");
        has_run.recv().expect_err("the job was dropped");
        let limit = Duration::from_secs(60);
        assert_eq!(runtime.block_on(blocking_in_time(limit, || 1)), Some(1));
    }

    #[test]
    fn a_full_pool_takes_jobs_and_blocks_in_place_without_new_threads() {
        if geteuid().is_root() {
            println!("skipped: Linux doesn't limit the number of root's threads");
            return;
        }
        let runtime = start(Workers::OnePerCore).expect("the runtime can start");
        allow_no_new_threads();
        let (starts, has_started) = mpsc::channel();
        let mut hold = Vec::new();
        for _ in 0..POOL_THREADS {
            let (release, released) = mpsc::channel::<()>();
            let starts = starts.clone();
            runtime.spawn_blocking(move || {
                starts.send(()).expect("the test waits for this");
                let _ = released.recv();
            });
            hold.push(release);
        }
        for _ in 0..POOL_THREADS {
            has_started.recv().expect("the job runs");
        }
        let mut tasks = JoinSet::new();
        for _ in 0..1000 {
            tasks.spawn_on(async { block_in_place(|| ()) }, &runtime);
        }
        assert_eq!(runtime.block_on(tasks.join_all()).len(), 1000);
        let queued = runtime.spawn_blocking(|| "done");
        drop(hold);
        assert_eq!(runtime.block_on(queued).expect("the job doesn't panic"), "done");
    }

    #[test]
    fn timers_go_on_with_one_core_and_a_task_that_never_yields() {
        let all_cores = sched_getaffinity(None).expect("the cores are known");
        let mut one_core = CpuSet::new();
        one_core.set(sched_getcpu());
        sched_setaffinity(None, &one_core).expect("the thread can stay on its core");
        let runtime = start(Workers::OnePerCore).expect("the runtime can start");
        sched_setaffinity(None, &all_cores).expect("the thread can use all cores again");

        let (blocks, is_blocking) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        runtime.spawn(async move {
            blocks.send(()).expect("the test waits for this");
            released.recv().expect_err("nothing is sent");
        });
        is_blocking.recv().expect("the task runs");
        let (sleeps, has_slept) = mpsc::channel();
        runtime.spawn(async move {
            sleep(Duration::from_millis(1)).await;
            sleeps.send(()).expect("the test waits for this");
        });
        has_slept.recv_timeout(Duration::from_secs(30)).expect("the timer fires");
        drop(release);
    }
}
