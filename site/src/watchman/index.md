<!-- SPDX-License-Identifier: MPL-2.0 -->

# Can I replace Watchman?

Yes, if your program uses ordinary queries, subscriptions, and triggers over Watchman's protocol.
No, if it needs saved states, Mercurial or Sapling merge bases, or EdenFS.

## Which clients have been tested? { #clients }

--8<-- "site/includes/tested-clients.md"

Untested and unsupported mean different things here. For example, nobody has tried Mercurial's
client against watchy, while saved states are unsupported and fail in any client. Watchman's Python
and Node.js integration tests run against watchy, with expected failures in
`scripts/watchman-compat/expected-failures.toml` in the repository.

## Before changing `PATH` { #git }

Don't use Git's `fsmonitor-watchman.sample` hook with watchy. Putting watchy on `PATH` as
`watchman` redirects Git too, so this affects everybody on a machine where `watchman` becomes
watchy, even if you only want it for jj. Watchy can't tell the hook from other clients.

With the hook enabled, `git status` can miss changes for two reasons. First, after a restart watchy
sends a complete list, and the hook ignores complete lists, so Git misses directories deleted while
the daemon wasn't running. Second, the hook asks for JSON and ignores omitted-name warnings, so
`git status` misses non-UTF-8 file names when watchy leaves them out of JSON.

To turn the hook off, run this command and then run `git status` again:

```bash
git config --local core.fsmonitor false
```

## Take stock of what you have

Check your existing Watchman setup first:

```bash
command -v watchman
watchman watch-list
watchman trigger-list DIR
watchman get-config DIR
```

Watches and triggers aren't moved over because each daemon keeps its own state. Define triggers
again only after picking one daemon, or both will run them.

Project `.watchmanconfig` files still apply, while Watchman's global files don't. Set restrictions
like `root_restrict_files` again in [Settings](../settings.md#migration).

## Try watchy next to Watchman

Both daemons can run together without changing `PATH`, because their files are in different
directories.

Run `watchy watchman ARGS` for Watchman's command line, such as
`watchy watchman watch-project DIR`. For clients reading `WATCHMAN_SOCK`, start watchy and export
`watchy socket`, which prints only the path:

```bash
watchy start
export WATCHMAN_SOCK="$(watchy socket)"
```

## Make watchy available as `watchman` { #setup }

Invoking watchy as `watchman` uses Watchman's command line. Put it ahead of any existing Watchman
binary on `PATH`:

--8<-- "site/includes/make-available.md"

## Check which daemon answered

```console
$ watchman version
{"buildinfo":"watchy 0.1.0","version":"2026.12.14.00"}
```

`version` gives a Watchman release number for version checks, while `buildinfo` gives watchy's
version. Clients should request capabilities instead:

```json
["version", {"required": ["relative_root"], "optional": ["scm-git"]}]
```

Missing required capabilities return an `error`, and `list-capabilities` lists only what watchy
supports. After an update, a running daemon keeps its old version until `watchy stop`.

## What works differently

- Before a query is answered, watchy itself looks at the paths where the operating system doesn't
  report every change. That can take longer ([queries](../guarantees.md#queries),
  [cost](../guarantees.md#cost)).
- Clients get a complete list after lost events or a restart ([clocks](queries.md#clocks)), and
  files that stop matching have `exists` `false` ([removed](queries.md#removed)).
- Subscriptions can send messages without files ([subscriptions](commands.md#subscriptions)).
- Watchy creates no cookie files in the root, watches mounts below it, and picks the outermost watch
  in `watch-project`.
- Duplicate request keys and unknown trigger fields fail, and non-UTF-8 names are left out of JSON
  with a `warning`.

See `docs/watchman-compatibility.md` in the repository for all differences.

## What isn't supported { #unsupported }

Watchy doesn't support these Watchman features:

--8<-- "docs/watchman-compatibility.md:unsupported"

## Go back to Watchman

1. Delete your `watchman` symlink or `watchman.exe`, or put the old directory first on `PATH`.
2. Unset `WATCHMAN_SOCK` if you set it.
3. Delete triggers you defined in watchy by running `watchy watchman trigger-del DIR NAME`, so
   both daemons don't run them.
4. Run `watchy stop`.
5. Restart your client and check `watchman version`.
