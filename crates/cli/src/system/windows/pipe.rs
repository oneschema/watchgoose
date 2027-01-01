// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Any program can create a named pipe with our name before the daemon starts. `connect`
//! therefore checks the pipe's owner (which another user can't forge) and its integrity
//! level (which is low for a sandboxed program) before sending anything.
// </llm-prose>

use super::own_file::OwnFile;
use crate::runtime::blocking;
use std::{
    fs::{File, OpenOptions},
    io, mem,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsHandle, AsRawHandle},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use thiserror::Error;
#[cfg(test)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::{
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    task::JoinSet,
    time::sleep,
};
use tracing::{debug, warn};
use watchgoose_sys::windows::security::{Descriptor, Sid, to_wide, why_not_ours};
use windows_sys::{
    Wdk::Storage::FileSystem::{
        FILE_PIPE_CLOSING_STATE, FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation,
        NtQueryInformationFile,
    },
    Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY},
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::{
            IO::IO_STATUS_BLOCK,
            Pipes::{NMPWAIT_NOWAIT, WaitNamedPipeW},
        },
    },
};

const PREFIX: &str = r"\\.\pipe\";
const MAX_ADDRESS_LEN: usize = 256;
// <llm-prose>
/// If more than this many clients connect at the same time, the extra ones get
/// `ERROR_PIPE_BUSY`. Our own tool retries, but jj doesn't.
// </llm-prose>
const WAITING_INSTANCES: usize = 32;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const BUSY_RETRY: Duration = Duration::from_millis(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSE_RETRY: Duration = Duration::from_millis(1);

pub type Stream = NamedPipeServer;
pub type ToolStream = File;

// <llm-prose>
/// Two directories with valid UTF-16 names never get the same address: `C:\a\b` becomes
/// `C--a-b`, and `C:\a-b` becomes `C--a_-b`.
// </llm-prose>
pub fn default_address(state_dir: &Path) -> PathBuf {
    let name = state_dir.to_string_lossy().replace('_', "__").replace('-', "_-");
    let name = name.replace(['\\', '/', ':'], "-");
    format!("{PREFIX}watchgoose-{name}").into()
}

pub fn check_address(path: &Path) -> Result<(), AddressError> {
    let is_valid = path.to_str().is_some_and(|path| {
        path.encode_utf16().count() <= MAX_ADDRESS_LEN
            && path
                .strip_prefix(PREFIX)
                .is_some_and(|name| !name.is_empty() && !name.contains(['\\', '/', '\0']))
    });
    if is_valid { Ok(()) } else { Err(AddressError { path: path.to_owned() }) }
}

#[derive(Debug, Error)]
#[error(
    "{} can't be the name of the daemon's pipe. Choose one like {PREFIX}watchgoose with \
     --sockname, with at most {MAX_ADDRESS_LEN} characters and no other backslash",
    path.display()
)]
pub struct AddressError {
    path: PathBuf,
}

#[derive(Debug)]
pub struct Listener {
    waiting: JoinSet<io::Result<NamedPipeServer>>,
    is_short: bool,
    path: PathBuf,
    owner: Sid,
}

impl Listener {
    // <llm-prose>
    /// Call this inside a Tokio runtime. Binding fails if another program already has a
    /// pipe with this name.
    // </llm-prose>
    pub fn bind(path: PathBuf) -> Result<Self, ListenError> {
        let failed = |error: io::Error| ListenError::Create { path: path.clone(), error };
        let owner = Sid::owner_for_us().map_err(failed)?;
        let descriptor = Descriptor::for_pipe(&owner).map_err(failed)?;
        let first = match create_instance(&path, &descriptor, Position::First) {
            Ok(first) => first,
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                return Err(ListenError::Taken { path });
            }
            Err(error) => return Err(failed(error)),
        };
        // <llm-prose>
        // Clients can connect as soon as `first` exists, and jj doesn't retry when the
        // pipe is busy, so we create the other instances immediately after `first` and
        // don't start any task until all of them exist.
        // </llm-prose>
        let mut instances = vec![first];
        while instances.len() < WAITING_INSTANCES {
            let instance = create_instance(&path, &descriptor, Position::Later);
            instances.push(instance.map_err(failed)?);
        }
        let mut this =
            Self { waiting: JoinSet::new(), is_short: false, path: path.clone(), owner };
        for instance in instances {
            this.wait_on(instance);
        }
        Ok(this)
    }

    // <llm-prose>
    /// Dropping this future doesn't lose a client.
    // </llm-prose>
    pub async fn accept(&mut self) -> io::Result<Stream> {
        loop {
            // <llm-prose>
            // If `refill` fails while at least one instance is still waiting, we warn
            // instead of failing, and the next call to `accept` tries again. We return
            // the error only if no instance is waiting. Once no instance is left, another
            // program can take the pipe name.
            // </llm-prose>
            let refilled = self.refill();
            let was_short = mem::replace(&mut self.is_short, refilled.is_err());
            if let Err(error) = refilled {
                if self.waiting.is_empty() {
                    return Err(error);
                }
                if !was_short {
                    warn!(
                        "can't create more instances of {}, so clients may find it busy: {error}",
                        self.path.display()
                    );
                }
            }
            let connected = self.waiting.join_next().await.expect("an instance waits");
            match connected.expect("a task that waits for a client ends normally") {
                Ok(stream) => return Ok(stream),
                Err(error) => debug!("a client left while it was connecting: {error}"),
            }
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        if self.waiting.len() == WAITING_INSTANCES {
            return Ok(());
        }
        let descriptor = Descriptor::for_pipe(&self.owner)?;
        while self.waiting.len() < WAITING_INSTANCES {
            let instance = create_instance(&self.path, &descriptor, Position::Later)?;
            self.wait_on(instance);
        }
        Ok(())
    }

    fn wait_on(&mut self, instance: NamedPipeServer) {
        self.waiting.spawn(async move {
            instance.connect().await?;
            Ok(instance)
        });
    }

    pub fn address(&self) -> &Path {
        &self.path
    }

    pub fn own_file(&self) -> &OwnFile {
        &OwnFile
    }

    // <llm-prose>
    /// Closes the waiting instances. The pipe itself disappears once the last client
    /// connection closes too.
    ///
    /// Tokio doesn't close an instance until its driver sees that waiting for a client
    /// was canceled, which can happen a moment later. Until then, a client could still
    /// connect with nobody to answer it, so we wait until the pipe stops accepting
    /// clients.
    // </llm-prose>
    pub async fn close(mut self, _lock: OwnFile) -> io::Result<()> {
        self.waiting.shutdown().await;
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        while accepts_clients(&self.path) {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            sleep(CLOSE_RETRY).await;
        }
        Ok(())
    }
}

fn accepts_clients(path: &Path) -> bool {
    let path = to_wide(path);
    // <llm-prose>
    // SAFETY: `path` is NUL-terminated and remains valid until `WaitNamedPipeW` returns.
    // </llm-prose>
    unsafe { WaitNamedPipeW(path.as_ptr(), NMPWAIT_NOWAIT) != 0 }
}

#[derive(Clone, Copy, Debug)]
enum Position {
    // <llm-prose>
    /// Creates the pipe. Its security descriptor applies to every instance.
    // </llm-prose>
    First,
    Later,
}

fn create_instance(
    path: &Path,
    descriptor: &Descriptor,
    position: Position,
) -> io::Result<NamedPipeServer> {
    let is_first = match position {
        Position::First => true,
        Position::Later => false,
    };
    let mut attributes = descriptor.attributes();
    let mut options = ServerOptions::new();
    options.first_pipe_instance(is_first).reject_remote_clients(true);
    // <llm-prose>
    // SAFETY: The pointer points to a `SECURITY_ATTRIBUTES` struct as Tokio requires.
    // Both `attributes` and the `descriptor` it references live until the call returns,
    // and `CreateNamedPipeW` copies the descriptor.
    // </llm-prose>
    unsafe {
        options.create_with_security_attributes_raw(path, (&raw mut attributes).cast())
    }
}

#[derive(Debug, Error)]
pub enum ListenError {
    #[error(
        "{} already exists. Another program has it, or a daemon with another state file. Stop \
         that one, or choose another name with --sockname",
        path.display()
    )]
    Taken { path: PathBuf },
    #[error("can't create the pipe {}: {error}", path.display())]
    Create { path: PathBuf, error: io::Error },
}

// <llm-prose>
/// Connects to the daemon's named pipe, failing if it isn't ours.
///
/// We pass `SECURITY_IDENTIFICATION` to prevent impersonation, because we know who the
/// server is only after connecting.
// </llm-prose>
pub fn connect(address: &Path) -> io::Result<ToolStream> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    let pipe = loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(address);
        match opened {
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                thread::sleep(BUSY_RETRY);
            }
            opened => break opened?,
        }
    };
    match why_not_ours(&pipe)? {
        None => Ok(pipe),
        Some(reason) => Err(io::Error::new(io::ErrorKind::PermissionDenied, reason)),
    }
}

pub fn has_left<H: AsHandle>(stream: &H) -> bool {
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut information = FILE_PIPE_LOCAL_INFORMATION::default();
    // <llm-prose>
    // SAFETY: The handle stays open while borrowed, and both pointers point to local
    // variables. `FILE_PIPE_LOCAL_INFORMATION` is the struct for
    // `FilePipeLocalInformation` and holds only integers, and the kernel writes at most
    // `size_of_val(&information)` bytes to it.
    //
    // Although the handle is opened for overlapped I/O, `query` in `watchgoose-sys`
    // explains why this call still finishes its writes before returning and queues no
    // packet on the handle's I/O completion port. Otherwise, Tokio would mistake an
    // unknown packet for one of its own and use a number in it as a pointer.
    // </llm-prose>
    let status = unsafe {
        NtQueryInformationFile(
            stream.as_handle().as_raw_handle(),
            &raw mut status_block,
            (&raw mut information).cast(),
            size_of_val(&information) as u32,
            FilePipeLocalInformation,
        )
    };
    status >= 0 && information.NamedPipeState == FILE_PIPE_CLOSING_STATE
}

// <llm-prose>
/// Tokio copies what we write and hands the next part to the kernel only once there's
/// room in the pipe. If the daemon exited before that, the client would receive only part
/// of its answer.
// </llm-prose>
pub async fn finish(stream: &Stream) {
    let Ok(handle) = stream.as_handle().try_clone_to_owned() else { return };
    // <llm-prose>
    // This fails if the client has left, in which case there's nothing to wait for.
    //
    // The duplicated handle shares Tokio's completion port, which must not receive an
    // unknown packet (see `has_left`). `FlushFileBuffers` never queues one and returns
    // only once the request has ended (we read this in `ntoskrnl.exe` on Windows 11,
    // ARM64).
    // </llm-prose>
    let _ = blocking(move || File::from(handle).sync_all()).await;
}

#[cfg(test)]
pub async fn pair() -> (Stream, NamedPipeClient) {
    let mut listener = tests::listener();
    let client = ClientOptions::new().open(listener.address()).expect("connected");
    (listener.accept().await.expect("the client is accepted"), client)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        io::{Read, Write},
        process::{self, Command},
        sync::atomic::{AtomicU32, Ordering},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        runtime::Runtime,
        task::spawn_blocking,
        time::timeout,
    };
    use watchgoose_sys::windows::security::{NotOurs, is_administrator};
    use windows_sys::Win32::Foundation::ERROR_INVALID_OWNER;

    fn address() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("{PREFIX}watchgoose-test-{}-{number}", process::id()).into()
    }

    pub(super) fn listener() -> Listener {
        Listener::bind(address()).expect("the pipe is new")
    }

    fn runtime() -> Runtime {
        Runtime::new().expect("the runtime can start")
    }

    fn foreign_owner() -> Sid {
        if is_administrator().expect("we can ask") {
            Sid::user().expect("we are a user")
        } else {
            Sid::administrators()
        }
    }

    #[test]
    fn many_clients_can_connect_at_the_same_time() {
        const CLIENTS: usize = 200;
        const ROUNDS: usize = 20;
        runtime().block_on(async {
            let mut listener = listener();
            let address = listener.address().to_owned();
            let mut clients = JoinSet::new();
            for client in 0..CLIENTS {
                let address = address.clone();
                clients.spawn_blocking(move || {
                    for round in 0..ROUNDS {
                        let mut pipe = connect(&address).expect("connected");
                        let sent = (client * ROUNDS + round).to_le_bytes();
                        pipe.write_all(&sent).expect("request sent");
                        let mut received = Vec::new();
                        pipe.read_to_end(&mut received).expect("answer received");
                        assert_eq!(received, sent);
                    }
                });
            }
            let mut servers = JoinSet::new();
            for _ in 0..CLIENTS * ROUNDS {
                let mut stream = listener.accept().await.expect("a client is accepted");
                servers.spawn(async move {
                    let mut request = [0; size_of::<usize>()];
                    stream.read_exact(&mut request).await.expect("request received");
                    stream.write_all(&request).await.expect("answer sent");
                });
            }
            while let Some(client) = clients.join_next().await {
                client.expect("the client doesn't panic");
            }
            while let Some(server) = servers.join_next().await {
                server.expect("the server doesn't panic");
            }
        });
    }

    #[test]
    fn clients_that_come_together_dont_find_the_pipe_busy() {
        runtime().block_on(async {
            let mut listener = listener();
            let address = listener.address().to_owned();
            let open = || OpenOptions::new().read(true).write(true).open(&address);
            let clients: Vec<File> = (0..WAITING_INSTANCES)
                .map(|_| open().expect("an instance waits"))
                .collect();
            let error = open().expect_err("every instance is taken");
            assert_eq!(error.raw_os_error(), Some(ERROR_PIPE_BUSY as i32));
            for _ in &clients {
                listener.accept().await.expect("each client is accepted");
            }
            open().expect("there are new instances");
        });
    }

    #[test]
    fn a_pipe_with_our_name_is_an_error() {
        runtime().block_on(async {
            let first = listener();
            let path = first.address().to_owned();
            let error = Listener::bind(path.clone()).expect_err("the name is taken");
            let expected = ListenError::Taken { path: path.clone() };
            assert_eq!(error.to_string(), expected.to_string());
            first.close(OwnFile).await.expect("closed");
            let error = connect(&path).expect_err("nobody listens");
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
            Listener::bind(path).expect("the name is free");
        });
    }

    #[test]
    fn the_pipe_belongs_to_the_group_only_for_an_administrator() {
        runtime().block_on(async {
            let listener = listener();
            let pipe = connect(listener.address()).expect("connected");
            let expected = if is_administrator().expect("we can ask") {
                Sid::administrators()
            } else {
                Sid::user().expect("we are a user")
            };
            assert_eq!(Sid::owner_of(&pipe).expect("the pipe has an owner"), expected);
        });
    }

    // <llm-prose>
    // As an administrator, we can create a pipe owned by the normal user and test that
    // `connect` refuses it. Without administrator rights, Windows won't let us create a
    // pipe owned by someone else, which is what `connect` relies on.
    // </llm-prose>
    #[test]
    fn a_client_refuses_a_pipe_of_another_owner() {
        runtime().block_on(async {
            let path = address();
            let theirs = foreign_owner();
            let descriptor = Descriptor::for_pipe(&theirs).expect("it is valid");
            let foreign = create_instance(&path, &descriptor, Position::First);
            if is_administrator().expect("we can ask") {
                let mut foreign = foreign.expect("an administrator can name any owner");
                let address = path.clone();
                let client = spawn_blocking(move || connect(&address));
                foreign.connect().await.expect("the client connects");
                let error = client.await.expect("it doesn't panic");
                let error = error.expect_err("the owner is wrong");
                let ours = Sid::owner_for_us().expect("we can ask");
                assert_eq!(
                    error.to_string(),
                    NotOurs::Owner { theirs, ours }.to_string()
                );
                let mut received = Vec::new();
                foreign.read_to_end(&mut received).await.expect("the client has left");
                assert_eq!(received, b"", "the client sends nothing");
            } else {
                let error = foreign.expect_err("only an administrator can do this");
                assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_OWNER as i32));
            }
        });
    }

    #[test]
    fn a_client_refuses_a_pipe_of_a_sandboxed_program() {
        runtime().block_on(async {
            let owner = Sid::owner_for_us().expect("we can ask");
            for (level, is_accepted) in [("LW", false), ("ME", true)] {
                let path = address();
                let descriptor = Descriptor::for_pipe_with_level(&owner, level);
                let descriptor = descriptor.expect("it is valid");
                let mut pipe = create_instance(&path, &descriptor, Position::First)
                    .expect("our level is high enough");
                let client = spawn_blocking(move || connect(&path));
                pipe.connect().await.expect("the client connects");
                let connected = client.await.expect("it doesn't panic");
                let error = connected.err().map(|error| error.to_string());
                let expected = NotOurs::LowIntegrity.to_string();
                assert_eq!(error, (!is_accepted).then_some(expected), "{level}");
                let mut received = Vec::new();
                pipe.read_to_end(&mut received).await.expect("the client has left");
                assert_eq!(received, b"", "the client sends nothing");
            }
        });
    }

    const PIPE_VARIABLE: &str = "WATCHGOOSE_TEST_PIPE";

    #[test]
    #[ignore = "another test runs this"]
    fn open_a_pipe() {
        let path = env::var_os(PIPE_VARIABLE).expect("the test sets this");
        for (reads, writes) in [(true, false), (false, true)] {
            let opened = OpenOptions::new().read(reads).write(writes).open(&path);
            println!("opened: {}", opened.is_ok());
        }
    }

    #[test]
    fn a_sandboxed_program_cant_open_the_pipe() {
        let dir = tempfile::tempdir().expect("directory created");
        let program = dir.path().join("sandboxed.exe");
        fs::copy(env::current_exe().expect("we are a program"), &program)
            .expect("file copied");
        let icacls = |args: &[&str]| {
            let output = Command::new("icacls").arg(&program).args(args).output();
            let output = output.expect("icacls runs");
            assert!(output.status.success(), "{output:?}");
        };
        // <llm-prose>
        // Changing the integrity level requires more permissions than a directory may
        // give new files.
        // </llm-prose>
        let user = Sid::user().expect("we are a user");
        icacls(&["/grant", &format!("*{}:F", user.as_str())]);
        // <llm-prose>
        // Windows runs a process at no higher than its executable's integrity level.
        // </llm-prose>
        let run = |level: &str, path: &Path| {
            icacls(&["/setintegritylevel", level]);
            let mut command = Command::new(&program);
            command.args(["--exact", "system::windows::pipe::tests::open_a_pipe"]);
            command.args(["--ignored", "--nocapture"]).env(PIPE_VARIABLE, path);
            let output = command.output().expect("the program runs");
            let output = String::from_utf8_lossy(&output.stdout).into_owned();
            let opened: Vec<bool> = output
                .lines()
                .filter_map(|line| line.split_once("opened: "))
                .map(|(_, opened)| opened == "true")
                .collect();
            assert_eq!(opened.len(), 2, "it tries to read and to write: {output}");
            opened
        };
        runtime().block_on(async {
            let listener = listener();
            assert_eq!(run("low", listener.address()), [false, false]);
            assert_eq!(run("medium", listener.address()), [true, true]);
        });
    }

    #[test]
    fn a_client_that_has_left_is_noticed_although_we_havent_read_everything() {
        runtime().block_on(async {
            let mut listener = listener();
            let mut client = connect(listener.address()).expect("connected");
            let stream = listener.accept().await.expect("the client is accepted");
            assert!(!has_left(&stream));
            // <llm-prose>
            // Tokio reads part of these bytes in advance, but not all 50,000.
            // </llm-prose>
            client.write_all(&[b' '; 50_000]).expect("sent");
            assert!(!has_left(&stream));
            drop(client);
            assert!(has_left(&stream));
        });
    }

    #[test]
    fn finish_waits_until_the_client_has_read_everything() {
        const LEN: usize = 1_000_000;
        runtime().block_on(async {
            let mut listener = listener();
            let mut client = connect(listener.address()).expect("connected");
            let mut stream = listener.accept().await.expect("the client is accepted");
            stream.write_all(&[b' '; LEN]).await.expect("Tokio takes everything");
            let mut finished = Box::pin(finish(&stream));
            timeout(Duration::from_millis(200), &mut finished)
                .await
                .expect_err("the client hasn't read anything");
            let reader = spawn_blocking(move || {
                client.read_exact(&mut vec![0; LEN]).expect("everything arrives");
                client
            });
            finished.await;
            reader.await.expect("the reader doesn't panic");
        });
    }

    #[test]
    fn an_address_has_to_be_the_name_of_a_pipe() {
        let state_dir = Path::new(r"C:\Users\me\dir");
        let default = default_address(state_dir);
        assert_eq!(default, Path::new(r"\\.\pipe\watchgoose-C--Users-me-dir"));
        check_address(&default).expect("it is a pipe");
        for (path, name) in
            [(r"C:\a-b", "C--a_-b"), (r"C:\a_-b", "C--a___-b"), (r"C:\a_\b", "C--a__-b")]
        {
            let address = format!("{PREFIX}watchgoose-{name}");
            assert_eq!(default_address(Path::new(path)), Path::new(&address));
        }
        let long = format!("{PREFIX}{}", "x".repeat(MAX_ADDRESS_LEN));
        for path in [r"C:\sock", PREFIX, r"\\.\pipe\a\b", r"\\server\pipe\x", &long] {
            check_address(Path::new(path)).expect_err(path);
        }
    }
}
