// SPDX-License-Identifier: MPL-2.0

#[cfg(windows)]
use crate::system::plain_path;
use crate::{
    display::answers::{PartStatus, SkipReason},
    doctor::programs::first_in_path,
    system::{canonicalize, is_missing, is_program},
};
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::{FileTypeExt, symlink_file as symlink};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use watchy_sys::absolute;
#[cfg(windows)]
use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

const OTHER_DIR: &str = if cfg!(windows) {
    "choose another directory in PATH with `--watchman-dir`"
} else {
    "choose another directory in PATH, for example with `--watchman-dir ~/.local/bin`"
};
const HOW_TO_PREPEND: &str = if cfg!(windows) {
    "To put a directory first, move it to the top of PATH in the settings for environment variables"
} else {
    "To put a directory first, add `export PATH=\"DIR:$PATH\"` to your shell's startup file"
};

// <llm-prose>
/// Package managers own these directories, so `watchy install` doesn't create `watchman`
/// in them by default. Passing `--watchman-dir` still allows them.
// </llm-prose>
const PACKAGE_DIRS: [&str; 6] = [
    "/nix/store",
    "/etc/profiles",
    "~/.nix-profile",
    "/usr",
    "/opt/homebrew",
    "/home/linuxbrew",
];

type Problem = (SkipReason, String);

pub struct Watchman<'a> {
    pub file: PathBuf,
    watchy: PathBuf,
    chosen_dir: Option<&'a Path>,
}

impl<'a> Watchman<'a> {
    pub fn locate(chosen_dir: Option<&'a Path>) -> Result<Self, Problem> {
        let watchy =
            invoked_program().map_err(|why| (SkipReason::UnknownProgram, why))?;
        let dir = chosen_dir.or(watchy.parent()).expect("a program is in a directory");
        let file = dir.join(format!("watchman{}", env::consts::EXE_SUFFIX));
        Ok(Self { file, watchy, chosen_dir })
    }

    pub fn install(&self) -> Result<PartStatus, Problem> {
        self.check_directory()?;
        let shown = self.file.display();
        let status = match symlink(&self.watchy, &self.file) {
            Ok(()) => PartStatus::Installed,
            Err(_) if is_symlink_to(&self.watchy, &self.file) => {
                PartStatus::AlreadyInstalled
            }
            // <llm-prose>
            // We don't match on the error's kind, because Windows reports an existing
            // directory as "access denied".
            // </llm-prose>
            Err(_) if fs::symlink_metadata(&self.file).is_ok() => {
                let why = format!(
                    "{shown} exists already, and stays as it is. Delete it if you don't need it, \
                     or {OTHER_DIR}"
                );
                return Err((SkipReason::NotOurs, why));
            }
            Err(error) => {
                let why = format!(
                    "can't create {shown} as a symlink to {}: {error}. {}",
                    self.watchy.display(),
                    how_to_allow_symlink(&error)
                );
                return Err((SkipReason::CannotCreate, why));
            }
        };
        if first_in_path("watchman").is_some_and(|first| is_same(&first, &self.file)) {
            return Ok(status);
        }
        let why = format!(
            "{shown} is there, but programs that look for `watchman` in PATH don't find it. To \
             undo this, delete that file"
        );
        Err((SkipReason::NotFirstInPath, why))
    }

    pub fn uninstall(&self) -> Result<PartStatus, Problem> {
        let shown = self.file.display();
        if fs::symlink_metadata(&self.file).is_err_and(|error| is_missing(&error)) {
            return Ok(PartStatus::Absent);
        }
        if !is_symlink_to(&self.watchy, &self.file) {
            let why = format!(
                "{shown} was left in place because it isn't a symlink to {}. If you don't need \
                 it, delete it yourself",
                self.watchy.display()
            );
            return Err((SkipReason::NotOurs, why));
        }
        fs::remove_file(&self.file).map(|()| PartStatus::Removed).map_err(|error| {
            (SkipReason::CannotDelete, format!("can't delete {shown}: {error}"))
        })
    }

    fn check_directory(&self) -> Result<(), Problem> {
        let dir = self.file.parent().expect("a program is in a directory");
        let shown = dir.display();
        if self.chosen_dir.is_none() && is_of_package_manager(dir) {
            let why = format!(
                "{shown} belongs to a package manager, so no `watchman` was created there. To let \
                 programs find watchy as `watchman`, {OTHER_DIR}"
            );
            return Err((SkipReason::PackageDirectory, why));
        }
        let path = env::var_os("PATH").unwrap_or_default();
        let entries: Vec<PathBuf> = env::split_paths(&path).collect();
        let Some(position) = entries.iter().position(|entry| is_same(entry, dir)) else {
            let why = format!(
                "{shown} isn't in PATH, so programs wouldn't find `watchman` there. Add it, or \
                 {OTHER_DIR}. {HOW_TO_PREPEND}"
            );
            return Err((SkipReason::NotInPath, why));
        };
        let name = self.file.file_name().expect("it is called `watchman`");
        // <llm-prose>
        // By default, `watchy install` doesn't create `watchman` if another one exists
        // anywhere in `PATH`, so we search all entries. With `--watchman-dir`, the user
        // can put `watchman` ahead of an existing one, so we only search entries before
        // the chosen directory.
        // </llm-prose>
        let searched = self.chosen_dir.map_or(entries.len(), |_| position);
        let mut others = entries[..searched].iter().map(|entry| entry.join(name));
        let is_other = |file: &PathBuf| {
            is_program(file) && file.parent().is_none_or(|entry| !is_same(entry, dir))
        };
        let Some(other) = others.find(is_other) else { return Ok(()) };
        let why = format!(
            "programs that look for `watchman` already find {}, so it was left untouched. To let \
             them find watchy instead, pass a directory that comes earlier in PATH with \
             `--watchman-dir`. \
             {HOW_TO_PREPEND}",
            other.display()
        );
        Err((SkipReason::OtherWatchman, why))
    }
}

fn is_of_package_manager(dir: &Path) -> bool {
    let home = env::home_dir().unwrap_or_default();
    PACKAGE_DIRS.iter().any(|package_dir| match package_dir.strip_prefix("~/") {
        Some(below_home) => dir.starts_with(home.join(below_home)),
        None => dir.starts_with(package_dir),
    })
}

// <llm-prose>
/// Doesn't resolve the path, so the symlink still works when a watchy update only
/// changes where another symlink points, as with Homebrew or Nix.
// </llm-prose>
#[cfg(unix)]
fn invoked_program() -> Result<PathBuf, String> {
    let program = PathBuf::from(env::args_os().next().unwrap_or_default());
    let program = match program.to_str() {
        Some(name) if !name.contains('/') => first_in_path(name),
        Some(_) | None => Some(program),
    };
    let program = program.and_then(|program| absolute(&program).ok());
    let this = env::current_exe().and_then(|this| canonicalize(&this)).ok();
    program
        .filter(|program| this.is_some() && canonicalize(program).ok() == this)
        .ok_or_else(|| "can't find this program. Start it with its whole path".to_owned())
}

#[cfg(windows)]
fn invoked_program() -> Result<PathBuf, String> {
    env::current_exe()
        .map_err(|error| format!("can't find the path of this program: {error}"))
}

fn is_same(a: &Path, b: &Path) -> bool {
    canonicalize(a).is_ok_and(|a| canonicalize(b).is_ok_and(|b| a == b))
}

#[cfg(unix)]
fn how_to_allow_symlink(_: &io::Error) -> String {
    format!("Instead, {OTHER_DIR}")
}

#[cfg(windows)]
fn how_to_allow_symlink(error: &io::Error) -> String {
    if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD.cast_signed()) {
        return "To allow symlinks, turn on Developer Mode in Settings, and run this command again"
            .to_owned();
    }
    format!(
        "Some drives don't support symlinks, and some directories can only be changed by \
         administrators. In both cases, {OTHER_DIR}"
    )
}

#[cfg(unix)]
fn is_symlink_to(watchy: &Path, file: &Path) -> bool {
    fs::read_link(file).is_ok_and(|target| target == watchy)
}

// <llm-prose>
/// The path of this program has the case and prefix that the shell used to start it, so
/// they can differ between `watchy install` and `watchy uninstall`.
// </llm-prose>
#[cfg(windows)]
fn is_symlink_to(watchy: &Path, file: &Path) -> bool {
    let is_file_symlink = fs::symlink_metadata(file)
        .is_ok_and(|metadata| metadata.file_type().is_symlink_file());
    is_file_symlink
        && fs::read_link(file).is_ok_and(|target| {
            let watchy = plain_path(watchy).as_os_str();
            plain_path(&target).as_os_str().eq_ignore_ascii_case(watchy)
        })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_privilege_leads_to_developer_mode() {
        let missing_privilege =
            io::Error::from_raw_os_error(ERROR_PRIVILEGE_NOT_HELD.cast_signed());
        assert_eq!(
            how_to_allow_symlink(&missing_privilege),
            "To allow symlinks, turn on Developer Mode in Settings, and run this command again"
        );
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(how_to_allow_symlink(&denied).ends_with(OTHER_DIR));
    }
}
