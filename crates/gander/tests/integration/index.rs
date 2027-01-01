// SPDX-License-Identifier: MPL-2.0

use super::deltas::{Op, PATHS, ops, scale};
#[cfg(target_os = "linux")]
use crate::mirror::changed_paths;
use crate::{
    backend::gander,
    helpers::{reliable, runtime, test_dir},
};
use example::{Entry, Index, hash_file};
use gander::{Permissions, WatchedRoot};
use hegel::{TestCase, generators as gs};
#[cfg(target_os = "linux")]
use std::time::{Duration, SystemTime};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

#[expect(dead_code)]
#[path = "../../examples/index.rs"]
mod example;

const READ_FAILED: &str = "the test makes this fail";

#[derive(Clone, Debug)]
struct Round {
    is_watched_again: bool,
    ops: Vec<Op>,
    reads: Vec<Read>,
    ops_during_update: Vec<Op>,
    end: End,
}

#[derive(Clone, Copy, Debug)]
enum Read {
    Works,
    // <llm-prose>
    // A temporary read failure that goes away without the file changing, such as hitting
    // the open-file limit.
    // </llm-prose>
    Fails,
    EndsUpdate,
}

#[derive(Clone, Copy, Debug)]
enum End {
    Saved,
    SavedAndRestarted,
    RestartedBeforeSave,
}

#[hegel::composite]
fn changes(tc: &TestCase) -> Op {
    if tc.draw(gs::integers::<u8>().max_value(7)) > 0 {
        return tc.draw(ops());
    }
    let path = PathBuf::from(tc.draw(gs::sampled_from(PATHS)));
    Op::Chmod(path, Permissions::new(0))
}

#[hegel::composite]
fn rounds(tc: &TestCase) -> Round {
    let read = gs::sampled_from(vec![Read::Works, Read::Fails, Read::EndsUpdate]);
    Round {
        is_watched_again: tc.draw(gs::integers::<u8>().max_value(3)) == 0,
        ops: tc.draw(gs::vecs(changes()).max_size(8)),
        reads: tc.draw(gs::vecs(read).max_size(3)),
        ops_during_update: tc.draw(gs::vecs(changes()).max_size(2)),
        end: tc.draw(gs::sampled_from(vec![
            End::Saved,
            End::SavedAndRestarted,
            End::RestartedBeforeSave,
        ])),
    }
}

fn new_base() -> TempDir {
    let base = test_dir();
    for dir in ["root", "out"] {
        fs::create_dir(base.path().join(dir)).expect("directory created");
    }
    base
}

struct Program {
    base: TempDir,
    root: WatchedRoot,
    index: Index,
}

impl Program {
    async fn new(base: TempDir) -> Self {
        let root = gander().await.watch(base.path().join("root")).await;
        Self { base, root: root.expect("root watched"), index: Index::default() }
    }

    fn saved(&self) -> PathBuf {
        self.base.path().join("index.json")
    }

    fn restart(&mut self) {
        self.index = Index::load(&self.saved());
    }

    fn save(&self) {
        self.index.save(&self.saved()).expect("index saved");
    }

    async fn run(&mut self, round: Round) {
        let Round { is_watched_again, ops, reads, ops_during_update, end } = round;
        let base = self.base.path().to_owned();
        if is_watched_again {
            let root = gander().await.watch(self.root.path()).await;
            self.root = root.expect("root watched");
        }
        for op in &ops {
            op.apply(&base);
        }
        let mut reads = reads.into_iter();
        let mut ops_during_update = ops_during_update.into_iter();
        let updated = self.index.update(&self.root, |state, path| {
            for op in ops_during_update.by_ref() {
                op.apply(&base);
            }
            match reads.next().unwrap_or(Read::Works) {
                Read::Works => hash_file(state, path),
                Read::Fails => Ok(None),
                Read::EndsUpdate => Err(io::Error::other(READ_FAILED)),
            }
        });
        if let Err(error) = updated.await {
            assert_eq!(error.to_string(), READ_FAILED);
            return self.restart();
        }
        match end {
            End::Saved => self.save(),
            End::SavedAndRestarted => {
                self.save();
                self.restart();
            }
            End::RestartedBeforeSave => self.restart(),
        }
    }

    async fn check(&mut self) {
        self.root.sync(reliable(), None).await.expect("root is there");
        self.index.update(&self.root, hash_file).await.expect("index updated");
        assert_eq!(hashes(&self.index), walk(self.root.path()));
        self.save();
        self.restart();
    }
}

type Files = BTreeMap<PathBuf, Option<u64>>;

fn hashes(index: &Index) -> Files {
    let files = index.files.iter().map(|(path, entry)| match entry {
        Entry::Hashed(hash) => (path.to_path_buf(), Some(*hash)),
        Entry::Pending(_) => (path.to_path_buf(), None),
    });
    files.collect()
}

fn walk(root: &Path) -> Files {
    let mut files = Files::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(root.join(&dir)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(error) => panic!("the tree is quiet: {error}"),
        };
        for entry in entries {
            let entry = entry.expect("the tree is quiet");
            let path = dir.join(entry.file_name());
            let kind = entry.file_type().expect("the tree is quiet");
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let contents = fs::read(entry.path()).ok();
                files.insert(path, contents.map(|contents| fnv1a(&contents)));
            }
        }
    }
    files
}

fn fnv1a(contents: &[u8]) -> u64 {
    contents.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
    })
}

fn make_readable(base: &Path, path: &Path) {
    Op::Chmod(path.to_owned(), Permissions::new(0o700)).apply(base);
    if base.join(path).is_dir() {
        for entry in fs::read_dir(base.join(path)).expect("directory listed") {
            make_readable(
                base,
                &path.join(entry.expect("the tree is quiet").file_name()),
            );
        }
    }
}

#[hegel::test(test_cases = 400 * scale(), suppress_health_check = hegel::HealthCheck::all())]
fn the_example_index_recovers_from_its_own_failures(tc: TestCase) {
    let some_rounds = tc.draw(gs::vecs(rounds()).min_size(1).max_size(12));
    runtime().block_on(async {
        let mut program = Program::new(new_base()).await;
        for round in some_rounds {
            program.run(round).await;
        }
        program.check().await;
        for dir in ["root", "out"] {
            make_readable(program.base.path(), Path::new(dir));
        }
        program.check().await;
        let saved = hashes(&program.index);
        assert_eq!(saved, walk(program.root.path()), "every file was read, and saved");
    });
}

// <llm-prose>
/// Gander reports a file again if its timestamps were under two seconds old when last
/// read. We write `probe` to measure elapsed time by the file system's clock.
// </llm-prose>
#[cfg(target_os = "linux")]
fn wait_until_old(file: &Path, probe: &Path) {
    let written = |path: &Path| -> SystemTime {
        let metadata = fs::metadata(path).expect("the file is there");
        metadata.modified().expect("the system has this time")
    };
    let old = written(file) + Duration::from_secs(3);
    while written(probe) < old {
        fs::write(probe, "").expect("file written");
    }
}

// <llm-prose>
/// Other operating systems can report an earlier change again at any moment.
// </llm-prose>
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_couldnt_be_read_is_read_again_without_a_change() {
    let base = new_base();
    let [a, b] = ["a", "b"].map(|name| base.path().join("root").join(name));
    let probe = base.path().join("probe");
    for path in [&a, &b, &probe] {
        fs::write(path, "contents").expect("file written");
    }
    wait_until_old(&b, &probe);
    runtime().block_on(async {
        let mut program = Program::new(base).await;
        let [a, b] = ["a", "b"].map(|name| program.root.path().join(name));
        let updated = program.index.update(&program.root, |state, path| {
            if path == a { Ok(None) } else { hash_file(state, path) }
        });
        let clock = updated.await.expect("index updated");
        program.save();
        let since = program.root.since(clock).await.expect("query answered");
        assert_eq!(changed_paths(&since.changes), [""; 0], "nothing has changed");

        let mut read = async |expected: &[&PathBuf]| {
            let mut reads = Vec::new();
            let updated = program.index.update(&program.root, |state, path| {
                reads.push(path.to_owned());
                hash_file(state, path)
            });
            updated.await.expect("index updated");
            assert_eq!(reads.iter().collect::<Vec<_>>(), expected);
            assert_eq!(hashes(&program.index), walk(program.root.path()));
            program.restart();
        };
        read(&[&a]).await;
        // <llm-prose>
        // The index was saved while `a` was still unread, so reloading it starts over.
        // </llm-prose>
        read(&[&a, &b]).await;
    });
}
