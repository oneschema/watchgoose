// SPDX-License-Identifier: MPL-2.0

#[cfg(not(any(unix, windows)))]
compile_error!("watchy's daemon supports Linux, macOS, illumos and Windows");

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::{fs::File, io, path::PathBuf, process::ExitStatus};
use thiserror::Error;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[cfg_attr(windows, expect(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum Lost {
    #[error("{} was deleted", .0.display())]
    Deleted(PathBuf),
    #[error("{} was replaced with another file", .0.display())]
    Replaced(PathBuf),
}

pub fn is_not_running(error: &io::Error) -> bool {
    [io::ErrorKind::ConnectionRefused, io::ErrorKind::NotFound].contains(&error.kind())
}

pub fn is_missing(error: &io::Error) -> bool {
    [io::ErrorKind::NotFound, io::ErrorKind::NotADirectory].contains(&error.kind())
}

pub enum Exit {
    NotYet,
    ByItself(ExitStatus),
    Stopped,
    Unknown(io::Error),
}

#[cfg_attr(windows, expect(dead_code))]
pub enum Opened {
    Special(File),
    Ordinary,
    NoReader,
}

#[cfg_attr(windows, expect(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryState {
    Missing,
    Private,
    OthersCanRead(PathBuf),
    OthersCanWrite(PathBuf),
    OfAnotherUser(PathBuf),
}

pub type Warn = fn(&str);
