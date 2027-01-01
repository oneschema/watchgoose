// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! When the illumos kernel can't allocate memory for an event port, a file can go
//! unwatched or an event can be dropped without an error. The kernel only counts these
//! failures, in the `unix:0:port_cache:alloc_fail` kstat.
// </llm-prose>

use crate::convert::{errno, io_errno};
use kstat_rs::{Ctl, Data, Error as KstatError, Kstat, Named, NamedData};
use rustix::io::Errno as RawErrno;
use std::{mem, sync::Mutex};
use watchgoose_core::{errno::Errno, ports::FailedAllocations};

// <llm-prose>
/// All roots share one `Counter` because opening one takes about a millisecond and 1 MiB
/// of memory.
// </llm-prose>
static COUNTER: Mutex<Option<Counter>> = Mutex::new(None);

// <llm-prose>
/// The count is system-wide. The caller must have created an event port first, because
/// the kstat doesn't exist until then.
// </llm-prose>
pub(crate) fn failed_allocations() -> Result<FailedAllocations, Errno> {
    let mut shared = COUNTER.lock().expect("no thread panicked with this lock");
    let counter = match shared.take() {
        Some(counter) => counter,
        None => Counter::open()?,
    };
    // <llm-prose>
    // We drop `counter` on a failed read because it would never find a kstat that the
    // kernel removed and recreated.
    // </llm-prose>
    let failed = counter.read()?;
    *shared = Some(counter);
    Ok(failed)
}

#[derive(Debug)]
struct Counter {
    // <llm-prose>
    /// This points into memory that is freed when `ctl` is dropped, despite the `'static`
    /// lifetime. The compiler won't catch a use-after-free, so:
    ///
    /// - Keep `kstat` and every copy of it inside `Counter`.
    /// - Keep any `Data<'static>` that `Ctl::read` returns for it inside `Counter`.
    /// - Don't call `Ctl::update`, which can free some of that memory while `ctl` exists.
    // </llm-prose>
    kstat: Kstat<'static>,
    ctl: Ctl,
}

impl Counter {
    fn open() -> Result<Self, Errno> {
        let ctl = Ctl::new().map_err(kstat_errno)?;
        let kstat = ctl.filter(Some("unix"), Some(0), Some("port_cache")).next();
        let kstat = kstat.ok_or(errno(RawErrno::NOENT))?;
        // <llm-prose>
        // SAFETY: This transmute changes only the lifetime, so the value stays a valid
        // `Kstat`. It borrows memory allocated by `libkstat` for `ctl`, which doesn't
        // move when `ctl` moves and is freed only when `ctl` is dropped or updated. Both
        // fields live in `Counter` and drop together, nothing calls `Ctl::update`, and
        // `Kstat` has no destructor that could read the memory after `ctl` frees it.
        // </llm-prose>
        let kstat = unsafe { mem::transmute::<Kstat<'_>, Kstat<'static>>(kstat) };
        Ok(Self { kstat, ctl })
    }

    fn read(&self) -> Result<FailedAllocations, Errno> {
        let mut kstat = self.kstat;
        let Data::Named(values) = self.ctl.read(&mut kstat).map_err(kstat_errno)? else {
            return Err(errno(RawErrno::NOENT));
        };
        let failed = values.into_iter().find_map(|value| match value {
            Named { name: "alloc_fail", value: NamedData::UInt64(count) } => Some(count),
            Named { .. } => None,
        });
        failed.map(FailedAllocations).ok_or(errno(RawErrno::NOENT))
    }
}

fn kstat_errno(error: KstatError) -> Errno {
    match error {
        KstatError::Io(error) => io_errno(error),
        KstatError::InvalidString
        | KstatError::InvalidType(_)
        | KstatError::InvalidNamedType(_)
        | KstatError::NullData => errno(RawErrno::INVAL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::illumos::IllumosPort;
    use std::{path::PathBuf, process::Command};

    #[test]
    fn the_counter_is_the_one_that_kstat_shows() {
        let _port = IllumosPort::new(PathBuf::from("/")).expect("a port is available");
        let read = || failed_allocations().expect("the counter is readable");
        let before = read();
        let output = Command::new("kstat")
            .args(["-p", "unix:0:port_cache:alloc_fail"])
            .output()
            .expect("kstat started");
        let shown = String::from_utf8(output.stdout).expect("kstat prints text");
        let shown = shown.split_whitespace().last().expect("kstat knows the counter");
        let shown = FailedAllocations(shown.parse().expect("the counter is a number"));
        assert!(before.0 <= shown.0 && shown.0 <= read().0, "{before:?}, {shown:?}");
    }
}
