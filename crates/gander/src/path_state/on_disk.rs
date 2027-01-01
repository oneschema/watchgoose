// SPDX-License-Identifier: MPL-2.0

use super::state::PathState;
#[cfg(unix)]
use std::fs::Metadata;
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use watchgoose_core::stat::FileKind;
#[cfg(unix)]
use watchgoose_sys::stat_of_metadata;
use watchgoose_sys::{Link, open_file, stat_file};

const MAX_READ: usize = 64 * 1024;

impl PathState {
    // <llm-prose>
    /// Returns true if `metadata` matches this state's metadata exactly.
    ///
    /// Pass the metadata of a file you have opened, and see
    /// [`matches_file`](Self::matches_file) for what to do when this returns false. This
    /// method exists only on Unix, because on Windows `Metadata` lacks the file ID, link
    /// count, and change time.
    // </llm-prose>
    #[cfg(unix)]
    pub fn matches(&self, metadata: &Metadata) -> bool {
        self.stat().is_some_and(|stat| *stat == stat_of_metadata(metadata))
    }

    // <llm-prose>
    /// Returns true if `file`'s metadata matches this state's metadata exactly.
    ///
    /// Because the tree can change after a query, pass each file you open to this method.
    /// If it returns false, you either opened a different file or the file has changed.
    /// To recover:
    ///
    /// 1. Pass the path to [`WatchedRoot::look_again`](crate::WatchedRoot::look_again),
    ///    in case gander missed a change.
    /// 2. Run another query.
    /// 3. Open the file again.
    /// 4. Check the open file against the path's state in the new result, or against this
    ///    old state if the new result doesn't mention the path.
    ///
    /// The new result can omit the path if another process swapped the file's directory
    /// for another one while you opened the file and then swapped it back.
    ///
    /// Some notes:
    ///
    /// - [`Unknown`](Self::Unknown) has no metadata, so it never matches.
    /// - To read an entire file, use [`read_file`](Self::read_file), which calls this for
    ///   you.
    /// - For a symlink, use [`read_link`](Self::read_link), since opening a symlink
    ///   normally opens its target.
    ///
    /// # Errors
    ///
    /// Returns an error if `file`'s metadata can't be read. On Windows, this happens for
    /// a file opened only for writing.
    // </llm-prose>
    pub fn matches_file(&self, file: &File) -> io::Result<bool> {
        Ok(self.stat() == Some(&stat_file(file)?))
    }

    // <llm-prose>
    /// Returns the target of the symlink at `path`, if it is still the symlink this state
    /// describes.
    ///
    /// `path` must be a full path, such as
    /// [`WatchedRoot::path`](crate::WatchedRoot::path) joined with the path from a query
    /// result.
    ///
    /// If this state doesn't describe a symlink (for example,
    /// [`Unknown`](Self::Unknown)), this always returns `Ok(None)`, so retry only with a
    /// newer state.
    ///
    /// When this state describes a symlink, `Ok(None)` means the symlink has changed or
    /// is gone, and an error means it couldn't be read. In both cases, call
    /// [`WatchedRoot::look_again`](crate::WatchedRoot::look_again), run another query,
    /// and retry with the new state. If the new result doesn't mention the path, retry
    /// with this state (see [`matches_file`](Self::matches_file) for why).
    ///
    /// Prefer this over `std::fs::read_link`, which doesn't tell you which symlink it
    /// read and could read one from another directory that another process briefly
    /// swapped in.
    // </llm-prose>
    pub fn read_link(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        let Some(stat) = self.stat().filter(|stat| stat.kind == FileKind::Symlink) else {
            return Ok(None);
        };
        let link = Link::read(path)?.filter(|link| link.stat == *stat);
        Ok(link.map(|link| link.target))
    }

    // <llm-prose>
    /// Reads the regular file at `path`, if it is still the file this state describes.
    ///
    /// `path`, `Ok(None)`, and errors have the same meaning as in
    /// [`read_link`](Self::read_link). A state that doesn't describe a regular file
    /// always returns `Ok(None)`.
    ///
    /// For each chunk read, this calls `add` with `so_far` and the chunk, then returns
    /// `so_far` (for example, appending to a `Vec` or updating a hasher). If `add`
    /// returns an error, reading stops with that error. The chunks together never exceed
    /// the reported size, but the file can still turn out to have changed, so rely on
    /// `add`'s side effects only once this returns `Ok(Some(_))`.
    ///
    /// This can't detect a write that leaves all of the file's metadata unchanged, which
    /// can happen when a write closely follows another one. After such a write, the next
    /// query usually reports the file again.
    ///
    /// # If the file couldn't be read
    ///
    /// The query result's clock is already past this file, so without another change the
    /// next delta can leave it out, even if you couldn't read it before. If this state
    /// describes a regular file and you received `Ok(None)` or an error, you can't rely
    /// on seeing it again, so keep the path and state and retry later, even if nothing
    /// changes:
    ///
    /// 1. Pass the path to [`WatchedRoot::look_again`](crate::WatchedRoot::look_again),
    ///    in case gander missed a change.
    /// 2. Query what changed since your clock.
    /// 3. If the result lists the path, use the new state. If the path is in `removed`,
    ///    forget it. **If the delta leaves the path out, retry with this state.** A
    ///    `Fresh` result replaces everything you had, including pending retries.
    ///
    /// A `PathState` can't be saved for a later run of your program, so if files remain
    /// unread when it exits, start the next run with a query without a clock.
    /// `examples/index.rs` in the crate's source shows this whole flow.
    // </llm-prose>
    pub fn read_file<T, F>(&self, path: &Path, so_far: T, add: F) -> io::Result<Option<T>>
    where
        F: FnMut(&mut T, &[u8]) -> io::Result<()>,
    {
        let Some(stat) = self.stat().filter(|stat| stat.kind == FileKind::File) else {
            return Ok(None);
        };
        let Some(mut file) = open_file(path)? else { return Ok(None) };
        if !self.matches_file(&file)? {
            return Ok(None);
        }
        let read = read_exactly(&mut file, stat.size, so_far, add)?;
        Ok(if self.matches_file(&file)? { read } else { None })
    }
}

// <llm-prose>
/// Stops after one byte past `size`, so a writer appending to the file can't keep us
/// reading forever.
// </llm-prose>
fn read_exactly<T, R, F>(
    contents: R,
    size: u64,
    mut so_far: T,
    mut add: F,
) -> io::Result<Option<T>>
where
    R: Read,
    F: FnMut(&mut T, &[u8]) -> io::Result<()>,
{
    let mut contents = contents.take(size.saturating_add(1));
    let len = usize::try_from(size).map_or(MAX_READ, |size| size.min(MAX_READ - 1) + 1);
    let mut buffer = vec![0; len];
    let mut total = 0;
    loop {
        match contents.read(&mut buffer) {
            Ok(0) => break,
            Ok(len) => {
                total += len as u64;
                if total > size {
                    return Ok(None);
                }
                add(&mut so_far, &buffer[..len])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok((total == size).then_some(so_far))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn read_all<R: Read>(contents: R, size: u64) -> Option<Vec<u8>> {
        let read = read_exactly(contents, size, Vec::new(), Vec::write_all);
        read.expect("it can be read")
    }

    #[test]
    fn a_growing_file_never_gives_more_than_its_reported_size() {
        for size in [0, 3, MAX_READ, 2 * MAX_READ + 1] {
            let mut left = size;
            let read = read_exactly(io::repeat(0), size as u64, (), |(), piece| {
                left = left.checked_sub(piece.len()).expect("there is room");
                Ok(())
            });
            assert_eq!(read.expect("it can be read"), None, "{size}");
        }
    }

    #[test]
    fn a_file_that_keeps_growing_isnt_read_forever() {
        assert_eq!(read_all(&b"abc"[..], 2), None);
        assert_eq!(read_all(&b"abc"[..], 3), Some(b"abc".to_vec()));
        assert_eq!(read_all(&b"abc"[..], 4), None);
        assert_eq!(read_all(io::repeat(0), 3), None);
    }

    #[test]
    fn reading_ends_if_the_caller_returns_an_error() {
        let stop = |(): &mut (), _: &[u8]| Err(io::Error::other("enough"));
        let result = read_exactly(io::repeat(0), u64::MAX, (), stop);
        assert_eq!(result.expect_err("the caller stops").to_string(), "enough");
    }
}
