<!-- SPDX-License-Identifier: MPL-2.0 -->

# Commands and subscriptions

Use Watchman's protocol to watch directories, subscribe to changes, and run triggers with watchy.

## Send a command

`watchy watchman -j` reads one command from stdin until its end, prints one answer, and exits. Pass
`-p` to keep printing messages.

```console
$ echo '["watch-project", "/home/alex/project/src"]' | watchy watchman -j
{"relative_path":"src","version":"2026.12.14.00","watch":"/home/alex/project","watcher":"inotify"}
```

A client connects to the socket (`watchy --json start` or `watchy watchman get-sockname` prints its
path, which is a named pipe on Windows), keeps the connection open, and sends each command as one
JSON array per line. An answer or a message is always one line. BSER v1 and v2, Watchman's binary
format, also work. An error returns an answer with `error`, and the command-line tool still exits
with `0`, so scripts must check for `error`.

JSON can't hold non-UTF-8 file names, so watchy leaves them out and counts them in a `warning`. Use
BSER from the start if you need every name, because switching later won't bring omitted files back
unless you query without `since`.

## Find a project

In the answer above, use `watch` as the root in all later commands and pass `relative_path` as
`relative_root` in queries. `watch-project` searches upward for `.watchmanconfig`, `.hg`, `.git`,
`.jj`, and `.svn`, checking one name across all parent directories before trying the next, so a
distant `.watchmanconfig` wins over a close `.git`. It prefers an existing watch, and the outermost
of several, and it can start a watch only if no `.nowatchman` file is in the project directory.

`watch` watches the exact directory you pass, while `watchy watch` reuses an existing watch above it
instead of starting a second one. If both `/work` and `/work/app` are watched, `watch-project` for
`/work/app` works with `/work` while `watchy path-status` shows `/work/app`, so keep the `watch` you
received.

## Command reference

Commands marked **Owner** require the user who started the daemon. Commands marked **Local** can run
without a daemon with `--no-spawn`, and fail instead if you also pass `--no-local`. For watchy's own
`daemon-status`, `root-status`, `path-status`, and `watchy-hello` commands, see [watchy's daemon
protocol](../protocol.md).

| Group | Command | Purpose | Access |
| --- | --- | --- | --- |
| Watches | `["watch", DIR]` | Watch `DIR` itself | |
| Watches | `["watch-project", DIR]` | Find and watch the project root for `DIR` | |
| Watches | `["watch-list"]` | List watched roots | |
| Watches | `["watch-del", DIR]` | Stop watching `DIR` and delete its triggers | Owner |
| Watches | `["watch-del-all"]` | Stop watching all roots | Owner |
| Watches | `["get-config", DIR]` | Return the project's `.watchmanconfig`, not user settings | Owner |
| Queries | `["query", ROOT, {...}]` | Run a query (see [Queries, expressions, and fields](queries.md)) | Local |
| Queries | `["clock", ROOT, {"sync_timeout": MS}]` | Return the clock; options are optional, and omitting them skips bringing watchy up to date first | |
| Queries | `["since", ROOT, CLOCK, PATTERN...]` | Older query form with fixed fields for changes since `CLOCK` | |
| Queries | `["find", ROOT, PATTERN...]` | Older query form with fixed fields for matching files | |
| Subscriptions | `["subscribe", ROOT, NAME, {...}]` | Start a subscription on this connection | |
| Subscriptions | `["unsubscribe", ROOT, NAME]` | Stop a subscription on this connection | |
| Subscriptions | `["flush-subscriptions", ROOT, {"sync_timeout": MS, "subscriptions": [NAME...]}]` | Flush pending messages; `sync_timeout` is required, and omitting `subscriptions` flushes all of this connection's subscriptions to `ROOT` | |
| States | `["state-enter", ROOT, NAME]` or `["state-enter", ROOT, {"name": NAME, "metadata": ..., "sync_timeout": MS}]` | Enter an asserted state | Owner |
| States | `["state-leave", ...]` | Leave an asserted state (same argument forms as `state-enter`) | Owner |
| Triggers | `["trigger", ROOT, {...}]` | Define a trigger | Owner |
| Triggers | `["trigger-list", ROOT]` | List triggers on `ROOT` | Owner |
| Triggers | `["trigger-del", ROOT, NAME]` | Delete a trigger | Owner |
| Logging | `["get-log"]` | Return the path of the log file | |
| Logging | `["log", LEVEL, TEXT]` | Write a log line | |
| Logging | `["log-level", LEVEL]` | Send daemon log lines to this connection | Owner |
| Logging | `["global-log-level", LEVEL]` | Change what the daemon writes to its log | Owner |
| Server | `["version", {"required": [...], "optional": [...]}]` | Return the version and check capabilities | Local |
| Server | `["list-capabilities"]` | List supported capabilities | Local |
| Server | `["get-sockname"]` | Return the socket path | Local |
| Server | `["get-pid"]` | Return the daemon's process ID | Owner |
| Server | `["shutdown-server"]` or `["shutdown-server", {"only_if_saved": true}]` | Stop the daemon, or stop it only if it can save its watches | Owner |
| Debugging | `["debug-status"]` | Debug status | |
| Debugging | `["debug-root-status", ROOT]` | Detailed statistics for `ROOT` | Owner |
| Debugging | `["debug-watcher-info", ROOT]` | Watcher details for `ROOT` | Owner |
| Debugging | `["debug-recrawl", ROOT]` | Read the whole tree again while keeping clocks valid | Owner |
| Debugging | `["debug-ageout", ROOT, SECONDS]` | Forget deletions older than `SECONDS` | Owner |
| Debugging | `["debug-show-cursors", ROOT]` | Show named cursors for `ROOT` | Owner |
| Debugging | `["debug-contenthash", ROOT]` | Show the content hash cache for `ROOT` | Owner |
| Debugging | `["debug-get-asserted-states", ROOT]` | List asserted states for `ROOT` | Owner |
| Debugging | `["debug-get-subscriptions", ROOT]` | List subscriptions for `ROOT` | Owner |
| Debugging | `["debug-set-subscriptions-paused", {NAME: true}]` | Pause named subscriptions | Owner |
| Debugging | `["debug-drop-privs"]` | Remove the owner's rights from this connection, for tests | Owner |

## Subscriptions and clocks { #subscriptions }

Below, `>` marks the client and `<` marks the daemon. Subscribing returns an acknowledgment,
followed by a complete list of matching files:

``` { .text .messages }
> ["subscribe", "/home/alex/project", "rust", {"expression": ["allof", ["type", "f"], ["suffix", "rs"]], "fields": ["name", "exists"]}]
< {"asserted-states":[],"clock":"c:1798716539:10:16391535007970390780:5","subscribe":"rust","version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:5","files":[{"name":"src/lib.rs","exists":true},{"name":"src/main.rs","exists":true}],"is_fresh_instance":true,"root":"/home/alex/project","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

Changing `src/lib.rs` sends an update:

``` { .text .messages }
< {"clock":"c:1798716539:10:16391535007970390780:7","files":[{"name":"src/lib.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:5","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

Changing `README.md` sends no message because it doesn't match. Replacing `src/lib.rs` with a
directory reports `exists` as `false`:

``` { .text .messages }
< {"clock":"c:1798716539:10:16391535007970390780:10","files":[{"name":"src/lib.rs","exists":false}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:8","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If you disconnect and subscribe again with that clock when nothing changed, only the acknowledgment
arrives:

``` { .text .messages }
> ["subscribe", "/home/alex/project", "rust", {"since": "c:1798716539:10:16391535007970390780:10", "expression": ["allof", ["type", "f"], ["suffix", "rs"]], "fields": ["name", "exists"]}]
< {"asserted-states":[],"clock":"c:1798716539:10:16391535007970390780:11","subscribe":"rust","version":"2026.12.14.00"}
```

If `src/main.rs` changed meanwhile, the acknowledgment (with clock `...:14`) is followed by:

``` { .text .messages }
< {"clock":"c:1798716539:10:16391535007970390780:14","files":[{"name":"src/main.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:10","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

When another client deletes the watch, watchy cancels the subscription:

``` { .text .messages }
< {"canceled":true,"reason":"watch-del","root":"/home/alex/project","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

Follow these rules in your client:

1. Never save the clock from the acknowledgment, because it already matches the first `files`
   message, and crashing before handling those files would lose them.
2. For each `files` message, replace your list when `is_fresh_instance` is `true`, and otherwise
   update it (`exists: false` removes a name, so ask for `exists`). Save your list and the message's
   `clock` together.
3. After a disconnection, subscribe again with your saved clock as `since`. After a daemon restart,
   that clock is unknown and watchy sends a complete list.
4. After `canceled`, watch and subscribe again using your last saved clock, because `canceled` has
   no clock. The new watch doesn't know the old clock, so watchy sends a complete list.
5. Show or log `warning`. A message with a `warning`, or a later message without one, can have empty
   `files` (for example, when a directory becomes unreadable or readable again).

Some notes on subscriptions:

- Messages arrive once nothing in the whole root changes for the settle time (20 milliseconds by
  default), so a log file that changes constantly can hold them back forever.
- Put patterns in `expression`, because `glob`, `path`, and `suffix` do nothing in a subscription.
- Don't pass a Unix timestamp as `since`.
- A second subscription with the same name on one connection replaces the first with a warning.
- Watchy disconnects a client that doesn't read its messages once 64 MiB are waiting.

[Clients that read the disk themselves](../guarantees.md#disk-clients) have extra duties,
including `"watchy_directory_changes": true`.

## States and checkouts { #states }

When a tool announces a busy period with `state-enter` and ends it with `state-leave`, it holds an
_asserted state_. A subscription can set `"defer": [NAMES]` to receive changes after those states or
`"drop": [NAMES]` to skip changes during them. Here a subscriber with `"defer": ["build"]` waits
while another client enters `build`, changes `src/main.rs`, and leaves:

``` { .text .messages }
< {"clock":"c:1798716539:10:16391535007970390780:15","metadata":{"id":7},"root":"/home/alex/project","state-enter":"build","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:15","root":"/home/alex/project","state-leave":"build","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:18","files":[{"name":"src/main.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:15","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If the client that entered a state disconnects, the state ends and `state-leave` includes
`"abandoned": true`. Even without an asserted state, subscriptions and triggers wait while
`.git/index.lock` or `.hg/wlock` exists directly in the watched root's own `.git` or `.hg`, and
`"defer_vcs": false` turns that off for a subscription. This automatic waiting doesn't work in a Git
worktree, for a root below the top of the repository, or with jj, so updates can arrive in the
middle of a checkout. The first answer to `subscribe` and `flush-subscriptions` don't wait.

## Triggers { #triggers }

You can have the daemon run a command whenever matching files change by setting up a _trigger_. For
example, this runs `./build.sh` for Rust files:

```bash
watchy watchman watch .
watchy watchman -- trigger . build '**/*.rs' -- ./build.sh
```

The pattern matches the whole path from the watched directory, so `*.rs` matches only files directly
inside it while `**/*.rs` matches subdirectories too. In this form, the command runs once if files
already match, and each run receives changed file names as arguments and a JSON list on stdin.
Inspect and remove triggers with:

```bash
watchy root-status
watchy watchman trigger-list .
watchy watchman trigger-del . build
```

**A trigger can start itself again by writing a matching file.** Keep its outputs outside matched
paths, or write only when the contents differ.

You can also define a trigger as a JSON object:

```json
["trigger", "/home/alex/project", {
  "name": "test",
  "expression": ["suffix", "rs"],
  "command": ["cargo", "nextest", "run"],
  "stdin": ["name", "exists"],
  "stdout": ">>/tmp/test.log",
  "stderr": ">>/tmp/test.log"
}]
```

In this form, the command receives no file names unless you set `append_files` or `stdin`. Any other
field, including `since`, `glob`, and `suffix`, is an error. Output that isn't redirected goes into
the daemon's log, which is never rotated.

| Field | Purpose |
| --- | --- |
| `name` | Trigger name (required) |
| `command` | Command to run (required) |
| `expression` | Match expression; without it, the trigger runs for all files |
| `relative_root` | Relative directory inside the root |
| `chdir` | Working directory for the command |
| `append_files` | Pass changed file names as arguments when `true` |
| `stdin` | `"NAME_PER_LINE"`, or a list of fields to send as JSON |
| `max_files_stdin` | Limit on files sent on stdin |
| `stdout`, `stderr` | Redirect output (`>` truncates, `>>` appends) |

Each run receives these environment variables:

| Variable | Value |
| --- | --- |
| `WATCHMAN_ROOT` | Watched root |
| `WATCHMAN_RELATIVE_ROOT` | Relative root, if set |
| `WATCHMAN_SOCK` | Daemon socket path |
| `WATCHMAN_TRIGGER` | Trigger name |
| `WATCHMAN_CLOCK` | Current clock |
| `WATCHMAN_SINCE` | Previous clock, if available |
| `WATCHMAN_FILES_OVERFLOW` | `true` if some names were left out |
| `WATCHY_WARNING` | Set when the file list can be incomplete |

Keep these rules in mind when writing trigger commands:

- Triggers combine changes, never run without a matching file, and may pass the same file twice.
- When `WATCHMAN_SINCE` isn't set (first run of a restored trigger, after a restart, or after
  forgotten deletions), the command gets all matching files, so a command with its own state must
  compare everything.
- If more files change during a run, watchy stops the command and all its processes (`SIGTERM`, then
  `SIGKILL` after at most five seconds, or immediately on Windows) and runs it again with the
  stopped run's files included. The new run has ten seconds before it can be stopped. See [Platforms
  and containers](../platforms.md#windows) for Windows process rules.
- Watchy isn't a job queue and doesn't record whether a run succeeded. If a command exits on its own
  with an error, it doesn't get those files again, and `watchy root-status` and `watchy list` show
  the failure.
- Triggers live as long as the watch (`watchy unwatch`, `watch-del`, deleting, or moving the watched
  directory removes them). No trigger runs while the daemon is stopped, including after a computer
  restart, and file changes don't start the daemon. Keep definitions in your own script, and start
  `watchy daemon` with a service manager if triggers must always run.

## Debugging and logging { #debug }

Start with `watchy root-status`, then run `watchy watchman debug-root-status .` for detailed
numbers. See `docs/watchman-compatibility.md` in the repository for the full output and rare edge
cases.

| Field | What it records |
| --- | --- |
| `watchy_syncs` | How often watchy brought itself up to date, and how often it read the whole tree and why |
| `watchy_checks` | Background checks |
| `watchy_uncovered` | Uncovered paths by reason |
| `watchy_queries` | Recent queries |

Debug answers include the paths of watched directories, so review them before sharing.
`watchy daemon-status` shows the log file's path. The daemon's `--log-level` option takes `0` for
nothing, `1` for errors and normal messages, and `2` for everything. The `log`, `log-level`, and
`global-log-level` commands take `off`, `error`, and `debug`, which mean the same three levels.
