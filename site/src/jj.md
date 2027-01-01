<!-- SPDX-License-Identifier: MPL-2.0 -->

# Use watchy with jj

To use watchy with jj, make watchy available on `PATH` as `watchman`, because jj only talks to
Watchman.

First, [install watchy](start.md). The steps below enable watchy in a single repository.

## Check your current setup

Check whether `watchman` is already installed and what jj's current monitor setting is, so you
can restore your setup later:

```console
$ command -v watchman
$ jj config list fsmonitor
Warning: No matching config key for: fsmonitor
```

The warning from `jj config list` means no monitor is set, so jj uses its default of `none`.

!!! warning "Every Watchman client will use watchy"

    Once `watchman` resolves to watchy, every program that runs `watchman` uses it. Don't use
    watchy with Git's `fsmonitor-watchman.sample` hook, because `git status` can miss changes
    (see [using watchy with Git](watchman/compatibility-notes.md#git)). If you enabled that
    hook, turn it off with `git config --local core.fsmonitor false`.

    To try watchy without affecting other shells or tools, put `watchman` in a separate
    directory and add it to `PATH` in a shell, as shown below.

## Start watchy

Watchy doesn't start its daemon automatically when a client connects, so start it before using
it with jj.

To install and start watchy as a service, run `watchy install` from your normal login shell:

```bash
watchy install
```

`watchy install` also creates `watchman` next to `watchy`. See
[Running the daemon](cli.md#daemon) for how the service works on each operating system, or how
to use another service manager.

If you're in a container or on Linux without systemd, or if you want to try watchy without
installing a service, start the daemon in the background instead:

```bash
watchy start
```

If you didn't run `watchy install`, also make watchy available as `watchman`:

- To put `watchman` next to `watchy` without installing a service, run
  `watchy install --no-service`.
- To try watchy in a shell, or if another `watchman` is already on `PATH`, add a directory
  to the front of `PATH` in that shell and pass its absolute path to
  `watchy install --no-service --watchman-dir`.

For example, on Linux, macOS, and illumos:

```bash
mkdir -p "$HOME/watchy-trial"
export PATH="$HOME/watchy-trial:$PATH"
watchy install --no-service --watchman-dir "$HOME/watchy-trial"
```

On Windows, do the same with a directory at the front of `PATH`, and `watchy install` creates a
`watchman.exe` launcher there.

Check which program responds:

```messages
$ watchman version
{"buildinfo":"watchy 0.1.0","version":"2026.12.14.00"}
```

`buildinfo` shows that watchy responded.

## Enable the monitor and check that it works

Turn on the monitor in a repository and check its status:

```output
site/outputs/jj-status.ansi
```

If the daemon isn't running, `jj debug watchman status` prints an error, while `jj status`
silently falls back to scanning every file itself.

To confirm that jj is using watchy, check that the `Queries` count in `watchy root-status` goes
up each time you run `jj status`.

Next, edit a tracked file and compare `jj status` with
`jj --config fsmonitor.backend=none status`. If the outputs differ, see
[stale results](troubleshooting.md#stale).

## Measure performance

After the first `jj status`, run `time jj status` two or three times and compare it with
`time jj --config fsmonitor.backend=none status`. In a small repository, you won't see any
speedup.

The first `jj status` isn't faster, because watchy reads the whole directory tree once and jj
scans all files too. The same happens after the daemon restarts, after watchy stops watching
the repository, or when you switch between the host and a container (see
[containers](platforms.md#containers)).

## Enable permanently

To use watchy in every repository:

1. Run `watchy install`, if you haven't yet. It sets up the service, and creates the `watchman` program
   that jj looks for (see [Make watchy available as `watchman`](watchman/index.md#setup)).
2. Run `jj config set --user fsmonitor.backend watchman`.

To have watchy run `jj util snapshot` whenever files change, enable
`fsmonitor.watchman.register-snapshot-trigger`, which is off by default. If that setting is on,
`watchy root-status` shows a trigger called `jj-background-monitor`.

## Limits

- If jj scans a file before watchy starts watching its directory, and the file is then deleted,
  jj 0.48 can keep treating it as present. To correct this, run
  `jj --config fsmonitor.backend=none status`.
- Watchy can miss writes through a hard link it hasn't seen, so `jj status` can report no
  changes. See [known limits](guarantees.md#limits).
- If jj can't use watchy, jj falls back to scanning the working copy itself. For example, this
  happens inside a sandbox, or if watchy refuses a repository because the repository or one
  of its directories is on a file system that doesn't report every change. Watchy refuses those
  file systems by default. To check why a repository was refused, to allow watching it with the
  `full-crawls` setting, or to diagnose other problems, see
  [Troubleshooting](troubleshooting.md).

## Undo the change

1. If you enabled background snapshotting, run
   `jj config unset --repo fsmonitor.watchman.register-snapshot-trigger` and then run
   `jj status` once so jj removes the trigger.
2. To turn off the monitor, run `jj config unset --repo fsmonitor.backend`, or set it back to
   your previous value. If you enabled the monitor for all repositories, use `--user` instead
   of `--repo`.
3. If you don't use watchy for anything else, stop it and remove `watchman`:

  - If you installed the service, run `watchy uninstall`.
  - If you started the daemon with `watchy start`, run `watchy stop`, then
    `watchy uninstall --no-service`. If you used a trial directory, also pass
    `--watchman-dir "$HOME/watchy-trial"`.

   Run `command -v watchman` to check your `PATH`.
