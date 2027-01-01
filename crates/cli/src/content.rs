// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    fields::TimeUnit,
    file::{Found, Version},
    system::{access_time_of, is_missing},
    value::Value,
};
use gander::{
    FileKind, LocalRoot, PathState, RelPath,
    view::{Latest, Tick},
};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tracing::warn;

// <llm-prose>
/// A root's path for opening files on disk, as opposed to the client-facing `Root::path`.
///
/// On Windows, this carries the `\\?\` prefix. Without it, Windows rewrites some names,
/// opening `notes` instead of `notes.` or a device instead of a file named `nul`.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct DiskRoot<'a>(&'a Path);

impl<'a> DiskRoot<'a> {
    pub fn new(watched: &'a LocalRoot) -> Self {
        Self(watched.path())
    }

    pub fn join(self, path: &RelPath) -> PathBuf {
        self.0.join(path.to_path_buf())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Read(Value),
    NotApplicable,
    Changed,
    Failed(String),
}

impl Content {
    fn of_kind<F>(kind: FileKind, version: &Version, read: F) -> Self
    where
        F: FnOnce(&PathState) -> io::Result<Option<Value>>,
    {
        let state = match &version.state {
            Latest::Present(state) => state,
            Latest::Deleted { .. } => return Self::NotApplicable,
        };
        match state {
            PathState::Known { stat } if stat.kind == kind => {}
            PathState::Known { .. } | PathState::UnreadableDir { .. } => {
                return Self::NotApplicable;
            }
            PathState::Unknown { error } => return Self::Failed(error.to_string()),
        }
        match read(state) {
            Ok(Some(value)) => Self::Read(value),
            Ok(None) => Self::Changed,
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sha1Hash([u8; 20]);

impl Sha1Hash {
    #[cfg(windows)]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha1::digest(bytes).into())
    }

    pub fn to_hex(self) -> String {
        let mut hex = String::with_capacity(2 * self.0.len());
        for byte in self.0 {
            write!(hex, "{byte:02x}").expect("writing to a string can't fail");
        }
        hex
    }
}

#[derive(Debug)]
pub struct HashCache {
    state: Mutex<CacheState>,
}

impl HashCache {
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(CacheState {
                hashes: HashMap::new(),
                by_use: BTreeMap::new(),
                limit,
                latest_use: UseId(0),
                stats: CacheStats::default(),
            }),
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.lock().stats
    }

    pub fn sha1(
        &self,
        root: DiskRoot<'_>,
        path: &RelPath,
        version: &Version,
        caller: &Caller,
    ) -> Content {
        Content::of_kind(FileKind::File, version, |state| {
            let key = ContentKey { path: path.clone(), changed: version.changed.tick };
            let cached = self.lock().get(&key);
            let hash = match cached {
                Some(hash) => hash,
                None => {
                    let path = root.join(path);
                    let read = state.read_file(&path, Sha1::new(), |hasher, piece| {
                        caller.check().map_err(io::Error::other)?;
                        hasher.update(piece);
                        Ok(())
                    })?;
                    let Some(hasher) = read else { return Ok(None) };
                    let hash = Sha1Hash(hasher.finalize().into());
                    self.lock().insert(key, hash);
                    hash
                }
            };
            Ok(Some(Value::Text(hash.to_hex())))
        })
    }

    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().expect("the cache doesn't panic")
    }
}

// <llm-prose>
/// Keying on path and the last-changed tick lets us reuse a cached hash without opening
/// the file. When the kernel reports a write, watchgoose records a change even if the
/// metadata is unchanged.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ContentKey {
    path: RelPath,
    changed: Tick,
}

#[derive(Debug)]
struct CacheState {
    hashes: HashMap<ContentKey, CachedHash>,
    by_use: BTreeMap<UseId, ContentKey>,
    limit: usize,
    latest_use: UseId,
    stats: CacheStats,
}

impl CacheState {
    fn get(&mut self, key: &ContentKey) -> Option<Sha1Hash> {
        let Some(cached) = self.hashes.get_mut(key) else {
            self.stats.misses += 1;
            return None;
        };
        self.stats.hits += 1;
        self.latest_use = UseId(self.latest_use.0 + 1);
        self.by_use.remove(&cached.last_use);
        cached.last_use = self.latest_use;
        self.by_use.insert(self.latest_use, key.clone());
        Some(cached.hash)
    }

    fn insert(&mut self, key: ContentKey, hash: Sha1Hash) {
        self.stats.stores += 1;
        self.latest_use = UseId(self.latest_use.0 + 1);
        let cached = CachedHash { hash, last_use: self.latest_use };
        if let Some(old) = self.hashes.insert(key.clone(), cached) {
            self.by_use.remove(&old.last_use);
        }
        self.by_use.insert(self.latest_use, key);
        while self.hashes.len() > self.limit {
            let (_, oldest) = self.by_use.pop_first().expect("each hash has a last use");
            self.hashes.remove(&oldest);
            self.stats.evictions += 1;
        }
        self.stats.size = self.hashes.len();
    }
}

#[derive(Debug)]
struct CachedHash {
    hash: Sha1Hash,
    last_use: UseId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct UseId(u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: usize,
    pub misses: usize,
    pub evictions: usize,
    pub stores: usize,
    pub size: usize,
}

pub fn symlink_target(root: DiskRoot<'_>, path: &RelPath, version: &Version) -> Content {
    Content::of_kind(FileKind::Symlink, version, |state| {
        let target = state.read_link(&root.join(path))?;
        Ok(target.map(|target| Value::path(&target)))
    })
}

// <llm-prose>
/// Reads the current access time of the file found at `path`.
///
/// Watchgoose's view doesn't record access times, because if it did, reading a file would
/// count as changing it.
// </llm-prose>
pub fn access_time(
    root: DiskRoot<'_>,
    path: &RelPath,
    version: &Version,
    unit: TimeUnit,
) -> Content {
    let file = Found::Copied(version);
    let Some(stat) = file.stat().filter(|_| file.exists()) else {
        return Content::NotApplicable;
    };
    let path = root.join(path);
    match access_time_of(&path) {
        Ok((id, accessed)) if id == stat.id => Content::Read(unit.convert(accessed)),
        Ok(_) => Content::Changed,
        Err(error) if is_missing(&error) => Content::Changed,
        Err(error) => {
            warn!("lstat({}) -> {error}", path.display());
            Content::NotApplicable
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::file::testing::empty_version;

    #[test]
    fn the_least_recently_used_hash_is_evicted() {
        let cache = HashCache::new(2);
        let mut state = cache.lock();
        let key = |name: &str| {
            let path = RelPath::new(name.as_bytes()).expect("path is valid");
            ContentKey { path, changed: Tick(1) }
        };
        let hash = |byte| Sha1Hash([byte; 20]);
        state.insert(key("a"), hash(1));
        state.insert(key("b"), hash(2));
        assert_eq!(state.get(&key("a")), Some(hash(1)));
        state.insert(key("c"), hash(3));
        assert_eq!(state.get(&key("a")), Some(hash(1)));
        assert_eq!(state.get(&key("b")), None);
        assert_eq!(state.get(&key("c")), Some(hash(3)));
        let expected =
            CacheStats { hits: 3, misses: 1, evictions: 1, stores: 3, size: 2 };
        assert_eq!(state.stats, expected);
    }

    #[test]
    fn a_file_that_is_gone_has_changed() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = RelPath::new(b"gone").expect("path is valid");
        let version = empty_version(FileKind::File);
        let cache = HashCache::new(10);
        let hash = cache.sha1(DiskRoot(dir.path()), &path, &version, &Caller::internal());
        assert_eq!(hash, Content::Changed);
        let version = empty_version(FileKind::Symlink);
        assert_eq!(
            symlink_target(DiskRoot(dir.path()), &path, &version),
            Content::Changed
        );
    }
}
