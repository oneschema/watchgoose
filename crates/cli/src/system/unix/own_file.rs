// SPDX-License-Identifier: MPL-2.0

use crate::system::{Lost, is_missing};
use gander::{DeviceId, FileId, Ino};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// <llm-prose>
/// A file the daemon created or locked that others find by path.
///
/// Another program can delete it, and a second daemon can then put its own file there.
/// While we keep the file open or the socket bound, no other file gets its `FileId`.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct OwnFile {
    path: PathBuf,
    id: FileId,
}

impl OwnFile {
    pub fn opened(path: &Path, file: &File) -> io::Result<Self> {
        Ok(Self { path: path.to_owned(), id: id_of(&file.metadata()?) })
    }

    pub fn at(path: &Path) -> io::Result<Self> {
        Ok(Self { path: path.to_owned(), id: id_of(&fs::symlink_metadata(path)?) })
    }

    // <llm-prose>
    /// Checks whether the path still leads to our file. An error means we can't tell.
    /// This can block.
    // </llm-prose>
    pub fn find_loss(&self) -> io::Result<Option<Lost>> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if id_of(&metadata) == self.id => Ok(None),
            Ok(_) => Ok(Some(Lost::Replaced(self.path.clone()))),
            Err(error) if is_missing(&error) => {
                Ok(Some(Lost::Deleted(self.path.clone())))
            }
            Err(error) => Err(error),
        }
    }
}

fn id_of(metadata: &Metadata) -> FileId {
    FileId::from_unix(DeviceId(metadata.dev()), Ino(metadata.ino()))
}
