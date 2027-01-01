---
description: "Linux inotify limits, macOS FSEvents and kqueue, illumos event ports, the Windows change journal, and file systems that need full crawls"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Platforms and containers

Watchgoose runs on Linux, macOS, illumos, and Windows. For kernel details, see
[`docs/design.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/design.md) and
[`docs/platform-defects.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/platform-defects.md)
in the repository.

| System | Event source | Main limitation | Diagnostic commands |
| --- | --- | --- | --- |
| Linux | inotify | Kernel limits on inotify watches, instances, and queued events; `vfat` and `exfat` [need full crawls](#full-crawls) | `watchgoose doctor`, `watchgoose root-status` |
| macOS | FSEvents and kqueue | Queries can miss late events and writes to open files | `watchgoose watchman debug-root-status` |
| illumos | Event ports | Watchgoose can miss changes to newly watched paths for at least 30 seconds; event ports are limited by `process.max-port-events` | `watchgoose root-status` |
| Windows | Operating-system events and the volume's change journal | FAT32, exFAT, and network file systems aren't supported; watchgoose can miss changes without a [change journal](#journal) | `watchgoose root-status`, `watchgoose watchman debug-watcher-info` |

## Linux { #linux }

On Linux, watchgoose uses inotify. The kernel sets fairly conservative limits by default, which you
may need to increase. If you're in a container, the limits need to be set on the host.

- **`fs.inotify.max_user_watches`.** Each watched directory needs an inotify watch. Past this
  limit, watchgoose looks at the remaining directories itself, so queries slow down and
  subscriptions receive changes late.
- **`fs.inotify.max_user_instances`.** Each watched directory tree needs an inotify instance. Past
  this limit, watchgoose can't watch any more directory trees.
- **`fs.inotify.max_queued_events`.** If a burst of changes overflows the queue, the kernel drops
  events and watchgoose reads the whole directory tree again (a _crawl_). To check for lost events,
  run `watchgoose root-status`, and raise this limit if overflows keep happening.

To check or raise the watch and instance limits, run
[`watchgoose doctor`](troubleshooting.md#doctor) and `watchgoose doctor --fix`. To have existing
watches pick up the new limits, restart watchgoose.

To raise limits yourself, run:

```console
echo fs.inotify.max_user_watches=1048576 | sudo tee /etc/sysctl.d/99-watchgoose-max_user_watches.conf
sudo sysctl -p /etc/sysctl.d/99-watchgoose-max_user_watches.conf
```

Watchgoose watches file systems mounted below a watched directory unless you
[ignore](settings.md#ignores) them. If the mounted file system doesn't report every change,
watchgoose refuses to watch the directory by default (see [File systems that need full
crawls](#full-crawls)).

## macOS { #macos }

By default, due to platform bugs, queries on macOS can miss [late events](troubleshooting.md#late)
and writes to open files. This limitation is not indicated in query responses.

- **Late events.** Events usually arrive almost immediately, but under heavy file system load they
  can be delayed by several minutes.
- **Writes to open files.** Watchgoose doesn't see writes to an open file until it's closed.

To include these changes in every query, turn on a [crawl per query](settings.md#crawl), which reads
the whole directory tree's metadata on every query. For examples of how long this takes, see
[Query performance](guarantees.md#cost).

Other limits on macOS:

- **Open directories.** On APFS, watchgoose keeps directories open up to `max-open-directories` in
  your [settings](settings.md#user). On HFS+, or past that limit on APFS, watchgoose misses the
  deletion of a file that has ever had several hard links until the next [background
  check](guarantees.md#uncovered). Until then, watchgoose still treats the file as present. For
  example, a build that depends on the deleted file can succeed, although it should fail.

  The default is the smallest of a quarter of the daemon's open-file limit, an eighth of
  `kern.maxfiles`, and 8,192. Under launchd, the daemon can open 10,240 files, giving a default of
  2,560.

  To check for directories past the limit, run `watchgoose watchman debug-root-status /path/to/root`
  and inspect `unregistered`. If you use Buck2 on a directory tree with more than about 2,500
  directories, raise `max-open-directories` in `config.toml` (for example,
  `max-open-directories = 8000`).

- **Path length.** Watchgoose can't watch a directory whose path is 1,024 bytes or longer.

To watch Desktop, Documents, or network and external volumes from a [service](cli.md#daemon)
installed with `watchgoose install`, allow `watchgoose` in System Settings under Privacy & Security
and restart the daemon.

## illumos { #illumos }

Watchgoose is tested on ZFS and uses event ports, which are limited by `process.max-port-events`.

- **Newly watched paths.** Changes made while watchgoose starts watching a path can take 30 seconds
  or more to show up in queries. If you haven't queried a directory recently, the first response can
  also be out of date.
- **Files with more than eight hard links.** Changes generate no events, so watchgoose looks at
  these files on every query.
- **Non-zero `ftruncate`.** Calling `ftruncate` to a non-zero size generates no event.
- **Chroots.** Without `kstat` or `/etc/mnttab`, watchgoose crawls the directory tree on every query
  and returns a complete list of matching paths.
- **Zones sharing a home directory.** Only one zone can use watchgoose at a time.

## Windows { #windows }

On Windows, watchgoose supports NTFS and ReFS (Dev Drives). FAT32, exFAT, and network file systems
aren't supported. We have tested watchgoose on Windows 11 on ARM64.

- Clients such as jj need the [`watchman.exe`](watchman/index.md#setup) launcher. To create it,
  run `watchgoose install`.
- You can pass paths with a drive letter using `/` or `\`. Responses use `/` with the volume's
  casing.
- The daemon stops when you log out.
- If you run `watchgoose start` from an editor or a build system, the daemon can stop when that
  program exits. To avoid this, run `watchgoose install`.
- Directories above a watched directory can't be renamed.
- Watchgoose doesn't see writes to an open file until it's closed or flushed.
- Directories created by OneDrive or ProjFS can appear unreadable to watchgoose.
- To update `watchgoose.exe`, run `watchgoose stop` first and `watchgoose start` afterwards.

A daemon started as an administrator (including from an administrator's SSH session) uses a separate
named pipe and separate files.

| | Normally | As administrator |
| --- | --- | --- |
| State file and log | `%LOCALAPPDATA%\watchgoose` | `%ProgramData%\watchgoose-<your security ID>` |
| Config file | `%APPDATA%\watchgoose\config.toml` | `%ProgramData%\watchgoose-<your security ID>\watchgoose\config.toml` |

Regular and administrator programs can't share a daemon. Because the installed service runs without
administrator rights, `watchgoose install` and `watchgoose uninstall` fail in an elevated shell, and
`watchgoose start` starts a separate administrator daemon.

??? note "Triggers on Windows"

    --8<-- "docs/watchman-compatibility.md:windows-triggers"

### The change journal { #journal }

Windows can record each change on a volume in a _change journal_, which watchgoose reads in addition
to events. Whether a volume has one by default depends on the volume:

- **The system drive**, usually `C:`, normally has a journal, because Windows features such as
  search indexing create it.
- **Other drives, including Dev Drives,** have no journal when they're new. They get one once a
  program or an administrator creates it.

Watchgoose works without a journal, but it can miss a write to `dir\file` while another program
renames `dir`. On ReFS, it can also keep showing a deleted file until the next [background
check](guarantees.md#uncovered).

To find out whether watchgoose is using a journal, run `watchgoose root-status`. If the volume has
no journal, the command prints a warning. Watchgoose never creates a journal itself. To create a 32
MiB journal on `D:`, run this command as an administrator:

```powershell
fsutil usn createjournal m=33554432 a=8388608 D:
```

Watchgoose takes at least 30 seconds to notice a new journal.

The journal has a fixed size. During heavy file activity, Windows can discard old records before
watchgoose reads them. To check for this, run `watchgoose watchman debug-watcher-info C:\src\repo`
and look at `dropped_records`. If the number keeps growing, create a larger journal.

## Containers and sandboxes { #containers }

A container sharing your home directory, such as distrobox or toolbox, uses its own state directory
under `containers/<name>`. To start its daemon, run `watchgoose start` inside the container.

Inside Docker, Podman, or distrobox, `watchgoose install` fails and `watchgoose start` ignores any
host service. To create `watchman` without installing a service, run
`watchgoose install --no-service`.

In containers:

- The host and container daemons both see all changes, but they have separate watches and triggers.
- If you switch jj between the host and a container, the first query returns a complete list of
  matching paths, and later queries are fast again.
- Recreating a container with Docker or a plain `podman run` gives it a new ID, so watchgoose starts
  without existing watches.
- Watchgoose doesn't delete state directories for removed containers.

Sandboxes and shared home directories:

- In a sandbox whose `/` differs from the daemon's `/`, the `watchgoose` command-line tool and the
  Rust library's `Gander::connect_watchgoose` refuse to connect, so jj scans all files itself. To
  connect anyway from the tool, pass `--socket` or `--unix-listener-path`.
- If you run `watchgoose start` inside a sandbox, commands outside the sandbox fail until you stop
  the daemon with `watchgoose stop` and run `watchgoose start` outside.
- If several machines share a home directory over a network, set `XDG_STATE_HOME` to a local
  directory on each machine. Otherwise, only the first machine can run watchgoose, and
  `watchgoose start` fails after 20 seconds on the others.

## File systems that need full crawls { #full-crawls }

Some file systems don't report every change, such as network file systems, FUSE, and `vfat` and
`exfat` on Linux. Because watchgoose would have to read the whole directory tree on every query, it
refuses to watch a directory on one of these file systems by default. It also refuses a directory if
one of these file systems is mounted below it, and ends an existing watch if one is mounted later.

On macOS, watchgoose needs to create temporary files on the watched directory's volume, so it also
refuses read-only volumes, a directory that is a whole volume, and directories on another volume
below the watched directory.

If the mounted directory doesn't matter to your tools, add it to
[`ignore_dirs`](settings.md#project). Otherwise, set `full-crawls` in your
[settings](settings.md#user) and restart watchgoose:

- To allow these file systems if they are mounted below a watched directory, use `"allow-nested"`.
- To also allow watching a directory on one of these file systems, use `"allow"`.

On Windows, `full-crawls` has no effect because FAT32, exFAT, and network file systems aren't
supported there.

### Network file systems { #network }

If you allow a network file system:

- Queries are as slow as scanning the directory yourself, and subscriptions receive changes late.
- If the server doesn't respond, commands for that directory wait. Other watched directories keep
  working.
- If another machine changes a file, watchgoose sees the change once your machine's cache is up to
  date. This can take several seconds.
- If the server's system clock is ahead of yours, watchgoose can report the same files repeatedly.

Keep `XDG_STATE_HOME` on a local disk.
