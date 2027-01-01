<!-- SPDX-License-Identifier: MPL-2.0 -->

# The `watchy` command line

Use `watchy` to manage watched directories, called _roots_, and inspect the daemon.

## Commands

| Command | Effect | Starts daemon |
| --- | --- | --- |
| `watchy` | Show a short status of the current directory, or of the daemon if that directory isn't watched. | No |
| `watchy watch [DIR]` | Watch `DIR`, or the current directory if you omit it, without searching for a project root. | No |
| `watchy unwatch [DIR]` | Stop watching `DIR`, or the current directory if you omit it, and delete its triggers. | No |
| `watchy list` | List watched directories. | No |
| `watchy start` | Start the installed service, or a background daemon if no service is installed, and print the socket path. | Yes |
| `watchy start --foreground` | Run the daemon in the foreground, for example under your own service manager (see [Running the daemon](#daemon)). | In this process |
| `watchy stop` | Stop the daemon or the installed service. | No |
| `watchy socket` | Print the daemon's socket path, even if no daemon is running. | No |
| `watchy daemon-status` | Show the daemon's status, its limits, and its watched roots. | No |
| `watchy root-status [PATH]` | Show the watch status of `PATH`, or of the current directory if you omit it. | No |
| `watchy path-status PATH` | Show what watchy tracks for `PATH` and whether the operating system reports changes to it. | No |
| `watchy doctor` | Check for problems and show how to fix them (see [Troubleshooting](troubleshooting.md#doctor)). It doesn't change anything unless you pass `--fix`. | No |
| `watchy version` | Print watchy's version (also `-V` and `--version`). | No |
| `watchy install` | Install and start watchy as a service, and create `watchman` next to `watchy` (see [Installing as a service](#service)). | Yes |
| `watchy uninstall` | Stop and remove the installed service and `watchman`, keeping your settings, saved watches, and triggers (see [Installing as a service](#service)). | No |
| `watchy self schema KIND` | Print a JSON Schema that is built into watchy: `json-output` for the output of `--json`, or `protocol` for the daemon protocol (see [JSON output](#json)). To write it to a file, pass `-o PATH`. | No |
| `watchy watchman ...` | Run Watchman's command line, as in `watchy watchman watch-list` (see [Commands and subscriptions](watchman/commands.md)). This uses Watchman's exit codes, so it exits with 0 even when the daemon's response has an `error`. | Only with `--foreground` |
| `watchy help [COMMAND]` | Print help for `watchy` or a subcommand (the same as `watchy --help` and `watchy COMMAND --help`). | No |

Some notes:

- **`watchy watch`** doesn't print file changes. The first time you watch a directory, it waits
  until the daemon finishes reading the directory tree.
- **`watchy list`** shows a directory as "up to date" when watchy has finished reading it and
  doesn't know of any missed changes.
- **`watchy stop`** waits up to a minute for the daemon to shut down, and prints a warning if the
  latest changes to watches and triggers couldn't be saved.

If a command stops responding, run `watchy doctor` in another terminal to check whether the daemon
responds within five seconds.

## Global options

| Option | Effect |
| --- | --- |
| `--json` | Print JSON (see [JSON output](#json)). |
| `--color <WHEN>` | Choose when to use colors: `auto` (default), `always`, or `never`. Watchy also respects `NO_COLOR`. |
| `--socket <PATH>` | Path to the daemon's socket (aliases: `--sockname`, `--unix-listener-path`). If you pass a different path, watchy uses a separate daemon with its own log and saved watches. |
| `--config-file <PATH>` | Path to your [user settings](settings.md#user) (default: `$XDG_CONFIG_HOME/watchy/config.toml`, or `~/.config/watchy/config.toml`). |

## Running the daemon { #daemon }

Watchy never starts the daemon automatically. Install it as a service, or start it yourself with
`watchy start`.

### Installing as a service { #service }

To install and start watchy as a service, run this from your normal login shell:

```bash
watchy install
```

This sets up the service for your operating system, and creates `watchman` next to `watchy`:

- **Linux, macOS, and illumos:** `watchman` is a symlink to `watchy`.
- **Windows:** `watchman.exe` is a launcher that starts watchy. It uses the file
  `watchman.watchy.json` beside it to find watchy.

If `watchy install` can't do all of this, it exits with 1 and says what to do. For example, it
doesn't install anything if [another `watchman`](watchman/index.md#setup) is already on `PATH`. To
install only the service, pass `--no-watchman`. To create only `watchman`, pass `--no-service`.

`watchy install` records your shell's `PATH` and your Git, jj, and XDG variables. If `PATH` or
those variables change, or if you move `watchy`, run `watchy uninstall` and then `watchy install`.

These options apply to both `watchy install` and `watchy uninstall`:

| Option | Effect |
| --- | --- |
| `--no-service` | Create or remove only `watchman`. You can't combine this with `--no-watchman`. |
| `--no-watchman` | Install or remove only the service. You can't combine this with `--no-service` or `--watchman-dir`. |
| `--watchman-dir <DIR>` | Absolute path to an existing directory in `PATH` where `watchman` should be created or removed (default: the directory containing `watchy`). |

To remove the service and `watchman`, run `watchy uninstall`. It keeps your settings, saved watches,
and triggers. If you passed `--watchman-dir` when installing, pass it again when uninstalling.

For details on service files, skipped cases, exit codes, and `--json` output, see [Running the
daemon as a
service](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/watchman-compatibility.md#running-the-daemon-as-a-service).

#### Linux (systemd)

- **Start.** `watchy install` creates `$XDG_CONFIG_HOME/systemd/user/watchy.service` (default:
  `~/.config/systemd/user/watchy.service`). The service starts immediately and at login, and stops
  after your last logout by default. Without a systemd user manager, or in a container, use
  `watchy start`.
- **Log.** Run `journalctl --user --unit=watchy.service`.
- **Stop.** `watchy stop` stops the service until you run `watchy start` or the user manager starts
  again.
- **Update.** After updating `watchy` at the same path, run
  `systemctl --user restart watchy.service`.

#### macOS (launchd)

- **Start.** `watchy install` creates `~/Library/LaunchAgents/dev.watchy.daemon.plist`. The service
  starts immediately and at graphical login, and stops at logout. You must be logged in on the
  Mac's screen to install or start it. Without a graphical login, use `watchy start`.
- **Log.** The log is the `log` file in the socket directory. Run `watchy socket` to find that
  directory.
- **Stop and update.** `watchy stop` stops the service until you run `watchy start` or log in
  again. After updating `watchy` at the same path, run `watchy stop` and `watchy start`.
- **Privacy permissions.** Permissions granted to your terminal app don't apply to launchd. To watch
  Desktop, Documents, external volumes, or network volumes, allow watchy in System Settings under
  Privacy & Security, then run `watchy stop` and `watchy start`.

#### illumos (SMF)

- **Start.** `watchy install` creates `svc:/site/watchy/daemon:uid<UID>`. It starts immediately,
  and starts automatically at system boot rather than at login.
- **Permissions.** Your account needs the `Service Management` rights profile.
- **Log.** The log is at `/var/svc/log/site-watchy-daemon:uid<UID>.log`.
- **Stop and update.** `watchy stop` stops the service until you run `watchy start` or reboot. Note
  that `watchman shutdown-server` only restarts the service. After updating `watchy` at the same
  path, run `watchy stop` and `watchy start`.

#### Windows (Task Scheduler)

- **Start.** `watchy install` creates a scheduled task named `watchy-<SID>`. The service starts
  immediately and at login, with no console window.
- **No administrator shell.** Run `watchy install` and `watchy uninstall` from a normal,
  non-administrator shell. Running `watchy start` in an administrator shell starts a separate
  daemon.
- **Log.** The log is at `%LOCALAPPDATA%\watchy\log`.
- **Stop.** Run `watchy stop` to stop the service until you run `watchy start` or log in again.
  Ending the task in Task Scheduler doesn't stop the daemon.
- **Update.** Run `watchy stop` before updating `watchy.exe`, and `watchy start` afterward.

### Background and foreground modes

If you don't want to install a service, you can run watchy directly. To start it in the background,
run `watchy start`. If a service is installed, `watchy start` starts that service. Otherwise, it
starts a background daemon that stays running after your terminal closes, but doesn't start after a
reboot.

To start watchy in the foreground, run `watchy start --foreground`. For your own service manager,
run `watchy start --foreground --logfile=-`, which logs to stderr. `watchman --foreground` also runs
watchy in the foreground.

A foreground daemon keeps its full environment. In the background, it only gets standard variables
such as `PATH` and `HOME`, and your Git, jj, and XDG config variables. Trigger commands never
receive Git repository variables such as `GIT_DIR` or `GIT_INDEX_FILE`.

The following options need `--foreground`:

| Option | Effect |
| --- | --- |
| `-o, --logfile <PATH>` | Absolute path to the log file, or `-` for stderr. Watchy never rotates this file. To clear it, truncate it, or delete it and restart the daemon. |
| `--log-level <LEVEL>` | How much the daemon logs: `0` logs nothing, `1` (default) logs errors and normal messages, and `2` logs everything. |
| `--pidfile <PATH>` | Absolute path where watchy writes and locks its process ID file. |
| `--statefile <PATH>` | Absolute path to the state file that saves watches and triggers between runs. |
| `-n, --no-save-state` | Don't save watches and triggers between runs. |

Watches and triggers survive a restart, but clocks don't. After a restart, a client's previous clock
doesn't match the new watch history, so its next query returns a complete list of matching files,
and each trigger runs once for all matching files. Watchy stops watching unused roots after 5 days.
To change this, set `idle-timeout` in [user settings](settings.md#user).

For access control, trigger execution, and files on disk, see
[Security and permissions](settings.md#access).

## Exit codes { #exit-codes }

--8<-- "docs/watchman-compatibility.md:exit-codes"

Some command-specific cases:

- **If no daemon is running**, `watch`, `unwatch`, `list`, `daemon-status`, `root-status`, and
  `path-status` exit with 3. `watchy` with no subcommand, `watchy stop`, `watchy socket`, and
  `watchy doctor` exit with 0 (unless `watchy doctor` finds saved triggers waiting for the daemon).
- **`watchy doctor`** exits with 1 if it finds a problem, a warning, or a check it can't run, and
  with 0 if it reports only informational notes.
- **`watchy root-status`** exits with 0 even if the directory isn't watched.
- **`watchy install` and `watchy uninstall`** exit with 0 if nothing needs to change. They also
  exit with 0 if `watchman` is skipped, unless you passed `--no-service` or `--watchman-dir`.
  `watchy install` exits with 1 if it can't create the symlink.

## JSON output { #json }

Don't parse the plain text output, because its format can change between releases. To get
machine-readable output, pass `--json`:

```messages
$ watchy --json list
{"roots":[{"failed_triggers":0,"files":5,"path":"/home/alex/project"}]}
$ watchy --json unwatch
{"error":"/home/alex/project isn't watched"}
$ watchy --json root-status /etc
{"path":"/etc","state":"not_watched"}
```

Each response is a single line on stdout. Any errors or warnings appear as lines on stderr with an
`error` or `warning` field, and unavailable values are `null`.

The JSON output follows format 1, which has a [JSON Schema](/schemas/json-format-1.json). To print
the schema of your version, run `watchy self schema json-output`. Future releases may add fields,
but they won't remove or change existing ones, so your code should ignore any fields it doesn't
recognize. New values can appear only in the following places:

--8<-- "docs/watchman-compatibility.md:new-json-values"

For example, this script uses `jq` to check that a directory is watched and has no known lost
events:

```bash
#!/bin/sh
watchy --json root-status "$1" |
    jq -e '.state.watched.tree.read.lacks_changes == false' > /dev/null
```
