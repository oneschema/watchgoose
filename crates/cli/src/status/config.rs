// SPDX-License-Identifier: MPL-2.0

use crate::{
    config::{self, Settings},
    conversions,
    user_config::UserConfig,
    utf8::AcceptedStrings,
};
use gander::wire::Wire;
use watchgoose_types::config::{
    ConfigFile, DaemonConfig, DaemonSettings, FullCrawls, RootConfig, Setting,
    SettingSource,
};

pub fn daemon_config(user: &UserConfig, accepted: AcceptedStrings) -> DaemonConfig {
    let UserConfig {
        path,
        exists,
        names_in_file: _,
        only_watch_directories_with,
        ignore_dirs,
        settle,
        idle_timeout,
        always_crawl,
        full_crawls,
        max_open_directories,
    } = user;
    DaemonConfig {
        file: path.as_deref().map(|path| ConfigFile {
            path: conversions::accepted_path(path, accepted),
            exists: *exists,
        }),
        settings: DaemonSettings {
            always_crawl: user_setting(user, "always-crawl", *always_crawl),
            full_crawls: user_setting(
                user,
                "full-crawls",
                match full_crawls {
                    gander::FullCrawls::Refuse => FullCrawls::Refuse,
                    gander::FullCrawls::AllowNested => FullCrawls::AllowNested,
                    gander::FullCrawls::Allow => FullCrawls::Allow,
                },
            ),
            idle_timeout_ms: user_setting(
                user,
                "idle-timeout",
                idle_timeout.map(Into::into),
            ),
            ignore_dirs: user_setting(
                user,
                "ignore-dirs",
                ignore_dirs.clone().to_message(),
            ),
            max_open_directories: user_setting(
                user,
                "max-open-directories",
                max_open_directories.map(|most| most as u64),
            ),
            only_watch_directories_with: user_setting(
                user,
                "only-watch-directories-with",
                only_watch_directories_with.clone(),
            ),
            settle_ms: user_setting(user, "settle", (*settle).into()),
            start_daemon_with: Setting { value: None, source: SettingSource::Default },
        },
    }
}

fn user_setting<T>(user: &UserConfig, name: &str, value: T) -> Setting<T> {
    Setting { value, source: user_source(user, name) }
}

fn user_source(user: &UserConfig, name: &str) -> SettingSource {
    if user.names_in_file.contains(name) {
        SettingSource::User
    } else {
        SettingSource::Default
    }
}

pub fn project_config(config: &config::RootConfig, settings: &Settings) -> RootConfig {
    let Settings {
        settle,
        idle_reap_age,
        gc_interval,
        gc_age,
        max_hashes,
        warm_hashes,
        suppress_recrawl_warnings,
        always_crawl,
    } = *settings;
    let project = |name: &str| config.file.contains_key(name);
    let source = |name| {
        if project(name) { SettingSource::Project } else { SettingSource::Default }
    };
    let source_or_user = |name, user_name| {
        if project(name) {
            SettingSource::Project
        } else {
            user_source(&config.user, user_name)
        }
    };
    RootConfig {
        always_crawl: Setting {
            value: always_crawl,
            source: source_or_user("watchgoose_always_crawl", "always-crawl"),
        },
        content_hash_max_items: Setting {
            value: max_hashes as u64,
            source: source("content_hash_max_items"),
        },
        content_hash_warming: Setting {
            value: warm_hashes,
            source: source("content_hash_warming"),
        },
        gc_age_ms: Setting { value: gc_age.into(), source: source("gc_age_seconds") },
        gc_interval_ms: Setting {
            value: gc_interval.map(Into::into),
            source: source("gc_interval_seconds"),
        },
        idle_timeout_ms: Setting {
            value: idle_reap_age.map(Into::into),
            source: source_or_user("idle_reap_age_seconds", "idle-timeout"),
        },
        ignored: config.rules.clone().to_message(),
        settle_ms: Setting {
            value: settle.into(),
            source: source_or_user("settle", "settle"),
        },
        suppress_recrawl_warnings: Setting {
            value: suppress_recrawl_warnings,
            source: source("suppress_recrawl_warnings"),
        },
    }
}
