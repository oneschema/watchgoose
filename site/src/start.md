<!-- SPDX-License-Identifier: MPL-2.0 -->

# Install watchy and watch a directory

With watchy's command-line tool, you can watch a directory and see what watchy knows about it. The
tool also includes the daemon.

## Install the command-line tool

Watchy has no release yet. With Rust 1.95 or later, install it from a checkout:

```bash
cargo install --locked --path crates/cli
```

The package is `watchy-cli`, and the program it installs is `watchy`.

## Watch a directory

The examples below run in `~/project`, a small Git repository with `Cargo.toml`, `README.md`, and
`src/main.rs`:

```console
$ watchy watch .
✓ ~/project is watched now
```

`watchy watch` starts the daemon if none is running, tells it to watch the directory, and exits
immediately while the daemon keeps running in the background. On the first watch, the daemon reads
the metadata of the whole tree once (a _crawl_), and follows the operating system's events after
that.

If a directory above is already watched, watchy reuses that watch:

```console
$ watchy watch src
✓ ~/project/src is in ~/project, which is watched already
```

## See what watchy knows

`watchy list` shows every watched directory, and `watchy root-status` shows details for the current
one:

```console
$ watchy list
✓ ~/project  6 files  up to date
$ watchy root-status
✓ ~/project is up to date
  6 files in 7 directories · watched for 31 ms

  Events   inotify · nothing lost
  Queries  none yet
```

Those counts include some of `.git`, such as `.git/HEAD`, but not what is inside its
subdirectories.

To inspect one path, run `watchy path-status`:

```console
$ watchy path-status src/main.rs
✓ ~/project/src/main.rs is watched, and the system reports changes to it
  A file in ~/project · found or changed just now

  On the disk and in watchy's view:
  Size           22 bytes
  Permissions    rw-r--r-- (644)
  Owner          alex (1000), group alex (1000)
  Hard links     1
  Modified       2026-12-31 11:32:36.122 UTC (just now)
  Changed        2026-12-31 11:32:36.122 UTC (just now)
  Inode          3738185391 on device 0:62

  Queries        use the changes that the system has reported
  Subscriptions  hear about a change after the system's report
```

!!! tip "If something looks wrong"

    `watchy doctor` looks for problems, and if a command seems to hang, you can run it in another
    terminal. See [Find and fix problems](troubleshooting.md#doctor).

## Change a file and see watchy report it

Next, ask which Rust files changed since you last asked. When you pass `n:demo`, the daemon
remembers your last answer under that name as a _named cursor_. `watchy watchman -j` reads one
command as JSON from stdin. In a Unix shell:

``` { .console .messages }
$ cat changes.sh
echo '["query", ".", {"since": "n:demo", "expression": ["suffix", "rs"], "fields": ["name"]}]' |
    watchy watchman -j
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:3","debug":{"cookie_files":[]},"files":["src/main.rs"],"is_fresh_instance":true,"version":"2026.12.14.00"}
$ echo '// Hello' >> src/main.rs
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:4","debug":{"cookie_files":[]},"files":["src/main.rs"],"is_fresh_instance":false,"version":"2026.12.14.00"}
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:5","debug":{"cookie_files":[]},"files":[],"is_fresh_instance":false,"version":"2026.12.14.00"}
```

The first answer lists every matching file (`is_fresh_instance` is `true`). After the edit, the
second answer lists only `src/main.rs`, and the third is empty because nothing changed since.
`changes.sh` doesn't end in `.rs`, so the query never lists it.

## Stop watching or stop the daemon

`watchy unwatch` stops watching the current directory, and `watchy stop` stops the daemon:

```console
$ watchy unwatch
✓ ~/project isn't watched any more
$ watchy stop
✓ watchy has stopped
```

!!! warning "`watchy unwatch` deletes triggers"

    `watchy unwatch` also deletes the directory's _triggers_ (commands that the daemon runs when
    files change). `watchy stop` keeps saved watches and triggers so the next daemon restores them,
    and prints a warning if they can't be saved (for example, because the disk is full).

A watch that nobody uses for five days ends by itself, unless it has triggers or subscriptions.

A running daemon keeps its old version after an update. Run `watchy stop` and then `watchy start`
to use the new one. If you installed watchy as `watchman` too, clients can start the daemon again
at any time.

## Remove watchy

To remove watchy:

1. Undo what you set in clients such as jj (see [Use watchy with jj](jj.md)).
2. Delete the `watchman` symlink if you made one.
3. Run `watchy stop`.
4. Run `cargo uninstall watchy-cli`.

Two directories remain on disk:

- The state directory holds the log, saved watches, and triggers: `~/.local/state/watchy` (or
  `$XDG_STATE_HOME/watchy`), and `%LOCALAPPDATA%\watchy` on Windows.
- The configuration directory exists if you wrote settings: `~/.config/watchy`, and
  `%APPDATA%\watchy` on Windows.

## Where to go next

- [Use watchy with jj](jj.md)
- [Watch files from Rust](rust.md)
- [Can I replace Watchman?](watchman/index.md)
- [Run a command when files change](watchman/commands.md#triggers)
- [Find and fix problems](troubleshooting.md)
