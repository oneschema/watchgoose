// SPDX-License-Identifier: 0BSD

// <llm-prose>
//! Keeps an index file of hashes for a directory up to date across restarts, crashes, and
//! errors.
//!
//! The index has hashes for the files that could be read, within gander's known limits.
//! Files that can't be read yet stay pending, and files below an unreadable directory are
//! left out.
//!
//! Pass the watched directory and the index file path. Keep the index file outside the
//! watched directory, or saving it triggers a change that causes another save.
// </llm-prose>

use gander::{
    Changes, Clock, FileKind, Filter, Gander, PathState, Query, RelPath, Wait,
    WatchedRoot,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    env,
    error::Error,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let paths: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [dir, saved] = &paths[..] else {
        return Err("usage: index DIR INDEX_FILE".into());
    };
    loop {
        // <llm-prose>
        // On any error, we discard unsaved work and reload the last saved index, and its
        // clock makes gander report everything since that save again.
        // </llm-prose>
        let Err(error) = follow(dir, saved).await;
        eprintln!("{error}; starting again in 10 seconds");
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn follow(dir: &Path, saved: &Path) -> Result<Infallible, Box<dyn Error>> {
    let root = Gander::connect_watchgoose().await?.watch(dir).await?;
    let mut index = Index::load(saved);
    loop {
        let clock = index.update(&root, hash_file).await?;
        index.save(saved)?;
        let pending = index.pending().len();
        println!("{} files, and {pending} to read", index.files.len() - pending);
        // <llm-prose>
        // The timeout bounds how long we wait when the directory keeps changing, and lets
        // us retry files that `update` couldn't read.
        // </llm-prose>
        let settle = Duration::from_millis(100);
        let timeout = Some(Duration::from_secs(60));
        root.wait(Wait { after: clock, settle, timeout }).await?;
    }
}

#[derive(Default)]
pub struct Index {
    clock: Option<Clock>,
    pub files: BTreeMap<RelPath, Entry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Hashed(u64),
    // <llm-prose>
    /// A file we haven't read yet, with the state gander last reported for it.
    // </llm-prose>
    Pending(PathState),
}

impl Index {
    // <llm-prose>
    /// Starts with an empty index if none is usable. Without a clock, the first query
    /// returns a fresh result.
    // </llm-prose>
    pub fn load(saved: &Path) -> Self {
        Self::parse(saved).unwrap_or_default()
    }

    // <llm-prose>
    /// Deserializing `u64` intentionally rejects `null` hashes, which represent pending
    /// files. Because the saved clock is already past those files, a query with it might
    /// not report them again.
    // </llm-prose>
    fn parse(saved: &Path) -> Result<Self, Box<dyn Error>> {
        let (clock, saved): (String, Vec<(Vec<u8>, u64)>) =
            serde_json::from_slice(&fs::read(saved)?)?;
        let mut files = BTreeMap::new();
        for (path, hash) in saved {
            files.insert(RelPath::new(&path)?, Entry::Hashed(hash));
        }
        Ok(Self { clock: Some(clock.parse()?), files })
    }

    // <llm-prose>
    /// Saves the clock and files together with a rename (in a database, use a single
    /// transaction).
    ///
    /// We omit `fsync` even though a power failure can leave a broken index, because the
    /// saved clock is useless after a system restart anyway.
    // </llm-prose>
    pub fn save(&self, saved: &Path) -> io::Result<()> {
        let clock = self.clock.map(|clock| clock.to_string());
        let files = self.files.iter().map(|(path, entry)| match entry {
            Entry::Hashed(hash) => (path.as_bytes(), Some(hash)),
            Entry::Pending(_) => (path.as_bytes(), None),
        });
        let json = serde_json::to_vec(&(clock, files.collect::<Vec<_>>()))?;
        let mut file = NamedTempFile::new_in(saved.parent().unwrap_or(saved))?;
        file.write_all(&json)?;
        file.persist(saved)?;
        Ok(())
    }

    fn pending(&self) -> Vec<RelPath> {
        let pending = |(path, entry): (&RelPath, &Entry)| match entry {
            Entry::Hashed(_) => None,
            Entry::Pending(_) => Some(path.clone()),
        };
        self.files.iter().filter_map(pending).collect()
    }

    // <llm-prose>
    /// Applies changes since the last update.
    ///
    /// If this fails, the index can be left partly updated, so reload the saved one.
    // </llm-prose>
    pub async fn update<F>(
        &mut self,
        root: &WatchedRoot,
        mut hash_file: F,
    ) -> Result<Clock, Box<dyn Error>>
    where
        F: FnMut(&PathState, &Path) -> io::Result<Option<u64>>,
    {
        // <llm-prose>
        // A pending file may be missing from the next result, so the index keeps it and
        // tries reading it again itself. Calling `look_again` makes gander look at those
        // paths in case it missed a change.
        // </llm-prose>
        let pending = self.pending();
        if !pending.is_empty() {
            root.look_again(pending).await?;
        }
        // <llm-prose>
        // A clock matches only the filter it was saved with, so delete the index if you
        // change the filter.
        // </llm-prose>
        let filter = Filter::Kind(FileKind::File);
        let query = Query { since: self.clock, filter, ..Query::default() };
        let result = root.query(query).await?;
        // <llm-prose>
        // Files under an unreadable directory are omitted from fresh results and listed
        // in `removed` in deltas, though they may still exist. This index drops them,
        // whereas a program copying deletions (such as a backup) must keep them.
        // </llm-prose>
        for dir in &result.unreadable {
            eprintln!("the index lacks what is in `{}`: {}", dir.path, dir.error);
        }
        let changed = match result.changes {
            Changes::Fresh { files } => {
                self.files.clear();
                files
            }
            Changes::Delta { changed, removed } => {
                for file in removed {
                    self.files.remove(&file.path);
                }
                changed
            }
            Changes::FreshWithoutFiles => unreachable!("the query asks for the files"),
        };
        for file in changed {
            self.files.insert(file.path, Entry::Pending(file.state));
        }
        for (path, entry) in &mut self.files {
            let Entry::Pending(state) = *entry else { continue };
            let path = root.path().join(path.to_path_buf());
            if let Some(hash) = hash_file(&state, &path)? {
                *entry = Entry::Hashed(hash);
            }
        }
        // <llm-prose>
        // This clock predates reading the files, so the next update hears about anything
        // that changed while we hashed them.
        // </llm-prose>
        self.clock = Some(result.clock);
        Ok(result.clock)
    }
}

// <llm-prose>
/// Returns `Ok(None)` if the file can't be read or no longer matches what gander
/// reported. An `Err` is reserved for your own failures, which abort the update.
// </llm-prose>
pub fn hash_file(state: &PathState, path: &Path) -> io::Result<Option<u64>> {
    let hash = state.read_file(path, 0xcbf2_9ce4_8422_2325, |hash: &mut u64, piece| {
        for byte in piece {
            *hash = (*hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
        Ok(())
    });
    Ok(hash.unwrap_or_else(|error| {
        eprintln!("can't read `{}` yet: {error}", path.display());
        None
    }))
}
