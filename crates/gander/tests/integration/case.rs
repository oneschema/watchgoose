// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! If a volume treats two names as one, such as `Readme` and `README` on most macOS
//! volumes, their spelling keys must match or gander can miss a change.
// </llm-prose>

use crate::helpers::test_dir;
use gander::{Ino, Name};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::ErrorKind,
    path::Path,
};
use watchgoose_sys::CaseSensitivity;

// <llm-prose>
// This is macOS's `EILSEQ` value, because macOS is the only system that refuses any of
// these names.
// </llm-prose>
const EILSEQ: i32 = 92;

// <llm-prose>
// Fewer collisions than this wouldn't compare enough keys to mean much. Windows treats
// fewer names as equal than APFS does because its table maps only one UTF-16 unit to one
// unit.
// </llm-prose>
#[cfg(not(windows))]
const FEWEST_JOINED: usize = 1_000;
#[cfg(windows)]
const FEWEST_JOINED: usize = 900;

// <llm-prose>
/// We include `lower.to_uppercase()` because it can differ from `c.to_uppercase()`. For
/// example, `ẞ` lowercases to `ß`, which uppercases to `SS`.
// </llm-prose>
fn cased_strings() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for c in ('\u{1}'..=char::MAX).filter(|c| *c != '/') {
        let lower = c.to_lowercase().to_string();
        let upper = c.to_uppercase().to_string();
        let upper_of_lower = lower.to_uppercase();
        let same = c.to_string();
        if lower != same || upper != same {
            found.extend([same, lower, upper, upper_of_lower]);
        }
    }
    found
}

#[cfg(unix)]
fn ino_of(path: &Path) -> Ino {
    use std::os::unix::fs::MetadataExt;
    Ino(std::fs::metadata(path).expect("the file is there").ino())
}

#[cfg(windows)]
fn ino_of(path: &Path) -> Ino {
    let file = watchgoose_sys::open_file(path).expect("the file can be opened");
    let file = file.expect("the file is there");
    watchgoose_sys::stat_file(&file).expect("the file is open").id.ino
}

#[test]
fn names_that_the_volume_joins_have_the_same_key() {
    let dir = test_dir();
    let volume = CaseSensitivity::of_volume(dir.path()).expect("the volume is known");
    let mut first_names: BTreeMap<Ino, String> = BTreeMap::new();
    let mut joined = 0;
    for text in cased_strings() {
        let name = format!("m{text}n");
        let path = dir.path().join(&name);
        match File::create_new(&path) {
            Ok(file) => {
                drop(file);
                first_names.insert(ino_of(&path), name);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                joined += 1;
                let first = &first_names[&ino_of(&path)];
                let key = |name: &str| {
                    let name = Name::new(name.as_bytes()).expect("name is valid");
                    name.spelling_key()
                };
                assert_eq!(key(&name), key(first), "{name} and {first} are one file");
            }
            // <llm-prose>
            // APFS refuses names with characters that are newer than its Unicode version.
            // </llm-prose>
            Err(error) if error.raw_os_error() == Some(EILSEQ) => {}
            Err(error) => panic!("creating {name:?}: {error}"),
        }
    }
    match volume {
        CaseSensitivity::Sensitive => assert_eq!(joined, 0),
        CaseSensitivity::Insensitive => {
            assert!(joined > FEWEST_JOINED, "{joined} names joined");
        }
    }
}
