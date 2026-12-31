<!-- SPDX-License-Identifier: MPL-2.0 -->

# Use watchy with jj

Instead of scanning every file itself, jj can ask a file system monitor what changed. Because jj
only talks to Watchman, you put watchy on `PATH` as `watchman`. We have tested this with jj on
Linux and Windows, and the output below is from jj 0.48.0.

First, [install watchy](start.md). The steps below try watchy in one repository so you can undo the
change easily.

## Check your current setup

Record what is there now so you can restore it later:

```console
$ command -v watchman
$ jj config list fsmonitor
Warning: No matching config key for: fsmonitor
```

The first command prints nothing if no `watchman` is installed, or its path if one is. Never
overwrite an existing `watchman`. The warning from the second command means nothing is set, so jj
uses its default of `none`.

!!! warning "Every Watchman client will use watchy"

    Once `watchman` resolves to watchy, every program that runs `watchman` uses it, not only jj.
    Don't use watchy with Git's `fsmonitor-watchman.sample` hook, because `git status` can miss
    changes (see [using watchy with Git](watchman/index.md#git)). If you enabled that hook, turn it
    off with `git config --local core.fsmonitor false`. For a trial, change `PATH` in one shell
    only.

## Put `watchman` on `PATH`

On Linux, macOS, and illumos, put a symlink in a new directory for one shell:

```bash
mkdir -p ~/watchy-trial
ln -s "$(command -v watchy)" ~/watchy-trial/watchman
export PATH=~/watchy-trial:$PATH
```

On Windows, jj needs a `watchman.exe` rather than a `.cmd` file. See "Keep using it" below.

Check which program answers:

```console
$ watchman version
{"buildinfo":"watchy 0.1.0","version":"2026.12.14.00"}
```

The `version` number is a Watchman version for clients that compare it, while `buildinfo` shows
that watchy answered.

## Enable the monitor and check that it works

Turn on the monitor in one repository and check its status:

```console
$ jj config set --repo fsmonitor.backend watchman
$ jj debug watchman status
Watchman is enabled via `fsmonitor.backend`.
Background snapshotting is disabled. Use `fsmonitor.watchman.register-snapshot-trigger` to control it.
The watchman server seems to be installed and working correctly.
Background snapshotting is currently inactive.
$ jj status
The working copy has no changes.
Working copy  (@) : vqsupwkl 5205ea35 (empty) (no description set)
Parent commit (@-): tynvmszp 9c50c33d main | one
$ watchy root-status
✓ ~/project is up to date
  8 files in 9 directories · watched for 75 ms

  Events   inotify · nothing lost
  Queries  4 · usually under 1 ms · slowest under 1 ms
```

`jj debug watchman status` already starts the daemon and the watch. `Queries` counts the questions
jj has asked, so if that number goes up with each `jj status`, jj is using watchy.

Next, edit a tracked file, check that `jj status` shows it, and compare with
`jj --config fsmonitor.backend=none status` (if the two outputs differ, see
[stale results](troubleshooting.md#stale)).

## Measure the speed

The first `jj status` isn't faster, because watchy reads the whole tree once and jj scans all files
too. The next jj command also scans all files after the daemon restarts, after a watch ends, or
after you switch between the host and a container, because each has its own daemon (see
[containers](platforms.md#containers)).

After that first run, run `time jj status` two or three times and compare with
`time jj --config fsmonitor.backend=none status`. We make no promise about the difference. It
depends on the repository, and a small one sees none.

## Keep using it

To make `watchman` available permanently, or on Windows:

--8<-- "site/includes/make-available.md"

To use watchy in every repository, run `jj config set --user fsmonitor.backend watchman`.

You can also have the daemon run `jj util snapshot` whenever files change by enabling
`fsmonitor.watchman.register-snapshot-trigger`, which is off by default. When that setting is on,
`watchy root-status` shows a trigger called `jj-background-monitor`.

## Limits

- In jj 0.48, if jj's own scan sees a file before watchy watches its directory, jj can keep that
  file after it is deleted, because jj doesn't list reported directories again. See
  [clients that look at the disk](guarantees.md#disk-clients).
- Watchy can miss a write through a hard link it has never seen, so `jj status` can look clean. See
  [known limits](guarantees.md#limits).
- If watchy can't be used, for example because it fails in a sandbox, jj scans all files itself,
  which is slow but correct. For other problems, see [Find and fix problems](troubleshooting.md).

## Undo the change

1. If you enabled background snapshotting, run
   `jj config unset --repo fsmonitor.watchman.register-snapshot-trigger` and then run `jj status`
   once to remove the trigger.
2. Run `jj config unset --repo fsmonitor.backend`, or set your previous value again. Use `--user`
   if you enabled the monitor for all repositories.
3. Delete the `watchman` symlink you created, check `command -v watchman` again, and run
   `watchy stop`. Stopping the daemon alone isn't enough, because jj starts it again.
