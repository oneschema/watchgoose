// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Mistakes in the user's config file are errors, because a typo that leaves a setting
//! without effect is hard to notice.
// </llm-prose>

use crate::{
    filename::ClientPath,
    old_config::OldSetting,
    system::{config_home, is_program},
};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Display, Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use toml::de::{DeTable, DeValue};
use watchy::RelPath;

struct Setting {
    name: &'static str,
    expected: &'static str,
    example: &'static str,
    read: fn(&mut UserConfig, &DeValue<'_>) -> Option<()>,
}

const SETTINGS: [Setting; 7] = [
    Setting {
        name: "only-watch-directories-with",
        expected: "a list with at least one file name",
        example: r#"[".git", ".jj", ".watchmanconfig"]"#,
        read: |config, value| {
            config.only_watch_directories_with = Some(file_names(value)?);
            Some(())
        },
    },
    Setting {
        name: "ignore-dirs",
        expected: "a list of paths that are relative to the watched directory",
        example: r#"["target", "web/node_modules"]"#,
        read: |config, value| {
            let paths = strings(value)?.into_iter().map(relative_path);
            config.ignore_dirs = paths.collect::<Option<_>>()?;
            Some(())
        },
    },
    Setting {
        name: "settle",
        expected: "a string with a number and a unit",
        example: r#""20ms""#,
        read: |config, value| {
            config.settle = duration(value)?;
            Some(())
        },
    },
    Setting {
        name: "idle-timeout",
        expected: "a string with a number and a unit, or \"never\"",
        example: r#""5days""#,
        read: |config, value| {
            config.idle_timeout = if value.as_str()? == "never" {
                None
            } else {
                Some(duration(value).filter(|timeout| !timeout.is_zero())?)
            };
            Some(())
        },
    },
    Setting {
        name: "always-crawl",
        expected: "true or false",
        example: "true",
        read: |config, value| {
            config.always_crawl = value.as_bool()?;
            Some(())
        },
    },
    Setting {
        name: "max-open-directories",
        expected: "a number that isn't negative",
        example: "4096",
        read: |config, value| {
            let number = value.as_integer()?;
            let number = usize::from_str_radix(number.as_str(), number.radix());
            config.max_open_directories = Some(number.ok()?);
            Some(())
        },
    },
    Setting {
        name: "start-daemon-with",
        expected: "the absolute path of a program",
        example: r#""/usr/local/bin/start-watchy""#,
        read: |config, value| {
            let program = PathBuf::from(value.as_str()?);
            config.start_daemon_with = Some(program).filter(|path| path.is_absolute());
            config.start_daemon_with.as_ref().map(drop)
        },
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserConfig {
    pub path: Option<PathBuf>,
    pub exists: bool,
    pub names_in_file: BTreeSet<&'static str>,
    pub only_watch_directories_with: Option<Vec<String>>,
    pub ignore_dirs: Vec<RelPath>,
    pub settle: Duration,
    pub idle_timeout: Option<Duration>,
    pub always_crawl: bool,
    pub max_open_directories: Option<usize>,
    pub start_daemon_with: Option<PathBuf>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            path: None,
            exists: false,
            names_in_file: BTreeSet::new(),
            only_watch_directories_with: None,
            ignore_dirs: Vec::new(),
            settle: Duration::from_millis(20),
            idle_timeout: Some(Duration::from_secs(5 * 24 * 60 * 60)),
            always_crawl: false,
            max_open_directories: None,
            start_daemon_with: None,
        }
    }
}

impl UserConfig {
    pub fn read(path: &Path) -> Result<Self, ConfigError> {
        let error = match fs::read_to_string(path) {
            Ok(text) => return Self::parse(path, &text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match dangling_symlink(path) {
                    Some(link) => io::Error::new(
                        error.kind(),
                        format!(
                            "{} is a symlink to something that isn't there",
                            link.display()
                        ),
                    ),
                    None => {
                        return Ok(Self {
                            path: Some(path.to_owned()),
                            ..Self::default()
                        });
                    }
                }
            }
            Err(error) => error,
        };
        Err(ConfigError::Read { path: path.to_owned(), error })
    }

    fn parse(path: &Path, text: &str) -> Result<Self, ConfigError> {
        let invalid = |at: usize, problem: String| {
            let before = &text[..at.min(text.len())];
            let line = before.matches('\n').count();
            let source = text.lines().nth(line).unwrap_or_default().trim_end().to_owned();
            ConfigError::Invalid {
                path: path.to_owned(),
                line: line + 1,
                problem,
                text: source,
            }
        };
        let table = DeTable::parse(text).map_err(|error| {
            let at = error.span().map_or(0, |span| span.start);
            invalid(at, format!("this isn't valid TOML: {}", error.message()))
        })?;
        let mut config =
            Self { path: Some(path.to_owned()), exists: true, ..Self::default() };
        for (key, value) in table.get_ref() {
            let name = key.get_ref();
            let setting = SETTINGS.iter().find(|setting| setting.name == name.as_ref());
            let Some(setting) = setting else {
                return Err(invalid(key.span().start, describe_unknown(name)));
            };
            if (setting.read)(&mut config, value.get_ref()).is_none() {
                let Setting { name, expected, example, .. } = setting;
                let problem = format!(
                    "`{name}` must be {expected}, for example `{name} = {example}`"
                );
                return Err(invalid(value.span().start, problem));
            }
            config.names_in_file.insert(setting.name);
        }
        Ok(config)
    }

    // <llm-prose>
    /// Formats the error message for `only-watch-directories-with`. `subject` includes
    /// the verb, for example `"/src has"`.
    // </llm-prose>
    pub fn refusal(&self, subject: &str) -> String {
        let names = self.only_watch_directories_with.as_deref().unwrap_or_default();
        format!(
            "{subject} none of `{}`. The setting `only-watch-directories-with` in {} only \
             allows directories that have at least one of them",
            names.join("`, `"),
            self.display_path()
        )
    }

    // <llm-prose>
    /// Parsing allows a missing `start-daemon-with` program because that can change at
    /// any time. Call this before stopping a daemon that has to be restarted.
    // </llm-prose>
    pub fn check_site_spawner(&self) -> Result<(), String> {
        match &self.start_daemon_with {
            Some(program) if !is_program(program) => Err(format!(
                "`start-daemon-with` in {} names {}, which isn't a program that you can run",
                self.display_path(),
                program.display()
            )),
            Some(_) | None => Ok(()),
        }
    }

    pub fn describe_source(&self) -> String {
        match &self.path {
            Some(path) if self.exists => {
                format!("the settings are from {}", path.display())
            }
            Some(path) => {
                format!(
                    "there is no {}, so every setting has its default",
                    path.display()
                )
            }
            None => {
                "there is no home directory, so every setting has its default".to_owned()
            }
        }
    }

    pub fn display_path(&self) -> Display<'_> {
        self.path.as_deref().unwrap_or(Path::new("config.toml")).display()
    }
}

fn strings<'a>(value: &'a DeValue<'_>) -> Option<Vec<&'a str>> {
    value.as_array()?.iter().map(|item| item.get_ref().as_str()).collect()
}

fn file_names(value: &DeValue<'_>) -> Option<Vec<String>> {
    let names = strings(value)?;
    // <llm-prose>
    // On Windows, `\` also separates names and `:` isn't valid in one. Otherwise, joining
    // `C:\Windows` to any directory produces `C:\Windows`, making every directory seem to
    // contain it.
    // </llm-prose>
    let separators: &[char] = if cfg!(windows) { &['/', '\\', ':'] } else { &['/'] };
    let is_name =
        |name: &&str| !["", ".", ".."].contains(name) && !name.contains(separators);
    if names.is_empty() || !names.iter().all(is_name) {
        return None;
    }
    Some(names.into_iter().map(str::to_owned).collect())
}

fn duration(value: &DeValue<'_>) -> Option<Duration> {
    humantime::parse_duration(value.as_str()?).ok()
}

fn relative_path(path: &str) -> Option<RelPath> {
    // <llm-prose>
    // On Windows, `\src` and `C:src` aren't considered absolute, yet neither is relative
    // to the root.
    // </llm-prose>
    match Path::new(path).components().next()? {
        Component::Prefix(_) | Component::RootDir => return None,
        Component::CurDir | Component::ParentDir | Component::Normal(_) => {}
    }
    let path = ClientPath::new(path.as_bytes()).normalize().ok()?;
    (!path.is_root()).then_some(path)
}

fn describe_unknown(name: &str) -> String {
    let hyphenated = name.replace('_', "-");
    if SETTINGS.iter().any(|setting| setting.name == hyphenated) {
        return format!(
            "there is no setting `{name}`. Names have hyphens here: `{hyphenated}`"
        );
    }
    match OldSetting::find(name) {
        Some(OldSetting::Renamed { new, .. }) => {
            return format!("there is no setting `{name}`. Use `{new}`");
        }
        Some(
            old @ (OldSetting::OnlyMarkers
            | OldSetting::OnlyInProjects { .. }
            | OldSetting::Gone { .. }),
        ) => {
            return old.to_string();
        }
        None => {}
    }
    let names: Vec<&str> = SETTINGS.iter().map(|setting| setting.name).collect();
    format!(
        "there is no setting `{name}`. If it's spelled correctly, it needs a newer watchy. The \
         settings are `{}`",
        names.join("`, `")
    )
}

fn dangling_symlink(path: &Path) -> Option<&Path> {
    let deepest = path.ancestors().find(|path| path.symlink_metadata().is_ok())?;
    fs::metadata(deepest).is_err().then_some(deepest)
}

pub fn default_path() -> Option<PathBuf> {
    Some(config_home()?.join("watchy/config.toml"))
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("can't read the config file {}: {error}", path.display())]
    Read { path: PathBuf, error: io::Error },
    #[error("{}:{line}: {problem}\n\n    {text}", path.display())]
    Invalid { path: PathBuf, line: usize, problem: String, text: String },
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn parse(text: &str) -> Result<UserConfig, String> {
        let config = UserConfig::parse(Path::new("/c.toml"), text);
        config.map_err(|error| error.to_string())
    }

    fn error(text: &str) -> String {
        parse(text).expect_err("the file has a mistake")
    }

    #[test]
    fn every_setting_can_be_set() {
        let text = r#"
            only-watch-directories-with = [".git", ".jj"]
            ignore-dirs = ["target", "./web//node_modules/"]
            settle = "1s 500ms"
            idle-timeout = "never"
            always-crawl = true
            max-open-directories = 1_000
            start-daemon-with = "/bin/start"
        "#;
        let path = |path: &str| RelPath::new(path.as_bytes()).expect("path is valid");
        let expected = UserConfig {
            path: Some("/c.toml".into()),
            exists: true,
            names_in_file: SETTINGS.iter().map(|setting| setting.name).collect(),
            only_watch_directories_with: Some(vec![".git".into(), ".jj".into()]),
            ignore_dirs: vec![path("target"), path("web/node_modules")],
            settle: Duration::from_millis(1500),
            idle_timeout: None,
            always_crawl: true,
            max_open_directories: Some(1000),
            start_daemon_with: Some("/bin/start".into()),
        };
        assert_eq!(expected.describe_source(), "the settings are from /c.toml");
        assert_eq!(parse(text), Ok(expected));
        assert_eq!(
            parse("# Nothing here."),
            Ok(UserConfig {
                path: Some("/c.toml".into()),
                exists: true,
                ..UserConfig::default()
            })
        );
    }

    #[test]
    fn the_examples_in_error_messages_are_right() {
        for Setting { name, example, .. } in &SETTINGS {
            parse(&format!("{name} = {example}")).expect("the example is valid");
        }
    }

    #[test]
    fn a_mistake_is_shown_with_its_line() {
        assert_eq!(
            error("# mine\nsettle = 20 # ms\nalways-crawl = true\n"),
            "/c.toml:2: `settle` must be a string with a number and a unit, for example \
             `settle = \"20ms\"`\n\n    settle = 20 # ms"
        );
        assert_eq!(
            error("ignore_dirs = []"),
            "/c.toml:1: there is no setting `ignore_dirs`. Names have hyphens here: \
             `ignore-dirs`\n\n    ignore_dirs = []"
        );
        let newer = error("new-setting = 1");
        let expected = "there is no setting `new-setting`. If it's spelled correctly, it needs \
                        a newer watchy. The settings are `";
        assert!(newer.contains(expected), "{newer}");
        let syntax = error("\nsettle = 20ms\n");
        assert!(syntax.starts_with("/c.toml:2: this isn't valid TOML: "), "{syntax}");
        assert!(syntax.ends_with("\n\n    settle = 20ms"), "{syntax}");
        for (old, expected) in [
            ("root_restrict_files", "Use `only-watch-directories-with`\n"),
            ("gc_age_seconds", "only works in the .watchmanconfig of a project\n"),
            ("sock-access", "doesn't exist any more\n"),
        ] {
            let error = error(&format!("{old} = 1"));
            assert!(error.contains(expected), "{error}");
        }
        let other = error("color = 'red'");
        assert!(other.contains("`idle-timeout`, `always-crawl`"), "{other}");
    }

    #[test]
    fn wrong_values_are_errors() {
        for text in [
            "only-watch-directories-with = []",
            "only-watch-directories-with = '.git'",
            "only-watch-directories-with = ['']",
            "only-watch-directories-with = ['a/b']",
            "only-watch-directories-with = ['.']",
            "only-watch-directories-with = ['..']",
            "ignore-dirs = 'target'",
            "ignore-dirs = [1]",
            "ignore-dirs = ['/target']",
            "ignore-dirs = ['../target']",
            "ignore-dirs = ['.']",
            "settle = '20'",
            "settle = 'never'",
            "idle-timeout = 0",
            "idle-timeout = '0s'",
            "always-crawl = 'true'",
            "max-open-directories = -1",
            "max-open-directories = '5'",
            "start-daemon-with = 'start'",
        ] {
            let error = error(text);
            assert!(error.contains(", for example `"), "{error}");
        }
    }

    #[test]
    fn a_dangling_symlink_isnt_a_missing_file() {
        let dir = tempfile::tempdir().expect("directory created");
        let missing = dir.path().join("missing/config.toml");
        let config = UserConfig::read(&missing).expect("there doesn't have to be a file");
        assert_eq!(config, UserConfig { path: Some(missing), ..UserConfig::default() });

        let link = dir.path().join("link");
        symlink("/no such directory", &link).expect("symlink created");
        for path in [link.clone(), link.join("config.toml")] {
            let error = UserConfig::read(&path).expect_err("the symlink leads nowhere");
            let expected = format!("{} is a symlink to something", link.display());
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }
}
