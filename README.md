<!-- SPDX-License-Identifier: MPL-2.0 -->

# watchgoose

Watchgoose watches a directory tree, and tells you what changed since you last asked. It is a Rust
library, and also a daemon with a command-line tool. Gander is watchgoose's Rust library. It can
watch files in your process or connect to the watchgoose daemon. The daemon speaks the protocol of
[Watchman](https://facebook.github.io/watchman/), and works with `jj`.

Why not use Watchman?

- **You can use watchgoose as a library.** It then needs no daemon, and keeps all of its state in
  your process.
- **Queries make up for some changes that the system doesn't report.** On Linux, once watchgoose has
  seen that a file has several hard links, it checks the names that it knows before it responds to a
  normal query. This catches writes through other names that Linux doesn't report to the watched
  directory.

  If a file later gets another name outside the watch, or in a directory that watchgoose skips,
  watchgoose can miss writes through that name indefinitely. This can leave `jj status` clean, or a
  build out of date. [Unseen hard links](docs/watchman-compatibility.md#unseen-hard-links) says what
  to do then.

On the other hand, watchgoose is new, and Watchman has been used on very large repositories for
years. Watchgoose also lacks some of its features, such as saved states and queries relative to a
Mercurial commit.

## Installing

There is no release yet. With Rust 1.95 or later, you can install the program `watchgoose` from this
repository:

```bash
cargo install --locked --git https://github.com/watchgoose-dev/watchgoose watchgoose-cli
```

## First steps

Start the daemon first. Install it as a service, and let programs that use Watchman
find it:

```bash
watchgoose install
```

Inside a container, on Linux without systemd, or if you only want to try watchgoose, start it in the
background instead:

```bash
watchgoose start
```

Then watch a directory and list what watchgoose is watching:

```console
$ watchgoose watch ~/dev/project
✓ ~/dev/project is watched now
$ watchgoose list
✓ ~/dev/project  1,204 files  up to date
```

`watchgoose` alone shows how the current directory is doing, and `watchgoose --help` lists all
commands. If something doesn't work well, `watchgoose doctor` says why, and
`watchgoose doctor --fix` fixes what it can.

The text is for people, and can change in any release. Scripts should use `--json`. New fields can
appear there, and the existing ones stay as they are.

### `jj` and other Watchman clients

**Don't use Git's `fsmonitor-watchman.sample` hook with watchgoose.** `git status` can miss changes
after the daemon has restarted, or if a file's name isn't valid UTF-8. If you have enabled the hook,
turn it off in that repository, and run `git status` again:

```bash
git config --local core.fsmonitor false
```

If the program is called `watchman`, it has Watchman's options and commands. `watchgoose install`
creates `watchman` next to `watchgoose` (to do that without installing a service, run
`watchgoose install --no-service`). Then tell `jj` to use it:

```bash
jj config set --user fsmonitor.backend watchman
```

Unlike Watchman, watchgoose doesn't start the daemon when a client connects, so start it first with
`watchgoose install` or `watchgoose start`.

`jj` and Buck2 are tested with watchgoose. Other clients are untested. Watchgoose isn't the same as
Watchman in every detail. [Watchman compatibility](docs/watchman-compatibility.md) lists the
differences and what isn't supported, and says what to do on Windows and in containers.

## The library

Add the crate from your checkout with `cargo add --path ../watchgoose/crates/gander`, and Tokio with
`cargo add tokio --features macros,rt-multi-thread,time`.

```rust
use gander::{Error, Gander, Query};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let root = Gander::new().watch("src").await?;
    let everything = root.query(Query::default()).await?;
    // Some time later:
    let later = root.since(everything.clock).await?;
    println!("{:?}", later.changes);
    Ok(())
}
```

With `Gander::connect_watchgoose().await?` instead of `Gander::new()`, your program uses a running
daemon's watches through the same API, and shares them with other programs. `connect_watchgoose`
doesn't start the daemon, so start it first with `watchgoose install` or `watchgoose start`. To read
the documentation, run `cargo doc --open -p gander` in the checkout.

## Platforms and limits

Watchgoose works on Linux, macOS, illumos and Windows.

A query has every change that finished before the query started, apart from the
[known limits](docs/design.md#known-limits). For example, a write through `mmap` causes no event on
any system.

**On macOS, due to platform bugs, a query can miss a change.** This limitation is not indicated in
query responses. These cases are the most common:

- The event for a change can be late, and watchgoose only reports the change when it arrives. Events
  usually arrive almost immediately, but under heavy file system load they can be delayed by several
  minutes.
- A write to a file that is held open is seen when the file is closed.

If you would rather have slower queries that find these changes too, use `SyncMode::Crawl` in the
library, or `always-crawl` in the [daemon's settings](docs/watchman-compatibility.md#config-files).
Every query then reads the metadata of the whole tree.

## More documentation

- [Design](docs/design.md): what watchgoose promises, how it keeps those promises, and where it
  can't.
- [Platform defects](docs/platform-defects.md): the defects that we found in the systems underneath.
- [Development](docs/development.md): the crates, and how to run the tests.

## License

Watchgoose is licensed under the [Mozilla Public License 2.0](LICENSE). The
[examples](crates/gander/examples) and the code snippets in the documentation are licensed under
[0BSD](crates/gander/examples/LICENSE), so you can copy them freely.
