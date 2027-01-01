<!-- SPDX-License-Identifier: MPL-2.0 -->

# Platform defects

This document lists behaviors in kernels and system libraries that make watching files harder,
along with how watchgoose handles them. Some are bugs, and others are how the system is designed.
The [design document](design.md) explains the larger solutions.

Each entry starts with a short name that matches a document in the platform investigations, a
separate repository. That document records which versions showed the behavior, the relevant
numbers, whether we measured it or only read about it, and how to reproduce it.

In this document, when the operating system reports every change to a path (apart from the
[known limits](design.md#known-limits)), that path is _covered_. Otherwise it is _uncovered_.
Watchgoose looks at every uncovered path during a _background check_ (a _check_). A normal query
also looks at paths that are uncovered by the system's design, such as mount points and files with
several hard links, so only paths uncovered because of a defect wait for a check. When watchgoose
reads the whole tree from disk, that is a _crawl_.

## Linux

- `btrfs-frozen-listing`: On btrfs, a directory listing omits files created after the directory was
  opened. Watchgoose opens the directory with `O_PATH`, adds the inotify watch, and only then opens
  it for reading.
- `fat-event-names`: On vfat and exfat, an event can carry a name that doesn't appear in any
  directory listing, such as a short name. Every path on these two file systems is uncovered.
- `inotify-delete-self`: The event for deleting a directory doesn't arrive while anything has the
  directory, or a file deleted from it, open. Watchgoose looks up the root's path on every sync.
- `inotify-mount-over`: Mounting a file system over a watched directory generates no event.
  Watchgoose polls `/proc/self/mountinfo`.
- `inotify-mount-point-changes`: Some changes at a mount point generate no event, such as writing
  to a bind-mounted file. Mount points are uncovered.
- `inotify-not-recursive`: Each directory needs its own inotify watch, and files can appear in a
  new directory before watchgoose adds one. Watchgoose adds the inotify watch before listing the
  directory.
- `mount-lookalike`: After an unmount and a mount, a file can have the same device, inode number,
  size, and timestamps as before, yet have different contents. When a path is on a different mount
  than before, watchgoose treats everything there as changed.
- `mountinfo-moved-mount`: The mount table doesn't signal when a mount point moves. If `statx`
  reports that a path is on a mount not listed in the table, watchgoose rereads the mount table.
- `tmpfile-link`: After `linkat` gives an `O_TMPFILE` file a name, writes through the original
  file descriptor aren't reported for that name. This is a known limit.

## macOS

- `fsevents-backlog`: If files change very often, `fseventsd` drops events or delivers them minutes
  late. Watchgoose crawls the tree if events were dropped or if its cookie file's event doesn't
  arrive in time.
- `fsevents-closes-stdin`: `FSEventStreamCreate` can close file descriptor 0 if a path is too long
  or if too few descriptors are free. Watchgoose checks both conditions before making the call.
- `fsevents-flush`: `FSEventStreamFlushSync` returns before earlier changes have been reported.
  Instead, watchgoose creates a cookie file and waits for its event.
- `fsevents-last-link`: If a file has had a second hard link, removing its last link often
  generates no event, so watchgoose also registers directories with a kqueue.
- `fsevents-late-close`: An FSEvents stream's files can stay open briefly after the stream is
  released, so `unwatch` can return before they are closed.
- `fsevents-old-changes`: A new FSEvents stream also reports changes from before it was created.
  Watchgoose then looks at the file again and reports it again.
- `fsevents-open-file`: Writes to a file aren't reported until the file is closed. This is a known
  limit, and a query with `SyncMode::Crawl` finds them.
- `fsevents-order`: The event for a later change, including the cookie file's event, can arrive
  before the event for an earlier change. This is a known limit for file contents, while kqueue
  handles name changes.
- `fsevents-spelling`: On a case-insensitive volume, a rename or removal is reported with the
  spelling the program used. Watchgoose looks at every listed name that differs only in case or
  Unicode normalization.
- `fsevents-sticky-flags`: Flags from earlier events for the same path stay set on later events.
  Event flags only decide how much watchgoose looks at again, and never what it reports.
- `hfs-failed-rename`: On HFS+, a failed rename can remove a name without posting a note to a
  kqueue. Watchgoose only registers directories on APFS.
- `killpg-misses-fork`: Stopping a trigger's command sends `SIGTERM` to its process group, then
  `SIGKILL` once the command exits or after five seconds. A process that ignores `SIGTERM` and is
  being created when `SIGKILL` is sent can keep running. This is a known limit.
- `kqueue-close-discards`: Closing a registered directory discards its pending notes. Watchgoose
  looks at the directory again after closing the descriptor.
- `kqueue-mount-no-note`: Mounting a file system on a directory posts no kqueue note to that
  directory, and only its parent directory gets a note. Watchgoose only registers a directory if its
  parent directory is registered, and stats all registered directories after any mount or unmount.

## illumos

- `event-port-create-mtime`: Creating a new file generates no event if the directory's mtime
  doesn't advance. A directory stays uncovered while its mtime isn't at least two seconds in the
  past, and watchgoose crawls the tree if the system clock is set back.
- `event-port-ftruncate`: Calling `ftruncate` with a non-zero size generates no event. This is a
  known limit.
- `event-port-full`: Without a free slot or available memory, events for deletions, renames, and
  mounts are dropped. Watchgoose keeps some slots free, monitors the kernel's counter of failed
  allocations, and looks at the mount table's timestamp.
- `event-port-in-progress`: A change already in progress when a file is first watched can finish
  without generating an event. Watchgoose keeps a path uncovered for 30 seconds after each
  association.
- `event-port-per-file`: Each file needs its own association by path, and a directory's event
  doesn't name what changed. Watchgoose looks at every child and passes paths through an open
  directory in `/proc/self/fd`.
- `port-associate-silent-failure`: `port_associate` can return `0` without watching anything.
  Watchgoose counts its associations and verifies each one before relying on it.
- `port-dissociate-race`: `port_dissociate` can succeed and swallow an event. Deleting a file also
  generates an event for its directory, and after a mount watchgoose verifies every association
  again.
- `port-get-zero-timeout`: Calling `port_get` with a timeout of zero returns success without an
  event. Watchgoose uses `port_getn`, which also returns the number of events.
- `zfs-early-delete`: ZFS generates a deletion event before the file is gone. When a directory
  changes, watchgoose looks at every child, not only new names.
- `zfs-rollback-silent`: `zfs rollback` generates no events, but it updates the mount table's
  timestamp. Watchgoose then stats every path once.

## Windows

- `fat-no-file-ids`: FAT32 and exFAT refuse the queries watchgoose uses for a file's metadata and
  file ID. Calling `watch` on them fails with an error that names the file system.
- `iocp-hidden-packet`: An I/O completion port can hide a queued packet if it limits the number of
  running threads. Watchgoose creates its port with no thread limit.
- `named-pipe-disconnect`: `DisconnectNamedPipe` discards data the client hasn't read yet. Instead,
  the daemon closes the handle after its last write finishes.
- `ntfs-replaced-name`: When a rename replaces a file or an empty directory, NTFS sometimes
  generates no event saying the replaced name is gone. This happens in about 1 of 3,500 renames by
  a single thread on an idle volume, whether the two names are spelled the same or not. The rename's
  own two events were never missing in 300,000 renames. Those events make watchgoose list the
  directory, where the new name has a different file ID. If the view didn't have the replaced name
  and the new name is spelled differently, the old spelling isn't reported, which is a known limit.
- `ntfs-short-names`: If a program used a file's short name, the event carries that name. Watchgoose
  stats that name and finds the file's real names by looking up its file ID in the directory
  listing.
- `ntfs-tunneling`: Creating a file through a removed file's short name gives it the old long name
  back, and no event reports that long name. Every event about a name makes watchgoose list the
  directory.
- `rdcw-event-object`: A `ReadDirectoryChangesW` request with an event object completes some time
  after the call that made the change returns. Watchgoose doesn't use an event object, so the thread
  making the change queues the event itself.
- `rdcw-extended-refused`: ReFS refuses the form of `ReadDirectoryChangesW` that returns metadata.
  Watchgoose uses the plain form and stats each path.
- `rdcw-first-request`: Changes aren't recorded before the first `ReadDirectoryChangesW` request on
  a handle. Watchgoose starts a request before crawling the tree.
- `rdcw-overflow`: An overflow drops every event, and a canceled request can lose some without any
  indication. Watchgoose crawls the tree after an overflow and never cancels a request on a handle
  it keeps.
- `rdcw-own-directory`: A handle reports nothing about its own directory and follows the directory
  when it moves. Each sync verifies that the root's path still leads to that open directory.
- `rdcw-rename-held-back`: The event for a rename's old name waits for the next event, which
  sometimes never arrives on ReFS. This is a known limit.
- `refs-late-directory-times`: On ReFS, closing the last handle of a deleted file changes a
  directory's timestamps without generating an event. This is a known limit, and a check finds it.
- `refs-rename-over`: ReFS reports renaming over an existing file as a removal and a write.
  Watchgoose looks at the file again, and its file ID shows that it is a different file.
- `refs-silent-delete`: ReFS generates no event for a deletion while another handle is open.
  Watchgoose reads the volume's change journal, and checks list every directory.
- `windows-change-time-only`: A change that only updates a file's change time can generate no
  event. This is a known limit.
- `windows-empty-volume`: Listing the empty root of a volume fails with "file not found". Watchgoose
  treats that error as an empty listing.
- `windows-event-differences`: NTFS and ReFS generate different events for the same change.
  Watchgoose never relies on an event that only one of them generates.
- `windows-failed-rename`: A failed rename can still change its target. On ReFS, a symlink can turn
  into an empty file without generating an event, which is a known limit.
- `windows-first-look-event`: Looking at a changed directory for the first time generates an event
  for it. That event only makes watchgoose list the directory, which generates no further event.
- `windows-open-file`: Writes to a file aren't reported until the file is closed or flushed. This
  is a known limit.
- `windows-open-handles`: Any open handle prevents the directories above it from being renamed.
  Watchgoose opens each file briefly, and only for its attributes. It does keep the root directory
  open while the root is watched, so no directory above the root can be renamed. This is a known
  limit.
- `windows-overtaken-change`: If a directory is renamed while something inside it changes, the
  event can report the old path or not arrive at all. Watchgoose reads the volume's change journal,
  whose records carry file IDs and no paths.
- `windows-read-after-event`: Reading a file immediately after its event can cause the program that
  wrote it to fail. The library never reads file contents. The daemon does when a query asks for a
  hash, and it doesn't wait before reading yet.
- `windows-reparse-lookup`: A lookup that doesn't follow links traverses some reparse points and
  not others. Watchgoose reports a directory with an unknown reparse point as unreadable and doesn't
  list it.
- `windows-stale-listing`: A directory listing can contain stale sizes and timestamps. Watchgoose
  takes names and file IDs from the listing, and everything else from a stat.
- `windows-stream-events`: An event for a stream, such as `f.txt:Zone.Identifier`, carries the
  file's name, so it counts as a change to the file. On NTFS, removing a stream generates no event,
  and watchgoose finds it through the change journal.

## Multiple platforms

- `hard-link-outside`: Writing through a hard link outside the root often isn't reported. Files
  with several hard links are uncovered. A hard link that watchgoose never saw is a known limit.
- `listing-skips-names`: A directory listing must never omit a name that exists the whole time,
  because watchgoose treats a missing name as deleted. We looked for this on four file systems and
  never saw it.
- `mmap-writes`: Writes through a shared memory mapping generate no event. On Linux, watchgoose
  looks at the file again when it is closed. On other operating systems, this is a known limit.
