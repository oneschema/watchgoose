---
description: "Check tested clients and unsupported features like saved states and EdenFS, try watchgoose alongside Watchman, or switch back"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Can I replace Watchman?

Yes, if your program uses ordinary queries, subscriptions, and triggers over Watchman's protocol.
No, if it needs saved states, Mercurial or Sapling merge bases, or EdenFS.

## Tested clients { #clients }

--8<-- "site/includes/tested-clients.md"

For each client's setup, see [Compatibility notes](compatibility-notes.md).

!!! danger "Don't use Git's sample hook with watchgoose"

    Once watchgoose is on `PATH` as `watchman`, Git's `fsmonitor-watchman.sample` hook calls
    watchgoose, and `git status` can miss changes. If you enabled that hook, [turn it
    off](compatibility-notes.md#git) first.

## Check your current setup

```bash
command -v watchman
watchman watch-list
watchman trigger-list DIR
watchman get-config DIR
```

Your existing watches and triggers aren't copied over. Wait until you've chosen one daemon before
defining your triggers again, or both daemons will run them.

Watchgoose doesn't use Watchman's system-level or user-level settings. If you use restrictions such
as `root_restrict_files` there, add them to watchgoose's settings (see
[Settings](../settings.md#migration)). Watchgoose does read project `.watchmanconfig` files.

## Try watchgoose next to Watchman

You can run watchgoose alongside Watchman without changing `PATH`. To start it in the background,
run `watchgoose start`. To run it as a service without creating `watchman`, run
`watchgoose install --no-watchman` (see [daemon commands](../cli.md#daemon)).

To use Watchman's command line with watchgoose, run `watchgoose watchman ARGS`, for example
`watchgoose watchman watch-project DIR`.

If a client reads `WATCHMAN_SOCK`, set it to the output of `watchgoose socket`:

```bash
watchgoose start
export WATCHMAN_SOCK="$(watchgoose socket)"
```

## Make watchgoose available as `watchman` { #setup }

--8<-- "site/includes/make-available.md"

If another `watchman` binary is already on `PATH`, `watchgoose install` fails. Either
remove Watchman first, or pick an existing directory ahead of Watchman on `PATH` and pass its
absolute path with `--watchman-dir DIR`.

After `watchgoose install`, the daemon runs as a service. If you aren't using a service, run
`watchgoose start` before running Watchman clients. You won't have a service in a container, on
Linux without systemd, or if you passed `--no-service` (see [daemon commands](../cli.md#daemon)).

## Verify the active daemon

```messages
$ watchman version
{"buildinfo":"watchgoose 0.1.0","version":"2026.12.14.00"}
```

The `buildinfo` field is watchgoose's version, and `version` is a Watchman release number. Clients
should ask for the capabilities they need instead of checking `version`:

```json
["version", {"required": ["relative_root"], "optional": ["scm-git"]}]
```

If a required capability isn't supported, watchgoose returns an `error`. To list supported
capabilities, call `list-capabilities`.

If `watchman version` still shows an old version after an update, restart the daemon with
`watchgoose stop` and `watchgoose start` (see [daemon commands](../cli.md#daemon)).

## Differences from Watchman

- Watchgoose doesn't start its daemon automatically when a client connects, so start it first with
  `watchgoose install` or `watchgoose start`. If the daemon isn't running:

  - `jj status` silently falls back to scanning every file itself. To see watchgoose's error, run
    `jj debug watchman status`.
  - A Buck2 build fails with "watchgoose isn't running. Run `watchgoose start`, then try again".
    After you run `watchgoose start`, the next build works without restarting Buck2.

- Before responding to a query, watchgoose looks at paths where the operating system doesn't report
  every change, so queries can take longer (see [queries](../guarantees.md#queries) and
  [cost](../guarantees.md#cost)).
- If events are lost or the daemon restarts, watchgoose returns a complete list of files (see
  [clocks](queries.md#clocks)).
- If a file stops matching a query, watchgoose reports it with `exists` set to `false` (see
  [removed](queries.md#removed)).
- Watchgoose can send subscription messages with no files (see
  [subscriptions](commands.md#subscriptions)).
- Watchgoose doesn't create cookie files in a watched directory. On macOS, it creates them in a
  private temporary directory instead.
- Watchgoose watches mount points below a watched directory if their file system reports every
  change or [`full-crawls`](../platforms.md#full-crawls) allows them. Otherwise, it refuses the
  watch.
- If a client calls `watch-project`, watchgoose picks the outermost watch.
- Watchgoose rejects requests with duplicate keys or unknown trigger fields.
- In JSON responses, watchgoose leaves out non-UTF-8 file names and includes a `warning`.

For all differences, see
[`docs/watchman-compatibility.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/watchman-compatibility.md)
in the repository.

## Unsupported features { #unsupported }

Watchgoose doesn't support these Watchman features:

--8<-- "docs/watchman-compatibility.md:unsupported"

## Go back to Watchman

1. While watchgoose is running, delete any watchgoose triggers with
   `watchgoose watchman trigger-del DIR NAME`.
2. Run `watchgoose uninstall`, or if you aren't using a service, run `watchgoose stop` and then
   `watchgoose uninstall --no-service`. If you passed `--watchman-dir DIR` when installing, pass it
   to `watchgoose uninstall` too.
3. If watchgoose's `watchman` is still on `PATH`, delete it or put Watchman's directory ahead of it
   on `PATH`.
4. If you set `WATCHMAN_SOCK`, unset it.
5. Restart your client, and run `watchman version` to confirm that Watchman is active again.
