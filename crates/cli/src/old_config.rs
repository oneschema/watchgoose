// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Watchgoose doesn't use Watchman's global config files. It only checks them for
//! settings that matter to someone coming from Watchman, so it can tell them what to use
//! instead.
// </llm-prose>

use crate::{json, user_config::UserConfig, value::Value};
use std::{env, fmt, fs, path::PathBuf};

#[derive(Clone, Copy, Debug)]
pub enum OldSetting {
    Renamed { old: &'static str, new: &'static str },
    OnlyMarkers,
    StartsDaemon { old: &'static str },
    OnlyInProjects { old: &'static str },
    FileSystems { old: &'static str },
    NoEquivalent { old: &'static str },
}

impl OldSetting {
    pub fn find(name: &str) -> Option<Self> {
        let name = name.replace('-', "_");
        let find =
            |names: &[&'static str]| names.iter().find(|old| **old == name).copied();
        RENAMED
            .iter()
            .find(|(old, _)| *old == name)
            .map(|(old, new)| Self::Renamed { old, new })
            .or_else(|| {
                let starter = STARTS_DAEMON.iter().find(|(old, _)| *old == name);
                starter.map(|(_, shown)| Self::StartsDaemon { old: shown })
            })
            .or_else(|| find(&ONLY_IN_PROJECTS).map(|old| Self::OnlyInProjects { old }))
            .or_else(|| find(&FILE_SYSTEMS).map(|old| Self::FileSystems { old }))
            .or_else(|| find(&NO_EQUIVALENT).map(|old| Self::NoEquivalent { old }))
    }
}

impl fmt::Display for OldSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Renamed { old, new } if old == new => {
                write!(f, "`{old}` belongs into config.toml")
            }
            Self::Renamed { old, new } => {
                write!(f, "`{old}` is `{new}` in config.toml")
            }
            Self::OnlyMarkers => f.write_str(
                "`root_files` without `enforce_root_files` only told `watch-project` how to \
                 recognize a project, and watchgoose has a fixed list for that",
            ),
            Self::StartsDaemon { old } => write!(
                f,
                "`{old}` doesn't exist any more. Remove it, and let a service manager run \
                 `watchgoose start --foreground` instead"
            ),
            Self::OnlyInProjects { old } => {
                write!(f, "`{old}` only works in the .watchmanconfig of a project")
            }
            Self::FileSystems { old } => write!(
                f,
                "watchgoose has no equivalent for `{old}`. By default, it refuses file \
                 systems that don't report every change, and `full-crawls` in \
                 config.toml changes that"
            ),
            Self::NoEquivalent { old } => {
                write!(f, "watchgoose has no equivalent for `{old}`")
            }
        }
    }
}

const RENAMED: [(&str, &str); 6] = [
    ("enforce_root_files", "only-watch-directories-with"),
    ("idle_reap_age_seconds", "idle-timeout"),
    ("ignore_dirs", "ignore-dirs"),
    ("root_files", "only-watch-directories-with"),
    ("root_restrict_files", "only-watch-directories-with"),
    ("settle", "settle"),
];
const STARTS_DAEMON: [(&str, &str); 2] = [
    ("spawn_watchman_service", "spawn_watchman_service"),
    ("start_daemon_with", "start-daemon-with"),
];
const ONLY_IN_PROJECTS: [&str; 7] = [
    "content_hash_max_items",
    "content_hash_warming",
    "enforce_unique_subscription_names",
    "gc_age_seconds",
    "gc_interval_seconds",
    "ignore_vcs",
    "suppress_recrawl_warnings",
];
const FILE_SYSTEMS: [&str; 2] = ["illegal_fstypes", "illegal_fstypes_advice"];
const NO_EQUIVALENT: [&str; 4] =
    ["min_acceptable_nice_value", "secondary_sock_group", "sock_access", "sock_group"];

#[derive(Debug)]
pub struct OldFile {
    path: PathBuf,
    settings: Vec<OldSetting>,
    restriction: Option<&'static str>,
}

impl OldFile {
    pub fn find_all() -> Vec<Self> {
        let system = env::var_os("WATCHMAN_CONFIG_FILE")
            .map_or_else(|| PathBuf::from("/etc/watchman.json"), PathBuf::from);
        let user = env::home_dir().map(|home| home.join(".watchman.json"));
        [Some(or_default(system)), user]
            .into_iter()
            .flatten()
            .filter_map(Self::read)
            .collect()
    }

    // <llm-prose>
    /// These files belong to Watchman, so we return `None` if a file can't be read or
    /// parsed.
    // </llm-prose>
    fn read(path: PathBuf) -> Option<Self> {
        let contents = fs::read(&path).ok()?;
        let Ok(Value::Object(values)) = json::parse(&contents, usize::MAX) else {
            return None;
        };
        let is_enforced = values.get("enforce_root_files").and_then(Value::as_bool);
        let is_enforced = is_enforced.unwrap_or(false);
        let restricted = values.get("root_restrict_files").and_then(Value::as_array);
        // <llm-prose>
        // `root_files` overrode the older `root_restrict_files`.
        // </llm-prose>
        let restriction = if is_enforced {
            Some("enforce_root_files")
        } else {
            let is_restricted = restricted.is_some_and(|names| !names.is_empty());
            (is_restricted && !values.contains_key("root_files"))
                .then_some("root_restrict_files")
        };
        let settings = values.keys().filter_map(|name| match name.as_str() {
            "root_files" if !is_enforced => Some(OldSetting::OnlyMarkers),
            name => OldSetting::find(name),
        });
        let settings: Vec<OldSetting> = settings.collect();
        (!settings.is_empty()).then_some(Self { path, settings, restriction })
    }

    pub fn lost_restriction(&self, config: &UserConfig) -> Option<String> {
        let setting = self.restriction?;
        config.only_watch_directories_with.is_none().then(|| {
            format!(
                "watchgoose doesn't read {}, so `{setting}` in it has no effect, and any \
                 directory can be watched. To limit that, set `only-watch-directories-with` in \
                 {}",
                self.path.display(),
                config.display_path()
            )
        })
    }

    pub fn describe(&self, config: &UserConfig) -> String {
        let settings: Vec<String> =
            self.settings.iter().map(OldSetting::to_string).collect();
        format!(
            "watchgoose doesn't read {}, so these settings have no effect. It reads {} \
             instead. {}",
            self.path.display(),
            config.display_path(),
            settings.join("; ")
        )
    }
}

fn or_default(system: PathBuf) -> PathBuf {
    if system.exists() { system } else { system.with_added_extension("default") }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn read(contents: &str) -> Option<OldFile> {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("watchman.json");
        fs::write(&path, contents).expect("file written");
        OldFile::read(path)
    }

    #[test]
    fn old_settings_are_named_with_their_new_place() {
        let contents = r#"{"settle": 5, "gc_age_seconds": 1, "sock_group": "x",
                "illegal_fstypes": ["nfs"], "fsevents": 1}"#;
        let old = read(contents).expect("some of these matter to watchgoose");
        let config =
            UserConfig { path: Some("/new.toml".into()), ..UserConfig::default() };
        let text = old.describe(&config);
        for expected in [
            "watchman.json, so these settings have no effect",
            "It reads /new.toml instead",
            "`settle` belongs into config.toml",
            "`gc_age_seconds` only works in the .watchmanconfig of a project",
            "watchgoose has no equivalent for `sock_group`",
            "`full-crawls` in config.toml",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(
            !text.contains("fsevents"),
            "this setting doesn't matter to watchgoose: {text}"
        );
        for other in [r#"{"fsevents": 1}"#, "[]", "not json"] {
            assert!(read(other).is_none(), "{other}");
        }
    }

    #[test]
    fn a_lost_restriction_is_noticed() {
        let unset = UserConfig::default();
        let set = UserConfig {
            only_watch_directories_with: Some(vec![".git".to_owned()]),
            ..UserConfig::default()
        };
        for (contents, expected) in [
            (r#"{"root_restrict_files": [".git"]}"#, Some("`root_restrict_files`")),
            (r#"{"root_restrict_files": []}"#, None),
            (r#"{"enforce_root_files": true}"#, Some("`enforce_root_files`")),
            (r#"{"enforce_root_files": false}"#, None),
            (r#"{"root_files": [".git"]}"#, None),
            // <llm-prose>
            // Watchgoose refuses file systems like NFS by default, so no restriction is
            // lost.
            // </llm-prose>
            (r#"{"illegal_fstypes": ["nfs"]}"#, None),
        ] {
            let old = read(contents).expect("this matters to watchgoose");
            let warning = old.lost_restriction(&unset);
            assert_eq!(warning.is_some(), expected.is_some(), "{contents}: {warning:?}");
            let text = warning.unwrap_or_default();
            assert!(text.contains(expected.unwrap_or_default()), "{text}");
            assert_eq!(old.lost_restriction(&set), None, "{contents}");
        }
    }

    #[test]
    fn root_files_only_restrict_if_they_are_enforced() {
        let describe = |contents| {
            let old = read(contents).expect("this matters to watchgoose");
            old.describe(&UserConfig::default())
        };
        let chosen = describe(r#"{"root_files": [".git"]}"#);
        assert!(chosen.contains("only told `watch-project`"), "{chosen}");
        let enforced =
            describe(r#"{"root_files": [".git"], "enforce_root_files": true}"#);
        assert!(enforced.contains("`root_files` is `only-watch"), "{enforced}");
    }

    #[test]
    fn the_default_file_only_counts_if_there_is_no_other() {
        let dir = tempfile::tempdir().expect("directory created");
        let system = dir.path().join("watchman.json");
        let default = dir.path().join("watchman.json.default");
        assert_eq!(or_default(system.clone()), default);
        fs::write(&system, "{}").expect("file written");
        assert_eq!(or_default(system.clone()), system);
    }
}
