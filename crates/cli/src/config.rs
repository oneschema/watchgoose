// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::{CommandError, WatchError},
    json,
    user_config::UserConfig,
    value::{Object, Value},
};
use gander::{
    IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart, PROJECT_CONFIG_FILE,
    ProjectConfig, ProjectConfigError, RelPath,
};
use std::{path::Path, sync::Arc, time::Duration};
use thiserror::Error;
use tracing::warn;

#[derive(Debug, Error)]
#[error("Expected config value {name} to be {expected}")]
pub struct WrongType {
    name: String,
    expected: &'static str,
}

pub trait SettingType<'a>: Sized {
    const EXPECTED: &'static str;

    fn read(value: &'a Value) -> Option<Self>;
}

impl SettingType<'_> for bool {
    const EXPECTED: &'static str = "a boolean";

    fn read(value: &Value) -> Option<Self> {
        value.as_bool()
    }
}

impl SettingType<'_> for u64 {
    const EXPECTED: &'static str = "an integer that isn't negative";

    fn read(value: &Value) -> Option<Self> {
        value.as_unsigned()
    }
}

impl<'a> SettingType<'a> for Vec<&'a str> {
    const EXPECTED: &'static str = "an array of strings";

    fn read(value: &'a Value) -> Option<Self> {
        value.as_str_list()
    }
}

#[derive(Clone, Debug)]
pub struct RootConfig {
    // <llm-prose>
    /// `get-config` returns this object directly, so don't add user settings here.
    // </llm-prose>
    pub file: Object,
    pub user: Arc<UserConfig>,
    pub rules: IgnoreRules,
}

impl RootConfig {
    pub fn load(root: &Path, user: Arc<UserConfig>) -> Result<Self, WatchError> {
        let project = ProjectConfig::read(root).map_err(cant_use)?;
        for mistake in &project.mistakes {
            warn!("{mistake}");
        }
        Self::new(root, project, user)
    }

    pub fn new(
        root: &Path,
        project: ProjectConfig,
        user: Arc<UserConfig>,
    ) -> Result<Self, WatchError> {
        let file = match project.contents {
            None => Object::new(),
            Some(contents) => {
                let parsed = json::parse(&contents, usize::MAX).map_err(|error| {
                    cant_use(ProjectConfigError::Parse {
                        path: root.join(PROJECT_CONFIG_FILE),
                        problem: error.to_string(),
                    })
                })?;
                let Value::Object(file) = parsed else {
                    unreachable!("the library only accepts an object")
                };
                file
            }
        };
        let of_user = user.ignore_dirs.iter().map(|directory| IgnoreRule {
            directory: directory.clone(),
            part: IgnoredPart::Directory,
            source: IgnoreSource::UserIgnoreDirs,
        });
        let rules = IgnoreRules(of_user.chain(project.rules.0).collect());
        Ok(Self { file, user, rules })
    }

    pub fn ignores(&self, path: &RelPath) -> bool {
        self.rules.visibility(path).hides_contents()
    }

    pub fn get<'a, T: SettingType<'a>>(
        &'a self,
        name: &str,
    ) -> Result<Option<T>, WrongType> {
        debug_assert!(KNOWN_SETTINGS.contains(&name), "{name} is a known setting");
        let Some(value) = self.file.get(name) else { return Ok(None) };
        let wrong_type = || WrongType { name: name.to_owned(), expected: T::EXPECTED };
        T::read(value).map(Some).ok_or_else(wrong_type)
    }
}

// <llm-prose>
// `watchgoose doctor` reports any setting missing from this list as unknown.
// </llm-prose>
const KNOWN_SETTINGS: [&str; 11] = [
    "content_hash_max_items",
    "content_hash_warming",
    "enforce_unique_subscription_names",
    "gc_age_seconds",
    "gc_interval_seconds",
    "idle_reap_age_seconds",
    "ignore_dirs",
    "ignore_vcs",
    "settle",
    "suppress_recrawl_warnings",
    "watchgoose_always_crawl",
];

pub fn unknown_settings(file: &Object) -> Vec<String> {
    let names = file.keys().filter(|name| !KNOWN_SETTINGS.contains(&name.as_str()));
    names.cloned().collect()
}

fn cant_use(error: ProjectConfigError) -> WatchError {
    WatchError {
        errno: error.errno(),
        error: CommandError::RootResolve(error.to_string()),
    }
}

const DEFAULT_GC_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_GC_AGE: Duration = Duration::from_secs(12 * 60 * 60);
const DEFAULT_MAX_HASHES: u64 = 128 * 1024;

// <llm-prose>
/// Config files can set `idle_reap_age`, `gc_interval`, or `gc_age` large enough to
/// overflow when added to the current time, so use `checked_add`.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub settle: Duration,
    pub idle_reap_age: Option<Duration>,
    pub gc_interval: Option<Duration>,
    pub gc_age: Duration,
    pub max_hashes: usize,
    pub warm_hashes: bool,
    pub suppress_recrawl_warnings: bool,
    pub always_crawl: bool,
}

impl Settings {
    pub fn new(config: &RootConfig) -> Result<Self, WrongType> {
        let seconds = |name: &str| Ok(config.get(name)?.map(Duration::from_secs));
        let user = &config.user;
        let settle = config.get("settle")?.map(Duration::from_millis);
        // <llm-prose>
        // Watchman uses 0 to disable `idle_reap_age_seconds` and `gc_interval_seconds`.
        // </llm-prose>
        let unless_zero = |duration: Duration| (!duration.is_zero()).then_some(duration);
        let idle_reap_age = seconds("idle_reap_age_seconds")?;
        let gc_interval = seconds("gc_interval_seconds")?.unwrap_or(DEFAULT_GC_INTERVAL);
        let max_hashes =
            config.get("content_hash_max_items")?.unwrap_or(DEFAULT_MAX_HASHES);
        Ok(Self {
            settle: settle.unwrap_or(user.settle),
            idle_reap_age: idle_reap_age.map_or(user.idle_timeout, unless_zero),
            gc_interval: unless_zero(gc_interval),
            gc_age: seconds("gc_age_seconds")?.unwrap_or(DEFAULT_GC_AGE),
            max_hashes: usize::try_from(max_hashes).unwrap_or(usize::MAX),
            warm_hashes: config.get("content_hash_warming")?.unwrap_or(false),
            suppress_recrawl_warnings: config
                .get("suppress_recrawl_warnings")?
                .unwrap_or(false),
            always_crawl: config
                .get("watchgoose_always_crawl")?
                .unwrap_or(user.always_crawl),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;

    fn settings(project: &str, user: UserConfig) -> Result<Settings, String> {
        let dir = tempfile::tempdir().expect("directory created");
        fs::write(dir.path().join(PROJECT_CONFIG_FILE), project).expect("file written");
        let config = RootConfig::load(dir.path(), Arc::new(user));
        Settings::new(&config.expect("the file is JSON"))
            .map_err(|error| error.to_string())
    }

    #[test]
    fn a_number_that_doesnt_fit_makes_the_file_invalid() {
        let dir = tempfile::tempdir().expect("directory created");
        let file = dir.path().join(PROJECT_CONFIG_FILE);
        fs::write(&file, r#"{"a": 9223372036854775808}"#).expect("file written");
        let loaded = RootConfig::load(dir.path(), Arc::new(UserConfig::default()));
        let expected = CommandError::RootResolve(format!(
            "failed to parse json from {}: a number is out of range at line 1 column 25",
            file.display()
        ));
        assert_eq!(loaded.expect_err("the number is too large"), expected.into());
    }

    #[test]
    fn a_setting_with_the_wrong_type_is_an_error() {
        let error = settings(r#"{"settle": "5"}"#, UserConfig::default());
        assert_eq!(
            error.expect_err("the setting is a string"),
            "Expected config value settle to be an integer that isn't negative",
        );
    }

    #[test]
    fn a_project_wins_over_the_user() {
        let second = Duration::from_secs(1);
        let user = UserConfig {
            settle: second,
            idle_timeout: None,
            always_crawl: true,
            ..UserConfig::default()
        };
        let read = |project| {
            let settings =
                settings(project, user.clone()).expect("the settings are valid");
            (settings.settle, settings.idle_reap_age, settings.always_crawl)
        };
        assert_eq!(read("{}"), (second, None, true));
        let project = r#"{
            "settle": 5, "idle_reap_age_seconds": 1, "watchgoose_always_crawl": false
        }"#;
        assert_eq!(read(project), (Duration::from_millis(5), Some(second), false));
    }

    #[test]
    fn zero_turns_some_settings_off() {
        let settings =
            |text| settings(text, UserConfig::default()).expect("the settings are valid");
        let off = settings(r#"{"idle_reap_age_seconds": 0, "gc_interval_seconds": 0}"#);
        assert_eq!((off.idle_reap_age, off.gc_interval), (None, None));
        let on = settings(r#"{"idle_reap_age_seconds": 1, "gc_interval_seconds": 2}"#);
        let second = Duration::from_secs(1);
        assert_eq!((on.idle_reap_age, on.gc_interval), (Some(second), Some(2 * second)));
    }
}
