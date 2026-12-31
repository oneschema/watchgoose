<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watchman compatibility

Watchy is a daemon and a command-line tool that speak
[Watchman](https://facebook.github.io/watchman/)'s protocol so existing Watchman clients can use
it. This document explains how to use watchy in place of Watchman, where it differs from Watchman,
and what it doesn't support.

Because the daemon is a layer over the library, promises P1 to P6 in the [design](design.md) hold
for its answers too. Whenever Watchman's behavior would break a promise, we keep the promise.

## Using it with existing clients

The binary has two command lines, and the name you invoke it under decides which one you get:

- As `watchman`, it accepts Watchman's options and commands and prints Watchman's answers. The
  output stays compatible with Watchman's, though its
  [layout can be different](#other-differences).
- As `watchy`, it provides [a command line of its own](#the-command-line-of-watchy). Under it,
  `watchy watchman` runs Watchman's command line, so `watchy watchman watch-list` does the same
  thing as `watchman watch-list`.

We have tested jj and Buck2 with watchy. In thousands of random builds with Buck2 on Linux, all
outputs were right, as they were with Buck2's own file watcher, apart from the known limit with hard
links outside the project. Other clients are untested.

**Don't use Git's `fsmonitor-watchman.sample` hook with watchy.** With it enabled, `git status` can
miss changes after the daemon restarts or when a file name isn't valid UTF-8. If you have enabled
the hook, turn it off in that repository and run `git status` again:

```bash
git config --local core.fsmonitor false
```

The hook asks for changes in JSON, which can't represent every file name, and it ignores both the
warning about omitted names and the fact that an answer is a new, complete list. If a directory was
deleted while the daemon wasn't running, a complete list can't name it, and Git keeps trusting what
it previously knew about that directory. The daemon can't distinguish the hook from another client
that sends the same query.

Most clients find the daemon by running `watchman get-sockname`. To make them use watchy, put a
symlink named `watchman` in a directory on `PATH` ahead of any real Watchman binary:

```bash
ln -s "$(command -v watchy)" ~/.local/bin/watchman
```

Watchy never creates this symlink itself. Windows needs [a different
setup](#a-watchmanexe-for-clients).

Some clients also connect to the socket named by the `WATCHMAN_SOCK` environment variable. To start
the daemon and print its socket path, run `watchy start`.

### jj

With the `watchman` symlink in place, try watchy in one repository first by running
`jj config set --repo fsmonitor.backend watchman`, and then run `jj debug watchman status` to check
whether `jj` can reach the daemon. To undo this, run `jj config unset --repo fsmonitor.backend` (or
pass `--user` if you enabled it for all repositories). Once you want to use watchy across all of
your repositories, set it in your user config instead:

```bash
jj config set --user fsmonitor.backend watchman
jj debug watchman status
```

After you enable it, the first `jj` command you run in a repository causes watchy to start watching
that repository, and it then appears in `watchy list`.

The daemon keeps its socket, log, and list of watches in `$XDG_STATE_HOME/watchy/$USER-state`, or
in `~/.local/state/watchy/$USER-state` if `XDG_STATE_HOME` isn't set. Because Watchman uses
different directories, both daemons can run at the same time.

### Containers

Tools such as distrobox and toolbox run containers that share your home directory with the host,
but `/usr` inside the container is a different directory from `/usr` on the host, and even your
home directory can have a different path. As a result, each container needs its own daemon, and
watchy starts one there automatically. It stores the container daemon's files in
`containers/<name>` under the state directory described above, for example in
`~/.local/state/watchy/$USER-state/containers/podman-dev`. When you use a repository on both sides:

- Both daemons see all changes.
- If you run `jj` on one side and then on the other, the first query gets a complete list of files
  because the previous answer came from the other daemon. After that, queries are fast again.
- The two daemons keep separate lists of watches and triggers.

Watchy reads the container's name from `/run/.containerenv` when the container is privileged, as
distrobox and toolbox containers are. A container owned by the superuser gets a name such as
`root-podman-dev`. If there is no name, or if using it would make the socket path too long, watchy
uses the first 12 digits of the container's ID instead. Because of this, recreating a container
with Docker or a plain `podman run` starts it with no watches.

For anything else that can separate a client from the daemon, such as a sandbox, the command-line
tool compares the device and inode number of `/` with the daemon's. If they differ, the tool fails
without running the command and reports what it compared. When that happens, `jj` scans all files
itself, which is slow but correct. Some notes:

- A sandbox that keeps `/`, for example with `bwrap --bind / /`, uses the daemon outside. If the
  sandbox has its own `/tmp`, the daemon doesn't see files in there.
- If no daemon is running, a command run inside a sandbox starts a daemon there. Outside the
  sandbox, the tool then fails until you run `watchy stop`.
- When you pass a socket with `--socket` or Watchman's `--unix-listener-path`, the tool uses it as
  given without comparing anything.
- Only the tool and `Watchy::connect` make this comparison. A client that connects to a socket
  directly, for example through `WATCHMAN_SOCK`, can compare `watchy_root` in the `get-sockname`
  answer with its own `/`.

Some known limits:

- Watchy never deletes state directories for containers that no longer exist.
- Docker containers that share a network, such as with `--network container:a`, can look like the
  same container. If they also share your home directory, only one of them can use watchy at a
  time.
- If several machines share your home directory over a network, only the first one can use watchy,
  and commands on the other machines fail after 20 seconds. To avoid that, set `XDG_STATE_HOME` to
  a local directory.
- Zones on illumos aren't recognized. If two zones share your home directory, only one of them can
  use watchy at a time.

### Windows

**Windows support isn't finished.** All commands work, but it hasn't been used much yet.

In a few rare cases, answers can be out of date. For example, a directory on ReFS can have old
timestamps until the next [background check](#queries-that-dont-look-at-everything-p1-and-p3), and
without a [change journal](#the-change-journal), watchy can miss a change in a directory that is
renamed at the same time. The design lists all of these cases under
["Known limits"](design.md#known-limits).

#### Starting the daemon

As on other operating systems, watchy starts a daemon if none is running. The daemon runs in its
own windowless console, so closing your terminal doesn't stop it. Two cases still end it early:

- An editor or build system can run its programs in a Windows _job object_ and end the job object
  when it finishes. The daemon leaves the job object if the job object allows that. Otherwise, the
  daemon ends too, and the next command starts a new one.
- Windows ends the daemon when you log out.

`start-daemon-with` works on Windows. The program has to be an `.exe`, `.cmd`, or `.bat` file.

#### A `watchman.exe` for clients

Clients that run `watchman get-sockname` need a program named `watchman.exe` on `PATH`. Either
copy `watchy.exe` to `watchman.exe`, or create a symlink with that name. Creating a symlink
requires developer mode or administrator privileges. If you use a copy, replace it too whenever you
update watchy.

A `watchman.cmd` or `watchman.bat` file that runs `watchy watchman` isn't enough. The Rust library
`watchman_client`, which jj uses, only finds `.exe` files.

#### Triggers on Windows

<!-- --8<-- [start:windows-triggers] -->

- **Stopping a command.** Watchy ends the command and every process it has started immediately.
  Windows has no equivalent of SIGTERM for windowless programs, so the command can't clean up
  first.
- **Batch files.** Name the `.cmd` or `.bat` file itself, including its extension, such as
  `["build.cmd"]`. With `append_files`, watchy quotes the file names so `build.cmd` receives a file
  named `a&calc.js` as a single argument. If a name can't be quoted safely, the command doesn't
  start and the log records that.
- **`cmd` with `append_files` is refused.** Windows allows `&` in file names, so for a file named
  `a&calc.js`, `["cmd", "/c", "build"]` would run `calc.js`. Name the batch file itself instead, or
  let the command read the names from standard input with `"stdin": "NAME_PER_LINE"`.
- **PowerShell with `append_files` needs a script.** Otherwise, PowerShell would run part of a file
  named `a;calc;.txt`. Write `["powershell", "-NoProfile", "-File", "lint.ps1"]`, and the script
  receives the file names as arguments. Before `-File`, watchy only accepts `-NoProfile`, `-NoLogo`,
  `-NonInteractive`, `-ExecutionPolicy`, and `-WindowStyle`.
- **Other shells.** `wsl` without `--exec` passes its arguments to a shell in the same way, and
  watchy doesn't notice that. Use `wsl --exec`, or let the command read the names from standard
  input.
- **Programs.** A command name without a directory is looked up on `PATH`, and only as an `.exe`
  if it has no extension. A relative path such as `tools\build.cmd` starts at the directory in
  which the command runs.
- **Programs that a batch file calls.** `cmd` normally searches the current directory first, so a
  repository with a `git.exe` in it could run instead of your `git`. Watchy turns that off for
  trigger commands. To run something from the current directory, write `.\`, as in `.\build.cmd`.
- **Many files.** With `append_files`, the whole command line (the program, its own arguments, the
  file names, and quoting) has to fit within 32,000 characters, or 7,500 characters for a batch
  file. `WATCHMAN_FILES_OVERFLOW` is `true` if some file names were left out. Names sent on
  standard input don't have this limit.
- **Environment variables.** `WATCHMAN_ROOT` and `WATCHMAN_RELATIVE_ROOT` use `/` between path
  components, matching daemon answers.

<!-- --8<-- [end:windows-triggers] -->

#### Paths

- Requests can use `/` or `\` between path components. A root has to be absolute and include a
  drive letter, such as `C:\src\repo`. `\\?\C:\src\repo` works too.
- Answers use `/`, matching Watchman: `C:/src/repo` for a root, and `dir/file` for a file inside
  it.
- Each root has one name regardless of how a client writes it, and answers use the casing that the
  directories have on the volume.
- `\\?\` stays in the answer if the path would mean something else without it, such as for a
  directory named `nul` or `name.` or for a path longer than 260 characters. Answers for those
  paths use `\`.
- In `ignore-dirs`, `ignore_dirs`, `relative_root`, and the `path`, `dirname`, and `name` query
  terms, `a\b` and `a/b` mean the same thing. Glob patterns only accept `/`.
- A file name that isn't valid UTF-16 only reaches BSER clients, encoded as WTF-8. For a JSON
  client, the same rules apply as for non-UTF-8 names on Unix.
- `ctime` is the time when the file was created, as in Watchman.

#### The change journal

Windows can keep a _change journal_ for a volume, recording each change, and watchy reads it in
addition to operating-system events. For example, if one program writes to `dir\file` while another
renames `dir`, the event for the write can carry the old path or not arrive at all, while the
journal still records the change.

**If the journal can't be used, watchy still works, but it can miss that kind of change** until
something else happens to the file. On ReFS, it can also report a deleted file as existing until
the next [check](#queries-that-dont-look-at-everything-p1-and-p3). Watchy then writes one warning to
the log for each root, and logs another line when the journal can be used again.
`watchy watchman debug-watcher-info C:\src\repo` shows the current state in `watchy_journal`.

A new volume has no journal until a program creates one. Watchy never creates one, because that is
a setting on the machine. To create a journal for `D:`, run this as administrator:

```powershell
fsutil usn createjournal m=33554432 a=8388608 D:
```

Watchy notices the new journal automatically, though this takes 30 seconds or more. A journal of
this size holds 32 MiB of records. If `dropped_records` in `debug-watcher-info` grows, a larger
journal helps.

#### Who can connect

Clients connect to a named pipe. `watchman get-sockname` returns its name in both `sockname` and
`named_pipe`, as Watchman does. Watchman also listens on a Unix domain socket on Windows and
returns its path in `unix_domain`, whereas watchy only provides the named pipe. Watchman's clients
for Rust, Node.js, and Python use the named pipe by default, though Python's `transport="unix"`
doesn't work with watchy on Windows.

Only one owner can use the pipe:

- Normally, that owner is you. Other users can't connect, and neither can your sandboxed programs,
  which Windows runs at _low integrity_.
- If you start watchy as administrator, the owner is the Administrators group. That daemon uses a
  different pipe and different files from your normal daemon, and your normal programs can't
  connect to it. Otherwise, any of your programs could make it run a trigger's command as
  administrator. An administrator's SSH session counts as this case too.

Because the state file holds your trigger commands, running as administrator restricts
`--statefile` to paths inside the state directory shown in the table below, where normal programs
can't change anything.

Watchy itself checks the pipe before sending anything, so it notices if another user or one of your
sandboxed programs has created a pipe with the daemon's name. A client that opens the pipe directly
has to perform this check itself.

| | Normally | As administrator |
| --- | --- | --- |
| State file, log | `%LOCALAPPDATA%\watchy` | `%ProgramData%\watchy-<your security ID>` |
| Config file | `%APPDATA%\watchy\config.toml` | `%ProgramData%\watchy-<your security ID>\watchy\config.toml` |

### Config files

Your own settings live in `$XDG_CONFIG_HOME/watchy/config.toml`, or in
`~/.config/watchy/config.toml` if `XDG_CONFIG_HOME` isn't set. Every setting is optional. This
example shows all of them:

```toml
# Only watch directories that have at least one of these files or directories. Without this,
# watchy watches any directory that a client asks for.
only-watch-directories-with = [".git", ".jj", ".watchmanconfig"]

# Never report these directories, or anything in them. The paths start at the watched directory.
ignore-dirs = ["target", "web/node_modules"]

# How long nothing may change before subscriptions and triggers hear about changes.
settle = "20ms"

# Stop watching a directory that nobody has used for this long. "never" is possible too.
idle-timeout = "5days"

# Read the metadata of the whole tree for each query. This finds changes without events, but it is
# much slower.
always-crawl = false

# How many directories watchy keeps open, for all watched directories together. Without this,
# watchy chooses a number that fits the system. This only has an effect on macOS.
max-open-directories = 4096

# A program that starts the daemon, instead of the command-line tool itself. It gets the options
# for the daemon as its arguments, and passes them on to `watchy daemon`.
start-daemon-with = "/usr/local/bin/start-watchy"
```

The values shown above for `settle`, `idle-timeout`, and `always-crawl` are the defaults. Some
notes:

- `settle` keeps subscriptions from receiving a separate message for each file in a large change.
  It doesn't promise that every file in a message has been quiet for the full settle time. A file
  that changes right before the message is built can still be included in it.
- Watchy parses `config.toml` strictly. If there's a mistake, the command-line tool tells you which
  line is wrong and what it expects, and no daemon starts until you fix it. A daemon that's already
  running keeps its existing settings, and commands still work with a warning. To apply new
  settings, run `watchy stop` and then `watchy start`.
- The program in `start-daemon-with` can be as short as this script:

  ```sh
  #!/bin/sh
  exec systemd-run --user --collect watchy daemon "$@"
  ```

- `--config-file` tells watchy to use a different config file, and the tool passes that path to any
  daemon it starts as well as to the program in `start-daemon-with`. If something else starts the
  daemon, such as systemd, the daemon may not see your `XDG_CONFIG_HOME`, so pass `--config-file`
  there. When the daemon starts, its log records which file it read. If the running daemon uses a
  different config file than the tool, every command prints a warning. (The `watchy_config` field
  in the answer to `get-sockname` shows the daemon's file.)
- `ignore-dirs` applies to every watched directory. With `ignore-dirs = ["target"]`,
  `/src/a/target` is ignored when `/src/a` is watched, but `/src/a/b/target` isn't. If a project
  also sets `ignore_dirs` of its own, both lists apply.
- When `only-watch-directories-with` is set, `watch-project` looks for those exact names in the
  order you list them. Otherwise, it looks for `.watchmanconfig`, `.hg`, `.git`, `.jj`, and
  `.svn`. It checks every directory up to `/` for each name before moving on to the next one, so
  a `.watchmanconfig` further up the tree wins over a closer `.git`. As in Watchman,
  `watch-project` fails if the matching directory also contains a file named `.nowatchman`. This
  setting doesn't end watches that already exist, but a new daemon won't restore watches that it
  forbids.
- Durations require a unit, for example `"500ms"`, `"90s"`, or `"1h 30min"`.
- `max-open-directories` is accepted on every operating system, so you can use the same config file
  everywhere.

As in Watchman, a project's own settings live in `.watchmanconfig` inside the watched directory
(the _root_). Project settings override yours, except that `ignore_dirs` adds to your list. Watchy
uses these settings and ignores all others: `content_hash_max_items`, `content_hash_warming`,
`enforce_unique_subscription_names`, `gc_age_seconds`, `gc_interval_seconds`,
`idle_reap_age_seconds`, `ignore_dirs`, `ignore_vcs`, `settle` (in milliseconds), and
`suppress_recrawl_warnings`. There is also `watchy_always_crawl`, which Watchman doesn't have
(described [below](#queries-that-dont-look-at-everything-p1-and-p3)).

As in Watchman, `.watchmanconfig` is only read when a watch starts. To pick up changes to it, end
the watch with `watchy unwatch` (which also deletes its triggers) and watch the directory again.
Run `watchy root-status --json` to see the active triggers, settings, and ignored directories for a
root.

#### Settings from Watchman's global files

Watchy doesn't use settings from `/etc/watchman.json`, `~/.watchman.json`, or the file named by
`WATCHMAN_CONFIG_FILE`. Because earlier versions did, the daemon still checks those locations when
it starts. If one of these files contains settings that watchy used to read, the daemon logs a
message once at startup. If one of them restricted watching with `root_restrict_files` or
`enforce_root_files`, the command that starts the daemon reports that too, until you set
`only-watch-directories-with`.

<!-- --8<-- [start:global-settings] -->

| Setting | Now |
|---|---|
| `root_restrict_files`, or `root_files` with `enforce_root_files` | `only-watch-directories-with` |
| `root_files` without `enforce_root_files` | Gone. `watch-project` uses a fixed list unless you set `only-watch-directories-with`. |
| `ignore_dirs` | `ignore-dirs` |
| `settle` | `settle`, with a unit |
| `idle_reap_age_seconds` | `idle-timeout`, with a unit, and `"never"` instead of 0 |
| `spawn_watchman_service` | `start-daemon-with` |
| `watchy_always_crawl` | `always-crawl` |
| `watchy_max_directory_fds` | `max-open-directories` |
| `content_hash_max_items`, `content_hash_warming`, `enforce_unique_subscription_names`, `gc_*`, `ignore_vcs`, `suppress_recrawl_warnings` | Only in a project's `.watchmanconfig` |
| `sock_access`, `sock_group`, `secondary_sock_group` | Gone. Only you and the superuser can use your daemon. |
| `illegal_fstypes`, `illegal_fstypes_advice` | Gone. |
| `min_acceptable_nice_value` | Gone. If the daemon has a low priority, the log includes a warning. |

<!-- --8<-- [end:global-settings] -->

### Versions

The `version` command answers with the version number of a Watchman release, because clients
compare it against the release that added a feature. The `buildinfo` field holds watchy's own
version.

After you update watchy, a daemon that's already running keeps running the old version until you
stop it with `watchy stop`. By contrast, on Linux, Watchman's daemon checks its executable once a
minute and exits if the file has been replaced.

### The command line of `watchy`

Run `watchy --help` to list all commands. These commands change state:

- **`watchy watch [DIR]`** watches `DIR` (or the current directory if omitted) and starts the
  daemon if it isn't running. Unlike `watch-project`, it doesn't look for the project that the
  directory belongs to. If a watched directory already contains it, the command says so and changes
  nothing. In both cases, it waits until the watch is saved and prints a warning if saving fails.
  The tool sends `["watch", DIR, {"unless_covered": true}]`, and the daemon's answer includes
  `is_new`. Without that option, `watch` behaves the same as in Watchman.
- **`watchy unwatch [DIR]`** ends a directory's watch. This also deletes its triggers, and the
  output says how many there were, if the daemon knows.
- **`watchy start`** starts the daemon if it isn't running and prints the path of its socket.
- **`watchy stop`** stops the daemon and returns once another daemon can start. The next daemon
  restores the watches. If the daemon can't save the latest changes to them, for example because
  the disk is full, it stops anyway and the command prints a warning. If the daemon is still
  running after a minute, the command fails. Because it only checks the elapsed time between its
  requests to the daemon, a daemon that accepts the connection and never answers makes it wait
  longer.
- **`watchy daemon`** runs the daemon in the current process until it's stopped, for use by service
  managers.

Use `--socket` to select another daemon. A socket path is all a separate daemon needs: with
`--socket /run/user/1000/test.sock`, its log and saved watches live in
`/run/user/1000/test.sock.files`, leaving your normal daemon untouched. On Windows, those files go
in a subdirectory of the state directory named after the pipe.

These commands only inspect state and never start the daemon:

- **`watchy`** with no subcommand shows a short status of the current directory, or of the daemon
  if the current directory isn't watched.
- **`watchy list`** lists the watched directories. A directory counts as "up to date" if watchy has
  read it, knows of no changes it is missing, and hasn't been catching up with changes for a second
  or more. A change that nothing has reported yet doesn't count.
- **`watchy socket`** prints the path of the socket, even when no daemon is running.
- **`watchy daemon-status`**, **`watchy root-status [PATH]`**, and **`watchy path-status PATH`**
  display the answers to [the commands of the same names](#commands-that-watchman-doesnt-have).
  Without `PATH`, `watchy root-status` checks the current directory. These commands fail if the
  daemon isn't running, but not if nothing watches the path.
- **`watchy doctor`** checks for [problems](#finding-and-fixing-problems). It can make changes only
  when you pass `--fix`.
- **`watchy version`** prints watchy's version.

Whether a command prints text or JSON, and what it reports, never depends on whether its output is
a terminal. Only the presentation changes: line width, and colors, which replace backticks.

**The text output is for humans and can change in any release.** Scripts should use `--json`. New
fields can appear in JSON output at any time, so ignore any fields you don't recognize. Existing
fields keep their names and meanings. New values can also appear in these fields:

<!-- --8<-- [start:new-json-values] -->

- the `source` of events, and the reasons in `losses`, `problem`, and `uncovered`
- the `source` of a setting or of an ignored directory, the `kind` of a limit, and `log`
- `outcome`, which reports how the last run of a trigger ended
- in `watchy doctor`: `check`, `by`, and `result` in both lists

<!-- --8<-- [end:new-json-values] -->

With `--json`, each command prints one line containing a JSON object (every field is described in
this [JSON Schema](../crates/cli/schemas/json-format-1.json)):

- `watch` includes the directory in `path`, the watched directory containing it in `root`, and
  `is_new`, which is `true` if the watch just started. `unwatch` has `root`, `socket` has `socket`,
  `stop` has `was_running`, and `version` has `version` and `program_modified`.
- `start` has `socket` and `is_new`. With `start-daemon-with`, `is_new` can be `null`, because
  watchy can't tell whether another command started the daemon.
- `list` puts an object for each root in `roots`, with its `path`, the number of `files`, and the
  number of triggers that failed in their last run (`failed_triggers`). Those numbers are `null`
  until they're known.
- `watchy` with no subcommand has either `root_status` or `daemon_status`, with the same contents
  as the command of that name. If the daemon isn't running, `daemon_status` is `null`.

Errors and warnings go to stderr. With `--json`, each one is a line containing an object with an
`error` or `warning` field. When a command fails, the error is the last line, though output from
the program in `start-daemon-with` can appear before it. There are four exit codes:

<!-- --8<-- [start:exit-codes] -->

| Code | Meaning |
| --- | --- |
| 0 | The command succeeded. |
| 1 | The command failed, or `watchy doctor` found something. |
| 2 | The command line has a mistake. |
| 3 | The daemon isn't running, and the command doesn't start it. |

<!-- --8<-- [end:exit-codes] -->

Text output uses colors in a terminal unless `NO_COLOR` is set, and `--color always` and
`--color never` override both. Watchman's command line has none of this and works as in Watchman.

### Running a command when files change

You can have the daemon run a command whenever matching files change by setting up a _trigger_. For
example, this runs `./build.sh` when Rust files change:

```bash
watchy watchman watch .
watchy watchman -- trigger . build '**/*.rs' -- ./build.sh
```

If files already match, `./build.sh` runs once for all of them. When you then change a matching
file such as `src/main.rs`, it runs again. Triggers combine changes, and without a matching file
the command doesn't run. Each run receives the names of the changed files as arguments and a JSON
list with more details about them on stdin.

The pattern has to match the whole path from the watched directory, so `*.rs` only matches files
directly in that directory, while `**/*.rs` also matches files in directories below it.

**A trigger can start itself again by writing a file that it matches.** Keep its outputs outside
the matched paths, or make the command write only when the contents differ.

These commands inspect the trigger and remove it:

```bash
watchy root-status
watchy watchman trigger-list .
watchy watchman trigger-del . build
```

No trigger runs while no daemon is running, and a file change doesn't start the daemon. See
["Triggers after a restart"](#other-differences) for what happens once the daemon runs again.

### Finding and fixing problems

`watchy doctor` checks for reasons why watchy may not work well, explains what each finding means,
and tells you how to fix it. It also works if the daemon isn't running or doesn't answer, and
nothing in it waits for more than a few seconds, for example for a network file system. So if a
command seems to hang, run `watchy doctor` in another terminal. A command you interrupt may have
taken effect anyway. Without `--fix`, `watchy doctor` only reads and doesn't run other programs.
Pass `--verbose` to list what is fine as well. It inspects:

- **The daemon**: whether it is running and answering, whether it is from the same build as this
  `watchy` binary, which other daemons you have (on Linux only), who can access the daemon's files,
  whether the saved watches exist and can be read, and whether saved triggers are waiting for a
  daemon that isn't running
- **inotify limits**: `max_user_watches` and `max_user_instances`
- **Programs**: whether the first `watchy` and the first `watchman` in your `PATH` are this program
- **Settings**: mistakes in `config.toml` and in each `.watchmanconfig`, changes that the daemon
  hasn't read yet, and whether the program in `start-daemon-with` can be run
- **Each watched directory**: whether it still exists and can be read, whether the daemon watches
  each directory in the state file, whether its file system reports changes, whether hard links
  make queries slow, and whether the last run of a trigger failed

Some findings are only notes: a missing `watchman`, another daemon that works, a `watchy` or
`watchman` that is a script, saved triggers while the daemon is stopped, and a directory in the
state file that the daemon doesn't watch (when the daemon may be using another state file). If
something couldn't be checked, `watchy doctor` says so rather than reporting it as fine. The exit
code is 0 if there is nothing to fix and everything could be checked, and 1 otherwise.

`watchy doctor --fix` shows each change watchy can make, asks for your confirmation, and runs
`doctor`'s checks again afterwards. It only makes changes that can't harm anything that works:

- **Restarting the daemon**: `watchy doctor --fix` restarts the daemon if it is from an older build
  or has old settings, but only on Linux and only if watchy started the daemon and would start it
  with the same options again. Otherwise, the daemon could lose its watches, so `watchy doctor`
  only tells you that it needs a restart. If another daemon has started since `watchy doctor`
  inspected it, `watchy doctor --fix` leaves the new daemon alone and says so. It also leaves the
  daemon alone in these cases:
  - No daemon could start again, because your settings have a mistake, the program in
    `start-daemon-with` can't be run, or the saved watches are from a newer version.
  - The daemon is newer than this `watchy` binary, is another build of the same version, or is too
    old to report which instance it is.
  - The daemon can't save its watches and triggers, or another program has changed its state file.
    A restart would lose the latest changes.
- **Tightening file permissions**: It removes other users' permissions on the daemon's files.
- **Raising inotify limits**: This requires an administrator. Watchy writes a file to
  `/etc/sysctl.d` and applies it. If watchy isn't allowed to do that, it shows the commands with
  `sudo` and runs them if you say yes to that prompt. In a container, the limits belong to the
  host, so `watchy doctor --fix` only shows the commands.

Passing `--yes` agrees to every change without asking, but never uses `sudo`. Instead, it shows the
commands for an administrator. `watchy doctor --fix` also never stops another daemon or a daemon
that doesn't answer, and only shows the command for that.

With `--json`, the `checks` array contains one object for each of `doctor`'s checks. Each object
has its name in `check`, a `result` (`fine`, `note`, `warning`, `problem`, or `unknown`), and what
was found in `what`. When there can be several entries with the same name, `subject` holds a
`directory` or a `process_id`, with `directory` set to `null` if the path isn't UTF-8. A `note`,
`warning`, or `problem` also includes `meaning` and `fix`: inside `fix`, `by` says who can make the
change (`watchy`, `administrator`, or `user`), and each item in `commands` has a `line`. As with
the text output, the message texts can change. Passing `--fix --json` requires `--yes` and adds a
`fixes` array whose entries have a `result` of `fixed`, `no_effect`, `failed`, or
`left_to_administrator`.

### Commands that Watchman doesn't have

Watchy adds status commands that report how watchy is doing. They never start the daemon, watch a
directory, or run a sync, and they still answer even while a sync hangs:

- **`daemon-status`** reports on the daemon itself: its version, memory usage, settings, limits,
  and the status of each root.
- **`root-status`** reports on the root containing a given path: whether events work, how long
  queries take, when background checks run, and which paths the system doesn't report every change
  for. For each trigger, it shows the command, which files it runs for, whether it is running, and
  when and how its last run ended. If that run failed, both `root-status` and `daemon-status`
  report a warning. The daemon only remembers this until it stops.
- **`path-status`** reports on a single path: whether watchy knows about it, whether watchy's view
  matches what is on disk, whether it is ignored and by which setting, and whether the system
  reports changes to it. It shows the size, permissions, owner, link count, timestamps, and inode
  number, listing both values where watchy and the disk differ. For a deleted path, it shows the
  last values watchy knew. It also includes the state of the root, because nothing is certain about
  a path while the root can't be read or has lost events. If the path is a symlink, `path-status`
  doesn't follow it.

For all three commands, watchy opens the root's directory to see whether it still exists. If a file
system doesn't answer within a second, the status says so.

[The command line](#the-command-line-of-watchy) prints these answers as text. Clients can also send
the commands over the socket in JSON or BSER, and `watchman root-status` prints the answer as JSON:

```json
["root-status", "/home/me/project"]
["daemon-status", {"protocol_version": 1}]
```

Some notes on the answers:

- **Versioning and schema**: Unlike Watchman's answers, the fields are typed and versioned, with
  the version reported in `protocol_version`. If the request omits `protocol_version` or sets it to
  `null`, the daemon answers in version 1. `watchy-hello` lists the versions the daemon speaks, and
  [Versions of watchy's own protocol](protocol-versions.md) explains how a client picks one. An
  unknown field in the options is an error. Every field is listed in the
  [JSON Schema](../crates/types/versions/schemas/v1.json). Fields ending in `_ms` and `_us` are in
  milliseconds and microseconds.
- **`stat` fields**: A `stat` describes the symlink itself, not its target, and its timestamps are
  in seconds and nanoseconds since 1970. `device` and `file` (the inode number, or the file ID on
  Windows) are 16 and 32 hex digits, because JSON and BSER can't represent every possible value. On
  Windows, `access` only says whether a file is read-only.
- **Users and groups**: Users and groups are numeric IDs. The text output shows their names if they
  appear in `/etc/passwd` and `/etc/group`, because asking the system for a name can hang.
- **Trigger definitions**: A trigger's `definition` holds its command and expression. It is always
  `null` in `daemon-status`, because commands can contain secrets, and in JSON it is also `null` if
  part of the command isn't UTF-8. `trigger-list` returns all the fields the trigger was created
  with.
- **Errors**: `watchy_error` holds the details of an error alongside the text in `error`.
- **Query timings**: `usual_us` is the median of the last 256 answered queries, and `slowest_us` is
  the slowest query since the watch began. Both exclude any `settle_period`.
- **Example paths**: `examples` holds up to three paths and is always empty in `daemon-status`. In
  JSON, paths that aren't UTF-8 are omitted.
- **Non-UTF-8 paths in JSON**: JSON can't represent a path that isn't UTF-8. `daemon-status` omits
  any root with a non-UTF-8 path and reports that in `warning`, and sets the socket, log, or config
  file path to `null` if it isn't UTF-8. Asking about such a root or a path inside it over JSON
  returns an error, so you have to use BSER instead.
- **Sensitive information**: Review an answer before sharing it. `daemon-status` includes the paths
  of the roots, socket, log, and config file, your settings, the ignored directories, and the names
  of subscriptions, triggers, and asserted states. `root-status` and `path-status` also include
  file names, and `root-status` includes trigger commands.
- **Permissions**: Only the user who started the daemon can run these status commands, while anyone
  who can connect can run `watchy-hello`.
- **Unknown values**: A field is `null` when watchy doesn't know its value, such as memory usage on
  systems other than Linux. On macOS and illumos, a subscription's `process_id` is `null`, as in
  `debug-status`.

There are also native commands that only the library uses for `Watchy::connect`: `watchy-watch`,
`watchy-query`, `watchy-sync`, `watchy-wait`, and `watchy-look-again`. The daemon only answers them
in BSER, and only for the user who started the daemon. Watchman clients and programs that call
`watch` after `Watchy::connect` share the same watches. For example, `watch-del` ends the watch for
those programs as well, and a watch isn't idle while one of them holds a handle to it. `watch_file`
and `watch_entries` never contact the daemon, and `Watchy::new` doesn't use it at all. See
[the design document](design.md#programs-that-use-the-daemon) for details.

## Larger differences

### Queries that don't look at everything (P1 and P3)

Like Watchman, watchy mostly looks at files that the operating system reports as changed. Some
paths have changes that the operating system doesn't report. We call these paths _uncovered_. The
[design](design.md#uncovered-paths-and-checks) has the complete list, and the most common cases
are:

- files on network file systems, FUSE, and virtual machine shared folders
- files with several hard links, when a program writes to one through another name
- files that the operating system can't watch because a limit was reached

Normally, a query first brings watchy's in-memory view of the tree up to date, which is called a
_sync_. Every query that syncs looks at uncovered paths before answering, so it finds changes to
them. Watchman doesn't do this, and its answers can miss a change. For hard links, looking at
uncovered paths only works for names that watchy knows (see
[below](#hard-links-that-watchy-hasnt-seen)). The trade-off is time: on a network file system, a
query looks at the whole tree. A query with a `sync_timeout` of `0` doesn't look at uncovered
paths, though if watchy hasn't read the tree yet, that first read still happens. The `clock`
command looks at uncovered paths only when the client gives it a `sync_timeout` other than `0`. To
make queries faster, add directories to `ignore_dirs`, but only ones whose files no client needs,
because changes in them are never reported.

These commands also look at uncovered paths:

- `flush-subscriptions`, because the client expects to have every earlier change once it finishes.
- `state-enter` and `state-leave`. Otherwise, a subscription that drops changes during an asserted
  state could drop a change from before the state that was only noticed later.
- `subscribe` for its first answer, and a new trigger before its command runs for the first time.

By contrast, `watch` and `watch-project` don't look at uncovered paths, because their answers don't
include files.

**Subscriptions and triggers hear about changes to uncovered paths late.** To find those changes
for them, watchy looks at uncovered paths in the background in a _background check_ (or _check_).
A check runs at most once every 10 seconds (30 seconds on illumos), and less often if a check is
slow: the time between two checks is 100 times as long as a check takes, up to 2 minutes, unless a
check takes longer than about 13 seconds. Checks only run if somebody has queried the root since
the last check, or if the root has subscriptions or triggers. Watchman doesn't run checks like
these.

**In three cases, queries also have to wait for a check.** Each case comes from an operating system
defect that hides a change:

- on macOS, deleted files that once had several hard links, in directories that watchy doesn't keep
  open (see [below](#open-directories-on-macos))
- on illumos, changes that were already in progress when watchy started watching the file
- on Windows, files on ReFS that were deleted while a program had them open, if watchy can't read
  the volume's change journal

So the first query after a long pause can miss one of these changes.

To see when checks run, inspect `watchy_checks` in the output of
`watchy watchman debug-root-status /path/to/root`:

- `ms_since_last` is how long ago the last check started. That check found every change from before
  it started, as far as a check can find it. Reading the metadata of the whole tree (a _crawl_)
  counts as a check, unless it happened only because the root itself changed.
- `last_took_ms` is how long that check took, excluding time spent waiting for events or a thread.
- `ms_until_next` is the time until the next check is due. It is `null` if no check is planned,
  because the tree hasn't been read yet, every path has events, nobody is using the root, or syncs
  are failing.

The same command lists the count of uncovered paths for each reason under `watchy_uncovered`.
Answers include a `warning` for only two of these reasons: a limit or error that stops the
operating system from watching something, and a file system that doesn't report every change. All
other reasons, such as several hard links, mount points, and `unregistered`, get no warning. (Paths
that can't be read have a warning of their own.) The numbers count what a check looks at, so a
directory that the operating system can't watch counts as one even though every query also has to
look at all the files inside it. A new warning, or a warning going away, doesn't send a
subscription message on its own. Instead, the next message about files carries the current warning.

On macOS, there are two more cases, and nothing indicates when they happen. (The design lists other
cases under ["Known limits"](design.md#known-limits).)

- **The event for a change is late.** Watchy reports the change when its event arrives. After a
  short burst of changes, this took less than a millisecond in our tests, but it can take minutes
  when the operating system falls far behind with its events. One very busy process is enough to
  cause that, for example a process that replaces the same file thousands of times per second.
- **A program writes to a file and keeps it open.** Watchy sees the change when the file is closed.

The [design](design.md#macos-fsevents) has measurements.

If you can't accept these limits, set `watchy_always_crawl` to `true` in `.watchmanconfig`, or set
`always-crawl = true` in `config.toml` to apply it to every root. With this setting, every query
that syncs crawls the whole tree, so it finds all of these changes. For large trees, this makes
queries much slower. Subscriptions and triggers still wait for events and checks, so they can still
hear about these changes late unless a query finds them first.

#### Hard links that watchy hasn't seen

On Linux, once watchy has seen that a file has several hard links, it looks at the names it knows
before answering a query that syncs. This catches writes made through another name, which Linux
doesn't report to the watched directory.

If a file later gets another name outside the watch, or inside a directory that watchy skips,
watchy can miss writes through that name indefinitely. That can leave `jj status` clean or a build
out of date. For example, this happens when one tool links a source file into a directory in
`ignore_dirs` and another tool writes to that copy in place. The same can happen on macOS.

If your tools do this, set `watchy_always_crawl` in `.watchmanconfig` as described above. The
setting applies from when the watch starts. In the library, use `SyncMode::Crawl`. To see what jj
reports without watchy, run `jj --config fsmonitor.backend=none status`.

### Open directories on macOS

On macOS, watchy keeps directories open because the kernel then reports every change to the names
in them. For directories that aren't open, watchy can miss at first that a file is gone if the file
ever had several hard links. A check finds it.

The `max-open-directories` setting in `config.toml` limits how many directories the whole daemon
may keep open, and setting it to `0` keeps none open. By default, the limit is the smallest of a
quarter of the files the daemon can have open, an eighth of `kern.maxfiles`, and 8,192. The daemon
raises its own limit on open files as far as the operating system allows, and logs how many files
it can have open and how many directories it keeps open at most. If the daemon runs out of file
descriptors, it uses fewer for some minutes. If `max-open-directories` is set higher than what is
possible, watchy still leaves some descriptors for everything else.

To see whether a higher limit would help, run `watchy watchman debug-root-status /path/to/root`. In
`watchy_uncovered`, `unregistered` is the number of directories that aren't open. Ignored
directories count too, because a file in one can have a second name that isn't ignored.

The `max-open-directories` setting only has an effect on macOS, and other operating systems ignore
it. On Linux, the limits that matter are the `fs.inotify.max_user_watches` sysctl and the
`fs.inotify.max_user_instances` sysctl, which limits how many roots there can be. On illumos, the
limit is the `process.max-port-events` resource control.

### Files that stop matching are reported (P2)

Suppose a client asks for files with `["type", "f"]` and later asks what changed since then. If the
file `foo` was replaced with a directory in between, Watchman's answer doesn't mention `foo`
because a directory doesn't match, so the client keeps `foo` in its list of files forever.

Watchy reports `foo` with `"exists": false`. It does this for every path that changed, doesn't
match now, and could have matched at the point marked by the token from an earlier answer (the
client's _clock_, passed as `since`). Subscriptions work the same way.

Watchy remembers only a little about earlier states:

- If a file has existed since before the clock, watchy knows that it had the same type then.
- If the path is new, watchy knows that nothing was there.
- Watchy doesn't know earlier sizes or timestamps, or what was there before a file that was deleted
  and created again.

So a client can hear that a path is gone even though it never had that path. With terms on names,
types, or `empty`, this is rare because files don't often change their type or become empty. With a
term such as `["size", "gt", 10000]`, every small file that changes is reported this way. The other
fields of such a path hold its current values.

An expression can contain a `since` term with a clock so old that watchy has forgotten deletions
from after it. Every file counts as changed since such a clock, so files can start to match without
changing. The next answer is then a complete list, with `is_fresh_instance` set to `true`. A
subscription receives this complete list as soon as watchy forgets deletions from after that clock,
even if no file changes.

There are four exceptions where P2 doesn't hold:

- **The query doesn't ask for the `exists` field.** The client couldn't tell these paths from ones
  that match, so watchy leaves them out.
- **The expression has an `exists` term.** The client has already said which files it wants to hear
  about: ones that exist, or ones that don't.
- **Triggers.** A trigger's command receives the files that match, and nothing else.
- **A `query` with `since` and also `glob`, `path`, or `suffix`.** As in Watchman, the answer
  includes the files that changed (whether or not `glob` and the others choose them) as well as all
  of the chosen files. So a client can't keep its list of chosen files up to date with such
  answers.

### Queries report some files that didn't change (P3)

A file can change twice within one step of its timestamp granularity, leaving the second change
invisible in its metadata. So when watchy has to read part of a tree again, it also reports the
files there that were written less than about two seconds before watchy last looked at them. This
happens after `debug-recrawl`. Watchman compares only the metadata.

If `always-crawl` is set, this also happens with ordinary changes, because each query then reads
the whole tree. So queries can report a newly written file several times within about two seconds.
A subscription or trigger only gets it again after the next check, and once more after the check
that follows if the first check came within two seconds of the save. After an asserted state that
drops changes, a subscription can also list a file that was written during the state.

When a file is deleted or renamed, watchy also reports any files in the same directory whose names
differ from its old name only in case or Unicode normalization (such as `a` when `A` is deleted),
because some volumes treat those as the same name.

### Files that come and go are reported each time (P3)

If a file is created and deleted between two queries, both watchy and Watchman report it with
`"exists": false`, because a client could have seen it in between. Watchman only does this for a
file it has never seen before. If Watchman knows the file from before and has already marked it as
deleted, it says nothing the second time. Watchy reports each deletion.

For a file that watchy never saw, fields such as `size` and `mode` are `null` and the file's type
is unknown. So even with a term such as `["type", "f"]`, watchy still reports the file. On illumos,
events don't name these files, so they aren't reported there. The [design](design.md#known-limits)
lists the other exceptions.

### Directories are reported so that clients look there (P3)

Some clients, such as jj, treat the paths in an answer as a list of files to inspect on disk. The
[design](design.md#clients-that-look-at-the-disk) explains what those clients have to do so they
never keep a file that is gone or miss one that exists. Two rules matter most:

- When a directory is reported, list it and drop any names that are no longer there. When a path is
  no longer a directory, forget everything below it.
- Don't filter directories out of the query, for example with `["type", "f"]`.

To support this, watchy reports more than Watchman does: after a directory is renamed, replaced, or
has its attributes changed, watchy reports everything below it, even if nothing underneath looks
different.

Watchy never reports the root itself or the directory named by `relative_root`, so a client that
inspects files on disk has to list the root (or `relative_root` directory) after every answer. If
the client uses a subscription, it should set `watchy_directory_changes` to `true`. With that
option enabled, watchy sends a message whenever that directory changes, for example when a direct
child is created or removed. If no files match the query, `files` is an empty list. The client
still has to list the directory after every message, because nothing in a message says whether the
directory itself changed. Because Watchman ignores `watchy_directory_changes`, a client can check
for the capability of the same name.

**Without `watchy_directory_changes`, and for queries and triggers, there is no sign of these
directory changes,** as in Watchman. As a result, jj can keep a file that was directly in the root
for a moment if the operating system didn't report which file changed. That can happen on illumos,
or if the root isn't watched (for example, because the limit on inotify watches has been reached).

### Hashes belong to the state that was reported (P3)

`content.sha1hex` is the hash of the file that the other fields describe, so watchy compares the
open file with the reported state before and after reading its contents and reruns the query if
they differ. If the file still differs after five more tries (for example, a log file that is
constantly being written to), watchy returns `{"error": "..."}` for that field. It returns the same
error object if the query's `sync_timeout` expires before it can rerun the query. A query with a
`sync_timeout` of `0` never reruns, because doing so would require waiting for a sync.
`symlink_target` works the same way. Note that a content read that hangs can still take longer than
`sync_timeout`, including during the first `subscribe`.

Checking the file before and after reading also catches changes that generated no operating-system
event, such as a write through another hard link.

Even with this check, the hash can still reflect a mix of old and new contents if another write
happens while watchy is reading the file and leaves the size and all timestamps unchanged because
the file was written just before. The event for that write gives the file a new hash in the next
query.

Watchy reuses a cached hash only if nothing has reported a change to the file since it was
computed, whereas Watchman also reuses a cached hash when the size and modification time haven't
changed.

For a symlink, Watchman returns the hash of the symlink's target, while watchy returns `null`
because the symlink's target can change without the symlink itself changing.

### Directories that can't be read (P5)

When a directory can't be read, watchy reports everything below it as deleted and includes a
`warning`, as Watchman does. Unlike Watchman, watchy clears the warning once the directory can be
read again. Files that still exist are then reported as new, and files deleted while the directory
was unreadable are reported as deleted a second time because the client could have seen them in the
meantime. Watchman reports those deleted files only once.

When a path's metadata can't be read, watchy reports the path as existing and includes a `warning`.
Its `type` is `?`, `content.sha1hex` and `symlink_target` are each an object with an `error`, and
the size, timestamps, and other metadata fields are `null`.

Subscriptions receive these warnings too. If a path stops or starts being readable and no file has
changed as far as the client is concerned, watchy still sends a message with an empty `files` list.
Such a message without a `warning` means everything can be read again. Watchman doesn't send
messages without files.

### Events that were lost (P5)

When too many events queue up, for example during a large build, the operating system drops events.
Watchy then has to crawl (read the whole tree again), and queries that need up-to-date results wait
for that crawl to finish. Afterward, any query with a `since` from before the loss receives a
complete list with `is_fresh_instance` set to `true`, whether `since` is a clock, a named cursor,
or a time. Subscriptions and triggers receive a complete list as well. Watchman crawls the tree and
sends only the differences, which means a client that looks at files itself can miss that a file it
saw is gone. The [design](design.md#clocks-and-queries) has the details. `debug-recrawl` isn't a
loss, so clocks from before it still work.

Until the crawl finishes, a query with a `sync_timeout` of `0` doesn't wait for it, so its answer
can include some newer changes while missing older ones. That answer includes a `warning` with the
clock since when changes can be missing. (On macOS, events can arrive late, so an older change can
be missing too.) The answers to `clock` and `flush-subscriptions` include the `warning` as well,
whereas Watchman never puts a `warning` in the answer to `clock`.

If a root has subscriptions or triggers, watchy starts crawling as soon as it notices the loss and
reports changes to them only after the crawl finishes. If events are lost again during that crawl
or soon after it, watchy pauses before crawling again: the first pause is 10 seconds (30 seconds on
illumos), and each pause after that doubles, up to two minutes. In the meantime, subscriptions
receive a message with the `warning`, even if `files` is empty, and the missing changes arrive in a
later message. The first message without the `warning` means nothing is missing anymore. Triggers
don't run in the meantime.

### Changes that can't be read (P5)

Sometimes watchy can't look at a root for a while, for example because the daemon has too many open
files. While this lasts, queries that need up-to-date results fail, and other answers about the
root include a `warning`. If the problem continues for a minute, watchy ends subscriptions to the
root and sends their clients a message with `canceled` set to `true` and the reason in `error`. If
watchy can read the root again before a minute is up, each subscription whose last message had the
`warning` gets another message, even if `files` is empty. The watch and its triggers remain, and
triggers run once watchy can read the changes.

### Queries relative to a merge base (P6)

When `since` includes `scm`, the answer lists the files that differ from a _merge base_, such as
the newest commit that the working copy shares with `main`. Watchy supports this for Git and jj,
and differs from Watchman in these ways:

- **Files that Watchman leaves out are listed.** Watchy includes files that Git doesn't track yet
  and the old names of files renamed with `git mv`. New and deleted directories are listed too, so
  use `["type", "f"]` if you only want files.
- **Watchy notices a new merge base even when `.git/index` hasn't changed.** Watchman caches the
  merge base until `.git/index` changes, so it misses branch moves from `git fetch` or
  `git branch -f`. Watchy doesn't miss those moves, though a subscription only checks after
  something in the root has changed, or on `flush-subscriptions` (even if nothing has changed). If
  only a branch moves (for example after `git push`, `git branch -f`, or `git update-ref`), the
  subscription learns about the new merge base later. While a state in the subscription's `drop` is
  asserted, watchy doesn't check the merge base, not even on `flush-subscriptions`, so a message
  with held changes from before that state has the last known merge base.
- **More repositories work.** The root can be a directory inside the repository, and the repository
  can be a worktree or use SHA-256.
- **`glob`, `path`, and `suffix` still select files when the merge base is new.** The answer
  includes both the files that differ from the merge base and all files selected by those options,
  whereas Watchman lists only the files that differ. When the merge base is the same as in `since`,
  both daemons include the selected files too.
- **A subscription still gets changes if Git or jj fails.** If Git or jj fails (for example because
  the branch was deleted) or times out, watchy sends the changes since the last message, the last
  known merge base in `clock`, and a `warning` saying what failed. The time limit is a minute for
  messages watchy sends by itself, and what is left of `sync_timeout` for `flush-subscriptions`. On
  the first failure, the client receives that message even if `files` is empty. Each
  `flush-subscriptions` during which Git or jj fails also sends a message with the `warning` even if
  `files` is empty, except while a state in `drop` is asserted (because watchy doesn't check the
  merge base then). Watchy tries again after the next change in the root and on each
  `flush-subscriptions`. Once it succeeds, the client receives a message without the `warning`, even
  if `files` is empty. Watchman also tries again after the next change, but it only logs the error
  and sends the client no changes until then. For the first answer to `subscribe`, the time limit is
  what is left of its own `sync_timeout`, and if Git or jj fails or times out, `subscribe` itself
  fails.
- **A subscription waits for Git's lock file, even if `defer_vcs` is `false`.** When watchy handles
  news that something has changed and sees the lock file, it defers the update until the file is
  gone. This makes comparing files in the middle of a checkout unlikely, though a checkout can
  still start right afterward. The answer to `subscribe` and the message for `flush-subscriptions`
  don't wait.
- **The lock-file wait only works at the top of an ordinary Git working copy.** Watchy looks for
  `.git/index.lock` in the root. In a Git worktree, or when the root is below the top of a
  repository, the lock file is outside the root. Also, jj releases Git's lock before it changes the
  files. In all of these cases, an update can arrive in the middle of a checkout, and the files
  that change afterward arrive in a later message. The same applies to triggers and to `defer_vcs`
  in other subscriptions.
- **A merge base with conflicts is an error.** In jj, a commit can have conflicts, in which case
  there is no tree to compare the files with.

As in Watchman, `is_fresh_instance` depends only on the clock in `since`: it is `true` if there is
no clock, or if watchy doesn't know what has changed since then (for example after a restart). That
means `is_fresh_instance` can be `true` even when the answer only lists the files that differ from
a new merge base, and an unchanged merge base can still come with a complete list or with
suppressed files. Because of this, a client has to inspect an answer in this order:

<!-- --8<-- [start:merge-base-answers] -->

1. If `is_fresh_instance` is `true` and the client asked for `empty_on_fresh_instance`, `files` is
   empty (whether the merge base changed or not). The client forgets what it knows and has to find
   the files another way. To get the files that differ, it can send the query again without
   `mergebase` and without `empty_on_fresh_instance`.
2. Otherwise, if the client sent no `mergebase`, or if the `mergebase` in the answer's `clock` is
   different, `files` contains everything that differs from the commit in the answer. The client
   starts from that commit's tree and applies `files`, **even if `is_fresh_instance` is `true`**. A
   client that clears its list first loses every file that doesn't differ.
3. Otherwise, the merge base is unchanged. If `is_fresh_instance` is `true`, `files` is a complete
   list. If `is_fresh_instance` is `false`, `files` contains only the changes since the clock, so
   the client keeps what it knows from earlier answers. For example, if `x` differs from the merge
   base and `y` then changes, the next answer only lists `y`.

<!-- --8<-- [end:merge-base-answers] -->

For a subscription, compare the answer's `mergebase` with the one from the previous message. As
described above, the merge base in a message can be out of date, so a client that needs the current
merge base has to send a `query`, which fails if Git or jj fails.

The daemon runs `git`, and also runs `jj` in a jj repository, so they have to be in its `PATH`.

`mergebase-with` accepts anything that `git rev-parse` recognizes as a commit name. In a jj
repository, it can also be a revset that resolves to one commit, such as `main@origin` or
`trunk()`. If only `.jj` is present, watchy always reads the name as a revset. If a `.git`
directory sits beside `.jj` (as jj creates by default), watchy resolves the name the way Git does
and passes only names that Git doesn't recognize to jj. For example, `@` means Git's `HEAD` there,
which is the parent of jj's working-copy commit. Watchy never triggers a jj snapshot of the working
copy.

### The root is replaced

If the root or a directory above it is deleted or renamed, the watch ends once watchy finds that
the root is gone. As in Watchman, subscribers get a message with `canceled` set to `true`, and
watchy also includes `reason`. The root's triggers are removed (as in Watchman), and watching the
path again doesn't bring them back. If the root had any triggers, watchy logs a warning with their
names.

Linux and illumos don't report when a directory above the root is renamed. If the root has
subscriptions or triggers, watchy looks for that once a second. Otherwise, it only notices at the
next change below the root, or at the next query that finds something at the root's path. Until
then, `watch-list` still lists the root, and a query with a `sync_timeout` of 0 can return old
results.

If another directory is at the root's path by the time watchy looks, watchy watches the new
directory and reports the differences. Watchman ends the watch in some of these cases, while in
others the next query times out.

If a directory above the root is replaced with a symlink, the root has a new path. Watchy ends the
watch and puts the new path in `reason`. A client that watches the old path again gets the new path
in the answer.

### Timestamps as `since`

A client can pass a Unix timestamp as `since`. The answer is a complete list with
`is_fresh_instance` set to `true` if deleted files from after that timestamp have been forgotten,
or if the timestamp is from before watchy first read the whole tree (the second in which that
happened counts as before). Watchman omits the deletions in both cases without saying so.

**A timestamp is less exact than a clock,** because the client could have received its list at any
moment within that second. As a result, a non-fresh answer includes every change from that second
onward, whether it happened before or after the client's list:

- It can list files that the client already knows about.
- It lists a path that doesn't match with `exists` set to `false`, even if the client never had it
  (for example, a file that was created in that second and is now deleted).
- `new` is `true` for a file created in that second or later, even if the client already has it.

The answer can also include changes from before that timestamp, mostly after hours without a
change, because the system clock could have been set back in the meantime (see "When the clock is
set back" in [the design](design.md#when-the-clock-is-set-back)).

A `since` term in an expression works the same way when given a timestamp, such as `["since",
1798550000]`. It matches every file that changed since then, and it can also match files that
changed earlier. With `not` around it, the opposite holds, so `["not", ["since", 1798550000]]` can
leave out files that last changed before that timestamp. If you need exact answers, use a clock
instead of a timestamp. (The `mtime` and `ctime` fields compare the file's own timestamps, which
are exact too.)

### When a state begins and ends

`state-enter` and `state-leave` only answer once watchy is up to date. As a result, changes a
client makes after the answer to `state-enter` belong to the asserted state, and changes after the
answer to `state-leave` don't. Subscribers have been notified by then. (As in Watchman, a client
that has a subscription itself gets the command answer first.) If another client is in the middle
of leaving a state with the same name, `state-enter` waits and only answers once that state has
ended. Watchman instead answers first and then waits until it is up to date. If the client changes
something in the meantime, that change can count as happening before the state change, and a
subscription that drops changes can lose it.

If the sync fails or takes longer than `sync_timeout`, `state-enter` fails and the state doesn't
begin, while `state-leave` ends the state anyway and includes a `warning` in its answer. Finding
the root counts toward `sync_timeout` too. Watchman doesn't use `sync_timeout` here. If its sync
fails, the client isn't told, and after a `state-leave`, subscribers never hear that the state has
ended. Both daemons sync even when `sync_timeout` is 0.

One connection can be in states with the same name on several roots. In Watchman, the second
`state-enter` fails with an error.

### Dropped states

A subscription can name states during which changes are dropped (`drop`), and other states during
which changes are deferred (`defer`). When a state that drops changes begins, watchy first sends
the changes from before it, whereas Watchman can lose those. Both daemons skip changes made during
the state.

If the changes from before the state can't be sent yet, for example because another state defers
them, watchy keeps them and sends them later. Suppose a subscription has `"defer": ["build"]` and
`"drop": ["checkout"]`:

1. `build` begins, and `a` changes.
2. `checkout` begins, `b` changes, and `checkout` ends.
3. `build` ends. Watchy now reports `a`, but not `b`. Watchman reports neither.

If a file changes both before and during `checkout`, watchy reports it too. While `checkout` is
still asserted, `flush-subscriptions` also sends the changes from before `checkout` and lists the
subscription under `dropped`. In a message that only has changes from before the dropped state,
the `clock` is older than any change that still has to be sent, so a client can subscribe again
from that clock without losing a change as long as it names the same states in `drop`.
Resubscribing from that clock can also deliver changes from during the state.

A file deleted during a dropped state can still be in the client's list. If something else is later
at that path and doesn't match, watchy reports the path with `exists` set to `false` (if the client
asked for that field). As a result, a subscription with `drop` can also be told that a path is gone
even if it never had that path.

A client can still get changes from during a dropped state if the daemon has fallen behind with
that client when the state begins, for example because it is busy with a long query. In that case,
watchy sends too much, but never too little.

### Going on from the clock of a subscription

A client can save the `clock` from each subscription message and later subscribe again with that
clock as `since`, for example after a crash. It then gets every change it hasn't been sent yet, and
possibly some changes a second time. This also holds for state messages, which is where watchy
differs from Watchman. Suppose a subscription has `"defer": ["build"]`:

1. `build` begins, `a` changes, and `build` ends.
2. The client receives the `state-leave` message, saves its `clock`, and crashes.
3. The client subscribes again with that clock as `since`. Watchy now reports `a`.

In Watchman, the `clock` in that `state-leave` message is from the moment `build` ended, so the
client never hears about `a`. In watchy, the `clock` in a `state-enter` or `state-leave` message
marks the point up to which the subscription has sent changes, which can be long before the state
began or ended. Watchman's documentation says that a client can use the two clocks to find what
changed during the state. In watchy, that only works if the subscription has the state in `drop`
and nothing from before the state is still waiting to be sent.

Some other clocks to keep in mind:

- **The answer to `subscribe`** has the same clock as the first message with files, which arrives
  right after it (as in Watchman). So a client must not save this clock before handling that first
  message.
- **With `scm`**, the clock in a state message has no merge base, as in Watchman. To continue
  relative to the merge base, use the clock from a message with `files`.
- **Messages with `canceled`** have no clock. The previous clock is still the right one to use.

## Statistics

`watchy daemon-status` and `watchy root-status` are
[for people](#commands-that-watchman-doesnt-have). For more detailed numbers, run
`watchy watchman debug-status`. It answers even while a sync or a file system hangs, and it
doesn't start a sync. Its answer follows Watchman's format, with watchy-only fields starting with
`watchy_`:

```json
{
    "clients": [{"peer": {"pid": 3006594}, "since": 1798451057}],
    "roots": [
        {
            "path": "/home/me/project",
            "watcher": "inotify",
            "uptime": 2,
            "case_sensitive": true,
            "done_initial": true,
            "cancelled": false,
            "crawl-status": "crawl completed 2051ms ago, and took 538ms",
            "recrawl_info": {"count": 0},
            "queries": [],
            "watchy_queries": {
                "count": 3,
                "not_recorded": 0,
                "recent": [
                    {
                        "client-pid": 3006534,
                        "files": 30000,
                        "ms_ago": 2011,
                        "took_ms": 14.68,
                        "waited_for_sync_ms": 0.17
                    }
                ]
            },
            "watchy_syncs": {
                "count": 7,
                "failed": 0,
                "full_rereads": {"the first read of the tree": 1},
                "last_took_ms": 0.16,
                "slowest_took_ms": 538.6,
                "ms_since_last": 23,
                "running_for_ms": null
            },
            "watchy_checks": {"last_took_ms": 537, "ms_since_last": 2590, "ms_until_next": null},
            "watchy_uncovered": {},
            "watchy_view": {
                "files": 99999,
                "directories": 13030,
                "deleted": 1
            }
        }
    ],
    "watchy_process": {"memory_bytes": 22704128, "peak_memory_bytes": 27602944},
    "version": "2026.12.14.00"
}
```

- **`queries`** lists the queries currently running, with `state` showing what each one is doing:
  `WaitingForSettle`, `WaitingForCookieSync` (waiting for a sync), or `Generating` (which also
  includes waiting for Git or jj, and starting over because a file changed).
- **`watchy_queries`** counts the queries since the watch began and lists the last 20 finished
  queries, newest first (the example above omits two). `files` is `null` if the query failed or its
  client disconnected. `waited_for_sync_ms` doesn't include any `settle_period`. If hundreds of
  queries start at almost the same time, some are only counted, and `not_recorded` says how many.
  Queries for subscriptions and triggers aren't counted, except for a subscription's first query.
- **`watchy_syncs`** includes background syncs. `failed` counts failed syncs, while the other
  numbers only apply to syncs that succeeded. `full_rereads` breaks down how often watchy read the
  whole tree and why. Besides the first read, watchy reads the whole tree when a client or a
  setting asks for it, when the root was replaced with another directory, when access to the root
  may have changed (its permissions, owner, group, or ACL), and after events were lost or arrived
  too late. If the count for lost or late events keeps growing, queries are slower than they should
  be. `running_for_ms` is `null` unless a sync is running now.
- **`watchy_view`** counts how many files and directories watchy has in memory, including the root
  but not ignored paths. `deleted` is the number of deleted files and directories watchy remembers.
- **`watchy_process`** reports the memory usage of the whole daemon. It's empty except on Linux.

`watchy_uncovered` and `watchy_checks` are explained
[above](#queries-that-dont-look-at-everything-p1-and-p3).

`watchy watchman debug-root-status /path/to/root` returns the same fields for a single root.
`watchy watchman debug-watcher-info /path/to/root` reports event counts as of the last sync in its
`watcher` object: `total_event_count`, `watchy_watches` (the number of files and directories watchy
has registered with the operating system), and `watchy_lost_events` (how often watchy noticed that
events were lost, or might have been). If watchy can't get these numbers, for example because the
watch is ending, the whole `watcher` object and `view` are `null` (individual numbers are never
`null`). Two more fields are about [Windows](#the-change-journal), and both are missing when
`watcher` is `null`:

- **`watchy_journal`** reports in `state` whether watchy uses the volume's change journal:
  - `reading`: watchy is using the journal.
  - `unusable`: watchy tried to use the journal and failed. `error` gives the reason, and
    `failed_step` is `ask` if Windows didn't tell watchy about the journal at all, or `read` if
    reading it failed.
  - `not_needed`: other operating systems have no change journal. This is also the state while the
    root can't be opened.
- **`watchy_volume`** is `null` except on Windows, where it has:
  - `file_system`: `NTFS`, `ReFS`, `other`, or `unknown` with an error.
  - `listings_without_ids`: `true` if Windows lists directories without file IDs even though the
    file system has them. When that happens, queries are slower in directories with many files.
  - `journal_losses`: counts how often journal records were missing: the journal was deleted and
    recreated (`made_again`), dropped records that watchy hadn't read yet (`dropped_records`),
    moved back to an earlier position (`behind`), could no longer be used (`failed`), or could be
    used again (`came_back`). After each of these, one query has to look at every file and is slow.

These answers include root paths, but no file names and no queries, so you can share them. On
macOS and illumos, watchy doesn't know a client's process, so `peer` and `client-pid` are `null`.

Watchy omits some fields that Watchman includes:

- A client's command line (because it can name files) and its `state`.
- For a running query, its `query` and `request-id`, along with how long it took to find the
  files, render them, and wait for a lock.
- A root's `fstype`, because asking for it can hang if a network file system doesn't answer.
- Fields that wouldn't mean anything in watchy: cookie fields, `enable_parallel_crawl`, and
  everything in `recrawl_info` except `count`.

Two other commands also have fewer fields than Watchman. `debug-get-subscriptions` only returns
`subscribers`, with the `info` of each. `debug-contenthash` omits `cacheShare`, `cacheErase`, and
`clearCount`, and its `cacheLoad` is the same number as `cacheStore` (in Watchman, `cacheLoad`
counts every lookup).

## Other differences

- **No cookie files in the root.** Watchy doesn't write to the root. To tell when it is up to date,
  Watchman creates a file whose name starts with `.watchman-cookie-` inside the root and waits for
  the event for it (a _cookie file_). Watchy uses cookie files only on macOS, and places them in a
  private temporary directory instead. As a result, `cookie_files` is always an empty list, and a
  file whose name starts with `.watchman-cookie-` is reported like any other.
- **`watch-project` in an ignored directory.** Watchy only picks an existing watch or project that
  doesn't ignore the requested directory, and watches the directory itself if none qualifies. For
  example, suppose `/p` is watched and its `.watchmanconfig` has `"ignore_dirs": ["node_modules"]`.
  For `/p/node_modules/lib`, Watchman still picks the watch of `/p`, even though that watch reports
  nothing in `node_modules` and queries find no files.
- **`watch-project` with nested watches.** When several watches contain the requested directory,
  watchy always picks the outermost one, whereas Watchman can pick any of them.
- **Other file systems mounted below the root.** When another file system is mounted in a directory
  below the root, watchy reports the files on it too, whereas Watchman only reports the mount point
  directory itself by default (except on Windows). Watchy ignores `allow_crawling_other_mounts`. To
  leave out a mounted directory, add it to `ignore_dirs`.
- **File names that aren't UTF-8.** Only BSER clients receive non-UTF-8 file names, as their exact
  bytes. Because JSON strings must be Unicode, a JSON answer omits these files and reports in
  `warning` how many were left out. This also applies to subscriptions, deleted files, and queries
  that don't ask for the `name` field. If only non-UTF-8 files change, a subscription still
  receives a message with an empty `files` list and the `warning`. (Watchman 4.9.0 sent no answer
  when we tried a JSON query whose result included a non-UTF-8 file name.)
  - A symlink whose target isn't UTF-8 is still listed, with `symlink_target` set to `null` in
    JSON, and `warning` includes the count of these too.
  - `watch-list` and `watch-del-all` omit non-UTF-8 roots in the same way. Any other field
    containing a non-UTF-8 string, such as the `metadata` of an asserted state, is omitted as a
    whole and named in `warning`.
  - When a trigger receives JSON on stdin, non-UTF-8 files are omitted and `WATCHY_WARNING` says
    so. With `append_files` or `NAME_PER_LINE`, the trigger receives all names as they are. A
    trigger still runs when only non-UTF-8 files change, so its JSON input can be an empty list.
  - A client counts as having been told about the omitted files. If it later switches to BSER, it
    must query without `since` to receive them.
  - Error and warning messages can include file paths, where non-UTF-8 bytes are shown as ``.
  - Neither JSON requests nor config files can contain non-UTF-8 bytes.
- **Layout of the tool's output.** `watchy watchman` prints each JSON message on one line unless
  stdout is a terminal or `--pretty` is set, whereas Watchman always indents JSON unless
  `--no-pretty` is set. For `debug-status`, watchy prints JSON, while Watchman prints a text report
  in a terminal or when `--pretty` is set.
- **Encoding between the tool and the daemon.** When `watchy watchman` prints JSON, it also talks
  to the daemon in JSON unless `--server-encoding` says otherwise, so that the daemon can omit
  individual non-UTF-8 files as described above. Watchman's command-line tool uses BSER instead. If
  an argument isn't UTF-8, `watchy watchman` fails with an error telling you to use
  `--server-encoding=bser`.
- **Unusual JSON.** Both daemons close the connection after an invalid JSON request, but watchy
  sends an answer with an `error` first. A few edge cases also differ:
  - Lists and objects can be nested up to 127 levels deep in JSON and config files, and up to 128
    levels deep in BSER. Watchman 4.9.0 accepted 2,100 levels when we tried it.
  - Integers from 2^63 to 2^64 - 1 are refused, as in Watchman. Watchman also refuses all other
    integers that don't fit in 64 bits, whereas watchy converts them to floating-point numbers,
    which can round them. Any option that expects an integer still fails with an error, so only
    values that watchy passes through, such as an asserted state's `metadata`, end up rounded.
  - `-0` is a floating-point number.
- **Duplicate keys in objects.** Watchy refuses any request in which an object contains the same
  key twice, at any nesting depth and even if both values are identical. The error names the key,
  the request does nothing else, and later requests on the same connection work as usual.
  `watchy watchman -j` (or `watchman -j` if watchy is installed as `watchman`) rejects such a
  command itself before connecting to or starting the daemon. Watchman accepts requests with
  duplicate keys, but uses the last value in JSON and the first value in BSER, so the same request
  can mean two different things. In a `.watchmanconfig` file, the last value counts.
- **BSER templates in requests.** Watchy refuses BSER templates in requests because a few bytes can
  expand into any number of objects. Clients don't send them. Watchy's answers use BSER templates
  in the same way as Watchman's.
- **Backslashes.** Watchman converts backslashes in names into forward slashes, whereas watchy does
  that only for `relative_root`. In a `name` term, a backslash can mean either a backslash or a
  slash.
- **Duplicates.** Each path appears in an answer at most once, whether or not `dedup_results` is
  set.
- **`"since": null` in a query.** Watchy treats `"since": null` as if `since` were omitted, so the
  client receives a complete list. Watchman returns an error.
- **A `relative_root` that has never existed.** For a `relative_root` that has never existed, a
  query using `suffix`, or using `glob` with a clock in `since`, returns an empty list in watchy.
  In Watchman it fails, though Watchman 4.9.0 only fails with `glob`. A query using `glob` with no
  `since` fails in both daemons.
- **Suffixes with a dot.** `["suffix", ["tar.gz", "zip", "xz"]]` matches `archive.tar.gz` in
  watchy. In Watchman, a list of three or more suffixes is compared only against what follows the
  last dot, so it doesn't match, although a list of one or two suffixes does.
- **Odd globs.** Globs and dotfiles work the same way as in Watchman except for a few patterns:
  - Consecutive slashes after `**` count as one, so `**//a` matches `a`, whereas in Watchman it
    doesn't.
  - `**/\.env` matches `src/.env`, and so does `src/\.env` in a `match` term. In Watchman, an
    escaped dot doesn't match the dot of a hidden file in either pattern.
  - `[A]` matches `a` when the query ignores case, whereas in Watchman it matches neither letter.
  - `\A` matches `a` when the query ignores case, whereas in Watchman an escaped capital letter
    matches nothing when ignoring case.
  - `[b-a]` and `**\/a` match nothing, whereas in Watchman they can match `b` and `x/a`.
  - `*\/a` matches `.x/a`, as `*/a` does, whereas in Watchman only `*/a` matches the hidden
    directory.
- **Access times.** Watchy reads `atime` and its variants when the query runs, and returns `null`
  for files that are gone.
- **Slow `pcre` patterns.** A pattern such as `(a+)+$` can take a very long time for some names.
  Watchy gives up after 100,000 steps or 8 MiB of memory per name and fails the query with an error
  containing the pattern and the name. A pattern can set lower limits for itself, but not higher
  ones. Watchman's limit is much higher, and names that reach it count as not matching.
- **Subscriptions that can't continue.** If a subscription's query fails (for example because of a
  slow `pcre` pattern), watchy ends the subscription and sends the client a message with `canceled`
  set to `true` and the reason in `error`. Watchman only logs the error.
- **Failed subscriptions.** If a client subscribes again with the name of an existing subscription
  and the new one can't start, watchy keeps the old subscription, whereas Watchman removes the old
  one first. If one subscription's query fails during `flush-subscriptions`, that subscription ends
  as described above and the remaining subscriptions are still flushed.
- **Size limits.** A request can be at most 32 MiB long and contain at most a million values,
  counting values inside lists and objects. If a client doesn't read its messages, watchy
  disconnects it once more than 64 MiB of messages are waiting so that it can't use up the daemon's
  memory. A single message counts as at most 32 MiB toward that limit, because an asserted state's
  `metadata` can take more than 64 MiB in memory and a client that reads its messages must still
  receive it.
- **Unknown fields in triggers.** If a new trigger definition is an object containing a field that
  watchy doesn't recognize, the `trigger` command fails and leaves any existing trigger with that
  name unchanged. Watchman ignores unknown fields, so a misspelled `expression` makes the trigger's
  command run for all files. This also applies to fields of `query` that do nothing in a trigger,
  such as `glob`, `suffix`, `case_sensitive`, and `since`. Saved triggers with unknown fields keep
  working.
- **Nested triggers.** A trigger definition can nest at most 100 lists and objects inside one
  another, so that the daemon and its clients can always read it back. A deeper definition fails
  the `trigger` command with an error.
- **Clients that disconnect.** If a client closes its connection while its query is running
  (including while it hashes a large file) or waiting for changes to settle, the query stops soon
  after and its answer is lost. Other commands, such as `watch-del`, keep running, except that a
  command still looking for its root one second later is dropped because that lookup can take
  forever on a file system that hangs. A client that only stops sending, as `nc -N` does, still
  receives its answers.
- **Long patterns.** A pattern in `glob`, `match`, or `imatch` can be at most 65,536 bytes long. A
  request with a longer pattern fails with an error saying so.
- **Long names.** Names of named cursors, asserted states, and triggers can be at most 4,096 bytes
  long. Commands with longer names fail with an error saying so, whereas Watchman has no limit of
  its own.
- **Stopping trigger commands.** When watchy stops a trigger's command, it also stops any processes
  that the command started unless they moved to another process group, whereas Watchman stops only
  the command itself. Watchy stops the command when the trigger is deleted or replaced, when it
  runs again, when the watch ends, and when the daemon exits. If the command has already finished
  by then, any processes it left behind keep running. The processes receive `SIGTERM` first, and
  then `SIGKILL` as soon as the command itself exits or after five seconds. On Windows, all of them
  are ended immediately (see ["Triggers on Windows"](#triggers-on-windows)).
- **Stopping the daemon.** On `SIGTERM`, `SIGINT`, or `SIGHUP`, the daemon first answers the
  clients it is serving, saves its state file, and stops trigger commands. If something hangs, for
  example on a dead network file system, it exits after at most 30 seconds anyway. If it receives
  the same signal a second time, it exits immediately and trigger commands can keep running. This
  also works if the program that started the daemon blocked these signals.
- **Files of a stopped trigger command.** If more files change while a trigger's command is
  running, watchy stops it and runs it again, as Watchman does. In Watchman, the new run receives
  only the newer files, so nothing handles the files from the stopped run. In watchy, the new run
  receives those earlier files too and `WATCHMAN_SINCE` stays the same as before, so a command
  stopped after handling a file receives that file again. As in Watchman, a command that exits on
  its own never receives its files again, even if it fails.
- **Trigger commands that write into the root.** A command that writes files can set off its own
  trigger. After watchy stops a command, it won't stop the next run during its first ten seconds so
  that the command has time to finish. If more files change during those ten seconds, watchy runs
  the command again when it exits, or stops it after the ten seconds. As a result, a server
  restarted on each change can restart a little later than in Watchman. A command that takes longer
  than ten seconds and writes files matching its own trigger is still stopped repeatedly, as in
  Watchman, so use patterns that exclude what it writes.
- **Trigger commands that can't be stopped.** Watchy may not be able to stop a trigger's command,
  for example if it runs as another user (as with `sudo`) or moved to another process group. If the
  command is still running after ten seconds, `trigger-del` fails with an error containing its
  process ID. The trigger is still deleted, but a new trigger with the same name waits until the
  old command exits. Replacing the trigger makes `trigger` fail with a similar error, and the new
  command runs once the old one exits. When the trigger needs to run again, watchy logs that it
  can't stop the command and runs the trigger once the old command exits. An exiting daemon leaves
  the command running.
- **Triggers that missed a deletion.** A source control command can hold up a trigger long enough
  for watchy to forget some deletions from that time. The next run then receives every matching
  file and `WATCHMAN_SINCE` isn't set (as in the first run), so a command that keeps per-file state
  knows to start over. Watchman also passes every matching file, but still sets `WATCHMAN_SINCE`,
  so the command can't tell. In both daemons, a trigger's command never runs without matching
  files. If no matching file is left, the command only hears about the reset once a matching file
  appears again (receiving every matching file then), and if no file ever matches again, it never
  hears about it. The same happens if the trigger's expression has a `since` term with a clock that
  is too old by then.
- **The first run of a trigger.** Watchy waits until it is up to date before running a trigger for
  the first time, trying again every second if that fails. Watchman runs the command for what it
  knows.
- **Triggers after a restart.** When the daemon restarts, each saved trigger runs for every
  matching file, including files it handled before the restart, and `WATCHMAN_SINCE` isn't set (as
  in the first run). Watchman does the same, so a command must cope with receiving a file twice
  even if the file hasn't changed. If no file matches after the restart, the command doesn't run
  until one does. In watchy, that later run also omits `WATCHMAN_SINCE` because files the command
  handled may have been deleted while the daemon wasn't running, whereas Watchman sets it so the
  command can't tell that files are missing. A trigger that replaces another trigger with the same
  name behaves the same way. By contrast, when a trigger is new (including one that was deleted and
  defined again) and no file matches at first, its first run with matching files does set
  `WATCHMAN_SINCE` in watchy too, unless the trigger loses its position before that first run with
  files.
- **Triggers while the daemon isn't running.** Triggers only run while the daemon does. After a
  crash or a restart of the computer, nothing starts the daemon until a client needs it or you run
  `watchy start`. If your triggers need to run all the time, run
  [`watchy daemon`](#the-command-line-of-watchy) with your operating system's service manager. If
  the daemon is killed, a command it had started can keep running, and can still be running when
  the next daemon starts the command again. A saved trigger records only what to run, not whether a
  run has succeeded.
- **Trigger commands that can't start.** If the system is briefly short on a resource such as
  memory, processes, or open files, or if the program is being replaced, watchy tries again after
  one second. The same applies if a full disk or exhausted quota causes writing the command's input
  to a temporary file to fail. After each failure, the wait doubles up to one minute and the log
  records how long it is, though a change in the root can end the wait earlier. After other errors,
  such as a program that doesn't exist, watchy tries again at the next change. In both cases, the
  command also receives the files from the runs that couldn't start, which Watchman never passes to
  it.
- **Pipes as the output of a trigger.** If a trigger's `stdout` or `stderr` is a named pipe that
  nothing is reading, watchy tries to open the pipe twice a second and starts the command once a
  reader opens it. Until then, the trigger can't run again, and Watchman waits at the same point.
  While watchy is waiting, the trigger can still be deleted or replaced and the daemon can exit, in
  which case the command never starts. Otherwise, when the command starts, it also receives the
  files that changed while it waited.
- **Triggers with incomplete results.** When a directory can't be read, a trigger's command
  receives the files in it as deleted, as in Watchman. Watchy also sets `WATCHY_WARNING` to the
  text that clients receive in `warning`, leaving it unset when there is no warning (Watchman has
  no equivalent). Because the warning can also be about something harmless, such as an earlier
  `debug-recrawl`, a command that deletes something for each deleted file should check that the
  file is really gone when `WATCHY_WARNING` is set.
- **`PWD` in triggers.** Watchy sets `PWD` to the directory in which the trigger's command runs,
  whereas Watchman keeps the value from the daemon's own environment, which some programs trust.
- **Damaged state files.** If the daemon can't read all of its saved watches, it copies the state
  file to `state.bad`, logs that it did so, and continues with the watches it could read. The copy
  stays there until another damaged state file replaces it.
- **State files of a newer version.** If a newer version of watchy saved watches in a format this
  one doesn't recognize, the daemon doesn't start and leaves the file untouched. Reinstall the
  newer version, or move the file away to start without its watches and triggers.
- **Format of the state file.** Watchy saves its watches as BSER because JSON can't hold non-UTF-8
  paths, whereas Watchman uses JSON.
- **Watches that are still being restored.** After a restart, the daemon restores all saved watches
  at the same time while already answering commands. `watch-list` and `debug-status` show these
  roots immediately, and a command for one of them waits only for that root. As a result, if a root
  is on a dead network file system, the other roots still work and the stuck one stays in the state
  file. A command's `sync_timeout` includes this wait too, including for `state-enter`. `watch-del`
  deletes a watch that is still being restored without waiting if you give it the path from
  `watch-list`. If a watch can't be restored, it disappears from `watch-list`.
- **File systems that hang.** When a root's file system hangs, only commands for that root wait,
  with three exceptions:
  - Because `watch-project` picks a watch or project at the top, `watch-project /p/sub` waits if
    `/p` hangs and is watched or has a project file.
  - If the state file's directory hangs when the daemon starts, the daemon answers no commands.
  - After 128 requests are stuck on a file system that hangs, new watches wait, and so do commands
    whose paths the daemon has to look up. On Linux, that means paths with a symlink or paths that
    the kernel hasn't cached; on other operating systems, it means every path.

  Subscriptions and triggers for other roots keep running, and `SIGTERM` still stops the daemon in
  all of these cases.
- **Saved watches that can't be restored.** If a saved watch can't be restored, for example because
  of a mistake in `.watchmanconfig`, it stays in the state file so the next daemon will try again,
  and `watch-del` and `watch-del-all` still delete it. If trying again is pointless because the
  directory is gone or was replaced by a file, the daemon forgets the watch. It also forgets the
  watch if the path now leads to another directory because part of it was replaced with a symlink,
  logging that directory. In all of these cases, the log includes the names of the triggers so that
  you can set them up again.
- **Watches that can't be saved.** If the daemon can't write its state file (for example because
  the disk is full) or can't tell whether another daemon is using the file, commands that add or
  remove watches and triggers still work, but their answers include a `warning`, as do
  `daemon-status` and `shutdown-server`. (Watchman only logs the error.) The daemon also starts on
  a full disk, retrying every minute and again when it exits. If that last attempt fails, only the
  log says so, and not even the log if it is on the same full disk.

  If the state file couldn't be read when the daemon started, the daemon leaves it alone, saves
  nothing until restarted, and includes a `warning` in answers. If another process deletes
  `state.lock`, a second daemon can use the state file. Once the first daemon has the lock again,
  it continues saving only if the state file is still as it left it or is gone. Otherwise, it
  leaves the file alone until restarted, with a `warning`.
- **Named cursors.** The daemon remembers up to 1,024 named cursors per root and drops the one with
  the oldest answer once that limit is exceeded. The next query using a forgotten cursor receives a
  complete list with `is_fresh_instance` set to `true`. Watchman has no such limit, though it
  forgets old cursors when it forgets deleted files. If two queries with the same cursor run at the
  same time, both can receive the same changes.
- **Large deletions.** The daemon remembers 10,000 deleted files, or as many as there are files in
  the root, whichever is more, including temporary files created and deleted between two queries.
  If more files are deleted, a client with an older clock receives a complete list with
  `is_fresh_instance` set to `true`.
- **No log rotation.** The log file grows until you delete or empty it. After deleting it, restart
  the daemon.
- **Logging to a pipe.** With `--logfile=-`, the daemon keeps running even if nothing reads its
  stderr, dropping log lines once 16 MiB of them are waiting and saying so in the log later. When
  the command-line tool starts the daemon, nothing can read its stderr, so the log is discarded
  along with any unredirected output from trigger commands. Clients can still receive log lines
  with `log-level`.
- **Two daemons at the same time.** A daemon started with another `--sockname` still uses the same
  state file and log by default, as in Watchman. Both programs refuse to start a second daemon
  then: Watchman because of its pidfile, and watchy because it locks the state file. Pass
  `--statefile` or `--no-save-state` for the second daemon. With watchy's own command line,
  [a socket is enough](#the-command-line-of-watchy).
- **Locks.** Watchy locks a file next to its socket, whereas Watchman locks its pidfile, so two
  Watchman daemons with different pidfiles can take each other's socket. Except on Windows, if the
  socket or the locked file is deleted or replaced, watchy exits within a minute. Watchman does the
  same for its socket by connecting to it, but doesn't notice when a locked file is gone.
- **Options that name the same file.** The daemon refuses to start if two of its files have the
  same path, such as `--pidfile` and `--statefile`, so that one can't overwrite the other. The copy
  of a damaged state file, formed by adding `.bad` to the state file's name, counts as one of these
  files.
- **Clean shutdown.** Watchy removes its socket when exiting unless another daemon may have
  replaced it. `shutdown-server` answers only after that, so the next command never reaches the old
  daemon. Clients get three seconds to receive the answers to their current requests before being
  disconnected. After that, the daemon waits up to ten seconds for trigger commands to end. Saving
  the state file one last time and waiting for the library to end its watches share a five-second
  limit, and the daemon logs and exits anyway if they take longer.
- **Options of `shutdown-server`.** The command has exactly three valid forms:
  - `["shutdown-server"]` and `["shutdown-server", {"only_if_saved": false}]` always stop the
    daemon.
  - `["shutdown-server", {"only_if_saved": true}]` first writes the state file again with every
    change the daemon has accepted. If writing fails, if another program has changed the file, or
    if the daemon doesn't save its watches at all, the command fails and the daemon keeps running.

  Everything else returns an error and leaves the daemon running, so a misspelled option can't stop
  a daemon that can't save its watches. Because Watchman ignores all arguments, a client that wants
  the third form must send `watchy-hello` first on the same connection, as only watchy answers it
  without an error. `watchy watchman` does this itself, checking the options too and sending
  nothing if they are wrong or if the program listening on the socket isn't watchy.
- **Commands while the daemon exits.** Once the daemon decides to stop because of `only_if_saved`,
  it accepts no more changes to its watches and triggers. Commands that would change them, such as
  `watch-del`, fail with the error `the daemon is exiting`. Whenever the daemon is exiting, any
  command that can't find out what is watched fails the same way and never answers as if nothing
  were watched.
- **Timeouts.** `sync_timeout` applies to everything a query waits for before searching: the sync,
  other clients' syncs, and syncing again when a file changes before it is hashed. With `scm`, it
  also includes finding the merge base and comparing files with it, which has to hash every file
  the first time. If the timeout expires after the comparison has started, the comparison continues
  so a later query is faster. Searching and reading files (including a content read that hangs) can
  take longer than `sync_timeout`, and the same holds for the initial `subscribe`. `settle_timeout`
  is a separate limit, and `sync_timeout` starts after it finishes.
- **File systems that stop answering.** Queries and the initial `subscribe` fail when
  `sync_timeout` expires. After `subscribe` succeeds, a subscription has no such limit, so if a
  file system hangs without returning an error, it goes quiet with no warning. Only a subscription
  with `scm` has a limit: one minute to find a new merge base and compare the files with it. If
  that isn't enough, the message has the last known merge base and a `warning`, as if Git had
  failed.
- **Single time limit for `flush-subscriptions`.** `flush-subscriptions` starts its `sync_timeout`
  when the command arrives and includes finding the root, running the sync, and checking all merge
  bases (in Watchman, `sync_timeout` applies only to the sync). If the sync fails, the command
  fails and no change is lost. If the timeout expires after the sync, the remaining `scm`
  subscriptions receive their changes with the last known merge base and a `warning`, and appear in
  `synced`. They receive that message even when there are no `files`, so a client can use the
  command to find out whether Git works again. A `sync_timeout` of 0 skips the sync (except that
  the first crawl, which reads the whole tree, still happens if none has run yet) and gives the
  merge-base checks a minute. If the watch ends before the command finishes, there are no files
  left to report. Each subscription receives one message with `canceled` and the reason, and
  appears in none of the lists.
- **Costs that depend on more than the change.**
  - Each query that syncs looks at the [uncovered](#queries-that-dont-look-at-everything-p1-and-p3)
    files. With 300,000 files that have several hard links (as pnpm makes them), that took 1.1 s.
  - A new, deleted, or renamed entry makes watchy list its whole directory. With 100,000 files in
    the directory, that took 37 ms.
  - Running `touch` on a directory makes watchy read everything below it and report all of it as
    changed, because the operating system reports `touch` and `chmod` in the same way and `chmod`
    can change what watchy may read.
  - On Linux, each mount or unmount makes every root read the mount table. With 100 roots and 444
    mounts, that took 0.12 s of CPU time.
- **Shared threads.** All roots share 512 threads for syncs, searches, and other blocking work. The
  daemon starts four of them before it is ready and keeps every thread it has started since then,
  so it keeps working if the operating system allows no new threads (for example in a container at
  its `pids.max`), though the work then has to take turns. If all threads hang in system calls at
  that moment, for example on a dead network file system, other work waits until one returns. A
  query then fails after 10 seconds, or earlier if its `sync_timeout` expires. Only `watch` and
  other commands that have to look up a path wait without a limit.
- **Requests from one client run in order.** A client that wants two answers at the same time needs
  two connections.
- **`.jj` isn't opened at all.** By default, `ignore_vcs` includes `.git`, `.hg`, `.svn`, and
  `.jj`. As in Watchman, clients see the names directly inside `.git`, `.hg`, and `.svn`, and
  watchy doesn't open any directories inside them. For `.jj`, clients see only the `.jj` directory
  itself.
- **Answers while the tree is crawled.** While watchy crawls a whole tree again, a query with a
  `sync_timeout` of 0 is answered from what watchy knew before, while other queries wait for the
  crawl and fail if their `sync_timeout` expires first. Until a tree has been crawled for the first
  time, however, a query with a `sync_timeout` of 0 also waits for that first crawl, for up to a
  minute.

## Things to know that are the same in Watchman

- **Unsubscribing on the wrong root.** As in Watchman, `unsubscribe` looks only at the subscription
  name. If a client has a subscription named `build` on root B, `["unsubscribe", "A", "build"]`
  ends it.
- **A named cursor can advance even if the client never gets the answer.** The daemon moves the
  cursor when it answers, before the client has read it. If the connection breaks in between, the
  next query using that cursor doesn't list those changes. (Watchman moves the cursor even earlier,
  before running the query.) A client that needs to be sure passes the clock from the last answer it
  has read.
- **`glob`, `path`, and `suffix` do nothing in subscriptions.** Those fields only select files for
  the `query` command. A subscription receives every change that matches its `expression`, so put
  patterns in `expression` instead, for example `["match", "src/**/*.c", "wholename"]`. (In a
  trigger, these fields are an [error](#other-differences).)
- **A trigger can miss deletions around a restart.** The daemon doesn't save which files a trigger's
  command has already handled. After a restart, the command receives the files that exist, without
  being told about files that were deleted if it hadn't already heard about those deletions. As a
  result, a command that keeps state for each file has to compare everything when `WATCHMAN_SINCE`
  isn't set.
- **A trigger's output file is truncated before its command starts.** With `"stdout": ">result"`,
  the old contents of `result` are gone even if the command fails or can't be started at all. If you
  always need a complete file, have the command write to another file and rename it at the end.
- **Triggers have no `case_sensitive` option.** Whether a trigger's expression ignores case depends
  only on the root's volume.
- **A file name can look like an option.** With `append_files`, a trigger's command receives the
  file names as arguments, and a program can interpret a file named `-rf` as an option. To avoid
  this, put `--` at the end of `command` if the program supports it.
- **Triggers inherit the daemon's limit on open files.** The daemon raises this limit when it
  starts. Some programs try to close every possible open file descriptor, and those start more
  slowly.
- **The state directory can be a symlink.** If it is, the daemon changes the permissions of the
  symlink's target directory. This only matters if other users can write to the directory containing
  the symlink.

## What isn't supported

<!-- --8<-- [start:unsupported] -->

- **Saved states.** Queries with `saved-state` (a feature of queries relative to a source control
  commit) fail.
- **Mercurial and Sapling.** Queries with `scm` in their `since` require Git or jj.
- **Triggers with `since` (including `scm`).** Watchy refuses any new trigger definition that
  includes `since`.
- **EdenFS.** The `scope_fresh_instance_threshold` option only matters on EdenFS. Watchy accepts it,
  and it does nothing.
- **`bench` and `fail_if_no_saved_state` in queries.** Watchy refuses values that Watchman refuses,
  and other values do nothing. The same applies to `lock_timeout` and `always_include_directories`,
  though those have no effect in Watchman's current source either. To limit how long a query waits,
  use `sync_timeout`.
- **`--named-pipe-path`.** Watchy accepts this flag, and it does nothing. To choose the name of the
  named pipe, use `--sockname` instead. `--unix-listener-path` is an alias of `--sockname` on every
  system, even on Windows, because watchy only provides the named pipe there.
- **`--inetd`.**
- **Starting through launchd on macOS.** The tool starts the daemon directly.
- **These debug commands:** `debug-fsevents-inject-drop`, `debug-kqueue-and-fsevents-recrawl`,
  `debug-poison`, `debug-prof-dump`, `debug-set-parallel-crawl`, `debug-symlink-target-cache`, and
  `debug-watcher-info-clear`.
- **Doors on illumos.** `["type", "D"]` fails with an error, because the library doesn't distinguish
  doors from other unknown types. On Linux and macOS, Watchman accepts `["type", "D"]`, and it
  matches nothing.

<!-- --8<-- [end:unsupported] -->

`list-capabilities` reports only what watchy supports, so clients that check for capabilities find
out about most of this on their own.

## Running Watchman's tests

`scripts/watchman-compat.sh` runs Watchman's own Python and Node.js integration tests against
watchy. It requires a checkout of Watchman:

```
scripts/watchman-compat.sh ~/src/watchman
scripts/watchman-compat.sh ~/src/watchman test_subscribe
```

`scripts/watchman-compat/expected-failures.toml` lists the tests that are expected to fail, along
with the reason for each one.
