// SPDX-License-Identifier: MPL-2.0

use crate::{
    runtime::blocking,
    system::{Lost, OwnFile},
};
use std::{future::pending, io, time::Duration};
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tracing::{info, warn};

#[derive(Clone, Debug)]
pub struct OwnFiles {
    pub lock: OwnFile,
    pub socket: OwnFile,
}

impl OwnFiles {
    pub async fn wait_for_loss(self, start: Instant, period: Duration) -> Lost {
        if cfg!(windows) {
            return pending().await;
        }
        let mut ticks = interval_at(start + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut is_failing = false;
        loop {
            ticks.tick().await;
            let files = self.clone();
            match blocking(move || files.find_loss()).await {
                Ok(Some(lost)) => return lost,
                Ok(None) => {
                    if is_failing {
                        info!("the daemon's socket and lock file are still its own");
                    }
                    is_failing = false;
                }
                Err(error) => {
                    if !is_failing {
                        warn!(
                            "can't tell whether the daemon's socket and lock file are still \
                             its own: {error}"
                        );
                    }
                    is_failing = true;
                }
            }
        }
    }

    fn find_loss(&self) -> io::Result<Option<Lost>> {
        match self.lock.find_loss()? {
            Some(lost) => Ok(Some(lost)),
            None => self.socket.find_loss(),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs::{self, File},
        os::unix::fs::symlink,
        path::PathBuf,
    };
    use tempfile::TempDir;
    use tokio::{
        task::{JoinHandle, spawn},
        time::timeout,
    };

    const PERIOD: Duration = Duration::from_secs(60);

    struct Watched {
        _base: TempDir,
        dir: PathBuf,
        // <llm-prose>
        /// The daemon keeps these open too, so their inode numbers aren't reused.
        // </llm-prose>
        _open: [File; 2],
        waiting: JoinHandle<Lost>,
    }

    impl Watched {
        fn new() -> Self {
            let base = tempfile::tempdir().expect("directory created");
            let dir = base.path().join("state");
            fs::create_dir(&dir).expect("directory created");
            let paths = ["lock", "sock"].map(|name| dir.join(name));
            let open =
                paths.each_ref().map(|path| File::create(path).expect("file created"));
            let own_file = |index: usize| {
                OwnFile::opened(&paths[index], &open[index]).expect("the file is open")
            };
            let files = OwnFiles { lock: own_file(0), socket: own_file(1) };
            let waiting = spawn(files.wait_for_loss(Instant::now(), PERIOD));
            Self { _base: base, dir, _open: open, waiting }
        }

        async fn assert_still_ours(&mut self, time: Duration) {
            let waited = timeout(time, &mut self.waiting).await;
            waited.expect_err("the files are still ours");
        }

        async fn lost(self) -> Lost {
            let lost = timeout(PERIOD + Duration::from_secs(1), self.waiting).await;
            lost.expect("it is noticed after a period").expect("no panic")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_that_is_deleted_or_replaced_is_noticed() {
        for name in ["lock", "sock"] {
            for is_replaced in [false, true] {
                let mut watched = Watched::new();
                watched.assert_still_ours(100 * PERIOD + PERIOD / 2).await;
                let path = watched.dir.join(name);
                fs::remove_file(&path).expect("file removed");
                let expected = if is_replaced {
                    fs::write(&path, "").expect("file written");
                    Lost::Replaced(path)
                } else {
                    Lost::Deleted(path)
                };
                assert_eq!(watched.lost().await, expected);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_deleted_directory_is_noticed() {
        for is_file_now in [false, true] {
            let watched = Watched::new();
            fs::remove_dir_all(&watched.dir).expect("directory deleted");
            if is_file_now {
                fs::write(&watched.dir, "").expect("file written");
            }
            let lock = watched.dir.join("lock");
            assert_eq!(watched.lost().await, Lost::Deleted(lock));
        }
    }

    // <llm-prose>
    // Even the superuser can't follow a symlink that points to itself.
    // </llm-prose>
    #[tokio::test(start_paused = true)]
    async fn another_error_is_no_loss() {
        let mut watched = Watched::new();
        let moved = watched.dir.with_file_name("moved");
        fs::rename(&watched.dir, &moved).expect("directory moved");
        symlink(&watched.dir, &watched.dir).expect("symlink created");
        watched.assert_still_ours(100 * PERIOD + PERIOD / 2).await;

        fs::remove_file(&watched.dir).expect("symlink removed");
        fs::rename(&moved, &watched.dir).expect("directory moved back");
        watched.assert_still_ours(PERIOD).await;
        let socket = watched.dir.join("sock");
        fs::remove_file(&socket).expect("file removed");
        assert_eq!(watched.lost().await, Lost::Deleted(socket));
    }
}
