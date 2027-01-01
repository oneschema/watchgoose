// SPDX-License-Identifier: MPL-2.0

use super::{DAY, HOUR, by_default, bytes, in_home, watch_limit};
use watchgoose_types::{
    config::{ConfigFile, DaemonConfig, DaemonSettings, FullCrawls},
    daemon_status::{DaemonStatus, LogTarget, ProcessMemory},
    paths::PathBytes,
    root_status::RootStatus,
    units::{ByteSize, Millis, ProcessId},
};

pub fn daemon(roots: Vec<RootStatus>) -> DaemonStatus {
    DaemonStatus {
        daemon_version: "0.1.0".to_owned(),
        program_modified: None,
        process_id: ProcessId(41_327),
        uptime_ms: (2 * DAY + 5 * HOUR).into(),
        memory: Some(ProcessMemory {
            now: ByteSize(84_300_000),
            peak: ByteSize(90_000_000),
        }),
        socket: Some(socket()),
        log: LogTarget::File(Some(in_home(".local/state/watchgoose/log"))),
        config: DaemonConfig {
            file: Some(ConfigFile {
                path: Some(in_home(".config/watchgoose/config.toml")),
                exists: true,
            }),
            settings: DaemonSettings {
                always_crawl: by_default(false),
                full_crawls: by_default(FullCrawls::Refuse),
                idle_timeout_ms: by_default(None),
                ignore_dirs: by_default(Vec::new()),
                max_open_directories: by_default(None),
                only_watch_directories_with: by_default(None),
                settle_ms: by_default(Millis(20)),
                start_daemon_with: by_default(None),
            },
        },
        limits: vec![watch_limit()],
        roots,
    }
}

pub fn socket() -> PathBytes {
    bytes("/run/user/1000/watchgoose/sock")
}

pub fn daemon_without_files() -> DaemonStatus {
    let mut daemon = daemon(Vec::new());
    daemon.log = LogTarget::Stderr;
    daemon.config.file = Some(ConfigFile {
        path: Some(in_home(".config/watchgoose/config.toml")),
        exists: false,
    });
    daemon
}
