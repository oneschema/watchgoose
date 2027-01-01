---
description: "Differences from Watchman on hard links and the Windows change journal, and when to use Git's built-in monitor, watchexec, or notify"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Comparison with other tools

Watchgoose is a file system watcher with a daemon that implements Watchman's
protocol and a Rust library ([`gander`](rust.md)). The main author of watchgoose
is [Rain](https://sunshowers.io), one of the original contributors to Watchman.
Rain made many improvements to Watchman in the 2013–14 era, developing a deep
understanding of some of the [race
conditions](https://en.wikipedia.org/wiki/Time-of-check_to_time-of-use) and bugs
inherent to file system watching. Rain is now attempting to build a new file
monitor with all the wisdom gained from Watchman, combined with the ability
(granted by coding agents) to fully investigate every observed divergence and
platform bug, and invest [extensively](guarantees.md#testing) in advanced forms
of verification.

Watchgoose's queries also check files whose changes the operating system is known to not report
reliably, such as files with several hard links. Watchgoose has no release yet and is built from
source with Cargo ([Getting started](start.md)).

- To run a Watchman-compatible daemon that also checks hard links, reads the Windows change
  journal, or runs on illumos, use watchgoose.
- To find out from a Rust program what changed, including since its last run, use
  [`gander`](rust.md) (see the [`notify`](#notify) section).
- To get a daemon that starts automatically, prebuilt packages, and a tool with a long history of
  use, use [Watchman](#watchman).
- To work with Mercurial, Meta's _EdenFS_ virtual file system, or _saved states_ to look up build
  results stored for earlier commits, use [Watchman](#watchman).
- To speed up `git status` and similar Git commands, use [Git's built-in monitor](#git-fsmonitor).
- To run or restart a command when files change, use [`watchexec`](#watchexec).
- To find out from a Node.js program what changed, use Watchman's Node.js client, `fb-watchman`,
  with watchgoose or Watchman (see the [Node.js](#nodejs) section).

## Watchman { #watchman }

Watchgoose would not exist without Watchman. Its core logic is very similar to
Watchman's, and it faithfully reimplements Watchman's protocol (and passes its
test suite). Watchgoose benefits from all the real-world use the Watchman
protocol has seen across Meta and the industry over many years, and its author
expresses deep gratitude to everyone who has worked on or built with Watchman.

Both watchgoose and Watchman implement the Watchman protocol (JSON and both BSER versions). Both
keep track of a directory tree to respond to queries about which files match a filter and what
changed since an earlier point in a watch's history, called a _clock_
([Guarantees](guarantees.md)). Both can also run a command when matching files change, using
_triggers_. After a daemon restart, both daemons restore watches and triggers, and the next
response to each client is a complete file list.

You can try watchgoose next to Watchman on the same machine, because watchgoose uses its own socket
and only replaces `watchman` on `PATH` if you ask for it. See [Switching from
Watchman](watchman/index.md) for migration steps, [tested clients](watchman/index.md#clients), and
[currently unsupported features](watchman/index.md#unsupported). For watchgoose's own performance
numbers, see [Query performance](guarantees.md#cost).

Watchman was published in 2013 under the MIT license and is used at Meta. Watchgoose is licensed
under MPL 2.0. Statements about Watchman on this page refer to its source code as of December 2026.

| Topic | watchgoose | Watchman |
| --- | --- | --- |
| Installation | Build from source with Cargo ([Getting started](start.md)) | Prebuilt binaries; Homebrew, MacPorts, Chocolatey, and others |
| Platforms | Linux, macOS, Windows, illumos ([Platforms](platforms.md)) | Linux, macOS, Windows (illumos and BSDs unmaintained) |
| `jj` and Buck2 | [`jj`](jj.md) on all four; [Buck2](watchman/compatibility-notes.md#buck2) on Linux, macOS, Windows | Both supported |
| Daemon startup | Manual or `watchgoose install` ([Daemon](cli.md#daemon)); clients never start it | CLI starts the daemon automatically when needed |
| In-process API | Rust library [`gander`](rust.md), in-process or connected to the daemon | Service only, accessed through client libraries |
| Windows events | [Change journal](#windows-change-journal) and directory events | Directory events only |
| Hard links | [Checked on each query](#hard-links) | No extra check |
| Network drives | [Refused by default](platforms.md#full-crawls); reads everything per query if allowed | [Watched by default, though not recommended](https://facebook.github.io/watchman/docs/install) |
| Lost events | [Sends complete list](#lost-events) (`is_fresh_instance`) | Sends only differences |
| Files differing from a commit (`scm`) | Git and `jj` ([`scm` queries](watchman/queries.md#scm)) | Git and Mercurial |
| Saved states and EdenFS | [Unsupported](watchman/index.md#unsupported) | Supported |

### Correctness { #correctness }

- Watchgoose has a [written contract](guarantees.md#queries) for what a query's response contains.
  For example, a response takes into account every change that finished before the query started.
- In cases where the operating system is known to not report changes reliably, watchgoose checks the
  files again. Cases that this can't cover are listed under [known limits](guarantees.md#limits).
  If watchgoose can't bring its view up to date, the query fails or its response includes a
  warning.
- Watchgoose is tested against simulated versions of each operating system's event interface,
  including lost and late events, and against real file systems ([Testing](guarantees.md#testing)).

Some of the subsections below show where this leads to different responses than Watchman's:
[hard links](#hard-links), [lost events](#lost-events), [files no longer matching a
filter](#filtered-out-files), and the [Windows change journal](#windows-change-journal).

### Hard links { #hard-links }

On Linux, macOS, and Windows, a write through one hard link to a file may be reported only for that
path. Before responding to a query, watchgoose checks the files it knows to have several hard links
([uncovered changes](guarantees.md#uncovered)). It can still miss a write through a link it hasn't
seen ([known limits](guarantees.md#limits)). Watchman has no such check, so it finds the write only
if an event or a crawl reaches the file.

This extra check makes watchgoose queries slower in directory trees with many hard-linked files,
such as those created by `pnpm`.

### Lost events { #lost-events }

During heavy file activity, the operating system can drop events. Both daemons read the whole
directory tree again, but they send different responses to clients.

Suppose a program creates `a.txt` while events are being dropped, so the daemon misses the event. A
client then reads `a.txt` from disk, and another program deletes `a.txt` before the daemon reads the
directory tree again. Because the daemon never saw `a.txt`, it can't report the deletion:

- Watchgoose responds with a complete file list (`is_fresh_instance`). The client replaces its view
  and sees that `a.txt` isn't in it.
- Watchman responds with only the differences it found. Because `a.txt` isn't in those
  differences, the client can keep `a.txt` in its list. The advantage of Watchman's response is
  that the client has less data to process.

### Files no longer matching a filter { #filtered-out-files }

Suppose a query asks for files larger than 1 MB, and a matching file shrinks below that size.
Watchgoose reports the file with `exists: false`, meaning it is no longer in the requested list, so
a client can keep its filtered list up to date. Watchman leaves the file out of the response.
Watchman's clients already handle `exists: false`, because they get it for deleted files. See
[removed files](watchman/queries.md#removed) for exceptions.

### Cookie files { #cookie-files }

To confirm that it has received all earlier events, Watchman creates a temporary _cookie file_
inside the watched directory tree. It puts this file inside `.git`, `.hg`, `.svn`, or `.jj` if
present, and otherwise in the root directory.

Watchgoose uses a cookie file only on macOS, in a private temporary directory, so it doesn't write
into the watched directory tree. On Linux, Windows, and illumos, watchgoose reads the events the
operating system has already queued before responding, so it needs no cookie file.

### Windows change journal { #windows-change-journal }

On Windows, if a program renames a directory while another writes a file inside it, directory
events can report the write under the directory's old name, or fail to report some changes at all.
On NTFS and ReFS (Dev Drive) volumes that have a change journal, watchgoose reads the journal
alongside directory events to find these changes ([change journal](platforms.md#journal)). Watchman
uses directory events only.

### Interrupted triggers { #interrupted-triggers }

Both daemons stop a running trigger command and restart it if more matching files change.
Watchgoose passes the files from the interrupted run again alongside the new ones, while Watchman
passes only the new files.

## Git's built-in monitor { #git-fsmonitor }

To speed up `git status` and similar commands, use Git's built-in monitor,
[`git fsmonitor--daemon`](https://git-scm.com/docs/git-fsmonitor--daemon), enabled with
`core.fsmonitor=true`. It ships with Git on macOS and Windows, and on Linux since Git 2.55. Git
starts one daemon for each working tree. It serves Git's own commands only. Like watchgoose, it
refuses network drives by default.

Don't configure Git's sample Watchman hook with watchgoose. With that hook, `git status` can miss
changes, such as directories deleted while watchgoose wasn't running ([Git compatibility
notes](watchman/compatibility-notes.md#git)). Watchgoose and Git's monitor can run in the same
repository, for example running watchgoose for `jj` alongside Git's monitor.

## watchexec { #watchexec }

[`watchexec`](https://github.com/watchexec/watchexec) runs or restarts a command when files change
on Linux, macOS, and Windows. It doesn't serve queries about what changed since an earlier run.
Watchgoose's triggers also run commands when files change, and they require the running daemon. The
daemon remembers them when it restarts ([Watchman commands](watchman/commands.md)).

## notify { #notify }

[`notify`](https://docs.rs/notify) is a Rust library that calls your program for each event from the
operating system. It doesn't keep track of the directory tree, so a program that needs to know which
files exist or what changed since an earlier point has to track that itself. Its documentation notes
that network file systems may send no events, and that `notify`'s separate polling watcher
(`PollWatcher`) can miss changes reverted between two scans.

Watchgoose's Rust library [`gander`](rust.md) keeps track of the directory tree and returns query
results from it, in-process or connected to the daemon, with the same API. `gander` mainly uses
operating system events and [refuses network file systems by default](platforms.md#full-crawls). It
also checks [paths where the operating system doesn't report every change](guarantees.md#uncovered),
such as files with several hard links, before each query in its default mode. While a directory is
in use, it checks those paths periodically in the background. See [known
limits](guarantees.md#limits) for `gander`'s own limits.

To find out what changed since a previous build across runs of your program:

- Connected to the daemon, a program can save its clock as text and query what changed since that
  clock on its next run, as long as the daemon kept running. If the daemon restarted, the next
  result is a complete file list.
- In-process, `gander` doesn't save anything after the program exits, so the next run starts with
  a complete file list.

## Node.js { #nodejs }

Node.js programs can connect to watchgoose through Watchman's Node.js client library,
`fb-watchman`.

[`@parcel/watcher`](https://github.com/parcel-bundler/watcher) is a Node.js library that sends file
change events and can list the changes since a snapshot saved to a file, including across runs of
the program. Its documentation notes that on Linux and Windows, listing changes since a snapshot
reads the whole directory tree unless Watchman is installed.
