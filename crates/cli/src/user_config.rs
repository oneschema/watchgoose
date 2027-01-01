// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Mistakes in the user's config file are errors, because a typo that leaves a setting
//! without effect is hard to notice.
// </llm-prose>

use crate::{filename::ClientPath, old_config::OldSetting, system::config_homes};
use gander::{FullCrawls, RelPath};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Display, Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use toml::de::{DeTable, DeValue};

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
        name: "full-crawls",
        expected: "\"refuse\", \"allow-nested\" or \"allow\"",
        example: r#""allow-nested""#,
        read: |config, value| {
            config.full_crawls = match value.as_str()? {
                "refuse" => FullCrawls::Refuse,
                "allow-nested" => FullCrawls::AllowNested,
                "allow" => FullCrawls::Allow,
                _ => return None,
            };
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
    pub full_crawls: FullCrawls,
    pub max_open_directories: Option<usize>,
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
            full_crawls: FullCrawls::Refuse,
            max_open_directories: None,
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
        return format!("unknown setting `{name}`. Did you mean `{hyphenated}`?");
    }
    match OldSetting::find(name) {
        Some(OldSetting::Renamed { new, .. }) => {
            return format!("unknown setting `{name}`. Use `{new}` instead");
        }
        Some(
            old @ (OldSetting::OnlyMarkers
            | OldSetting::StartsDaemon { .. }
            | OldSetting::OnlyInProjects { .. }
            | OldSetting::FileSystems { .. }
            | OldSetting::NoEquivalent { .. }),
        ) => {
            return old.to_string();
        }
        None => {}
    }
    let names: Vec<&str> = SETTINGS.iter().map(|setting| setting.name).collect();
    let similarity = |setting: &&str| strsim::jaro_winkler(setting, &hyphenated);
    let similar = names.iter().copied().filter(|setting| similarity(setting) > 0.9);
    if let Some(similar) = similar.max_by(|a, b| similarity(a).total_cmp(&similarity(b)))
    {
        return format!("unknown setting `{name}`. Did you mean `{similar}`?");
    }
    format!(
        "unknown setting `{name}`. If it's spelled correctly, it needs a newer \
         watchgoose. The settings are `{}`",
        names.join("`, `")
    )
}

fn dangling_symlink(path: &Path) -> Option<&Path> {
    let deepest = path.ancestors().find(|path| path.symlink_metadata().is_ok())?;
    fs::metadata(deepest).is_err().then_some(deepest)
}

pub fn default_path() -> Option<PathBuf> {
    path_in(&config_homes())
}

fn path_in(homes: &[PathBuf]) -> Option<PathBuf> {
    let paths = || homes.iter().map(|home| home.join("watchgoose/config.toml"));
    paths().find(|path| path.symlink_metadata().is_ok()).or(paths().next())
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
    fn the_first_directory_with_a_config_file_counts() {
        let dir = tempfile::tempdir().expect("directory created");
        let homes = ["native", "shared"].map(|name| dir.path().join(name));
        let files = homes.clone().map(|home| home.join("watchgoose/config.toml"));
        assert_eq!(path_in(&homes), Some(files[0].clone()), "there is no file");
        for file in files.iter().rev() {
            fs::create_dir_all(file.parent().expect("it is in a directory"))
                .expect("directory created");
            fs::write(file, "").expect("file written");
            assert_eq!(path_in(&homes), Some(file.clone()));
        }
        assert_eq!(path_in(&[]), None);
    }

    #[test]
    fn every_setting_can_be_set() {
        let text = r#"
            only-watch-directories-with = [".git", ".jj"]
            ignore-dirs = ["target", "./web//node_modules/"]
            settle = "1s 500ms"
            idle-timeout = "never"
            always-crawl = true
            full-crawls = "allow"
            max-open-directories = 1_000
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
            full_crawls: FullCrawls::Allow,
            max_open_directories: Some(1000),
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
            "/c.toml:1: unknown setting `ignore_dirs`. Did you mean `ignore-dirs`?\n\n    \
             ignore_dirs = []"
        );
        for (typo, setting) in [
            ("ignore-dir", "ignore-dirs"),
            ("idle_timout", "idle-timeout"),
            ("max-open-dirs", "max-open-directories"),
        ] {
            let error = error(&format!("{typo} = 1"));
            let expected = format!("unknown setting `{typo}`. Did you mean `{setting}`?");
            assert!(error.contains(&expected), "{error}");
        }
        let newer = error("new-setting = 1");
        let expected = "unknown setting `new-setting`. If it's spelled correctly, it needs \
                        a newer watchgoose. The settings are `";
        assert!(newer.contains(expected), "{newer}");
        let syntax = error("\nsettle = 20ms\n");
        assert!(syntax.starts_with("/c.toml:2: this isn't valid TOML: "), "{syntax}");
        assert!(syntax.ends_with("\n\n    settle = 20ms"), "{syntax}");
        for (old, expected) in [
            ("root_restrict_files", "Use `only-watch-directories-with` instead\n"),
            ("gc_age_seconds", "only works in the .watchmanconfig of a project\n"),
            ("sock-access", "watchgoose has no equivalent for `sock_access`\n"),
            ("illegal_fstypes", "`full-crawls` in config.toml changes that\n"),
            (
                "start-daemon-with",
                "Remove it, and let a service manager run `watchgoose start \
                 --foreground` instead\n",
            ),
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
            "full-crawls = true",
            "full-crawls = 'allow_nested'",
            "max-open-directories = -1",
            "max-open-directories = '5'",
        ] {
            let error = error(text);
            assert!(error.contains(", for example `"), "{error}");
        }
    }

    #[test]
    fn full_crawls_has_three_values() {
        for (value, expected) in [
            ("refuse", FullCrawls::Refuse),
            ("allow-nested", FullCrawls::AllowNested),
            ("allow", FullCrawls::Allow),
        ] {
            let config = parse(&format!("full-crawls = '{value}'"));
            assert_eq!(config.expect("the value is valid").full_crawls, expected);
        }
        assert_eq!(
            error("full-crawls = 'yes'"),
            "/c.toml:1: `full-crawls` must be \"refuse\", \"allow-nested\" or \"allow\", for \
             example `full-crawls = \"allow-nested\"`\n\n    full-crawls = 'yes'"
        );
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
