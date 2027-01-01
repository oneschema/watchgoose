// SPDX-License-Identifier: MPL-2.0

use crate::system;
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Programs {
    pub this: PathBuf,
    pub watchgoose: Option<Program>,
    pub watchman: Option<Program>,
}

impl Programs {
    pub fn find() -> io::Result<Self> {
        let this = env::current_exe()?;
        let look = |path: PathBuf| {
            let kind = if is_same(&this, &path) {
                ProgramKind::ThisProgram
            } else {
                ProgramKind::of_file(&path).unwrap_or(ProgramKind::Other)
            };
            Program { path, kind }
        };
        let watchgoose = first_in_path("watchgoose").map(look);
        let is_same_as_watchgoose = |path: &Path| {
            watchgoose.as_ref().is_some_and(|watchgoose| is_same(&watchgoose.path, path))
        };
        let watchman = match first_in_path("watchman") {
            Some(path) if is_same_as_watchgoose(&path) && !is_same(&this, &path) => {
                Some(Program { path, kind: ProgramKind::SameAsWatchgoose })
            }
            path => path.map(look),
        };
        Ok(Self { this, watchgoose, watchman })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub kind: ProgramKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramKind {
    ThisProgram,
    // <llm-prose>
    /// `watchman` is the `watchgoose` in `PATH`, so its problems are reported under
    /// `watchgoose`.
    // </llm-prose>
    SameAsWatchgoose,
    OtherWatchgoose,
    Watchman,
    Other,
}

impl ProgramKind {
    // <llm-prose>
    /// Older builds of watchgoose create their state directory even when asked only for
    /// their version, so we inspect the binary instead of running it.
    // </llm-prose>
    fn of_file(path: &Path) -> io::Result<Self> {
        const EXECUTABLE: [&[u8]; 4] =
            [b"\x7fELF", b"MZ", b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe"];
        const ONLY_IN_WATCHGOOSE: &[u8] = b"WATCHGOOSE_WARNING";
        const IN_WATCHMAN: &[u8] = b"get-sockname";
        const MOST_BYTES: u64 = 512 * 1024 * 1024;

        let mut file = File::open(path)?.take(MOST_BYTES);
        let mut contents = Vec::new();
        file.by_ref().take(4).read_to_end(&mut contents)?;
        if !EXECUTABLE.iter().any(|magic| contents.starts_with(magic)) {
            return Ok(Self::Other);
        }
        file.read_to_end(&mut contents)?;
        let has = |text: &[u8]| contents.windows(text.len()).any(|part| part == text);
        Ok(if has(ONLY_IN_WATCHGOOSE) {
            Self::OtherWatchgoose
        } else if has(IN_WATCHMAN) {
            Self::Watchman
        } else {
            Self::Other
        })
    }
}

pub fn first_in_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let name = format!("{name}{}", env::consts::EXE_SUFFIX);
    let mut paths = env::split_paths(&path).map(|directory| directory.join(&name));
    paths.find(|path| system::is_program(path))
}

// <llm-prose>
/// Development builds share the same version, so we compare the files themselves.
// </llm-prose>
fn is_same(a: &Path, b: &Path) -> bool {
    let canonical = |path| fs::canonicalize(path).ok();
    if canonical(a).is_some_and(|a| Some(a) == canonical(b)) {
        return true;
    }
    let size = |path| fs::metadata(path).map(|metadata| metadata.len()).ok();
    size(a).is_some_and(|a| Some(a) == size(b))
        && fs::read(a).is_ok_and(|a| fs::read(b).is_ok_and(|b| a == b))
}
