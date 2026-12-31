<!-- SPDX-License-Identifier: MPL-2.0 -->

# Settings

Watchy reads settings from your own configuration file and from each project's `.watchmanconfig`.

## Which file should I change?

| Scope | File | Format | Read by |
| --- | --- | --- | --- |
| All directories (your settings) | `~/.config/watchy/config.toml` | TOML, names with hyphens | Daemon only |
| One project | `.watchmanconfig` in the watched directory | JSON, names with underscores, usually committed | Daemon (in-process library reads ignore rules only) |

In the daemon, a value in the project's file replaces yours, except that both lists of ignored
directories apply together. Neither file filters query results, because each query sets its own
filter.

`watchy root-status` shows a directory's ignored directories and triggers, and shows that each
query reads the whole tree if that is turned on. Run `watchy --json root-status` to see every
setting alongside its `source`.

## User settings { #user }

Where watchy looks for your settings depends on the operating system:

| Operating system | Your settings |
| --- | --- |
| Linux, macOS, illumos | `$XDG_CONFIG_HOME/watchy/config.toml`, or `~/.config/watchy/config.toml` |
| Windows | `%APPDATA%\watchy\config.toml` |
| Windows, as administrator | `%ProgramData%\watchy-<your security ID>\watchy\config.toml` |

You can pick another path with `--config-file`, which the command-line tool passes to any daemon
it starts and to `start-daemon-with`. Pass `--config-file` when something else such as systemd
starts the daemon, because it may not see `XDG_CONFIG_HOME`. The daemon logs which file it read
(and `get-sockname` returns it in `watchy_config`), and every command warns if the daemon uses a
different file than the tool.

A small configuration looks like this:

```toml
idle-timeout = "2days"
settle = "50ms"
```

| Setting | Type | Default | Meaning |
| --- | --- | --- | --- |
| `only-watch-directories-with` | List of names (at least one) | Not set | Only directories with at least one of these files or directories in them can be watched. `watch-project` also looks for these names. |
| `ignore-dirs` | List of relative paths | `[]` | Directories left out of every watched directory; added to each project's `ignore_dirs`. |
| `settle` | Duration string | `"20ms"` | Default settle time before watchy reports changes. |
| `idle-timeout` | Duration string or `"never"` | `"5days"` | How long an idle watch stays active before ending (`"never"` turns this off). |
| `always-crawl` | Boolean | `false` | Makes every normal query read the metadata of every path. |
| `max-open-directories` | Number | Chosen by watchy | Maximum directories kept open on macOS (`0` keeps none open). Accepted on every operating system so you can share one file. |
| `start-daemon-with` | Program path | Not set | Program used to start the daemon instead of running it directly. |

Durations need a unit, for example `"500ms"`, `"90s"`, or `"1h 30min"`. Watchy parses
`config.toml` strictly, so a mistake stops a new daemon from starting and points to the line:

``` { .text .messages }
error: /home/alex/.config/watchy/config.toml:1: `settle` must be a string with a number and a unit, for example `settle = "20ms"`

    settle = 20
```

A running daemon keeps its old settings, and commands still work with a warning.

When `only-watch-directories-with` is set, `watch-project` looks for those exact names in order
instead of `.watchmanconfig`, `.hg`, `.git`, `.jj`, and `.svn`. It checks every directory up to
`/` for each name before moving to the next, and fails if the matching directory also contains
`.nowatchman`. Changing this setting doesn't end existing watches, but a new daemon won't restore
watches it forbids. It isn't a security boundary, because the user can change `config.toml`.

The program in `start-daemon-with` can be a short wrapper script:

```sh
#!/bin/sh
exec systemd-run --user --collect watchy daemon "$@"
```

To apply changes, run `watchy stop` and then `watchy start`. Watches and triggers come back, but
every client receives a complete list once and each trigger runs once for all matching files. If
the disk is full, free space first (see [state file troubleshooting](troubleshooting.md#state)).
Run `watchy doctor` to check whether the running daemon has old settings.

## Project settings { #project }

A project's settings live in `.watchmanconfig` inside the watched directory (the _root_). For
example:

```json
{
  "ignore_dirs": ["web/dist"],
  "settle": 100
}
```

| Setting | Unit / type | Default | Meaning |
| --- | --- | --- | --- |
| `ignore_dirs` | List of relative paths | `[]` | Directories left out of this watch; added to your `ignore-dirs`. |
| `ignore_vcs` | List of directory names | `[".git", ".svn", ".hg", ".jj"]` | Source control directories handled specially at the root (see [Ignored directories](#ignores)). |
| `settle` | Number, ms | Your `settle`, or `20` | Settle time before reporting changes. |
| `idle_reap_age_seconds` | Number, s | Your `idle-timeout`, or `432000` | How long an idle watch stays active before ending (`0` means never). |
| `gc_interval_seconds` | Number, s | `86400` | How often watchy forgets old deleted files (`0` turns this off). |
| `gc_age_seconds` | Number, s | `43200` | How old a deletion must be before watchy forgets it. |
| `content_hash_max_items` | Number | `131072` | Maximum number of content hashes kept per directory. |
| `content_hash_warming` | Boolean | `false` | Hashes changed files in advance. |
| `enforce_unique_subscription_names` | Boolean | `false` | Refuses a second subscription with the same name instead of replacing the first with a warning. |
| `suppress_recrawl_warnings` | Boolean | `false` | Hides the warning after `debug-recrawl`. |
| `watchy_always_crawl` | Boolean | Your `always-crawl`, or `false` | Makes every normal query read the metadata of every path (Watchman doesn't have this setting). |

Watchy ignores unknown settings and `watchy doctor` lists them, which catches typing mistakes such
as `ignore-dirs`. If `.watchmanconfig` isn't a JSON object, is larger than 1 MiB, can't be read, or
has a mistake in `ignore_vcs`, the directory can't be watched, and the error says why. The Rust
library in your own process reads only `ignore_dirs` and `ignore_vcs`.

Watchy reads `.watchmanconfig` only when a watch begins. You can apply a change in two ways:

- Restart the daemon with `watchy stop` and `watchy start`. This keeps triggers if they could be
  saved, but every watched directory and client starts again.
- End the watch and begin it again for that one directory.

!!! warning "Unwatching deletes triggers"

    `watchy unwatch` deletes the directory's triggers. Run `watchy watchman trigger-list .` first
    so you can record them.

To end and recreate the watch, run `watchy unwatch` and then `watchy watch`.

## Ignored directories { #ignores }

An ignored directory isn't watched, so changes inside it are never reported to any client. Only
list directories whose contents no client needs. If a build reads a file there, it can use an old
version. You can check one of your inputs with `watchy path-status PATH`.

Paths start at the watched directory. With `"target"`, watchy ignores `/src/a/target` when
`/src/a` is watched, but not `/src/a/b/target`. Names are compared exactly, even on a volume that
ignores case. An invalid entry in `ignore_dirs` is skipped, and `watchy doctor` reports it.

For source control directories directly in the watched directory, watchy reports entries in
`.git`, `.svn`, and `.hg` (such as `.git/index.lock`), while treating their subdirectories as
_unopened directories_ whose contents it doesn't list or watch. Watchy leaves `.jj` itself
unopened, so nothing inside `.jj` is reported. A repository further down the tree is watched
completely.

A build directory with many short-lived files is a good fit for `ignore_dirs`, so watchy doesn't
forget other deleted files. A query filter is different: it chooses among results while the
directory is still watched, so changes there can still delay subscriptions.

## Reading the whole tree { #crawl }

Setting `always-crawl = true` (all directories) or `"watchy_always_crawl": true` (one project)
makes each normal query run a _crawl_, reading the metadata of every path. This finds changes that
the operating system reports late or not at all, for example on [macOS](platforms.md#macos) or
through a hard link that watchy hasn't seen.

A crawl takes time with the size of the tree. Measured on an M1 Mac mini, reading took about 0.1
seconds for 30,000 files and 1 second for 120,000 files.

!!! limit "What `always-crawl` doesn't fix"

    - Subscriptions and triggers still wait for events and background checks, so this setting
      doesn't help them.
    - A crawl can't see a change that the metadata doesn't show.

In the Rust library, use `SyncMode::Crawl` for a single query.

## Access, commands, and private information { #access }

Each user has their own daemon, running with that user's rights. On Linux, macOS, and illumos, its
directory has mode `0700` and its socket has mode `0600`, so only that user and the superuser can
connect. On Windows, the daemon uses a named pipe that other users can't open, and a daemon
started by an administrator has a separate pipe and separate files.

Watchy runs external commands in these places:

- Trigger commands that a client defined over the socket and that watchy saves in the state file.
- `git` and `jj`, for queries relative to a merge base.
- The program in `start-daemon-with`.

A project's `.watchmanconfig` can't define a command.

Some files stay on disk. The state file holds the paths of watched directories and triggers with
their arguments, and a damaged state file is kept as `state.bad`. The log can contain paths, text
from clients, and trigger output that isn't redirected.

Before sharing command output, note that `watchy root-status` shows trigger commands,
`watchy path-status` shows file names, and `watchy daemon-status` shows paths and settings. In the
Rust library, `watch_file` and `Watchy::new` use no daemon and save nothing.

## Moving from Watchman's global settings { #migration }

Watchy doesn't use settings from `/etc/watchman.json`, `~/.watchman.json`, or the file named by
`WATCHMAN_CONFIG_FILE`. Because earlier versions did, the daemon still checks those locations when
it starts. If one of these files contains settings that watchy used to read, the daemon logs a
message once at startup. If one of them restricted watching with `root_restrict_files` or
`enforce_root_files`, the command that starts the daemon reports that too, until you set
`only-watch-directories-with`.

--8<-- "docs/watchman-compatibility.md:global-settings"
