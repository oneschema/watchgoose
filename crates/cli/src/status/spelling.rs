// SPDX-License-Identifier: MPL-2.0

use crate::system::bytes_of;
use gander::Name;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
};
use watchgoose_sys::stat_path;

// <llm-prose>
/// Returns `path` with its last component spelled as the directory lists it.
///
/// The view stores names as listed, so on a case-insensitive volume `readme.md` can be
/// the view's `README.md`.
// </llm-prose>
pub fn as_listed(path: &Path) -> io::Result<PathBuf> {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(path.to_owned());
    };
    let Some(stat) = stat_path(path)? else { return Ok(path.to_owned()) };
    let names = fs::read_dir(directory)?.map(|entry| Ok(entry?.file_name()));
    let names: Vec<OsString> = names.collect::<io::Result<_>>()?;
    let is_same_file = |name: &OsStr| {
        let other = stat_path(&directory.join(name));
        other.is_ok_and(|other| other.is_some_and(|other| other.id == stat.id))
    };
    Ok(directory.join(find_name(name, &names, is_same_file)))
}

fn find_name<'a, F>(
    given: &'a OsStr,
    listed: &'a [OsString],
    is_same_file: F,
) -> &'a OsStr
where
    F: Fn(&OsStr) -> bool,
{
    if listed.iter().any(|name| name == given) {
        return given;
    }
    let key = |name: &OsStr| Name::new(&bytes_of(name)).map(|name| name.spelling_key());
    let spellings = listed.iter().filter(|name| key(name) == key(given));
    // <llm-prose>
    // Distinct files on a volume can share a spelling key, so we verify they're the same
    // file.
    // </llm-prose>
    spellings.map(OsString::as_os_str).find(|name| is_same_file(name)).unwrap_or(given)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_listed_spelling_is_used_if_it_is_the_same_file() {
        let listed = ["a", "README.md", "Readme.md", "\u{e9}"].map(OsString::from);
        let same = |name: &'static str| move |other: &OsStr| other == name;
        for (given, file, expected) in [
            ("readme.md", "README.md", "README.md"),
            ("readme.md", "Readme.md", "Readme.md"),
            ("Readme.md", "README.md", "Readme.md"),
            ("readme.md", "a", "readme.md"),
            ("e\u{301}", "\u{e9}", "\u{e9}"),
            ("missing", "a", "missing"),
        ] {
            let found = find_name(OsStr::new(given), &listed, same(file));
            assert_eq!(found, OsStr::new(expected), "{given}");
        }
    }

    #[test]
    fn a_path_on_a_volume_with_exact_names_stays_the_same() {
        let dir = tempfile::tempdir().expect("directory created");
        fs::write(dir.path().join("a"), "").expect("file written");
        for name in ["a", "A", "missing/a"] {
            let path = dir.path().join(name);
            assert_eq!(as_listed(&path).expect("it can be looked up"), path);
        }
        assert_eq!(as_listed(Path::new("/")).expect("it is there"), Path::new("/"));
    }
}
