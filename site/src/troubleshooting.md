<!-- SPDX-License-Identifier: MPL-2.0 -->

# Find and fix problems

- [My build used an old file](#stale)
- [Changes arrive late or never arrive](#late)
- [Queries are slow or keep returning everything](#slow)
- [The daemon won't start or answer](#daemon)
- [A watch is missing or unreadable](#unreadable)
- [Watches or triggers weren't saved](#state)
- [Run `doctor`](#doctor)
- [Report a problem](#report)

## Before you restart anything

A restart destroys evidence. Save the time, your client's version, build log, and this output
privately first:

```bash
watchy path-status src/main.rs
watchy root-status
watchy daemon-status
watchy doctor
watchy watchman --no-spawn --no-local debug-root-status .
```

## My build used an old file { #stale }

For a correct build now, run a clean build or make your build tool recheck everything, because
restarting watchy won't clear the build tool's cache.

```console
$ watchy path-status notes.txt
• ~/project/notes.txt has changed since watchy looked
  A file in ~/project · no change found for 3 minutes

  The disk differs from watchy's view. A query may still miss this change.
  Size           watchy 5 bytes
                 disk   6 bytes
```

A difference right after a write is normal, because watchy looks when asked. If it stays after
another query, watchy missed the change. `path-status` compares disk **now** with watchy's view
**now**, not an earlier build (`debug-root-status` keeps only the last 20 queries, with time and
file count).

- If `path-status` says **"is ignored"**, it names the rule, such as
  ``Why  target is in `ignore-dirs` of watchy's `config.toml`.`` ([ignores](settings.md#ignores)).
- If it says **"isn't watched"**, the client is using another directory or daemon. For nested
  roots, `path-status` shows the inner one, while `watch-project` uses the outermost.
- A client passing `sync_timeout: 0` accepts an old answer.
- For `git status`, check `git config --get core.fsmonitor`, because Git's sample hook doesn't
  work with watchy ([Git](watchman/index.md#git)).

To _crawl_ (read the whole tree) once, run `watchy watchman debug-recrawl .`
([crawl settings](settings.md#crawl)). Later answers then include a warning about the crawl. That
warning is harmless, and you can hide it with `suppress_recrawl_warnings` in the
[project settings](settings.md#project).

## Changes arrive late or never arrive { #late }

| Cause | How to spot it | What to do |
| --- | --- | --- |
| The path is ignored | `watchy path-status` says so and names the setting. | Change the rule in [ignore settings](settings.md#ignores). |
| The system doesn't report every change (network file systems, FUSE, files with several hard links, mount points, or directories over a system limit) | `watchy root-status` lists these paths. | Queries look at these paths themselves. Subscriptions and triggers wait for the next _background check_, which runs after a pause of at least 10 seconds (30 seconds on illumos), or longer after a slow check. That wait is a pause, not a deadline. |
| Something in the watched directory changes constantly (such as a log file) | Subscriptions and triggers wait until nothing changes for the 20 ms settle time, even for unrelated files. | Move the file out of the watched directory, or ignore its directory if no client needs it. |
| A subscription waits for an _asserted state_ or a leftover `.git/index.lock` | `watchy root-status` shows asserted states. | Wait for the client that announced the state, or check whether `.git/index.lock` was left behind. |
| A write through `mmap`, a write to a file held open on macOS or Windows, or a late event on macOS | See [known limits](guarantees.md#limits). | Configure watchy to crawl on each query ([crawl settings](settings.md#crawl)). Queries will then find changes whose metadata changed, though this doesn't make subscriptions faster. |
| A hard link watchy has never seen (for example outside the watched directory) | Edits through the other link aren't reported. | Configure watchy to crawl on each query ([crawl settings](settings.md#crawl)). Queries will then find any change that shows up in the file's metadata, though this doesn't make subscriptions faster. |
| A trigger doesn't run | The daemon is stopped, or the pattern misses nested files (`*.rs` matches only at the top, while `**/*.rs` matches everywhere). | Start the daemon and check the trigger ([triggers](watchman/commands.md#triggers)). |

## Queries are slow or keep returning everything { #slow }

`watchy root-status` explains why:

```console
$ watchy root-status /net/files/photos
▲ /net/files/photos is up to date, but answers are slow
  149,798 files in 21,034 directories · watched for 3 hours

  ▲ 48,211 paths are on a file system that doesn't report every change
    Watchy looks at them itself before each answer, so answers can take longer.
```

Slow answers come from a first crawl, lost events (on Linux, raise `fs.inotify.max_queued_events`
for later watches), files with several hard links, a network file system, `always-crawl`, or an
inotify watch limit (`watchy doctor`, [Linux](platforms.md#linux)).

Repeated complete lists (`is_fresh_instance`) happen after a restart, switching between host and
container, lost events, five idle days, or more deletions than watchy remembers (10,000, or the
file count). Ignoring build output helps. **Only ignore directories no client needs, because
changes in them are never reported and a build reading them would use old files.** Check one input
with `path-status` afterwards.

## The daemon won't start or answer { #daemon }

Run `watchy doctor` in another terminal, since it waits only a few seconds (an interrupted command
may have taken effect anyway). A mistake in `config.toml` stops any new daemon:

``` { .console .messages }
$ watchy watch .
error: /home/alex/.config/watchy/config.toml:1: there is no setting `ignore_dirs`. Names have hyphens here: `ignore-dirs`

    ignore_dirs = ["x"]
```

| Other cause | Details |
| --- | --- |
| The state directory belongs to another user | This can happen after running watchy with `sudo`. |
| Saved watches come from a newer version | See [Watches or triggers weren't saved](#state). |
| Another daemon shares your home directory on another machine | Commands fail after 20 seconds ([containers](platforms.md#containers)). |
| A daemon runs in another container or sandbox | The daemon's `/` differs from the client's. |
| A daemon of another version runs after an update | Run `watchy doctor` first to verify a restart won't lose saved watches, then run `watchy stop` and `watchy start`. |

`watchy daemon-status` shows the log path (default `~/.local/state/watchy/$USER-state/log`). With
no daemon running, `watchy daemon --logfile -` prints errors directly ([daemon](cli.md#daemon)).

## A watch is missing or unreadable { #unreadable }

If a subdirectory can't be read, queries still work and include a `warning`, while paths below
that subdirectory appear removed until it can be read again. Queries fail only if the watched
directory itself can't be read. In either case, `watchy root-status` shows "can't be read" with
the reason, so check permissions and mounts.

If the watched directory is deleted, renamed, or replaced, the daemon ends the watch **and deletes
its triggers**. Watch it and define its triggers again. After a restart, a watch briefly shows as
being restored.

## Watches or triggers weren't saved { #state }

Watchy saves watches and triggers in `~/.local/state/watchy/$USER-state/state` (on Windows,
`%LOCALAPPDATA%\watchy`). On a full disk, free space **before** running `watchy stop`, or the
latest changes are lost.

| Situation | What watchy does |
| --- | --- |
| Full disk | Commands still work and include a `warning` (which also appears in `daemon-status` and `shutdown-server`). Watchy retries saving every minute and again when it exits. If that last attempt fails, only the log records it, and even the log can't record it if the log shares the full disk. |
| Damaged state file | Watchy copies the file to `state.bad`, logs that it did so, and keeps the watches it could read. That copy stays until another damaged file replaces it. |
| Unreadable on startup, or changed after `state.lock` was deleted | Watchy leaves the file alone, stops saving until it is restarted, and includes a `warning` in its answers. |
| Written by a newer version | Watchy refuses to start and leaves the file untouched. Reinstall the newer version, or move the file away to start without its saved watches and triggers. |

## Run `doctor` { #doctor }

`watchy doctor` inspects the daemon, inotify limits, `watchy` and `watchman` in `PATH`, settings,
and watched directories, even when no daemon answers. Without `--fix`, it only reads.

```console
$ watchy doctor
▲ 1 warning · 11 checks

▲ Project settings
  The `.watchmanconfig` of ~/project has changed since the watch began.
  Watchy only reads it when a watch begins, so the changes have no effect yet.
  → Watch the directory again. This deletes its triggers, and programs that use
    it start from the beginning:
      watchy unwatch ~/project
      watchy watch ~/project
```

Each finding starts with a mark:

- `✗` is a problem.
- `▲` is a warning.
- `•` is a note, or something `doctor` couldn't check. A note doesn't need any action, and items
  that couldn't be checked are reported this way rather than marked fine.
- `✓` is fine. Pass `--verbose` to see passing checks.

`watchy doctor` exits `0` only if nothing needs fixing and every check could run
([exit codes](cli.md#exit-codes)). Even when it says "These checks found no problems", that
doesn't prove earlier changes were reported.

`watchy doctor --fix` explains safe repairs, asks first, and re-runs `doctor`'s checks. `--yes`
agrees without asking, and never uses `sudo`.

| Repair | Requirements and limits |
| --- | --- |
| Tighten permissions on daemon files | Watchy removes other users' permissions on the daemon's files. |
| Raise inotify limits in `/etc/sysctl.d` | This needs administrator access. If watchy isn't allowed to write there, `doctor` offers `sudo` commands. In a container, where limits belong to the host, it only shows the commands to run. |
| Restart an older daemon or reload settings | This works only on Linux, only if watchy itself started the daemon, and only if no saved watch or trigger would be lost. Otherwise, `doctor` says what to do instead. |

## Report a problem { #report }

Include `watchy version`, your operating system and version, the file system, your client and
version, what happened and what you expected, the steps, and the output from the top. Review it
first: it has paths and file names, `root-status` includes trigger commands that can hold secrets,
and the log can hold client and trigger text.

See [Access, commands, and private information](settings.md#access) for a list of what the output
and the files contain.
