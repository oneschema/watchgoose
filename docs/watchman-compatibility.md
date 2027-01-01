<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watchman compatibility

Watchgoose is a daemon and a command-line tool that speak
[Watchman](https://facebook.github.io/watchman/)'s protocol so existing Watchman clients can use
it. This document explains how to run Watchman clients with watchgoose, where watchgoose differs
from Watchman, and which features aren't supported.

Because the daemon is a layer over the watchgoose library, promises P1 to P6 in the
[design](design.md) hold for its responses too. Whenever Watchman's behavior would break a promise,
we keep the promise.

## Existing clients

The binary's command line depends on the name you invoke it under:

- As `watchman`, it accepts Watchman's options and commands and prints Watchman's responses. The
  output stays compatible with Watchman's, though its
  [layout can be different](#other-differences).
- As `watchgoose`, it provides [a command line of its own](#the-watchgoose-command-line). You can
  also run Watchman commands through `watchgoose watchman`. For example,
  `watchgoose watchman watch-list` does the same thing as `watchman watch-list`.

We have tested jj with Watchman as its fsmonitor backend on Linux, macOS, illumos, and Windows,
and Buck2 on Linux, macOS, and Windows. Other clients are untested.

If you use Buck2 on macOS with a directory tree of more than about 2,500 directories, raise
[`max-open-directories`](#open-directories-on-macos). Otherwise, if a file with several hard links
is deleted, a build can still use the old file.

**Don't use Git's `fsmonitor-watchman.sample` hook with watchgoose.** With it enabled, `git status`
can miss changes after the daemon restarts or when a file name isn't valid UTF-8. If you have
enabled the hook, turn it off in that repository and run `git status` again:

```bash
git config --local core.fsmonitor false
```

The hook asks for changes in JSON, which can't represent every file name, and it ignores warnings
about omitted names. It also doesn't check whether a response is a new, complete list. If a
directory was deleted while the daemon wasn't running, a complete list can't name it, so Git keeps
trusting what it previously knew about that directory. The daemon can't distinguish the hook from
another client that sends the same query.

Before using a Watchman client, start the daemon by running `watchgoose install` from your normal
login shell:

```bash
watchgoose install
```

This starts watchgoose as a service. It also creates `watchman` next to `watchgoose` so that
Watchman clients can find it. On Linux, macOS, and illumos, `watchman` is a symlink to `watchgoose`.
On Windows, `watchman.exe` is a launcher that starts watchgoose. If you're in a container, on Linux
without systemd, or want to try watchgoose without installing a service, you can start the daemon in
the background with `watchgoose start` and create `watchman` with `watchgoose install --no-service`.
See ["Running the daemon as a service"](#running-the-daemon-as-a-service) for details on each
operating system, how to place `watchman` in a specific directory with `--watchman-dir`, and how to
run `watchgoose start --foreground` under your own service manager.

Most clients find the daemon by running `watchman get-sockname`. Unlike Watchman, watchgoose never
starts the daemon when a client connects. A daemon started on demand would inherit the environment
of whichever program happened to run first, such as `GIT_DIR` from a Git hook or the `PATH` of a
nix shell, and keep it for days, passing it on to triggers. If the daemon isn't running, a Watchman
client that runs `watchman` to find it receives an error telling you to run `watchgoose start`. For
example, a Buck2 build fails with "watchgoose isn't running. Run `watchgoose start`, then try
again". After you run `watchgoose start`, the next build works without restarting Buck2.

Some clients also connect to the socket named by the `WATCHMAN_SOCK` environment variable. To start
the daemon and print its socket path, run `watchgoose start`.

### jj

With the daemon running and `watchman` on `PATH`, you can try watchgoose in one repository first by
running `jj config set --repo fsmonitor.backend watchman`. To check whether `jj` can reach the
daemon, run `jj debug watchman status`. Once you want to use watchgoose across all of your
repositories, set it in your user config instead:

```bash
jj config set --user fsmonitor.backend watchman
jj debug watchman status
```

To undo this, run `jj config unset --repo fsmonitor.backend`, or pass `--user` if you enabled it
in your user config.

After you enable it, the first `jj` command you run in a repository causes watchgoose to start
watching that repository, and the repository then appears in `watchgoose list`. If the daemon isn't
running, `jj debug watchman status` shows watchgoose's error, while `jj status` silently falls back
to scanning every file itself so its output stays accurate.

The daemon keeps its socket, log, and list of watches in `$XDG_STATE_HOME/watchgoose/$USER-state`,
or in `~/.local/state/watchgoose/$USER-state` if `XDG_STATE_HOME` isn't set. Because Watchman uses
different directories, both daemons can run at the same time.

### Containers

Tools such as distrobox and toolbox run containers that share your home directory with the host,
but `/usr` inside the container is a different directory from `/usr` on the host, and even your
home directory can have a different path. As a result, each container needs its own daemon, which
you start inside the container with `watchgoose start`. You can't install a service with
`watchgoose install` inside a recognized container. The container daemon stores its files in
`containers/<name>` under the state directory described above, for example in
`~/.local/state/watchgoose/$USER-state/containers/podman-dev`. When you use a repository from both
the host and a container:

- Both daemons see all changes.
- If you run `jj` on one side and then on the other, the first query gets a complete list of files
  because the previous response came from the other daemon. After that, queries are fast again.
- The two daemons keep separate lists of watches and triggers.

For privileged containers such as distrobox and toolbox, watchgoose reads the container's name from
`/run/.containerenv`. A container owned by the superuser gets a name such as `root-podman-dev`. If
there is no name, or if using it would make the socket path too long, watchgoose uses the first 12
digits of the container's ID instead. Because recreating a container with Docker or a plain
`podman run` assigns a new ID, the new container starts with no watches.

For anything else that can separate a client from the daemon, such as a sandbox, the command-line
tool compares the device and inode number of `/` with the daemon's. If they differ, the tool fails
without running the command and reports what it compared. When that happens, `jj` scans all files
itself, which is slow but correct. Some notes:

- A sandbox that keeps `/`, for example with `bwrap --bind / /`, uses the daemon outside. If the
  sandbox has its own `/tmp`, the daemon doesn't see files in there.
- If you run `watchgoose start` inside a sandbox while no daemon is running, it starts a daemon
  there. Outside the sandbox, the tool then fails until you run `watchgoose stop` and then
  `watchgoose start` outside.
- When you pass a socket with `--socket` or Watchman's `--unix-listener-path`, the tool uses it as
  given without comparing anything.
- Only the tool and the Rust library's `Gander::connect_watchgoose` make this comparison. A client
  that connects to a socket directly, for example through `WATCHMAN_SOCK`, can compare
  `watchgoose_root` in the `get-sockname` response with its own `/`.

Some known limits:

- Watchgoose never deletes state directories for containers that have been removed.
- Docker containers that share a network, such as with `--network container:a`, can look like the
  same container. If they also share your home directory, only one of them can use watchgoose at a
  time.
- If several machines share your home directory over a network, only the first one can use
  watchgoose. On the other machines, `watchgoose start` fails after 20 seconds, and other commands
  say that watchgoose isn't running. To avoid that, set `XDG_STATE_HOME` to a local directory.
- illumos zones aren't recognized as containers. If two zones share your home directory, only one of
  them can use watchgoose at a time.

### Windows

Watchgoose supports NTFS and ReFS (Dev Drives). FAT32 and exFAT aren't supported. We have tested
watchgoose on Windows 11 on ARM64.

In a few rare cases, responses can be out of date. For example, a directory on ReFS can have old
timestamps until the next [background check](#uncovered-paths-p1-and-p3), when watchgoose
periodically re-checks paths where the system doesn't report every change. Without the volume's
[change journal](#the-change-journal), watchgoose can also miss a change in a directory while that
directory is being renamed. The design lists all of these cases under ["Known
limits"](design.md#known-limits).

#### Starting the daemon

To install watchgoose as a scheduled task that starts when you log in, run `watchgoose install` (see
["Windows (Task Scheduler)"](#windows-task-scheduler) under ["Running the daemon as a
service"](#running-the-daemon-as-a-service)). To start it in the background without installing a
service, run `watchgoose start`. To run it under your own service manager, run
`watchgoose start --foreground --logfile=-`. When `watchgoose start` starts a daemon without the
service, it runs in its own windowless console, so closing your terminal doesn't stop it. The daemon
can still stop early:

- If you run `watchgoose start` from an editor or a build system, the daemon can stop when that
  program exits. Some editors and build systems run child processes in a Windows _job object_ and
  terminate it when they finish. Watchgoose leaves the job object if the job object allows that, but
  otherwise stops too, and you have to run `watchgoose start` again. To avoid this, run
  `watchgoose install`.
- Windows stops the daemon when you log out.

#### `watchman.exe` for clients

Clients such as jj need `watchman.exe` on `PATH` so they can run `watchman get-sockname`. To create
`watchman.exe` in the same directory as `watchgoose.exe`, run `watchgoose install`. This
`watchman.exe` is a launcher: it only starts `watchgoose.exe` with the same arguments and passes on
its exit code. See ["Running the daemon as a service"](#running-the-daemon-as-a-service) for when
`watchgoose install` skips creating the launcher and how to choose another directory with
`--watchman-dir`.

If `watchgoose install` can't create `watchman.exe`, for example because the directory isn't
writable, it exits with 1. The service stays installed and running. After fixing the cause, run the
same command again with `--no-service` to create only the launcher. To install only the service,
pass `--no-watchman`.

Before updating `watchgoose.exe`, run `watchgoose stop`, because Windows doesn't let you overwrite a
running program. After the update, run `watchgoose start`. If you update `watchgoose.exe` at the
same path, `watchman.exe` starts the new version, so you don't need to create the launcher again. If
you move `watchgoose.exe`, `watchman.exe` can't start it. It prints an error saying so and tells you
to delete `watchman.exe` and run `watchgoose install` again.

A `watchman.cmd` or `watchman.bat` file that runs `watchgoose watchman` isn't enough. The Rust
library `watchman_client`, which jj uses, only finds `.exe` files.

#### Triggers on Windows

<!-- --8<-- [start:windows-triggers] -->

- **Stopping a command.** Watchgoose immediately terminates the command and every process it
  started. Windows has no equivalent of SIGTERM for windowless programs, so the command can't clean
  up first.
- **Batch files.** To run a batch file, specify the `.cmd` or `.bat` file directly with its
  extension, such as `["build.cmd"]`. With `append_files`, watchgoose quotes the file names so
  `build.cmd` receives a file named `a&calc.js` as a single argument. If a name can't be quoted
  safely, watchgoose logs an error and doesn't start the command.
- **`cmd` with `append_files`.** Watchgoose refuses to run `cmd` with `append_files`. Windows allows
  `&` in file names, so for a file named `a&calc.js`, `["cmd", "/c", "build"]` would run `calc.js`.
  Specify the batch file directly instead, or pass the file names on standard input with
  `"stdin": "NAME_PER_LINE"`.
- **PowerShell with `append_files`.** When using PowerShell with `append_files`, run a script with
  `-File`, such as `["powershell", "-NoProfile", "-File", "lint.ps1"]`, so the script receives the
  file names as arguments. Otherwise, PowerShell would run part of a file named `a;calc;.txt`.
  Before `-File`, watchgoose only accepts `-NoProfile`, `-NoLogo`, `-NonInteractive`,
  `-ExecutionPolicy`, and `-WindowStyle`.
- **Other shells.** Running `wsl` without `--exec` similarly passes arguments through a shell, and
  watchgoose doesn't guard against that. Use `wsl --exec`, or pass the file names on standard input.
- **Programs.** A command name without a directory is looked up on `PATH`. If it has no extension,
  watchgoose only looks for an `.exe` file. A relative path such as `tools\build.cmd` is resolved
  relative to the command's working directory.
- **Processes run by batch files.** `cmd` normally searches the current directory first, so a
  `git.exe` inside a repository could run instead of your `git`. Watchgoose disables that behavior
  for trigger commands. To run a program from the current directory, prefix it with `.\`, as in
  `.\build.cmd`.
- **Many files.** With `append_files`, the entire command line, including the program, its
  arguments, the file names, and quoting, has to fit within 32,000 characters, or 7,500 characters
  for a batch file. If some file names don't fit and are left out, watchgoose sets
  `WATCHMAN_FILES_OVERFLOW` to `true`. File names sent on standard input don't have this limit.
- **Environment variables.** `WATCHMAN_ROOT` and `WATCHMAN_RELATIVE_ROOT` use `/` between path
  components, matching the daemon's responses.

<!-- --8<-- [end:windows-triggers] -->

#### Paths

- Requests can use `/` or `\` between path components. A watched directory, called a _root_, must be
  given as an absolute path with a drive letter, such as `C:\src\repo`. `\\?\C:\src\repo` works
  too.
- Responses use `/`, matching Watchman: `C:/src/repo` for a root, and `dir/file` for a file inside
  it.
- Each root has one name regardless of how a client writes it, and responses use the casing that the
  directories have on the volume.
- Watchgoose keeps the `\\?\` prefix in the response if the path would mean something else without
  it, such as for a directory named `nul` or `name.`, or for a path longer than 260 characters.
  Responses for those paths use `\`.
- In `ignore-dirs`, `ignore_dirs`, `relative_root`, and the `path`, `dirname`, and `name` query
  terms, `a\b` and `a/b` mean the same thing. Glob patterns only accept `/`.
- File names that aren't valid UTF-16 are sent only to BSER clients, encoded as WTF-8. For a JSON
  client, the same rules apply as for non-UTF-8 names on Unix.
- `ctime` is the time when the file was created, matching Watchman.

#### The change journal

Windows can record each file change on a volume in a _change journal_, which watchgoose reads
alongside operating-system events. For example, if one program writes to `dir\file` while another
renames `dir`, the event for the write can carry the old path or not arrive at all, while the
journal still records the change.

**If the journal can't be used, watchgoose still works, but it can miss that kind of change** until
something else happens to the file. On ReFS, watchgoose can also report a deleted file as existing
until the next [background check](#uncovered-paths-p1-and-p3). When the journal isn't available,
watchgoose writes one warning to the log for each watched directory, and logs another message when
the journal can be used again. To check the journal's current state, run
`watchgoose watchman debug-watcher-info C:\src\repo` and look at the `watchgoose_journal` field.

The system drive, usually `C:`, normally has a journal, because Windows features such as search
indexing create it. Other drives, including Dev Drives, have no journal when they're new. They get
one once a program or an administrator creates it. Watchgoose never creates one, because that's a
setting on the machine. To create a journal for `D:`, run this as administrator:

```powershell
fsutil usn createjournal m=33554432 a=8388608 D:
```

Watchgoose notices the new journal automatically, though this takes 30 seconds or more. A journal of
this size holds 32 MiB of records. If `dropped_records` in `debug-watcher-info` grows, a larger
journal helps.

#### Named pipe and client access

Clients connect to a named pipe. `watchman get-sockname` returns its name in both `sockname` and
`named_pipe`, matching Watchman. Watchman also listens on a Unix domain socket on Windows and
returns its path in `unix_domain`, whereas watchgoose only provides the named pipe. Watchman's
clients for Rust, Node.js, and Python use the named pipe by default, though Python's
`transport="unix"` doesn't work with watchgoose on Windows.

To select a different pipe with `watchman` on Windows, pass `--named-pipe-path PIPE` or
`--sockname PIPE`. If you pass both, `--named-pipe-path` takes precedence. On other operating
systems, `watchman` accepts `--named-pipe-path` and ignores it because those systems use Unix
domain sockets. `watchgoose` itself doesn't have this option and uses `--socket` instead.

Only one owner can use the pipe:

- Normally, that owner is you. Other users can't connect, and neither can your sandboxed programs,
  which Windows runs at _low integrity_.
- If you start watchgoose as administrator, the owner is the Administrators group. That daemon uses
  a different pipe and different files from your normal daemon, and your normal programs can't
  connect to it. Otherwise, any of your programs could make it run a trigger's command as
  administrator. An administrator's SSH session also runs watchgoose as administrator.

Because the state file holds your trigger commands, running as administrator restricts
`--statefile` to paths inside the state directory shown in the table below, where normal programs
can't change anything.

Watchgoose itself checks the pipe before sending anything, so it notices if another user or one of
your sandboxed programs has created a pipe with the daemon's name. A client that opens the pipe
directly has to perform this check itself.

| | Normally | As administrator |
| --- | --- | --- |
| State file, log | `%LOCALAPPDATA%\watchgoose` | `%ProgramData%\watchgoose-<your security ID>` |
| Config file | `%APPDATA%\watchgoose\config.toml` | `%ProgramData%\watchgoose-<your security ID>\watchgoose\config.toml` |

### Config files

Your own settings live in `$XDG_CONFIG_HOME/watchgoose/config.toml`, or in
`~/.config/watchgoose/config.toml` if `XDG_CONFIG_HOME` isn't set. Every setting is optional. This
example shows all of them:

```toml
# Only watch directories that have at least one of these files or directories. Without this,
# watchgoose watches any directory that a client asks for.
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

# Whether to watch directories on file systems that don't report every change.
# Possible values: "refuse", "allow-nested", and "allow".
full-crawls = "refuse"

# How many directories watchgoose keeps open, for all watched directories together. Without this,
# watchgoose chooses a number that fits the system. This only has an effect on macOS.
max-open-directories = 4096
```

The values shown above for `settle`, `idle-timeout`, `always-crawl`, and `full-crawls` are the
defaults. Some notes:

- `settle` keeps subscriptions from receiving a separate message for each file in a large change.
  Watchgoose doesn't guarantee that every file in a message has been quiet for the full settle time,
  because a file that changes right before the message is built can still be included.
- Watchgoose parses `config.toml` strictly. If there's a mistake, the command-line tool tells you
  which line is wrong and what it expects, and no daemon starts until you fix it. A daemon that's
  already running keeps its existing settings, and commands still work, though they print a warning.
  To apply changes to your settings, run `watchgoose stop` and then `watchgoose start`.
- To use a different config file, pass `--config-file`. `watchgoose start` passes that path to a
  daemon it starts in the background, and `watchgoose install` saves it in the service's
  configuration. If you run `watchgoose start --foreground` under another service manager, the
  daemon may not see your `XDG_CONFIG_HOME`, so pass `--config-file` there as well. When the daemon
  starts, it logs which config file it read. If the running daemon uses a different config file than
  the tool, every command prints a warning. You can also see the daemon's config file in the
  `watchgoose_config` field of the `get-sockname` response.
- `ignore-dirs` applies to every watched directory. With `ignore-dirs = ["target"]`,
  `/src/a/target` is ignored when `/src/a` is watched, but `/src/a/b/target` isn't. If a project
  also sets `ignore_dirs` of its own, both lists apply.
- When `only-watch-directories-with` is set, `watch-project` looks for those exact names in the
  order you list them. Otherwise, it looks for `.watchmanconfig`, `.hg`, `.git`, `.jj`, and
  `.svn`. It checks every directory up to `/` for each name before moving on to the next one, so
  a `.watchmanconfig` further up the directory tree wins over a closer `.git`. As in Watchman,
  `watch-project` fails if the matching directory also contains a file named `.nowatchman`.
  Changing this setting doesn't stop existing watches, but a newly started daemon won't restore
  watches that don't match it.
- `full-crawls` controls whether watchgoose watches directories on file systems that don't report
  every change (see ["File systems that need full crawls"](#file-systems-that-need-full-crawls)). By
  default, it is `"refuse"`, so both the watched directory and every directory below it must report
  every change. Set it to `"allow-nested"` to allow directories below the watched directory that
  need full crawls while still refusing the watched directory itself, or to `"allow"` to allow both.
  Any other value causes an error that lists those three values. There is no project setting in
  `.watchmanconfig` or per-request option for this.
- Durations require a unit, for example `"500ms"`, `"90s"`, or `"1h 30min"`.
- `max-open-directories` is accepted on every operating system, so you can use the same config file
  everywhere.

As in Watchman, a project's own settings live in `.watchmanconfig` inside the watched directory,
called the _root_. Project settings override yours, except that `ignore_dirs` adds to your list.

Watchgoose uses these `.watchmanconfig` settings and ignores all others: `content_hash_max_items`,
`content_hash_warming`, `enforce_unique_subscription_names`, `gc_age_seconds`,
`gc_interval_seconds`, `idle_reap_age_seconds`, `ignore_dirs`, `ignore_vcs`, `settle`, and
`suppress_recrawl_warnings`. In `.watchmanconfig`, `settle` is given in milliseconds. Watchgoose
also supports a watchgoose-specific setting, `watchgoose_always_crawl`, described
[below](#uncovered-paths-p1-and-p3).

As in Watchman, `.watchmanconfig` is only read when a watch starts. To pick up changes to it, stop
watching the directory with `watchgoose unwatch` and watch it again. Running `watchgoose unwatch`
also deletes the watch's triggers. To see the active triggers, settings, and ignored directories for
a root, run `watchgoose root-status --json`.

#### Watchman global settings

Watchgoose doesn't use Watchman's system-level or user-level settings. If they contain settings that
watchgoose has an equivalent for, the daemon logs a message when it starts. If they restrict
watching with `root_restrict_files` or `enforce_root_files`, `watchgoose start` also reports that
until you set `only-watch-directories-with`.

<!-- --8<-- [start:global-settings] -->

| Setting | In watchgoose |
|---|---|
| `root_restrict_files`, or `root_files` with `enforce_root_files` | `only-watch-directories-with` |
| `root_files` without `enforce_root_files` | Not supported. `watch-project` uses a fixed list unless you set `only-watch-directories-with`. |
| `ignore_dirs` | `ignore-dirs` |
| `settle` | `settle`, with a unit |
| `idle_reap_age_seconds` | `idle-timeout`, with a unit, and `"never"` instead of 0 |
| `spawn_watchman_service` | Not supported. To set up a service, run `watchgoose install`, or run `watchgoose start --foreground` under your own service manager. |
| `content_hash_max_items`, `content_hash_warming`, `enforce_unique_subscription_names`, `gc_*`, `ignore_vcs`, `suppress_recrawl_warnings` | Supported in a project's `.watchmanconfig`. |
| `sock_access`, `sock_group`, `secondary_sock_group` | Not supported. Only you and the superuser can use your daemon. |
| `illegal_fstypes`, `illegal_fstypes_advice` | Not supported. By default, watchgoose refuses file systems that don't report every change, such as network file systems. To change that, set `full-crawls`. |
| `min_acceptable_nice_value` | Not supported. If the daemon has a low priority, the log includes a warning. |

<!-- --8<-- [end:global-settings] -->

### Versions

The `version` command returns the version number of a Watchman release, because clients compare it
against the release that added a feature. The `buildinfo` field contains watchgoose's own version.

After you update watchgoose, a running daemon stays on the old version until you restart it with
`watchgoose stop` and then `watchgoose start`. On Windows, run `watchgoose stop` before updating
`watchgoose.exe`, and `watchgoose start` afterwards. Unlike watchgoose, Watchman's daemon on Linux
checks its executable once a minute and exits if the file has been replaced.

### The `watchgoose` command line

To list all commands, run `watchgoose --help`. These commands change state:

- **`watchgoose watch [DIR]`** watches `DIR`, or the current directory if you omit `DIR`. Unlike
  `watch-project`, it doesn't look for the project that the directory belongs to. If that directory
  is already inside a watched directory, the command reports that and changes nothing. In both
  cases, it waits until the watch is saved and prints a warning if saving fails. The tool sends
  `["watch", DIR, {"unless_covered": true}]`, and the daemon's response includes `is_new`. Without
  `unless_covered`, the protocol `watch` command behaves the same as in Watchman.
- **`watchgoose unwatch [DIR]`** stops watching a directory and deletes its triggers. If the daemon
  has the count, the command prints how many triggers there were.
- **`watchgoose install`** installs and starts watchgoose as a service on Linux (systemd), macOS
  (launchd), illumos (SMF), or Windows (Task Scheduler). It also creates `watchman` next to
  `watchgoose` so that Watchman clients can find it: a symlink on Linux, macOS, and illumos, or a
  `watchman.exe` launcher on Windows (see ["Running the daemon as a
  service"](#running-the-daemon-as-a-service)).
- **`watchgoose uninstall`** removes the service, and deletes the `watchman` symlink (or on Windows,
  the `watchman.exe` launcher and `watchman.watchgoose.json`) if it belongs to this `watchgoose`,
  leaving your settings, saved watches, triggers, and `watchgoose` itself untouched.
- **`watchgoose self schema`** prints a JSON Schema that is built into watchgoose: `json-output` for
  the output of `--json`, or `protocol` for the daemon protocol. To write it to a file, pass
  `-o PATH`.
- **`watchgoose start`** starts the daemon if it isn't running and prints the path of its socket. If
  you installed the service and didn't pass `--socket`, `watchgoose start` starts that service
  rather than launching a separate background daemon. In a recognized container or an elevated shell
  on Windows, `watchgoose start` ignores the service. When you pass `--socket`, `watchgoose start`
  always starts a background daemon directly. `watchgoose start` always uses the default files, or
  the files for `--socket` if you pass it. To use `--logfile`, `--statefile`, `--pidfile`,
  `--log-level`, or `--no-save-state`, run `watchgoose start --foreground`. Without `--foreground`,
  passing any of those options fails with exit code 2.
- **`watchgoose stop`** stops the daemon and returns once another daemon can start. If you installed
  the service, `watchgoose stop` also stops the service even if its daemon keeps failing to start.
  The next daemon restores your watches. If the daemon can't save the latest watch changes, for
  example because the disk is full, the daemon stops anyway and `watchgoose stop` prints a warning.
  If the daemon is still running after a minute, `watchgoose stop` fails. Because `watchgoose stop`
  only checks the elapsed time between its requests to the daemon, it waits longer if the daemon
  accepts a connection and never responds.
- **`watchgoose start --foreground`** runs the daemon in the current process until it's stopped, for
  interactive use or service managers. To log to stderr under your own service manager, pass
  `--logfile=-`. `watchman --foreground` and `watchgoose watchman --foreground` behave the same way.

To select another daemon, pass `--socket`. A separate daemon needs only a socket path. For example,
if you pass `--socket /run/user/1000/test.sock`, watchgoose stores its log and saved watches in
`/run/user/1000/test.sock.files`, leaving your normal daemon untouched. On Windows, watchgoose
stores those files in a subdirectory of the state directory named after the pipe.

These commands only inspect state:

- **`watchgoose`** with no subcommand shows a short status of the current directory, or of the
  daemon if the current directory isn't watched.
- **`watchgoose list`** lists the watched directories. A directory counts as "up to date" if
  watchgoose has finished reading it, knows of no missed changes, and hasn't spent a second or more
  catching up with changes. A change that the operating system hasn't reported yet doesn't count.
- **`watchgoose socket`** prints the path of the socket, even when no daemon is running.
- **`watchgoose daemon-status`**, **`watchgoose root-status [PATH]`**, and
  **`watchgoose path-status PATH`** display the responses to [the commands of the same
  names](#watchgoose-specific-commands). If you omit `PATH`, `watchgoose root-status` checks the
  current directory. These commands fail if the daemon isn't running, though they still succeed if
  nothing watches the path.
- **`watchgoose doctor`** checks for [problems](#troubleshooting). It doesn't change anything unless
  you pass `--fix`.
- **`watchgoose version`** prints watchgoose's version.

Whether a command prints text or JSON, and what it reports, never depends on whether its output is
a terminal. Writing to a terminal changes only the presentation: watchgoose adjusts the line width
and uses colors instead of backticks.

**The text output is for humans and can change in any release.** Scripts should use `--json`. New
fields can appear in JSON output at any time, so ignore any fields you don't recognize. Existing
fields keep their names and meanings. New values can also appear in these fields:

<!-- --8<-- [start:new-json-values] -->

- the `source` of events, and the reasons in `losses`, `problem`, and `uncovered`
- the `source` of a setting or of an ignored directory, `full_crawls` in `config.settings`, the
  `kind` of a limit, and `log`
- `outcome`, which reports how the last run of a trigger ended
- in `watchgoose doctor`: `check`, `by`, and `result` in both lists

<!-- --8<-- [end:new-json-values] -->

When you pass `--json`, each command prints one line containing a JSON object. Every field is
described in the [JSON Schema](../crates/cli/schemas/json-format-1.json):

- `watch` includes the directory in `path`, the watched directory containing it in `root`, and
  `is_new`, which is `true` if the watch was newly started.
- `unwatch` includes `root`.
- `start` includes `socket` and `is_new`.
- `stop` includes `was_running`.
- `socket` includes `socket`.
- `version` includes `version` and `program_modified`.
- `install` and `uninstall` both print one object on stdout with `service` and `watchman` fields,
  even when the exit code is 1, though not when the exit code is 2.
  - `service` has `status` and `file`. `file` is the unit file, launch agent plist, SMF instance
    name, or `service.json`, and is `null` unless `status` is `installed` or `already_installed`.
  - `watchman` has `status`, `file`, and `reason`. `file` is `null` if `watchman` wasn't
    checked, and `reason` is `null` unless `status` is `skipped` or `failed`.
  - `status` is one of `installed`, `already_installed`, `removed`, `absent`, `disabled`,
    `skipped`, or `failed`, where `disabled` means you turned that step off with an option.
  - `reason` is one of `cannot_create`, `cannot_delete`, `not_first_in_path`, `not_in_path`,
    `not_ours`, `other_watchman`, `package_directory`, `service_failed`, or `unknown_program`.
- `list` puts an object for each root in `roots`, containing its `path`, the file count in `files`,
  and the count of triggers that failed in their last run in `failed_triggers`. Those counts are
  `null` until they're known.
- `watchgoose` with no subcommand includes either `root_status` or `daemon_status`, with the same
  contents as the command of that name. If the daemon isn't running, `daemon_status` is `null`.

Errors and warnings are written to stderr. When you pass `--json`, each error or warning is a
single line containing a JSON object with an `error` or `warning` field, and the error is always
the last line when a command fails.

If the daemon isn't running, `watch`, `unwatch`, `list`, `daemon-status`, `root-status`, and
`path-status` exit with 3 and print "watchgoose isn't running. Run `watchgoose start`, then try
again", including any `--socket` and `--config-file` options you passed. `watchgoose` with no
subcommand, `stop`, `socket`, and `doctor` still exit with 0 when no daemon is running, except that
`doctor` exits with 1 if saved triggers are waiting for the daemon.

Commands use these exit codes:

<!-- --8<-- [start:exit-codes] -->

| Code | Meaning |
| --- | --- |
| 0 | The command succeeded. |
| 1 | The command failed, or `watchgoose doctor` found something to fix or couldn't run a check. |
| 2 | The command-line arguments are invalid. |
| 3 | The daemon isn't running. |

<!-- --8<-- [end:exit-codes] -->

In a terminal, text output uses colors unless `NO_COLOR` is set. To override both terminal
detection and `NO_COLOR`, pass `--color always` or `--color never`. Watchman's command-line
interface doesn't have these options and works as in Watchman.

#### Running the daemon as a service

`watchgoose install` sets up watchgoose as a service on Linux (systemd), macOS (launchd), illumos
(SMF), and Windows (Task Scheduler). It also creates `watchman` next to the `watchgoose` binary you
ran so that Watchman clients can find it:

- On Linux, macOS, and illumos, `watchman` is a symlink to that binary.
- On Windows, `watchman.exe` is a launcher: a copy of `watchgoose.exe` that only starts the
  installed `watchgoose.exe` with the same arguments and passes on its exit code. If `watchman.exe`
  is killed, `watchgoose.exe` ends too. The path of `watchgoose.exe` is in
  `watchman.watchgoose.json` beside it. If you update `watchgoose.exe` at the same path,
  `watchman.exe` starts the new version. If you move `watchgoose.exe`, `watchman.exe` can't start
  it, and it tells you to delete `watchman.exe` and run `watchgoose install` again.

`watchgoose uninstall` removes both the service and `watchman`, leaving your settings, saved
watches, triggers, and `watchgoose` itself untouched. Neither command edits Git or jj settings,
changes shell startup files or `PATH`, or uses `sudo`. On illumos, however, watchgoose runs SMF
commands with `pfexec`.

On Linux without `systemctl`, or inside a recognized container such as Docker, Podman, or distrobox,
installing or removing the service fails with exit code 1. In those environments, to start the
daemon in the background, run `watchgoose start`. Under your own service manager, run
`watchgoose start --foreground --logfile=-`, which logs to stderr. To create `watchman` without
installing a service, pass `--no-service`.

Run `watchgoose install` from your normal login shell. The installed service saves:

- your `PATH`, so that the daemon and your triggers find the same programs
- the environment variables that locate your settings: `XDG_CONFIG_HOME`, `GIT_CONFIG_GLOBAL`,
  `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`, `JJ_CONFIG`, and on Unix `XDG_STATE_HOME`
- the resolved path of the `watchgoose` binary
- the absolute path of your config file, from `--config-file` or the default location

If you change any of those variables, the config file path, or the location of `watchgoose`,
including changing the target of a symlink that points to `watchgoose`, run `watchgoose uninstall`
and then `watchgoose install`. Watchgoose won't replace an existing service whose settings differ.
Running `watchgoose install` again with the same settings succeeds, and starts the service if it is
stopped.

`watchgoose install` first checks whether it can create `watchman`. If not, it exits with 1, changes
nothing, and says what to do. This happens if:

- the directory containing `watchgoose` isn't on `PATH`
- another `watchman` already exists anywhere on `PATH`
- a file named `watchman`, or `watchman.exe` on Windows, already exists in that directory, because
  watchgoose never replaces an existing file
- the directory belongs to a package manager: under `/nix/store`, `/etc/profiles`,
  `~/.nix-profile`, `/opt/homebrew`, `/home/linuxbrew`, or `/usr`, including subdirectories such as
  `/usr/local`

To install only the service in these cases, pass `--no-watchman`. If an earlier `watchgoose install`
created `watchman`, it stays valid as long as programs find it first on `PATH`.

Next, `watchgoose install` installs and starts the service, waiting up to 20 seconds for the daemon
to respond. If installing or starting the service fails, watchgoose exits with 1 without creating
`watchman` and suggests `watchgoose start` or `watchgoose install --no-service`.
`watchgoose install` never starts a background daemon on its own. If a step fails while creating the
service for the first time, watchgoose undoes the partial installation and reports that it did so.
If that cleanup also fails, watchgoose reports the failure and suggests `watchgoose uninstall`.

After the service is running, `watchgoose install` creates `watchman`.

If creating `watchman` (or `watchman.exe` on Windows) fails, for example because the directory
isn't writable, the service stays installed and running, and `watchgoose install` prints an error
and exits with 1. After fixing the cause, run the same command with `--no-service` to create
`watchman` without changing the service.

Some notes on options, stopping, and uninstalling:

- **Managing only one part.** To install or remove only `watchman` and leave the service as it is,
  pass `--no-service`. To install or remove only the service and leave `watchman` as it is, pass
  `--no-watchman`. You can't pass both options together, and you can't combine `--no-watchman` with
  `--watchman-dir`.
- **Choosing another directory for `watchman`.** To place `watchman` in a directory other than the
  one containing `watchgoose`, pass `--watchman-dir DIR`, where `DIR` is an absolute path to an
  existing directory on `PATH`. With `--watchman-dir`, package-manager directories are allowed, and
  `DIR` may appear earlier on `PATH` than another `watchman`, though not after one.
- **Other options.** You can't pass `--socket` or daemon options such as `--log-level` to
  `watchgoose install`. Global options such as `--json` and `--config-file` can go before or after
  `install` or `uninstall`, for example `watchgoose --json install` or `watchgoose install --json`.
- **Exit codes.** `watchgoose install` and `watchgoose uninstall` exit with 0 when they succeed,
  including when nothing needed to change. They exit with 1 if anything you asked for isn't done.
  There is one exception: `watchgoose uninstall` leaves a `watchman` that watchgoose didn't create
  in place, prints a warning, and exits with 0, or with 1 if you passed `--no-service` or
  `--watchman-dir`. Both commands exit with 2 when the options are invalid or `--watchman-dir` isn't
  an absolute path to an existing directory.
- **Service installation failures.** Installing the service fails if `PATH` contains a relative
  entry, if `config.toml` has an error, if a service or service file with watchgoose's name already
  exists and wasn't created by watchgoose, or if a non-service daemon is already running. If a
  non-service daemon is already running, stop it with `watchgoose stop` first.
- **Stopping and updating.** On all supported operating systems, `watchgoose stop` also stops a
  service whose daemon keeps failing to start, for example because of a broken config file. After
  updating watchgoose at the same path on Unix, run `watchgoose stop` and then `watchgoose start` to
  switch to the updated binary. On Windows, run `watchgoose stop` before updating `watchgoose.exe`,
  and `watchgoose start` afterwards.
- **Uninstalling.** `watchgoose uninstall` removes the service first, and if that fails, it exits
  with 1 without touching `watchman`. Next, it deletes `watchman`, but only if it belongs to the
  `watchgoose` binary you ran:

  - On Linux, macOS, and illumos, `watchman` must be a symlink to the exact path of that binary.
  - On Windows, `watchman.watchgoose.json` must have the path of that binary (ignoring letter case
    and a `\\?\` prefix) and the hash of `watchman.exe`. Both files are deleted.

  Any other file, including a copy of `watchgoose.exe` made by hand, is left
  untouched, and watchgoose prints a warning and exits with 0, or with 1 if you passed
  `--no-service` or `--watchman-dir`. `PATH` doesn't matter for `watchgoose uninstall`, and the
  command still succeeds if the service or `watchman` is already missing. If you installed
  `watchman` with `--watchman-dir`, pass the same `--watchman-dir` when uninstalling.

##### Linux (systemd)

`watchgoose install` writes a systemd user unit to
`$XDG_CONFIG_HOME/systemd/user/watchgoose.service`, or `~/.config/systemd/user/watchgoose.service`
by default, and enables it for `default.target` so that the service starts when you log in. In
`--json` output, `service.file` is this unit file path. `watchgoose install` doesn't change
systemd's lingering setting, so by default systemd's user manager and the daemon stop after your
last logout.

The unit records `XDG_CONFIG_HOME` and `XDG_STATE_HOME` using their defaults if unset, along with
`PATH` and any of the Git and jj variables listed above that are set in the installing shell. Every
other environment variable comes from systemd's user manager.

Installing the service fails if `PATH` has an empty entry, if a path contains a control character
or non-UTF-8 bytes, or if the binary's path contains a quote or backslash.

The service logs to the systemd journal, which you can view with
`journalctl --user --unit=watchgoose.service`. If the daemon fails, systemd restarts it after 5
seconds using `Restart=on-failure`. If the daemon loses its socket or lock file, it exits with 1 so
that systemd restarts it. When you run `watchgoose stop`, the daemon exits with 0, so the service
stays stopped until you run `watchgoose start`, run `systemctl --user start watchgoose.service`, or
log in again to start the user manager. systemd gives the daemon 45 seconds to stop.

To customize the unit, run `systemctl --user edit watchgoose.service`. `watchgoose uninstall` leaves
drop-in files untouched. After updating watchgoose at the same path, you can also restart the
service with `systemctl --user restart watchgoose.service`. If
`~/.config/systemd/user/watchgoose.service` exists but wasn't created by watchgoose,
`watchgoose start` fails and tells you to run `systemctl --user start watchgoose.service`, and
`watchgoose uninstall` leaves the file untouched.

##### macOS (launchd)

`watchgoose install` writes `~/Library/LaunchAgents/dev.watchgoose.daemon.plist`, and then loads and
starts `gui/<UID>/dev.watchgoose.daemon` in launchd immediately. Watchgoose looks up your home
directory in the user database rather than reading `$HOME`. In `--json` output, `service.file` is
the plist path.

launchd starts the service at each graphical login and stops it at logout. To install or start the
service, you must have an active graphical login session on the Mac. Running `watchgoose install`
over SSH works while that graphical session is active, and otherwise fails and suggests logging in
or using `watchgoose start` without a service. `watchgoose uninstall` works even without a graphical
session.

Besides the saved variables listed above, launchd adds `HOME`, `USER`, `LOGNAME`, `SHELL`,
`TMPDIR`, and `SSH_AUTH_SOCK`. The daemon writes its log, including startup errors, to the normal
`log` file in the socket directory shown by `watchgoose socket`, and `watchgoose install` prints
that path. As a launchd service, the daemon can have up to 10,240 files open.

If the daemon crashes or exits with a nonzero status, launchd restarts it at most once every 10
seconds. If the daemon was last started less than 10 seconds ago, `watchgoose start` can take up to
10 seconds. When you run `watchgoose stop`, the daemon stays stopped until you run
`watchgoose start` or log in again. If the daemon keeps failing, `watchgoose stop` unloads the
service, and `watchgoose start` or the next login loads it again.

`watchgoose uninstall` waits until the daemon has exited. If only the plist file was deleted,
`watchgoose install` replaces the loaded service, and `watchgoose uninstall` removes it.

macOS shows a notification that "watchgoose" can run in the background and lists it in System
Settings under General, Login Items & Extensions. If loading the service fails for any reason other
than `launchctl disable`, the error message points you to that Login Items setting. If the service
was disabled in launchd, `watchgoose install` and `watchgoose start` fail and tell you to run
`launchctl enable gui/<UID>/dev.watchgoose.daemon`. To inspect launchd's state for the service, run
`launchctl print gui/$(id -u)/dev.watchgoose.daemon`.

Your terminal's privacy permissions don't apply to the launchd service. To watch Desktop, Documents,
network file systems, or external volumes, allow `watchgoose` in System Settings under Privacy &
Security and then restart the service. `watchgoose install` prints a hint about this.

##### illumos (SMF)

`watchgoose install` creates a per-user SMF instance named `svc:/site/watchgoose/daemon:uid<UID>`.
In `--json` output, `service.file` is this instance name, and no manifest file stays on disk. The
service starts when the system boots, after `milestone/multi-user`, rather than at login. It runs as
the installing user with that user's default groups, in their home directory. Installing, starting,
stopping, and removing the service runs `pfexec svccfg` and `pfexec svcadm`, so your account needs
the `Service Management` rights profile.

Besides the saved variables listed above, the service keeps `HOME`, `LOGNAME`, and `USER` from the
installing shell, along with SMF's own variables. Because SMF truncates values after 4,095 bytes,
`watchgoose install` fails if `PATH` is longer than that. `watchgoose start` and `watchgoose stop`
only use the SMF service if it was installed with the same `XDG_STATE_HOME`, because otherwise the
service's daemon uses a different socket.

The service logs to `/var/svc/log/site-watchgoose-daemon:uid<UID>.log`, which stays on disk after
`watchgoose uninstall`. SMF restarts the daemon after every exit, including a clean exit, so
`watchman shutdown-server` and `watchgoose watchman shutdown-server` only restart it. To stop the
daemon, run `watchgoose stop`, which disables the service until the next boot using
`svcadm disable -t`. Running `watchgoose start` enables it again, even from the maintenance state.
If the daemon keeps failing, SMF restarts it about once a second until it succeeds or you run
`watchgoose stop`, because SMF has no setting for a longer restart delay. Trigger commands that are
already running when the daemon crashes keep running.

`watchgoose uninstall` leaves the empty `site/watchgoose/daemon` service behind, because deleting it
would delete other users' instances. `svcs` doesn't show this empty service. If nobody else on the
system uses it, you can remove it with `pfexec svccfg delete site/watchgoose/daemon`.

##### Windows (Task Scheduler)

`watchgoose install` creates a scheduled task named `watchgoose-<SID>`, where `<SID>` is your
security identifier. The task starts when you log in, and `watchgoose install` starts it
immediately. Installing the service doesn't need administrator rights. The service's settings are
stored in `%LOCALAPPDATA%\watchgoose\service.json`, which is `service.file` in `--json` output.
`watchgoose uninstall` stops the daemon and deletes the scheduled task and `service.json`.

You can't run `watchgoose install` or `watchgoose uninstall` from an elevated administrator shell,
because an administrator daemon uses its own files and named pipe, whereas the service always runs
without administrator rights. In an elevated shell, `watchgoose start` ignores the service and
starts a separate daemon.

The scheduled task runs a small supervisor, which is a second `watchgoose.exe` process with no
console window. If the daemon crashes or exits with an error, the supervisor restarts it after 5
seconds. `watchgoose stop` stops both the daemon and the supervisor, even while the supervisor is
waiting to restart a daemon that keeps failing, and both stay stopped until you run
`watchgoose start` or log in again. Ending the task in Task Scheduler doesn't stop the daemon, so
use `watchgoose stop` instead. If the supervisor is killed on its own, the daemon keeps running, but
nothing restarts it after a crash. To restore the supervisor, run `watchgoose stop` and then
`watchgoose start`.

The service saves the variables listed above from the installing shell, including `XDG_CONFIG_HOME`
if it is set, because Git reads it. Every other variable comes from the Windows login environment.
Empty entries in `PATH` are skipped because installers often leave an extra semicolon, while a
relative entry causes `watchgoose install` to fail. The service writes its log to
`%LOCALAPPDATA%\watchgoose\log`, the same file that `watchgoose start` uses. The log also records
when and why the daemon was restarted.

Some Windows-specific limits and recovery notes:

- **Percent signs in the binary's path.** Task Scheduler expands the name of any existing
  environment variable wrapped in percent signs in the path to `watchgoose.exe`, such as `%TEMP%`.
  If `watchgoose.exe` is in such a directory, `watchgoose install` fails after 20 seconds and
  removes the service. Spaces, `&`, and a single `%` work.
- **Hanging daemons.** If the daemon accepts a connection and hangs without responding,
  `watchgoose install`, `watchgoose start`, and `watchgoose stop` wait until you press Ctrl-C,
  because reading from a Windows named pipe has no timeout. End the hanging daemon in Task Manager.
- **Moved binary or deleted task.** If `watchgoose.exe` was moved or deleted, `watchgoose start`
  reports that and tells you to run `watchgoose uninstall` and then `watchgoose install`. If the
  scheduled task was deleted by hand, `watchgoose start` tells you to run `watchgoose install`,
  which creates it again.

#### Daemon environment

When `watchgoose start` launches a daemon in the background, it passes on a fixed set of environment
variables so that temporary shell settings don't stay in a long-lived daemon:

- **All systems**: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LANGUAGE`, `LC_*`, `TZ`,
  `TMPDIR`, `XDG_*`, `CONTAINER_ID`, `SSH_AUTH_SOCK`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`,
  `GIT_CONFIG_NOSYSTEM`, `JJ_CONFIG`, and the proxy variables `HTTP_PROXY`, `HTTPS_PROXY`,
  `ALL_PROXY`, and `NO_PROXY` in both upper and lower case.
- **Windows**: also `SYSTEMROOT`, `WINDIR`, `COMSPEC`, `PATHEXT`, `USERPROFILE`, `APPDATA`,
  `LOCALAPPDATA`, `TEMP`, `TMP`, `HOMEDRIVE`, `HOMEPATH`, `SYSTEMDRIVE`, `PROGRAMDATA`,
  `PROGRAMFILES`, `PROGRAMFILES(X86)`, `USERNAME`, and `USERDOMAIN`.

When the daemon runs in the background, trigger commands also receive only these variables, plus the
variables that watchgoose sets itself.

If you start the daemon in the foreground with `watchgoose start --foreground`, it keeps your whole
environment. Whichever way the daemon was started, trigger commands never receive Git's repository
variables, such as `GIT_DIR` and `GIT_INDEX_FILE`.

### Triggers

You can have the daemon run a command whenever matching files change by setting up a _trigger_. For
example, this runs `./build.sh` when Rust files change:

```bash
watchgoose watchman watch .
watchgoose watchman -- trigger . build '**/*.rs' -- ./build.sh
```

If matching files already exist, `./build.sh` runs once for all of them. If no files match, the
command doesn't run. When you change a matching file such as `src/main.rs`, it runs again. If
several matching files change, the trigger combines the changes into one run. Each run receives the
names of the changed files as arguments and a JSON list with more details about them on stdin.

The pattern has to match the whole path from the watched directory, so `*.rs` matches only files
directly in that directory, while `**/*.rs` also matches files in subdirectories.

**A trigger can run itself again if its command writes to a file that matches the pattern.** Keep
the command's outputs outside the matched paths, or have the command write only when the contents
differ.

To inspect or remove the trigger, use these commands:

```bash
watchgoose root-status
watchgoose watchman trigger-list .
watchgoose watchman trigger-del . build
```

Triggers don't run while the daemon is stopped, and file changes don't start the daemon. See
["Triggers after a restart"](#other-differences) for what happens once the daemon runs again.

### Troubleshooting

To check for problems with watchgoose, run `watchgoose doctor`. It explains what each result means
and tells you how to fix it. `watchgoose doctor` works even if the daemon isn't running or doesn't
respond, and none of its checks wait for more than a few seconds, even on a slow network file
system. So if a command seems to hang, you can run `watchgoose doctor` in another terminal. If you
interrupt the hanging command, it may have taken effect anyway.

`watchgoose doctor` doesn't change anything or run other programs unless you pass `--fix`. To list
the checks that passed as well, pass `--verbose`. `watchgoose doctor` inspects:

- **The daemon**: whether it is running and responding, whether it is from the same build as this
  `watchgoose` binary, which other daemons you have on Linux, who can access the daemon's files,
  whether the saved watches exist and can be read, and whether saved triggers are waiting for a
  daemon that isn't running
- **inotify limits**: `max_user_watches` and `max_user_instances`
- **Programs**: whether the first `watchgoose` and the first `watchman` in your `PATH` are this
  program
- **Settings**: mistakes in `config.toml` and in each `.watchmanconfig`, and changes that the
  daemon hasn't read yet
- **Each watched directory**: whether it still exists and can be read, whether the daemon watches
  each directory in the state file, why a watch was refused or couldn't be restored, whether its
  file system reports changes, whether hard links make queries slow, and whether the last run of a
  trigger failed

Some results are notes rather than problems:

- A stopped daemon. If saved triggers are waiting for it, this is reported as a warning instead.
- A missing `watchman` command.
- Another running daemon that works.
- A `watchgoose` or `watchman` in `PATH` that is a script.
- A directory in the state file that the daemon doesn't watch, when the daemon may be using another
  state file.

If something couldn't be checked, `watchgoose doctor` says so instead of reporting it as fine. The
exit code is 0 if there is nothing to fix and everything could be checked, and 1 otherwise.

To have watchgoose apply safe repairs, run `watchgoose doctor --fix`. It shows each change it can
make and asks for your confirmation before applying it, then runs `doctor`'s checks again. It only
makes changes that can't harm anything that already works:

- **Permissions of the daemon's files.** `watchgoose doctor --fix` removes other users' permissions
  on the daemon's files.
- **Low inotify limits, on Linux.** Raising inotify limits requires administrator access, so
  watchgoose writes a file to `/etc/sysctl.d` and applies it. If watchgoose isn't allowed to write
  there, it shows the commands with `sudo` and runs them if you confirm that prompt. In a container,
  the limits belong to the host, so `watchgoose doctor --fix` prints the commands instead of running
  them.

To accept all fixes, pass in `--yes` (this will not run commands that require `sudo`). For fixes
that need administrator access, it prints the commands for you to run instead.
`watchgoose doctor --fix` never restarts the daemon, and never stops another daemon or an
unresponsive daemon. If a daemon needs a restart, `watchgoose doctor` tells you to restart it
through your service manager if one runs it, or to run `watchgoose stop` and then `watchgoose start`
otherwise.

For machine-readable output, pass `--json`. The output contains a `checks` array with one object
for each of `doctor`'s checks:

- `check`: the name of the check.
- `result`: one of `fine`, `note`, `warning`, `problem`, or `unknown`.
- `what`: a description of what the check found.
- `subject`: included when several entries can share the same check name. It holds a `directory` or
  a `process_id`, with `directory` set to `null` if the path isn't UTF-8.
- `meaning` and `fix`: included when `result` is `note`, `warning`, or `problem`. Inside `fix`,
  `by` is `watchgoose`, `administrator`, or `user` depending on who can make the change, and each
  item in `commands` has a `line`.

Like the text output, the message texts in JSON output can change. To apply fixes with JSON output,
pass `--fix --json` along with `--yes`. The output then includes a `fixes` array whose entries have
a `result` of `fixed`, `no_effect`, `failed`, or `left_to_administrator`.

### Watchgoose-specific commands

Watchgoose adds status commands that report how watchgoose is doing. They never watch a directory or
run a sync, and they respond even while a sync hangs:

- **`daemon-status`** reports on the daemon itself: its version, memory usage, settings, limits,
  and the status of each root. In JSON output, `config.settings.full_crawls` is `refuse`,
  `allow_nested`, or `allow`. The list of roots also includes saved watches that couldn't be
  restored, such as a root with an invalid `.watchmanconfig`, and watches that ended, such as a
  root refused by [`full-crawls`](#file-systems-that-need-full-crawls). Both appear with state
  `ended` and the reason.
- **`root-status`** reports on the root containing a given path: whether events work, how long
  queries take, when background checks run, and which paths the operating system doesn't report
  every change for. For a saved watch that couldn't be restored or a watch that ended, it reports
  state `ended` and the reason. For each trigger, it shows the command, which files it runs for,
  whether it is running, and when and how its last run ended. If that run failed, both
  `root-status` and `daemon-status` report a warning. The daemon forgets trigger run results when
  it stops.
- **`path-status`** reports on a single path: whether watchgoose knows about it, whether
  watchgoose's view matches what is on disk, whether it is ignored and by which setting, and whether
  the system reports changes to it. It shows the size, permissions, owner, link count, timestamps,
  and inode number, listing both values where watchgoose and the disk differ. For a deleted path, it
  shows the last values watchgoose recorded. It also includes the state of the root, because nothing
  is certain about a path while the root can't be read or has lost events. If the path is a symlink,
  `path-status` doesn't follow it.

Each of these commands opens the root directory to check whether it still exists. If a file system
doesn't respond within a second, the status says so.

[The command line](#the-watchgoose-command-line) prints these responses as text. Clients can also
send the commands over the socket in JSON or BSER, and `watchman root-status` prints the response as
JSON:

```json
["root-status", "/home/me/project"]
["daemon-status", {"protocol_version": 1}]
```

Some notes on the responses:

- **Versioning**: Unlike Watchman's responses, the fields are typed and versioned, with the version
  reported in `protocol_version`. If a request omits `protocol_version` or sets it to `null`, the
  daemon responds with version 1. To see which versions the daemon supports, send
  `watchgoose-hello`. [Daemon protocol versions](protocol-versions.md) explains how a client picks
  one.
- **Schema and units**: Every field is listed in the
  [JSON Schema](../crates/types/versions/schemas/v1.json). Unknown fields in the options return an
  error. Fields ending in `_ms` are in milliseconds, and fields ending in `_us` are in
  microseconds.
- **`stat` fields**: For a symlink, `stat` describes the symlink itself rather than its target.
  Timestamps are in seconds and nanoseconds since 1970. `device` is 16 hex digits and `file` is 32
  hex digits, because JSON and BSER can't represent every possible value. Here `file` is the inode
  number on Unix, or the file ID on Windows. On Windows, `access` says only whether a file is
  read-only.
- **Users and groups**: Users and groups are numeric IDs. The text output shows their names if they
  appear in `/etc/passwd` and `/etc/group`, because asking the system for a name can hang.
- **Trigger definitions**: A trigger's `definition` holds its command and expression. It is always
  `null` in `daemon-status`, because commands can contain secrets. In JSON responses, it is also
  `null` if part of the command isn't UTF-8. To see all the fields a trigger was created with, use
  `trigger-list`.
- **Errors**: Error details appear in `watchgoose_error`, alongside the text in `error`.
- **Query timings**: `usual_us` is the median of the last 256 completed queries, and `slowest_us`
  is the slowest query since the watch began. Both exclude any `settle_period`.
- **Example paths**: `examples` holds up to three paths and is always empty in `daemon-status`.
  JSON responses omit non-UTF-8 paths.
- **Non-UTF-8 paths in JSON**: JSON has no way to represent non-UTF-8 paths. In JSON,
  `daemon-status` omits any root with a non-UTF-8 path and reports that in `warning`. It also sets
  the socket, log, or config file path to `null` if that path isn't UTF-8. Asking about a non-UTF-8
  root or a path inside it over JSON returns an error, so use BSER instead.
- **Sensitive information**: Review a response before sharing it. `daemon-status` includes the paths
  of the roots, socket, log, and config file, your settings, the ignored directories, and the names
  of subscriptions, triggers, and asserted states. `root-status` and `path-status` also include
  file names, and `root-status` includes trigger commands.
- **Permissions**: Only the user who started the daemon can run these status commands, while anyone
  who can connect can run `watchgoose-hello`.
- **Unknown values**: A field is `null` when its value isn't available, such as memory usage on
  systems other than Linux. On macOS and illumos, a subscription's `process_id` is `null`, as in
  `debug-status`.

Watchgoose's library also uses its own native commands for `Gander::connect_watchgoose`:
`watchgoose-watch`, `watchgoose-query`, `watchgoose-sync`, `watchgoose-wait`, and
`watchgoose-look-again`. The daemon responds to them only in BSER, and only for the user who started
the daemon.

Watchman clients and programs that call `watch` after `Gander::connect_watchgoose` share the same
watches. For example, `watch-del` ends the watch for those programs as well, and a watch isn't idle
while one of them holds a handle to it. `watch_file` and `watch_entries` never contact the daemon,
and `Gander::new` doesn't use it at all. See [the design document](design.md#daemon-clients) for
details.

## Major differences

### Uncovered paths (P1 and P3)

Like Watchman, watchgoose mostly looks at files that the operating system reports as changed. For
some paths, the operating system doesn't report changes. We call these paths _uncovered_. The
[design](design.md#uncovered-paths-and-checks) has the complete list, and the most common cases are:

- files on network file systems, FUSE, and virtual machine shared folders, when allowed by
  `full-crawls` (see [File systems that need full crawls](#file-systems-that-need-full-crawls))
- files with several hard links, when a program writes to one through another name
- files that the operating system can't watch because a limit was reached

Normally, a query first brings watchgoose's in-memory view of the directory tree up to date, which
is called a _sync_. Every query that syncs looks at uncovered paths before responding, so it finds
changes to them. Watchman doesn't do this, so its responses can miss a change. For hard links,
looking at uncovered paths works only for names that watchgoose knows (see
[below](#unseen-hard-links)).

The trade-off is time: when `full-crawls` allows watching a network file system or another file
system that doesn't report every change, a syncing query reads the metadata of the whole directory
tree, which is called a _crawl_. To make queries faster, add directories to `ignore_dirs` if no
client needs their files, because changes in ignored directories are never reported.

A query with a `sync_timeout` of `0` skips uncovered paths, though if watchgoose hasn't read the
directory tree yet, that initial read still happens. The `clock` command looks at uncovered paths
when the client passes a `sync_timeout` other than `0`, and skips them otherwise.

These commands also look at uncovered paths:

- `flush-subscriptions`, because the client expects to have every earlier change once it finishes.
- `state-enter` and `state-leave`, because otherwise a subscription that drops changes during an
  asserted state could drop an earlier change that was noticed late.
- `subscribe` for its first response, and a new trigger before its command runs for the first time.

On an already watched root, `watch` and `watch-project` don't look at uncovered paths, because
their responses don't include files. When starting a new watch, they read the directory tree first
to check [file system support](#file-systems-that-need-full-crawls).

**Subscriptions and triggers receive changes to uncovered paths late.** To find those changes for
them, watchgoose looks at uncovered paths in the background in a _background check_. A check runs at
most once every 10 seconds, or once every 30 seconds on illumos. If a check is slow, watchgoose
spaces checks further apart: it waits 100 times as long as the check took, up to 2 minutes (unless
the check takes longer than about 13 seconds). Checks run only if a client has queried the root
since the last check, or if the root has subscriptions or triggers. Watchman doesn't run background
checks.

**Queries can also miss certain changes until a background check runs.** Due to platform defects,
this applies to the following cases, including on the first query after a long pause because checks
run only while the root is in use:

- on macOS, deleted files that once had several hard links, in directories that watchgoose doesn't
  keep open (see [below](#open-directories-on-macos))
- on illumos, changes made while watchgoose starts watching a file
- on Windows, files on ReFS that were deleted while a program had them open, if watchgoose can't
  read the volume's change journal

To see when checks run, inspect `watchgoose_checks` in the output of
`watchgoose watchman debug-root-status /path/to/root`:

- `ms_since_last` is how long ago the last check started. That check found every change from before
  it started, as far as a check can find it. A crawl counts as a check unless it happened only
  because the root itself changed.
- `last_took_ms` is how long that check took, excluding time spent waiting for events or a thread.
- `ms_until_next` is the time until the next check is due. It is `null` if no check is planned,
  which happens when the directory tree hasn't been read yet, the operating system reports events
  for every path, no client is using the root, or syncs are failing.

The same command lists the count of uncovered paths for each reason under `watchgoose_uncovered`.
The numbers count what a check looks at, so a directory that the operating system can't watch counts
as one even though every query also has to look at all the files inside it.

Responses include a `warning` when a limit or error stops the operating system from watching a
path, or when a file system doesn't report every change. Other reasons, such as several hard links,
mount points, and `unregistered`, don't produce a warning. Unreadable paths have a separate warning
of their own. A warning appearing or going away doesn't send a subscription message on its own.
Instead, the next message about files carries the current warning.

On macOS, due to platform bugs, queries can also miss the following changes:

- **Late events.** Watchgoose reports the change once the event arrives. Events usually arrive
  almost immediately, but under heavy file system load they can be delayed by several minutes.
- **Writes to open files.** Watchgoose sees the change once the file is closed.

This limitation is not indicated in query responses. The [design](design.md#macos-fsevents)
describes macOS FSEvents behavior in detail, and lists other cases under
["Known limits"](design.md#known-limits).

To avoid these limits for one root, set `watchgoose_always_crawl` to `true` in `.watchmanconfig`. To
apply this setting to every root, set `always-crawl = true` in `config.toml`. With this setting,
every query that syncs crawls the whole directory tree, so it finds all of these changes. For large
directory trees, this makes queries much slower. Subscriptions and triggers still wait for events
and checks, so they can still receive these changes late unless a query finds them first.

### File systems that need full crawls

Some file systems don't report every change, so every syncing query has to crawl the whole
directory tree or all of a mounted subdirectory, and subscriptions and triggers receive changes
late. Watchman watches any file system unless its type is listed in `illegal_fstypes`. Watchgoose
instead refuses file systems that don't report every change by default, without a separate list of
illegal file system types.

To allow watching these file systems, set `full-crawls` in watchgoose's `config.toml` and restart
the daemon:

- `full-crawls = "refuse"`: the default. Both the root and every non-ignored directory below it
  must be on a file system that reports every change.
- `full-crawls = "allow-nested"`: directories below the root may need full crawls, while the root
  itself must still report every change.
- `full-crawls = "allow"`: both the root and directories below it may need full crawls.

Any other value is a configuration error that lists the three valid values. `full-crawls` is a
daemon-only setting read at startup, with no `.watchmanconfig` setting and no per-request option.
Programs that use `Gander::connect_watchgoose` follow the daemon's setting, while `watch_file` and
`watch_entries` aren't affected.

Which file systems report every change depends on the operating system:

- **Linux**: Watchgoose allows ext2, ext3, ext4, btrfs, XFS, f2fs, bcachefs, ZFS, tmpfs, ramfs,
  overlayfs, erofs, and squashfs. Every other file system needs full crawls and is refused by
  default, including NFS, SMB, Ceph, `vfat`, `exfat`, FUSE file systems such as sshfs and ntfs-3g,
  9p, virtiofs, proc, and any unknown type.
- **macOS**: Watchgoose allows APFS and HFS+, provided that watchgoose can put its temporary cookie
  files on the same volume as the root. Every other file system is refused by default, and APFS or
  HFS+ on a different volume from watchgoose's temporary files is also refused. If watchgoose can't
  place its temporary files on the root's volume, the root is refused. This happens on a read-only
  volume, or when the root is the whole volume.
- **illumos**: Watchgoose allows ZFS, tmpfs, and UFS. Every other file system is refused by default.
- **Windows**: `full-crawls` has no effect. Network file systems, FAT32, and exFAT can't be watched
  on Windows at all.

Watchgoose still crosses mount points whose file system reports every change, such as another ext4
disk, a ZFS dataset, or a tmpfs mount. Ignored directories don't cause a refusal, because watchgoose
never opens them. To leave out a nested mount without changing `full-crawls`, add that directory
to `ignore_dirs` in `.watchmanconfig`.

When you start a watch with `watch`, `watch-project`, or `watchgoose watch`, watchgoose reads the
directory tree first, so those commands fail directly if the root or a non-ignored directory below
it is refused. The error names the path, the file system type when it is known, and how to either
ignore a nested directory in `.watchmanconfig` or change `full-crawls` in `config.toml`.

If a file system that needs full crawls is mounted under a root that is already watched, the watch
ends when watchgoose finds it. Queries, waits, and subscriptions receive the reason as an error.
Watchgoose never silently omits the directory from a response.

A new watch that is refused before it ever worked isn't saved to the state file. A watch that was
already saved in the state file, or had worked before, stays in the state file along with its
triggers, though its triggers don't run while the watch is ended. `root-status`, `daemon-status`,
and `watchgoose doctor` report why the watch ended. The watch resumes after you restart the daemon
with a setting that allows it, or when the directory is watched again.

When watchgoose refuses a watch, jj falls back to scanning the working copy, and Buck2 can fail the
build.

#### Unseen hard links

On Linux, once watchgoose has seen that a file has several hard links, it looks at the names it
knows before responding to a query that syncs. This detects writes made through another name, which
Linux doesn't report to the watched directory.

If a file later gets another name outside the watch, or inside a directory that watchgoose skips,
watchgoose can miss writes through that name indefinitely. That can leave `jj status` clean or a
build out of date. For example, this happens when one tool links a source file into a directory in
`ignore_dirs` and another tool writes to that copy without replacing it. The same can happen on
macOS.

If your tools do this, set `watchgoose_always_crawl` in `.watchmanconfig` as described above. This
setting takes effect when the watch starts. In the library, use `SyncMode::Crawl`.

To check what jj reports without watchgoose, run `jj --config fsmonitor.backend=none status`.

### Open directories on macOS

On macOS, watchgoose keeps directories open because the kernel then reports every change to the
names in them. For directories that aren't open, watchgoose can initially miss that a file was
deleted if the file ever had several hard links. A background check finds it later.

To limit how many directories the daemon keeps open across all watches, set `max-open-directories`
in `config.toml`. Set it to `0` to keep no directories open. By default, watchgoose raises its own
limit on open files as far as macOS allows and caps open directories at the smallest of a quarter
of that limit, an eighth of `kern.maxfiles`, and 8,192.

Watchgoose logs both how many files it can have open and how many directories it will keep open at
most. Even if you set `max-open-directories` higher than macOS allows, watchgoose still reserves
some file descriptors for other work. If the daemon runs out of file descriptors, it keeps fewer
directories open for several minutes.

To see whether a higher limit would help, run `watchgoose watchman debug-root-status /path/to/root`.
To find out how many directories aren't open, look at `unregistered` under `watchgoose_uncovered`.
Ignored directories count too, because a file in one can have a second name that isn't ignored.

On other operating systems, watchgoose doesn't keep directories open this way and ignores
`max-open-directories`:

- On Linux, the relevant limits are the `fs.inotify.max_user_watches` sysctl and the
  `fs.inotify.max_user_instances` sysctl, which limits how many roots there can be.
- On illumos, the relevant limit is the `process.max-port-events` resource control.

### Files that stop matching (P2)

Suppose a client asks for files with `["type", "f"]` and later asks what changed since then. If the
file `foo` was replaced with a directory in between, Watchman's response doesn't mention `foo`
because a directory doesn't match, so the client keeps `foo` in its list of files forever.

Watchgoose reports `foo` with `"exists": false`. It does this for every path that changed, doesn't
currently match, and could have matched at the point marked by the token from an earlier response.
That token, passed as `since`, is the client's _clock_. Subscriptions work the same way.

Watchgoose remembers only a little about earlier states:

- If a file has existed since before the clock, watchgoose knows that it had the same type then.
- If the path is new, watchgoose knows that nothing was there.
- Watchgoose doesn't know earlier sizes or timestamps, or what was there before a file that was
  deleted and created again.

As a result, a client can receive `"exists": false` for a path it never had. With terms on names,
types, or `empty`, this is rare because files don't often change their type or become empty. With a
term such as `["size", "gt", 10000]`, every small file that changes is reported this way. For any
path reported this way, the other fields hold its current values.

If an expression contains a `since` term with a clock so old that watchgoose has forgotten deletions
after it, every file counts as changed since that clock. Files can then start to match without
changing, so the next response is a complete list with `is_fresh_instance` set to `true`. A
subscription receives this complete list as soon as watchgoose forgets deletions after that clock,
even if no file changes.

P2 doesn't apply in the following cases:

- **The query doesn't ask for the `exists` field.** The client couldn't tell these paths from ones
  that match, so watchgoose leaves them out.
- **The expression has an `exists` term.** The client has already specified which files to include:
  ones that exist, or ones that don't.
- **Triggers.** A trigger's command receives the files that match, and nothing else.
- **A `query` that combines `since` with `glob`, `path`, or `suffix`.** As in Watchman, the
  response includes every file that changed, whether or not `glob`, `path`, or `suffix` selects it,
  along with all of the selected files. As a result, a client can't keep its list of selected files
  up to date from these responses.

### False positives (P3)

A file can change twice within one step of its timestamp granularity, leaving the second change
invisible in its metadata. Because of this, when watchgoose has to read part of a directory tree
again, it also reports the files there that were written less than about two seconds before
watchgoose last looked at them. For example, this happens after `debug-recrawl`. Watchman compares
only the metadata.

When `always-crawl` is set, this also happens for ordinary changes because each query reads the
whole directory tree. Queries can then report a newly written file several times within about two
seconds. A subscription or trigger receives the file again only after the next check. If that check
happens within two seconds of the write, it receives the file once more after the check that
follows. After an asserted state that drops changes, a subscription can also list a file that was
written during that state.

When a file is deleted or renamed, watchgoose also reports any files in the same directory whose
names differ from its old name only in case or Unicode normalization, because some volumes treat
those as the same name. For example, deleting `A` also reports `a`.

### Transient files (P3)

If a file is created and deleted between two queries, both watchgoose and Watchman report it with
`"exists": false`, because a client could have seen it in between. Watchman only does this for a
file it has never seen before. If Watchman already marked the path as deleted earlier, it doesn't
report the path again, whereas watchgoose reports every deletion.

For a file that watchgoose never saw, fields such as `size` and `mode` are `null` and the file's
type is unknown. Because the type is unknown, watchgoose still reports the file even with a term
such as `["type", "f"]`. On illumos, operating-system events don't include these file names, so
watchgoose doesn't report them there. See the [design](design.md#known-limits) for the other
exceptions.

### Directory reporting (P3)

Some clients, such as jj, treat the paths in a response as a list of files to inspect on disk. See
the [design](design.md#disk-reading-clients) for what those clients have to do so they never keep a
file that is gone or miss one that exists. The main rules are:

- When a directory is reported, list it and drop any names that aren't there anymore. When a path
  stops being a directory, forget everything below it.
- Don't filter directories out of the query, for example with `["type", "f"]`.

To support this, watchgoose reports more than Watchman does: after a directory is renamed, replaced,
or has its attributes changed, watchgoose reports everything below it, even if nothing underneath
looks different.

Watchgoose never reports the root itself or the directory named by `relative_root`, so a client that
inspects files on disk has to list the root, or the `relative_root` directory, after every
response.

To receive a subscription message whenever the root or `relative_root` directory changes, set
`watchgoose_directory_changes` to `true`. For example, watchgoose sends a message when a direct
child is created or removed. If no files match the query, `files` is an empty list. The client still
has to list the directory after every message, because nothing in the message says whether the
directory itself changed. Watchman ignores `watchgoose_directory_changes`, so to tell whether the
daemon supports it, a client can check for the capability of the same name.

**Queries, triggers, and subscriptions without `watchgoose_directory_changes` don't receive any
signal for these directory changes**, matching Watchman. As a result, if a file exists directly in
the root for only a moment and the operating system doesn't report which file changed, jj can keep
it after it is gone. That can happen on illumos, or when the root isn't watched, for example because
the limit on inotify watches has been reached.

### Content hash consistency (P3)

To keep `content.sha1hex` consistent with the other fields reported for a file, watchgoose compares
the open file with the reported state before and after reading its contents. If they differ,
watchgoose reruns the query. `symlink_target` works the same way.

If the file still differs after five more tries, for example with a log file that is constantly
being written to, watchgoose returns `{"error": "..."}` for the field. It returns the same error
object if the query's `sync_timeout` expires before watchgoose can rerun the query. A query with a
`sync_timeout` of `0` never reruns, because doing so would require waiting for a sync. However, a
content read that hangs can still take longer than `sync_timeout`, including during the initial
`subscribe`.

Checking the file before and after reading also detects changes that generated no operating-system
event, such as a write through another hard link.

Even with this check, the hash can still reflect a mix of old and new contents if another write
happens while watchgoose is reading the file and leaves the size and all timestamps unchanged. That
can happen when the file was written shortly before. The event for that write causes the next query
to compute a new hash.

Watchgoose reuses a cached hash only if no change to the file has been reported since the hash was
computed, whereas Watchman also reuses a cached hash when the size and modification time haven't
changed.

For a symlink, Watchman returns the hash of the symlink's target, while watchgoose returns `null`
because the symlink's target can change without the symlink itself changing.

### Unreadable directories (P5)

When a directory can't be read, watchgoose reports everything below it as deleted and includes a
`warning`, matching Watchman. Unlike Watchman, watchgoose clears the warning once the directory can
be read again. Files that still exist are then reported as new, and files deleted while the
directory was unreadable are reported as deleted a second time because the client could have seen
them in the meantime. Watchman reports those deleted files only once.

When a path's metadata can't be read, watchgoose reports the path as existing, includes a `warning`,
and sets its fields as follows:

- `type` is `?`.
- `content.sha1hex` and `symlink_target` are each an object with an `error` field.
- Size, timestamps, and other metadata fields are `null`.

Subscriptions receive these warnings too. If a path becomes unreadable or readable again and no
file has changed from the client's perspective, watchgoose still sends a message with an empty
`files` list. When a message arrives without a `warning`, everything can be read again. Watchman
only sends messages with an empty `files` list when `is_fresh_instance` is `true` or when the merge
base of a source control query has changed, not because a path became unreadable or readable again.

### Lost events (P5)

When too many events queue up, such as during a large build, the operating system drops events.
Watchgoose then has to _crawl_, reading the whole directory tree again, and queries that need
up-to-date results wait for that crawl to finish. Afterward, any query whose `since` value is from
before the loss receives a complete list with `is_fresh_instance` set to `true`, whether `since` is
a clock, a named cursor, or a time. Subscriptions and triggers receive a complete list as well.

Watchman crawls the directory tree and sends only the differences, which means a client that
inspects files on disk can miss that a file it saw is gone. See the
[design](design.md#clocks-and-queries) for details. `debug-recrawl` isn't a loss of events, so
clocks from before it still work.

A query with a `sync_timeout` of `0` doesn't wait for the crawl to finish, so its response can
include some newer changes while missing older ones. That response includes a `warning` showing the
clock from which changes may be missing. On macOS, events can arrive late, so a change from before
that clock can be missing too. The responses to `clock` and `flush-subscriptions` include the
`warning` as well, whereas Watchman never puts a `warning` in the response to `clock`.

If a root has subscriptions or triggers, watchgoose starts crawling as soon as it notices the loss
and waits until the crawl finishes before reporting changes to them. If events are lost again during
that crawl or soon after it, watchgoose pauses before crawling again. The first pause is 10 seconds,
or 30 seconds on illumos, and each pause after that doubles up to two minutes. Meanwhile,
subscriptions receive a message with the `warning`, even if `files` is empty, and the missing
changes arrive in a later message. The first message without the `warning` means nothing is missing
anymore. Triggers don't run during this time.

### Root read failures (P5)

Sometimes watchgoose temporarily can't read a root, for example because the daemon has too many open
files. While this lasts, queries that need up-to-date results fail, and other responses about the
root include a `warning`.

If the problem continues for a minute, watchgoose ends subscriptions to the root and sends their
clients a message with `canceled` set to `true` and the reason in `error`. If watchgoose can read
the root again before a minute is up, each subscription whose last message had the `warning`
receives another message, even if `files` is empty. The watch and its triggers remain, and triggers
run once watchgoose can read the changes.

### Merge-base queries (P6)

When `since` includes `scm`, the response lists the files that differ from a _merge base_, such as
the newest commit that the working copy shares with `main`. Watchgoose supports this for Git and jj,
and differs from Watchman in these ways:

- **Watchgoose lists files that Watchman leaves out.** Watchgoose includes untracked Git files and
  the old names of files renamed with `git mv`. New and deleted directories are listed too, so if
  you only want files, filter with `["type", "f"]`.
- **Watchgoose notices a new merge base even when `.git/index` hasn't changed.** Watchman caches the
  merge base until `.git/index` changes, so it misses branch moves from `git fetch` or
  `git branch -f`. Watchgoose doesn't miss those moves. A subscription only checks the merge base
  after something in the root has changed or when a client calls `flush-subscriptions`, which checks
  even if nothing has changed. If only a branch moves, such as after `git push`, `git branch -f`, or
  `git update-ref`, the subscription doesn't report the new merge base until then.

  While a state in the subscription's `drop` is asserted, watchgoose doesn't check the merge base,
  even on `flush-subscriptions`, so a message with held changes from before that state has the last
  known merge base.
- **More repositories work.** The root can be a directory inside the repository, and the repository
  can be a worktree or use SHA-256.
- **When the merge base is new, watchgoose still applies `glob`, `path`, and `suffix`.** The
  response includes both the files that differ from the merge base and all files selected by those
  options, while Watchman lists only the files that differ. When the merge base is the same as in
  `since`, both daemons include the selected files.
- **A subscription still receives changes if Git or jj fails.** If Git or jj times out or fails,
  for example because the branch was deleted, watchgoose sends the changes since the last message,
  the last known merge base in `clock`, and a `warning` saying what failed.

  On the first failure, and on each `flush-subscriptions` where Git or jj fails, the client
  receives that message even if `files` is empty. The exception is while a state in `drop` is
  asserted, because watchgoose doesn't check the merge base then. Watchgoose tries again after the
  next change in the root and on each `flush-subscriptions`. Once that succeeds, the client receives
  a message without the `warning`, even if `files` is empty. Watchman also tries again after the
  next change, but it only logs the error and sends the client no changes until then.

  The timeout for Git or jj is a minute for messages watchgoose sends on its own, and what is left
  of `sync_timeout` for `flush-subscriptions` and for the first response to `subscribe`. If Git or
  jj fails or times out during the first response to `subscribe`, `subscribe` itself fails.
- **A subscription waits for Git's lock file, even if `defer_vcs` is `false`.** When watchgoose
  processes a change and sees the lock file, it defers the update until the lock file is gone. This
  makes comparing files in the middle of a checkout unlikely, though a checkout can still start
  right afterward. The response to `subscribe` and the message for `flush-subscriptions` don't
  wait.
- **The lock-file wait only works at the top of an ordinary Git working copy.** Watchgoose looks for
  `.git/index.lock` in the root. In a Git worktree, or when the root is below the top of a
  repository, the lock file is outside the root. Also, jj releases Git's lock before it changes the
  files. In these cases, an update can arrive in the middle of a checkout, and the files that
  change afterward arrive in a later message. Triggers and `defer_vcs` in other subscriptions have
  the same limitation.
- **A merge base with conflicts is an error.** In jj, a commit can have conflicts, so there is no
  directory tree to compare the files with.

As in Watchman, `is_fresh_instance` depends only on the clock in `since`: it is `true` if there is
no clock, or if watchgoose doesn't know what has changed since then, such as after a restart. That
means `is_fresh_instance` can be `true` even when the response only lists the files that differ from
a new merge base, and an unchanged merge base can still come with a complete list or with an empty
`files` list. To handle a merge-base response, inspect its fields in this order:

<!-- --8<-- [start:merge-base-answers] -->

1. If `is_fresh_instance` is `true` and the client requested `empty_on_fresh_instance`, `files` is
   empty, whether the merge base changed or not. The client has to discard its state and find the
   files another way. To get the files that differ, it can send the query again without `mergebase`
   and without `empty_on_fresh_instance`.
2. Otherwise, if the client sent no `mergebase`, or if the `mergebase` in the response's `clock` is
   different, `files` contains everything that differs from the commit in the response. The client
   should start from that commit's tree and apply `files`, **even if `is_fresh_instance` is
   `true`**. A client that clears its list first loses every file that doesn't differ.
3. Otherwise, the merge base is unchanged. If `is_fresh_instance` is `true`, `files` is a complete
   list. If `is_fresh_instance` is `false`, `files` contains only the changes since the clock, so
   the client keeps what it knows from earlier responses. For example, if `x` differs from the merge
   base and `y` then changes, the next response only lists `y`.

<!-- --8<-- [end:merge-base-answers] -->

For a subscription, compare the response's `mergebase` with the one from the previous message. As
described above, the merge base in a message can be out of date, so a client that needs the current
merge base has to send a `query`, which fails if Git or jj fails.

The daemon runs `git`, and also runs `jj` in a jj repository, so they have to be in its `PATH`.

In `mergebase-with`, pass the name of a commit:

- In a Git repository, you can pass anything that `git rev-parse` recognizes as a commit.
- In a jj repository, you can pass any revset that stands for one commit, such as `main`, `@-`, or
  `trunk()`. If the repository also has a `.git` directory, watchgoose asks Git about names that jj
  doesn't know, such as `HEAD` or `origin/main`. The merge base is the one with jj's working-copy
  commit.

In a jj repository, fetch with `jj git fetch`. After a plain `git fetch`, jj doesn't know the new
positions of branches until you run a jj command.

Watchgoose never triggers a jj snapshot of the working copy.

### Root replacement

If the root or a directory above it is deleted or renamed, the watch ends once watchgoose finds that
the root is gone. As in Watchman, subscribers receive a message with `canceled` set to `true`, and
watchgoose also includes `reason`. Both daemons remove the root's triggers, so watching the path
again doesn't bring them back. If the root had any triggers, watchgoose logs a warning with their
names.

Linux and illumos don't report when a directory above the root is renamed. If the root has
subscriptions or triggers, watchgoose checks for this once a second. Otherwise, watchgoose notices
the rename at the next change below the root, or at the next query that finds something at the
root's path. Until then, `watch-list` still lists the root, and a query with a `sync_timeout` of 0
can return old results.

If another directory is at the root's path by the time watchgoose checks, watchgoose watches the new
directory and reports the differences. Watchman ends the watch in some of these cases, while in
others the next query times out.

If a directory above the root is replaced with a symlink, the root has a new path. Watchgoose ends
the watch and puts the new path in `reason`. A client that watches the old path again gets the new
path in the response.

### Timestamps as `since`

A client can pass a Unix timestamp as `since`. If watchgoose has already forgotten deleted files
from after that timestamp, or if the timestamp is from before watchgoose first read the whole
directory tree, watchgoose responds with a complete list and sets `is_fresh_instance` to `true`. The
second in which that first read happened counts as before. In both cases, Watchman silently omits
the deletions.

**A timestamp is less exact than a clock,** because the client could have received its list at any
moment within that second. As a result, a non-fresh response includes every change from that second
onward, whether it happened before or after the client's list:

- It can list files that the client already knows about.
- For a path that doesn't match the query, watchgoose can list the path with `exists` set to `false`
  even if the client never had it. For example, a file could be created in that second and then
  deleted.
- A file created in that second or later can have `new` set to `true`, even if the client already
  has it.

The response can also include changes from before that timestamp, mostly after hours without a
change, because the system clock could have been set back in the meantime (see "Clock setbacks" in
[the design](design.md#clock-setbacks)).

A `since` term in an expression works the same way when given a timestamp, such as
`["since", 1798550000]`. It matches every file that changed since then, and it can also match files
that changed earlier. With `not` around it, the opposite holds, so `["not", ["since", 1798550000]]`
can leave out files that last changed before that timestamp. If you need exact responses, use a
clock. The `mtime` and `ctime` fields compare the file's own timestamps, which are also exact.

### State transitions

Watchgoose waits until it is up to date before responding to `state-enter` or `state-leave`, and
notifies subscribers before sending the command response. As a result, any change a client makes
after receiving the response to `state-enter` belongs to the asserted state, and any change made
after `state-leave` does not. As in Watchman, if the calling client also has a subscription, it
receives the command response before its own subscription notification.

If another client is in the middle of leaving a state with the same name, watchgoose waits until
that state has ended before responding to `state-enter`.

For `state-enter` and `state-leave`, Watchman responds first and syncs afterward. If a client
changes something in the meantime, Watchman can count that change as happening before the state
transition, and a subscription that drops changes can lose it.

Both daemons sync for `state-enter` and `state-leave` even when `sync_timeout` is 0. In watchgoose,
finding the root counts toward `sync_timeout` too. If the sync fails or takes longer than
`sync_timeout`, `state-enter` fails and the state doesn't begin, while `state-leave` ends the state
anyway and includes a `warning` in its response. Watchman doesn't use `sync_timeout` here. If
Watchman's sync fails, it doesn't report the failure to the client, and after a `state-leave`,
subscribers are never notified that the state has ended.

One connection can be in states with the same name on several roots. In Watchman, the second
`state-enter` fails with an error.

### Dropped states

A subscription can drop changes during named states using `drop`, and defer changes during other
states using `defer`. When a state that drops changes begins, watchgoose first sends the changes
from before it, while Watchman can lose those. Both daemons skip changes made during the state.

If the changes from before the state can't be sent yet, for example because another state defers
them, watchgoose keeps them and sends them later. Suppose a subscription has `"defer": ["build"]`
and `"drop": ["checkout"]`:

1. `build` begins, and `a` changes.
2. `checkout` begins, `b` changes, and `checkout` ends.
3. `build` ends. Watchgoose reports `a`, but not `b`. Watchman reports neither.

If a file changes both before and during `checkout`, watchgoose reports it too. While `checkout` is
still asserted, `flush-subscriptions` also sends the changes from before `checkout` and lists the
subscription under `dropped`.

When a message contains only changes from before a dropped state, its `clock` is older than any
change that still has to be sent. As a result, a client can subscribe again from that clock without
losing a change, as long as it names the same states in `drop`. Resubscribing from that clock can
also deliver changes from during the state.

A file deleted during a dropped state can still be in the client's list. If something else later
appears at that path and doesn't match the query, watchgoose reports the path with `exists` set to
`false` if the client asked for that field. As a result, a subscription with `drop` can receive a
path with `exists` set to `false` even if it never had that path.

If the daemon has fallen behind with a client when a dropped state begins, for example because it
is busy with a long query, that client can still get changes from during the state. Watchgoose may
send extra changes here, but it won't miss any.

### Resuming subscriptions

A client can save the `clock` from each subscription message and later subscribe again with that
clock as `since`, for example after a crash. It then gets every change it hasn't been sent yet, and
possibly some changes a second time. This also holds for state messages, which is where watchgoose
differs from Watchman. Suppose a subscription has `"defer": ["build"]`:

1. `build` begins, `a` changes, and `build` ends.
2. The client receives the `state-leave` message, saves its `clock`, and crashes.
3. The client subscribes again with that clock as `since`. Watchgoose reports `a`.

In Watchman, the `clock` in that `state-leave` message is from the moment `build` ended, so the
client never receives `a`. In watchgoose, the `clock` in a `state-enter` or `state-leave` message
marks the point up to which the subscription has sent changes, which can be long before the state
began or ended. Watchman's documentation says that a client can use the two clocks to find what
changed during the state. In watchgoose, that works only when the subscription has the state in
`drop` and nothing from before the state is still waiting to be sent.

Other messages and their clocks:

- **The response to `subscribe`:** As in Watchman, it has the same clock as the first message with
  files, which arrives right after it. Wait until you have handled that first message before saving
  this clock, so you don't skip those initial files.
- **State messages with `scm`:** As in Watchman, their clock has no merge base. To continue
  relative to the merge base, use the clock from a message with `files`.
- **Messages with `canceled`:** These have no clock. Continue using the previous clock.

## Statistics

For a [human-readable summary](#watchgoose-specific-commands), run `watchgoose daemon-status` or
`watchgoose root-status`. For more detailed numbers, run `watchgoose watchman debug-status`. This
command doesn't start a sync, and it responds even while a sync or a file system hangs. Its response
follows Watchman's format, with watchgoose-only fields starting with `watchgoose_`:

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
            "watchgoose_queries": {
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
            "watchgoose_syncs": {
                "count": 7,
                "failed": 0,
                "full_rereads": {"the first read of the tree": 1},
                "last_took_ms": 0.16,
                "slowest_took_ms": 538.6,
                "ms_since_last": 23,
                "running_for_ms": null
            },
            "watchgoose_checks": {"last_took_ms": 537, "ms_since_last": 2590, "ms_until_next": null},
            "watchgoose_uncovered": {},
            "watchgoose_view": {
                "files": 99999,
                "directories": 13030,
                "deleted": 1
            }
        }
    ],
    "watchgoose_process": {"memory_bytes": 22704128, "peak_memory_bytes": 27602944},
    "version": "2026.12.14.00"
}
```

- **`queries`** lists the queries currently running. Each entry's `state` is `WaitingForSettle`,
  `WaitingForCookieSync` for a query waiting on a sync, or `Generating`. The `Generating` state
  also includes waiting for Git or jj and starting over because a file changed.
- **`watchgoose_queries`** counts the queries since the watch began and lists the last 20 finished
  queries, newest first. The example above omits two of the three entries. Queries for
  subscriptions and triggers aren't counted, except for a subscription's first query.
  - `files` is `null` if the query failed or its client disconnected.
  - `waited_for_sync_ms` excludes any `settle_period`.
  - `not_recorded` counts queries that weren't added to `recent`, which can happen when hundreds of
    queries start concurrently.
- **`watchgoose_syncs`** reports sync statistics, including background syncs.
  - `failed` counts failed syncs. The other numbers apply only to syncs that succeeded.
  - `full_rereads` breaks down how often watchgoose read the whole directory tree and why. Besides
    the first read, watchgoose reads the whole directory tree when a client requests a recrawl, when
    a setting requires it, when the root is replaced with another directory, when the root's
    permissions, owner, group, or ACL may have changed, or after events are lost or arrive too late.
    If the count for lost or late events keeps growing, queries are slower than they should be.
  - `running_for_ms` is `null` unless a sync is currently running.
- **`watchgoose_view`** counts how many files and directories watchgoose has in memory, including
  the root and excluding ignored paths. The `deleted` field is the number of deleted files and
  directories watchgoose remembers.
- **`watchgoose_process`** reports the memory usage of the whole daemon on Linux, and is empty on
  other operating systems.

`watchgoose_uncovered` and `watchgoose_checks` are explained [above](#uncovered-paths-p1-and-p3).

To get the same fields for a single root, run `watchgoose watchman debug-root-status /path/to/root`.

To see event counts as of the last sync, run `watchgoose watchman debug-watcher-info /path/to/root`.
Its `watcher` object contains:

- `total_event_count`: the event count as of the last sync.
- `watchgoose_watches`: the number of files and directories watchgoose has registered with the
  operating system.
- `watchgoose_lost_events`: how often watchgoose noticed that events were lost, or might have been.

If watchgoose can't get these numbers, for example because the watch is ending, the whole `watcher`
object and `view` are `null`. Individual numbers inside `watcher` are never `null`.

When `watcher` isn't `null`, the response also includes fields for [Windows](#the-change-journal):

- **`watchgoose_journal`** reports in `state` whether watchgoose is using the volume's change
  journal:
  - `reading`: watchgoose is using the journal.
  - `unusable`: watchgoose tried to use the journal and failed. The `error` field gives the reason,
    and `failed_step` is `ask` if querying Windows for the journal failed, or `read` if reading it
    failed.
  - `not_needed`: used on operating systems that have no change journal, and also while the root
    can't be opened.
- **`watchgoose_volume`** is `null` except on Windows, where it has:
  - `file_system`: `NTFS`, `ReFS`, `other`, or `unknown` with an error.
  - `listings_without_ids`: `true` if Windows lists directories without file IDs even though the
    file system has them. When that happens, queries are slower in directories with many files.
  - `journal_losses`: counts how often journal records were missing, broken down by cause:
    - `made_again`: the journal was deleted and recreated.
    - `dropped_records`: the journal dropped records that watchgoose hadn't read yet.
    - `behind`: the journal moved back to an earlier position.
    - `failed`: the journal stopped being usable.
    - `came_back`: the journal became usable again.

    After any of these events, one query has to look at every file and is slow.

These responses include root paths, but no file names and no queries, so you can share them. On
macOS and illumos, watchgoose doesn't know a client's process, so `peer` and `client-pid` are
`null`.

Watchgoose omits some fields that Watchman includes:

- A client's `state`, and its command line because that can name files.
- For a running query, its `query` and `request-id`, along with how long it took to find the
  files, render them, and wait for a lock.
- A root's `fstype`.
- Fields that wouldn't mean anything in watchgoose: cookie fields, `enable_parallel_crawl`, and
  everything in `recrawl_info` except `count`.

Other debug commands also return fewer fields than Watchman:

- **`debug-get-subscriptions`** returns only `subscribers`, with the `info` of each.
- **`debug-contenthash`** omits `cacheShare`, `cacheErase`, and `clearCount`. Its `cacheLoad` is
  the same number as `cacheStore`, whereas in Watchman `cacheLoad` counts every lookup.

## Other differences

- **No cookie files in the root.** Watchgoose doesn't write to the root. To tell when it is up to
  date, Watchman creates a file inside the root whose name starts with `.watchman-cookie-` and waits
  for the event for it. Watchman calls this a _cookie file_. Watchgoose uses cookie files only on
  macOS, and places them in a private temporary directory instead. As a result, `cookie_files` is
  always an empty list, and a file whose name starts with `.watchman-cookie-` is reported like any
  other.
- **`watch-project` in an ignored directory.** Watchgoose skips any existing watch or project that
  ignores the requested directory, and watches the directory itself if none qualifies. For example,
  suppose `/p` is watched and its `.watchmanconfig` has `"ignore_dirs": ["node_modules"]`. For
  `/p/node_modules/lib`, Watchman still picks the watch of `/p`, even though that watch reports
  nothing in `node_modules` and queries find no files.
- **`watch-project` with nested watches.** When several watches contain the requested directory,
  watchgoose always picks the outermost one, whereas Watchman can pick any of them.
- **File systems that don't report every change.** By default, watchgoose refuses to watch a root or
  a directory below it on a file system that doesn't report every change, because every query would
  have to read all of it. Watchman refuses only the file system types listed in `illegal_fstypes`.
  To allow such watches, set `full-crawls` in `config.toml` (see ["File systems that need full
  crawls"](#file-systems-that-need-full-crawls)).
- **Other file systems mounted below the root.** When another file system is mounted in a directory
  below the root, watchgoose reports the files on it too, as long as that file system reports every
  change or `full-crawls` allows it. Outside Windows, Watchman reports only the mount point
  directory itself by default. Watchgoose ignores `allow_crawling_other_mounts` because it crosses
  mounts by default. To leave out a mounted directory, add it to `ignore_dirs`.
- **Non-UTF-8 file names.** Only BSER clients receive non-UTF-8 file names, as their exact
  bytes. Because JSON strings must be Unicode, a JSON response omits these files and reports in
  `warning` how many were left out. This also applies to subscriptions, deleted files, and queries
  that don't ask for the `name` field. If only non-UTF-8 files change, a subscription still
  receives a message with an empty `files` list and the `warning`. In Watchman 4.9.0, a JSON query
  whose result included a non-UTF-8 file name produced no response.
  - A symlink whose target isn't UTF-8 is still listed, with `symlink_target` set to `null` in
    JSON, and `warning` includes the count of these too.
  - Similarly, `watch-list` and `watch-del-all` omit non-UTF-8 roots. Any other field containing a
    non-UTF-8 string, such as the `metadata` of an asserted state, is omitted as a whole and named
    in `warning`.
  - When a trigger receives JSON on stdin, non-UTF-8 files are omitted and `WATCHGOOSE_WARNING`
    reports the omission. With `append_files` or `NAME_PER_LINE`, the trigger receives all names as
    they are. A trigger still runs when only non-UTF-8 files change, so its JSON input can be an
    empty list.
  - Watchgoose treats the omitted files as already reported to the client. If the client later
    switches to BSER, it must query without `since` to receive them.
  - Error and warning messages can include file paths, where non-UTF-8 bytes are shown as `�`.
  - Neither JSON requests nor config files can contain non-UTF-8 bytes.
- **Layout of the tool's output.** `watchgoose watchman` prints each JSON message on one line unless
  stdout is a terminal or you pass `--pretty`, whereas Watchman always indents JSON unless you pass
  `--no-pretty`. For `debug-status`, watchgoose prints JSON, while Watchman prints a text report in
  a terminal or when you pass `--pretty`.
- **Encoding between the tool and the daemon.** When `watchgoose watchman` prints JSON, it also
  talks to the daemon in JSON unless you override it with `--server-encoding`, so that the daemon
  can omit individual non-UTF-8 files as described above. Watchman's command-line tool uses BSER
  instead. If an argument isn't UTF-8, `watchgoose watchman` fails with an error suggesting
  `--server-encoding=bser`.
- **Watchman's command line without a daemon.** Unlike Watchman, running `watchman` or
  `watchgoose watchman` never starts the daemon. If no daemon is running, every command prints one
  response on stdout in the requested encoding and exits with 1. That response contains `version`
  and `error`, and omits `sockname`. This includes `version`, `shutdown-server`,
  `list-capabilities`, and running with no command at all, while `--version` and `--help` still
  work. To start the daemon in the foreground, pass `--foreground`. Combining `--foreground` with a
  command or `-j` is an error.
- **Unusual JSON.** Both daemons close the connection after an invalid JSON request, but watchgoose
  sends a response with an `error` first. A few edge cases also differ:
  - Lists and objects can be nested up to 127 levels deep in JSON and config files, and up to 128
    levels deep in BSER. Watchman 4.9.0 accepted 2,100 levels.
  - Both daemons refuse integers from 2^63 to 2^64 - 1. Watchman also refuses all other integers
    that don't fit in 64 bits, whereas watchgoose converts them to floating-point numbers, which can
    round them. Any option that expects an integer still fails with an error, so only values that
    watchgoose passes through, such as an asserted state's `metadata`, end up rounded.
  - `-0` is a floating-point number.
- **Duplicate keys in objects.** Watchgoose refuses any request in which an object contains the same
  key twice, at any nesting depth and even if both values are identical. The error names the key,
  the request has no other effect, and later requests on the same connection work as usual. The
  `watchgoose watchman -j` command rejects duplicate keys before connecting to the daemon, and the
  same applies to `watchman -j` when watchgoose is installed as `watchman`. Watchman accepts
  requests with duplicate keys, but uses the last value in JSON and the first value in BSER, so the
  same request can mean two different things. In a `.watchmanconfig` file, the last value counts.
- **BSER templates in requests.** Watchgoose refuses BSER templates in requests because a few bytes
  can expand into any number of objects. Clients don't send them. Watchgoose still uses BSER
  templates in its responses, matching Watchman.
- **Backslashes.** Watchman converts backslashes in names into forward slashes, whereas watchgoose
  does that only for `relative_root`. In a `name` term, a backslash can mean either a backslash or a
  slash.
- **Duplicates.** Each path appears in a response at most once, whether or not `dedup_results` is
  set.
- **`"since": null` in a query.** Watchgoose treats `"since": null` as if `since` were omitted, so
  the client receives a complete list. Watchman returns an error.
- **A `relative_root` that has never existed.** For a `relative_root` that has never existed, a
  query using `suffix`, or using `glob` with a clock in `since`, returns an empty list in
  watchgoose. In Watchman it fails, though Watchman 4.9.0 only fails with `glob`. A query using
  `glob` with no `since` fails in both daemons.
- **Suffixes with a dot.** `["suffix", ["tar.gz", "zip", "xz"]]` matches `archive.tar.gz` in
  watchgoose. In Watchman, a list of three or more suffixes is compared only against what follows
  the last dot, so it doesn't match, although a list of one or two suffixes does.
- **Odd globs.** Globs and dotfiles work the same way as in Watchman except for a few patterns:
  - Consecutive slashes after `**` count as one, so `**//a` matches `a`, whereas in Watchman it
    doesn't.
  - `**/\.env` matches `src/.env`, and so does `src/\.env` in a `match` term. In Watchman, an
    escaped dot doesn't match the dot of a hidden file in either pattern.
  - `[A]` matches `a` when the query ignores case, whereas in Watchman it matches neither letter.
  - `\A` matches `a` when the query ignores case, whereas in Watchman an escaped capital letter
    matches nothing when ignoring case.
  - `[b-a]` and `**\/a` match nothing, whereas in Watchman they can match `b` and `x/a`.
  - Both `*\/a` and `*/a` match `.x/a`, whereas in Watchman only `*/a` matches the hidden
    directory.
- **Access times.** Watchgoose reads `atime` and its variants when the query runs, and returns
  `null` for files that are gone.
- **Slow `pcre` patterns.** A pattern such as `(a+)+$` can take a very long time for some names.
  Watchgoose gives up after 100,000 steps or 8 MiB of memory per name and fails the query with an
  error containing the pattern and the name. A pattern can specify lower limits, but not higher
  ones. Watchman's limit is much higher, and names that reach it count as not matching.
- **Canceled subscriptions.** If a subscription's query fails, for example because of a
  slow `pcre` pattern, watchgoose ends the subscription and sends the client a message with
  `canceled` set to `true` and the reason in `error`. Watchman only logs the error.
- **Failed subscriptions.** If a client subscribes again with the name of an existing subscription
  and the new one can't start, watchgoose keeps the old subscription, whereas Watchman removes the
  old one first. If one subscription's query fails during `flush-subscriptions`, that subscription
  ends as described above and the remaining subscriptions are still flushed.
- **Size limits.** A request can be at most 32 MiB long and contain at most a million values,
  counting values inside lists and objects. If a client doesn't read its messages, watchgoose
  disconnects it once more than 64 MiB of messages are waiting so that it can't use up the daemon's
  memory. A single message counts as at most 32 MiB toward that limit, because an asserted state's
  `metadata` can take more than 64 MiB in memory and a client that reads its messages must still
  receive it.
- **Unknown fields in triggers.** If a new trigger definition is an object containing an
  unrecognized field, the `trigger` command fails and leaves any existing trigger with that name
  unchanged. Watchman ignores unknown fields, so a misspelled `expression` makes the trigger's
  command run for all files. This also applies to fields of `query` that do nothing in a trigger,
  such as `glob`, `suffix`, `case_sensitive`, and `since`. Saved triggers with unknown fields keep
  working.
- **Nested triggers.** A trigger definition can nest at most 100 lists and objects inside one
  another, so that the daemon and its clients can always read it back. A deeper definition causes
  the `trigger` command to fail with an error.
- **Disconnected clients.** If a client closes its connection while its query is running or
  waiting for changes to settle, the query stops soon after and its response is discarded. This
  includes queries that are hashing a large file. Other commands, such as `watch-del`, keep
  running. However, if a command is still looking up its root one second later, watchgoose drops it
  because that lookup can take forever on a hanging file system. A client that only stops sending,
  such as `nc -N`, still receives its responses.
- **Long patterns.** A pattern in `glob`, `match`, or `imatch` can be at most 65,536 bytes long. A
  request with a longer pattern fails with an error.
- **Long names.** Names of named cursors, asserted states, and triggers can be at most 4,096 bytes
  long. Commands with longer names fail with an error, whereas Watchman has no limit of its own.
- **Stopping trigger commands.** When watchgoose stops a trigger's command, it also stops any
  processes that the command started unless they moved to another process group, whereas Watchman
  stops only the command itself. Watchgoose stops the command when the trigger is deleted or
  replaced, when the trigger runs again, when the watch ends, and when the daemon exits. If the
  command has already finished by then, any processes it left behind keep running. The processes
  receive `SIGTERM` first, and then `SIGKILL` as soon as the command itself exits or after five
  seconds. On Windows, all of them are ended immediately (see ["Triggers on
  Windows"](#triggers-on-windows)).
- **Stopping the daemon.** When the daemon receives `SIGTERM`, `SIGINT`, or `SIGHUP`, it finishes
  responding to the clients it is serving, saves its state file, and stops trigger commands. If
  something hangs, for example on a dead network file system, it exits after at most 30 seconds
  anyway. If it receives the same signal a second time, it exits immediately and trigger commands
  can keep running. This also works if the program that started the daemon blocked these signals.
- **Files of a stopped trigger command.** If more files change while a trigger's command is
  running, watchgoose stops it and runs it again, matching Watchman. In Watchman, the new run
  receives only the newer files, so nothing handles the files from the stopped run. In watchgoose,
  the new run receives those earlier files too and `WATCHMAN_SINCE` stays the same as before, so a
  command stopped after handling a file receives that file again. In both daemons, a command that
  exits on its own never receives its files again, even if it fails.
- **Trigger commands writing into the root.** A command that writes files can set off its own
  trigger. After watchgoose stops a command, it won't stop the next run during its first ten seconds
  so that the command has time to finish. If more files change during those ten seconds, watchgoose
  runs the command again when it exits, or stops it after the ten seconds. As a result, a server
  restarted on each change can restart a little later than in Watchman. In both daemons, a command
  that takes longer than ten seconds and writes files matching its own trigger is still stopped
  repeatedly, so use patterns that exclude what it writes.
- **Unstoppable trigger commands.** Watchgoose may not be able to stop a trigger's command, for
  example if it runs as another user through `sudo` or moved to another process group. If the
  command is still running after ten seconds:
  - `trigger-del` deletes the trigger, then returns an error containing the process ID. A new
    trigger with the same name waits until the old command exits.
  - Replacing the trigger makes `trigger` fail with a similar error, and the new command runs once
    the old one exits.
  - When the trigger needs to run again, watchgoose logs that it can't stop the command and runs the
    trigger once the old command exits.
  - An exiting daemon leaves the command running.
- **Missed deletions in triggers.** A source control command can hold up a trigger long enough
  for watchgoose to forget some deletions from that period. The next run then receives every
  matching file and leaves `WATCHMAN_SINCE` unset, as in the first run, so a command that keeps
  per-file state knows to start over. Watchman also passes every matching file, but still sets
  `WATCHMAN_SINCE`, so the command can't tell.

  In both daemons, a trigger's command never runs without matching files. If no matching file is
  left, the command doesn't run until a matching file appears again, at which point it receives
  every matching file. If no file ever matches again, the command never runs and never observes the
  reset. The same happens if the trigger's expression has a `since` term with a clock that is too
  old by then.
- **The first run of a trigger.** Watchgoose waits until it is up to date before running a trigger
  for the first time, trying again every second if that fails. Watchman runs the command with what
  it already knows.
- **Triggers after a restart.** When the daemon restarts, each saved trigger runs for every
  matching file, including files it handled before the restart, and leaves `WATCHMAN_SINCE` unset
  as in the first run. Watchman does the same, so a command must cope with receiving a file twice
  even if the file hasn't changed. If no file matches after the restart, the command doesn't run
  until one does. In watchgoose, that later run also omits `WATCHMAN_SINCE` because files the
  command handled may have been deleted while the daemon wasn't running, whereas Watchman sets it so
  the command can't tell that files are missing.

  A trigger that replaces another trigger with the same name behaves the same way. For a new
  trigger, or one that was deleted and defined again, if no file matches at first, watchgoose sets
  `WATCHMAN_SINCE` on its first run with matching files unless the trigger loses its position
  before then.
- **Triggers while the daemon isn't running.** Triggers run only while the daemon is running. After
  a crash or system restart, nothing starts the daemon unless you run `watchgoose start` or a
  service manager runs it. If your triggers need to run automatically, install the service with
  [`watchgoose install`](#running-the-daemon-as-a-service), or run `watchgoose start --foreground`
  under your own service manager. If the daemon is killed, a command it had started can keep
  running, and can still be running when the next daemon starts the command again. A saved trigger
  records only what to run, not whether a run has succeeded.
- **Trigger commands failing to start.** If the system is briefly short on a resource such as
  memory, processes, or open files, or if the program is being replaced, watchgoose tries again
  after one second. The same applies if a full disk or exhausted quota prevents watchgoose from
  writing the command's input to a temporary file. After each failure, the wait doubles up to one
  minute and the log records the wait time, though a change in the root can end the wait earlier.
  After other errors, such as a program that doesn't exist, watchgoose tries again at the next
  change. In both cases, the command also receives the files from the runs that couldn't start,
  which Watchman never passes to it.
- **Pipes as the output of a trigger.** If a trigger's `stdout` or `stderr` is a named pipe that
  nothing is reading, watchgoose tries to open the pipe twice a second and starts the command once a
  reader opens it. Until then, the trigger can't run again, and Watchman waits at the same point.
  While watchgoose is waiting, the trigger can still be deleted or replaced and the daemon can exit,
  in which case the command never starts. Otherwise, when the command starts, it also receives the
  files that changed while it waited.
- **Triggers with incomplete results.** In both daemons, when a directory can't be read, a
  trigger's command receives the files in it as deleted. Watchgoose also sets `WATCHGOOSE_WARNING`
  to the text that clients receive in `warning`, leaving it unset when there is no warning. Watchman
  has no equivalent. Because the warning can also be about something harmless, such as an earlier
  `debug-recrawl`, a command that deletes something for each deleted file should check that the file
  is really gone when `WATCHGOOSE_WARNING` is set.
- **`PWD` in triggers.** Watchgoose sets `PWD` to the directory in which the trigger's command runs,
  because some programs trust `PWD`. Watchman keeps the value from the daemon's own environment.
- **Damaged state files.** If the daemon can't read all of its saved watches, it copies the state
  file to `state.bad`, logs that it did so, and continues with the watches it could read. The copy
  stays there until another damaged state file replaces it.
- **State files of a newer version.** If a newer version of watchgoose saved watches in a format
  this one doesn't recognize, the daemon doesn't start and leaves the file untouched. Reinstall the
  newer version, or move the file away to start without its watches and triggers.
- **Format of the state file.** Watchgoose saves its watches as BSER because JSON has no way to
  represent non-UTF-8
  paths, whereas Watchman uses JSON.
- **Watches being restored.** After a restart, the daemon restores all saved watches
  concurrently while already responding to commands. `watch-list` and `debug-status` show these
  roots immediately, and a command for one of them waits only for that root. As a result, if a root
  is on a dead network file system, the other roots still work and the stuck one stays in the state
  file. A command's `sync_timeout` includes this wait too, including for `state-enter`. To delete a
  watch that is still being restored without waiting, pass the path from `watch-list` to
  `watch-del`. If a watch can't be restored, it disappears from `watch-list`.
- **Hanging file systems.** When a root's file system hangs, only commands for that root wait,
  with these exceptions:
  - Because `watch-project` picks a watch or project at the top, `watch-project /p/sub` waits if
    `/p` hangs and is watched or has a project file.
  - If the state file's directory hangs when the daemon starts, the daemon doesn't respond to any
    commands.
  - After 128 requests are stuck on a hanging file system, new watches wait, and so do commands
    whose paths the daemon has to look up. On Linux, that means paths with a symlink or paths that
    the kernel hasn't cached; on other operating systems, it means every path.

  Subscriptions and triggers for other roots keep running, and `SIGTERM` still stops the daemon in
  all of these cases.
- **Unrestorable watches.** If a saved watch can't be restored, for example because of an invalid
  `.watchmanconfig` or because `full-crawls` refuses its file system (see
  ["File systems that need full crawls"](#file-systems-that-need-full-crawls)), it stays in the
  state file with its triggers so the next daemon will try again. Meanwhile, its triggers don't
  run, `watchgoose root-status` and `watchgoose daemon-status` report why it wasn't restored, with
  state `ended` in `daemon-status`, and `watch-del` and `watch-del-all` still delete it. For a watch
  refused by `full-crawls`, `watchgoose doctor` reports the reason too. A watch that had worked
  before being refused stays in the state file too, whereas a new watch refused before it works
  isn't saved. A refused watch works again after a restart with another `full-crawls` setting, or
  when the directory is watched again.

  If trying again is pointless because the directory is gone or was replaced by a file, the daemon
  forgets the watch. It also forgets the watch if part of the path was replaced with a symlink that
  leads to another directory, logging that directory. Whenever a saved watch can't be restored or
  is forgotten, the log includes the names of its triggers so that you can set them up again.
- **Unsaved watches.** If the daemon can't write its state file, for example because the disk is
  full, or can't tell whether another daemon is using the file, commands that add or remove watches
  and triggers still work, but their responses include a `warning`. Responses to `daemon-status`
  and `shutdown-server` include the `warning` too. Watchman only logs the error. The daemon also
  starts on a full disk, retrying every minute and again when it exits. If that last attempt fails,
  watchgoose can only log the error, and even that fails if the log is on the same full disk.

  If the state file couldn't be read when the daemon started, the daemon leaves it alone, saves
  nothing until restarted, and includes a `warning` in responses. If another process deletes
  `state.lock`, a second daemon can use the state file. Once the first daemon has the lock again,
  it continues saving only if the state file is still as it left it or is gone. Otherwise, it
  leaves the file alone until restarted, with a `warning`.
- **Named cursors.** The daemon remembers up to 1,024 named cursors per root and drops the one with
  the oldest response once that limit is exceeded. The next query using a forgotten cursor receives
  a complete list with `is_fresh_instance` set to `true`. Watchman has no such limit, though it
  forgets old cursors when it forgets deleted files. If two queries with the same cursor run
  concurrently, both can receive the same changes.
- **Large deletions.** The daemon remembers 10,000 deleted files, or as many as there are files in
  the root, whichever is more, including temporary files created and deleted between two queries.
  If more files are deleted, a client with an older clock receives a complete list with
  `is_fresh_instance` set to `true`.
- **No log rotation.** The log file grows until you delete or empty it. After deleting it, restart
  the daemon.
- **Logging to a pipe.** When you pass `--logfile=-` with `--foreground`, the daemon keeps running
  even if nothing reads its stderr. Once 16 MiB of log lines are waiting, it drops log lines and
  records that in the log later. Clients can still receive log lines with `log-level`.
- **Running two daemons.** In both Watchman and watchgoose, a daemon started with another
  `--sockname` still uses the same state file and log by default. Both programs refuse to start a
  second daemon then: Watchman because of its pidfile, and watchgoose because it locks the state
  file. To run a second daemon, pass `--statefile` or `--no-save-state`. With watchgoose's own
  command line, [a socket is enough](#the-watchgoose-command-line).
- **Locks.** Watchgoose locks a file next to its socket, whereas Watchman locks its pidfile, so two
  Watchman daemons with different pidfiles can take each other's socket. Except on Windows, if the
  socket or the locked file is deleted or replaced, watchgoose exits with 1 within a minute so a
  service manager can restart it. Watchman does the same for its socket by connecting to it, but
  doesn't notice when a locked file is gone.
- **Options that name the same file.** The daemon refuses to start if two of its files have the
  same path, such as `--pidfile` and `--statefile`, so that one can't overwrite the other. The copy
  of a damaged state file, formed by adding `.bad` to the state file's name, counts as one of these
  files.
- **Clean shutdown.** Watchgoose removes its socket when exiting unless another daemon may have
  replaced it. Watchgoose responds to `shutdown-server` after removing the socket, so the next
  command never reaches the old daemon. Clients get three seconds to receive the responses to their
  current requests before being disconnected. After that, the daemon waits up to ten seconds for
  trigger commands to end. Saving the state file one last time and waiting for the library to end
  its watches share a five-second limit, and if they take longer, the daemon logs a message and
  exits anyway.
- **Arguments to `shutdown-server`.** Watchgoose rejects any arguments to `shutdown-server` and
  leaves the daemon running, whereas Watchman ignores them.
- **Commands while the daemon exits.** Whenever the daemon is exiting, any command that can't find
  out what is watched fails with the error `the daemon is exiting` and never reports that nothing
  is watched.
- **Timeouts.** `sync_timeout` applies to everything a query waits for before searching: the sync,
  other clients' syncs, and syncing again when a file changes before it is hashed. With `scm`, it
  also includes finding the merge base and comparing files with it, which has to hash every file
  the first time. If the timeout expires after the comparison has started, the comparison continues
  so a later query is faster. Searching and reading files can take longer than `sync_timeout`,
  including when reading file contents hangs, and the same holds for the initial `subscribe`.
  `settle_timeout` is a separate limit, and `sync_timeout` starts after `settle_timeout` finishes.
- **Unresponsive file systems.** Queries and the initial `subscribe` fail when `sync_timeout`
  expires. After `subscribe` succeeds, a subscription has no such limit, so if a file system hangs
  without returning an error, the subscription stops sending messages with no warning.
  Subscriptions with `scm` are the exception: they have one minute to find a new merge base and
  compare the files with it. If that time expires, the message has the last known merge base and a
  `warning`, as if Git had failed.
- **Single time limit for `flush-subscriptions`.** For `flush-subscriptions`, watchgoose starts the
  `sync_timeout` timer when the command arrives. That timeout includes finding the root, running
  the sync, and checking all merge bases, whereas in Watchman `sync_timeout` applies only to the
  sync.

  If the sync fails, the command fails and no change is lost. If the timeout expires after the
  sync, the remaining `scm` subscriptions receive their changes with the last known merge base and
  a `warning`, and appear in `synced`. They receive that message even when there are no `files`, so
  a client can use the command to find out whether Git works again.

  Passing a `sync_timeout` of 0 skips the sync and gives the merge-base checks a minute. If the
  first crawl, which reads the whole directory tree, hasn't run yet, it still happens. If the watch
  ends before the command finishes, there are no files left to report. Each subscription receives
  one message with `canceled` and the reason, and appears in none of the lists.
- **Costs that depend on more than the change.**
  - Each query that syncs looks at all [uncovered](#uncovered-paths-p1-and-p3) files, such as files
    with several hard links, like those created by pnpm.
  - A new, deleted, or renamed entry makes watchgoose list its whole directory.
  - Running `touch` on a directory makes watchgoose read everything below it and report all of it as
    changed, because the operating system reports `touch` and `chmod` identically and `chmod` can
    change what watchgoose may read.
  - On Linux, each mount or unmount makes every root read the mount table.
- **Shared threads.** All roots share 512 threads for syncs, searches, and other blocking work. The
  daemon starts four of them before it is ready and keeps every thread it has started since then.
  As a result, it keeps working even if the operating system allows no new threads, such as in a
  container at its `pids.max`, though the work then has to take turns. If all threads hang in
  system calls, for example on a dead network file system, other work waits until one returns. A
  query then fails after 10 seconds, or earlier if its `sync_timeout` expires. Only `watch` and
  other commands that have to look up a path wait without a limit.
- **Requests from one client run in order.** A client that needs two responses concurrently must
  open two connections.
- **`.jj` isn't opened at all.** By default, `ignore_vcs` includes `.git`, `.hg`, `.svn`, and
  `.jj`. As in Watchman, clients see the names directly inside `.git`, `.hg`, and `.svn`, and
  watchgoose doesn't open any directories inside them. For `.jj`, clients see only the `.jj`
  directory itself.
- **Responses during a crawl.** While watchgoose crawls a whole directory tree again, a query with a
  `sync_timeout` of 0 gets a response from what watchgoose knew before. Other queries wait for the
  crawl and fail if their `sync_timeout` expires first. Before a directory tree has been crawled
  for the first time, a query with a `sync_timeout` of 0 also waits for that first crawl, for up to
  a minute.

## Shared Watchman behaviors

- **Unsubscribing on the wrong root.** As in Watchman, the daemon matches `unsubscribe` by
  subscription name alone and ignores the root. If a client has a subscription named `build` on
  root B, `["unsubscribe", "A", "build"]` ends it.
- **A named cursor can advance even if the client never gets the response.** The daemon moves the
  cursor when it sends the response, before the client has read it. If the connection breaks in
  between, the next query using that cursor doesn't list those changes. To make sure no changes are
  missed, pass the clock from the last response the client has read. (Watchman moves the cursor even
  earlier, before running the query.)
- **`glob`, `path`, and `suffix` do nothing in subscriptions.** Those fields apply only to the
  `query` command. A subscription receives every change that matches its `expression`, so put
  patterns in `expression` instead, for example `["match", "src/**/*.c", "wholename"]`. (In a
  trigger, these fields are an [error](#other-differences).)
- **A trigger can miss deletions around a restart.** The daemon doesn't save which files a trigger's
  command has already handled. After a restart, the command receives only the files that currently
  exist, and misses any earlier deletions that hadn't been reported to it yet. As a result, a
  command that keeps state for each file has to compare everything when `WATCHMAN_SINCE` isn't set.
- **A trigger's output file is truncated before its command starts.** With `"stdout": ">result"`,
  the old contents of `result` are gone even if the command fails or can't be started at all. If you
  always need a complete file, have the command write to another file and rename it at the end.
- **Triggers have no `case_sensitive` option.** Whether a trigger's expression is case-sensitive
  depends only on the root's volume.
- **A file name can look like an option.** With `append_files`, a trigger's command receives the
  file names as arguments, and a program can interpret a file named `-rf` as an option. To avoid
  this, put `--` at the end of `command` if the program supports it.
- **Triggers inherit the daemon's limit on open files.** The daemon raises this limit when it
  starts. Some programs try to close every possible open file descriptor on startup, so they start
  more slowly.
- **The state directory can be a symlink.** If it is, the daemon changes the permissions of the
  symlink's target directory. This only matters if other users can write to the directory containing
  the symlink.

## Unsupported features

<!-- --8<-- [start:unsupported] -->

- **Saved states.** Queries with `saved-state` fail. In Watchman, `saved-state` is used for queries
  relative to a source control commit.
- **Mercurial and Sapling.** Queries that use `scm` in `since` require Git or jj.
- **Triggers with `since` (including `scm`).** Watchman accepts `since` in a trigger definition but
  ignores it. Instead, watchgoose refuses any new trigger definition that includes `since`, so the
  mistake is visible.
- **EdenFS.** Watchgoose accepts `scope_fresh_instance_threshold` and ignores it, because that
  option only applies to EdenFS.
- **`bench` in queries.** This has no effect. In Watchman, it repeats a query to measure how fast
  Watchman is.
- **`fail_if_no_saved_state` in queries.** This only matters for queries with a saved state, and
  watchgoose refuses those with an error.
- **`lock_timeout` and `always_include_directories` in queries.** Watchgoose refuses values that
  Watchman refuses, and ignores other values. Neither option has any effect in Watchman's current
  source either. To limit how long a query waits, use `sync_timeout`.
- **`--named-pipe-path`.** On Windows, `watchman --named-pipe-path` names the daemon's pipe, like
  `--sockname` and `--unix-listener-path`. If `--sockname` is also given, `--named-pipe-path` takes
  precedence. Other operating systems have no named pipes, so the option has no effect there.
  `watchman` still accepts it, because Watchman's Python client passes it on every system.
  `watchgoose` itself doesn't have this option.
- **`--no-spawn`, `--no-local`, `--no-site-spawner`, `-S`, and `WATCHMAN_NO_SPAWN`.** Watchgoose
  accepts these and ignores them, because clients never start the daemon.
- **`--inetd`.** Watchgoose doesn't support `--inetd`.
- **Debug commands.** Watchgoose doesn't support `debug-fsevents-inject-drop`,
  `debug-kqueue-and-fsevents-recrawl`, `debug-poison`, `debug-prof-dump`,
  `debug-set-parallel-crawl`, `debug-symlink-target-cache`, or `debug-watcher-info-clear`.

<!-- --8<-- [end:unsupported] -->

Clients that call `list-capabilities` find out about most of these unsupported features
automatically, because watchgoose reports only the capabilities it supports.

## Running Watchman's tests

To run Watchman's own Python and Node.js integration tests against watchgoose, pass a checkout of
Watchman to `scripts/watchman-compat.sh`:

```
scripts/watchman-compat.sh ~/src/watchman
scripts/watchman-compat.sh ~/src/watchman test_subscribe
```

For the list of expected test failures and the reason for each one, see
`scripts/watchman-compat/expected-failures.toml`.
