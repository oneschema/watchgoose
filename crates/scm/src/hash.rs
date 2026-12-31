// SPDX-License-Identifier: MPL-2.0

use crate::id::ObjectId;
use sha1::{
    Sha1,
    digest::{Digest, Output},
};
use sha2::Sha256;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::{borrow::Cow, io, path::Path};
use tokio_util::sync::CancellationToken;
use watchy::{FileKind, PathState, RelPath, view::Tick};

// <llm-prose>
/// Git's hashes from the last comparison.
///
/// This can hold an entry for every committed file for the lifetime of the watch, so it
/// stores a digest instead of each path to save memory.
// </llm-prose>
#[derive(Debug, Default)]
pub(crate) struct BlobHashes(Vec<(FileVersion, ObjectId)>);

impl BlobHashes {
    pub(crate) fn new(mut hashes: Vec<(FileVersion, ObjectId)>) -> Self {
        hashes.sort_unstable_by_key(|(version, _)| *version);
        Self(hashes)
    }

    pub(crate) fn get(&self, version: FileVersion) -> Option<ObjectId> {
        let found = self.0.binary_search_by_key(&version, |(version, _)| *version);
        found.ok().map(|index| self.0[index].1)
    }
}

// <llm-prose>
/// The key includes the length of Git's hash because the repository can be replaced by
/// one using Git's other hash function.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileVersion([u8; 16]);

impl FileVersion {
    pub(crate) fn new(path: &RelPath, changed: Tick, committed: ObjectId) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(changed.0.to_le_bytes());
        hasher.update(committed.as_bytes().len().to_le_bytes());
        hasher.update(path.as_bytes());
        let hash: [u8; 32] = hasher.finalize().into();
        let (start, _) = hash.as_chunks();
        Self(start[0])
    }
}

// <llm-prose>
/// Returns `None` if the file no longer matches `state` or if Git can't store it.
///
/// Because we hash the bytes on disk, files that Git stores in another form (for example,
/// with Git LFS or converted line endings) count as different.
// </llm-prose>
pub(crate) fn hash_like(
    expected: ObjectId,
    path: &Path,
    state: &PathState,
    stop: &CancellationToken,
) -> io::Result<Option<ObjectId>> {
    Ok(match expected {
        ObjectId::Sha1(_) => {
            hash_blob::<Sha1>(path, state, stop)?.map(|hash| ObjectId::Sha1(hash.into()))
        }
        ObjectId::Sha256(_) => hash_blob::<Sha256>(path, state, stop)?
            .map(|hash| ObjectId::Sha256(hash.into())),
    })
}

fn hash_blob<D: Digest>(
    path: &Path,
    state: &PathState,
    stop: &CancellationToken,
) -> io::Result<Option<Output<D>>> {
    let Some(stat) = state.stat() else { return Ok(None) };
    let start = |size: u64| D::new_with_prefix(format!("blob {size}\0"));
    if stat.kind == FileKind::Symlink {
        let target = state.read_link(path)?;
        return Ok(target
            .as_deref()
            .and_then(stored_target)
            .map(|target| start(target.len() as u64).chain_update(target).finalize()));
    }
    let hasher = state.read_file(path, start(stat.size), |hasher, piece| {
        if stop.is_cancelled() {
            return Err(io::Error::other("nobody needs the comparison any more"));
        }
        hasher.update(piece);
        Ok(())
    })?;
    Ok(hasher.map(D::finalize))
}

#[cfg(unix)]
fn stored_target(target: &Path) -> Option<Cow<'_, [u8]>> {
    Some(target.as_os_str().as_bytes().into())
}

#[cfg(windows)]
fn stored_target(target: &Path) -> Option<Cow<'_, [u8]>> {
    Some(target.to_str()?.replace('\\', "/").into_bytes().into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    #[test]
    fn a_target_is_hashed_as_git_stores_it() {
        let target = stored_target(Path::new(r"..\src\grüße"));
        assert_eq!(target.as_deref(), Some("../src/grüße".as_bytes()));
        let half_of_a_pair = OsString::from_wide(&[0xD800]);
        assert_eq!(stored_target(Path::new(&half_of_a_pair)), None);
    }
}
