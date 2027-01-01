---
description: "Send Watchman JSON or BSER requests via watchgoose watchman or the socket for watch-project, clocks, states and checkouts, and triggers"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Commands and subscriptions

Use Watchman's protocol to watch directories, subscribe to changes, and run triggers with
watchgoose.

## Sending commands

To send a JSON command from the shell, pipe it to `watchgoose watchman -j`. To keep printing
messages after the first response, pass `-p`.

```messages
$ echo '["watch-project", "/home/alex/project/src"]' | watchgoose watchman -j
{"relative_path":"src","version":"2026.12.14.00","watch":"/home/alex/project","watcher":"inotify"}
```

If the daemon returns an `error`, `watchgoose watchman` still exits with `0`, so scripts need to
check the response for `error`. If no daemon is running, `watchgoose watchman` prints a response
with `version` and `error` and exits with `1`.

To talk to the daemon directly, connect to its socket (named pipe on Windows). To find
the socket path, run `watchgoose --json start` or `watchgoose watchman get-sockname`. Send one JSON
array per line, and watchgoose sends one JSON object per line. Watchgoose also supports BSER v1 and
v2.

JSON has no way to represent non-UTF-8 file names, so watchgoose omits them and reports the count in
a `warning` field. If you need non-UTF-8 names, use BSER. (Rust's `watchman_client`, Python's
`pywatchman`, and Node.js's `fb-watchman` use BSER underneath.)

## Project discovery

In the `watch-project` response above, `watch` is the watched directory, called the _root_. Use it
as the root in all later commands, and pass `relative_path` as `relative_root` in queries.

When you run `watch-project`, watchgoose chooses the root using these rules:

- Watchgoose searches upward for `.watchmanconfig`, `.hg`, `.git`, `.jj`, and `.svn`. It checks each
  name across all ancestor directories before trying the next, so a higher `.watchmanconfig` wins
  over a closer `.git`.
- If the directory is already inside an existing watch, watchgoose reuses it. If several existing
  watches contain the directory, watchgoose picks the outermost one.
- If the project directory has a `.nowatchman` file, watchgoose won't start a new watch.

Unlike `watch-project` and `watchgoose watch`, the protocol's `watch` command watches the exact
directory you pass.

## Command reference

Every command needs a running daemon, including `version`, `list-capabilities`, and
`shutdown-server`. Commands marked **Owner** can only be run by the user who started the daemon.
For watchgoose's own `daemon-status`, `root-status`, `path-status`, and `watchgoose-hello` commands,
see [watchgoose's daemon protocol](../protocol.md).

| Group | Command | Purpose | Access |
| --- | --- | --- | --- |
| Watches | `["watch", DIR]` | Watch `DIR` itself | |
| Watches | `["watch-project", DIR]` | Find and watch the project root for `DIR` | |
| Watches | `["watch-list"]` | List watched roots | |
| Watches | `["watch-del", DIR]` | Stop watching `DIR` and delete its triggers | Owner |
| Watches | `["watch-del-all"]` | Stop watching all roots and delete their triggers | Owner |
| Watches | `["get-config", DIR]` | Return the project's `.watchmanconfig`, not user settings | Owner |
| Queries | `["query", ROOT, {...}]` | Run a query (see [Queries, expressions, and fields](queries.md)) | |
| Queries | `["clock", ROOT, {"sync_timeout": MS}]` | Return the current logical clock. If you omit the options object, watchgoose skips syncing with the file system first. | |
| Queries | `["since", ROOT, CLOCK, PATTERN...]` | Older query form with fixed fields for changes since `CLOCK` | |
| Queries | `["find", ROOT, PATTERN...]` | Older query form with fixed fields for matching files | |
| Subscriptions | `["subscribe", ROOT, NAME, {...}]` | Start a subscription on this connection | |
| Subscriptions | `["unsubscribe", ROOT, NAME]` | Stop a subscription on this connection | |
| Subscriptions | `["flush-subscriptions", ROOT, {"sync_timeout": MS, "subscriptions": [NAME...]}]` | Flush pending messages. You must pass `sync_timeout`. Omit `subscriptions` to flush all of this connection's subscriptions to `ROOT`. | |
| States | `["state-enter", ROOT, NAME]` or `["state-enter", ROOT, {"name": NAME, "metadata": ..., "sync_timeout": MS}]` | Enter an [asserted state](#states) | Owner |
| States | `["state-leave", ...]` | Leave an asserted state, with the same arguments as `state-enter` | Owner |
| Triggers | `["trigger", ROOT, {...}]` | Define a trigger | Owner |
| Triggers | `["trigger-list", ROOT]` | List triggers on `ROOT` | Owner |
| Triggers | `["trigger-del", ROOT, NAME]` | Delete a trigger | Owner |
| Logging | `["get-log"]` | Return the path of the log file | |
| Logging | `["log", LEVEL, TEXT]` | Write a line to the daemon's log | |
| Logging | `["log-level", LEVEL]` | Send daemon log lines to this connection | Owner |
| Logging | `["global-log-level", LEVEL]` | Change what the daemon writes to its log | Owner |
| Server | `["version", {"required": [...], "optional": [...]}]` | Return the version and check capabilities | |
| Server | `["list-capabilities"]` | List supported capabilities | |
| Server | `["get-sockname"]` | Return the socket path | |
| Server | `["get-pid"]` | Return the daemon's process ID | Owner |
| Server | `["shutdown-server"]` | Stop the daemon | Owner |
| Debugging | `["debug-status"]` | Show daemon debug status | |
| Debugging | `["debug-root-status", ROOT]` | Show detailed statistics for `ROOT` | Owner |
| Debugging | `["debug-watcher-info", ROOT]` | Show watcher details for `ROOT` | Owner |
| Debugging | `["debug-recrawl", ROOT]` | Read the whole directory tree again while keeping clocks valid | Owner |
| Debugging | `["debug-ageout", ROOT, SECONDS]` | Forget deletions older than `SECONDS` | Owner |
| Debugging | `["debug-show-cursors", ROOT]` | Show named cursors for `ROOT` | Owner |
| Debugging | `["debug-contenthash", ROOT]` | Show the content hash cache for `ROOT` | Owner |
| Debugging | `["debug-get-asserted-states", ROOT]` | List asserted states for `ROOT` | Owner |
| Debugging | `["debug-get-subscriptions", ROOT]` | List subscriptions for `ROOT` | Owner |
| Debugging | `["debug-set-subscriptions-paused", {NAME: true}]` | Pause named subscriptions | Owner |
| Debugging | `["debug-drop-privs"]` | Remove the owner's rights from this connection, for tests | Owner |

## Subscriptions and clocks { #subscriptions }

To receive file change notifications over an open connection as they happen, start a
_subscription_. In the examples below, `>` marks client messages and `<` marks daemon messages.
When you subscribe, watchgoose sends an acknowledgment followed by a complete list of matching
files:

```messages
> ["subscribe", "/home/alex/project", "rust", {"expression": ["allof", ["type", "f"], ["suffix", "rs"]], "fields": ["name", "exists"]}]
< {"asserted-states":[],"clock":"c:1798716539:10:16391535007970390780:5","subscribe":"rust","version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:5","files":[{"name":"src/lib.rs","exists":true},{"name":"src/main.rs","exists":true}],"is_fresh_instance":true,"root":"/home/alex/project","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

When `src/lib.rs` changes, watchgoose sends an update:

```messages
< {"clock":"c:1798716539:10:16391535007970390780:7","files":[{"name":"src/lib.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:5","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If `src/lib.rs` is replaced with a directory, it doesn't match the expression anymore, so watchgoose
reports `exists` as `false`:

```messages
< {"clock":"c:1798716539:10:16391535007970390780:10","files":[{"name":"src/lib.rs","exists":false}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:8","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If you disconnect and subscribe again with that clock as `since` when nothing has changed,
watchgoose sends only the acknowledgment:

```messages
> ["subscribe", "/home/alex/project", "rust", {"since": "c:1798716539:10:16391535007970390780:10", "expression": ["allof", ["type", "f"], ["suffix", "rs"]], "fields": ["name", "exists"]}]
< {"asserted-states":[],"clock":"c:1798716539:10:16391535007970390780:11","subscribe":"rust","version":"2026.12.14.00"}
```

If `src/main.rs` changed in the meantime, watchgoose sends the acknowledgment with clock `...:14`
and an update:

```messages
< {"clock":"c:1798716539:10:16391535007970390780:14","files":[{"name":"src/main.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:10","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If another client deletes the watch, watchgoose cancels the subscription:

```messages
< {"canceled":true,"reason":"watch-del","root":"/home/alex/project","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

Follow these rules in your client:

1. Never save the `clock` from the acknowledgment. It already matches the first `files` message, so
   if your client crashes before handling those files, you would miss them when you reconnect.
2. When a `files` message arrives, replace your file list if `is_fresh_instance` is `true`, or
   update your existing list otherwise. Include `exists` in `fields` so you can remove entries
   where `exists` is `false`. After processing the message, save your updated file list and its
   `clock` together.
3. After a disconnection, subscribe again with your saved clock as `since`. If the daemon
   restarted, watchgoose sends a complete list.
4. If you receive a `canceled` message, watch the directory and subscribe again using your last
   saved clock.
5. If a message includes a `warning`, show or log it. Handle messages with an empty `files` list,
   with or without a `warning`.

Some notes on subscriptions:

- Watchgoose waits until nothing in the root has changed for the _settle time_, which defaults to 20
  milliseconds. As a result, a constantly changing file such as a log can hold messages back
  indefinitely.
- Put patterns in `expression`, because subscriptions ignore `glob`, `path`, and `suffix`.
- Don't pass a Unix timestamp as `since`.
- If you reuse a subscription name on the same connection, watchgoose replaces the first
  subscription and returns a warning.
- If a client doesn't read its messages, watchgoose disconnects it once 64 MiB of messages are
  waiting.

If your client reads files from disk, see [disk-reading clients](../guarantees.md#disk-clients) for
extra requirements, including passing `"watchgoose_directory_changes": true`.

## States and checkouts { #states }

When a tool brackets a busy period with `state-enter` and `state-leave`, it holds an _asserted
state_. To delay updates until those states end, pass `"defer": [NAMES]` in your subscription. To
skip changes made during them, pass `"drop": [NAMES]`.

In this example, a subscriber with `"defer": ["build"]` waits while another client enters `build`,
changes `src/main.rs`, and leaves:

```messages
< {"clock":"c:1798716539:10:16391535007970390780:15","metadata":{"id":7},"root":"/home/alex/project","state-enter":"build","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:15","root":"/home/alex/project","state-leave":"build","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
< {"clock":"c:1798716539:10:16391535007970390780:18","files":[{"name":"src/main.rs","exists":true}],"is_fresh_instance":false,"root":"/home/alex/project","since":"c:1798716539:10:16391535007970390780:15","subscription":"rust","unilateral":true,"version":"2026.12.14.00"}
```

If the client that entered a state disconnects, the state ends and the `state-leave` message
includes `"abandoned": true`.

Watchgoose also holds subscriptions and triggers while `.git/index.lock` or `.hg/wlock` exists
directly inside the watched root. To turn this off in a subscription, pass `"defer_vcs": false`.
Watchgoose doesn't hold updates in Git worktrees, for roots below the top of a repository, or for
jj, so updates can arrive in the middle of a checkout.

Watchgoose doesn't wait for asserted states or lock files on the initial `subscribe` response or
`flush-subscriptions`.

## Triggers { #triggers }

To run a command whenever matching files change, define a _trigger_. For example, this runs
`./build.sh` for Rust files:

```bash
watchgoose watchman watch .
watchgoose watchman -- trigger . build '**/*.rs' -- ./build.sh
```

Patterns match paths relative to the watched directory, so `*.rs` matches only the top directory
while `**/*.rs` matches subdirectories too. In this form, each run receives the changed file names
as arguments and JSON file details on stdin.

To inspect or remove triggers, run:

```bash
watchgoose root-status
watchgoose watchman trigger-list .
watchgoose watchman trigger-del . build
```

**A trigger can start itself again by writing a matching file.** Keep its outputs outside matched
paths, or avoid rewriting a file if its contents haven't changed.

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

In this form, watchgoose passes no file names unless you set `append_files` or `stdin`. Unredirected
output goes to the daemon's log, which is never rotated. Passing an unsupported field such as
`since`, `glob`, or `suffix` returns an error.

| Field | Purpose |
| --- | --- |
| `name` | Trigger name (required) |
| `command` | Command to run (required) |
| `expression` | Match expression. Omit to run for all files. |
| `relative_root` | Relative directory inside the root |
| `chdir` | Working directory for the command |
| `append_files` | If `true`, pass changed file names as arguments |
| `stdin` | `"NAME_PER_LINE"`, or a list of fields to send as JSON |
| `max_files_stdin` | Maximum number of files to send on stdin |
| `stdout`, `stderr` | Redirect output (`>` to truncate, `>>` to append) |

Each run receives these environment variables:

| Variable | Value |
| --- | --- |
| `WATCHMAN_ROOT` | Watched root |
| `WATCHMAN_RELATIVE_ROOT` | Relative root, if set |
| `WATCHMAN_SOCK` | Daemon socket path |
| `WATCHMAN_TRIGGER` | Trigger name |
| `WATCHMAN_CLOCK` | Current clock |
| `WATCHMAN_SINCE` | Previous clock, if available |
| `WATCHMAN_FILES_OVERFLOW` | `true` if some file names were left out |
| `WATCHGOOSE_WARNING` | Set if the file list may be incomplete |

Triggers inherit the daemon's environment (see [daemon commands](../cli.md#daemon)). Watchgoose
always removes Git repository variables such as `GIT_DIR` and `GIT_INDEX_FILE`.

Trigger behavior:

- Watchgoose combines multiple changes into one run and skips runs with no matching files, though a
  trigger can receive the same file twice.
- If `WATCHMAN_SINCE` isn't set, the command receives all matching files. This happens if files
  already match when you define a trigger, after a daemon restart, or if watchgoose can't tell what
  changed, so a command that keeps state for each file has to compare all of it with this list.
- If files change while a trigger is running, watchgoose stops the command and its child processes,
  then restarts it with the stopped run's files included. On Unix, watchgoose sends `SIGTERM` and
  then `SIGKILL` after up to five seconds, and on Windows it stops them immediately (see [Platforms
  and containers](../platforms.md#windows)). If more files change during the new run, watchgoose
  waits ten seconds before stopping it.
- If a trigger exits with an error, watchgoose doesn't retry it with those files. Failed runs appear
  in `watchgoose root-status` and `watchgoose list`.
- Watchgoose deletes a trigger when its watch ends, whether from `watchgoose unwatch`, `watch-del`,
  or deleting or moving the watched directory. Keep your trigger definitions in a script.
- Triggers don't run while the daemon is stopped, and file changes won't start it. To start
  watchgoose automatically after a restart, run `watchgoose install` or run
  `watchgoose start --foreground` under your own service manager.

## Debugging and logging { #debug }

To inspect a watched root, start with `watchgoose root-status`, or run
`watchgoose watchman debug-root-status .` for detailed statistics. The `debug-root-status` response
includes the following fields. See
[`docs/watchman-compatibility.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/watchman-compatibility.md)
for the full output.

| Field | Meaning |
| --- | --- |
| `watchgoose_syncs` | How often watchgoose synced, and how often it read the whole directory tree and why |
| `watchgoose_checks` | Background checks of paths that operating-system events don't fully cover |
| `watchgoose_uncovered` | Paths that operating-system events don't fully cover, grouped by reason |
| `watchgoose_queries` | Recent queries |

Debug responses include watched directory paths, so review them before sharing.

To find the log file's path, run `watchgoose daemon-status`.

To set the log level, pass `--log-level` with `0`, `1`, or `2`, or pass `off`, `error`, or `debug`
to the `log`, `log-level`, or `global-log-level` commands:

- `0` / `off`: log nothing.
- `1` / `error`: log errors and normal messages.
- `2` / `debug`: log everything.
