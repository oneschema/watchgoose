---
description: "Build with Cargo on Rust 1.95 or later, start the daemon, check root and path status, see reported changes, and stop or remove watchgoose"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Install watchgoose and watch a directory

The `watchgoose` binary is a combination of a command line and a daemon.

## Install the command-line tool

Install watchgoose from the repository with Rust 1.95 or later:

```bash
cargo install --locked --git https://github.com/watchgoose-dev/watchgoose watchgoose-cli
```

This installs the `watchgoose` command.

## Start the daemon

Commands and clients don't start the daemon automatically. To start watchgoose as a service, run
`watchgoose install`. This also creates `watchman`, so that Watchman clients can find watchgoose. On
Linux with systemd, the output looks like this:

```output
site/outputs/install.ansi
```

You can also run watchgoose without a service, for example in a container or on Linux without
systemd:

- To start watchgoose in the foreground, run `watchgoose start --foreground`.
- To start it in the background, run `watchgoose start`.

To let Watchman clients find watchgoose without a service, run `watchgoose install --no-service`.

See [Running the daemon](cli.md#daemon) for details on each operating system, other service
managers, and logs.

## Watch a directory

The examples below run in `~/project`, a small Git repository with `Cargo.toml`, `README.md`, and
`src/main.rs`:

```output
site/outputs/watch.ansi
```

Each top-level watched directory is called a _root_. If a directory above the one you want to
watch is already watched, watchgoose reuses that watch:

```output
site/outputs/watch-below.ansi
```

## Check watch status

To see every watched directory, run `watchgoose list`. To see details for the current directory, run
`watchgoose root-status`:

```output
site/outputs/status.ansi
```

To inspect a path, run `watchgoose path-status`:

```output
site/outputs/path-status.ansi
```

!!! tip "Troubleshooting"

    To check for problems, run `watchgoose doctor`. If another `watchgoose` command hangs, run
    `watchgoose doctor` in a separate terminal. See [Troubleshooting](troubleshooting.md#doctor).

## Change a file and see watchgoose report it

To query which Rust files changed, pipe a JSON Watchman command to `watchgoose watchman -j`. To let
watchgoose remember your position between queries, use a _named cursor_ with `n:`, such as `n:demo`.
In a Unix shell:

```messages
$ cat changes.sh
echo '["query", ".", {"since": "n:demo", "expression": ["suffix", "rs"], "fields": ["name"]}]' |
    watchgoose watchman -j
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:3","debug":{"cookie_files":[]},"files":["src/main.rs"],"is_fresh_instance":true,"version":"2026.12.14.00"}
$ echo '// Hello' >> src/main.rs
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:4","debug":{"cookie_files":[]},"files":["src/main.rs"],"is_fresh_instance":false,"version":"2026.12.14.00"}
$ sh changes.sh
{"clock":"c:1798716756:10:16828490142267520204:5","debug":{"cookie_files":[]},"files":[],"is_fresh_instance":false,"version":"2026.12.14.00"}
```

Because `n:demo` is new, the first response lists every matching file, with `is_fresh_instance`
set to `true`. After the edit, the second response lists `src/main.rs`, and the third has an
empty `files` list.

## Stop watching or stop the daemon

To stop watching the current directory, run `watchgoose unwatch`. To stop the daemon, run
`watchgoose stop`:

```output
site/outputs/stop.ansi
```

!!! warning "`watchgoose unwatch` deletes triggers"

    Running `watchgoose unwatch` also deletes the directory's _triggers_, which are commands the
    daemon runs when files change. Stopping the daemon with `watchgoose stop` saves your watches and
    triggers so the daemon restores them when it starts again. If saving them fails,
    `watchgoose stop` prints a warning.

Watchgoose stops watching unused roots after 5 days.

After updating watchgoose, run `watchgoose stop` and `watchgoose start` to use the new version, or
restart watchgoose through your service manager. See [Running the daemon](cli.md#daemon) for details
on each operating system, including updating on Windows.

## Remove watchgoose

To remove watchgoose:

1. Undo any watchgoose settings you added to clients such as jj (see [Use watchgoose with
   jj](jj.md)).
2. To remove the service and `watchman`, run `watchgoose uninstall`, passing
   `--watchman-dir` if you used it when installing. If you didn't install a service, run
   `watchgoose stop` and `watchgoose uninstall --no-service`.
3. Run `cargo uninstall watchgoose-cli`.

Removing watchgoose leaves these directories on disk:

- **State directory:** `~/.local/state/watchgoose` or `$XDG_STATE_HOME/watchgoose`, and
  `%LOCALAPPDATA%\watchgoose` on Windows. It holds the log, saved watches, and triggers.
- **Configuration directory:** `~/.config/watchgoose` or `$XDG_CONFIG_HOME/watchgoose`, and
  `%APPDATA%\watchgoose` on Windows, if you created a settings file.

## Next steps

- [Use watchgoose with jj](jj.md)
- [Watch files from Rust](rust.md)
- [Can I replace Watchman?](watchman/index.md)
- [Run a command when files change](watchman/commands.md#triggers)
- [Troubleshooting](troubleshooting.md)
