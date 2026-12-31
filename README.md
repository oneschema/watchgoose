<!-- SPDX-License-Identifier: MPL-2.0 -->

# watchy

watchy watches a directory tree, and tells you what changed since you last asked. It is a Rust
library, and also a daemon with a command-line tool. The daemon speaks the protocol of
[Watchman](https://facebook.github.io/watchman/), and works with `jj`.

Why not use Watchman?

- **You can use watchy as a library.** It then needs no daemon, and keeps all of its state in your
  process.
- **Queries make up for some changes that the system doesn't report.** On Linux, once watchy has seen
  that a file has several hard links, it checks the names that it knows before it answers a normal
  query. This catches writes through other names that Linux doesn't report to the watched directory.

  If a file later gets another name outside the watch, or in a directory that watchy skips, watchy can
  miss writes through that name indefinitely. This can leave `jj status` clean, or a build out of
  date. [Hard links that watchy hasn't
  seen](docs/watchman-compatibility.md#hard-links-that-watchy-hasnt-seen) says what to do then.

On the other hand, watchy is new, and Watchman has been used on very large repositories for years.
watchy also lacks some of its features, such as saved states and queries relative to a Mercurial
commit.

## Installing

There is no release yet. With Rust 1.95 or later, you can install the program `watchy` from a
checkout of this repository:

```bash
cargo install --locked --path crates/cli
```

## First steps

```console
$ watchy watch ~/dev/project
✓ ~/dev/project is watched now
$ watchy list
✓ ~/dev/project  1,204 files  up to date
```

The first command also starts the daemon. `watchy` alone shows how the current directory is doing,
and `watchy --help` lists all commands. If something doesn't work well, `watchy doctor` says why,
and `watchy doctor --fix` fixes what it can.

The text is for people, and can change in any release. Scripts should use `--json`. New fields can
appear there, and the existing ones stay as they are.

### With `jj` and other clients of Watchman

**Don't use Git's `fsmonitor-watchman.sample` hook with watchy.** `git status` can miss changes
after the daemon has restarted, or if a file's name isn't valid UTF-8. If you have enabled the hook,
turn it off in that repository, and run `git status` again:

```bash
git config --local core.fsmonitor false
```

If the program is called `watchman`, it has Watchman's options and commands. So to let clients use
watchy, create a symlink in a directory that is in your `PATH`, before the one of a real Watchman:

```bash
ln -s "$(command -v watchy)" ~/.local/bin/watchman
jj config set --user fsmonitor.backend watchman
```

`jj` and Buck2 are tested with watchy. Other clients are untested. watchy isn't the same as Watchman in every detail.
[Watchman compatibility](docs/watchman-compatibility.md) lists the differences and what isn't
supported, and says what to do on Windows and in containers.

## The library

Add the crate from your checkout with `cargo add --path ../watchy/crates/watchy`, and Tokio with
`cargo add tokio --features full`.

```rust
use watchy::{Error, Query, Watchy};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let root = Watchy::new().watch("src").await?;
    let everything = root.query(Query::default()).await?;
    // Some time later:
    let later = root.since(everything.clock).await?;
    println!("{:?}", later.changes);
    Ok(())
}
```

With `Watchy::connect().await?` instead of `Watchy::new()`, your program uses the daemon's watches
through the same API, and shares them with other programs. To read the documentation, run
`cargo doc --open -p watchy` in the checkout.

## Platforms and limits

watchy works on Linux, macOS and illumos. Windows support isn't finished: all commands work, but it
hasn't been used much yet.

A query has every change that finished before the query started, apart from the
[known limits](docs/design.md#known-limits). For example, a write through `mmap` causes no event on
any system.

**On macOS, a query can miss a change, and nothing says so.** These are the two cases that you are
most likely to run into:

- The event for a change can be late, and watchy only reports the change when it arrives. After a
  short burst of changes, this took less than a millisecond in our tests. When one very busy process
  has put the system far behind with its events, it can take minutes.
- A write to a file that is held open is seen when the file is closed.

If you would rather have slower queries that find these changes too, use `SyncMode::Crawl` in the
library, or `always-crawl` in the [daemon's settings](docs/watchman-compatibility.md#config-files).
Every query then reads the metadata of the whole tree.

## More documentation

- [Design](docs/design.md): what watchy promises, how it keeps those promises, and where it can't.
- [Platform defects](docs/platform-defects.md): the defects that we found in the systems underneath.
- [Working on watchy's code](docs/development.md): the crates, and how to run the tests.

## License

watchy is licensed under the [Mozilla Public License 2.0](LICENSE).
