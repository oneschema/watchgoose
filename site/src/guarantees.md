---
description: "How watchgoose treats OS events as hints for syncs and crawls, plus uncovered paths, disk-reading clients, known limits, and performance"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Architecture and guarantees

This page describes watchgoose's query guarantees, known limits, and performance. The complete
contract is in
[`docs/design.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/design.md) in the
repository.

## Events as hints

A watched directory is called a _root_. When your editor saves `src/lib.rs` inside a root, the
operating system reports an event. Because events can be late, merged, or out of date, watchgoose
treats each event as a hint and runs `lstat` on `src/lib.rs` to update its in-memory map of the
directory tree, called the _view_.

When a query arrives, watchgoose processes pending hints to bring the view up to date, which is
called a _sync_. Each response includes a _clock_ for that state of the view. To get only what
changed since then, pass that clock to your next query.

If events are lost, watchgoose reads the metadata of the whole directory tree again, which is called
a _crawl_. If you query with a clock from before the lost events, watchgoose returns a complete list
of matching paths, called a _fresh result_.

## Query guarantees { #queries }

In both the Rust library and the daemon, these guarantees hold for queries using the `Normal` sync
mode.

- **P1, fresh paths.** A response takes into account every change that finished before the query
  started. If a file changes while the query runs, the response can have its old or new state. The
  same applies to everything in a directory that is renamed, replaced, deleted, or mounted over
  during the query, or whose permissions change.
- **P2, deltas fold.** To keep a list of files up to date, start with a fresh result, and apply the
  changes from each later response. Your list then matches a new fresh result, even with filters.
  For directories that watchgoose doesn't look into, such as `.git/objects`, the size, link count,
  `mtime`, and `ctime` can be out of date in your list. For exceptions in the daemon, see
  [Files that stop matching](watchman/queries.md#removed).
- **P3, no lost writes.** If a file is modified between two queries, the second response lists it,
  even if its size and timestamps are the same as before. If a file is created and deleted between
  two queries, the second response lists it as removed if the operating system reported its name.
- **P4, convergence.** An error during one query doesn't affect later queries. For example, if the
  operating system drops events, the next query reads the directory tree again and its response is
  correct. If you think a response is wrong, run `watchgoose watchman debug-recrawl .` on the
  command line, or run a query with `SyncMode::Crawl` in Rust, to read the whole directory tree
  again. For changes that a crawl can't find, see [Known limits](#limits).
- **P5, visible failure.** If watchgoose can't read a path, for example due to permissions, every
  response includes a warning about it, because files that match your filter could have changed
  there. (In the library, these paths are listed in `unreadable`.) If watchgoose can't bring its
  view up to date, the query fails.
- **P6, merge bases.** The daemon can list the files that differ from a Git or jj commit. For what
  these responses guarantee, see [Git and jj merge bases](watchman/queries.md#scm).

For changes that these guarantees don't apply to, see [Known limits](#limits). If watchgoose is
unable to observe a change due to a [platform defect](platforms.md), P1 and P3 apply after the next
[background check](#uncovered).

### Uncovered paths { #uncovered }

For most paths, the operating system reports every change. The others are called _uncovered_. To
find changes on uncovered paths, watchgoose syncs them in a _background check_.

Watchgoose looks at the following uncovered paths on every normal query:

- **Files with several hard links.** The operating system may only report a change for the name
  that a program used.
- **Mount points.** A write to a file mounted by itself isn't reported.
- **File systems that don't report every change,** such as network file systems and FUSE. By
  default, watchgoose [refuses to watch these](platforms.md#full-crawls).
- **Directories over a system limit,** such as the number of inotify watches on Linux. To raise
  these limits, see [Platforms and containers](platforms.md).
- **Unreadable directories.**

Subscriptions and triggers receive changes to these paths after a query or a check finds them.

Some platform defects affect other paths. Watchgoose can miss changes to those paths until the next
check. For a list, see [Platforms and containers](platforms.md).

Watchgoose waits at least 10 seconds after the previous check or crawl before running another check,
or 30 seconds on illumos, and waits longer if the previous check was slow. Checks run only while a
root is in use. On illumos, macOS, and ReFS (Dev Drives), if you haven't queried a root recently,
the first query can return an old state for paths affected by platform defects. That query starts a
check, and later queries see the new state. To reduce these gaps, see [Platforms and
containers](platforms.md).

## Disk-reading clients { #disk-clients }

A client such as [jj](jj.md) asks watchgoose which paths changed and reads them from disk itself.
Once the file system quiesces, one more round of querying and reading brings the client up to date,
as long as its disk reads succeed and it follows these steps:

--8<-- "docs/design.md:client-duties"

After saving the round's results, save the new clock to move your position forward.

This guarantee doesn't apply to the cases under [Known limits](#limits), paths affected by
[platform defects](platforms.md), late events on macOS, or non-UTF-8 names in a JSON client.

Another program can replace a file at a reported path before you open it, so compare the open file
with the reported state and retry after the next query if they differ. The Rust library has
functions for this (see [Watch files from Rust](rust.md)).

## Known limits { #limits }

Queries can miss the following changes. This limitation is not indicated in query responses.

- **A write through `mmap`, on all systems.** On Linux, watchgoose looks at the file again when it
  is closed. On other operating systems, a crawl finds the change once the system updates the file's
  timestamps.
- **A write to an open file, on macOS and Windows.** On macOS, changes aren't reported until the
  file is closed, though a crawl finds them. On Windows, changes aren't reported until the file is
  closed or flushed.
- **A late event, on macOS.** Events usually arrive almost immediately, but under heavy file system
  load they can be delayed by several minutes. The next query after the event arrives finds the
  change, or a crawl finds it immediately.
- **A write through a hard link watchgoose hasn't seen, on Linux, macOS, and Windows.** This happens
  if the link is outside the root or in an ignored directory. A crawl finds the change.
- **Changes from another machine on a network file system.** If another machine modifies files
  while this machine's cache is stale, watchgoose can't detect the changes.
- **A file created and deleted between two queries without an event naming it, on all systems.**
  Watchgoose can't detect it, so a client that saw the file on disk can keep it in its state until
  that path changes again.

Other limits:

- Even a crawl can't find a change that leaves a file's metadata unchanged.
- Watchgoose reports unchanged paths if it can't rule out a change.
- A subscription can wait forever if the root changes continuously.

For more cases, see "Known limits" in
[`docs/design.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/design.md) in the
repository.

To crawl on every query, see [Settings](settings.md#crawl) or use `SyncMode::Crawl`. To debug
missed changes, see [stale reads](troubleshooting.md#stale) and
[late events](troubleshooting.md#late).

!!! danger "Backups and destructive synchronization"

    For backups, or if your program deletes files based on what watchgoose reports, turn on a
    [crawl per query](settings.md#crawl). Queries then include every change that shows in a file's
    metadata.

    A change that leaves the metadata the same can still be missed, for example a write through
    `mmap` before the operating system updates the file's timestamps. `content.sha1hex` doesn't find
    such a change either, because watchgoose reuses a file's hash until its metadata changes. If
    your program must not miss these changes, it has to read the files itself.

## Query performance { #cost }

Usually, watchgoose looks only at changed paths and uncovered paths. If you
[allow watching a file system that doesn't report every change](platforms.md#full-crawls), all
paths on it are uncovered, so watchgoose crawls the watched directories on that file system on every
query. Watchgoose also crawls the whole directory tree on the first query and after lost events.
When a file or directory is added or deleted, watchgoose lists its parent directory.

Some examples of query performance:

| System | Processor and file system | 30,000 files | 120,000 files | 500,000 files |
| --- | --- | --- | --- | --- |
| Linux | AMD Ryzen 9 7950X, F2FS | 0.08 s | 0.3 s | 1.3 s |
| macOS | Apple M1, APFS | 0.06 s | 0.3 s | 1.5 s |
| illumos | AMD Ryzen 9 9955HX, ZFS | 0.13 s | 0.5 s | 2.9 s |
| Windows | Snapdragon X Elite, ReFS | 0.4 s | 2 s | 7 s |

These times are for file metadata that the operating system already has in memory. The first crawl
after a restart can take longer.

Watchgoose uses about 115 to 140 bytes of memory per file, depending on the operating system and the
length of the file names. While most of the files are changing, for example when you switch
branches, it can briefly use twice as much.

Watchgoose limits how often background checks run, so that they use at most 1% of a CPU core. For
very large directory trees, the limit is 10%.

## Testing { #testing }

We test watchgoose on Linux, macOS, illumos, and Windows against simulated kernels and real file
systems:

- **Exhaustive simulation tests** try every order of up to two changes at each system call on small
  directory trees.
- **Random simulation tests** generate longer histories with lost events, failed system calls, and
  late events.
- **Conformance tests** make the same random changes to real files and to simulated ones, and check
  that the simulation doesn't report an event that the real operating system doesn't.
- **Stress tests** modify a real directory tree on each operating system while queries run. Watchgoose
  has been put through extensive stress testing on all supported platforms.
- **Mutation tests** introduce bugs into watchgoose to confirm that the test suite finds them.
- **Watchman's Python and Node.js test suites** run against the daemon, with expected failures
  listed in
  [`scripts/watchman-compat/expected-failures.toml`](https://github.com/watchgoose-dev/watchgoose/blob/main/scripts/watchman-compat/expected-failures.toml).
