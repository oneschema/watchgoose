// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! On Windows, gander uses only checks of the file, because an open file handle would
//! prevent renaming directories above the file.
// </llm-prose>

use super::imp::CHECK_INTERVAL;
use crate::windows::{self, EventSource, errno_of, os_errno, stat_file};
use std::{
    convert::Infallible,
    ffi::OsString,
    fs::OpenOptions,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt},
};
use watchgoose_core::{
    errno::Errno,
    file_watch::{
        EventsLost, FileEvent, FilePath, FileQueue, FileSys, LastLink, Opened, Rules,
    },
    path::Name,
    stat::{Stat, Timestamp},
    wtf8,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_NAME, ERROR_NOT_SUPPORTED},
    Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES},
};

#[derive(Debug)]
pub struct FileCalls;

impl FileSys for FileCalls {
    type Object = Infallible;

    fn now(&mut self) -> Timestamp {
        windows::now()
    }

    fn stat(&mut self, path: &FilePath, _last: LastLink) -> Result<Stat, Errno> {
        let wide = wtf8::to_wide(path.as_bytes());
        let wide = wide.ok_or(os_errno(ERROR_INVALID_NAME as i32))?;
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(OsString::from_wide(&wide))
            .map_err(|error| errno_of(&error))?;
        stat_file(&file).map_err(|error| errno_of(&error))
    }

    fn open(
        &mut self,
        _path: &FilePath,
        _last: LastLink,
    ) -> Result<Opened<Infallible>, Errno> {
        Err(os_errno(ERROR_NOT_SUPPORTED as i32))
    }

    fn stat_in(&mut self, directory: &Infallible, _name: &Name) -> Result<Stat, Errno> {
        match *directory {}
    }
}

#[derive(Debug)]
pub struct NativeQueue;

impl NativeQueue {
    pub fn new() -> Result<Self, Errno> {
        Ok(Self)
    }

    pub fn event_source(&self) -> Option<EventSource> {
        None
    }
}

impl FileQueue for NativeQueue {
    type Object = Infallible;
    type Watch = Infallible;

    fn rules(&self) -> Rules {
        Rules { check_interval: CHECK_INTERVAL, events: None }
    }

    fn register(
        &mut self,
        opened: Opened<Infallible>,
        _current: Option<Infallible>,
    ) -> Result<Infallible, Errno> {
        match opened.object {}
    }

    fn release(&mut self, watch: Infallible) {
        match watch {}
    }

    fn read(
        &mut self,
        _events: &mut Vec<FileEvent<Infallible>>,
    ) -> Result<(), EventsLost> {
        Ok(())
    }
}
