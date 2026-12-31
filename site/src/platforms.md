<!-- SPDX-License-Identifier: MPL-2.0 -->

# Platforms and containers

Watchy runs on Linux, macOS, illumos, and Windows. For kernel details, see `docs/design.md` and
`docs/platform-defects.md` in the repository.

| System | What reports changes | Most important limitation | What to look at |
| --- | --- | --- | --- |
| Linux | inotify | Watch, instance, and queue limits; queries look at every path on `vfat` and `exfat` | `watchy doctor`, `watchy root-status` |
| macOS | FSEvents and kqueue | Late events and writes to files that are still open | `watchy watchman debug-root-status` |
| illumos | Event ports | Newly watched paths can miss changes for at least 30 seconds; `process.max-port-events` | `watchy root-status` |
| Windows | Operating-system events and the volume's change journal | Unfinished; FAT32 and exFAT unsupported; can miss some changes without a change journal | `watchy root-status`, `watchy watchman debug-watcher-info` |

## Linux { #linux }

Watchy uses inotify on Linux, which has three kernel limits. In a container, all three limits
belong to the host.

- **`fs.inotify.max_user_watches`.** Each watched directory needs one inotify watch. When the
  limit is used up, watchy looks at the remaining directories itself, so queries get slower and
  subscriptions hear about changes late. Check it with
  [`watchy doctor`](troubleshooting.md#doctor), and raise it with `watchy doctor --fix` (which
  uses `sudo` after asking).
- **`fs.inotify.max_user_instances`.** Each watched directory tree needs one inotify instance.
  When the limit is used up, no further directory tree can be watched. Check and raise it with
  `watchy doctor` and `watchy doctor --fix`.
- **`fs.inotify.max_queued_events`.** If a burst has more events than the queue holds, the kernel
  drops some of them, and watchy has to _crawl_ (read the whole tree) again. Check
  `watchy root-status` for lost events, and raise this limit if bursts overflow the queue. A
  higher value only applies to watches that begin after the change.

If you want to raise a limit yourself, `watchy doctor` prints commands like these for an
administrator:

```console
echo fs.inotify.max_user_watches=1048576 | sudo tee /etc/sysctl.d/99-watchy-max_user_watches.conf
sudo sysctl -p /etc/sysctl.d/99-watchy-max_user_watches.conf
```

Mounts below a root are watched unless you [ignore](settings.md#ignores) them.

## macOS { #macos }

On macOS, normal queries can miss [late events](troubleshooting.md#late) and writes to files that
are still open, and nothing in a query's answer shows that either happened.

- **Late events.** After a short burst of changes, late events arrived less than a millisecond
  later in our tests, but they can be minutes late when one very busy process puts the system far
  behind.
- **Writes to open files.** Changes written to a file that is still open aren't seen until the
  file closes.

A [crawl per query](settings.md#crawl) finds both because it reads the metadata of the whole tree
each time. On an M1 Mac mini, reading the metadata of the tree took about 0.1 seconds for 30,000
files and 1 second for 120,000 files.

Watchy also has two smaller limits on macOS:

- **Open directories.** On APFS, watchy keeps directories open up to `max-open-directories`
  ([settings](settings.md#user)). By default, this limit is the smallest of a quarter of
  the files the daemon can have open, an eighth of `kern.maxfiles`, and 8,192. Past that limit,
  or on HFS+, the deletion of a file that has ever had several hard links isn't seen until the
  next _background check_. You can inspect `unregistered` in
  `watchy watchman debug-root-status /path/to/root`.
- **Path length.** A directory whose path has 1,024 bytes or more can't be watched.

## illumos { #illumos }

We test watchy on ZFS with event ports, which are limited by `process.max-port-events`. Keep
these behaviors in mind on illumos:

- **Newly watched paths.** Newly watched paths can miss changes that were already in progress
  until a check runs at least 30 seconds later. Because checks only run while the directory is in
  use, the first query after a long pause can return an old state for newly watched paths.
- **Files with more than eight hard links.** Files with more than eight hard links generate no
  events, so queries look at them each time.
- **Non-zero `ftruncate`.** Calling `ftruncate` to a size other than zero generates no event.
- **Chroots.** In a chroot without `kstat` or `/etc/mnttab`, queries crawl and return a complete
  list.
- **Zones sharing a home directory.** Zones that share a home directory aren't told apart, so
  only one of them can use watchy at a time.

## Windows { #windows }

**Windows support isn't finished.** All commands work, but watchy hasn't been used much on Windows
yet. NTFS and ReFS work, while FAT32 and exFAT aren't supported.

Clients talk to the daemon over a named pipe instead of a Unix domain socket. Clients such as jj
need [`watchman.exe`](watchman/index.md#setup) on `PATH`, copied or symlinked from `watchy.exe`
rather than wrapped in a `.cmd` or `.bat` file. Requests accept `/` or `\` with a drive letter,
and answers use `/` with the volume's casing.

Administrator daemons (including those started in administrator SSH sessions) use a separate named
pipe and separate files, and they restrict `--statefile` to their own state directory:

| | Normally | As administrator |
| --- | --- | --- |
| State file, log | `%LOCALAPPDATA%\watchy` | `%ProgramData%\watchy-<your security ID>` |
| Config file | `%APPDATA%\watchy\config.toml` | `%ProgramData%\watchy-<your security ID>\watchy\config.toml` |

Good to know:

- The daemon ends when you log out.
- If an editor or build system starts the daemon in a job object, the daemon can end together with
  that program, and the next command starts a new one.
- No directory above a watched directory can be renamed while the directory is watched.
- A write to a file that is held open isn't seen until the file is closed or flushed.
- Directories that OneDrive or ProjFS create can show as unreadable.
- A daemon that an administrator started can't be used by your normal programs, and the other way
  around.

??? note "Triggers on Windows"

    --8<-- "docs/watchman-compatibility.md:windows-triggers"

### The change journal { #journal }

Watchy reads the volume's change journal to catch changes that directory events can miss. For
example, one program writes `dir\file` while another renames `dir`. Without the journal, watchy
can miss that write until something else happens to the file, and on ReFS it can show a deleted
file until the next check. If a volume has no journal, `watchy root-status` warns you.

First, run `watchy watchman debug-watcher-info C:\src\repo` and inspect `watchy_journal` to see
whether the volume already has a journal. Then decide whether to create one, because watchy never
creates a journal on its own and doesn't require one. If a volume already has a journal and
`dropped_records` in `debug-watcher-info` grows, a larger journal helps.

To create a 32 MiB journal on `D:`, run this command as administrator (watchy notices a new
journal after 30 seconds or more):

```powershell
fsutil usn createjournal m=33554432 a=8388608 D:
```

## Containers and sandboxes { #containers }

A container that shares your home directory, such as distrobox or toolbox, gets a daemon of its
own automatically under `containers/<name>` in the state directory.

- The host daemon and the container daemon both see all changes, but they have separate watches
  and triggers.
- When you switch jj between the host and a container, the first answer is a complete list
  because the other daemon answered last, and the answers after it are fast again.
- A container that is recreated with Docker or a plain `podman run` starts without watches,
  because its ID is new.
- State directories of containers that are gone are never deleted.

Sandboxes and shared home directories behave differently:

- In a sandbox, the command-line tool and `Watchy::connect` compare their `/` with the daemon's
  `/`, and refuse to go on if they are different. When that happens, jj scans all files itself,
  which is slow but correct.
- If the first command runs inside a sandbox, the daemon starts there, and commands outside fail
  until you run `watchy stop`.
- Passing an explicit `--socket` (or `--unix-listener-path`) skips this comparison in the tool.
- If several machines share a home directory over a network, only the first machine can use
  watchy. Commands on the other machines fail after 20 seconds until you set `XDG_STATE_HOME` to
  a local directory.

## Network file systems { #network }

Network file systems generate no events for changes that other machines make, which is one reason
watchy can't rely on events there. For safety, watchy looks at all paths there, including for
changes made by this machine.

- Normal queries look at every path, so they are as slow as scanning the directory directly, and
  subscriptions wait for a check.
- If the server doesn't answer, commands for that directory wait, while other directories go on
  working.
- This machine's cache can lag seconds behind the server.
- If the server's system clock is ahead of yours, changed files repeat until your system clock
  catches up.

Keep sources and `XDG_STATE_HOME` on a local disk.
