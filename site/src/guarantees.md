<!-- SPDX-License-Identifier: MPL-2.0 -->

# How watchy works and what it guarantees

This page explains how watchy tracks a directory tree, what its queries guarantee, and which
changes can slip past it. The complete contract is in `docs/design.md` in the repository.

## An event tells watchy where to look

Suppose watchy is watching a directory (a _root_), and your editor saves `src/lib.rs`. The
operating system reports that change as an event. Because an event can arrive late, be merged
with others, or name a path renamed since, watchy treats it only as a hint of where to look and
runs `lstat` on `src/lib.rs` to update its in-memory picture of the tree (the _view_).

When a query arrives, watchy handles pending hints in a _sync_, publishes a new _snapshot_, and
answers from it so no answer contains half of a sync. The answer carries a _clock_, and passing
it to the next query returns only what changed since then. After lost events, watchy reads the
whole tree's metadata again (a _crawl_), and older clocks get a complete list, which is called a
_fresh result_.

## What a query guarantees { #queries }

These promises hold for normal queries (`Normal` sync mode) in both the library and the daemon.
Callers can pick a mode that promises less.

| Promise | What watchy guarantees | Conditions |
| --- | --- | --- |
| **P1, fresh paths** | Every watched path matches its state on disk, including every change that finished before the query started. | This holds when the path doesn't change and no ancestor is renamed, replaced, deleted, mounted over, or given different permissions during the query. Paths uncovered by an operating system defect (or below a replaced one) wait for the next background check unless the query crawls. |
| **P2, deltas fold** | Applying the changes since an earlier clock to the fresh result at that clock gives the fresh result at the new clock, even with filters. | Four fields of unopened directories (directories whose contents watchy doesn't open) are exempt. The daemon also has [exceptions](watchman/queries.md#removed) because Watchman's answers have a different format. |
| **P3, no lost writes** | A file modified between two queries appears in the second query's answer, even if its size and timestamps look the same as before. | For files uncovered by an operating system defect, this holds for the first query after the next background check. |
| **P4, convergence** | The next query recovers from dropped events, failed system calls, or races with a crawl, and a `Crawl` sync corrects a view that is wrong for another reason. | A query looks only where there is a hint or where the system doesn't report every change. A few cases escape even a crawl (see [When changes can be missed](#limits)). |
| **P5, visible failure** | Watchy reports any path whose state it couldn't determine, such as an unreadable directory, regardless of the filter. | What couldn't be read is listed with each answer. If watchy can't bring itself up to date, the query fails. |
| **P6, merge bases** | In the daemon, applying a merge-base answer's files to the named commit's tree produces the working copy at the answer's clock, minus ignored untracked files. | This is exact only for an answer with a new merge base, and only if the ignore rules and Git's index stay the same meanwhile. |

Under P3, a file that was created and deleted between two queries is listed as removed if an event
named it.

These promises apply only to changes the operating system reports. Paths fall into three groups,
and the second and third groups are _uncovered_.

| Kind of path | A normal query | Subscriptions and triggers |
| --- | --- | --- |
| The system reports every change | Finds the change | Find the change |
| The system is designed not to report every change: files with several hard links, network file systems, FUSE, mount points, directories over a limit, and unreadable directories | Looks at each of these paths itself every time | Hear about changes after a background check (or after a query finds them) |
| A defect of the system hides some changes: on illumos, paths watchy has just begun to watch; on macOS, directories that watchy can't keep open; on Windows, files on ReFS that were deleted while a program had them open, if watchy can't read the volume's change journal | Can miss a change until the next background check | Hear about changes after a background check |

A _background check_ (or _check_) runs at least 10 seconds after the previous check or crawl (30
seconds on illumos), and waits longer after a slow check. Checks run only while a root is in use,
so on illumos, macOS, and ReFS, the first query after a pause can return an old state for paths
in the third group. That query leads to a check, and later queries see the new state. See
[Platforms and containers](platforms.md) to reduce these gaps.

## Clients that read the disk themselves { #disk-clients }

A client such as [jj](jj.md) asks which paths changed and inspects them on disk itself. Once the file system quiesces, one more round leaves it matching the disk if its own looks succeed and it
follows these steps:

--8<-- "docs/design.md:client-duties"

Save the clock only after saving the round's results. Note that jj 0.48 skips the first two
steps, so it can keep a deleted file found by its own scan before watchy watched the directory.
This promise doesn't apply to the limits below, the third group of paths above, late events on
macOS, or non-UTF-8 names for a JSON client.

Another program can put a different file at a reported path before you open it, so compare the
open file with the reported state and try again after the next query if they differ. The Rust
library has functions for this (see [Watch files from Rust](rust.md)).

## When changes can be missed { #limits }

Some changes generate no event or arrive too late for a query, and nothing in watchy's answer
shows that they happened.

| What happens | Where | What finds it |
| --- | --- | --- |
| A write through `mmap` | All systems | On Linux, watchy looks again when the file is closed. Elsewhere, a crawl finds it once the system updates the file's timestamps. |
| A write to a file that is still held open | macOS (until closed), Windows (until closed or flushed) | On macOS, a crawl finds it. |
| A late event (less than a millisecond late after a short burst in our tests, but minutes if one busy process puts the system far behind) | macOS | The next query after the event arrives, or a crawl immediately. |
| A write through a hard link watchy has never seen, outside the root or in an ignored directory | Linux, macOS, Windows | A crawl finds it. |
| Changes another machine makes on a network file system while this machine's cache is stale | Network file systems | Nothing in watchy finds it. |
| A file that came and went between two queries without an event naming it | All systems | Nothing. A client that saw the file can keep it until something else happens there. |

Even a crawl can't find a change that leaves metadata unchanged. Watchy also reports unchanged
paths when it can't rule out a change, and a subscription can wait forever if the root changes
continuously. More cases are under "Known limits" in `docs/design.md` in the repository. See
[Settings](settings.md#crawl) or `SyncMode::Crawl` to turn on crawls, and see
[stale reads](troubleshooting.md#stale) and [late events](troubleshooting.md#late) when debugging
misses.

!!! danger "Don't rely on watchy alone for backups or destructive sync"

    Because these changes can be missed without warning, don't use watchy as the only authority
    for backups or destructive synchronization.

## What a query costs { #cost }

Usually a query looks only at what changed, plus every path in the second group above. On a
network file system, that is as much work as reading the whole tree. The first query and queries
after lost events crawl the whole tree, and an added or deleted name lists its directory.

| Operation | Measured time |
| --- | --- |
| Looking at 300,000 files that have several hard links, in one query | 1.1 s |
| Crawling 200 files (M1 Mac mini) | about 0.4 ms |
| Crawling 30,000 files (M1 Mac mini) | about 0.1 s |
| Crawling 120,000 files (M1 Mac mini) | about 1 s |
| Listing a directory with 100,000 files | 37 ms |

We estimate about 115 bytes per file with 17-byte names for the view alone (8 bytes more on
Windows, and about 25 bytes more on ReFS), not counting the rest of the process. That memory
can briefly double during a whole-tree change. Background checks use at most 1% of a core up to 1.2
seconds per check, and at most 10% otherwise. We make no claim that watchy is faster than
Watchman or another watcher in general.

## How we test this { #testing }

The logic for all four operating systems runs against simulated kernels as well as real file
systems:

- **Exhaustive simulation tests** run on small trees and try every order of up to two changes at
  every system call watchy makes.
- **Random simulation tests** generate longer histories with lost events, failed calls, and late
  events.
- **Real-file tests** run those random changes on real files (except on Windows) to verify that
  the simulation doesn't rely on events a real kernel doesn't generate.
- **Stress tests** modify a real tree on each operating system while queries run.
- **Planted-mistake tests** plant mistakes in watchy to confirm that the test suite catches them.
- **Watchman's test suites** (Python and Node.js) run against the daemon, with expected failures
  listed in `scripts/watchman-compat/expected-failures.toml` in the repository.

What tests can't show is that no mistake is left.
