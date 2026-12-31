// SPDX-License-Identifier: MPL-2.0

use super::facts::{DaemonProcess, OtherDaemon};
use crate::conversions;
use rustix::process::geteuid;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use watchy_types::units::ProcessId;

const DELETED: &str = " (deleted)";

impl DaemonProcess {
    pub fn look(id: ProcessId, spawn_args: &[OsString]) -> Self {
        let process = Path::new("/proc").join(id.to_string());
        // <llm-prose>
        // Paths in another namespace, such as a container, mean something different here,
        // so we can't compare the process's executable or arguments.
        // </llm-prose>
        if !has_our_namespaces(&process) {
            return Self { id: Some(id), ..Self::default() };
        }
        let program = fs::read_link(process.join("exe"));
        let was_replaced = program.is_ok_and(|program| is_deleted(&program));
        let args = args_of_daemon(&process);
        let is_restartable = args.is_some_and(|args| args == spawn_args);
        Self { id: Some(id), instance_id: None, was_replaced, is_restartable }
    }
}

impl OtherDaemon {
    pub fn list(
        system_root: &Path,
        own: Option<ProcessId>,
        socket: &Path,
    ) -> io::Result<Vec<Self>> {
        let own_socket = conversions::path(socket);
        let processes = processes_of_this_user(system_root)?;
        let daemons = processes.iter().filter_map(|process| Self::look(process));
        Ok(daemons
            .filter(|daemon| {
                own != Some(daemon.process) && daemon.socket.as_ref() != Some(&own_socket)
            })
            .collect())
    }

    fn look(process: &Path) -> Option<Self> {
        args_of_daemon(process)?;
        let id = ProcessId(process.file_name()?.to_str()?.parse().ok()?);
        let socket = has_our_namespaces(process).then(|| listening_socket(process));
        Some(Self {
            process: id,
            program: conversions::path(&program_of(process)?),
            socket: socket.flatten().as_deref().map(conversions::path),
        })
    }
}

fn has_our_namespaces(process: &Path) -> bool {
    ["mnt", "pid"].iter().all(|namespace| {
        let theirs = fs::read_link(process.join("ns").join(namespace));
        let ours = fs::read_link(Path::new("/proc/self/ns").join(namespace));
        theirs.is_ok_and(|theirs| ours.is_ok_and(|ours| theirs == ours))
    })
}

fn listening_socket(process: &Path) -> Option<PathBuf> {
    const ACCEPTS_CONNECTIONS: &[u8] = b"00010000";
    let descriptors = fs::read_dir(process.join("fd")).ok()?.flatten();
    let own: Vec<PathBuf> =
        descriptors.filter_map(|entry| fs::read_link(entry.path()).ok()).collect();
    let sockets = fs::read(process.join("net/unix")).ok()?;
    sockets.split(|byte| *byte == b'\n').find_map(|line| {
        let mut fields = line.splitn(7, |byte| *byte == b' ');
        let flags = fields.nth(3)?;
        let mut inode_and_path =
            fields.nth(2)?.trim_ascii_start().splitn(2, |byte| *byte == b' ');
        let inode = str::from_utf8(inode_and_path.next()?).ok()?;
        let path = inode_and_path.next()?;
        let is_own = || own.contains(&PathBuf::from(format!("socket:[{inode}]")));
        (flags == ACCEPTS_CONNECTIONS && path.starts_with(b"/") && is_own())
            .then(|| OsStr::from_bytes(path).into())
    })
}

fn args_of_daemon(process: &Path) -> Option<Vec<OsString>> {
    let program = program_of(process)?;
    let name = program.file_name()?.as_bytes();
    // <llm-prose>
    // Also matches `watchy.old` and `.watchy-wrapped` (Nix's name for the program behind
    // a wrapper).
    // </llm-prose>
    let name = name.strip_prefix(b".").unwrap_or(name);
    let is_watchy = name.strip_prefix(b"watchy").is_some_and(|rest| match rest {
        [] | [b'.' | b'-', ..] => true,
        [_, ..] => false,
    });
    if !is_watchy {
        return None;
    }
    let command_line = fs::read(process.join("cmdline")).ok()?;
    let command_line = command_line.strip_suffix(b"\0").unwrap_or(&command_line);
    let args = command_line.split(|byte| *byte == 0).skip(1);
    let args: Vec<OsString> = args.map(|arg| OsStr::from_bytes(arg).to_owned()).collect();
    let is_daemon =
        args.iter().any(|arg| arg == "--foreground" || arg == "-f" || arg == "daemon");
    is_daemon.then_some(args)
}

fn program_of(process: &Path) -> Option<PathBuf> {
    let program = fs::read_link(process.join("exe")).ok()?;
    let bytes = program.as_os_str().as_bytes();
    let path = bytes.strip_suffix(DELETED.as_bytes()).unwrap_or(bytes);
    Some(OsStr::from_bytes(path).into())
}

fn is_deleted(program: &Path) -> bool {
    program.as_os_str().as_bytes().ends_with(DELETED.as_bytes())
}

pub fn processes_of_this_user(system_root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut processes = Vec::new();
    for entry in fs::read_dir(system_root.join("proc"))? {
        let entry = entry?;
        let is_process = entry.file_name().to_str().is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit())
        });
        if is_process
            && entry
                .path()
                .metadata()
                .is_ok_and(|metadata| metadata.uid() == geteuid().as_raw())
        {
            processes.push(entry.path());
        }
    }
    Ok(processes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_socket_keeps_the_bytes_of_its_path() {
        let process = tempfile::tempdir().expect("directory created");
        for directory in ["fd", "net"] {
            fs::create_dir(process.path().join(directory)).expect("directory created");
        }
        symlink("socket:[42]", process.path().join("fd/3")).expect("symlink created");
        let sockets = b"Num       RefCount Protocol Flags    Type St Inode Path\n\
            0000000000000000: 00000002 00000000 00010000 0001 01    41 /other\n\
            0000000000000000: 00000003 00000000 00000000 0001 03    42 /connected\n\
            0000000000000000: 00000002 00000000 00010000 0001 01    42 /a  \xff b\n";
        fs::write(process.path().join("net/unix"), sockets).expect("file written");
        let expected = Path::new(OsStr::from_bytes(b"/a  \xff b"));
        assert_eq!(listening_socket(process.path()).as_deref(), Some(expected));
    }
}
