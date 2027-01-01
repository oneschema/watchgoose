// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Manages the Windows `watchman.exe` launcher that starts `watchgoose.exe`.
//!
//! On Windows, `watchgoose install` can't rely on a symlink for `watchman.exe`, because
//! creating one requires Developer Mode or a privilege, and Windows blocks symlinks
//! created without administrator rights over SSH. Instead, `watchman.exe` is a copy of
//! `watchgoose.exe` that only starts the `watchgoose.exe` recorded in a file beside it.
//!
//! Updating `watchgoose.exe` doesn't update that copy, so a `watchman.exe` from an older
//! version has to be able to start any later version. Because of this, don't change the
//! names in [`Record`] or the way `watchman.exe` starts `watchgoose.exe`.
// </llm-prose>

use super::{imp::is_watchman, watchman::TOOL_LABEL};
use crate::{
    content::Sha1Hash,
    logging::print_line,
    system::{SharedLifetime, is_missing, leave_console_events_to_child, plain_path},
};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, exit},
};
use tempfile::NamedTempFile;

#[derive(Debug, Deserialize, Serialize)]
struct Record {
    watchgoose: PathBuf,
    // <llm-prose>
    /// The hash of `watchman.exe`. `watchgoose uninstall` verifies this hash before
    /// deleting `watchman.exe`, so it never removes a different program that was put in
    /// its place.
    // </llm-prose>
    sha1: String,
}

impl Record {
    fn path(starter: &Path) -> PathBuf {
        starter.with_extension("watchgoose.json")
    }

    fn read(starter: &Path) -> io::Result<Option<Self>> {
        match fs::read(Self::path(starter)) {
            Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

// <llm-prose>
/// Creates `watchman.exe` and its record without replacing anybody else's file.
// </llm-prose>
pub fn create(watchgoose: &Path, starter: &Path) -> io::Result<()> {
    if fs::symlink_metadata(starter).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let program = fs::read(watchgoose)?;
    let record = Record {
        watchgoose: plain_path(watchgoose).to_owned(),
        sha1: Sha1Hash::of(&program).to_hex(),
    };
    let record = staged(starter, &serde_json::to_vec(&record)?)?;
    let program = staged(starter, &program)?;
    let record_path = Record::path(starter);
    // <llm-prose>
    // A record without a `watchman.exe` is left over from an installation that was
    // interrupted.
    // </llm-prose>
    let is_left_over = Record::read(starter).is_ok_and(|record| record.is_some());
    // <llm-prose>
    // Write the record file first. If `watchman.exe` existed without a record, it would run
    // as watchgoose itself instead of starting the installed `watchgoose.exe`, and would
    // go out of date unnoticed when watchgoose is updated.
    // </llm-prose>
    if is_left_over {
        record.persist(&record_path)?;
    } else {
        record.persist_noclobber(&record_path)?;
    }
    if let Err(error) = program.persist_noclobber(starter) {
        // <llm-prose>
        // If another `watchgoose install` was faster, the record belongs to its
        // `watchman.exe`.
        // </llm-prose>
        if !starter.exists() {
            let _ = fs::remove_file(&record_path);
        }
        return Err(error.into());
    }
    Ok(())
}

fn staged(starter: &Path, contents: &[u8]) -> io::Result<NamedTempFile> {
    let dir = starter.parent().expect("a program is in a directory");
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(contents)?;
    Ok(file)
}

pub fn is_ours(watchgoose: &Path, starter: &Path) -> bool {
    let Ok(Some(record)) = Record::read(starter) else { return false };
    // <llm-prose>
    // The path to the current executable preserves whatever letter case the shell used to
    // invoke it, so `watchgoose install` and `watchgoose uninstall` can see different
    // casing for the same binary.
    // </llm-prose>
    let watchgoose = plain_path(watchgoose).as_os_str();
    record.watchgoose.as_os_str().eq_ignore_ascii_case(watchgoose)
        && fs::read(starter)
            .is_ok_and(|program| Sha1Hash::of(&program).to_hex() == record.sha1)
}

pub fn remove(starter: &Path) -> io::Result<()> {
    fs::remove_file(starter)?;
    fs::remove_file(Record::path(starter))
}

// <llm-prose>
/// Checks whether the current executable is the `watchman.exe` launcher created by
/// `watchgoose install`, and if so, starts `watchgoose.exe` and exits with its exit code.
/// Otherwise, this function returns so the caller can continue normally.
// </llm-prose>
pub fn run_if_starter(args: &[OsString]) {
    let Ok(this) = env::current_exe() else { return };
    if !is_watchman(this.as_os_str()) {
        return;
    }
    let watchgoose = match Record::read(&this) {
        Ok(None) => return,
        Ok(Some(record)) => record.watchgoose,
        Err(error) => {
            let record = Record::path(&this);
            fail(&this, &format!("can't read {}: {error}", record.display()));
        }
    };
    // <llm-prose>
    // Even if one of these setup steps fails, we still start `watchgoose.exe`. Failing
    // here only affects what happens if `watchman.exe` is killed or interrupted.
    // </llm-prose>
    let lifetime = SharedLifetime::start().ok();
    let _ = leave_console_events_to_child();
    let status = Command::new(&watchgoose).arg("watchman").args(args).spawn();
    let status = status.and_then(|mut child| {
        // <llm-prose>
        // Windows doesn't let anybody rename or delete a program's current directory. The
        // daemon leaves the directory it was started in, so this process does too.
        // </llm-prose>
        let _ = env::set_current_dir(this.parent().expect("a program is in a directory"));
        child.wait()
    });
    match status {
        Ok(status) => {
            if let Some(lifetime) = lifetime {
                let _ = lifetime.end();
            }
            exit(status.code().expect("processes always have an exit code here"))
        }
        Err(error) => {
            fail(&this, &format!("can't start {}: {error}", watchgoose.display()))
        }
    }
}

fn fail(this: &Path, problem: &str) -> ! {
    let message = format!(
        "{problem}. If you moved or deleted watchgoose, delete {}, and run `watchgoose \
         install` again if you still use watchgoose",
        this.display()
    );
    print_line(TOOL_LABEL, &message);
    exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unchanged_starter_for_this_program_is_ours() {
        let dir = tempfile::tempdir().expect("directory created");
        let [watchgoose, starter] =
            ["watchgoose.exe", "watchman.exe"].map(|name| dir.path().join(name));
        fs::write(&watchgoose, "one build").expect("file written");
        assert!(!is_ours(&watchgoose, &starter));
        create(&watchgoose, &starter).expect("starter created");
        assert!(is_ours(&watchgoose, &starter));
        fs::write(&watchgoose, "a later build").expect("file written");
        assert!(is_ours(&watchgoose, &starter), "updating watchgoose changes nothing");
        assert!(!is_ours(&dir.path().join("other.exe"), &starter));
        create(&watchgoose, &starter).expect_err("an existing file isn't replaced");
        assert!(is_ours(&watchgoose, &starter), "a failed attempt changes nothing");
        fs::write(&starter, "another program").expect("file written");
        assert!(!is_ours(&watchgoose, &starter));

        fs::remove_file(&starter).expect("file removed");
        create(&watchgoose, &starter).expect("a record that is left over doesn't matter");
        remove(&starter).expect("both files are there");
        let record = Record::path(&starter);
        fs::write(&record, "somebody else's").expect("file written");
        create(&watchgoose, &starter).expect_err("that file isn't replaced");
        assert_eq!(fs::read(&record).expect("file read"), b"somebody else's");
        let count = fs::read_dir(dir.path()).expect("directory read").count();
        assert_eq!(count, 2, "nothing else is left");
    }
}
