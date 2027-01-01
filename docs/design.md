<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watchgoose design

Watchgoose is a file system watcher modeled after [Watchman](https://facebook.github.io/watchman/).
You point it at a directory, called the _root_, and it tells you what changed since the last time
you asked. Gander is watchgoose's Rust library. It can watch files in your process or connect to the
watchgoose daemon. The library comes first, and the daemon is a layer over it that speaks Watchman's
protocol.

This document specifies what gander promises, how it keeps those promises on Linux, macOS, and
illumos, and how those promises are tested. The ["Windows"](#windows) section explains how gander
keeps those promises on Windows, and ["Known limits"](#known-limits) lists its limits.

## In-process library

When you use `Gander::new`, all state lives inside your process, so gander needs no daemon, no
socket, and no saved state. Gander writes nothing to disk except on macOS, where it creates empty
files in a private temporary directory and waits for their events to find out how far event
delivery has progressed. These are called _cookie_ files (see "macOS" below).

Callers watch a root, and then query it, wait for changes, or subscribe to them. Results are owned
values that callers can keep, and callers can also inspect the library's own in-memory view of the
directory tree without copying it, which is what the daemon does. A handle to a root is tied to one
watch: once that watch ends, queries through that handle fail even if the same path is watched
again.

The daemon is designed to work with existing Watchman clients without changes, and we test it with
jj. It implements the same commands, the same JSON and BSER socket protocols, and the same query
expressions. Because the daemon runs the library in its own process, all of the promises in this
document hold for it too. Whenever Watchman's behavior would break one of those promises, the
daemon keeps the promise instead. See [Watchman compatibility](watchman-compatibility.md) for the
list of differences.

## Daemon clients

`Gander::connect_watchgoose` returns the same type as `Gander::new`, except that `watch` watches the
directory tree in the daemon rather than in your process. If an editor, a build tool, and jj all use
the same repository, the daemon reads and watches it only once. The daemon responds by calling the
same library methods that a program would call in-process and sending their complete results, so
everything this document promises about a query holds here too. When this document says "the query
starts", it means the moment the program calls `query`, because the daemon syncs only after it
receives the request.

**A program always knows whose response it has:**

- Each request includes the watch ID and a random ID for the daemon, called its _instance_. If the
  daemon exits or a different daemon is running, every call on an old handle fails with
  `DaemonGone`. The library never reconnects on its own, and it never falls back to watching the
  tree in-process.
- If the program reconnects after that, any clock from before belongs to another watch, so the
  first query with it returns a fresh result.
- A truncated response is also an error, and a program never receives a partial response.
- `connect_watchgoose` refuses a daemon that belongs to another user, shares no
  [protocol](protocol-versions.md) version with the library, comes from another development build
  whose messages differ, or has a different `/` directory.
- `watch` checks that the program and the daemon see the same files, because a sandbox can share
  `/` with the daemon while having its own `/tmp` or a different mount inside the watched
  directory. The program sends all mount points below the directory, and the daemon adds any mount
  points it sees itself and responds with the file ID it finds at the directory and at each mount
  point. If the directory is gone by then, `watch` fails with `CantWatch`, matching the in-process
  error. If any of those paths is a different file for the program, `watch` fails with
  `DaemonSeesSomethingElse`. Paths that the watch leaves out don't matter, and neither do mounts
  that expose the same file, such as a directory a sandbox mounted onto itself to make it
  read-only. See "Known limits" for cases this check doesn't detect.

**Every request uses its own connection.** If a program drops the future for a query or a wait, its
connection closes and the daemon stops working on that request. Any sync that has already started
keeps running, matching in-process behavior. The daemon never sends anything the program didn't
request, and a subscription runs as a loop of waits and queries in the program, so it can't fall
behind.

A subscription's request is an exception, both with the daemon and in-process. That request runs in
a task owned by the subscription, so it keeps running if the program drops the future from `next`,
and a later call to `next` receives its result. Otherwise, a program that repeatedly drops the
`next` future would start a new request each time and never receive a result. If that request
failed more than ten seconds before the later call, `next` starts it once more instead, because the
cause of the failure may be gone. If that restarted request also fails, a later call returns its
error even if more than ten seconds have passed, so a program that rarely calls `next` still
receives a lasting error. Dropping the subscription ends the request. Until then, gander treats the
subscription like any waiting caller and runs background checks on uncovered paths (see
"Vocabulary").

**A watch stays alive while a program holds a handle.** The connection that requested the watch
stays open as a _lease_. The lease ends when the program drops `Gander` and all handles created
from it, or if the program is killed. After the lease ends, the watch behaves like any other watch
in the daemon: it stays alive until it has been idle for too long, so the next program doesn't have
to wait for the tree to be read.

If a watch ends while a program still holds a handle to it, the daemon sends the reason over the
lease and closes the lease. Every call on the handle then fails with `WatchEnded` carrying that
reason. This applies even if a call was already running, including when its response was already on
the way, and regardless of whether the call or the daemon found the problem. If the daemon itself
exits, the lease closes without a reason, and calls on the handle fail with `DaemonGone`.

**The program watches single files and directory entries itself, even after `connect_watchgoose`:**

- `watch_file` and `watch_entries` never contact the daemon. Those watches aren't shared and end
  with their handles, so the daemon would have nothing to add, and the daemon could also see a
  different file at the path than the program sees (for example, inside a sandbox). As a result,
  everything this document says about these watches without a daemon applies here too, including
  their errors and clocks.
- These watches and the daemon don't depend on each other. If the daemon exits or is replaced,
  existing file and entry watches keep running and the program can start new ones. If those watches
  crash, watches in the daemon keep running.
- They run on the runtime where `connect_watchgoose` was called, and end when that runtime shuts
  down.
- The part of the library that handles them starts only when the program first requests one of
  these watches. A program that only watches directory trees has no inotify instance.
- The daemon's settings don't apply to these watches, and `roots`, `watchgoose list`, and
  `daemon-status` don't list them.

For `watch`, there are only a few differences between watching in the daemon and watching
in-process:

- **The daemon ends a watch if its root is gone or can't be read,** because Watchman clients rely
  on that behavior. Once the directory is back, the program has to watch it again. In-process,
  calls fail with `RootUnavailable` and the watch keeps running.
- **The daemon's settings apply.** For example, it leaves out the user's `ignore-dirs`, refuses
  `/`, and refuses directories excluded by `only-watch-directories-with`. `full-crawls` decides
  which directories that need full crawls are allowed (see
  ["Watches that need full crawls"](#watches-that-need-full-crawls)).
  `WatchedRoot::ignore_rules` reports what is left out.
- **A few methods require an in-process watch,** such as those that return a snapshot of the view.
  Those methods exist only on `LocalGander` and `LocalRoot`.

## Starting the daemon

Only `watchgoose start` and `watchman --foreground` start a daemon, and a service manager runs
`watchgoose start --foreground`. Unlike Watchman, gander never starts its daemon automatically: no
client, other command, or library call starts one. A daemon runs for days and triggers inherit its
environment, so starting it from whichever program needs it first would capture temporary variables
such as `GIT_DIR` from a Git hook or a nix shell's `PATH`.

Without a running daemon, every command that needs one tells you to run `watchgoose start` (with the
same `--socket` and `--config-file`, if given). Those `watchgoose` commands print that message on
stderr and exit with code 3. The Watchman commands `watchman ...` and `watchgoose watchman ...`
write one response on stdout in the requested encoding with `version` and `error`, omitting
`sockname`, and exit with code 1. In the library, `Gander::connect_watchgoose` fails with
`ConnectError::NotRunning`.

When `watchgoose start` starts a background daemon, it passes on only a fixed list of user, locale,
proxy, and Git or jj configuration variables (see [Watchman
compatibility](watchman-compatibility.md#the-watchgoose-command-line)). A foreground daemon keeps
its whole environment, so a service manager controls what it sees. Either way, trigger commands
never receive Git's repository variables such as `GIT_DIR` or `GIT_INDEX_FILE`.

When the daemon stops at a caller's request, through `watchgoose stop` or `shutdown-server`, it
exits with code 0, so a service manager leaves it stopped. If the daemon crashes, it exits with a
non-zero exit code, and if it loses its socket or lock file, it exits with code 1, so a service
manager configured to restart on failure starts it again.

## Vocabulary

- The _view_ is gander's in-memory picture of the root: a map from relative paths to their states.
  Paths are byte strings, since Unix file names don't have to be UTF-8.
- A _tick_ is a number that increases with every sync, including failed syncs. Gander records each
  change under the tick of the sync that found it.
- A _clock_ identifies a tick in one specific watch, and gander recognizes when a clock comes from
  another watch. A watch in the daemon can outlive the programs that use it, so programs can save
  its clocks.
- A _transient path_ came and went between two syncs: something existed there for a while, and
  gander either missed it or saw it only for a moment while looking.
- A _hint_ records that a path might have changed, without saying what the path's state is.
- A _barrier_ is the step of a sync that makes sure events for earlier changes have arrived.
- A _sync_ brings the view up to date. Most queries start with a sync, and gander also runs syncs
  in the background.
- A path is _covered_ if the operating system reports every change to it, aside from the cases
  under "Known limits". All other paths are _uncovered_.
- A _background check_ (or _check_) is a sync that looks at every uncovered path. Gander runs a
  check when it is due. A query can't request one, though queries waiting for a sync at that moment
  share the check. A normal query looks at most uncovered paths itself (see "Uncovered paths and
  checks").
- A watch can leave paths out of results (see "Watch scope and ignore rules"):
  - A _hidden_ path is left out of results. Paths with `Visibility::HiddenWithContents`, which is
    what `ignore_dirs` assigns, and everything below an unopened directory are neither watched nor
    in the view, and results don't report them as unreadable either. Only paths with
    `Visibility::Hidden` are watched and kept in the view, and only a program's own ignore function
    can return that visibility. If such a hidden directory can't be read, results still report that,
    because non-hidden paths below it may be missing.
  - An _unopened directory_ has all of its contents hidden. Gander records that the directory
    exists, but never lists or watches it. By default, gander does this for `.jj` and for the
    directories in `.git`, such as `.git/objects`, which can have more files than the rest of the
    tree.
- `fs_t(p)` is the real state of path `p` at time `t`. It is either absent, or present with a kind,
  inode number, size, mode, owner, group, link count, mtime, and ctime. Access times are left out.

## Watch scope and ignore rules

**The project decides what a watch leaves out, not the program that watches it.** The library and
the daemon share the same default, so programs watching the same repository can share one watch.
The rules are data (`IgnoreRules`), and all of their paths are relative to the root:

| Rule | Ignored paths |
| --- | --- |
| `ignore_dirs` in the project's `.watchmanconfig` | Those directories and everything inside them. |
| `ignore_vcs` in the same file (by default `.git`, `.svn`, `.hg`, and `.jj`) | Everything deeper than the immediate entries inside each directory, so `.git/index.lock` and `.git/objects` are reported while `.git/objects/ab` isn't. For a `.jj` directory, everything inside it is left out, because it has no lock file that anyone needs to see. |

Some notes:

- **The root exposes which rules apply** through `WatchedRoot::ignore_rules`, and through
  `root-status` in the daemon, so nothing is left out silently.
- **A program that wants fewer paths filters its results.** A program that wants to see inside
  `.git` watches `.git` as its own root. Because the rules start at the root, none of the default
  rules apply to it.
- **An in-process program can also choose its own ignore behavior.** It can pass its own rules,
  supply a function, or ask to include everything. The daemon uses this to add the directories that
  the user ignores everywhere.
- **The root itself is in the view and in library results,** with an empty path. The daemon leaves
  it out of its responses to Watchman clients, because Watchman never reports the root.
- **`.watchmanconfig` is read once, when a watch starts,** matching Watchman. Starting the watch
  fails if the file can't be read, isn't a regular file, is larger than 1 MiB, isn't a JSON object,
  or has a mistake in `ignore_vcs`. A dangling symlink counts as no file. Like Watchman, gander
  skips any `ignore_dirs` entry that can't be a path inside the root, such as `../a`. Skipping
  invalid entries means gander reports more than intended, never less. The daemon logs skipped
  entries, and a program can check with `ProjectConfig::read`.
- **Each watch has one ignore choice.** If a directory is already watched and a caller on the same
  `Gander` asks for it with a different choice, the call fails. Otherwise, the caller could
  silently miss `.git` or get all of `.git/objects`. A caller that needs a different choice can use
  its own `Gander`.
  - Gander compares the choices themselves, not what they leave out. The project's rules always
    count as the same choice, even if `.watchmanconfig` has changed since the watch started.
  - While the first watch is starting, later callers wait. If it starts, callers with a different
    choice fail. If it fails, callers with the same choice get its error, and callers with a
    different choice try with their own.
  - `WatchOptions::full_crawls` is compared as well, and has to be the same.
  - The daemon has a `Gander` for each root, so that conflict never happens there.
- **Only the root's own directories count.** A repository in `sub` is watched completely, including
  `sub/.git/objects`, unless `ignore_vcs` lists `sub/.git`.
- **Names are compared exactly, even on a case-insensitive volume.** `.GIT` doesn't match `.git`,
  and `ignore_dirs` needs the exact spelling shown in a directory listing. A wrong spelling leaves
  out too little, never too much.
- **A query about an ignored directory fails.** If a filter asks for paths below an unopened
  directory, an empty result would look as if nothing were there, so gander fails with an error
  naming that directory. This only happens for `Filter::Below`, because a glob doesn't name a
  directory. If the directory doesn't exist, gander returns an empty result, which is accurate. For
  Watchman queries, the daemon matches Watchman's behavior and doesn't return an error.
- **A change inside an unopened directory doesn't count as a change to the directory itself.** If a
  sync finds that only the size, link count, mtime, or ctime of an unopened directory such as
  `.git/objects` changed, gander records the new values in the view, doesn't report the directory
  as changed, and lets any wait continue.
  - As a result, a delta and a fresh result can differ in these four fields of an unopened
    directory, and in nothing else, with the fresh result having the newer values.
  - Gander still reports the directory if its ID, mode, owner, or group differs, or if an event
    says that its name was created, deleted, or renamed.
  - On Windows, a change to the directory's permissions (its ACL) may not be reported, because
    Windows generates the same event as when something inside the directory changes, and at most
    the ctime differs.
  - A new directory at the same path can reuse the old directory's inode number. Because of that,
    gander also reports the directory if its parent directory changed in the same sync, unless the
    directory's metadata is identical to before and wasn't recent. On illumos and macOS, where an
    event often doesn't say which name changed, this can still report a change inside the unopened
    directory.
  - If the directory has a different device number from its parent directory, each of the four
    fields counts as usual. That happens when something is mounted there or the directory is a
    btrfs subvolume. The root of a volume always has the same inode number, and a volume can get
    the device number of the one that was there before, so these four fields can be the only sign
    of a different volume.
- **`watch_entries` watches a directory without its subdirectories.** Every subdirectory is
  unopened and no other ignore rules apply, so `.git` is listed like any other name.
  `watch_entries` is always a watch of its own, rather than a full watch of the directory that
  reports less. Because of that, watching a home directory for a settings file never reads the
  whole home directory, no matter what else watches it. On macOS, FSEvents still delivers events
  for everything below the directory, because it can't do otherwise, and gander discards them.
- **`watch_file` has no ignore rules.** A file requested by name is always reported.

## Query guarantees

Suppose a query starts at time `T` and finishes at time `T'`.

- **P1, fresh paths.** If a path `p` doesn't change between `T` and `T'`, and none of its ancestors
  are renamed, replaced, deleted, mounted over, or given different permissions during that time,
  then the view's state for `p` at `T'` is exactly `fs_T(p)`. (Changes to other entries in those
  ancestors don't matter.) In particular, the view includes every change that finished before `T`.
  This promise doesn't apply to paths that the watch leaves out.

  The only exception is paths that are uncovered because of a platform defect (_unsettled_,
  _unregistered_, or _unreported deletes_). For one of these paths, or for any path below an
  uncovered directory of this kind that was replaced, P1 holds after the next background check
  instead. See "Uncovered paths and checks" for which paths fall into this group and how long a
  check can take. This exception doesn't apply when the query uses `Crawl`, and P1 holds for those
  paths too.
- **P2, deltas fold.** If you take a fresh result at clock `c1` and apply the result of a query
  since `c1` that returns clock `c2`, you get the fresh result at `c2`, except for four fields of
  unopened directories (see "Watch scope and ignore rules"). This holds with filters too, including
  filters on a path's state such as file type. The daemon has
  [some exceptions](watchman-compatibility.md#files-that-stop-matching-p2) because Watchman's
  responses have a different format.
- **P3, no lost writes.** Suppose a query returns clock `c1`, and a file is modified after that
  query finishes but before a second query starts. The second query's result since `c1` includes
  that file, even if its size and timestamps look the same as before. For files that are uncovered
  because of a platform defect, this holds for the first query after the next check.

  The same applies to a path that came and went during that interval (a _transient path_). Because a
  caller that inspects the files itself could have seen the path while it existed, the second
  query's result lists the path as removed if an event reported that something happened there. This
  can happen even if no earlier result ever listed the path, or if an earlier result already listed
  it as removed. See "Known limits" for which transient paths generate no event.
- **P4, convergence.** No matter what went wrong during earlier queries, P1 holds for the next one.
  This includes dropped events, failed system calls, and races with a crawl. If the view doesn't
  match the disk for some other reason, a `Crawl` corrects it. Other syncs only look at uncovered
  paths unless given a hint, so they can't correct a covered path. See "Known limits" for the cases
  where the view can disagree with the disk on a covered path, as well as the few cases that even a
  `Crawl` doesn't detect.
- **P5, visible failure.** If gander can't determine the state of a path (for example, because a
  directory isn't readable), every result reports that failure regardless of the filter. If gander
  can't sync, the query fails.
  - Library results also include the count of uncovered paths for each reason. Daemon responses
    include a `warning` that names up to 10 unreadable paths and counts the rest. Among the
    uncovered reasons, the warning only counts paths that the system refused to watch or whose
    changes generate no events. The other uncovered reasons produce no warning, but
    `debug-root-status` reports all of the counts.
  - If a file changes before the daemon has read its contents (for example, to compute a hash), the
    daemon syncs again within the same query, up to five times. If that still doesn't succeed, or
    if a sync fails, the client gets the last response, which is accurate for its clock and
    contains an error in place of the contents. A query that doesn't want to wait gets that
    response immediately.
  - Daemon subscribers don't send queries, so they wouldn't otherwise notice failing syncs.
    Instead, after a minute without a successful sync, the daemon ends their subscriptions and
    reports the reason, while leaving the watch and its triggers in place.
- **P6, merge bases.** The daemon can respond to queries relative to a commit. If you take the tree
  of the commit named in the response and apply the response's files to it, you get the working copy
  at the response's clock, minus any files that the repository ignores and doesn't track. This is
  only exact for a response that names a new merge base, and only if the ignore rules and Git's
  index stay the same while the daemon runs the comparison. Later responses with the same merge base
  normally list the files that changed since then, whether ignored or not, though they can also come
  with a complete list or with suppressed files. See "Merge bases" below for how this works.

These promises apply to queries using the default sync mode, `Normal`, though a caller can choose a
mode that promises less (see "Clocks and queries"). Subscriptions, triggers, and callers that wait
can be notified of a change to an uncovered path late, either after the next check or after a query
finds it. If a change to an uncovered path leaves the file's size and timestamps unchanged, they are
always notified after the next check (see "Recently changed files").

**On illumos, macOS, and ReFS, the first query on a root that hasn't been in use for a while can
return an old state for the paths in P1's exception.** That's because checks only run while a root
is in use (see "Uncovered paths and checks"). The query itself leads to a check, and queries after
that check return the new state.

P3 also requires a step from the caller, because the directory tree can change again between when a
query returns and when the caller opens a reported file. For example, another process can swap a
parent directory for a different one and then swap it back. Without a metadata check, the caller
would read the wrong file, and the next query would report nothing because the reported file itself
never changed. To avoid this, the caller must verify that the file it opened matches the reported
one by comparing the open file's metadata with the reported state. If they differ, or if the file is
gone, the caller tries again after the next query. The library provides a function for this metadata
check, and its functions for reading a file or a symlink's target perform it themselves.

That metadata check doesn't prove that all of the bytes were in the file at the same time. If a
write happens while the caller is reading and leaves the file's size and all of its timestamps
unchanged, the caller can read a mix of old and new bytes. The event for that write then causes the
next query to report the file again.

A file whose metadata on disk differs from its reported state may also have changed in a way gander
missed, and for some of the writes under "Known limits", that mismatch is the only sign. The caller
can pass such paths to `WatchedRoot::look_again` so that the next sync looks at them. If that sync
fails, those paths wait for the next sync. If more than 10,000 paths are waiting, the sync crawls
instead. That crawl isn't a loss of events, so old clocks remain valid. The daemon calls
`look_again` whenever it reads a file whose metadata differs, whether during a query, during a merge
base comparison, or when hashing files ahead of queries. If the client disconnects during a query,
any mismatches that the query had found by then may be discarded.

P1 and P3 only apply to changes that the operating system reports. The system doesn't report every
change, and some of the exceptions are ordinary writes (see "Known limits" for the full list). The
most important exceptions are on macOS:

- **Late events.** A query can miss a change whose event arrives late, with no indication that
  anything was missed. In our tests, after a short burst of changes, late events arrived less than
  a millisecond later. Under heavy load, such as when a single process is very busy and the system
  falls far behind, they can arrive minutes later. Gander reports the change once its event arrives.
- **Writes to open files.** A write to a file that is held open isn't observed until the file is
  closed.

Late events don't affect names that are created, deleted, renamed, or replaced in a registered
directory (see "macOS" below). A query with `Crawl` finds both kinds of changes.

If a directory can't be read, its own entry reports the error, and the paths below it are reported
as removed because gander can't determine their state. The result marks those paths as _unreachable_
rather than gone, since they may still exist on disk. Once the directory becomes readable again, the
paths that still exist reappear, and the ones that don't are reported as gone.

A result may list a path that didn't actually change, because gander over-reports whenever the
alternative is missing a change.

### Disk-reading clients

The promises above are for callers that rely only on what gander reports, but many real clients
work differently. For example, jj asks gander which paths have changed and then looks at each of
them on disk itself. For a client like that, gander's response is a list of _places to look at_.

Such a client stores a clock along with what it last found at each path. In each round, it does the
following:

1. Ask gander what has changed since its saved clock.
2. If the response is a fresh result, walk the whole directory tree. Otherwise, look at every path
   in the response.
3. Save what it found together with the new clock. If the client crashes before saving, it
   continues from what it saved last.

Files on disk can change at any point, including while the client is looking at them. We promise
that **once the file system quiesces, one more round leaves the client with exactly what is on
disk**, as long as every attempt to look at the disk succeeded.

The following exceptions apply:

- The [known limits](#known-limits) apply here too.
- For paths that are [uncovered because of a defect](#uncovered-paths-and-checks), and for
  subscription messages about any uncovered path, that round has to come after the next check.
- On macOS, that round has to come after all late events have arrived.
- A client that speaks JSON to the daemon doesn't receive names that aren't UTF-8.

#### Client requirements

<!-- --8<-- [start:client-duties] -->

- **Forget everything below a path that is no longer a directory.** If gander reports `d` and `d`
  is gone or is a file now, the client must forget everything below `d`.
- **List every reported directory and forget names that are gone.** Gander can't always tell which
  name inside a directory came and went, so it reports the directory itself instead. The client
  doesn't need this listing to find new names, because gander reports them.
- **List the root in every round,** even when the response is empty. The daemon never reports the
  root itself because the root has no name. With a subscription, every message starts a round,
  including one without files, so the client must list the root after every message. When using
  the daemon, the subscription also has to set `watchgoose_directory_changes`.
- **Ask for directories too.** If a query uses an expression such as `["type", "f"]`, no response
  includes a directory, so the client can't tell which directories to list.
- **Try again when looking at a path fails,** for example because the process had too many files
  open. If that path is a directory, the client has to walk all of it once it can be read again.
  Listing the directory isn't enough, because gander may have no reason to report the names inside
  it again.
- **Verify each directory after walking it and everything below it.** If the directory's path
  leads to a different directory by the time the walk finishes, the client has to walk that part
  again. A walk must find every path that a lookup from the root would have found throughout the
  entire walk. If two directories are swapped and swapped back while the client is walking
  through them, the client can still miss something without noticing. That is a limit of the
  client, and gander can't help with it.
- **Compare names exactly.** On a case-insensitive volume, calling `stat` on `readme` also finds
  `README`, and a client that misses this can end up keeping both. Gander can list `readme` as
  removed while `README` is still there, so when the client looks at `readme`, it must compare
  the name against the directory's listing and forget `readme`. On Windows, the same applies to
  a file's short name, such as `LONGFI~1.TXT`: calling `stat` on it finds the file, and gander
  can list it as removed while the file is still there under its long name.

<!-- --8<-- [end:client-duties] -->

For as long as the client keeps its saved state, a few things have to stay the same: the directory
at the root's path, the user, the mounts that the client can see, and the query's expression
(which may only depend on names). A directory listing must also never omit a name that was there
throughout the listing (see "Directory listing completeness" below).

jj 0.48 doesn't follow the first two rules (forgetting below paths that are no longer directories,
and listing reported directories). If its own walk finds a file that disappears before gander
watches the directory, jj can keep that file. That can't happen to a file that exists according
to the responses so far, because its deletion is always reported by name.

#### Rationale

We say a response _covers_ a path `p` if any of the following is true when the response is returned:

- The response is a fresh result, or it lists `p`.
- It lists a path above `p` that isn't a directory.
- It lists a directory above `p` that doesn't contain the next name on the way to `p`.

Looking at `p` can give different results not only when the file at `p` or its name changes, but
also when a directory above `p` is moved. Given a clock `c` from an earlier response, gander
guarantees the following:

- **L1.** Take any two moments between the response that returned `c` and the start of a later
  query. If looking at `p` at those two moments could have given different results, the response to
  that query since `c` covers `p`.
- **L2.** If the same kind of change happened while the query that returned `c` was running, either
  that query's response covers `p`, or _every_ later response since `c` covers `p`.

L2 requires _every_ later response to cover `p` rather than only the next one, because a client
could receive the next response, crash before looking at the disk, and query again with the same
clock.

So after each round, for each path, either the client knows what was there when the response was
returned, the path has changed since then, or every later response will cover it. If nothing
changes in the last round, only the first possibility remains.

A system call that has changed a file but hasn't returned yet can be missing from the next
response, because its event may not have arrived yet. When that happens, the change counts from the
moment the system call returns.

A subscription makes the same promise, though with the daemon this holds only if the subscription
sets `watchgoose_directory_changes` (see "Known limits" for what is missing without it). For
subscription messages, "when the response is returned" means the moment of the snapshot from which
the message was made, and "a later response covers `p`" becomes "a later message covers `p`, or is
a fresh result". The client has to apply messages in order, look at the disk only after receiving
a message, and save a message's clock only after applying that message completely. A message
about an asserted state has no files, and its clock is never newer than what the subscription has
already sent. The response to `subscribe` itself isn't a subscription message, and its clock is the
clock of the files that come after it.

## Events as hints

Most file-watcher bugs come from trusting operating-system events. Events can be dropped, merged,
delivered late, or delivered under a path that now means something else. For example, an event for
`a/b` can arrive after another directory has taken the name `a`. Because of this, gander never
updates the view from what an event says. Instead, an event only creates a hint, and a hint makes
gander look at the file system again. Path state comes only from `lstat` and directory listings.

This leads to the following obligations:

1. **Watch before you read.** The kernel must already be watching something before gander reads it,
   so any change that the read missed generates a later event.
2. **A hint must include everything that its event could have invalidated.**
3. **Sync must be a real barrier.** Every change that finished before the sync started must have
   been turned into hints by the time the sync processes its hints. On macOS, nothing can guarantee
   this. The barrier there works as long as the system keeps up with its events
   (see "macOS" below).

### File and directory identity

While gander is working, a path can temporarily lead somewhere else and then back again. For
example, another process can move directory `P` away, put a different directory in its place, and
then undo both moves. Gander could then read the names in one directory while watching the other. To
prevent that, gander looks at a path and watches it through the same open directory:

- **The root.** Each sync opens the root once and looks up everything else from that open directory.
- **Directory contents.** Gander opens a directory relative to its parent directory if it still has
  the parent open, and it stats a file relative to the open directory that contains it.
- **A directory and its watch.** On Linux and macOS, gander watches the same open directory that it
  then reads. On illumos, `port_associate` only takes a path, so gander passes a path that goes
  through the open directory, such as `/proc/self/fd/5/file`.
- **Mount points.** On Linux, the mount table lists paths, so gander can't read it through an open
  directory. Because of that, gander also uses `statx` to check which mount each path is on. A mount
  point below the root is always uncovered.

Even so, gander can still have read something from the directory that was briefly at `P`. If `P` is
covered, the two moves generate events, and the next sync reads everything there again. If `P` isn't
covered, the next sync that looks at `P` finds that its names lead to different files than the ones
in the view. Such a sync only looks at names in uncovered directories, however, so there is a rare
case that it doesn't find (see "Known limits").

### Hint types

Each hint tells a sync how much of the tree around a path to inspect, from a single stat to
rereading an entire subtree:

- **`Stat(p)`**: The metadata or contents at `p` may have changed, but the name still refers to the
  same object. Gander stats `p`, and what it finds can widen the hint:
  - If `p` isn't in the view, or is gone, it becomes `Listing(parent)`.
  - If `p` is a directory, it becomes `Subtree(p)` when an event named it, when it isn't the same
    directory as the one in the view, when its last listing failed, or when its owner, group, or
    mode changed (because access to everything below it may have changed).
  - If `p` is a directory and anything else in its metadata changed, it becomes `Shallow(p)`.
- **`Listing(d)`**: Names may have been added to or removed from `d`. Gander lists `d`, removes the
  subtrees of missing names from the view, and reads each new name and everything below it. If `d`
  is uncovered, this becomes `Shallow(d)`, because one of the other names in `d` may have been
  replaced by another file.
- **`Shallow(d)`**: Gander does everything `Listing(d)` does, and stats each direct child. A child
  directory whose inode number changed becomes `Subtree`.
- **`Subtree(p)`**: Anything at or below `p` may be wrong, so gander reads all of it again. If the
  hint came from an event, everything found there counts as changed even if its metadata is the
  same, because another directory or nothing at all may have been at `p` for a while, and a client
  may have [looked there](#disk-reading-clients) at that time. A mount or an unmount counts as such
  an event, because the kernel reuses device numbers and two file system images can have the same
  inode numbers and timestamps.

An event reporting that a name `p` was created, removed, or renamed becomes both `Listing(parent)`
and `Subtree(p)`. On macOS it becomes only `Subtree(p)`, because gander finds name changes in the
parent directory in another way.

The `Subtree(p)` hint is needed even if `p` still has the inode number that the view expects.
Suppose directory `P` is moved to `tmp`, a different directory is moved to `P`, gander reads `P/b`,
and then both moves are undone. `P` has its old inode number again, but `P/b` in the view came from
the wrong directory.

Some events only report that names in a directory `d` may have changed, without saying which ones.
All directory events on illumos and notes from a kqueue on macOS work this way. Gander turns them
into `Shallow(d)` and marks `d` itself as changed, so a client lists `d` and finds out which names
are gone. A new directory counts as changed anyway, so the same is true for names that were in it
before gander started watching it.

The root needs extra handling because the daemon hides it. If a file comes and goes directly in the
root and nothing else changes, no path is left to report. So a change to the root's names or
metadata always ends waits, and the root's tick shows it, even if the root is hidden. When a query's
result can't list the root for that reason, gander sets `has_unnamed_root_changes` on the result,
and a subscription returns that result even without any files. The caller then lists the root.
Callers that read the view directly check `View::has_unnamed_root_changes_since`.

If a caller has hidden the root and everything below it, gander neither lists nor watches the root,
so Linux and illumos generate no events for its names. A change that leaves the root's metadata
unchanged is then delayed: it only counts at a `Crawl`, or once the system clock is two seconds past
the root's ctime.

The trade-off is that a wait also ends if a hidden name directly in the root is created or removed.
That happens on Linux and macOS too, even though events on those systems carry the name.

A daemon subscription only passes unnamed root changes on if the client has set
`watchgoose_directory_changes`. The same option applies to the directory named by a query's
`relative_root`, which isn't reported either. If that directory doesn't exist, a change to the
nearest existing directory above it counts instead, because the `relative_root` directory may have
been there for a while. Clients without that option don't get a message without files for these
changes, because some clients act on every message. For example, `watchman-make` starts a build, and
the build can create a file in the root.

### Processing a sync

1. Pass the platform's barrier and collect hints. If the barrier fails, for example because the
   operating system dropped events, the sync crawls. Background syncs that only handle new events
   between queries don't wait at the barrier. Instead, they collect the hints that have arrived and
   leave crawling to a later sync. `Crawl` doesn't wait either, because it crawls anyway.
2. Open the root. If the path now refers to a different directory than before, add `Subtree(root)`.
   Gander opens the root after the barrier so that the next barrier reports anything mounted over it
   in between.
3. Move to a new tick and look at the root. If the root can't be opened or listed, the query fails
   with an error saying that the root can't be reached. The view stays as it was apart from the
   tick. The hints are kept, and a later query tries again. (Without this rule, a process that runs
   out of file descriptors for a moment would report every file as unreachable.) Whatever a sync
   discovered before it failed is also kept with the hints, because some changes are only observed
   once, such as another file system being mounted at the root.
4. In a normal query, also look at the paths that are uncovered by the system's design (see
   "Uncovered paths and checks"). In a check, look at every uncovered path.
5. Process the hints from the top of the tree down. A hint below a `Subtree` hint still counts,
   because an event may have named that path.
6. Go through the paths that events named, and record the transient ones as deleted at this tick
   (see "Transient paths" below).

A query looks at nothing else. When there are no hints and no uncovered paths that queries look at,
a query makes one `stat` call, for the root. That leads to more work only if the root itself
changed, or on illumos if gander tries to settle the root's association during this query. When it
tries, it replaces the association and makes up to four `stat` calls. A
hint for one path also doesn't cause gander to list an unchanged directory above it. On macOS, if
such a directory isn't registered and had changed right before its last listing, only a check lists
it again.

There is one exception where the work depends on the size of the tree: searching for the other names
of a file (see "Uncovered paths and checks").

One pass is enough for P1. Changes that arrive while the pass runs stay queued for the next sync.

If the root has to be listed a second time in the same pass and that listing fails, the sync also
fails, but whatever it found up to that point stays in the view. All of that state is true, though a
file in the root can be missing until the next sync that succeeds.

### Transient paths

A path can come and go between two syncs, and gander still needs to report it to clients. For
example, a program can create a file and delete it, or move one into the root and out again. A
client such as jj asks gander for names only and looks at each reported file itself, and after a
fresh result it looks at the whole tree. Suppose a program creates `new` right after a query, jj
finds `new` in the tree and adds it to its commit, and the program deletes `new` before the next
query. If gander didn't report `new`, jj would keep it in its commit for good.

So if an event names a path, and the path isn't in the view once the sync has processed its hints,
the path was transient, and gander records a new deletion for it at the current tick:

- If gander doesn't know the path, it creates a tombstone without metadata.
- If the path already has a tombstone from an earlier deletion, gander updates that tombstone to the
  current tick.
- Gander also updates every tombstone below the path to the current tick, because a directory can be
  moved in and out as a whole without any event naming what is inside it. Gander updates those
  tombstones even when the directory is still there, if it was created, removed, or renamed, because
  another directory may have had its name for a while.

Some notes:

- Only events count here. If gander looked at a path for another reason, nothing suggests that
  anything was there.
- Recording transient paths makes no system calls. The sync has already listed the directory.
- A path is also transient if a directory listing includes its name and the `stat` after it finds
  nothing.
- Hidden paths are left out.
- On a case-insensitive volume, gander records the path even if the view holds another spelling of
  it. Suppose a program creates `NEW`, a client sees it, and a rename turns it into `new` before the
  next query. Because the view never had `NEW`, only the event tells the client that `NEW` is gone.
  FSEvents reports the listed name for everything except a rename or a removal, where it reports the
  name the program used (`fsevents-spelling` in [platform defects](platform-defects.md#macos)). As a
  result, if a program renames `src/x` to `src/y` while calling it `src/X`, gander's results also
  list `src/X` as removed, which is harmless.
- A path in an unreadable directory is recorded like any other. Queries report it as unreachable
  while the directory is unreadable, and report what became of it once the directory can be read
  again.
- An event can be out of date and name a path where nothing has existed since the last sync. For
  example, on Linux, a file created in `e` right after `d` was renamed to `e` is also reported as
  `d/file`. This over-reports, which is harmless.

### View snapshots

Each root has a Tokio task, the _root's task_, and only this task decides which view callers see.
Once a view is made visible to callers, nothing changes it. Such a view is a _snapshot_, and the
task replaces it with a newer one after every sync:

1. The task starts a _job_ on Tokio's blocking pool. The job copies the current snapshot, which
   takes about a microsecond regardless of the tree's size, and the sync modifies that copy.
2. When the job finishes, the task _publishes_ the copy as the newest snapshot. It does this even if
   the sync found no changes or failed, because the snapshot still gets a new tick.
3. Only after publishing does the task reply to callers that waited for the sync, and then end any
   waits that are over.

Because of this order, the following properties hold:

- **No caller ever sees a sync that is still running.**
- **Queries never wait for updates, and updates never wait for queries.** Both `LocalRoot::view` and
  a query with `SyncMode::None` receive the newest snapshot immediately, even while a sync is
  running. (Before the first sync has succeeded, a query with `SyncMode::None` still waits for one.)
- **Every query reads a single snapshot that includes the sync the caller waited for.** The root's
  task hands that snapshot to the caller, and the query searches it on the blocking pool. Because
  the clock in the result comes from that snapshot, the caller's next `since` query starts at the
  right point even if later syncs have finished in the meantime. The daemon uses
  `LocalRoot::sync_view` the same way for queries, their comparisons with a merge base, and
  `flush-subscriptions`. It must not take the newest snapshot after the sync, because a later sync
  may have failed halfway, and if a file was renamed during that sync, the snapshot can lack both
  names. Subscriptions and triggers do read the newest snapshot, and after a sync that failed
  halfway they neither send messages nor run commands until a sync succeeds again.
- **Any caller that has been notified of a sync or a change can find it in the newest snapshot**,
  because the snapshot was published first.

Only one sync job runs at a time for each root. Each sync satisfies the requests the task had
received when the sync started, while a request that arrives later waits for the next sync unless it
accepts an earlier one. Because the task never waits for a job in its loop, it keeps accepting
requests while a sync runs, replies to the ones that accept an earlier sync, and ends waits at their
deadlines.

A job on Tokio's blocking pool never waits for another job or for a Tokio task. (On macOS, a sync
does wait for events, which FSEvents delivers on its own thread.) Because of this, a single thread
in the blocking pool is enough for any number of roots and queries, though they have to wait their
turn.

Tokio panics if a job needs a thread when the blocking pool has none available and the operating
system refuses to start one, for example because of `ulimit -u`. The daemon avoids this with threads
that never exit (see "Shared threads" under
["Other differences"](watchman-compatibility.md#other-differences)). Inside another program's
runtime, gander can't prevent this panic, and Tokio has no way to check first. By default,
blocking-pool threads exit after 10 idle seconds, so a program that needs to avoid this panic can
set a longer `thread_keep_alive` on its runtime builder and run one blocking job early, or raise the
limit.

If a sync job or the root's task panics, the root becomes a _crashed root_. Any work the job had
done up to that point is discarded, and callers get an error even when they ask for the view, though
any snapshot a caller already holds stays valid. The path can be watched again as soon as any caller
can see the crash. All watched single files of a `LocalGander` share one task. If that task crashes,
all of those watches end with the same error, and each file can be watched again. In the daemon, any
panic terminates the whole process, so a program sees that the daemon is gone.

When a watch ends, every caller waiting on the root is notified immediately, even if a sync is still
running. However, `unwatch` returns only after that sync has ended and everything the watch held
open has been closed. (On macOS, the operating system can close the event stream's files a moment
later.) A watch also ends when the Tokio runtime of its `Gander` shuts down, or once the `Gander`
and all handles and subscriptions from it have been dropped.

The function that decides which paths are hidden runs inside the sync job, so it must not wait for
anything that requires a sync of the root. See the documentation of `HiddenPaths` for what it may
do. A snapshot keeps this function alive.

### Event wakeups

The kernel's queue wakes the root's task, and the sync then reads the events. However, Tokio only
wakes a task when a queue _becomes_ readable, and a sync can leave events behind because it reads
only as many as were queued when it started. So after each sync that succeeds, the task does the
following:

1. It checks whether the queue is empty, and if so, clears Tokio's stored readiness. Tokio keeps the
   readiness if another event arrived since the task checked.
2. It checks the queue again. If anything is waiting, another sync is due.

As a result, whenever the task goes back to sleep, it has seen the queue empty, and the next event
makes the queue readable again. After a failed sync, the task skips these steps and tries again
after one second.

Linux's mount table isn't a queue, and each change to it is signaled once. For the mount table, the
task clears Tokio's readiness as soon as it wakes up, before the sync reads the table.

Windows has no queue that Tokio can wait on. Instead, the root's task polls the root's I/O
completion port every 50 milliseconds while it is listening for events and no sync runs, and every
100 milliseconds once the root is quiet (see ["Windows"](#windows)). Anything it finds counts as an
event that arrived.

### Memory usage

With 17-byte file names, the view needs about 115 bytes per file. On Windows, it takes 8 bytes more
per file for the creation time, and by our count about 25 bytes more on ReFS, because ReFS file IDs
need a second table. Apart from a few small arrays, nothing in the view is a single large allocation
for the whole directory tree:

- Paths and their names are stored in blocks of 64.
- The index that looks up a path by its directory and name is split into chunks of up to 512
  entries.
- Data that only a few paths need, such as a second link count or an error, is stored in small
  tables of 256 paths each.

Because the copy that a sync works on initially shares all of these parts with the newest snapshot,
it takes no memory at first. Before modifying anything, the sync copies the affected parts:

- The first change in a sync copies the arrays that point to the parts, which is about 0.2 MB for
  1,000,000 paths.
- The timestamps of the latest changes are stored in a single array with 16 bytes per distinct
  second, and the first change in a new second copies that array. We measured 0.2 ms for 100,000
  seconds.
- After that, each modified part is copied once. A block takes about 7 KB and an index chunk takes
  about 2 KB, so many changes in one directory cost little, while changes spread over the whole tree
  cost the most.
- A path that has changed since it was found takes about 40 bytes more, because the view also
  remembers the change before the last one. After lost events, no caller can ask about that earlier
  change, so gander forgets it for all paths.
- A sync that rereads a path without an event for it and finds it unchanged normally copies nothing.

When the new snapshot is published, the old parts are freed unless a caller still holds the old
snapshot. During a sync that changes the whole tree, the view can therefore briefly take twice its
memory.

**A snapshot kept for a long time can take as much memory as the view itself** once everything in
the view has changed, though it never takes more than the view did when the snapshot was taken. Each
snapshot of a different state can cost this much, so callers shouldn't accumulate them. The memory
is freed when the last snapshot using it is dropped. Library queries drop their snapshot as soon as
they have built the result. Daemon queries also keep their snapshot while waiting for a merge base
and comparing against it. A subscription with a merge base keeps its snapshot until it has the
response, because it needs the snapshot again if Git or jj fails.

The view doesn't keep growing as files come and go. A forgotten path leaves a free slot, and new
paths use free slots first. Because of this, the blocks have room for the largest number of paths
the view has held at one time, including deleted paths it still remembered. After each sync that has
looked at something, gander frees any empty blocks at the end if they are at least a quarter of all
blocks and have at least 4,096 slots. In the index, gander merges any two neighboring chunks that
have at most 256 entries together, so the index isn't left with many nearly empty chunks.

### Directory listing completeness

Whenever a directory listing omits a name that is in the view, gander removes that path and
everything below it. Because of that, a listing must never skip a name that was there the whole
time, even if other entries are created and deleted while it runs. POSIX requires this, but a file
system can easily get it wrong because deleting an entry can move the position in a listing.

We measured this with a program that uses the same system calls as gander (`listing-skips-names` in
the platform investigations). It lists a directory with 4,000 files that stay, while 4,000 other
files are created and deleted. None of the listings skipped a name that was there:

| File system | Listings | Concurrent changes |
| --- | --- | --- |
| btrfs (Linux 7.3.9) | 2,859 | 1,204,625 |
| tmpfs (Linux 7.3.9) | 2,912 | 3,214,909 |
| ZFS (Helios 3) | 969 | 4,724,237 |
| APFS (macOS), `getattrlistbulk` | 3,671 | 15,004 |
| APFS (macOS), `readdir` | 1,036 | 15,004 |

We haven't tested ext4, XFS, HFS+, NFS, or FUSE file systems.

### Uncovered paths and checks

Operating system events can't report every change to every path. Gander tracks these uncovered
paths in a set, storing one reason for each, and divides them into two groups by cause.

**Paths uncovered by the operating system's design** are looked at by every `Normal` query, so
query results stay accurate for them too:

- **Refused:** The kernel refused to watch the path, for example because a limit was reached. If
  the path is a directory, changes directly inside it generate no events.
- **No events:** The path is on a file system that doesn't generate events for all changes, such as
  NFS or FUSE, or on a file system gander doesn't recognize. On Linux, this includes vfat and
  exfat, where an event can carry a different name than the directory listing. On macOS, it also
  includes any directory on a different volume from the cookie directory.
- **Unreadable:** Reading the path failed. On illumos, there is also no event once read permission
  is restored. Query results report the path as unreadable until gander can read it again.
- **Several hard links:** The file currently has more than one hard link, or previously had more
  than one at this path.
- **Mount point** (Linux): Something is mounted at this path. Writes to a file that is mounted by
  itself generate no event.
- **Keeps changing:** Names in this directory disappeared more than once while gander was reading
  it. Unlike the other reasons in this group, this one isn't about the operating system: gander
  stopped listing the directory so the sync could finish.

**Paths uncovered because of a platform defect** are looked at only by background checks, so a
query can miss a change to them until the next check runs:

- **Unsettled** (illumos): The path hasn't been watched long enough (see "illumos" below). A change
  that was in progress when gander started watching the path can be missed until the next check. In
  our measurements, when four threads changed a small directory tree as fast as they could, a
  change was missed in about 1 of 900 rounds.
- **Unregistered** (macOS): The path is a directory without a kqueue registration (see "macOS"
  below), so a removed name can go unnoticed.
- **Unreported deletes** (Windows): The path is a directory on a volume that doesn't report every
  deletion, which means every file system except NTFS. A check lists the directory without statting
  what is in it (see ["Silent deletions on ReFS"](#silent-deletions-on-refs)).

#### Watches that need full crawls

If a directory has the reason "no events", every query has to read all of it, and subscriptions
report changes there late. A caller usually doesn't expect that, so **by default, gander refuses a
watch with such a directory instead of being slow**. To control whether the root or directories
below it may need full crawls, set `WatchOptions::full_crawls` in the library or `full-crawls` in
the daemon:

| `FullCrawls` | `full-crawls` | Root | Directories below the root |
| --- | --- | --- | --- |
| `Refuse` (the default) | `"refuse"` | no | no |
| `AllowNested` | `"allow-nested"` | no | yes |
| `Allow` | `"allow"` | yes | yes |

- **There is no separate list of file systems.** The rule is the one for "no events" above. On
  Linux, it therefore applies to network file systems, vfat, exfat, FUSE, 9p, virtiofs, and unknown
  types. On macOS, it also applies to a directory on a different volume from the cookie directory,
  even if that volume has APFS. A mounted file system that reports every change, such as another
  ext4 disk, is watched as part of the directory tree.
- **An ignored directory doesn't count,** because gander doesn't open it. To watch the rest of the
  tree without allowing full crawls, add that directory to `ignore_dirs`.
- **The root is checked before the watch starts,** so `watch` fails with `CantWatch`. A directory
  below the root is found while the tree is read. On macOS, gander also can't tell until the first
  read that the root is on a different volume from the cookie directory, so that case is handled the
  same way:
  - In an in-process watch, `watch` returns before the first read, so the watch ends with
    `EndReason::NeedsFullCrawls`, and the first query fails with that reason.
  - The daemon's `watch` and `watch-project` commands wait for the first read, so they fail
    directly.
  - For a client connected with `Gander::connect_watchgoose`, the first query fails with
    `EndReason::RefusedByDaemon`, so a program can show the reason instead of watching again in a
    loop.
- **The watch ends at the first disallowed directory,** before gander lists it, because a network
  file system can be large or slow to respond.
- **The same rule applies to later mounts.** If a disallowed file system is mounted at or below a
  watched root, the watch ends when gander finds it, and waiting queries, waits, and subscriptions
  fail with the watch's end reason.
- **The view of the sync that finds the directory is never published,** so no result silently omits
  a refused directory. The previous snapshot stays valid.
- **`watch_file` and `watch_entries` aren't affected,** because they never read a directory tree.

**In the daemon, a refused watch stays saved** with its triggers, whether it was being restored or
had worked before. Its triggers don't run, `root-status` and `doctor` say why, and once the watch is
allowed, watching the directory again restores its triggers. A new watch that is refused before it
ever worked isn't saved, unless the daemon is killed before finding the directory. The `full-crawls`
setting applies to every watch in the daemon, including watches from `Gander::connect_watchgoose`,
because programs share the daemon's watches.

**Query cost.** If there are no paths in the first group, a query does no extra work. Otherwise, it
stats each file in that group, and for each directory it lists the directory and stats the entries
directly inside it. On NFS, where every directory has no events, that is as much work as a crawl,
so gander is no faster than a program that looks at the tree itself, and only offers the same
interface.

- A query starts immediately, no matter how recently another one looked at the tree. Queries that
  are waiting when a sync starts share that sync, while a query that arrives later gets the next
  sync because the running one may have already looked at a file before it changed. As a result, a
  continuous stream of queries keeps at most one thread busy per root, and only while a caller is
  waiting for a result.
- Looking at uncovered paths during a query isn't a check, and it doesn't change when the next
  check is due.
- Looking at each uncovered path once is enough for P1 and P3. A write immediately after gander
  looks at a file can leave the same timestamps, in which case the next query reports the file (see
  "Recently changed files").

**Background checks** look at both groups of uncovered paths. They include the first group as well,
because callers that wait without querying still need to receive changes to those paths. Checks
follow these rules:

- **Pause between checks:** After a check that took time `t`, gander waits for a pause before
  running another check:

  | `t` | Pause | CPU limit |
  | --- | --- | --- |
  | up to 1.2 seconds | `100 t`, and at least 10 seconds | 1% of a core |
  | up to 13.3 seconds | 2 minutes | 10% of a core |
  | longer | `9 t` | 10% of a core |

  On illumos, the pause is at least 30 seconds, because no association can settle before that. Only
  the time gander spends looking at the tree counts toward `t`. Time spent waiting for events or
  for a thread on the blocking pool doesn't.
- **Handling pending events first:** When a check is due, gander first runs an ordinary sync to
  process changes that events have already reported. Otherwise, a check right after thousands of
  files were replaced, such as during `git checkout`, would include the time spent on those files
  in `t`, which could push the next check minutes away. That ordinary sync also responds to waiting
  queries before a potentially slow check begins, so it looks at the first group if any waiting
  query needs that. After lost events, the check crawls anyway, so gander skips this extra sync.
- **Priority over incoming queries:** Even if queries keep arriving, a due check runs after
  whatever job is already running and at most one sync for pending events. The check responds to
  any queries waiting when it starts (except `Crawl` queries), so they wait longer if the check is
  slow. A `Crawl` query keeps waiting because a check reads less than a crawl. However, if events
  were lost, the check crawls and responds to the `Crawl` query as well. A `Crawl` query can take
  the place of that one sync for pending events, and usually takes the place of the check itself
  because a crawl finds everything a check would.
- **Pause after a crawl:** Gander also pauses after a sync that crawled, because the crawl has
  already looked at everything. It doesn't pause after a sync that crawled only because the root
  itself changed, or after a crawl that leaves doubts, because only a check announces doubts (see
  "Recently changed files"). Since a crawl can take much longer than a check, the
  pause length still depends on the previous check, or uses the shortest pause if no check has run
  yet. If events are lost again, a different rule sets the pause (see "Clocks and queries").
- **Only while in use:** A check is only due while the root is _in use_, meaning a query that syncs
  has arrived since the last check or crawl started, or a `wait`, subscription, or trigger is
  waiting for changes. As a result, an unused root isn't checked. Queries with `None` don't count,
  and a wait that has ended counts only if it reported a change. As in the rule above, a crawl
  counts like a check here unless it ran only because the root itself changed or left doubts.
- **Only when there is work to do:** No check runs while the root has no uncovered paths, because
  there is nothing to look at. Gander still runs a check after lost events if a caller is waiting
  for a change, or while there is a doubt that hasn't been announced to waiting callers (see
  "Recently changed files").
- **Normal sync semantics:** A check is an ordinary sync with a new tick, so waiting callers and
  subscriptions receive the changes it finds, and clocks need no special handling.

**Latency bound.** For paths in the second group, and for callers that wait, a change that only a
check can find appears in the published snapshot after at most

`B = t1 + pause + J + s + t2`

assuming the root is in use. In the worst case, these steps happen in order:

1. `t1`: A check has just looked at the path when the change happens, so it misses the change, and
   the remainder of that check can still take nearly all of its duration.
2. `pause`: The pause from the table above, which is at most 2 minutes, or `9 t` if a check looks
   at the tree for longer than 13.3 seconds. Pauses after lost events are also at most 2 minutes.
3. `J`: Just before the next check is due, another job starts (for example, for a query).
4. `s`: One sync runs to process pending events.
5. `t2`: The next check runs and publishes its snapshot.

For example, if a check takes 1 second and the other jobs take 0.1 seconds, `B` is 102.2 seconds.
If a check takes 30 seconds and the other jobs take 1 second, `B` is 332 seconds.

Some notes:

- `t` in the table counts only the time gander spends looking at the tree, while `t1`, `J`, `s`,
  and `t2` are whole jobs. They therefore also include waiting for a thread on the blocking pool,
  the barrier (up to 2 seconds on macOS), and publishing the snapshot.
- Any of these jobs can crawl instead, because of lost events, a late cookie on macOS, or a caller
  asking for a crawl. When that happens, `J` and `s` take as long as those crawls. If a crawling
  job started after the change, it finds the change, though gander may announce it to a waiting
  caller only as a doubt after the check.
- If the root isn't in use when the change happens, `B` counts from the first use after the change.
- `B` applies only to changes that a check can observe: the change must last until the check runs,
  and it must be in a directory that gander can read. Other cases are in "Known limits".

In the following cases, a wait has no bound, or something else sets it:

- The root isn't in use.
- Syncs keep failing. After each failure, gander retries a second later, and `B` counts from the
  last failure.
- A system call hangs, for example on a network file system whose server is unreachable.
- No thread on the blocking pool is free because of other roots or other work in the process.
- A caller requested a `settle` time, and the tree keeps changing.
- A caller requested a `settle` time, and the ctime of a non-hidden uncovered path is ahead of the
  system clock. Each check then counts the path as changed (see "Recently changed
  files"), even if nothing in the tree changes. If the views from two such checks arrive less than
  `settle` apart, the wait continues. This can last until the system clock is two seconds past that
  ctime.
- In the daemon, a subscription defers or drops changes during an asserted state, is paused, or
  waits for a source control lock such as a stale `.git/index.lock`.

**Work outside the CPU limit.** The 1% and 10% limits apply only to checks. They don't apply to a
caller-requested `Crawl`, or to a query that crawls because events were lost. Gander starts those
immediately, no matter how often they arrive. After lost events, gander also crawls on its own, and
separate pauses apply to those crawls (see "Clocks and queries").

**Stats and snapshot storage.** `LocalRoot::stats` reports how long ago the last check started and
ended, how long it took, and when the next check is due. These values are durations rather than
instants so they remain meaningful in another process. The stats also include counts for the view
and all syncs, such as how often gander crawled and why. The root's task responds to these requests
even while a sync is running, and the daemon exposes all of this information through `root-status`,
`debug-root-status`, and `debug-status`.

Each snapshot of the view also stores the uncovered paths and their reasons so `path-status` can
look up a path while a sync is running. The set is split into 64 groups by path hash. Snapshots
share unchanged groups, and a sync copies only the groups where something changes.

The count of uncovered paths is the number of paths a check looks at. When the kernel reports
nothing about entries directly inside a directory, that directory counts as a single path, even
though changes to every file inside it can be delayed or add work to queries. Adding watches for
some of these paths wouldn't help. On Linux, for example, gander could watch individual files, but
that would use up inotify watches that directories need.

**Files with several hard links.** An operating system event carries only the path name that a
program used. Whether an edit through that name has an event depends on the operating system:

- **Linux:** the event arrives immediately.
- **Windows:** the event arrives immediately, but a write counts only once the file is closed or
  flushed.
- **illumos:** the event arrives immediately, unless the file has more than eight hard links.
- **macOS:** the event can be late, or missing if the file was held open (see "Known limits"). Then
  only a query or a check finds the edit.

For any write through another name, only a query or a check finds the edit.

If one of a file's hard links is deleted, a program can still have the file open through that name,
and there is no way to ask the kernel whether it does. Because of that, gander keeps the file
uncovered for as long as it stays at its path. If the file is renamed, gander forgets that it
previously had several hard links.

Creating or deleting a hard link also changes the metadata of the file's other names, so when
gander sees a link appear or disappear, it looks once at the other names in the view. To find them,
gander scans the whole view once for all files whose links changed. If that scan turns up more such
files, gander repeats the scan for them, at most once per file in a sync. Gander doesn't keep an
index for this because an index would use memory for every file. Each scan makes no system calls
and takes about 4 milliseconds for 1,000,000 files.

On illumos, if the event port is full and the system refuses to watch a file with several hard
links, gander records "Refused" instead, because the user can raise the limit. Gander doesn't
store both reasons, so if the file is down to a single hard link once room opens up in the port,
gander doesn't know that it previously had several.

### Recently changed files

Because file timestamps have limited granularity, a file that is modified, observed, and modified
again within the same timestamp step can look identical on both reads. When gander rereads a file
without an event naming it, it therefore treats the file as changed if the file's ctime is later
than the previous observation time or within two seconds before it. An mtime within two seconds of
that time counts too, because some file systems, such as FAT, only update mtime on a write. Unlike
ctime, an mtime more than two seconds after the observation is ignored, because a program can set a
file's mtime to any time. This is the same problem Git calls "racily clean".

That two-second window isn't shorter on file systems with fine-grained timestamps, because it also
accounts for a write that is still in progress. The kernel updates a file's timestamps before
copying the data, so a file can already have its new timestamps while a reader still sees the old
contents. A ctime ahead of the system clock also counts as recent, because a network server's clock
can be ahead.

The cost is that results report a file more than once. For example, each `Crawl` in the two seconds
or so after a file is written reports it again. If an uncovered path that isn't hidden has a ctime
ahead of the system clock, each query and each check that looks at the path reports it again until
the system clock is two seconds past the ctime. If gander reported such a path only once, it would
miss a second write that leaves the same timestamps, because an uncovered path may not generate an
event for the write.

When a file has unchanged metadata and no event naming it, but a sync still treats it as changed
because its timestamps are too recent, gander records a _doubt_. Doubts affect queries and waiting
callers differently:

- **Every query lists the file until the next check**, because the file may actually have changed.
  This includes doubts older than the query's clock, because a caller could have received that
  clock from a result or message that left doubts out. As a result, after many files are written at
  the same time, query results can include all of them for a while.
- **Callers waiting for changes aren't notified of a doubt until the next check.** This applies to
  `wait`, as well as library and daemon subscriptions and triggers. Otherwise, the root would never
  settle while queries keep arriving, and a trigger whose command runs a query would start itself
  repeatedly.

Only a check announces doubts to waiting callers. When a check runs, it looks at every file with a
doubt again, even if the file isn't uncovered, because by then its timestamps are usually old
enough to trust. It then gives each one a new tick, as if the file had changed at that moment.
While any doubt exists, checks remain due at the usual pace even if no paths are uncovered anymore.
No other sync announces doubts, not even a crawl, because queries and late cookies can cause those
syncs at any rate. The exception is after lost events, when every caller gets a fresh result that
includes the files with doubts.

An event for the file, or different metadata, is reported to waiting callers immediately, even if
the file already has a doubt.

Doubts aren't limited to uncovered paths. On illumos and macOS, an event can indicate only that
something in a directory changed, so gander looks at every file in that directory. On Windows,
gander can lose track of which files changed, so it looks at every file in the view. In both cases,
gander ends up looking at files written a moment ago.

Announcing doubts only in a check can delay a write that generates no event and leaves the file's
size and timestamps unchanged. A waiting caller is then notified of the write after the next check,
within the bound `B` from "Uncovered paths and checks". While checks are fast, that delay is a
little over 10 seconds, or 30 seconds on illumos.

Some notes:

- A subscription message's clock can be newer than a doubt that the message left out. The client
  can still run ordinary queries from that clock, because every query lists current doubts
  regardless of its clock.
- A subscription's first result and the daemon's `flush-subscriptions` response include doubts,
  because the caller asked for them.
- If a subscription drops changes made during an asserted state, the check that announces a doubt
  can run during that state. The subscription therefore holds doubts from before the asserted
  state, like other changes from before it, and reports them afterward. If the file also changes
  during the asserted state, the doubt is gone, but gander remembers that the file may have changed
  beforehand, so it holds the file too.
- A caller that got a doubt from a query gets the file once more after the check.
- A caller of `wait_for_events` doesn't cause checks to run, so a doubt ends such a wait only if
  another caller causes a check.
- A caller that calls `wait` and then runs a `Normal` query gets doubts in the result, as in every
  query. If the caller reacts by writing a file in the root, that write ends the next wait. A
  subscription doesn't have this problem.

### Clock setbacks

Everything above assumes that a later change produces a later timestamp. When the system clock is
set back, a file can be written again at the same time as before and receive the same timestamps.
To detect a _setback_, each sync compares the system clock with uptime, which can't be set back,
when the sync starts and again after it finishes looking at everything. On Linux and macOS, uptime
includes the time the machine was asleep, so gander also notices when the system clock is set back
after a sleep. The illumos section below explains the details there, because a setback also stops
events on illumos.

After a setback, gander marks every file and directory whose timestamps are later than the lowest
time the system clock could have shown since the last sync, or up to two seconds earlier than that.
To compute that time, gander allows for a system clock running up to an eighth faster than uptime
since the last sync. For a marked entry, unchanged metadata doesn't count as a sign that nothing
changed. The mark ends once gander looks at the entry two seconds after its timestamps. If a sync
notices the setback only when it finishes, it also reports every marked entry as possibly changed,
because it may have looked at an entry after such a write. Gander's results can therefore report
files that haven't changed.

Clients can also ask for changes since a time they read from the system clock. Because the system
clock may have been set back since then, gander records each change with the latest time a client
could have read from the system clock before the sync found the change. A change is omitted only if
that recorded time is before the client's time, so the client must have read the system clock after
the change was found.

Gander computes that recorded time as follows:

- Each sync reads the system clock and the uptime. Suppose the previous reading gave system clock
  time `t`, and the uptime has since increased by `u`.
- Up to this point, the system clock has shown at most `t + u + u/8`. That allows for a system
  clock running an eighth too fast, and the fastest correction we know of is a twelfth. Setting the
  system clock back only makes its time earlier, whenever and however often that happens, even if
  gander doesn't notice it.
- The system clock can also have been set forward. If it's still ahead, this sync reads that time.
- A sync's recorded time is the latest of these two times and of all earlier syncs' recorded times,
  so it never gets earlier. Any time read before an earlier sync is already at or before that
  earlier sync's recorded time.

As a result, a client never misses a change, though results can include earlier ones. After a day
without a sync, the recorded time is up to three hours ahead. Until the system clock reaches that
recorded time, a client also receives changes made since the system clock was `t`, or gets a fresh
result if gander has forgotten a deletion in that time. A client using one of gander's own clocks
has none of these problems.

Some cases remain in which gander can't know what time a client read from the system clock (see
"Known limits").

## Clocks and queries

Each entry in the view stores the tick at which it last changed, and deleted entries stay in the
view as _tombstones_ that also carry a tick. A query since `c` returns every entry whose tick is
greater than `c`. Transient paths get tombstones as well and count toward the tombstone limit,
which is the number of existing paths in the view that aren't hidden, or 10,000 if that is more.

When gander removes old tombstones, it remembers the newest tick it removed. Any query with a clock
older than that tick, or with a clock from another watch, gets a complete listing that replaces
whatever state the caller had, called a _fresh result_.

If a caller would rather read the tree itself in that situation, it can pass `OnFresh::OmitFiles`
to ask for a fresh result without the listing. Gander then returns `FreshWithoutFiles` without
building the listing first. This variant is distinct from an empty listing, which would mean that
nothing exists. The result's clock is from before the caller starts reading, so its next query
picks up anything that changes while it reads.

**If events were lost, every older clock gets a fresh result** once gander has crawled the whole
tree again. A crawl tells gander what is currently on disk, but it can't tell what a [client that
looks at the disk](#disk-reading-clients) may have seen in the meantime. For example, if a
directory was moved away and moved back while the client looked at the disk in between, nothing in
that directory looks different afterward, yet the client doesn't know about the files inside it. No
list of changes can solve this, because two different histories that end with the same tree can
leave clients in different states.

Some details on how losses behave:

- Gander remembers a loss until a sync crawls the whole tree, no matter what other failures happen
  in between.
- The first result after that crawl has a clock that is usable again, even if no file changed.
- Files that still look the same don't count as changed after a loss, even though clients receive
  all of them in the fresh result, and the daemon doesn't have to hash their contents again. The
  exceptions are when gander dropped hints itself and when it is running on Linux and can't get
  unique mount IDs, as before Linux 6.8 (see "Linux" below), because in both cases another file
  system can look the same.
- Gander treats the following situations as losses: the operating system reports that it dropped
  events, reading events failed, illumos had no memory for an event, or gander itself dropped hints
  because there were too many. Gander drops hints when the number of paths with hints is greater
  than both 65,536 and the number of existing paths in the view that aren't hidden.
- An event that is only late isn't lost. So on macOS, if a cookie doesn't arrive in time, gander
  crawls the whole tree, but older clocks still work. The same holds if too many events arrive
  before the cookie's event, because all of them still become hints.
- If the operating system reports that events below a single directory were lost, everything at and
  below that directory counts as changed, and clocks still work.

Older clocks also get a fresh result if tombstones below an unreadable directory were removed. The
caller was told that those paths were unreachable and needs to learn what became of them. Once the
directory becomes readable again or is deleted, there is no tombstone left to report that with, so
every older clock gets a fresh result.

When events were lost, the view can be missing changes. Each result then also includes the clock of
the last sync that found every change from before it started. Syncs that didn't wait at the barrier
don't count unless they crawled the whole tree, because a change from before such a sync could be
the one whose event was lost. (On macOS, events can arrive late, so an even older change can be
missing.) Only a result that didn't sync, or one whose sync was still running when the events were
lost, can carry this clock. It doesn't matter whether the sync that noticed the loss succeeded.

When a query has a filter, a delta contains both the changed entries that match the filter and the
paths that changed and don't match it now, which the caller removes. The removed paths leave out
any path whose name alone rules it out, because no earlier result can have included it. (Watchman
returns only entries that match, so a file that turns into a directory can stay in a caller's list
of files forever.)

A caller that reads the view directly gets slightly different behavior, which is closer to
Watchman's rules:

- A file in an unreadable directory counts as deleted from the start, and gander reports it a
  second time once its fate is known, because a [client that looks at the
  disk](#disk-reading-clients) may have seen it by then.
- Gander also records, in whole seconds, the time by which each change was found (see "Clock
  setbacks"). A caller that asks for changes since a given time gets a fresh result if that time
  isn't later than the time recorded for the first sync, because gander wasn't watching before then
  and can't know what came and went.
- Gander can also report what is still known about a path at an earlier clock:
  - If the path was created at or before that clock, it existed then with its current kind. The
    exception is a path whose metadata couldn't be read for a while, because it may have been
    replaced without leaving a sign.
  - If nothing was known at the path before it was created, it was absent then. A transient path
    was also absent, since it appeared after the earlier clock and was gone before the later one.
  - In all other cases, nothing is known. That includes every clock from before the newest deletion
    that gander has forgotten, and every clock from before events were lost.

The view doesn't keep earlier states. For each path that has changed more than once, it keeps only
the tick of the change before the latest one, along with what the rules above need. That takes no
memory for files that never change.

Each query chooses a sync mode:

- `Normal`, the default, uses the platform's barrier and looks at paths that are uncovered by the
  operating system's design. It crawls the whole tree only if events may have been lost, if nothing
  has crawled it yet, if the root was replaced by another directory, or if the root's owner, group,
  permissions, or ACL may have changed.
- `Events` does the same without looking at uncovered paths, so those paths can be out of date.
  Subscriptions use `Events` after each wait, because otherwise every change on a network file
  system would require looking at the whole tree.
- `Crawl` crawls the whole tree again. It doesn't depend on events at all, so it is the right mode
  for callers that can't accept the exception in P1 or the macOS limits described above.
- `None` reads from the current view and promises only P2. If no sync has succeeded yet, it syncs
  first, and a sync that failed doesn't count even if it found part of the tree. Later, the view
  can still come from a sync that failed halfway and therefore be missing files that exist.

A query can have a single timeout that starts when the caller makes the request and applies to
everything the query has to wait for. If producing the result takes longer, the query fails, though
its sync still finishes in the background, even if the caller drops the query's future. While
building the result, the query checks the time roughly every 1,000 paths and gives up if the
timeout has expired. Compiling the filter and copying the list of unreadable paths can't be
interrupted.

A wait with a timeout only reports a change that gander had found, and that had settled, before the
timeout expired. The root's task decides that by comparing the two times, so it doesn't matter when
the task gets around to handling the wait. Through the daemon, a wait's timeout starts when the
daemon receives the request, because the request only says how long the timeout is, and not when
the call was made. As a result, the wait can report a change that settled slightly after the
timeout as measured from the call. If the caller drops a wait's future, the root's task forgets the
wait before it decides anything else.

The daemon also has one timeout per request. It applies to syncing, as well as syncing again if a
file changed before its contents were read. It doesn't apply to searching the view or reading file
contents. Those stop if the client disconnects.

A query can also accept an earlier sync by specifying how long ago that sync may have started. Only
a sync that succeeded and was at least as thorough counts, where `Crawl` is more thorough than
`Normal`, and `Normal` is more thorough than `Events`. P1 then holds for changes that finished
before that earlier sync started. If a later sync failed after changing the view, the earlier sync
doesn't count anymore, because the view can be missing files that the earlier sync had found, so
the query syncs again.

When a caller subscribes to a query, the library reruns that query each time something changes.
This is called a _subscription_. The first run uses the query's own sync mode, and later runs use
`Events` because the change that ended the wait is already in the view. A subscription uses both a
timeout and the earlier-sync option: if a query takes too long, the next attempt accepts any sync
that started after the first try and gets more time. As a result, the first result includes every
change from before the subscription began, even if the caller only ever waits for a moment. A
subscription also reports a result without any changed files in these cases:

- The list of unreadable paths differs from last time.
- The view has started or stopped missing changes because of lost events.
- The root is hidden, and its own names or metadata may have changed (see "Hint types").

A subscription leaves out doubts (see "Recently changed files").

A wait ends for the same reasons, and also if a single sync both noticed a loss and recovered from
it. When that happens, no snapshot says that events were lost, but older clocks have become
unusable.

The exception is a chroot on illumos, where no sync can find out whether events were lost, so each
sync faces the same uncertainty again. If that uncertainty ended a wait every time, a caller that
waits and queries in turn would crawl the whole tree constantly. Gander therefore counts that
uncertainty only once, until it notices a definite loss or can check for losses again. (A caller
that queries with `Crawl` there still crawls the tree repeatedly, because older clocks become
unusable each time.)

Between queries, the root's task handles events soon after they arrive so the kernel's queue
doesn't overflow. While a caller is waiting in `wait`, the task also looks up the path to the root
about once a second. That's because Linux and illumos generate no event when a directory above the
root is renamed, and the caller needs to be notified that the root is gone or that another
directory has taken its place.

If events were lost, only crawling the whole tree reveals what is on disk. Gander runs that crawl
immediately if a caller is waiting in `wait`, and otherwise in the next query that syncs. The
caller receives changes only once the crawl finishes.

But events can be lost again during that crawl or soon after it. So if the last check had to crawl
the tree for the same reason, gander waits for a pause before starting the next one: 10 seconds
after the first time, or 30 seconds on illumos, doubling after each further time in a row, up to 2
minutes. During the pause, a wait ends immediately even though the view can be missing changes,
because leaving a caller waiting for that long would be worse, and a query that syncs crawls the
tree immediately regardless of the pause. If a caller asks for a crawl, the pause starts over
without getting longer. A loss that arrives after the pause makes the caller wait for the crawl
again, so if events keep being lost, every query can cost a crawl. The crawls that gander starts on
its own can also use more than the 10% of a core that checks stay within, if each crawl takes
minutes.

An in-process caller can also wait without causing checks by calling `LocalRoot::wait_for_events`,
which the daemon uses for roots that have no subscriptions or triggers. In that mode, gander
doesn't look up the path to the root regularly either, so an idle root wakes no thread on Linux,
and a renamed directory above the root isn't noticed until the next query or sync. The first
subscription or trigger ends that wait and starts an ordinary one.

The rules for when gander syncs live in one type, `Schedule`, which takes the current time as an
argument so the rules can be tested without waiting.

## Linux: inotify

**The barrier doesn't use a cookie file.** On Linux, the kernel queues each inotify event in order
before the system call that caused it returns. When a sync starts, gander calls `FIONREAD` to find
out how many bytes are queued and reads at least that many. Every operation that finished before
the sync is in those bytes. Because the read is bounded, continuous writes can't hold the barrier
up forever. If the queue overflows, the kernel reports `IN_Q_OVERFLOW`, the barrier fails, and
gander crawls.

We verified this with a writer in another process: across 800,000 operations on btrfs and tmpfs,
half of them with four other processes modifying the same directory, no event was missing. Because
gander doesn't write a cookie file, the root doesn't have to be writable.

To list a directory, gander opens it with `O_PATH`, adds an inotify watch through
`/proc/self/fd/N`, and then stats it and opens it for reading through that same file descriptor.
Using one descriptor keeps all of those steps on the same inode, whatever happens to the path in
the meantime. Gander has to open the directory for reading after adding the inotify watch, because
a btrfs directory descriptor only returns names that existed when it was opened.

One watch descriptor can belong to several paths, because the kernel returns the same descriptor
when an inode is watched twice. This happens with bind mounts, and also when a moved directory is
scanned at its new path before its old path is cleaned up. Gander removes the inotify watch only
when its last path goes away, and events for that descriptor become hints for all of its paths.

Gander resolves paths from a file descriptor for the root, so moving directories above the root
during a sync has no effect on that sync. Lookups use `openat2` with
`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`, so if a directory is replaced with a symlink, the lookup
fails and never leaves the root. When `openat2` isn't available, gander opens one directory at a
time with `O_NOFOLLOW`. Gander always uses that fallback on illumos, and macOS provides
`O_NOFOLLOW_ANY` for single-call lookups. On Linux and macOS, gander also opens one directory at a
time if a path is too long for a single system call.

Because inotify generates no event when a file system is mounted, gander polls
`/proc/self/mountinfo`, which signals when something is mounted or unmounted, and turns changed
mount points into `Subtree` hints. Polling the mount table isn't enough in these cases:

- Renaming a directory above a mount point moves the mount point without a signal from the mount
  table.
- A file system can be mounted, seen by gander, and unmounted again between two reads of the mount
  table, leaving both reads identical.
- Unmounting one file system and mounting another in its place also leaves both reads identical.

To handle those cases, each stat also uses `statx` to check which mount the path is on. If that
mount differs from before, everything at the path counts as changed. If the mount isn't in the
mount table that gander last read, the next sync reads the table and looks at the path again.
Before Linux 6.8, mount IDs can be reused, so on those kernels any change to the mount table gives
every mount point below the root a `Subtree` hint.

When gander reads the mount table, it only keeps the mount points below the root, so it doesn't use
the table for what is mounted at the root or above it. If the file system there is unmounted,
inotify generates `IN_UNMOUNT` for each watched directory, which gives a `Subtree` hint. Before
Linux 6.8, `IN_UNMOUNT` can be the only sign that another file system has taken its place. On those
kernels, everything counts as changed in the sync that makes up for lost events, and if the root has
no inotify watch, or has only just gotten one, everything also counts as changed whenever the mount
table changes. The same applies on newer kernels if `statx` doesn't return a mount ID, for example
in a sandbox that blocks `statx`.

## macOS: FSEvents

**The barrier uses a cookie file.** Gander creates a cookie file in a private directory that the
same FSEvents stream watches, and waits for that file's event. On an idle machine, that takes about
2 to 12 milliseconds. The barrier fails, and gander crawls, if any of the following happen:

- The cookie's event doesn't arrive within two seconds, or within a shorter timeout if earlier
  cookies were lost.
- More than 262,144 events arrive before the cookie's event.
- FSEvents reports that it dropped events for the whole root.

When FSEvents reports dropped events below a single directory (`MustScanSubDirs`), gander rereads
that directory. FSEvents also has other flags indicating that the kernel or `fseventsd` dropped
something. If any of those flags is set, gander assumes that events are missing anywhere.

**A cookie's event can arrive before the event for an earlier change.** FSEvents can delay the
event for one change while still delivering events for later ones, with no indication that an event
was delayed. When that happens, the barrier passes even though a hint is missing. A short burst of
changes is enough to cause this, and in our tests the late event then arrived less than a
millisecond after the cookie's event. When `fseventsd`, the system's event process, is far behind,
a late event can take minutes. In our tests, one process replacing the same path about 7,000 times
per second was enough to put `fseventsd` that far behind. All of the late events eventually
arrived, and the slowest took about 12 minutes. Gander handles a late event like any other, so
waiting callers and later queries see the change when the event arrives (`fsevents-order` and
`fsevents-backlog` in [platform defects](platform-defects.md#macos)).

We also tested this through the library on a small directory tree with up to three other programs
writing, with each round creating a file and then running a query. Queries that relied on the
cookie missed 18 of 2,356 files, while queries that crawled missed none of 716,000. We found no way
to tell a good barrier from a bad one. The cookie's latency doesn't show it either: in three rounds
with a missing event, the cookie arrived within 10 milliseconds, matching the time on an idle
machine. Crawling is the only protection, and we don't do it by default because its cost grows with
the size of the directory tree. On an M1 Mac mini, a crawl took about 0.4 milliseconds for 200
files, 0.06 seconds for 30,000 files, and 0.3 seconds for 120,000 files. Callers can request a crawl
with `Crawl`.

- **Removed hard links.** If a file ever had more than one hard link, FSEvents often doesn't report
  when its last hard link is removed. Gander therefore doesn't rely on FSEvents for names. Instead,
  it registers directories with a kqueue (see below), and any directory that isn't registered is
  uncovered. Creating, removing, or renaming an entry changes its directory's ctime. If a check
  finds that change, it looks at everything directly inside the directory.
- **Zero stream latency.** Gander sets the FSEvents stream's latency to 0, because with a higher
  latency a cookie's event can arrive before an earlier change's event on an idle machine too.
- **Cookie directory placement.** Event order across volumes isn't known to be reliable, so
  directories on a different volume from the cookie directory are uncovered. That means the cookie
  directory has to be on the root's volume. If the user's temporary directory is on another volume,
  gander asks macOS for a private directory on the root's volume using
  `NSItemReplacementDirectory`, which places it in `.TemporaryItems` at the top of the volume. The
  cookie directory is never inside the root, because then each query would change the root. If the
  only temporary directory is inside the root, `watch` fails and says so.
- **Merged event flags.** FSEvents merges flags across events and leaves them set. Because of that,
  an event with any of the created, removed, renamed, or cloned flags gives `Subtree(p)`, and the
  mount and unmount flags do as well. The `RootChanged` flag, which indicates that the path to the
  root leads somewhere else now, gives `Subtree(root)`.
- **Case sensitivity and Unicode normalization.** Because the volume may ignore case, gander takes
  names only from directory listings, never from events or from its own lookups. If an event's name
  isn't in the listing, gander looks at every listed name that differs only in case or Unicode
  normalization.

### kqueue directory watches

When gander registers a directory with a kqueue, the kernel posts a _note_ to that kqueue each time
the directory changes. Unlike events from FSEvents, the note is posted before the system call that
made the change returns. A sync that has read the waiting notes therefore knows about every earlier
change to the names in a registered directory. A waiting caller is also woken up immediately, for
example by a removal that FSEvents doesn't report.

A registered directory without a note must still be the directory at that path, unchanged since
gander read it. These rules maintain that invariant:

- **Only APFS.** Gander registers directories only on APFS. On HFS+, a failed rename can remove a
  name without posting a note (`hfs-failed-rename` in
  [platform defects](platform-defects.md#macos)).
- **Parent first, up to the root.** A directory is registered only if its parent directory is
  registered, up to the root. If another directory takes its place, or a volume is mounted there,
  its parent directory gets a note.
- **Register before reading, through the same descriptor.** Gander opens the directory with
  `O_EVTONLY`, because those descriptors can still be read and don't prevent a volume from being
  unmounted. A directory that wasn't previously registered is uncovered until it is registered. When
  gander lists the directory, it also stats everything directly inside it, because a file may have
  been replaced under its old name right before.
- **Change notes become `Shallow`.** A note that something changed becomes a `Shallow` hint,
  because the note doesn't name what changed. Changes to the directory's own metadata are included.
  Without a note, gander doesn't list a registered directory again, even if it had changed right
  before it was read.
- **Rename, removal, or replacement notes become `Subtree` and end the registration.** Another
  directory may have been at the path for a while, and what gander read below it may have come from
  there.
- **Ending a registration also ends all registrations below it.** Closing a descriptor discards its
  waiting notes, so each of those directories gets a `Shallow` hint. They also count as uncovered
  from then on, including in the running sync's result, until they are registered again.
- **Mounts and unmounts trigger a stat of every registered directory.** The kernel reports any
  mount or unmount on the machine to the same kqueue, and after one happens, gander stats each
  registered directory once.
- **The barrier reads as many notes as were waiting when it started.** That lets it finish even if
  files keep changing. If reading the notes fails, the barrier fails and all registrations end. Any
  notes that were read are kept as hints, whatever happens to the sync.

Each registration takes a file descriptor. By default, all `Gander` instances in a process share a
limit set to the smallest of: a quarter of the process's open-file limit, an eighth of the system's
open-file limit, and 8,192. The limit can be configured, and if the limit is 0, gander doesn't
create a kqueue at all.

- **Which directories get registered.** Directories are registered in the order gander finds them,
  apart from unopened directories. Hidden directories are treated like all others, because a name
  in a hidden directory can belong to a file that isn't hidden: adding a hard link there changes
  the file's link count, and only the directory shows that.
- **When room opens up again.** If descriptors become free again, for example when gander stops
  watching another root, an unregistered directory is registered the next time it is listed for
  another reason.
- **When the process still runs out of descriptors.** The sync closes the directories it currently
  has open, releases a quarter of the root's registrations, and tries again. If listing a directory
  failed, gander releases that directory's registration too. The limit for all roots drops to three
  quarters of what they were using. After each minute without running out of descriptors, the limit
  increases by a quarter, or by 64 if that is more.
- **When all roots together exceed the limit.** Each root releases some registrations at its next
  sync, and gander wakes every root sharing the limit so that idle ones sync too. As a result, a
  root that can't open anything because other roots hold all the descriptors can succeed a moment
  later, though the query that hit the limit can still fail.

A process with many registered directories gets high descriptor numbers for files it opens later.
Code that uses `select` doesn't work with descriptors above 1,023, so a program that has such code
should set a low limit.

## illumos: event ports

An event port watches individual files and directories. When gander calls `port_associate` on one
of them, the kernel creates an _association_ that fires once.

The kernel queues events before the system call that caused them returns, so the barrier drains the
port until it is empty. If an association ends while it already has a queued event, the kernel
removes that event from the port shortly before inserting the next one and holds a lock in between,
so gander waits for that lock and reads the port once more. Draining always finishes because each
association fires once and gander doesn't renew any associations while reading.

When creating an association, `port_associate` takes timestamps from an earlier `stat` and fires
immediately if they are out of date. Gander therefore stats the path, calls `port_associate`, and
then stats or lists the path again, using the second result. As described
[above](#file-and-directory-identity), gander passes `port_associate` a path through the open
directory under `/proc`. If `/proc` isn't available, gander uses the normal path instead. Without
`/proc`, gander can't tell which file is actually watched, so all paths stay uncovered.

A directory event doesn't name what changed, so gander turns it into a `Shallow(d)` hint, which
stats every child rather than only new names. That matters because ZFS generates a file's delete
event before the file is actually gone, so a child can be replaced without another event
(`zfs-early-delete` in [platform defects](platform-defects.md#illumos)). Children that are
replaced or renamed fire on their own associations, producing `Listing(parent)` and `Subtree(p)`
hints.

An association can also remain from a deleted file because ZFS doesn't generate a second event
when the file is actually gone. Gander detects this when it stats the path, since a new file has a
different inode number or ctime. In 400,000 tries on ZFS and tmpfs, no new directory had both the
inode number and the ctime of the one that was just deleted.

A change that was already in progress when a path was first watched generates no event. Because of
this, a path stays uncovered for 30 seconds after each association, and remains uncovered until
gander next looks at it after that. For a directory, only a listing counts, not a query's stat, and
each check performs a listing. Once gander has looked at the path after those 30 seconds, we say
the association has _settled_. This is why nothing is covered at first, although changes that start
later still generate events.

After those 30 seconds, and before relying on an association, gander also has to verify that the
association actually exists. `port_associate` can report success even though nothing is watched if
the port is full, if the kernel is out of memory, if the name is moved during the call, or while a
process tries to unmount the file system. (During an unmount attempt, only a file that already has
an association the kernel isn't removing yet gets another one.)

The only way to test whether an association exists is to remove it, so gander creates a second
association for the same file and then removes the first. The second association needs its own
`file_obj_t`, because passing the same one makes the kernel update the existing association
instead. If removing the first association succeeds, it existed, and one of the following applies:

- **Nothing happened to the file.** The second association was created too, unless the port was
  full or the kernel was out of memory (both handled below).
- **The file changed and its event was still waiting.** Removing the first association discards
  that event, so gander stats the file once more afterward.
- **The kernel was in the middle of ending the first association and generates no event for it.**
  If the file was deleted or renamed, the parent directory receives an event. If a process is
  trying to unmount the file system, all other associations on that file system end too and
  generate events.

While creating an association, the kernel looks up the name twice. If the directory can't be
searched on the second lookup because another process temporarily removed search permission, the
kernel creates no association and the file itself doesn't change. Gander therefore also compares
the directory's metadata from before and after. If that metadata changed, gander removes the second
association and keeps the first without restarting the 30-second wait, so the path only stays
uncovered until gander looks at it again. If removing the first association fails, gander keeps the
second association and the 30-second wait starts over.

If the kernel has no memory for an association or an event, it reports no error to gander, but it
increments `unix:0:port_cache:alloc_fail` in `kstat`, the kernel's statistics facility. Gander
reads this counter whenever it finishes reading events from the port. Because the kernel increments
the counter before the system call that dropped an association or event returns, a changed counter
tells gander that something may be missing. When that happens, the barrier fails, gander crawls,
and every association has to settle again. Because the counter is shared across all processes on
the machine, another process can trigger this too.

Reading this counter has caveats:

- The library that reads `kstat` keeps a small record for every statistic on the machine, and that
  count grows with the number of CPUs, zones, and network links. On our test machine, with 32 CPUs
  and one zone, there are 2,464 statistics taking about 1.1 MB. All roots in a process share these
  records.
- If the kernel has no memory for the reply, reading the counter waits until memory becomes
  available, and every query in the process waits with it.

By default, an event port has room for 65,536 associations. Because the kernel doesn't report when
the port is full, gander reads the limit when it creates the port and counts the used slots. An
event for a deleted or renamed file also occupies a slot until it is read, and if the port fills
completely, associations and those events are lost. Gander's count is only an estimate, because
when it removes an association that the kernel is in the middle of ending, the slot can stay
occupied briefly. Gander therefore leaves one slot in 16 free, and at least 64. Exhausting that
reserve would require as many threads to be interrupted at the same time, each in the middle of
deleting or renaming a watched file. Paths over the limit stay uncovered.

Gander doesn't associate any file with more than eight hard links. Files with several hard links
are uncovered in any case, so a check still finds every change to them.

After a mount or unmount event, gander crawls and every association has to settle again. Because a
mount or unmount event can also be lost, gander checks the mtime of `/etc/mnttab`, which changes
after every successful mount or unmount. If that mtime has changed, the next sync does one stat of
every path that gander has tried to watch.

- This mtime is also the only sign of a `zfs rollback`. A rollback changes contents, names, and
  timestamps, and the restored timestamps can be earlier than the ones gander knows. The kernel
  generates no event for any of those changes, and files that still exist keep their associations.
  However, ZFS sets the mount options again before allowing access to the files, which updates
  `/etc/mnttab`'s mtime, so the next sync stats everything and finds the differences. The
  association of a file deleted by the rollback never fires, but it still occupies a slot in the
  port until gander removes it.
- The kernel keeps a single `/etc/mnttab` mtime for the entire machine, so a mount or unmount
  anywhere triggers this work in every root, including mounts in another zone or when a process
  accesses a ZFS snapshot. We think mounts are rare enough for that cost to be acceptable.
- Gander doesn't compare the paths in `/etc/mnttab` against the root to see whether a mount
  matters. The kernel keeps the path from when the file system was mounted, which becomes wrong
  once an ancestor directory is renamed, and a chroot or a `lofs` mount shows the same files at
  other paths.

If gander can't read the `kstat` counter or `/etc/mnttab`, for example in a chroot, no association
settles and the barrier always fails. As a result, every query crawls and returns a fresh result
that says why.

Creating a new file in a directory generates no event if the directory's mtime doesn't advance, so
a directory whose mtime isn't at least two seconds in the past stays uncovered. If the system clock
is set back, gander crawls once and every association has to settle again. Gander detects a setback
by comparing the system clock with the uptime. Their difference is the time at which the system
started, and if that start time moves more than one second earlier than before, gander treats the
system clock as set back.

NTP corrects the system clock without adjusting the uptime, so that difference also changes slowly
even when the system clock isn't set back. If the uptime runs fast by 20 parts per million, that
drift adds up to one second in 14 hours. Gander therefore lets the start time it compares against
move earlier by a thousandth of the time between two reads of the port, up to half a second. Gander
never misses a new file because of this allowance:

- A new file generates no event if the system clock is back at the directory's mtime. When the
  directory's association settled, its mtime was at least two seconds in the past. Since then, the
  system clock has moved forward with the uptime, so the start time would have to move earlier by
  two seconds plus all of the uptime since then.
- Gander compares against the highest start time it has seen, including while a directory is
  settling, so if the system clock was ahead only at that moment, that higher time still counts.
- Across all reads except the last, the allowance is at most a thousandth of the uptime that has
  passed, so it is always less than that uptime, even if the system clock is set back slightly
  before each read.
- Only the interval before the last read is different, because the system clock can be set back at
  the very start of that interval and the file created right after. That is why the half-second
  limit matters: together with the one-second tolerance, the total is 1.5 seconds, which is still
  less than two.
- Gander can't read the system clock and the uptime at the exact same moment, so it reads the
  uptime before and after reading the system clock and uses whichever value makes a setback look
  larger. An interruption between those reads can only cause an unnecessary crawl.

## Windows

This section describes the Windows backend. [Platform defects](platform-defects.md#windows) lists
the Windows behaviors that shaped it. We ran our measurements on local NTFS and ReFS volumes of one
ARM64 machine running Windows 11 (build 26300), and on no other file system. The list right before
"Rename events" notes what is only assumed.

Gander gets events from `ReadDirectoryChangesW`, using one recursive request on a directory handle
to the root. (For `watch_entries`, the request isn't recursive.) When a request completes, the
kernel queues the gathered events as a _packet_ on an I/O completion port (the _port_). While no
request is outstanding, events accumulate in a buffer belonging to the handle, and the next request
returns them immediately. If no events are waiting, the request completes with the first event that
arrives (**measured** on NTFS and ReFS).

The barrier is two reads of the port and needs no cookie. The thread that changes a file queues the
packet inside its own system call, so when a sync starts, gander dequeues a packet from the port
without waiting, starts a new request, and does both once more. Every change that finished before
the sync is in one of those two packets, apart from one kind of rename on ReFS (see ["Known
limits"](#known-limits)). This only holds if the request has no event object, nothing else waits on
the port, and the port allows any number of threads to run. Gander never cancels a request on a
handle it keeps, because cancellation can lose events without any indication. Each time gander
opens the root's directory, it gives that handle a new port of its own.

If the buffer overflows, the kernel drops everything in it and reports the overflow in the next
packet. The barrier then fails and gander crawls, as on Linux. An event that gander can't interpret
also counts as an overflow.

Because nothing may wait on the barrier's port and Windows doesn't invoke a callback, a timer wakes
the root's task to check for events. While the root's task is listening for events and no job is
running, it polls the port every 50 milliseconds to see whether a packet has arrived. Polling reads
an in-memory queue and makes no file system calls. If a packet is waiting, a job runs the barrier,
which also starts the next request. If the barrier finds events or a failure, gander keeps them for
the next sync and makes a sync due. Otherwise nothing more happens: gander doesn't stat anything or
check the root. A watch that has ended also makes a sync due.

Only jobs make file system calls. A file system call can take a long time, for example while a
volume is frozen for a snapshot or while a disk spins up. If a root's task made that call itself,
it would keep a runtime thread from running other tasks, and a few such roots would tie up all of
the runtime's threads. When a file system call runs in a job, only callers of that root wait.
**Measured** on NTFS: polling the port took at most 0.5 ms across 76,000 calls, half of them
alongside a program writing small files. Alongside that program, starting a request took up to
5 ms, and calls to the volume's change journal took up to 12 ms.

Once a second, gander runs a job even without a packet, because a change that generates no event
only appears in the journal. Roots take turns across that second so the blocking pool needs few
threads for them. Any sync does the same work, so a root that syncs more often doesn't need this
once-a-second job. Only a caller that waits observes such a change up to a second late. A query
reports it without that delay, because its barrier queries the journal directly. **Measured** on
NTFS with four worker threads: 101 quiet roots used 1.5% to 2.0% of a core in three runs, compared
to 2.4% in one run when the roots' tasks did all of this work themselves.

A quiet root increases its polling interval to 100 milliseconds after 5 seconds in which no poll
found anything and no caller began to wait. The interval returns to 50 milliseconds as soon as a
poll finds something or a caller begins to wait. As a result, only the first change after a quiet
period is detected later, by up to 100 milliseconds, and `settle` and the pause between syncs stay
the same once something has happened. Every poll runs at a multiple of its interval since a single
moment shared by the process, so quiet roots poll together. **Measured** on NTFS with four worker
threads, counting how many times per second a worker went to sleep: 11 with one quiet root and 40
with 100 quiet roots, compared to 17 and 129 with a fixed 50 ms interval.

The polling interval is bounded by the root's 1 MiB event buffer. Between two polls, events gather
in that buffer, and a burst that fills it forces a crawl. **Measured** on NTFS: eight threads
created 14,000 files per second with 47-character paths three levels below the root. That generated
7,000 events, or about 0.7 MiB, in 250 ms without overflowing, and it overflowed in every round at
500 ms. In an earlier measurement on ReFS, eight threads created 66,000 empty files per second,
which fills the buffer in 70 to 330 ms depending on the paths and whether the files are written to.
So an interval of 250 milliseconds can overflow on ReFS, and an interval of 100 milliseconds only
overflows in the worst of those cases.

The rest of the backend follows these rules:

- **Hints from events:** When a name is created, removed, or renamed, the _name event_ gives the
  same hints as on Linux. A file's `MODIFIED` event gives a hint that records a change even if the
  metadata looks the same, because the event is the only sign of a write within the same timestamp.
  A directory's `MODIFIED` event means its names or its metadata changed, so gander lists the
  directory for new names without reading what is below.
- **Lookups and stats:** Lookups start at the root's handle and refuse to cross a symlink, a
  junction, or a mount point, so they never leave the root. A stat opens the file for attributes
  only and closes it immediately, because on Windows any open handle prevents a directory above it
  from being renamed. Gander never takes a file's state from a directory listing, which can be out
  of date for an open file.
- **Creation time:** A file's metadata on Windows also stores its creation time. Gander compares
  files by their change time, as on Unix, but Watchman clients on Windows expect creation time in
  the `ctime` field, so the daemon returns the creation time there. Keeping it with each file's
  other metadata in the view costs 8 extra bytes per file, on Windows only.
- **Checking the root:** Each sync uses a stat to check that the root's path still leads to the
  root. It does this after the barrier, as part of opening the root. If another directory is there,
  gander watches that one, and everything counts as changed.

Some parts of this design are assumed, rather than measured or read:

- The barrier needs every file system to queue the packet before the changing system call returns.
  We measured this on NTFS and ReFS on one machine, in 100,000 rounds with 8 kinds of changes and
  300 rounds each of 13 kinds. Only the rename in ["Known limits"](#known-limits) had rounds
  without an event. Other kinds of changes are assumed to behave the same, and nobody read the file
  systems' code.
- A filter driver from another vendor may complete a request on another thread, in which case a
  query can miss a change. The only filter drivers in our measurements were the ones already on the
  test machine's NTFS volume, such as Microsoft Defender's.
- Looking at a path after the last event for a change has to see the change. No stat in our
  measurements saw the old state, but a listing right after an event wasn't measured.

### Rename events

This table shows what Windows reports when `f` is renamed, as far as we measured it on NTFS and
ReFS. The event names are short for `FILE_ACTION_REMOVED` and so on.

| Rename of `f` | Events |
| --- | --- |
| to a new name `g` in the same directory | `RENAMED_OLD f`, `RENAMED_NEW g` |
| to a new name `g` in another directory `d` | `REMOVED f`, `ADDED d\g`, and there can be a `MODIFIED d` |
| over a file `g`, with the same spelling | `REMOVED f`, and `MODIFIED` for the directory of `g`. For `g` itself, ReFS only reports `MODIFIED g`. NTFS reports events about its removal and the rename. |
| over `old` as `OLD`, in the same directory | `REMOVED old`, `RENAMED_OLD f`, `RENAMED_NEW OLD`, and on ReFS also `MODIFIED OLD` |
| over `old` as `OLD`, from another directory | `REMOVED old`, `ADDED OLD`, and on ReFS also `MODIFIED OLD`. If `f` was in the root, there is a `REMOVED f` too. |
| to `F`, on ReFS | No event has the new spelling as a new name. For a file, there are `RENAMED_OLD f` and `MODIFIED F`. For a directory, there can be nothing until the next event below the root. |

NTFS sometimes omits the event for a replaced name (`ntfs-replaced-name` in [platform
defects](platform-defects.md#windows)).

The simulated kernel must not report an event that Windows doesn't, but it may report fewer. It
omits these on purpose:

- the `MODIFIED` event of a directory that a file is moved into without replacing an existing file
- `REMOVED old` and `MODIFIED OLD` for a rename over another spelling, because not every such
  rename has them on both file systems
- holding back a rename's old name until the next event (`rdcw-rename-held-back`)
- files that are being deleted while a program has them open

### Request buffer lifetime

Each request hands the kernel an `OVERLAPPED` structure and a 1 MiB buffer in a single allocation,
called a _block_. The kernel writes to both later, from system calls on other threads. Reading or
freeing a block too early causes a data race or a use after free, so all request memory handling
lives in one private module, `crates/sys/src/requests/watch.rs`, that holds every `unsafe` block for
requests.

From the start of a request call until its own packet is taken from its own port, the kernel owns
the block. During that time, Rust code holds only a raw pointer to the block and never reads,
writes, moves, or frees it. Taking the packet returns ownership of the block to Rust. The only
exceptions are:

- If a request call returns `FALSE` with an error other than `ERROR_IO_PENDING`, the call is
  refused and ownership of the block returns to Rust immediately.
- If a block's packet can't be taken from the port anymore, gander leaks the block and counts it.

The types enforce this rule. While no request is outstanding, the block is stored in a `Box`.
Starting a request turns the `Box` into an `InFlight`, which holds only the raw pointer and offers
no way to read through it. Taking the packet turns the `InFlight` back into a `Box`. Dropping an
`InFlight` at any time, including while a panic unwinds, leaks the block.

If a watch's request fails or is refused, that watch becomes _dead_ and starts no more requests.
Its directory handle stays open until the watch is dropped, because a running sync still looks up
files through that handle.

When a watch is closed or dropped, it cancels the request, closes the directory handle, and polls
the port once. The request's packet is normally already there. If it isn't, the watch sends its
remaining state over a channel to the task that manages a `Gander`'s roots and wakes that task up.
That task then polls the port once a second until the packet arrives, even after its last root is
gone. If that task is already gone, gander leaks the block. Gander never blocks waiting for the
packet.

One process-wide counter tracks both blocks whose watch was closed while a request was still
outstanding and blocks that were leaked. (The counter covers the whole process because the memory
belongs to the process.) It decreases when a packet arrives later and returns a block. When opening
a root, gander checks the counter against a limit of 64. If the counter has reached 64, opening the
root fails with an error explaining why. You can read the counter through
`gander::stats::lost_request_blocks`, and the daemon warns when it stays above zero for a minute
and when it reaches the limit. Because this limit is only checked when a root is opened, requests
left behind by closed or dropped watches hold at most about 64 MiB, plus 1 MiB for each root in the
largest number of roots watched at the same time.

This design relies on the following statements:

| | Statement | Evidence |
| --- | --- | --- |
| 1 | The kernel owns the block until the request completes. A packet is queued even when the call succeeds immediately, and also for a canceled request. When `GetQueuedCompletionStatus` returns `FALSE` with a pointer, it has taken a packet. | Microsoft's documentation |
| 2 | Once a request's packet has been taken, the kernel has finished with the block, and its last write happened before `GetQueuedCompletionStatus` returned. | Documented for the `OVERLAPPED` structure. For the buffer, we read this in the Windows 11 ARM64 kernel for NTFS and ReFS, where the thread that takes the packet copies both. No other use of this API could work without this. |
| 3 | A request queues at most one packet. | Assumed. Because the block is reused for the next request, a second packet would be taken as the next request's packet. |
| 4 | A refused call queues no packet, and the kernel doesn't write to its block after the call returns. | Read in the kernel and in `kernelbase.dll`: only an error status makes the call return `FALSE`, and an error status from the call never queues a packet. Other programs that use ports rely on this too, though a file system driver that breaks its own rules could violate this. Refused calls do happen: on NTFS and ReFS, a request on a root that was just deleted is refused with "access denied" (**measured**). |
| 5 | A change that finished before a barrier began either already has its packet on the port or is handed over when the next request starts. | **Measured** on NTFS and ReFS, with the numbers in the list of assumptions in "Windows". |
| 6 | From Rust's point of view, the kernel's writes count like writes by another thread through the pointers passed to the call. | Assumed. Nothing in Rust's documentation says how a kernel's writes fit its rules. |
| 7 | A request continues when the thread that started it exits, because its handle has an I/O completion port and it has no event object. | **Measured**: on NTFS and ReFS, none of 20,000 requests on each file system was canceled, and a test checks this. Tokio ends idle threads, so without this, watches would die constantly and gander would have to crawl their directory trees again. The memory would still be safe. |

Gander doesn't rely on how soon a packet arrives after the directory handle is closed, or on what
closing a port does with its packets.

To keep other system calls from handing the kernel memory that it writes to later, gander also
enforces these rules:

- Queries on the root's handle, which is opened for overlapped I/O, use `NtQueryInformationFile`
  and `NtQueryVolumeInformationFile`. Both wait inside the call before returning, even on an
  overlapped I/O handle (read in the kernel).
- Gander never calls `DeviceIoControl` on a handle opened for overlapped I/O. Without an
  `OVERLAPPED` structure, such a call can return before the kernel has written its result.

The module's system calls are behind a private trait. Its tests run under Miri against a fake
kernel. Between starting a request and taking its packet, the fake kernel writes to the block from
other threads, and at the end of a test it also writes to every block whose packet was never taken.
In mutation tests, versions of the module with deliberate bugs must fail these tests. The fake
kernel implements statements 2 to 6, so only runs on Windows can test those statements.

### Short names

On NTFS, a file with a long name can also have a second, _short name_, such as `LONGFI~1.TXT` for
`Long file name.txt`. A program can open the file through either name. If it uses the short name,
the operating system's events carry the short name as well, whether the short name is for the file
itself or for a directory above it. The directory listings gander reads contain only long names, so
the view never holds a short name.

Windows also has a second form of short names. If a directory has several long names that begin
alike, Windows builds the short name from two letters and a hash instead, such as `GI7EBA~1` for
`.gitmodules`. Programs can choose short names, too. Gander therefore never recognizes a short name
by its form. It finds the file that the name leads to, and compares file IDs.

When a hint has a path that isn't in the view, gander resolves the first component of the path that
the view is missing:

1. Gander lists that name's directory, unless this sync has already listed it. Any new name enters
   the view after that and is read as usual.
2. If the name is still not in the view, gander stats it once. If nothing is there, the entry is
   gone: it was either gone before the listing, or its removal has an event for the next sync.
3. If the stat finds an entry, the names in the listing with the same file ID are its real names.
   (A file with hard links can have several.) Gander passes the hint to each of those names, along
   with the rest of the hint's path.
4. If the listing has no file IDs, gander stats the names in the view that differ from the hint's
   name only in case or Unicode normalization. The ones with the same file ID as in step 2 get the
   hint.
5. If that finds no name, or if the stat in step 2 fails in another way, gander looks at every name
   in the directory.

A name that is gone after the sync, or that was a short name, is reported as removed under the
event's own spelling, just as on other operating systems. So a result can list a short name as
removed even though no earlier result included it.

Only Windows runs steps 2 to 5. On other operating systems, a name missing from the listing is a
file that is already gone, and statting each one would spend time for nothing.

**Measured** on NTFS, both with the volume's change journal unavailable to gander and with the
journal available:

- Through a file's short name: a write, a delete, a rename away, and a rename onto the name.
- Below a directory's short name: a create, a `mkdir`, a write, and a delete.
- A write through a short name that a program chose.
- A write through a handle that was opened by the short name and stays open.

In each case, the view was right after the next sync.

Step 2 costs one stat for each name that was created and deleted again between two syncs, such as a
build's temporary files. **Measured** on NTFS: statting a missing name took 8 to 14 microseconds.

When a program deletes `Long file name.txt` through its short name and shortly afterward creates a
file through that short name, NTFS gives the new file the old long name back. This is called
_tunnelling_. No event has the long name when this happens. The listing in step 1 still finds the
new file, because its file ID differs from the one in the view. This was **measured** too,
including when the new file is deleted again through the short name.

### Silent deletions on ReFS

When a file or directory on ReFS is deleted while another handle to it is open, its name disappears
immediately and no event ever arrives (`refs-silent-delete` in [platform
defects](platform-defects.md#windows)). Any open handle triggers this: a virus scanner's handle, the
second handle that Rust's `remove_dir_all` opens on each directory, or the handle that gander's own
stat briefly holds open. NTFS reports all of these deletions. On ReFS, gander detects them by
listing directories during checks, and uses the volume's change journal to find them sooner.

**A check lists every directory.** On every file system other than NTFS, each directory that gander
lists is uncovered with the reason "unreported deletes", whether the volume has a journal or not. A
check lists these directories again and compares the names, without statting the files. For 300,000
files in 3,000 directories on ReFS, a check took 0.2 seconds and a crawl took 4.3 seconds, so the
pause after a check is 20 seconds. This is the bound for anything the journal might not have: a
volume without a journal, another build of ReFS, or a filter driver. Responses carry no warning for
this reason, because every root on ReFS has it. `watchgoose_uncovered` counts these directories.

**The volume's change journal gives hints.** ReFS writes a journal record for each of these
deletions before the deleting call returns, containing the file ID of the directory that held the
name. The next section explains how gander reads the journal.

### The change journal

An operating-system event carries a path, and that path can be wrong. Suppose a program opens `e\c`
and writes to it, and before the write finishes, another program renames `e` to `f`. The write's
event then reports `e\c`, which either no longer exists or names a new directory created at `e` in
the meantime. NTFS often generates no event at all in this case. This was measured on ReFS and NTFS
for a write, a deletion, a new file, a hard link, an attribute change, a rename out of the
directory, and a rename over a file (`windows-overtaken-change` in
[platform defects](platform-defects.md#windows)). A sync that relies only on events looks at the old
path, finds nothing, and keeps the old state of the file at its real path.

The volume's change journal records each change using the file's ID and the file ID of its parent
directory, with no path, so a rename can't make a record wrong. A process without administrator
rights, including one at low integrity, can read the journal using
`FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` on a handle to any directory on the volume. That returns
records for the entire volume, without file names. The following properties were measured:

- **Parent directories stay accurate across renames.** In every round of the rename race above, a
  record for the changed entry carried the directory the entry was actually in: 66,368 of 66,368
  rounds on ReFS, and 47,536 of 47,536 on NTFS. For the 11,477 deletions on ReFS, the test also
  counted a record without a parent directory, which can belong to another file.
- **Records aren't readable before their changes are visible.** Across about 760,000 records on ReFS
  and 240,000 on NTFS, for seven kinds of changes both with and without another open handle on the
  entry, a record was never readable before its change was visible through a new file handle and in
  a directory listing. A rename over a file has two records, and a reader can see the first one
  alone: at that point the replaced file is gone from the name and the new one isn't there yet. That
  matches what is on disk at that moment, so a query during such a rename may report that the name
  is gone. This is a measurement on one machine, and nobody verified it by reading the file systems'
  code.
- **Gander's own reads write no records.** A stat, a directory listing, reading a file's contents, a
  crawl, and a sync by events left no journal records on either file system, so handling journal
  records doesn't trigger more of them.

Events remain a full source of changes on their own, because a volume can have no journal at all,
and because when a handle stays open, a later write through it has no journal record until the
handle is closed. Gander never creates a journal. Whether a volume has one is a machine setting, and
a new NTFS volume and a new Dev Drive have none at first.

- **The barrier queries the next USN, and the engine reads up to it.** After reading the port twice,
  the barrier asks the journal for its next USN, the position that the next record will receive.
  Before looking at any path, the engine reads all records from gander's saved position up to that
  USN, one read at a time, with every reason set in the mask so gander doesn't have to keep a
  complete list of relevant reasons. These reads don't wait for new records. Any change that
  returned before the barrier began has its record below that USN, while any record written while
  gander reads belongs to a change that hadn't returned when the barrier began.

  The journal acts as its own buffer. A sync doesn't read it while running, no matter how long that
  takes, and new records remain in the journal until the next barrier. If enough activity happens on
  the volume that the journal drops records before then, gander treats that as a gap (see below).
  Querying the next USN is cheap: it took 0.7 to 1.5 microseconds, and 18 to 19 microseconds while
  four threads wrote to the volume. Reading 1,000 records took 0.15 ms.
- **Journal calls use a separate synchronous handle.** Because journal control requests are
  synchronous while the root's event handle uses overlapped I/O, gander opens the root directory a
  second time relative to the event handle, requesting attributes only and synchronous I/O. With a
  synchronous handle, the kernel writes to gander's buffer only during the call itself. Gander keeps
  this handle as long as the event handle lives. Reading from the journal starts when these handles
  are opened, after the first `ReadDirectoryChangesW` request has started and before the crawl, and
  the saved position never outlives the handles. Records are parsed from bytes with each length
  checked.
- **Each record carries 128-bit file and parent IDs, and the engine handles every record the same
  way.** Gander requests version 3 records, which have 128-bit IDs and are returned by both NTFS and
  ReFS. A record of any other version counts as a journal failure. The parent ID is the directory
  that a name is or was in. For a change to a file's contents or attributes, it is the directory of
  one of the file's names, which isn't always the name the program used (measured on both file
  systems).

  For each record whose parent ID matches a directory in the view, the engine lists that directory
  to find names that are new or gone. On NTFS and ReFS, a directory listing also includes each
  entry's file ID. The engine looks at every name whose file ID appeared in this sync's records,
  treating a file as if it had a `Modified` event and statting a directory once. Nothing is looked
  up by file ID in the view, so a file that isn't in the view yet, or that is in the view at another
  path, needs no special case.

  As a result, a record of a directory in the view costs at most one listing of it, even for a write
  that changes no name. (Several records of one directory in a sync share that listing.) In a
  directory of 10 files that took 0.04 ms, and in a directory of 10,000 files it took 5.5 ms of a 13
  ms edit. Adding a special case for records that don't change names would avoid that listing, but
  it would require a second code path that looks files up by ID in the view, so gander doesn't have
  one.
- **Directory listings also compare file IDs against the view.** If a name's file ID in a listing
  differs from the one in the view, a different file is now at that name, so gander reads it again.
  This detects a file replaced without a usable event even while the journal can't be read. Gander
  only requests file IDs in listings on file systems where they were measured to match the IDs
  returned by a stat, which is NTFS and ReFS. If a file system refuses the listing request with full
  IDs, gander falls back to the older listing call without them.
- **Changed file IDs are kept until their directory is listed, up to 65,536.** Each kept ID takes 16
  bytes, and an ID that doesn't appear in the listing, such as a temporary file's, costs nothing
  further. The limit of 65,536 IDs applies across the whole root. If a directory's new IDs would
  push the total over that limit, gander drops all of that directory's IDs and treats every file in
  it as changed, because any of them could be a file that a record named. Gander falls back the
  same way when a listing has no file IDs. As a result, every file named by a record is reported no
  matter how many records arrive. Files not named by any record can be reported too, and which ones
  depends on the order of the records, because that order determines which directory's IDs gander
  drops.

  Before looking at any path, a sync takes the collected IDs for itself. If hints for the next sync
  are dropped while this sync runs, this sync still looks at every file that a record named before
  it began. **Measured** on NTFS in a directory of 1,000 other files: 100 syncs with 100 temporary
  files before each took 0.3 to 0.5 seconds with 10,100 stats, and 10 syncs with 1,000 new files
  before each took 0.3 seconds with 10,010 stats.
- **Records for other directories on the volume are dropped immediately.** Unrelated records are
  common, for example when a build runs alongside the root. The engine maintains a set of the view's
  directory IDs. After each journal read, it drops any record whose parent directory isn't in that
  set. Because gander only ever keeps directories that belong to the view, it needs no separate
  limit on them. The set stays valid until a directory in the view is added, deleted, or gets a new
  ID, so editing a file doesn't make it stale. A directory created after the set was built doesn't
  need its ID in the set yet, because its creation has a record whose parent leads to the view, and
  anything newly found by a listing is read in full.
- **Jobs started by polling read the journal too.** Every job started by polling runs the barrier
  and reads the journal, whether a packet was waiting on the port or a second has passed. A change
  that generates no event queues nothing on the port, so the once-a-second job is what wakes up a
  waiting caller. A sync is due if any record refers to a directory in this root. While the
  directory-ID set is out of date, these jobs don't consume any records and mark a sync as due on
  the first record, whatever it is about. That sync's job then rebuilds the set and decides about
  the record. With a million paths, rebuilding the set took 6 ms, and finding the paths for the IDs
  took 5 ms.
- **Any gap causes gander to look at every file.** Each barrier compares the journal's current state
  against gander's saved position. Gander treats the journal as having a gap in any of these cases:

  - The journal has a different ID, which means it was deleted and recreated.
  - Its oldest record is after gander's position, which means it dropped records.
  - Its next USN is before gander's position.

  When a gap occurs, gander updates its position to the journal's next USN and looks at every file
  in every directory of the view during that same sync. A directory listing alone wouldn't be
  enough, because a missed record could be about a file's contents. A gap isn't a failed barrier, so
  gander doesn't crawl and clients don't get a fresh result.
- **A failing journal is left alone for 30 seconds before gander retries it.** A journal counts as
  failed if a control call fails, if a read doesn't advance gander's position, or if gander receives
  a record of an unknown version. This includes volumes without a journal, where the control call
  fails. Gander looks at every file once when the journal fails, and once more when it starts
  working again after recording the journal's ID and next USN. In between, a change whose event was
  wrong is missed (see ["Known limits"](#known-limits)).

  Each retry queries the next USN and performs one read from that position, because a journal can
  respond to the query and still refuse every read. A journal that keeps failing costs only those
  two calls per interval, without looking at any file. If a journal passes the retry but fails on
  its first real read afterward, the retry interval doubles each time, up to 16 minutes. Because a
  read can also fail if the journal dropped the record at gander's position or was recreated after
  the barrier queried it, the barrier queries the journal once more after a failed read. If that
  second query shows a gap, gander handles it as a gap. Otherwise, the journal counts as failed and
  is left alone.
- **Each root reads the journal for itself.** Sharing one reader across all roots on a volume would
  require shared state between roots. **Measured** on ReFS with a root of 300,000 files, as a share
  of one CPU core:

  | Activity | 1 root | 101 roots |
  | --- | --- | --- |
  | Nothing, with a waiting caller | 0.4% | 4.4% |
  | A build in another directory of the volume | under 0.1% | 2.8% |
  | 100,000 deletions or writes by another program in 5 seconds | 0.4% | 58%, while they last |
  | A build in the root itself | 7.3% | 14.3% |

  See "Known limits" for the last column.
- **Statistics and logs report the journal's state.** `WatcherStats` is in `RootStats` and in each
  `View`, and the daemon shows it in `debug-watcher-info`. The daemon also logs a warning when the
  journal becomes unusable, a line when it starts working again, and a line when the journal is
  recreated, drops records, or has a next USN before gander's position. `WatcherStats` records
  whether the journal is being read and, if not, which call failed and with which error. It counts
  how often gander lost track of the journal, broken down by reason: each of the three gap causes,
  failures, and recoveries. Gander tracks these counts because each occurrence makes one sync look
  at every file. `WatcherStats` also records the volume's file system and whether a directory
  listing returned without the file IDs that it should have.

## Merge bases

After a rebase, if a client asks what changed since its last clock, the response lists every file
the rebase touched. Often, the client only wants the files that differ from the main branch, because
it can get everything else another way, such as from a build cache. To support this, a client can
name a branch, and the daemon responds relative to the newest commit that both that branch and the
working copy contain, called their _merge base_. Watchman calls this a source control aware query.

Let M be the current merge base. The response depends on the client's merge base and clock:

| Client's merge base and clock | Response |
| --- | --- |
| No merge base, or one other than M | M, and every file that differs from M's tree. The client starts over from that tree. |
| M, and a valid clock | The changes since the clock, as usual. |
| M, and a missing or invalid clock | A fresh result with all files. |

The clock also determines whether a response is a fresh result, indicated by `is_fresh_instance`. A
response is fresh whenever watchgoose doesn't know what changed since the clock: because there is no
clock, because the clock is from another watch, or because watchgoose has lost events or forgotten a
deletion since then. As a result, the first row of the table can be fresh too, even though it only
lists the files that differ from M's tree. When that happens, the client may still know about files
from its earlier clock that no longer differ from M, and nothing in the response names them. To get
an empty file list on fresh responses, the client can set `empty_on_fresh_instance`. Every fresh
response then has no files, and watchgoose skips the comparison.

A client has to handle a response in this order:

1. If it set `empty_on_fresh_instance` and receives a fresh response, it forgets what it knows and
   has to find the files another way. To get a comparison instead, it can resend the query without
   its merge base and without `empty_on_fresh_instance`.
2. If it sent no merge base, or a different one from the commit named in the response, it starts
   from that commit's tree and applies the listed files, even if the response is fresh.
3. Otherwise, a fresh response replaces what it knows, and any other response gives the changes
   since its previous clock.

The `watchgoose-scm` crate computes which files differ. It only asks Git and jj about commits. The
files themselves come from a single snapshot of the view, which also provides the response's clock:

1. Sync, and find M.
2. Take a snapshot of the view, and list M's tree with `git ls-tree`.
3. Any path that appears only in M's tree is deleted. If a path has a different kind or a different
   executable bit than in M's tree, it counts as changed. Windows has no executable bit, so
   watchgoose doesn't compare it there. Watchgoose computes Git blob hashes for all other files and
   compares them. It keeps those hashes so the next comparison only hashes files that have changed
   since.
4. Any path that appears only in the snapshot is new. Watchgoose leaves out paths that the
   repository ignores, unless the repository tracks them.

Git could compare the files itself with `git diff` and `git ls-files`, but those are two separate
commands that read the index at different times. In a test, running `git add` between them caused
both commands to omit a new file. With one snapshot, all the files come from the same moment, and
any change after that moment gets a tick after the clock so the next query reports it.

Deciding which new files are ignored still takes two commands: `git check-ignore` applies the ignore
rules, and then `git ls-files` lists the tracked files. Suppose `x.log` is both tracked and ignored.
If both the ignore rule and `x.log`'s index entry are removed between the two commands, `x.log` is
left out, even though it was never ignored and untracked at the same time. Watchgoose will report it
once it changes. Although `git check-ignore` can inspect the index itself, doing so scans the whole
index for each path. For 5,000 paths and 50,000 tracked files, that took 2 seconds instead of 6 ms.

Each root runs at most one comparison at a time so that the next comparison can reuse the hashes it
computed. Once a comparison starts, it keeps running even if the query that triggered it stops
waiting, because the first comparison can take longer than the query's `sync_timeout`. If the
comparison stopped, the next query would start from scratch and time out at the same point. If a
query stops waiting before its comparison starts, that comparison is skipped. A comparison ends if
the watch ends, and each Git or jj command has a ten-minute time limit.

Even if a branch moves while the daemon builds the response, the response stays correct, because the
client only relies on the commit named in the response.

A query fails if Git or jj fails or if a timeout expires, and the first response of a subscription
fails in the same cases. After that first response, a subscription keeps going. Suppose the client
has merge base A, and watchgoose can't find the current merge base or can't compare files against
it. Staying on A is still valid no matter where the branch has moved, so the client receives A, a
warning, and its usual update relative to A. That update contains the changes since the client's
clock, or a fresh result if the clock isn't valid. If that update is fresh and the client set
`empty_on_fresh_instance`, it lists no files. From then on:

- The subscription checks the merge base again whenever the root announces a change, even if no file
  matches, and whenever the client flushes. There is no timer for retries. However, a subscription
  whose notifications are dropped for an asserted state can skip checking the merge base.
- As soon as checking the merge base succeeds, the client receives a message without that warning,
  even if the message lists no files. Other warnings can still appear. If the merge base is still A,
  the message carries the changes since the clock, or a fresh result with all files if the message
  is fresh. If the merge base has changed to B, the message carries every file that differs from B's
  tree. In either case, if the message is fresh and the client set `empty_on_fresh_instance`, it
  lists no files.
- A message containing only the changes from before a dropped asserted state is sent without
  checking the merge base, and keeps the warning because watchgoose can't tell whether Git or jj
  works again.

Only a Git or jj failure or an expired timeout is handled this way. If the query itself fails, the
subscription ends. If the watch has ended, the client only receives the message saying so, and any
response still being built is discarded.

Several edge cases affect what gets listed or warned about during a comparison:

- **Ignore-rule errors.** If Git can't tell whether some files are ignored, watchgoose lists all
  ignored files and adds a warning to the response. This happens when Git can't read a `.gitignore`
  or when a directory has just become a symlink.
- **Unreadable, changed, or hanging files.** If a file can't be read or has changed since the
  snapshot, it counts as different. For unreadable files, the response includes a warning. If
  reading a file never finishes, for example on a network file system whose server is gone, no later
  comparison for that root starts, and each query with a new merge base fails after its
  `sync_timeout`.
- **Submodules and nested repositories.** Watchgoose compares files in a submodule against the
  commit named in M's tree. If the submodule's repository doesn't have that commit, watchgoose lists
  all files in the submodule and warns that files deleted there are missing from the response. If
  Git fails for any other reason, the query fails. Suppose a submodule isn't checked out, such as
  after `git submodule deinit sub` empties `sub`, and a program writes a file there. Watchgoose
  lists that file even if it is ignored, such as `sub/x.log`, because without the submodule's
  repository watchgoose can't read its commit, and that commit may contain the file. Watchgoose also
  lists the files of any other repository inside the root, unless the outer repository ignores its
  directory.
- **`.git` entries inside and above the root.** A `.git` entry only makes a directory a repository
  if Git would use it. For example, an empty directory named `.git` has no effect, though it is
  never listed itself because Git can't track that name. Above the root, Git stops at a file named
  `.git` that doesn't name a repository, such as after a worktree's repository is moved. A query
  with a merge base then fails and names that file.
- **Unreadable `.jj` directories.** If watchgoose can't tell whether a directory inside the root has
  a jj repository, for example because its `.jj` can't be read, watchgoose treats the directory as a
  nested repository and lists its files. The response can include extra files, but no file is
  missing. It also includes a warning with the count of those directories, plus the path and error
  of the first one. The next comparison looks at those directories again. This fallback doesn't
  apply to the repository that the root itself belongs to. If that repository can't be read, the
  query fails.

## Watching a single file

Gander can also watch a single path, such as a settings file. It watches whatever a program would
get by opening that path, so it follows symlinks and notices when a save renames a new file into
place. Nothing has to exist at the path yet. None of the directory-watching code is used for this.

**A `stat` of the whole path gives the state, and events only make it faster.**

- Whatever the path currently leads to after following symlinks, whether a file, a directory, or
  nothing, is its _target_.
- One `stat` of the path, together with the steps below that set up the watches, is a _look_. Each
  query performs a look of its own.
- An event reporting that the target was written is a _write event_. Any other event is a hint that
  only triggers a look.
- A look triggered only by time passing is a _check of the file_.

### File watch guarantees

- **F1, up-to-date state.** The state is what `stat` returned at one moment during the query, even
  after lost events. On a network file system, it is what this machine's cache says.
- **F2, changes.** A result since clock `c` says "changed" if, after `c`, either a look found a
  different state from the previous look or a write event arrived for the target.
- **F3, no lost writes.** Suppose a write finished before a query started. That query reports
  "changed", or an earlier query that ended after the write began already reported it. If the target
  wasn't watched the whole time, the outcome depends on its timestamps at the previous look. If its
  ctime or mtime was less than two seconds old, an identical `stat` still counts as changed.
  Otherwise, a write that leaves the metadata unchanged is missed, and the result indicates that
  this could have happened.
- **F4, convergence.** Nothing that went wrong earlier makes a later state wrong.
- **F5, visible failure.** "Missing" means nothing is there. If gander can't find out, for example
  because of a missing permission, the state is the error.
- **W1, a subscription wakes up.** When both the target and the final component of the path are
  watched, the preceding result has `Notice::EventDriven`, and writing the target or creating,
  deleting, or replacing that final component is normally reported immediately. If either the target
  or that component isn't watched, the preceding result has `Notice::AtNextCheck` instead. Every
  other lasting change is reported after the next check of the file, under either `Notice` value.
- **W2, no false alarms.** Changes to other files in the directory are never reported. Lost events
  and the rule for recent timestamps can still cause a report without a change.

### Watched paths

| | Linux | illumos | macOS | Windows |
| --- | --- | --- | --- | --- |
| The target | yes | yes | yes (assumed) | no |
| The last name, if it's a symlink | no | yes | yes (assumed) | no |
| The last directory that exists | yes | yes | while a name is missing | no |
| Time between checks of the file | 10 s | 10 s | 10 s | 2 s |

- **On Linux,** gander needs no inotify watch on the symlink itself, because events on its directory
  include the entry name. For the same reason, activity on other files in a busy directory causes no
  system calls. Reading each event immediately is expensive, though. In measurements where another
  process created files as fast as it could, immediate reads used 46% of a core, and 88% when that
  process wrote to the watched file. Pausing 10 ms between reads reduced those numbers to 5% and
  0.1%. So gander pauses for 10 milliseconds after each read that finds events, and each read takes
  everything that is waiting.
- **On macOS,** a directory's kqueue note doesn't say which name changed, so watching the directory
  would trigger a look for every new file created there. Instead, gander relies on the kernel
  posting a note to the target and the symlink when they are replaced, and a note for each write.
  **Nobody has measured either yet.** If replacing a file doesn't post a note on it, each save by
  `rename` is noticed only at the next check of the file, even though the result says `EventDriven`.
- **On illumos,** relying only on the target and symlink isn't enough. In measurements on ZFS where
  a program saved a file with `unlink` and `open`, a look right after the event still saw the old
  file in 130 of 40,000 rounds, and in 128 of those rounds no further event arrived from the file's
  new association. The directory always generated an event. Gander also keeps some of the event
  port's slots free and asks the kernel for failed allocations, the same safeguards used for
  directory watches.
- **On Windows,** gander doesn't use events for single files yet. Keeping a file handle open would
  prevent the directories above the file from being renamed.

When nobody is waiting for any file, gander doesn't read the event queue, and events don't wake it
up. The next query reads whatever is waiting. If the queue has overflowed by then, every watched
file counts as changed.

Checks of the file run only while somebody is waiting, and a single timer serves all files. The
reason for these checks isn't that events can fail. They are the only mechanism that detects changes
gander leaves out on purpose: a symlink in the middle of the path that now points elsewhere, a
directory further up that was renamed or mounted over, and a dangling symlink's missing target.

### File inspection

1. The task that owns all file watches reads the waiting events and then starts the look.
2. The look opens the entries listed in the table above, and the task watches them while keeping
   the old watches.
3. If a name is missing, the look looks up that name again, because it could have appeared just
   before its directory was watched. Calling `stat` on the whole path wouldn't show that if a
   later name is missing too.
4. The look calls `stat`. If the path leads to something other than what is watched, the look goes
   back to step 2, but only once.
5. The task publishes the result and releases the old watches.

If the target existed before, is missing now, and nothing will report when it returns, gander looks
once more after 100 milliseconds, as long as a caller is waiting. No other look triggers a
follow-up look. For each file, looks triggered by events are at least 100 milliseconds apart, even
if the settle time is shorter. Once the path has moved on to a new target, a write to the old
target doesn't count as a change to the new one.

### Known limits of file watches

- On Linux, all watched files of a `Gander` share one inotify instance, while each directory from
  `watch_entries` has its own. Each instance counts against the user's
  `fs.inotify.max_user_instances` limit.
- A file that appears and disappears between two looks isn't reported. If nothing was at the path
  at both looks, the next result indicates that a change may have been missed, provided an event
  arrived that was for that name or could have been. If the path briefly led somewhere else and
  then back to the same unchanged file, no result reports that.
- Without events, a write is often reported a second time at the next check of the file because of
  the rule for recent timestamps. On Windows, that is the normal case.
- A file that is written continuously never settles. After its first result, a subscription with a
  settle time reports nothing until the writing stops.
- If a symlink's target is saved by calling `unlink` and creating a new file, a look can fall
  between the two and report the file as missing. Gander looks once more after 100 milliseconds.
  If the new file appears later than that, it is reported only after the next check of the file,
  because nothing watches the target's directory.
- If a look hangs, for example on a dead network file system, later queries for that file hang
  too. The hanging look also holds one thread of Tokio's blocking pool, and dropping the runtime
  waits for it.
- At most 128 looks run concurrently, so hanging looks can't take all the threads that syncs need.
  Each path uses at most one of those 128 looks, even if it is watched several times or its watch
  has ended while the look hangs. Later queries wait for a look of their own. As a result, if 128
  different paths are on a file system that has stopped responding and callers query all of them,
  looks at files on other file systems wait too. A caller that gives up also gives up its place
  among those waiting.
- If a network server's system clock is ahead of this machine's by some time, a changed file is
  reported again at each check of the file for that long.
- On illumos, a write that was already running when a watch was created may generate no event. The
  next check of the file finds it if the metadata differs.
- The file-watch task iterates over all watched files each time it has work to do. On Linux, with
  nothing changing, waiting on 1,000 files measured 0.6% of a core, and waiting on 10,000 files
  measured 3%.
- If another file system with the same inode numbers and timestamps is mounted over the path,
  gander doesn't notice.

The simulator tests single-file watches with a simulated kernel of its own for each operating
system. It runs every sequence of three changes from a small set, placing the second change before
each system call of a look, and also runs random sequences.

## Known limits

Most of these limits are properties of the operating systems. `Crawl` finds most of these changes
because it inspects the metadata of every path, but it can't detect a change in these cases:

- The metadata visible on this machine is out of date, which can happen on network file systems.
- The metadata matches what gander already recorded. That happens if a file system is replaced by
  another one with the same inode numbers, sizes, and timestamps and the operating system doesn't
  report the replacement (see the macOS, illumos, and older-Linux items below). It can also happen
  when a `zfs rollback` restores a file with the same size and timestamps after the system clock
  was set back in between, or when a program writes to a file through `mmap` and the system hasn't
  updated its timestamps yet.

The daemon has [a setting](watchman-compatibility.md#uncovered-paths-p1-and-p3)
that makes every query use `Crawl`.

Changes to uncovered paths can be reported late to callers that wait, and those under the exception
in P1 can also be late for queries, as described above. Because each result counts uncovered paths,
most of that behavior isn't repeated here. However, looking at uncovered paths doesn't help if
another process swaps an uncovered directory for a different one while gander is looking at a file
below it and swaps it back right afterward. Gander then records the wrong file's state. If the
file's own directory is covered, neither a query nor a check looks at the file again because
nothing changed in that directory, so the wrong state stays in the view until something happens to
the file or a query uses `Crawl`.

The following changes are missed with no indication on all operating systems:

- A path that appears and disappears between two syncs isn't reported if no event names it and
  gander didn't already remember it from before. This happens in the following cases:
  - Its directory was moved in and out as a whole. The events only name the directory, so gander
    reports paths it already remembers there, but not names it has never seen or has forgotten.
  - On Linux, its directory was newly created or renamed since the last sync. The kernel only names
    entries inside directories that gander was already watching, though the directory itself is
    reported.
  - On Linux, gander lost its inotify watch on the directory while the path came and went because a
    `stat` of the directory failed or the kernel refused to watch it. The directory itself is
    reported.
  - On illumos, or on macOS when only a kqueue note reported the change, the operating system
    reports that a directory changed without naming which entry changed. On illumos, even a deleted
    file that gander still has a tombstone for isn't reported if it comes back and disappears again
    between syncs, unless its directory was itself renamed or deleted.
  - On Windows, another file was renamed over the path, with a different spelling of its name, such
    as `README` over `readme`. NTFS sometimes generates no event saying the old spelling is gone.
    This only matters if gander didn't have the path in its view, for example because it couldn't
    list the directory. A client that found `readme` itself and doesn't list reported directories
    then keeps `readme`, even though gander reports the directory and `README`.
- Writes through `mmap` generate no events. On Linux, gander looks at the file again when it is
  closed.
- On network file systems, gander sees only this machine's cache, which can lag by a few seconds.
  Because timestamps come from the server's system clock, gander's check for recent changes isn't
  reliable either.
- If an uncovered directory is moved away and back between two syncs, a query or check sees that
  the directory's metadata changed, while the files below it look unchanged. A
  [client that looks at the disk](#disk-reading-clients) and found those files missing in the
  meantime isn't told to look again.
- The directory at the root's path must stay the same between syncs too. If the root or a directory
  above it is moved away and back, gander can miss both moves. For example, a
  [client that looks at the disk](#disk-reading-clients) might look for `src/lib.rs` while the root
  is away and record that it is gone, or record a file from another directory that temporarily took
  the root's place. The next response can still omit `src/lib.rs`, even with `Crawl`, because the
  file hasn't changed as far as gander can see. A client that knows the root was gone or replaced
  has to discard its clock and walk the tree again.
- When a client uses the daemon and something is mounted inside the root after `watch`, only one of
  the two processes might see the mount, for example if one runs in a sandbox. The client then gets
  responses about files it doesn't see, because `watch` only compares what is mounted at the time
  it runs.
- If the system clock is set back while a sync is running, gander only notices the setback when the
  sync finishes. The sync then reports each file that could have been written again with the same
  timestamps, even if it hasn't changed. If a name was added to or removed from a directory whose
  timestamps look the same, and no event reports that, it's missing until the next sync that looks
  at the directory.
- If the system clock moves forward and then back again between two syncs, gander never sees the
  later time. A client that read that later time and asks for changes since then can miss changes
  until the system clock passes it again. The same holds if a client read the system clock before
  the watch started and the system clock was set back before the watch started too.
- If the system clock moves back and then forward again between two syncs, gander doesn't notice. A
  file written in between can end up with the same timestamps as before, and gander misses the
  write if no event reports it. A system clock that runs fast enough to catch up before the next
  sync has the same effect.

On all operating systems, gander can also report an unchanged path repeatedly. No change is missed,
and the repeated reports stop once their cause does:

- After a file is saved, a matching trigger can run again at the next check and a subscription can
  report the file again. This happens if gander last looked at the file within about two seconds of
  the save and another sync then looks at it without an event (see "Recently changed files"). A
  query does that if the file is uncovered or if the query crawls, even an hour later. Because the
  check looks at the file too, later queries trust it. If the previous check was long ago, the next
  check runs right after the save while the file is still too new to trust, so the following check
  can produce one more report. If a file server's system clock is ahead of this machine's, the file
  is reported after every check until this machine's system clock is two seconds past the file's
  ctime.
- A file system can have a broken directory whose listing keeps returning a name that `stat` says
  doesn't exist. Gander records that path as unreadable, and every query and check reports it as
  changed. As a result, a wait doesn't end while queries arrive more often than its settle time,
  and a trigger that matches the path and whose command runs a query keeps starting itself.

On all operating systems, creating and deleting many temporary files invalidates old clocks. Every
file that comes and goes gets a tombstone, and gander keeps at most as many tombstones as there are
paths in the tree, with a minimum of 10,000. If a build creates and deletes more files than that
between two queries, the second query returns a fresh result with the whole tree. No change is
missed, but a client such as jj then walks the whole tree too. Hiding the contents of the build
directory prevents this.

On illumos:

- An association ends when it fires, and gander creates a new one during the next sync. If a
  directory is moved away in between and put back before gander looks, no event names it. A
  [client](#disk-reading-clients) can look on disk at that moment, for example because another
  query started the sync. If it finds the directory missing, it won't be told to look at the files
  in it again. The same can happen if the directory is moved right while gander creates the
  association. Detecting this would require reporting everything below a directory whenever any
  name in it changes. In a simulated tree of 100 directories and 2,000 files, adding one new file
  in the root would then cost 2,305 `stat` calls instead of 105.
- A `zfs rollback` brings back old timestamps as well as old contents. If a file changed since
  gander last read it and a [client](#disk-reading-clients) saw that change, the file can look
  unchanged to gander after the rollback, so gander tells the client to look again only if there
  was an event for the change. The same applies to a directory in which a file came and went.
- Calling `ftruncate` to change a file to a non-zero size generates no event. Most programs also
  write to the file, and writes are reported.
- A single system call that takes more than 30 seconds and started before gander first watched its
  file can be missed.
- If the system clock is set back and then forward again between two syncs, gander doesn't notice
  and can miss files created in between. A system clock that runs fast enough to catch up has the
  same effect. Gander can also miss a new file until the next sync if another program is in the
  middle of setting the directory's mtime to a future time and that system call hasn't finished
  yet.
- If a program tries to unmount a busy file system right while gander checks an association on it,
  the kernel ends the associations one after another. If gander checks each of them at the moment
  the kernel is about to deliver its event, gander sees no sign of the unmount attempt and stops
  receiving events for those paths. This is likely to matter only when a single path is watched on
  that file system, for example when an empty file system is mounted below the root. The same
  happens if a program tries to mount something over a directory and the mount fails.
- Something can be mounted over a watched directory and unmounted again between two syncs. If the
  event for it is lost and nothing else shows it, gander finds the same directory as before and
  stops receiving events for later changes to it. That requires either an event port with no free
  slot or gander removing the association at the moment the kernel ends it.
- A path isn't watched if the event port is full or if it is a file with more than eight hard
  links. Gander then can't tell that a file system there was replaced by one with the same inode
  numbers, sizes, and timestamps, and a [client](#disk-reading-clients) that looked there in
  between isn't told to look again. The same is true if the event for the replacement is lost and
  nothing else shows it.

On Linux:

- The kernel signals that something was mounted or unmounted, but not what. If a file system is
  mounted and unmounted again before gander reads the mount table, the table looks unchanged, so a
  [client](#disk-reading-clients) that looked at the files on it isn't told to look there again.
- We haven't tested what happens when a mounted ZFS file system is rolled back or replaced with
  `zfs receive -F`. If the kernel generates no events for that, gander doesn't notice until a query
  crawls.
- A program can create an unnamed file with `O_TMPFILE`, give it a name with `linkat`, and keep
  writing through the same file descriptor. Because the kernel generates no event with the new name
  for those writes and nothing distinguishes the file from an ordinary new file, gander misses the
  writes until something else happens to the file or a query uses `Crawl`.
- On Linux before version 5.8, or in a sandbox that blocks `statx`, gander can't tell which mount
  a path is on. If a directory above a mount point is renamed, or if a file system is mounted
  briefly during a query, gander can miss changes at and below the mount point. `Crawl` finds the
  changes that alter metadata.

With the daemon, on every system:

- A file can come and go directly in the root without an event that names it. That happens on
  illumos, when the root isn't watched or was just created, or when its file system generates no
  events. Query responses, triggers, and subscriptions without `watchgoose_directory_changes` don't
  indicate this. If jj looked at the file in the meantime, it can keep it until something else
  happens at that path or gander returns a fresh result. The same applies to the directory named by
  a query's `relative_root`.

On macOS:

- On a case-insensitive volume, a program can move a directory using a different spelling than the
  one gander knows. If it is moved in and out that way, the tombstones gander remembers inside that
  directory aren't reported again.
- If gander has nowhere to place its cookie files on the root's volume, for example because the
  volume is read-only or the root is the whole volume, the whole tree is uncovered, so the watch is
  refused unless `FullCrawls::Allow` is set.
- A write event can be late, and until it arrives a query without `Crawl` can miss the write with
  no indication of it. The same applies to changes to a file's mode or owner. For names that are
  created, deleted, renamed, or replaced, this only happens in directories that aren't registered.
  ["macOS"](#macos-fsevents) above says how late events can be.
- If a program runs out of file descriptors at the moment gander starts watching a root, macOS can
  close the program's descriptor 0, which is normally standard input. Gander checks beforehand that
  enough descriptors are free, but another thread can take them in between (`fsevents-closes-stdin`
  in [platform defects](platform-defects.md#macos)).
- Gander can't watch a root whose path is 1,024 bytes or longer in the decomposed form that macOS
  converts paths to. `watch` fails with "File name too long", because FSEvents would otherwise
  close the program's descriptor 0.
- Writes to a file that is held open generate no event until it is closed, even after `fsync`, so
  a log file that stays open looks as if it never changes. If the file has or previously had
  several hard links, there can be no event at all.
- If a volume at, above, or below the root is replaced by another one with the same inode numbers,
  sizes, and timestamps, gander only detects it from an event or from a kqueue note on a registered
  directory on the old volume. Until one of those arrives, even `Crawl` doesn't notice that the
  contents differ. If no such directory was registered and the event is dropped, gander crawls,
  sees the same metadata, and misses the change until something happens to the files.

On every operating system, the view's metadata for an unopened directory can be out of date. On
illumos and macOS, that can include its inode number if something is mounted on it or unmounted
from it:

- On illumos, the mount or unmount event only goes to watchers of the directory itself, and gander
  doesn't watch unopened directories. The mount table's timestamp changes too, but gander responds
  by looking only at the paths it watches.
- On macOS, gander looks at every registered directory after a mount or unmount, and an unopened
  directory isn't registered. Gander still finds the change if its parent directory is registered
  and receives a kqueue note, or if FSEvents reports it. Both normally happen, but gander doesn't
  rely on them.

The next `Crawl` finds the change.

On Linux and macOS:

- Events only name the hard link that was used. If a file gets a second hard link that gander never
  sees, writes made through that hard link are missed. A hard link goes unseen if it is outside the
  root, is in an unopened or unreadable directory, is deleted before gander looks, or has metadata
  that gander can't read. Even after that link is deleted, a program that still has the file open
  through it can keep writing to the file. Creating or deleting such a hard link also changes the
  file's link count and ctime, which gander doesn't notice either, so `PathState::matches` keeps
  returning false for the file until it changes again or until `Crawl` or `look_again` makes gander
  look at it.
- If a program has a file open through a name that is later deleted, and the file is then renamed
  while having only one hard link, gander forgets that it had several hard links and misses the
  program's writes. The same happens if the file was unreadable for a while or was absent from its
  path during a sync.

On Windows:

- Gander can't watch a root on FAT32, exFAT, or any other file system that doesn't support querying
  file IDs. Gander needs a file ID for every file, so `watch` fails with an error naming the file
  system. Most USB sticks and SD cards use FAT32 or exFAT.
- Writing to a file that is held open generates no event until the file is closed or flushed. On
  NTFS, writing through a memory mapping generates no event at all, and a stat of the file can stay
  out of date for many seconds after it is closed.
- Events only name the hard link that was used. If a file gets a second hard link outside the root,
  or one that comes and goes between two syncs, writes through that hard link are missed.
- A file's change time (`ctime`) can be out of date because no event type reports `ctime` changes
  by themselves. Any change that updates only `ctime` goes unnoticed until something else happens
  to the file. On NTFS, writing zero bytes to an already empty file does this. The contents, size,
  and mtime in the view stay right.
- A write that leaves a file's size and timestamps unchanged is detected only from its event. Such
  a write can happen after a write through a memory mapping, where a stat can be out of date for
  many seconds. Gander misses such a write in these cases:
  - Events were lost before gander read that event, so gander crawls and compares metadata, which
    is unchanged.
  - The file has another hard link in the root. Because the event names only the hard link that was
    used, gander relies on changed metadata to find the other names.
- On ReFS, renaming a directory in a way that only changes its case sometimes generates no event
  until something else changes below the root. Until then, results keep the old spelling.
- A change in a directory that is being renamed can have an event with the directory's old path, or
  no event at all. Gander finds it through the volume's change journal (see
  ["The change journal"](#the-change-journal)). If the volume has no journal or gander can't read
  it, the change is missed until something else makes gander look at the file, and checks don't
  find a changed file. `WatcherStats` reports whether gander is reading the journal. A replaced
  file is still found on NTFS and ReFS by its file ID in the directory's listing, because the
  directory's own event has the right path. The root has no event of its own, so a replacement
  directly in the root is found instead because it updates the root's mtime, and every sync stats
  the root and lists it when its mtime has changed. A write or attribute change doesn't update the
  root's mtime. We measured renaming the root itself away and back while a file directly in it
  changed, without a journal: every change had an event and the view was right in all 35,371 rounds
  on NTFS where both calls worked, for a write, a create, a delete, a hard link, an attribute
  change, and three kinds of renames. We also measured renaming over another spelling of the same
  name without a journal. On NTFS, with the journal unavailable to gander, the view was right in
  all 18,121 rounds, including 627 rounds that had an event with the old path. On ReFS, the view
  was right in all 7,616 rounds, including 5,358 rounds that had an old-path event, though nobody
  checked that the volume had no journal for the whole run.
- After a gap in the journal, or while the journal can't be read, a file counts as changed only if
  its metadata differs. As a result, gander misses a write whose event had a wrong path and that
  left the file's size and timestamps unchanged.
- Every root reads its volume's entire journal, so every root reads every record. With about 100
  roots on one volume, another program making 100,000 changes in a few seconds costs about half a
  core for as long as it runs. A build running beside them cost under 3% of a core.
- On file systems other than NTFS and ReFS, directory listings have no file IDs, so a file replaced
  without a usable event is found only through the journal.
- On ReFS, when the last file handle to a deleted file is closed, the directory where the file was
  created gets new timestamps, wherever the file was when it was deleted. No event reports this and
  the journal record for that moment names no directory, so results keep that directory's old
  timestamps until the next check lists it. Only a program that keeps a file handle open while the
  file is deleted causes this. Because of it, a check can report directories whose only change is
  their timestamps long after the last real change: for example, some seconds after a build, we
  observed a waiting caller receive 270 such directories at the same time, and no files.
- On ReFS, a rename over a symlink that fails because its source was deleted in the meantime can
  turn the symlink into an empty regular file. Its file ID and timestamps stay the same, no event
  arrives, and directory listings still report it as a symlink until a program opens it. Results
  report it as a symlink until then.
- On ReFS, deleting a file or directory while another file handle to it is open generates no event.
  Gander finds it through the volume's change journal (see
  ["Silent deletions on ReFS"](#silent-deletions-on-refs)). If the journal can't be used, the name
  stays in results until the next check, except in these cases:
  - A deletion directly in the root is found by the next sync, because every sync stats the root
    and lists it when its mtime has changed. That fails if the deletion falls within the same
    timestamp granularity as the last change in the root.
  - A deletion deeper down is found by the next sync if an event for its directory is still unread,
    for example because something else changed there since the last sync.
- If a file's or directory's short name is changed or removed while events using it are still
  unread and the journal can't be read, those events are lost. For a file, that loses a write. For
  a directory, it also loses every change to names below it, so the view can stay wrong until a
  `Crawl`. A program has to ask explicitly for such a short-name change, and ordinary use doesn't
  do it.
- If a program writes to a file through its short name and the file is deleted or renamed while the
  next query runs, that query's result can omit the file. This happens if gander lists the
  directory before the deletion or rename, looks for the short name afterward, and can't read the
  journal. The next result includes the file, because the deletion or rename has its own event.
- Writing to a file that a program opened by its file ID rather than by a name generates no event
  with the file's name.
- A file that gander never saw and that is deleted through its short name, or below a directory's
  short name, is reported under the event's path and through its directory, not under its long
  path. A client that listed the directory itself in between and doesn't list reported directories
  keeps the file.
- No directory above the root can be renamed while the root is watched, because gander holds the
  root open. The root itself can be renamed, and Windows generates no event for that on the root's
  file handle. Every sync looks up the root's path again, but if the original directory is already
  back, gander can miss both renames.
- Windows supports both an older form of delete and a newer form with POSIX semantics. With the
  older form, a file that another program still has open stays listed until that program closes it
  and can't be opened in the meantime, so gander reports it as unreadable if it looks at it then.
  If the delete is canceled, no event reports that, and the file stays unreadable for subscriptions
  until the next query or check. With the newer form, the name is gone immediately. If the root
  itself is deleted with the older form, gander's own file handles on it count too. Until they are
  closed, nothing can be created at the root's path, and every attempt to look at the path or
  through those handles fails with "delete pending".
- A directory with a reparse point that isn't a link shows as unreadable, and nothing below it is
  in the view. A root that is such a directory can't be watched. OneDrive and ProjFS create such
  directories. Gander opens files without their drivers' help, and nobody has measured what it
  finds there. Windows can also omit a reparse point from what a program sees, in which case gander
  lists the directory like any other. We only measured this with hand-made tags
  (`windows-reparse-lookup` in the platform investigations).
- A FIFO or socket created by WSL appears as a regular file.
- When gander looks at directories, that generates events itself. If one sync looks at very many
  directories with long paths, those events could overflow the buffer and cause the next sync to
  crawl. This hasn't been measured.
- If more than 32 clients connect to the daemon's named pipe at the same time, the others find it
  busy. `watchgoose` retries, but jj doesn't and walks the whole tree itself.
- The daemon starts each trigger's command suspended and resumes it once it can be stopped together
  with any processes it starts. If the daemon is killed in between, the suspended process stays
  around until someone terminates it.
- jj can't use a repository whose directory has a name such as `name.` or `nul`. Windows only
  finds such a directory when its path starts with `\\?\`, and the `watchman_client` crate used by
  jj strips that prefix. If a directory named `name` exists, jj would then watch `name` instead.

Gander also has an internal limit: one watch can hold 2^32 paths, including tombstones. If a tree
needs more, the root crashes and queries fail with an error. They never return a result with paths
missing.

Responses relative to a merge base have these limits:

- Whether a file is ignored is decided only when files are compared. A file that was left out isn't
  reported until it changes, even if the ignore rules change or `git add -f` makes Git track it. If
  an ignored file changes later, it is reported.
- Files stored in a different form than on disk are always listed, for example when Git LFS is used
  or when Git converts line endings.
- When `core.symlinks` is false, Git checks out symlinks as ordinary files, and those files are
  always listed too.
- A subscription checks for a new merge base when something in the root has changed, but a
  subscription whose notifications are dropped for an asserted state can skip that check. If only a
  branch moves and nothing gander watches shows it, the subscription detects it later. That happens
  after `git push`, `git branch -f`, and `git update-ref`, because they only modify files below
  `.git/refs` and `.git/logs`, which are unopened directories. In a Git worktree, all branches live
  outside the root. The same delay happens if Git or jj failed for a subscription and later works
  again without a change in the root. A query always checks for a new merge base.
- If Git tracks a complete jj repository, for example as test data, and the merge base doesn't have
  it, its `.jj` directory isn't listed. A `.jj` directory that only looks like one is listed.
- Running `jj file track` on an ignored file takes effect only with the next jj command.
- If a tracked directory is replaced by an ignored file with the same name, that file is listed
  until the deletion of the directory's files is in Git's index, even though `git status` shows it
  as ignored. In a jj repository without a `.git` directory, the file is listed until the next jj
  command. In a colocated repository, which has both a `.jj` and a `.git` directory, the file is
  listed until the deletion is in the parent of the working-copy commit, for example after
  `jj commit`, because jj only puts it in Git's index then.

## Testing

Gander's platform logic covers watch descriptor bookkeeping, re-arming event ports, and the cookie
protocol. It is written against small traits that are implemented both for the real operating system
and by a _simulated kernel_ with an in-memory file system and models of inotify, event ports,
FSEvents, kqueue, and Windows directory changes. Because of this split, the platform logic for all
four operating systems is tested on each of them.

- **Interleaving.** The simulated kernel treats each trait method as a single step and can run a
  file system change before any call that gander makes, even though a real implementation may need
  several system calls for that method. It can also make a change visible to gander some calls
  before reporting the event, matching real kernel behavior. Repeating the same choices always
  produces the same run.
- **Exhaustive checking.** On small directory trees, the tests run every sequence of up to two
  changes from a fixed list at every interleaving point across models of all four operating systems.
  For Windows, they run on NTFS with and without a change journal, on NTFS with short names, and on
  ReFS, which doesn't report every deletion. Queue overflows, coarse timestamps, a journal that
  loses records, and most failed calls are left to the random tests.
- **Random checking.** The random tests generate longer runs and shrink them. These runs include
  queue overflows, failed system calls, watch limits, coarse timestamps, mounts, network file
  systems, late or merged events, and writes to files that were opened through a name that no longer
  exists. Some runs also include a hidden directory, a system clock that is set back, or a second
  root in the same process. A test checks that enough of the generated changes race with a sync.

The tests check sync behavior, scheduling, and each operating system's bookkeeping against these
invariants:

- **Readers during a sync.** In each simulated sync, a caller reads the view after the sync has
  collected its hints and before it modifies anything, and files can also change at that point. The
  reader's clock must still produce the right deltas in later queries.
- **Queries and checks.** After a `Crawl` or a check, the whole view must be right. After a `Normal`
  query, a path may be out of date only if it or the directory that contains it is uncovered because
  of a platform defect, and the next check must find it. With `Events`, the same applies to all
  uncovered paths. The test keeps its own list of the reasons that a query looks at, so a bug in
  gander's list shows up.
- **Check scheduling bounds.** The tests of `Schedule` run random jobs lasting up to 5 minutes with
  waits, failures, lost events, and queries that never stop arriving. No change may wait longer than
  `B`, and checks must stay within their limit on CPU time. A test of the root's task checks the
  same bounds using simulated time and requests that never stop.
- **Reasons to look.** For every path that a query stats or lists, there must be a hint or a change
  for that path, or the path must be uncovered by the operating system's design. A query that looks
  at anything else fails the test. When none of these apply, a query must make exactly one `stat`
  call and must not list anything. On illumos, it must make four `stat` calls if the root's
  association settles during the query, and three if the root's association was due to settle but
  the kernel no longer had it. Because this check allows a stat of any file in a listed directory,
  another test counts the calls for one new file next to 5 old ones and next to 50 old ones.
- **Reasons to crawl.** A crawl masks any lost hint, so whenever a barrier fails or hints are
  dropped because there are too many, the simulated kernel must have had a reason for it, such as an
  overflow.
- **Late events on macOS.** In some rounds, a cookie overtakes events that are already queued, and
  the simulated FSEvents knows which events those are. Only the changes those events are about may
  be missing from the result, and even then every name in a registered directory and the file each
  name leads to must be right. In other runs, some events never arrive at all, and a `Crawl` must
  find every change.
- **Failed calls.** What a sync is allowed to get wrong depends on the calls that actually failed
  in it, not on the failures the test had planned. Only paths where a call failed may be wrong, and
  a sync may fail only if a call for the root failed.
- **Notes against the file system.** After each simulated sync, every registered directory is
  compared with the file system: its metadata, its names, and which file each name leads to. If
  anything differs, a hint or a note that reaches it must be waiting. The next check must look at
  every unregistered directory. On macOS, a stress test also checks that the real kernel posts a
  note for every change to a registered directory while threads modify more than 600 directories.
- **inotify watches against the file system.** After each simulated query on Linux in which nothing
  changed or failed, every directory whose names the next check doesn't compare must have an inotify
  watch.
- **Associations against the file system.** After each simulated sync on illumos, every path that
  the next check doesn't look at must have an association with the file currently at that path. The
  simulated kernel can run out of memory, have no free slot in the port, or leave a removal only
  half done.
- **Open files.** The simulated macOS counts the file descriptors that are actually open across all
  roots together. With as few as two left, a sync must still work.
- **Files held open.** The simulated macOS reports a write only when the file is closed. Until then,
  other queries may miss the write, while `Crawl` must find it. Once the file is closed, the next
  sync must be right.

Other tests exercise concurrency, lifecycle edge cases, and real kernels:

- **Requests in any order.** The root's task runs on the simulated kernel with simulated time.
  Callers ask for syncs and waits, change files, leave, and end the watch in random orders, while
  the test decides when each sync ends. Every caller must get one result, in time, containing every
  change it can expect.
- **Drop and shutdown order.** Watches, handles, and calls are started and dropped in random orders,
  the callback is held or panics, and the runtime shuts down. One test runs this on a single thread
  with paused time, so any call that would never return fails immediately and can be shrunk. Another
  test, which runs only on Linux, does the same with real threads and several runtimes. Every call
  must return, and any error must be one that can happen at that moment. In the single-threaded
  test, the callback must also never run after `unwatch` has returned.
- **Conformance.** The same random changes are made to real files and to simulated ones, and every
  event that the simulated kernel generates must also come from the real kernel, which may generate
  more. This checks that the simulated tests don't depend on an event that a real kernel doesn't
  generate. On Linux, this test doesn't mount anything, so it doesn't check the mount model. On
  Windows, it doesn't cover files that are held open, because Windows reports a deleted file only
  when its last handle is closed, which the model doesn't simulate.
- **Stress.** On each operating system, threads modify a real directory tree while queries run.
  Every query's deltas are folded together, and at each quiet point the result is compared with an
  independent walk of the tree. 
  - **Linux:** the queries use `Normal`.
  - **macOS:** the queries use `Crawl`, because `Normal` can miss a change. Another run uses
    `Normal` and compares directory entry names and which file each name leads to, but not file
    metadata.
  - **illumos:** the queries use `Crawl`. The test runs only if `WATCHGOOSE_TEST_DIR` is set, which should point to a directory
    on ZFS.
  - **Windows:** the queries use `Normal` if the volume's change journal can be read, and `Crawl`
    otherwise. The test runs on NTFS, and on other volumes only if `WATCHGOOSE_TEST_ALL_VOLUMES` is
    set.

Several tests check gander's contract from a caller's point of view:

- **Records against the whole history.** What the view says about earlier clocks is compared with a
  list of everything a caller could have seen. The view must never rule out a state that a caller
  can hold. It must not report the same deletion twice, but if a path came back for a while, its
  second deletion must be reported.
- **Required paths in results.** The simulator records each change that gander has a sign of, such
  as an event or a journal record, along with the path it is about. The next result must list that
  path even if the path came and went, changed again during the sync, or hints are dropped later.
  Mounts and rollbacks are left out. In some random runs, one such change arrives before a sync, and
  while the sync runs, about as many files are created as gander keeps hints for.
- **Clients reading the disk.** After each simulated sync, four clients inspect the simulated files,
  with other changes running before each of their system calls. A client can also crash, keep its
  old clock, or keep looking while the next sync runs. In the end, each client must know what is on
  disk. Two clients follow every rule in "Client requirements": one queries, and the other only
  receives messages, like a subscriber. A third client doesn't list directories, and the fourth
  follows jj's behavior. Those two may keep a name that no longer exists, but only if no event had
  that name. Known limits are the only other reason the test accepts a mismatch. Each such exception
  is called an _excuse_. For each client, the test records which paths a limit applies to, based on
  what happened to the simulated files. Gander's view and results can only remove such an excuse,
  never add one, and once a client looks at that path again, it must be right.
- **Excuses.** Where a known limit allows a result to be wrong about a file, the excuse applies only
  to that exact file. A new file with the same inode number doesn't get it. A test also counts how
  many paths are excused in the random runs, so an excuse that applies more broadly than its limit
  shows up.

Finally, separate tests check the view, the store, daemon features, and the test suite itself:

- **Reference model for the view.** Because the view is one compact tree with subtle rules for
  ticks, tombstones, and unreadable directories, a test applies the same random changes to it and to
  a simple reference built from maps with full paths. After each change, it compares everything a
  caller can see.
- **Clients of the daemon.** Three clients connected to one root send random commands: queries with
  clocks, named cursors, and times; subscriptions that defer or drop changes; asserted states;
  triggers; and commands that overlap or lose their client. Files change in between, and events are
  lost. Some files change between a command's sync and its search, and the daemon's response must
  not include those changes. Each client keeps a list of files using only the documented rules, and
  at each quiet point that list must match what a walk of the directory finds. Every asserted state
  must be announced once and in order, and every file must have been handled by a trigger's command
  that ended by itself.
- **Merge bases.** A test makes random changes, commits, and ignore rules in a Git repository. The
  comparison with the merge base must match a separate checkout of that commit as well as Git's own
  list of non-ignored files. Another test keeps a client's list of files while files change and
  branches move, and compares it with what is on disk.
- **Snapshots.** Random changes are applied to the store while a few snapshots of it exist. After
  each change, every snapshot must remain exactly as it was when it was taken.
- **Memory.** Files are created and deleted across many rounds while snapshots exist. The numbers of
  blocks, chunks, and tables must stay within the limits above, and the store's byte size must stay
  roughly the same.
- **Mutation tests.** For each operating system, a test injects deliberate bugs such as
  losing a hint or suppressing an error, each called a _mistake_. The test fails if the random
  checks don't detect them. A mistake counts as detected only if the same run passes without it and
  the check meant for it is the one that fails.
