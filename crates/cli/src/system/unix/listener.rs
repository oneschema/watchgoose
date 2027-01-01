// SPDX-License-Identifier: MPL-2.0

use super::{OwnFile, Stream};
use rustix::{
    io::{FdFlags, fcntl_setfd},
    net::{AddressFamily, SocketAddrUnix, SocketType, bind, listen, socket},
};
use std::{
    fs::{self, Permissions},
    io,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixListener as BoundSocket,
    },
    path::{Path, PathBuf},
};
use thiserror::Error;
use tokio::{net::UnixListener, task::block_in_place};
use tracing::warn;

const BACKLOG: i32 = 128;

#[derive(Debug)]
pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
    own_file: OwnFile,
}

impl Listener {
    // <llm-prose>
    /// Creates the socket at `path` and starts listening on it.
    ///
    /// Call this inside a Tokio runtime after locking the `.lock` file next to `path`.
    /// With that lock held, no other watchgoose daemon is using `path`, so we delete any
    /// existing socket there.
    // </llm-prose>
    pub fn bind(path: PathBuf) -> Result<Self, ListenError> {
        let bind_failed =
            |error: io::Error| ListenError::Bind { path: path.to_owned(), error };
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::remove_file(&path).map_err(bind_failed)?;
            }
            Ok(_) => return Err(ListenError::NotASocket { path: path.to_owned() }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(bind_failed(error)),
        }
        let address =
            SocketAddrUnix::new(&path).map_err(|error| bind_failed(error.into()))?;
        let socket = socket(AddressFamily::UNIX, SocketType::STREAM, None)
            .map_err(|error| bind_failed(error.into()))?;
        // <llm-prose>
        // macOS can't set `CLOEXEC` in `socket()`. Setting it here keeps trigger commands
        // from inheriting the socket, and nothing can spawn in between because the daemon
        // starts programs only once it serves clients.
        // </llm-prose>
        fcntl_setfd(&socket, FdFlags::CLOEXEC)
            .map_err(|error| bind_failed(error.into()))?;
        bind(&socket, &address).map_err(|error| bind_failed(error.into()))?;

        // <llm-prose>
        // `bind` creates the socket with umask permissions, which may be too open. Nobody
        // can connect before `listen`, so we tighten them first. We can't use
        // `UnixListener::bind` because it calls `listen` immediately.
        // </llm-prose>
        let set_failed = |error: io::Error| ListenError::SetPermissions {
            path: path.to_owned(),
            error,
        };
        fs::set_permissions(&path, Permissions::from_mode(0o600)).map_err(set_failed)?;
        listen(&socket, BACKLOG).map_err(|error| bind_failed(error.into()))?;
        let socket = BoundSocket::from(socket);
        socket.set_nonblocking(true).map_err(bind_failed)?;
        let socket = UnixListener::from_std(socket).map_err(bind_failed)?;
        let own_file = OwnFile::at(&path).map_err(bind_failed)?;
        Ok(Self { socket, path, own_file })
    }

    pub async fn accept(&mut self) -> io::Result<Stream> {
        let (stream, _) = self.socket.accept().await?;
        Ok(stream)
    }

    pub fn address(&self) -> &Path {
        &self.path
    }

    pub fn own_file(&self) -> &OwnFile {
        &self.own_file
    }

    // <llm-prose>
    /// Stops listening and deletes the socket if it's still ours.
    ///
    /// While `lock` is ours, no other daemon creates a socket at `path`. Without it, one
    /// could do so at any time, including right after we check, so we leave whatever is
    /// there. If it's still our socket, the next daemon will replace it.
    // </llm-prose>
    pub async fn close(self, lock: OwnFile) -> io::Result<()> {
        let Self { socket, path, own_file } = self;
        // <llm-prose>
        // We don't use the blocking pool because all of its threads may be stuck.
        // </llm-prose>
        block_in_place(|| {
            // <llm-prose>
            // We check before dropping `socket`, because once it's dropped a new file can
            // reuse the same inode number.
            // </llm-prose>
            let lost = match lock.find_loss()? {
                Some(lost) => Some(lost),
                None => own_file.find_loss()?,
            };
            drop(socket);
            match lost {
                None => fs::remove_file(path),
                Some(lost) => {
                    warn!("{lost}, so the socket {} is left alone", path.display());
                    Ok(())
                }
            }
        })
    }
}

pub fn check_address(path: &Path) -> Result<(), AddressError> {
    match SocketAddrUnix::new(path) {
        Ok(_) => Ok(()),
        Err(_) => {
            Err(AddressError { path: path.to_owned(), len: path.as_os_str().len() })
        }
    }
}

#[derive(Debug, Error)]
#[error(
    "the path of the socket is too long for this system. It has {len} bytes: {}. Choose a \
     shorter one with --unix-listener-path, or set $XDG_STATE_HOME to a shorter directory",
    path.display()
)]
pub struct AddressError {
    path: PathBuf,
    len: usize,
}

#[derive(Debug, Error)]
pub enum ListenError {
    #[error("bind({}): {error}", path.display())]
    Bind { path: PathBuf, error: io::Error },
    #[error(
        "{} already exists and isn't a socket. Remove it, or choose another path with \
         --sockname",
        path.display()
    )]
    NotASocket { path: PathBuf },
    #[error("can't set the permissions of {}: {error}", path.display())]
    SetPermissions { path: PathBuf, error: io::Error },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lock::DaemonLock,
        runtime::{self, Workers},
    };

    #[test]
    fn only_a_socket_is_replaced() {
        let runtime = runtime::start(Workers::One).expect("runtime started");
        let _entered = runtime.enter();
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("sock");
        fs::write(&path, "contents").expect("file written");
        let error = Listener::bind(path.clone()).expect_err("the path is a file");
        assert_eq!(
            error.to_string(),
            ListenError::NotASocket { path: path.clone() }.to_string(),
        );
        assert_eq!(fs::read_to_string(&path).expect("file read"), "contents");

        fs::remove_file(&path).expect("file removed");
        for _ in 0..2 {
            Listener::bind(path.clone()).expect("the path is free or a stale socket");
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Change {
        Nothing,
        Deleted,
        Replaced,
    }

    impl Change {
        fn apply(self, path: &Path) {
            match self {
                Self::Nothing => {}
                Self::Deleted => fs::remove_file(path).expect("file removed"),
                Self::Replaced => {
                    fs::remove_file(path).expect("file removed");
                    fs::write(path, "").expect("file written");
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_listener_only_deletes_its_own_socket() {
        for (socket_change, lock_change, is_left) in [
            (Change::Nothing, Change::Nothing, false),
            (Change::Deleted, Change::Nothing, false),
            (Change::Replaced, Change::Nothing, true),
            (Change::Nothing, Change::Deleted, true),
            (Change::Nothing, Change::Replaced, true),
        ] {
            let dir = tempfile::tempdir().expect("directory created");
            let lock_path = dir.path().join("lock");
            let lock = DaemonLock::acquire(&lock_path).expect("nobody has the lock");
            let path = dir.path().join("sock");
            let listener = Listener::bind(path.clone()).expect("the path is free");
            socket_change.apply(&path);
            lock_change.apply(&lock_path);
            listener.close(lock.own_file().clone()).await.expect("closed");
            assert_eq!(path.exists(), is_left, "{socket_change:?}, {lock_change:?}");
        }
    }
}
