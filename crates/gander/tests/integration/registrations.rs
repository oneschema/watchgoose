// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{PATIENCE, runtime, test_dir},
    mirror::Mirror,
};
use gander::{
    CrawlReason, DirectoryFds, Error, FullCrawls, LocalGander, LocalRoot, LossReason,
    OpenFileLimits, Options, Query, Uncovered, Wait, WaitOutcome, WatchOptions,
};
use rustix::{
    io::fcntl_getfd,
    process::{Resource, Rlimit, getrlimit, setrlimit},
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::stdin,
    iter,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use watchgoose_sys::open_file_limits;

fn with_fds(directory_fds: &DirectoryFds) -> LocalGander {
    LocalGander::with_options(Options { directory_fds: directory_fds.clone() })
}

// <llm-prose>
/// A query can change what is registered, so call this before `fds.used()`.
// </llm-prose>
async fn unregistered(root: &LocalRoot) -> usize {
    let result = root.query(Query::default()).await.expect("the root is there");
    result.uncovered.get(&Uncovered::Unregistered).copied().unwrap_or(0)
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

// <llm-prose>
// Only a kqueue note can end the waits below:
//
// - Deleting a file that has had a second hard link usually generates no FSEvents event,
//   so we briefly give each `file` a second link.
// - Gander runs no background checks here, because every directory is registered.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_without_an_event_ends_a_wait() {
    let dir = tree_with_dirs(20);
    for index in 0..20 {
        let below = dir.path().join(format!("d{index}"));
        let link = below.join("link");
        fs::hard_link(below.join("file"), &link).expect("link created");
        fs::remove_file(&link).expect("link removed");
    }
    // <llm-prose>
    // If the tree is under two seconds old, gander can report an unchanged path as
    // changed, which could end a wait below without a kqueue note.
    // </llm-prose>
    thread::sleep(Duration::from_millis(2_100));
    let root = LocalGander::new().watch(dir.path()).await.expect("root watched");
    for index in 0..20 {
        let before = root.query(Query::default()).await.expect("the root is there");
        assert_eq!(before.uncovered, BTreeMap::new());
        let file = format!("d{index}/file");
        fs::remove_file(dir.path().join(&file)).expect("file removed");
        let wait =
            Wait { after: before.clock, settle: Duration::ZERO, timeout: Some(PATIENCE) };
        assert_eq!(root.wait(wait).await, Ok(WaitOutcome::Changed), "{file}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roots_share_the_limit_and_give_back_what_they_had() {
    let fds = DirectoryFds::at_most(8);
    let gander = with_fds(&fds);
    let [one, two] = [(); 2].map(|()| tree_with_dirs(5));
    let first = gander.watch(one.path()).await.expect("root watched");
    assert_eq!((unregistered(&first).await, fds.used()), (0, 6));
    let second = with_fds(&fds).watch(two.path()).await.expect("root watched");
    assert_eq!((unregistered(&second).await, fds.used()), (4, 8));

    for index in 0..5 {
        fs::remove_dir_all(one.path().join(format!("d{index}"))).expect("removed");
    }
    assert_eq!((unregistered(&first).await, fds.used()), (0, 3));
    // <llm-prose>
    // Gander registers a directory only when listing it, so creating files in the second
    // root makes gander list its directories again.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_gets_descriptors_from_an_idle_one() {
    let fds = DirectoryFds::at_most(usize::MAX);
    let [one, two] = [(); 2].map(|()| tree_with_dirs(300));
    let limits = getrlimit(Resource::Nofile);
    let limit = |files| Rlimit { current: Some(files), ..limits };
    setrlimit(Resource::Nofile, limit(2_000)).expect("limit set");
    let first = with_fds(&fds).watch(one.path()).await.expect("root watched");
    let second = with_fds(&fds).watch(two.path()).await.expect("root watched");
    assert_eq!(unregistered(&first).await, 0);
    // <llm-prose>
    // We fill the free low file descriptor numbers first so that nothing more can be
    // opened until gander closes a directory. A new descriptor gets the lowest free
    // number, so if we set the limit to a number that happens to be free, nothing could
    // ever be opened.
    // </llm-prose>
    let open = || File::open(one.path()).expect("directory opened");
    let number = |file: &File| {
        u64::try_from(file.as_raw_fd()).expect("a descriptor isn't negative")
    };
    let registered = u64::try_from(fds.used()).expect("the count fits");
    let fillers: Vec<File> =
        iter::repeat_with(open).take_while(|file| number(file) < registered).collect();
    let lowest_free = number(&open());
    setrlimit(Resource::Nofile, limit(lowest_free)).expect("limit lowered");
    let end = Instant::now() + PATIENCE;
    let mut mirror = Mirror::new(second.into());
    while mirror.update().await.is_err() {
        assert!(Instant::now() < end, "{} are still open", fds.used());
        thread::sleep(Duration::from_millis(5));
    }
    setrlimit(Resource::Nofile, limit(2_000)).expect("limit raised");
    drop(fillers);
    mirror.check().await;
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
        let watched = LocalGander::new().watch(&path).await;
        fcntl_getfd(stdin()).expect("FSEvents hasn't closed it");
        if let Err(error) = watched {
            refused += 1;
            assert!(error.to_string().contains("File name too long"), "{error}");
        }
    }
    assert!((1..8).contains(&refused), "only the long paths are refused: {refused}");
}

// <llm-prose>
// We create more directories than the process's open-file limit so that some stay
// unregistered, capped at 12,100 to keep the tree small. If the limit is well above
// 12,100, this test doesn't exercise unregistered directories.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_that_is_too_high_does_no_harm() {
    let OpenFileLimits { process: files, system: _ } = open_file_limits();
    let dirs = files.min(12_000) + 100;
    let dir = tree_with_dirs(dirs);
    let fds = DirectoryFds::at_most(usize::MAX);
    let root = with_fds(&fds).watch(dir.path()).await.expect("root watched");
    let mut mirror = Mirror::new(root.clone().into());
    mirror.check().await;
    let registered = fds.used();
    assert_eq!(registered + unregistered(&root).await, dirs + 1);
    assert!(registered > 0 && registered < files, "{registered} of {files}");
    for name in ["d0", "d50"].into_iter().chain([format!("d{}", dirs - 1).as_str()]) {
        fs::remove_file(dir.path().join(name).join("file")).expect("file removed");
        fs::write(dir.path().join(name).join("new"), "new").expect("file written");
    }
    mirror.check_eventually().await;
}

// <llm-prose>
/// A disk image that any user can mount with `hdiutil`. It uses APFS because gander
/// registers directories only on APFS.
// </llm-prose>
struct DiskImage {
    dir: TempDir,
}

impl DiskImage {
    fn new() -> Self {
        let image = Self { dir: test_dir() };
        let path = image.path();
        let create =
            ["create", "-size", "20m", "-fs", "APFS", "-volname", "watchgoose-test"];
        hdiutil(&create, &path).expect("image created");
        image
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("image.dmg")
    }

    fn attach(&self, at: &Path) -> AttachedDisk {
        let at = at.to_str().expect("the path is UTF-8");
        let attach = ["attach", "-nobrowse", "-mountpoint", at];
        let output = hdiutil(&attach, &self.path()).expect("image attached");
        let output = String::from_utf8(output.stdout).expect("the output is UTF-8");
        let device = output.split_whitespace().next().expect("the disk comes first");
        assert!(device.starts_with("/dev/disk"), "the disk comes first: {output}");
        AttachedDisk { device: device.into() }
    }
}

struct AttachedDisk {
    device: PathBuf,
}

impl AttachedDisk {
    // <llm-prose>
    /// Detaching can fail when a program such as Spotlight has a file open on a new
    /// volume. Because a failed attempt can already have unmounted the volume, we pass
    /// the disk device rather than the mount point.
    // </llm-prose>
    fn detach(self) {
        let device = self.device.display();
        let end = Instant::now() + PATIENCE;
        let mut first_error = None;
        while let Err(error) = hdiutil(&["detach"], &self.device) {
            let first = first_error.get_or_insert_with(|| error.clone());
            assert!(
                Instant::now() < end,
                "{device} is detached; first error: {first:?}; last error: {error:?}"
            );
            thread::yield_now();
        }
    }
}

fn hdiutil(args: &[&str], path: &Path) -> Result<Output, Output> {
    let output = Command::new("hdiutil").args(args).arg(path).output();
    let output = output.expect("hdiutil started");
    if output.status.success() { Ok(output) } else { Err(output) }
}

// <llm-prose>
// Gander registers directories only on the same volume as its cookie directory, so here
// it has to ask macOS for a private directory on the new volume instead of using the
// user's temporary directory.
// </llm-prose>
#[test]
fn a_volume_with_registered_directories_can_be_unmounted() {
    let image = DiskImage::new();
    let volume = image.dir.path().join("volume");
    fs::create_dir(&volume).expect("directory created");
    runtime().block_on(unmount_while_watching(&image, &volume)).detach();
}

async fn unmount_while_watching(image: &DiskImage, volume: &Path) -> AttachedDisk {
    let disk = image.attach(volume);
    // <llm-prose>
    // We watch a subdirectory so that the cookie directory can be on the same volume
    // without lying inside the root, where each cookie would change the tree.
    // </llm-prose>
    let tree = volume.join("root");
    fs::create_dir_all(tree.join("a/b")).expect("directories created");
    fs::write(tree.join("a/b/file"), "file").expect("file written");
    let fds = DirectoryFds::at_most(100);
    let root = with_fds(&fds).watch(&tree).await.expect("root watched");
    let mut mirror = Mirror::new(root.clone().into());
    mirror.update().await.expect("the root is there");
    assert_eq!(fds.used(), 3);
    // <llm-prose>
    // On a busy machine, a cookie event can time out and make the query crawl, so we
    // retry until a query succeeds without crawling.
    // </llm-prose>
    let end = Instant::now() + PATIENCE;
    loop {
        let quiet = root.query(Query::default()).await.expect("the root is there");
        assert_eq!(quiet.uncovered, BTreeMap::new());
        let Some(crawl) = quiet.crawl else { break };
        assert_eq!(crawl, CrawlReason::EventsLost(LossReason::TimedOut));
        assert!(Instant::now() < end, "a cookie arrives in time");
    }

    disk.detach();
    let gone = root.query(Query::default()).await.expect_err("the root is gone");
    let Error::RootUnavailable { .. } = gone else {
        panic!("the root is unavailable: {gone}");
    };
    assert_eq!(fds.used(), 0, "nothing on the old volume stays open");

    let disk = image.attach(volume);
    fs::write(tree.join("a/new"), "new").expect("file written");
    mirror.check().await;
    disk
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_over_a_registered_directory_is_noticed() {
    let image = DiskImage::new();
    let dir = tree_with_dirs(3);
    let mount_point = dir.path().join("d1");
    let options =
        WatchOptions { full_crawls: FullCrawls::AllowNested, ..WatchOptions::default() };
    let mut mirror = Mirror::new(
        LocalGander::new()
            .watch_with(dir.path(), options)
            .await
            .expect("root watched")
            .into(),
    );
    mirror.update().await.expect("the root is there");
    assert_eq!(unregistered(mirror.root.local().expect("it is in-process")).await, 0);

    let disk = image.attach(&mount_point);
    mirror.update().await.expect("the root is there");
    let is_mounted =
        !mirror.states.keys().any(|path| path.as_path() == Path::new("d1/file"));
    disk.detach();
    assert!(is_mounted, "the volume hides the file");
    mirror.check().await;
    assert_eq!(unregistered(mirror.root.local().expect("it is in-process")).await, 0);
}
