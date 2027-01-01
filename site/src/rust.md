---
description: "Use the gander crate with Tokio in-process or via the daemon to query changes, subscribe, and reload files, plus a comparison with notify"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watch files from Rust

Gander is watchgoose's Rust library. It can watch files in two ways:

- **In your own process,** with `Gander::new()`. This doesn't need a daemon. All state is
  stored in-process.
- **Through the watchgoose daemon,** with `Gander::connect_watchgoose()`. Programs share their
  watches, which continue after your process ends.

Gander reads `ignore_dirs` and `ignore_vcs` from the [`.watchmanconfig`](settings.md#project) of
a watched directory, and no other settings. If you connect to the daemon, all of the daemon's
settings apply.

To read the API documentation, run `cargo doc --open -p gander` in a checkout.

Add the crate from a checkout, along with Tokio:

```bash
cargo add --path ../watchgoose/crates/gander
cargo add tokio --features macros,rt-multi-thread,time
```

!!! note "The Tokio runtime"

    Create a `Gander` inside a Tokio runtime with its I/O and time drivers enabled, such as one
    created by `#[tokio::main]`.

## Reload a settings file

The example in
[`crates/gander/examples/reload.rs`](https://github.com/watchgoose-dev/watchgoose/blob/main/crates/gander/examples/reload.rs)
reloads a JSON settings file whenever it changes:

```example
crates/gander/examples/reload.rs
```

Here is the output while another program creates the file, replaces it with `mv`, writes a broken
version, repairs it, and deletes it:

```console
$ cargo run -p gander --example reload -- settings.json
there is no settings file
settings: {}
settings: {"theme": "dark"}
settings: {"theme": "light"}
can't load the settings, trying again: EOF while parsing a value at line 2 column 0
settings: {"theme": "light"}
settings: {"theme": "blue"}
there is no settings file
settings: {"theme": "blue"}
```

With `watch_file`, the first result arrives immediately, even if the file doesn't exist yet. Gander
follows symlinks and notices when an editor saves by renaming a new file over the old one.

If reading the file fails, the example waits five seconds and tries again, because the error can
clear without the file changing.

!!! danger "`Unknown` and `Missing` files"

    Don't treat `TargetState::Unknown` as `TargetState::Missing`. Gander reports
    `TargetState::Missing` when no file exists, and `TargetState::Unknown` when it couldn't look at
    the file. Because the file may still exist, keep your previous settings on `Unknown`.

!!! limit "Checks of a single file"

    How gander notices changes to a single file depends on the operating system:

    - On Linux, macOS, and illumos, gander uses events. It also checks the file every ten seconds
      to find changes such as a symlink in the path changing its target.
    - On Windows, gander looks at the file every two seconds.

## Query for changes { #ask-what-changed }

```rust
use std::time::Duration;
use gander::{Changes, Gander, Query, Wait};

#[tokio::main]
async fn main() -> Result<(), gander::Error> {
    let gander = Gander::new();
    let root = gander.watch("src").await?;
    let first = root.query(Query::default()).await?;
    if let Changes::Fresh { files } = &first.changes {
        println!("{} paths in all", files.len());
    }

    let settle = Duration::from_millis(50);
    root.wait(Wait { after: first.clock, settle, timeout: None }).await?;

    let later = root.since(first.clock).await?;
    match later.changes {
        Changes::Delta { changed, removed } => {
            for file in changed {
                println!("changed: {}", file.path);
            }
            for file in removed {
                println!("removed: {}", file.path);
            }
        }
        Changes::Fresh { files } => println!("start again with {} paths", files.len()),
        Changes::FreshWithoutFiles => unreachable!("the query asks for the files"),
    }
    Ok(())
}
```

Here is the output after another program changes `main.rs` and creates `lib.rs` while the example
waits:

```text
2 paths in all
changed: .
changed: main.rs
changed: lib.rs
```

In the output, `.` is the watched directory itself, called the _root_. Its relative path is empty,
and it appears because `lib.rs` was added to it.

Each query result includes a position in the watch's history, called a _clock_. If you query without
a clock, gander lists every matching path in a _fresh result_. Pass the clock from that result to
`since` to ask what changed after that point.

To handle the query result, match on `changes`:

- **`Changes::Delta`**: add or update the paths in `changed`, and remove those in `removed`. A path
  in `changed` may not have actually changed. A path in `removed` may still exist on disk, for
  example if it stopped matching your filter or lies below an unreadable directory. Check
  `RemovalReason` to see why.
- **`Changes::Fresh`**: replace your whole list with `files`. This can arrive at any time, for
  example after lost operating-system events.
- **`Changes::FreshWithoutFiles`**: scan the directory tree yourself. Gander returns this if you
  pass `OnFresh::OmitFiles` in your query.

After successfully processing a result, save the new clock to move your position forward. See
[how watchgoose works](guarantees.md) for the full contract.

!!! tip "Keeping an index up to date"

    See
    [`crates/gander/examples/index.rs`](https://github.com/watchgoose-dev/watchgoose/blob/main/crates/gander/examples/index.rs)
    for a complete example that keeps an index of file hashes up to date across restarts, crashes,
    and failed reads.

## Choose a watch mode

| Method | Scope |
| --- | --- |
| `Gander::watch` | A directory and everything below it, except ignored paths. |
| `Gander::watch_entries` | A directory and its immediate entries, without reading subdirectories. |
| `Gander::watch_file` | A single path, even if no file exists there yet. |

A query filter narrows the returned paths, whereas gander doesn't watch ignored directories at all
(see [ignored paths](settings.md#ignores)).

By default, `Gander::watch` refuses directories on file systems that don't report every change. On
those file systems, every query has to read that whole directory tree, called a _crawl_, and
subscriptions report changes late. For examples, see [File systems that need full
crawls](platforms.md#full-crawls). Ignored directories don't count because gander doesn't open them,
and `watch_file` and `watch_entries` aren't affected.

To allow these directories in your own process, set `WatchOptions::full_crawls`:

- **`FullCrawls::Refuse`**: the default. The root and every directory below it must report every
  change.
- **`FullCrawls::AllowNested`**: directories below the root may need a full crawl on each query,
  while the root itself must still report every change.
- **`FullCrawls::Allow`**: both the root and directories below it may need a full crawl on each
  query.

The error depends on what was refused:

- **The root:** `watch` fails with `Error::CantWatch`, where `error` is `None`.
- **A directory below the root:** `watch` returns before reading the directory tree, so the first
  query fails with `Error::WatchEnded`. The reason is
  `EndReason::NeedsFullCrawls { path, file_system }`, where `path` is relative to the root.
- **A directory below the root, in the daemon:** the reason is
  `EndReason::RefusedByDaemon { reason }`. With `Gander::connect_watchgoose`, the daemon's
  `full-crawls` setting applies instead of yours.

## Wait or subscribe

```rust
use std::time::Duration;
use gander::{Error, Gander, Query};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let root = Gander::new().watch("src").await?;
    let mut results = root.subscribe(Query::default(), Duration::from_millis(50));
    loop {
        let result = results.next().await?;
        println!("{:?}", result.changes);
    }
}
```

The first call to `next` returns the current files immediately. Each later call waits until nothing
changes for the _settle time_ (50 milliseconds in this example).

Use a subscription when your program can re-read everything on each change. If you can't afford to
miss a change, such as when maintaining an index, use `wait` with a timeout, `query`, and a saved
clock instead.

With a subscription, changes to [uncovered paths](guarantees.md#uncovered) arrive later. Gander
finds those during a _background check_, and checks run at least 10 seconds apart. A normal query
looks at those paths directly.

!!! limit "Constantly changing files"

    If a file in the root changes constantly, such as a log file, a subscription waits forever even
    if your filter leaves it out. To cap the wait, use `next_timeout`, which returns `Ok(None)` when
    the timeout expires. You can then query without waiting.

Gander keeps an in-memory map of each watched directory, called a _view_, and updates it during a
_sync_. To choose how a query syncs, set `SyncMode`:

| `SyncMode` | Behavior |
| --- | --- |
| `Normal` | The default. Gander follows operating-system events and looks at [uncovered paths](guarantees.md#uncovered), where the system doesn't report every change. On the first sync or after lost events, it crawls the whole directory tree. |
| `Events` | Like `Normal`, but gander skips [uncovered paths](guarantees.md#uncovered). Subscriptions use this mode after each wait. |
| `Crawl` | Gander reads the metadata of the whole directory tree without waiting for earlier events. This includes changes from [late events and writes to open files on macOS](platforms.md#macos). |
| `None` | Gander returns immediately from the newest snapshot of its view without syncing, unless no sync has succeeded yet. |

??? note "All filters"

    | `Filter` variant | Matches |
    | --- | --- |
    | `Everything` | Every path gander doesn't leave out, including the root, whose relative path is empty. |
    | `AllOf(Vec<Filter>)` | Paths that match every inner filter. An empty list matches everything. |
    | `AnyOf(Vec<Filter>)` | Paths that match at least one inner filter. An empty list matches nothing. |
    | `Not(Box<Filter>)` | Paths that don't match the inner filter. |
    | `Kind(FileKind)` | Paths of a given kind (`File`, `Dir`, `Symlink`, `Fifo`, `Socket`, `CharDevice`, `BlockDevice`, `Unknown`). Paths with unreadable metadata are still included. |
    | `Below(RelPath)` | A path and everything below it. If that directory or a directory above it is ignored, the query fails with `Error::Ignored`, unless you wrap the filter in `Not`. |
    | `Glob(String)` | Whole relative paths matching a `globset` pattern, where `*` doesn't cross `/` and `*.rs` matches `.hidden.rs`. This filter never causes `Error::Ignored`. |

## Share a watch with another program

=== "In your process"

    ```rust
    let gander = Gander::new();
    ```

=== "With the daemon"

    ```rust
    let gander = Gander::connect_watchgoose().await?;
    ```

With the daemon, multiple programs can share a watch that outlives any one of them. To connect to a
running daemon, call `Gander::connect_watchgoose()`, which requires the default `daemon` Cargo
feature. Gander finds the socket by running `watchgoose socket --json` from `PATH`. If no daemon is
running, `connect_watchgoose` fails with `ConnectError::NotRunning` (see [Running the
daemon](cli.md#daemon)).

To connect to a socket path directly without `watchgoose` in `PATH`, call `connect_to(socket)`.

To save a clock between runs, format it with `to_string` and read it back with `parse`. If the
daemon restarted, querying with that clock returns a fresh result.

`watch_file` and `watch_entries` always run in your own process. If you use `watch` with the daemon:

- Another program can end the watch, for example with `watchgoose unwatch`.
- The user's settings apply, including `ignore-dirs` and `full-crawls`. To see what the watch leaves
  out, call `WatchedRoot::ignore_rules()`.
- Custom ignore rules, `WatchOptions::full_crawls`, and `LocalRoot` snapshots only work in your own
  process.
- If the daemon doesn't respond, calls won't return, so wrap them in `tokio::time::timeout`.

## Read files and handle errors { #read-a-file-safely-and-recover-from-an-error }

Another process can change a file between your query and the moment you read it. To make sure you
read the same file, call `PathState::read_file`, which returns `None` if the file isn't the one that
gander reported:

```example
crates/gander/examples/read.rs
```

If `read_file` returns `None` or an error, query again:

- If the new result lists the file, read it with the new state.
- Otherwise, try again with the state you have. The next result might not list the file again.

To open the file yourself, use `PathState::matches_file` to check it.

| `gander::Error` | Action |
| --- | --- |
| `WatchEnded { root, reason }` | Call `Gander::watch` again, or `watch_file` for a `WatchedFile`. For `EndReason::RootUnavailable`, retry once the directory comes back. Don't retry in a loop on `EndReason::NeedsFullCrawls`, or `EndReason::RefusedByDaemon`, because watching the directory again fails the same way. |
| `DaemonGone` | Reconnect to the daemon and start the watch again. |
| `RootUnavailable`, `TimedOut` | Keep the handle and try again later. |
| `GanderStopped` | Create another `Gander` on a running Tokio runtime. |
| `DaemonFailed` | Keep the handle and retry later, or fall back to `Gander::new`. |
| `CantConnect(ConnectError)`, `DaemonSeesSomethingElse` | Fall back to `Gander::new`, or give up. |
| `CantWatch` | Tell the user what is wrong with the path, file system, or config. |
| `Ignored` | Watch that directory as its own root if you need it. |
| `InvalidFilter`, `WatchedWithOtherRules` | Fix the calling code. Watching the same directory twice in one `Gander` requires the same `WatchOptions`, including `full_crawls`. |

## Comparison with `notify`

With an event library such as [`notify`](https://docs.rs/notify), every program has to work out the
state of the directory tree from a stream of events. This is difficult to get right, because the
tree can change while a program is still processing events. For example, a program creates a
directory, and then a file in it. If the file is created before the new directory is watched, there
is no event for the file, and the program has to notice this by itself.

With gander, your program asks what changed since its last query. Gander keeps track of the
directory tree, and handles cases like this one. For what you can rely on, see [Query
guarantees](guarantees.md#queries).
