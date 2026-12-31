<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watch files from Rust

The `watchy` crate watches directories and files in your own process. `Watchy::new()` runs without
a daemon and saves no state on disk. For the complete API documentation, run
`cargo doc --open -p watchy` in a checkout.

Add the crate from a checkout of the repository, along with Tokio:

```bash
cargo add --path ../watchy/crates/watchy
cargo add tokio --features full
```

!!! note "The Tokio runtime"

    Create a `Watchy` inside a Tokio runtime with its I/O and time drivers, such as the one that
    `#[tokio::main]` makes.

## Reload a settings file

This example reads a JSON object of strings again whenever the file changes (it also needs
`serde_json`):

```example
crates/watchy/examples/reload.rs
```

The program is `crates/watchy/examples/reload.rs` in the repository. Here is a real run while
another program created the file, replaced it with `mv`, wrote a broken version, repaired it, and
deleted it:

```console
$ cargo run -p watchy --example reload -- settings.json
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

The first result arrives immediately, even if there is no file. `watch_file` follows symlinks and
notices editors that save by renaming a new file into place. After a failed read, the example tries
again after five seconds because an error can go away without the file changing, and it keeps the
old settings on an error or when the file is gone.

!!! danger "Unknown doesn't mean missing"

    If your program looks at the reported state itself, treat `TargetState::Unknown` (watchy
    couldn't look at the file) differently from `TargetState::Missing` (there is no file).
    `Unknown` isn't a reason to throw settings away.

!!! limit "Checks of a single file"

    On Windows, watchy looks at a single file every two seconds instead of using events. On Unix, a
    few changes, such as a symlink in the middle of the path pointing somewhere else, are found by
    a check of the file every ten seconds.

## Ask what changed { #ask-what-changed }

```rust
use std::time::Duration;
use watchy::{Changes, Query, Wait, Watchy};

#[tokio::main]
async fn main() -> Result<(), watchy::Error> {
    let watchy = Watchy::new();
    let root = watchy.watch("src").await?;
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

Here is a real run when another program changed `main.rs` and created `lib.rs` while it waited:

```text
2 paths in all
changed: .
changed: main.rs
changed: lib.rs
```

`.` is the watched directory itself (its path is empty and prints as `.`), reported because an
entry was added. The first query has no clock, so it lists every path. Each result returns a
_clock_, a position in this watch's history, and `since` asks what changed after it.

- **`Changes::Delta`** tells you what to update: add `changed` to your list and take out `removed`.
  A path can appear in `changed` without a real change. A path in `removed` isn't always deleted,
  because it can also stop matching your filter or lie below a directory watchy can't read
  (`RemovalReason`).
- **`Changes::Fresh`** can arrive at any time, for example after the operating system lost events.
  It lists all matching paths, so replace your whole list instead of adding to it.
- **`Changes::FreshWithoutFiles`** only arrives if your query asked for it with
  `OnFresh::OmitFiles`. Scan the tree yourself when you get it.

Save the clock together with your work, and only after that work succeeds. See
[how watchy works](guarantees.md) for the full contract.

!!! tip "Keeping an index up to date"

    `crates/watchy/examples/index.rs` in the repository keeps an index of file hashes up to date
    across restarts, crashes, and failed reads.

## Choose what to watch

| Method | What it watches |
| --- | --- |
| `Watchy::watch` | A directory and everything below it, without what the project ignores. |
| `Watchy::watch_entries` | A directory itself and the names in it. |
| `Watchy::watch_file` | One path, even if there is no file yet. |

Use `watch_entries` for a directory such as your home directory, where you want the files at the
top without reading everything below. A filter chooses among results, while an ignored directory
isn't watched at all (see [ignored paths](settings.md#ignores)).

## Wait or subscribe

```rust
use std::time::Duration;
use watchy::{Error, Query, Watchy};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let root = Watchy::new().watch("src").await?;
    let mut results = root.subscribe(Query::default(), Duration::from_millis(50));
    loop {
        let result = results.next().await?;
        println!("{:?}", result.changes);
    }
}
```

The first `next` returns the current files immediately, and each later call waits until nothing has
changed for the _settle time_ (50 milliseconds here). A subscription fits a program that reads
everything again on each change. If your program must not lose a change, such as an index, use
`wait` with a timeout and `query` with a saved clock instead. Subscriptions also hear late about
changes in places where the operating system doesn't report them (at the next _background check_,
normally at least 10 seconds apart), while a normal query looks there itself.

!!! limit "A busy file keeps the root from settling"

    If a file in the root changes all the time, such as a log file, a subscription waits forever,
    even if its filter leaves that file out. `next_timeout` returns `Ok(None)` when nothing arrives
    in time, and a query without waiting still works then.

A query can bring watchy's view of the tree up to date in four ways:

| `SyncMode` | Behavior |
| --- | --- |
| `Normal` | Default. Follows operating-system events and also looks at paths where the system doesn't report every change, such as files with several hard links or files on a network file system. Reads the whole tree (a _crawl_) on the first sync or after lost events. |
| `Events` | Same as `Normal`, except it skips looking at those paths. Subscriptions use this after each wait. |
| `Crawl` | Reads the metadata of the whole tree without waiting for earlier events. Finds changes that events miss, such as late events and writes to files that are still held open on macOS. |
| `None` | Returns immediately from the newest snapshot without syncing. Still syncs first if no sync has succeeded yet. |

??? note "All filters"

    | `Filter` variant | Matches |
    | --- | --- |
    | `Everything` | Every path watchy doesn't leave out, including the root (whose relative path is empty). |
    | `AllOf(Vec<Filter>)` | Paths matching every inner filter (an empty list matches everything). |
    | `AnyOf(Vec<Filter>)` | Paths matching at least one inner filter (an empty list matches nothing). |
    | `Not(Box<Filter>)` | Paths that don't match the inner filter. |
    | `Kind(FileKind)` | Paths of a given kind (`File`, `Dir`, `Symlink`, `Fifo`, `Socket`, `CharDevice`, `BlockDevice`, `Unknown`). Paths whose metadata couldn't be read are still included unless another filter rules them out. |
    | `Below(RelPath)` | A path and everything below it. Fails with `Error::Ignored` if the watch leaves out the contents of that directory or a directory above it (naming the ignored directory), unless wrapped in `Not` or unless that ignored directory doesn't exist (which gives an empty result). |
    | `Glob(String)` | Whole relative paths matching a `globset` pattern where `*` doesn't cross `/` and `*.rs` matches `.hidden.rs`. Never fails with `Error::Ignored`. |

## Share a watch with another program

=== "In your process"

    ```rust
    let watchy = Watchy::new();
    ```

=== "With the daemon"

    ```rust
    let watchy = Watchy::connect().await?;
    ```

`Watchy::connect()` uses the daemon (enabled by the default `daemon` Cargo feature). It runs
`watchy` from `PATH` to find the daemon and starts one if needed.
`connect_with(StartDaemon::Never)` doesn't start a daemon, and `connect_to(socket)` needs no
`watchy` program.

The rest of your program stays the same, and programs share one watch that outlives them. A
command-line tool can save a clock as text (`to_string` and `parse`) and ask in its next run what
changed. If the daemon has restarted, that clock gives a fresh result.

`watch_file` and `watch_entries` always run in your own process. For `watch`, using the daemon
differs in four ways:

- Another program can end the watch, for example with `watchy unwatch`.
- The user's settings apply, so a directory in `ignore-dirs` is missing without an error
  (`WatchedRoot::ignore_rules()` lists what is left out).
- Custom ignore rules and snapshots of the view (`LocalRoot`) only work in your own process.
- Calls don't return if the daemon doesn't answer, so wrap them in `tokio::time::timeout`.

## Read a file safely and recover from an error

Between a query and your `File::open`, another process can put a different file at that path. Pass
the open file to `PathState::matches_file`, or use `PathState::read_file`. If the file doesn't
match, call `WatchedRoot::look_again` with the path, query again, and use the new state. If a file
couldn't be read, remember that yourself, because the next result can leave it out.

After `WatchEnded` or `DaemonGone`, the first result of the new watch is a fresh result, so no
change is missed.

| `watchy::Error` | What to do |
| --- | --- |
| `WatchEnded { root, reason }` | Call `Watchy::watch` again (`EndReason::RootUnavailable` works once the directory is back; for a `WatchedFile`, call `watch_file`). |
| `DaemonGone` | Connect again and watch again. |
| `RootUnavailable`, `TimedOut` | Keep the handle and ask again later. |
| `WatchyStopped` | Create another `Watchy` on a running Tokio runtime. |
| `DaemonFailed` | The handle is still usable. Try again later (not in a tight loop), or fall back to `Watchy::new`. |
| `CantConnect(ConnectError)`, `DaemonSeesSomethingElse` | You can't use the daemon for this. Fall back to `Watchy::new` or give up. |
| `CantWatch` | Tell the user what is wrong with the path or config. |
| `Ignored` | The watch leaves out that directory. Watch it as its own root if you need it. |
| `InvalidFilter`, `WatchedWithOtherRules` | Fix the caller. |

## If you use `notify` today

Watchy tells you which paths are different since a clock, and keeps the state of the tree for that.
It doesn't give a sequence of events, such as "this file was renamed to that one", and it needs
Tokio. If you need individual events in order, or a program without an async runtime, stay with an
event library. We haven't measured which is faster.
