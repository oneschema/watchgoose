<!-- SPDX-License-Identifier: MPL-2.0 -->

# Install watchy and watch a directory

With watchy's command-line tool, you can watch a directory and see what watchy knows about it. The
tool also contains the daemon.

## Install the command-line tool

watchy has no release yet. With Rust 1.95 or later, install it from a checkout of the repository:

```bash
cargo install --locked --path crates/cli
```

The package is called `watchy-cli`, and the program that it installs is called `watchy`.

## Watch a directory

Go to a project, and run:

```console
$ watchy watch .
✓ ~/dev/omicron is watched now
```

This starts the daemon if none is running. The daemon reads the whole tree once, and after that it
only looks at what changes. If a directory above this one is watched already, that watch is used:

```console
$ watchy watch ~/dev/omicron/nexus
✓ ~/dev/omicron/nexus is in ~/dev/omicron, which is watched already
```

## See what watchy knows

`watchy list` shows every watched directory:

```console
$ watchy list
▲ ~/dev/illumos-gate   81,002 files  parts of it can't be watched
✓ ~/dev/omicron       149,798 files  up to date
```

`watchy root-status` has the details of one of them:

```console
$ watchy root-status .
✓ ~/dev/omicron is up to date
  149,798 files in 21,034 directories · watched for 3 hours

  Events   inotify · nothing lost
  Queries  1,204 · usually 1 ms · slowest 38 ms
```

To see what watchy knows about one path, run `watchy path-status PATH`. It compares this with the
disk, and says whether changes to the path are reported.

!!! tip "If something looks wrong"

    `watchy doctor` looks for problems, and says how to fix them. See
    [Find and fix problems](troubleshooting.md#doctor).

## Stop watching or stop the daemon

- `watchy unwatch` stops watching the current directory.
- `watchy stop` stops the daemon. The watches come back the next time that it starts.

!!! warning "`watchy unwatch` deletes triggers"

    Triggers belong to a watch, so `watchy unwatch` deletes them too. After `watchy stop`, they
    normally come back together with the watches.

A daemon that is running keeps its old version when you update watchy. To use the new one, run
`watchy stop` and `watchy start`.

## Where to go next

- [Use watchy with jj](jj.md)
- [Watch files from Rust](rust.md)
- [Can I replace Watchman?](watchman/index.md)
- [Find and fix problems](troubleshooting.md)
