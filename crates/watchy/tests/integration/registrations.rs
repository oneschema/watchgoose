// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{PATIENCE, test_dir};
use rustix::{
    io::fcntl_getfd,
    process::{Resource, Rlimit, getrlimit, setrlimit},
};
use std::{
    fs::{self, File},
    io::stdin,
    iter,
    os::fd::AsRawFd,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use watchy::{DirectoryFds, LocalRoot, LocalWatchy, OpenFileLimits, Options, Uncovered};

fn with_fds(directory_fds: &DirectoryFds) -> LocalWatchy {
    LocalWatchy::with_options(Options { directory_fds: directory_fds.clone() })
}

// <llm-prose>
/// A query can change what is registered, so call this before `fds.used()`.
// </llm-prose>
async fn unregistered(root: &LocalRoot) -> usize {
    root.clock().await.expect("the root is there");
    let view = root.view().expect("the view is whole");
    view.uncovered().get(&Uncovered::Unregistered).copied().unwrap_or(0)
}

fn tree_with_dirs(count: usize) -> TempDir {
    let dir = test_dir();
    for index in 0..count {
        let below = dir.path().join(format!("d{index}"));
        fs::create_dir(&below).expect("directory created");
        fs::write(below.join("file"), "file").expect("file written");
    }
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roots_share_the_limit_and_give_back_what_they_had() {
    let fds = DirectoryFds::at_most(8);
    let watchy = with_fds(&fds);
    let [one, two] = [(); 2].map(|()| tree_with_dirs(5));
    let first = watchy.watch(one.path()).await.expect("root watched");
    assert_eq!((unregistered(&first).await, fds.used()), (0, 6));
    let second = with_fds(&fds).watch(two.path()).await.expect("root watched");
    assert_eq!((unregistered(&second).await, fds.used()), (4, 8));

    for index in 0..5 {
        fs::remove_dir_all(one.path().join(format!("d{index}"))).expect("removed");
    }
    assert_eq!((unregistered(&first).await, fds.used()), (0, 3));
    // <llm-prose>
    // Watchy registers a directory only when listing it, so creating files in the second
    // root makes watchy list its directories again.
    // </llm-prose>
    for index in 0..5 {
        let new = two.path().join(format!("d{index}/new"));
        fs::write(new, "new").expect("file written");
    }
    let end = Instant::now() + PATIENCE;
    while unregistered(&second).await != 0 {
        assert!(Instant::now() < end, "the events for the new files arrive");
        thread::sleep(Duration::from_millis(5));
    }
    first.unwatch().await.expect("the root is watched");
    assert_eq!(fds.used(), 6);
    second.unwatch().await.expect("the root is watched");
    assert_eq!(fds.used(), 0);
}

// <llm-prose>
// Querying inside the loop would end registrations over the limit on its own, letting the
// test pass even if `fit` didn't wake the root's task.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_root_gives_descriptors_back() {
    let fds = DirectoryFds::at_most(1_000);
    let dir = tree_with_dirs(99);
    let root = with_fds(&fds).watch(dir.path()).await.expect("root watched");
    assert_eq!((unregistered(&root).await, fds.used()), (0, 100));
    fds.fit(OpenFileLimits { process: 40, system: None });
    assert_eq!(fds.limit(), 30);
    let end = Instant::now() + PATIENCE;
    while fds.used() > 30 {
        assert!(Instant::now() < end, "{} are still open", fds.used());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!((unregistered(&root).await, fds.used()), (70, 30));
}

// <llm-prose>
// FSEvents opens each directory above the root, so with few free descriptors it can't
// create a stream. Because `FSEventStreamCreate` can close descriptor 0 when it runs out
// of descriptors, the test also checks that standard input stays open.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_says_that_too_many_files_are_open() {
    let dir = tree_with_dirs(1);
    let limits = getrlimit(Resource::Nofile);
    let limit = |files| Rlimit { current: Some(files), ..limits };
    let mut failures = 0;
    for spare in 0..40 {
        let free = File::open(dir.path()).expect("directory opened").as_raw_fd();
        let free = u64::try_from(free).expect("a descriptor isn't negative");
        setrlimit(Resource::Nofile, limit(free + spare)).expect("limit lowered");
        let watched = with_fds(&DirectoryFds::at_most(0)).watch(dir.path()).await;
        setrlimit(Resource::Nofile, limits).expect("limit raised");
        fcntl_getfd(stdin()).expect("FSEvents hasn't closed it");
        if let Err(error) = watched {
            failures += 1;
            let chain =
                iter::successors(Some(&error as &dyn std::error::Error), |error| {
                    error.source()
                });
            let messages: Vec<_> = chain.map(ToString::to_string).collect();
            assert!(messages.concat().contains("Too many open files"), "{messages:?}");
        }
    }
    assert!(failures > 0, "the limit was low enough");
}

// <llm-prose>
// Each directory name has 20 Korean syllables, which take 60 bytes as passed and 180
// bytes once macOS converts the path. The upper directories therefore fit, while the
// deeper ones are too long for FSEvents.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_path_that_is_too_long_for_fsevents_is_refused() {
    let dir = test_dir();
    let mut path = dir.path().canonicalize().expect("the directory exists");
    let mut refused = 0;
    for _ in 0..8 {
        path.push("\u{ac01}".repeat(20));
        fs::create_dir(&path).expect("directory created");
        let watched = LocalWatchy::new().watch(&path).await;
        fcntl_getfd(stdin()).expect("FSEvents hasn't closed it");
        if let Err(error) = watched {
            refused += 1;
            assert!(error.to_string().contains("File name too long"), "{error}");
        }
    }
    assert!((1..8).contains(&refused), "only the long paths are refused: {refused}");
}
