// SPDX-License-Identifier: MPL-2.0

use crate::system::Lost;
use std::{fs::File, io, path::Path};

// <llm-prose>
/// No other program can delete the daemon's named pipe or create one with the same name,
/// so this does nothing.
// </llm-prose>
#[derive(Clone, Debug)]
pub struct OwnFile;

impl OwnFile {
    pub fn opened(_path: &Path, _file: &File) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn find_loss(&self) -> io::Result<Option<Lost>> {
        Ok(None)
    }
}
