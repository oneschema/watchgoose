<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watch files from Rust

The `watchy` crate watches directories and files in your own process. It needs no daemon, and keeps
no state on disk.

## Add watchy and Tokio

Add the crate from a checkout of watchy's repository, and Tokio:

```bash
cargo add --path ../watchy/crates/watchy
cargo add tokio --features full
```

!!! note "The Tokio runtime"

    Create a `Watchy` in a Tokio runtime with both its I/O and time drivers, such as the one that
    `#[tokio::main]` makes.

## Ask what changed

```rust
use watchy::{Changes, Query, Watchy};

#[tokio::main]
async fn main() -> Result<(), watchy::Error> {
    let watchy = Watchy::new();
    let root = watchy.watch("src").await?;
    let first = root.query(Query::default()).await?;

    let later = root.since(first.clock).await?;
    match later.changes {
        Changes::Fresh { files } => println!("{} paths in all", files.len()),
        Changes::Delta { changed, removed } => {
            println!("{} changed, {} removed", changed.len(), removed.len());
        }
        Changes::FreshWithoutFiles => {}
    }
    Ok(())
}
```

The first query has no clock, so it lists every path. Each result has a clock, and `since` lists what
changed after it.

!!! warning "A fresh result replaces your list"

    You can get `Changes::Fresh` at any time, for example after events were lost. It lists all of the
    files, so replace what you knew before. Don't add the files to it.

## Choose what to watch

| Method | What it watches |
| --- | --- |
| `Watchy::watch` | A directory and everything below it, without what the project ignores. |
| `Watchy::watch_entries` | A directory and the names in it, without its subdirectories. |
| `Watchy::watch_file` | One path, even if there is no file yet. |

With `watch_file`, a program can load its settings again whenever they change:

```rust
use std::{fs::File, time::Duration};
use watchy::{TargetState, Watchy};

async fn follow_settings(watchy: Watchy) -> Result<(), Box<dyn std::error::Error>> {
    let settings = watchy.watch_file("/home/me/.config/app/settings.json").await?;
    let mut changes = settings.subscribe(Duration::from_millis(50));
    loop {
        let seen = changes.next().await?;
        match seen.state {
            TargetState::Present { .. } => match File::open(settings.path()) {
                Ok(file) if seen.matches_file(&file)? => {
                    // The open file matches the reported metadata; read it here.
                }
                Ok(_) => {} // It changed again, so another result follows.
                Err(_) => {} // Keep the old settings.
            },
            TargetState::Missing => {
                // Use default settings.
            }
            TargetState::Unknown { .. } => {
                // Keep the old settings.
            }
        }
    }
}
```

!!! danger "Unknown doesn't mean missing"

    `TargetState::Unknown` says that watchy couldn't look at the file. If your program treats it like
    `Missing`, it throws away its settings because of an error that may go away.

## Wait or subscribe

A query can bring the view up to date in several ways:

| `SyncMode` | Behavior |
| --- | --- |
| `Normal` | Default. Runs the platform's barrier, applies hints from events, and looks at paths uncovered by system design. Crawls on the first sync or after lost events. |
| `Events` | Same as `Normal`, except it skips looking at uncovered paths. Subscriptions use this after each wait. |
| `Crawl` | Reads the metadata of the whole tree without waiting at a barrier. Finds changes that events miss, such as late events and open-file writes on macOS. |
| `None` | Answers immediately from the newest snapshot without syncing. Still syncs first if no sync has succeeded yet. |

!!! limit "A busy file keeps the root from settling"

    A subscription waits until nothing has changed for the _settle time_. If a file in the root changes
    all the time, such as a log file, the subscription waits forever, even if its filter leaves the
    file out.

??? note "All filters"

    | `Filter` variant | Matches |
    | --- | --- |
    | `Everything` | Every non-hidden path, including the root (whose relative path is empty). |
    | `AllOf(Vec<Filter>)` | Paths matching every inner filter (an empty list matches everything). |
    | `AnyOf(Vec<Filter>)` | Paths matching at least one inner filter (an empty list matches nothing). |
    | `Not(Box<Filter>)` | Paths that don't match the inner filter. |
    | `Kind(FileKind)` | Paths of a given kind (`File`, `Dir`, `Symlink`, `Fifo`, `Socket`, `CharDevice`, `BlockDevice`, `Unknown`). Paths whose metadata couldn't be read are still included unless another filter rules them out. |
    | `Below(RelPath)` | A path and everything below it. Fails with `Error::Ignored` if the watch leaves out the contents of that directory or a directory above it (naming that directory), unless wrapped in `Not` or unless the ignored directory doesn't exist (which gives an empty result). |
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

The rest of the program stays the same. The daemon keeps a watch between two runs of your program, and
shares it with other programs.

## Read a file safely and recover from an error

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
