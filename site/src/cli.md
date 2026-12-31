<!-- SPDX-License-Identifier: MPL-2.0 -->

# The `watchy` command line

Use `watchy` to manage watched directories and inspect the daemon.

## Commands

| Command | Effect | Starts daemon |
| --- | --- | --- |
| `watchy` | Show a short status of the current directory, or of the daemon if that directory isn't watched. | No |
| `watchy watch [DIR]` | Watch `DIR` (or the current directory) without looking for the project it belongs to. If a watched directory already contains it, say so and change nothing. | Yes |
| `watchy unwatch [DIR]` | Stop watching `DIR` (or the current directory) and delete its triggers, reporting how many there were if the daemon knows. | No |
| `watchy list` | List watched directories. | No |
| `watchy start` | Start the daemon if it isn't running and print its socket path. | Yes |
| `watchy stop` | Stop the daemon and wait until another daemon can start. | No |
| `watchy socket` | Print the daemon's socket path, even when no daemon is running. | No |
| `watchy daemon-status` | Show the daemon, its limits, and everything it watches. | No |
| `watchy root-status [PATH]` | Show how watching `PATH` (or the current directory) is going. | No |
| `watchy path-status PATH` | Show what watchy knows about `PATH` and whether the operating system reports its changes. | No |
| `watchy doctor` | Check for problems and how to fix them (see [Find and fix problems](troubleshooting.md#doctor)). Makes changes only with `--fix`. | No |
| `watchy version` | Print watchy's version (also `-V` and `--version`). | No |
| `watchy daemon` | Run the daemon in the current process until stopped, for service managers (see [Running the daemon](#daemon)). | In this process |
| `watchy watchman ...` | Run Watchman's command line, as in `watchy watchman watch-list` (see [Commands and subscriptions](watchman/commands.md)). Uses Watchman's exit codes, so it exits with 0 even when the daemon's answer has an `error`. | Depends on command |
| `watchy help [COMMAND]` | Print help for `watchy` or a subcommand (the same as `watchy --help` and `watchy COMMAND --help`). | No |

Some notes:

- **`watchy watch`** returns once the daemon has the directory, and doesn't print changes. The
  first time you watch a directory, it waits until the daemon has read the tree once.
- **`watchy list`** calls a directory "up to date" when watchy has read it and knows of no changes
  that it lacks.
- **`watchy stop`** waits up to a minute, and prints a warning if the latest changes to watches
  and triggers couldn't be saved.

If a command stops answering, run `watchy doctor` in another terminal. It checks whether the daemon
answers within five seconds.

## Global options

| Option | Effect |
| --- | --- |
| `--json` | Print JSON instead of text (see [JSON output](#json)). |
| `--color <WHEN>` | When to use colors: `auto` (default), `always`, or `never`. Also respects `NO_COLOR`. |
| `--socket <PATH>` | Path to the daemon's socket (aliases: `--sockname`, `--unix-listener-path`). Another path runs a separate daemon with its own log and saved watches in `PATH.files`, or on Windows in a subdirectory of the state directory named after the pipe. |
| `--config-file <PATH>` | Path to your [user settings](settings.md#user) (default: `~/.config/watchy/config.toml`). |

## Running the daemon { #daemon }

The first command or client that needs the daemon starts it, and it keeps running after your
terminal closes. Nothing starts it after a computer restart until something needs it. Set
`start-daemon-with` in [user settings](settings.md#user) to launch it through `systemd-run` or
another program, and pass another `--socket` for a second daemon. For service managers,
`watchy daemon` runs in the foreground:

| Option | Effect |
| --- | --- |
| `-o, --logfile <PATH>` | Path to the daemon's log file (must be absolute), or `-` for stderr. Watchy never rotates the log, so empty it or delete it and restart the daemon. |
| `--log-level <LEVEL>` | How much the daemon logs: `0` is nothing, `1` (default) is errors and normal messages, and `2` is everything. |
| `--pidfile <PATH>` | Write the daemon's process ID to this absolute path and lock it. |
| `--statefile <PATH>` | Absolute path to the file that keeps watches and triggers between runs. |
| `-n, --no-save-state` | Don't keep watches and triggers between runs. |

Watches and triggers survive a restart, while clocks don't, so each client gets a complete list
once and each trigger runs once for all matching files. A watch without a subscription, trigger, or
open handle from a Rust program ends after five days without a command (`idle-timeout` in
[user settings](settings.md#user)).

See [Access, commands, and private information](settings.md#access) for who can connect to the
daemon, which commands it runs, and what it keeps on disk.

## Exit codes { #exit-codes }

--8<-- "docs/watchman-compatibility.md:exit-codes"

Without a daemon, `list`, `unwatch`, `daemon-status`, `root-status`, and `path-status` exit with 3,
while `watchy` alone, `stop`, `socket`, and `doctor` exit with 0.

`watchy doctor` exits with 1 if it finds a problem or warning or can't check something, while still
printing its report on stdout (a note alone gives 0). `root-status` also exits with 0 for an
unwatched directory.

## JSON output { #json }

Never parse the text output, which can change in any release. Use `--json` instead:

```console
$ watchy --json list
{"roots":[{"failed_triggers":0,"files":5,"path":"/home/alex/project"}]}
$ watchy --json unwatch
{"error":"/home/alex/project isn't watched"}
$ watchy --json root-status /etc
{"path":"/etc","state":"not_watched"}
```

The answer is one line on stdout, and errors or warnings are lines on stderr with `error` or
`warning`. A field is `null` if watchy doesn't know its value. Format 1
([schema](/schemas/json-format-1.json)) only gets additions, so ignore fields you don't know. New
values can appear only here:

--8<-- "docs/watchman-compatibility.md:new-json-values"

Here is a health check you can use in a script. It needs `jq` and exits with 0 only for a watched
directory with no known lost events. `watchy root-status` alone also succeeds for unwatched
directories, where `state` is `"not_watched"` and `jq` fails:

```bash
#!/bin/sh
watchy --json root-status "$1" |
    jq -e '.state.watched.tree.read.lacks_changes == false' > /dev/null
```
