---
description: "Save diagnostics, run watchgoose doctor, and investigate stale files in builds, late or missing changes, slow queries, and daemon problems"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Troubleshooting

- [Stale files in builds](#stale)
- [Late or missing changes](#late)
- [Slow queries or repeated fresh results](#slow)
- [Daemon not starting or responding](#daemon)
- [Missing, refused, or unreadable watches](#unreadable)
- [Unsaved watches or triggers](#state)
- [Run `doctor`](#doctor)
- [Report a problem](#report)

## Diagnostics before restarting

Before restarting watchgoose, save diagnostics to a private location:

```bash
watchgoose path-status src/main.rs
watchgoose root-status
watchgoose daemon-status
watchgoose doctor
watchgoose watchman debug-root-status .
```

## Stale files in builds { #stale }

To get a correct build right away, run a clean build, because restarting watchgoose won't clear your
build tool's cache.

To check whether watchgoose knows about a changed file, run `watchgoose path-status` on it:

```output
site/outputs/path-changed.ansi
```

A difference right after a write is normal. If the difference is still there after another query,
watchgoose missed the change.

`path-status` shows the current state, so it can't tell you what watchgoose returned during an
earlier build. To see the last 20 queries, run `watchgoose watchman debug-root-status .`.

Common causes:

- **The file is ignored.** `path-status` says "is ignored" and names the rule. To change your
  ignore rules, see [Ignored directories](settings.md#ignores).
- **Your build tool isn't using this daemon.** `path-status` says "isn't watched", because nothing
  has asked the daemon to watch your project. To see which directories it watches, run
  `watchgoose list`. To see which daemon your build tool reaches, see [Verify the active
  daemon](watchman/index.md#verify-the-active-daemon).
- **Your build tool accepts old responses.** This happens if the tool sets `sync_timeout` to `0`
  in its queries, so watchgoose doesn't wait to sync with the file system before responding.
- **Git uses its sample hook.** If `git status` missed a change, run
  `git config --get core.fsmonitor`. If that prints the path of a hook,
  [turn it off](watchman/compatibility-notes.md#git).

If watchgoose's view is still out of date, you can force it to read the whole directory tree again,
which is called a _crawl_. To start one, run `watchgoose watchman debug-recrawl .`
([crawl settings](settings.md#crawl)). To hide the recrawl warning in later responses, set
`suppress_recrawl_warnings` in [project settings](settings.md#project).

## Late or missing changes { #late }

- **The path is ignored.** To see which rule matched, run `watchgoose path-status`
  ([ignore settings](settings.md#ignores)).
- **The operating system doesn't report every change to the path.** Subscriptions and triggers
  receive changes to that path late. To see which paths are affected, run `watchgoose root-status`.
  For the reasons, see [Uncovered paths](guarantees.md#uncovered).
- **Something in the watched directory changes constantly, such as a log file.** Subscriptions and
  triggers wait until nothing in the watched directory has changed for the 20-millisecond settle
  time. Move the file out, or ignore its directory if no client needs it.
- **A subscription is paused by another client or `.git/index.lock`.** A client can pause
  subscriptions by announcing an _asserted state_. To see active asserted states, run
  `watchgoose root-status`, or check for a leftover `.git/index.lock`.
- **The operating system didn't report a write.** This happens with writes through `mmap`, writes
  to a file held open on macOS or Windows, late events on macOS, and edits through a hard link
  watchgoose hasn't seen, such as one outside the watched directory
  ([known limits](guarantees.md#limits)). To include these changes in every query, turn on a
  [crawl per query](settings.md#crawl). A crawl finds changes that show up in the file's metadata,
  and doesn't make subscriptions faster.
- **A trigger doesn't run.** Make sure the daemon is running, and check the trigger's pattern
  ([triggers](watchman/commands.md#triggers)). For example, `*.rs` matches only at the top level,
  while `**/*.rs` matches nested files too.

## Slow queries or repeated fresh results { #slow }

To see why queries on a directory are slow, run `watchgoose root-status`:

```output
site/outputs/slow-root.ansi
```

Responses can be slow if:

- Watchgoose is doing its first crawl.
- Events were lost.
- You enabled `always-crawl`.
- Watchgoose has to check paths itself because of files with several hard links, an inotify watch
  limit, or a file system that doesn't report every change (if `full-crawls` allows it).

To check your inotify limits on Linux, run `watchgoose doctor` ([Linux](platforms.md#linux)). If
events are being lost, raise `fs.inotify.max_queued_events` and restart watchgoose.

Sometimes watchgoose returns a complete list of files instead of only recent changes (a _fresh
result_, marked with `is_fresh_instance`). This happens if:

- The daemon restarted.
- You switched between the host and a container.
- Events were lost.
- The watch was unused for 5 days, so watchgoose stopped watching it.
- More files were deleted than watchgoose remembers, which is 10,000 or the file count, whichever is
  more.

If there are many deleted files because of build output, [ignore its
directory](settings.md#ignores), as long as no client needs it.

## Daemon not starting or responding { #daemon }

If a command hangs, run `watchgoose doctor` in another terminal, because `doctor` times out after a
few seconds. An interrupted command may still have taken effect.

If `watchgoose start` fails, check for a mistake in `config.toml`:

``` { .output .messages }
site/outputs/unknown-setting.ansi
```

Other common causes:

- **The state directory belongs to another user.** This can happen if you ran watchgoose with
  `sudo`.
- **Saved watches come from a newer version of watchgoose.** See [Unsaved watches or
  triggers](#state).
- **Another daemon shares your home directory on another machine.** `watchgoose start` fails after
  20 seconds, and other commands report that watchgoose isn't running
  ([containers](platforms.md#containers)).
- **A daemon is running in another container or sandbox.** Run `watchgoose stop` there, then
  `watchgoose start` outside.
- **A daemon of another version is still running after an update.** Run `watchgoose doctor` to check
  that a restart won't lose saved watches, then run `watchgoose stop` and `watchgoose start`.

To find the daemon's log path, run `watchgoose daemon-status`. Default locations:

- **Default setup:** on Unix, `$XDG_STATE_HOME/watchgoose/$USER-state/log`, or
  `~/.local/state/watchgoose/$USER-state/log` if `XDG_STATE_HOME` isn't set. On Windows,
  `%LOCALAPPDATA%\watchgoose\log`.
- **Linux systemd service:** run `journalctl --user --unit=watchgoose.service`.
- **illumos SMF service:** `/var/svc/log/site-watchgoose-daemon:uid<UID>.log`.

If no daemon is running, you can see errors directly. To do so, run
`watchgoose start --foreground --logfile -` ([daemon](cli.md#daemon)).

## Missing, refused, or unreadable watches { #unreadable }

If a subdirectory can't be read, queries include a `warning` and treat paths under it as removed
until it is readable again. If the watched directory itself can't be read, queries fail. To see the
reason, run `watchgoose root-status`, then check permissions and mounts.

If the watched directory is deleted, renamed, or replaced, the daemon ends the watch **and deletes
its triggers**. Watch the directory and define its triggers again.

By default, watchgoose refuses to watch a directory, or any subdirectory under it, on a file system
that doesn't report every change, because every query would have to crawl it. Starting a watch
fails with the reason. If a file system like this is mounted under a watched directory while the
watch is running, the daemon ends the watch when it finds the mount and reports the reason to
queries, waits, and subscriptions.

To allow or skip the file system:

- For a subdirectory, add it to `ignore_dirs` in `.watchmanconfig` so watchgoose skips it
  ([Ignored directories](settings.md#ignores)). You can also set `full-crawls = "allow-nested"` in
  `config.toml` and restart watchgoose.
- For the watched directory itself, set `full-crawls = "allow"` in `config.toml` and restart
  watchgoose.

If a refused watch was saved or had worked before, it stays in the [state file](#state) with its
triggers, though they don't run while the watch is ended. To see why it ended, run
`watchgoose root-status`, `watchgoose daemon-status`, or `watchgoose doctor`. In `daemon-status`,
the watch's state is `ended`. The watch comes back after you restart watchgoose with a setting that
allows it, or when you watch the directory again. A new watch that is refused before it works isn't
saved.

Right after a restart, a watch briefly shows as being restored. If a saved watch can't be restored
for another reason, such as an invalid `.watchmanconfig`, `watchgoose root-status` and
`watchgoose daemon-status` show it and explain why.

## Unsaved watches or triggers { #state }

Watchgoose saves watches and triggers in `$XDG_STATE_HOME/watchgoose/$USER-state/state` on Unix, or
`~/.local/state/watchgoose/$USER-state/state` if `XDG_STATE_HOME` isn't set. On Windows, it saves
them in `%LOCALAPPDATA%\watchgoose`. If the disk is full, free space **before** running
`watchgoose stop`, or the latest changes to your watches and triggers will be lost.

If the state file can't be saved or read:

- **The disk is full.** Responses, `daemon-status`, and `shutdown-server` include a `warning`.
  Watchgoose retries saving every minute and on exit, and logs the error if the exit save fails.
- **The state file is damaged.** Watchgoose copies it to `state.bad` and keeps any watches it can
  read.
- **The state file can't be read on startup, or was changed after `state.lock` was deleted.**
  Watchgoose leaves the file untouched and stops saving until you restart it. Until then, responses
  include a `warning`.
- **The state file was written by a newer version.** Watchgoose refuses to start and leaves the file
  untouched. Reinstall the newer version, or move the file away to start without saved watches and
  triggers.

## Run `doctor` { #doctor }

`watchgoose doctor` inspects the daemon, inotify limits, `watchgoose` and `watchman` in `PATH`,
settings, and watched directories, even if no daemon responds. It doesn't change anything unless you
pass `--fix`.

```output
site/outputs/doctor.ansi
```

`watchgoose doctor` marks each result with a symbol:

- `✗`: a problem
- `▲`: a warning
- `•`: a note, or a check that couldn't run
- `✓`: a check that passed (only shown with `--verbose`)

`watchgoose doctor` exits `0` only if nothing needs fixing and every check could run
([exit codes](cli.md#exit-codes)). Even if all checks pass, watchgoose may have missed a change
earlier.

To repair what it finds, run `watchgoose doctor --fix`. It asks before applying each fix. To accept
all fixes, pass in `--yes` (this will not run commands that require `sudo`).

`doctor` can fix these problems:

- **File permissions.** `doctor` makes the daemon's files accessible only to you, because they can
  contain project paths and other private information.
- **Low inotify limits on Linux.** Linux limits how many directories a user can watch. `doctor` can
  raise this limit, and saves the new value in `/etc/sysctl.d` so that it still applies after a
  reboot. This needs administrator rights, so `doctor` asks you before it runs the commands with
  `sudo`. In a container, `doctor` prints the commands to run on the host instead.

## Report a problem { #report }

When you report a problem, include:

- the output of `watchgoose version`
- your operating system and version
- the file system
- your client and version
- what happened, what you expected, and the steps you took
- the diagnostics saved from the commands at the top of this page

Review the output before sharing it. It contains paths and file names, `root-status` includes
trigger commands that can hold secrets, and the log can contain client and trigger text
([Security and permissions](settings.md#access)).
