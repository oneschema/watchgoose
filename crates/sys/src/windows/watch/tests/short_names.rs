// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests changes made through Windows short names such as `LONGFI~1.TXT`.
//!
//! Events report the short name, whereas directory listings put only the long name in the
//! view.
// </llm-prose>

use super::support::*;
use std::{ffi::OsString, os::windows::ffi::OsStringExt as _};
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

const FILE: &str = "Long file name.txt";
const DIR: &str = "Long directory name";

fn short_path(path: &Path) -> Option<PathBuf> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut short = [0u16; 1024];
    // <llm-prose>
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that lives until the call returns.
    // `short` is valid for writes of `short.len()` `u16` units, matching the length
    // passed as `u32`, and nothing else accesses it during the call.
    // </llm-prose>
    let units = unsafe {
        GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32)
    };
    let units = units as usize;
    assert!(0 < units && units < short.len(), "the short path can be read: {units}");
    let short = PathBuf::from(OsString::from_wide(&short[..units]));
    let (name, long) = (short.file_name()?, path.file_name()?);
    (name != long).then(|| path.with_file_name(name))
}

type Change = fn(&Path, &Path, &Path) -> io::Result<Option<File>>;
const CHANGES: &[(&str, Change)] = &[
    ("a write", |_, file, _| fs::write(file, "written").map(|()| None)),
    ("a write through a handle that stays open", |_, file, _| {
        let mut file = OpenOptions::new().write(true).open(file)?;
        file.write_all(b"written through an open handle")?;
        file.sync_all()?;
        Ok(Some(file))
    }),
    ("a removal", |_, file, _| fs::remove_file(file).map(|()| None)),
    ("a rename away", |parent, file, _| {
        fs::rename(file, parent.join("moved away.txt")).map(|()| None)
    }),
    ("a rename onto the name", |parent, file, _| {
        fs::rename(parent.join("spare.txt"), file).map(|()| None)
    }),
    // <llm-prose>
    // The new file inherits the deleted file's long name, and no event reports it.
    // </llm-prose>
    ("a removal and a new file", |_, file, _| {
        fs::remove_file(file)?;
        fs::write(file, "a new file").map(|()| None)
    }),
    ("a removal, a new file and its removal", |_, file, _| {
        fs::remove_file(file)?;
        fs::write(file, "a new file")?;
        fs::remove_file(file).map(|()| None)
    }),
    ("a new file in the directory", |_, _, dir| {
        fs::write(dir.join("new.txt"), "new").map(|()| None)
    }),
    ("a new directory in the directory", |_, _, dir| {
        fs::create_dir(dir.join("new")).map(|()| None)
    }),
    ("a write in the directory", |_, _, dir| {
        fs::write(dir.join("inside.txt"), "written").map(|()| None)
    }),
    ("a removal in the directory", |_, _, dir| {
        fs::remove_file(dir.join("inside.txt")).map(|()| None)
    }),
];

// <llm-prose>
// Journal records would lead watchy to most of these files, so we also test with the
// journal hidden to rely on events alone.
// </llm-prose>
#[test]
fn a_sync_finds_a_change_through_a_short_name() {
    for hides_journal in [false, true] {
        for (name, change) in CHANGES {
            let (_dir, root) = temp_root();
            let parent = root.join("t");
            fs::create_dir_all(parent.join(DIR)).expect("the directories are made");
            for file in [parent.join(FILE), parent.join("spare.txt")] {
                fs::write(file, "x").expect("the file is written");
            }
            fs::write(parent.join(DIR).join("inside.txt"), "x")
                .expect("the file is written");
            let short_paths = [FILE, DIR].map(|long| short_path(&parent.join(long)));
            let [Some(file), Some(dir)] = short_paths else {
                println!("skipped: this volume gives files no short names");
                return;
            };
            let mut watcher = Watcher::new(&root);
            watcher.hide_journal(hides_journal);
            watcher.settle();
            let before = watcher.view();
            let _held = change(&parent, &file, &dir).expect("the change works");
            watcher.sync(SyncMode::Events);
            let after = watcher.view();
            assert_ne!(after, before, "{name}: {:?}", watcher.log);
            assert_eq!(
                after,
                view_from_scratch(&root),
                "{name}, the journal is hidden: {hides_journal}: {:?}",
                watcher.log
            );
        }
    }
}
