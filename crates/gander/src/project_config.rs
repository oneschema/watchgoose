// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::Error as LibraryError,
    ignore::{IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart},
};
use serde_json::{Map, Value};
use std::{
    io,
    path::{Path, PathBuf},
};
use thiserror::Error;
use watchgoose_core::{
    errno::Errno,
    path::{InvalidPath, RelPath},
};
use watchgoose_sys::{os_errno, read_regular_file};

// <llm-prose>
/// The file in a root that holds the project's settings.
// </llm-prose>
pub const PROJECT_CONFIG_FILE: &str = ".watchmanconfig";
const MAX_SIZE: u64 = 1024 * 1024;
const DEFAULT_VCS_DIRS: [&str; 4] = [".git", ".svn", ".hg", ".jj"];

// <llm-prose>
/// The ignore settings read from a project's `.watchmanconfig`.
///
/// To combine your own rules with the project's, call [`read`](Self::read), add yours to
/// `rules`, and pass them as [`Ignore::Rules`](crate::Ignore::Rules). Calling `read` is
/// also how you inspect [`mistakes`](Self::mistakes).
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectConfig {
    pub rules: IgnoreRules,
    // <llm-prose>
    /// Problems in `ignore_dirs` that were skipped rather than failing, matching
    /// Watchman.
    // </llm-prose>
    pub mistakes: Vec<IgnoreDirsMistake>,
    // <llm-prose>
    /// The raw bytes of `.watchmanconfig`, or `None` if no file was found. The daemon
    /// reads its other settings from these bytes so all settings come from one version of
    /// the file.
    // </llm-prose>
    #[doc(hidden)]
    pub contents: Option<Vec<u8>>,
}

impl ProjectConfig {
    // <llm-prose>
    /// Reads the project's `.watchmanconfig` in `root`.
    ///
    /// If the file is missing or is a broken symlink, this returns the default rules.
    /// Otherwise it must be a regular file of at most 1 MiB.
    ///
    /// This blocks the current thread, so call it through `spawn_blocking` in async code.
    // </llm-prose>
    pub fn read(root: &Path) -> Result<Self, ProjectConfigError> {
        let path = root.join(PROJECT_CONFIG_FILE);
        let contents = match read_regular_file(&path, MAX_SIZE) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(ProjectConfigError::Read { path, error }),
        };
        let settings = match contents.as_deref().map(serde_json::from_slice) {
            None => Map::new(),
            Some(Ok(Value::Object(settings))) => settings,
            Some(Ok(
                Value::Null
                | Value::Bool(_)
                | Value::Number(_)
                | Value::String(_)
                | Value::Array(_),
            )) => {
                let problem = "it must be a JSON object".to_owned();
                return Err(ProjectConfigError::Parse { path, problem });
            }
            Some(Err(error)) => {
                let problem = error.to_string();
                return Err(ProjectConfigError::Parse { path, problem });
            }
        };
        let (mut rules, mistakes) = ignore_dirs(settings.get("ignore_dirs"));
        rules.extend(ignore_vcs(settings.get("ignore_vcs"), &path)?);
        Ok(Self { rules: IgnoreRules(rules), mistakes, contents })
    }
}

fn ignore_dirs(value: Option<&Value>) -> (Vec<IgnoreRule>, Vec<IgnoreDirsMistake>) {
    let mut rules = Vec::new();
    let mut mistakes = Vec::new();
    let dirs = value.map_or(Some(&[][..]), |dirs| dirs.as_array().map(Vec::as_slice));
    if dirs.is_none() {
        mistakes.push(IgnoreDirsMistake::NotStrings);
    }
    for dir in dirs.unwrap_or_default() {
        let Some(dir) = dir.as_str() else {
            mistakes.push(IgnoreDirsMistake::NotStrings);
            continue;
        };
        match RelPath::normalize(dir.as_bytes()) {
            Ok(directory) if directory.is_root() => {
                mistakes.push(IgnoreDirsMistake::Empty);
            }
            Ok(directory) => rules.push(IgnoreRule {
                directory,
                part: IgnoredPart::Directory,
                source: IgnoreSource::ProjectIgnoreDirs,
            }),
            Err(error) => mistakes.push(IgnoreDirsMistake::InvalidPath(error)),
        }
    }
    (rules, mistakes)
}

fn ignore_vcs(
    value: Option<&Value>,
    path: &Path,
) -> Result<Vec<IgnoreRule>, ProjectConfigError> {
    let (dirs, source) = match value {
        None => (DEFAULT_VCS_DIRS.to_vec(), IgnoreSource::DefaultIgnoreVcs),
        Some(value) => {
            let dirs = value.as_array();
            let dirs = dirs.and_then(|dirs| dirs.iter().map(Value::as_str).collect());
            let dirs: Vec<&str> = dirs.ok_or_else(|| {
                ProjectConfigError::IgnoreVcsNotStrings { path: path.to_owned() }
            })?;
            (dirs, IgnoreSource::ProjectIgnoreVcs)
        }
    };
    let mut rules = Vec::new();
    for dir in dirs {
        let directory = RelPath::normalize(dir.as_bytes()).map_err(|error| {
            ProjectConfigError::IgnoreVcsPath { path: path.to_owned(), error }
        })?;
        // <llm-prose>
        // Tools look for lock files like `.git/index.lock`, so we report direct entries
        // in these directories. jj has none, so we leave `.jj` unopened.
        // </llm-prose>
        let part = match directory.components().last() {
            None => continue,
            Some(b".jj") => IgnoredPart::Contents,
            Some(_) => IgnoredPart::SubdirectoryContents,
        };
        rules.push(IgnoreRule { directory, part, source: source.clone() });
    }
    Ok(rules)
}

// <llm-prose>
/// Why something in `ignore_dirs` was skipped.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum IgnoreDirsMistake {
    #[error("ignore_dirs must be an array of strings")]
    NotStrings,
    #[error("ignore_dirs has an empty path, which is ignored")]
    Empty,
    #[error("ignore_dirs has an invalid path: {0}")]
    InvalidPath(InvalidPath),
}

// <llm-prose>
/// Why a `.watchmanconfig` can't be used.
// </llm-prose>
// <llm-prose>
// Clients may search for Watchman's error wording here, so don't reword these messages.
// </llm-prose>
#[derive(Debug, Error)]
pub enum ProjectConfigError {
    #[error("open({}) -> {error}", path.display())]
    Read { path: PathBuf, error: io::Error },
    #[error("failed to parse json from {}: {problem}", path.display())]
    Parse { path: PathBuf, problem: String },
    #[error("in {}, ignore_vcs must be an array of strings", path.display())]
    IgnoreVcsNotStrings { path: PathBuf },
    #[error("in {}, ignore_vcs has an invalid path: {error}", path.display())]
    IgnoreVcsPath { path: PathBuf, error: InvalidPath },
}

impl ProjectConfigError {
    // <llm-prose>
    /// Returns the operating system error, if one caused this.
    // </llm-prose>
    pub fn errno(&self) -> Option<Errno> {
        match self {
            Self::Read { error, .. } => error.raw_os_error().map(os_errno),
            Self::Parse { .. }
            | Self::IgnoreVcsNotStrings { .. }
            | Self::IgnoreVcsPath { .. } => None,
        }
    }

    pub(crate) fn cant_watch(self, root: &Path) -> LibraryError {
        LibraryError::CantWatch {
            path: root.to_owned(),
            reason: self.to_string(),
            error: self.errno(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn rule(directory: &str, part: IgnoredPart, source: IgnoreSource) -> IgnoreRule {
        let directory = RelPath::new(directory.as_bytes()).expect("the path is valid");
        IgnoreRule { directory, part, source }
    }

    fn default_rules() -> Vec<IgnoreRule> {
        let source = IgnoreSource::DefaultIgnoreVcs;
        vec![
            rule(".git", IgnoredPart::SubdirectoryContents, source.clone()),
            rule(".svn", IgnoredPart::SubdirectoryContents, source.clone()),
            rule(".hg", IgnoredPart::SubdirectoryContents, source.clone()),
            rule(".jj", IgnoredPart::Contents, source.clone()),
        ]
    }

    fn read(contents: &[u8]) -> Result<ProjectConfig, ProjectConfigError> {
        let dir = tempdir().expect("directory created");
        fs::write(dir.path().join(PROJECT_CONFIG_FILE), contents).expect("file written");
        ProjectConfig::read(dir.path())
    }

    #[test]
    fn a_project_without_a_file_has_the_default_rules() {
        let expected = ProjectConfig {
            rules: IgnoreRules(default_rules()),
            mistakes: Vec::new(),
            contents: None,
        };
        let dir = tempdir().expect("directory created");
        let config = ProjectConfig::read(dir.path()).expect("there is no file");
        assert_eq!(config, expected);
        #[cfg(unix)]
        {
            let link = dir.path().join(PROJECT_CONFIG_FILE);
            std::os::unix::fs::symlink("nothing", link).expect("symlink created");
            let config = ProjectConfig::read(dir.path());
            assert_eq!(config.expect("the symlink leads nowhere"), expected);
        }
    }

    #[test]
    fn a_project_chooses_the_rules() {
        let contents = br#"{
            "ignore_dirs": ["/target/", "./web//out", "../up", "", 1, "\u00e9"],
            "ignore_vcs": ["sub/.git", "sub/.jj", ""],
            "settle": "not our business"
        }"#;
        let dirs = IgnoreSource::ProjectIgnoreDirs;
        let vcs = IgnoreSource::ProjectIgnoreVcs;
        let expected = ProjectConfig {
            rules: IgnoreRules(vec![
                rule("target", IgnoredPart::Directory, dirs.clone()),
                rule("web/out", IgnoredPart::Directory, dirs.clone()),
                rule("\u{e9}", IgnoredPart::Directory, dirs.clone()),
                rule("sub/.git", IgnoredPart::SubdirectoryContents, vcs.clone()),
                rule("sub/.jj", IgnoredPart::Contents, vcs.clone()),
            ]),
            mistakes: vec![
                IgnoreDirsMistake::InvalidPath(InvalidPath::DotComponent),
                IgnoreDirsMistake::Empty,
                IgnoreDirsMistake::NotStrings,
            ],
            contents: Some(contents.to_vec()),
        };
        assert_eq!(read(contents).expect("the file is valid"), expected);
        let config = read(br#"{"ignore_dirs": "target"}"#).expect("this is no error");
        assert_eq!(config.mistakes, [IgnoreDirsMistake::NotStrings]);
        assert_eq!(config.rules.0, default_rules());
    }

    #[test]
    fn a_file_that_cant_be_used_is_an_error() {
        let dir = tempdir().expect("directory created");
        let path = dir.path().join(PROJECT_CONFIG_FILE);
        let read = || {
            let error = ProjectConfig::read(dir.path()).expect_err("it can't be used");
            error.to_string()
        };
        fs::create_dir(&path).expect("directory created");
        let cant_open = format!("open({}) -> ", path.display());
        assert!(read().starts_with(&cant_open), "{}", read());
        fs::remove_dir(&path).expect("directory removed");

        let too_large = " ".repeat(1024 * 1024 - 1) + "{}";
        fs::write(&path, &too_large).expect("file written");
        let expected = "it is too large, because the limit is 1048576 bytes";
        assert_eq!(read(), format!("{cant_open}{expected}"));
        fs::write(&path, &too_large[1..]).expect("file written");
        let config = ProjectConfig::read(dir.path()).expect("the file isn't too large");
        assert_eq!(config.rules.0, default_rules());
        #[cfg(unix)]
        {
            fs::remove_file(&path).expect("file removed");
            std::os::unix::fs::symlink("/dev/zero", &path).expect("symlink created");
            assert_eq!(read(), format!("{cant_open}it isn't a regular file"));
            fs::remove_file(&path).expect("symlink removed");
        }

        let cant_parse = format!("failed to parse json from {}: ", path.display());
        let ignore_vcs = format!("in {}, ignore_vcs", path.display());
        for (contents, expected) in [
            (
                &b""[..],
                format!("{cant_parse}EOF while parsing a value at line 1 column 0"),
            ),
            (b"no", format!("{cant_parse}expected ident at line 1 column 2")),
            (b"[]", format!("{cant_parse}it must be a JSON object")),
            (
                b"{\"ignore_dirs\": [\"\xff\"]}",
                format!("{cant_parse}invalid unicode code point at line 1 column 19"),
            ),
            (
                br#"{"ignore_vcs": ".git"}"#,
                format!("{ignore_vcs} must be an array of strings"),
            ),
            (
                br#"{"ignore_vcs": ["../.git"]}"#,
                format!(
                    "{ignore_vcs} has an invalid path: {}",
                    InvalidPath::DotComponent
                ),
            ),
        ] {
            fs::write(&path, contents).expect("file written");
            assert_eq!(read(), expected);
        }
    }
}
