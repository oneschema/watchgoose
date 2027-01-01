---
description: "User config.toml and project .watchmanconfig options, ignored directories, full-tree crawls, permissions, and migrating from Watchman"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Settings

Watchgoose reads settings from your configuration file and from each project's `.watchmanconfig`.

## Configuration files

| Scope | File | Format | Read by |
| --- | --- | --- | --- |
| All directories | `config.toml` in your [configuration directory](#user) | TOML, hyphens in names | Daemon only |
| One project | `.watchmanconfig` in the watched directory | JSON, underscores in names | Daemon (the Rust library reads only ignore rules) |

Each watched directory is called a _root_. If a setting appears in both files, watchgoose uses the
value from `.watchmanconfig`. The exception is ignored directories, where watchgoose combines both
lists.

To see the settings in effect for a directory, run `watchgoose root-status`. To include every
setting and its `source` field, run `watchgoose --json root-status`.

## User settings { #user }

Watchgoose looks for your configuration file in these locations:

| Operating system | Path |
| --- | --- |
| Linux, macOS, illumos | `$XDG_CONFIG_HOME/watchgoose/config.toml`, or `~/.config/watchgoose/config.toml` |
| Windows | `%APPDATA%\watchgoose\config.toml`, or `~/.config/watchgoose/config.toml` if that file doesn't exist |
| Windows, as administrator | `%ProgramData%\watchgoose-<your security ID>\watchgoose\config.toml` |

To use a different configuration file, pass `--config-file` to `watchgoose start`. To record the
path in an installed service, pass `--config-file` to `watchgoose install`. If you run
`watchgoose start --foreground` under your own service manager, pass `--config-file` explicitly,
because the service manager may not see `XDG_CONFIG_HOME`.

To see which file the daemon read, look in its log or check the `watchgoose_config` field in the
`get-sockname` response.

For example:

```toml
idle-timeout = "2days"
settle = "50ms"
```

| Setting | Type | Default | Meaning |
| --- | --- | --- | --- |
| `only-watch-directories-with` | List of names (at least one) | Not set | Watchgoose watches only directories that contain at least one of these files or directories. The `watch-project` command also looks for them. |
| `ignore-dirs` | List of relative paths | `[]` | Directories to ignore in every watched directory, combined with each project's `ignore_dirs`. |
| `settle` | Duration string | `"20ms"` | Default settle time before watchgoose reports changes. |
| `idle-timeout` | Duration string or `"never"` | `"5days"` | Watchgoose stops watching a root that has been unused for this long. A root with a subscription or a trigger is in use. To turn this off, set it to `"never"`. |
| `full-crawls` | `"refuse"`, `"allow-nested"`, or `"allow"` | `"refuse"` | Whether to watch directories on file systems that don't report every change (see [File systems that need full crawls](platforms.md#full-crawls)). |
| `always-crawl` | Boolean | `false` | If `true`, watchgoose reads the metadata of every path on every normal query (see [Full-tree crawls](#crawl)). |
| `max-open-directories` | Number | Chosen by watchgoose | Maximum number of directories watchgoose keeps open on macOS. To keep no directories open, set this to `0`. Because only macOS keeps directories open this way, watchgoose accepts this setting without error on other operating systems, where it has no effect. |

Durations need a unit, for example `"500ms"`, `"90s"`, or `"1h 30min"`. If `config.toml` has an
error, a new daemon won't start:

``` { .output .messages }
site/outputs/settings-error.ansi
```

If a daemon is already running, it keeps its old settings, and `watchgoose` commands still work with
a warning.

If you set `only-watch-directories-with`:

- The `watch-project` command searches for those exact names in order instead of `.watchmanconfig`,
  `.hg`, `.git`, `.jj`, and `.svn`. For each name, it checks every directory up to `/` before
  trying the next name, and fails if the matching directory contains `.nowatchman`.
- After a restart, watchgoose doesn't restore watches that don't match the new list.
- This setting isn't a security boundary, because the user can change `config.toml`.

The values for `full-crawls` are:

- `"refuse"`: the root and all directories below it must be on file systems that report every
  change. This is the default.
- `"allow-nested"`: directories below the root may be on file systems that don't report every
  change, but the root itself can't.
- `"allow"`: both the root and directories below it may be on file systems that don't report every
  change.

To apply changes, run `watchgoose stop` and `watchgoose start`. Watches and triggers are restored,
but clients receive a complete list of matching files once, and each trigger runs once for all
matching files. If the disk is full, free space before restarting (see [state file
troubleshooting](troubleshooting.md#state)). To check whether the daemon is using old settings, run
`watchgoose doctor`.

## Project settings { #project }

Put project settings in `.watchmanconfig` inside the watched directory. For example:

```json
{
  "ignore_dirs": ["web/dist"],
  "settle": 100
}
```

| Setting | Unit / type | Default | Meaning |
| --- | --- | --- | --- |
| `ignore_dirs` | List of relative paths | `[]` | Directories to ignore in this watch, combined with your `ignore-dirs`. |
| `ignore_vcs` | List of directory names | `[".git", ".svn", ".hg", ".jj"]` | Source control directories handled specially at the root (see [Ignored directories](#ignores)). |
| `settle` | Number, ms | Your `settle`, or `20` | Settle time before watchgoose reports changes. |
| `idle_reap_age_seconds` | Number, s | Your `idle-timeout`, or `432000` | Watchgoose stops watching this root when it has been unused for this long. To turn this off, set this to `0`. |
| `gc_interval_seconds` | Number, s | `86400` | How often watchgoose forgets old deleted files. To turn this off, set this to `0`. |
| `gc_age_seconds` | Number, s | `43200` | How old a deletion must be before watchgoose forgets it. |
| `content_hash_max_items` | Number | `131072` | Maximum number of content hashes kept per directory. |
| `content_hash_warming` | Boolean | `false` | If `true`, watchgoose hashes changed files in advance. |
| `enforce_unique_subscription_names` | Boolean | `false` | If `true`, watchgoose rejects a second subscription with the same name instead of replacing the first. |
| `suppress_recrawl_warnings` | Boolean | `false` | If `true`, watchgoose hides the warning after `debug-recrawl`. |
| `watchgoose_always_crawl` | Boolean | Your `always-crawl`, or `false` | If `true`, watchgoose reads the metadata of every path on every normal query (see [Full-tree crawls](#crawl)). Watchman doesn't have this setting. |

Watchgoose ignores unknown settings in `.watchmanconfig`. To check for typos such as `ignore-dirs`,
run `watchgoose doctor`. If the file can't be read, isn't a JSON object, exceeds 1 MiB, or has an
invalid `ignore_vcs`, watchgoose won't watch the directory.

The Rust library reads only `ignore_dirs` and `ignore_vcs`.

Changes to `.watchmanconfig` take effect when a watch starts. To apply a change, do one of the
following:

- Restart the daemon with `watchgoose stop` and `watchgoose start`. This restarts every watch and
  keeps your triggers, unless `watchgoose stop` warns that it couldn't save them.
- Recreate the watch for that directory with `watchgoose unwatch` and `watchgoose watch`.

!!! warning "Unwatching deletes triggers"

    Running `watchgoose unwatch` deletes the directory's triggers. To save a list of them first, run
    `watchgoose watchman trigger-list .`.

## Ignored directories { #ignores }

To ignore a directory, such as the output of a build:

1. Make sure no client needs the directory. Watchgoose never reports changes in ignored directories,
   so a build that reads them can use old files.
2. Add the directory to `ignore_dirs` in the project's [`.watchmanconfig`](#project). To ignore it
   across all watched roots, add it to `ignore-dirs` in your [user settings](#user) instead.
3. To apply the change, restart watchgoose with `watchgoose stop` and `watchgoose start`.
4. Run `watchgoose path-status PATH` for a file in the directory, which should say that it's
   ignored, and for a file that your clients need.

Paths in `ignore-dirs` and `ignore_dirs` are relative to the root, and watchgoose matches them
case-sensitively even on a case-insensitive volume. For example, if `/src/a` is watched and you
list `"target"`, watchgoose ignores `/src/a/target`, not `/src/a/b/target`. Watchgoose skips invalid
entries in `ignore_dirs`, and `watchgoose doctor` reports them.

Source control directories at the root have special handling:

- For `.git`, `.svn`, and `.hg`, watchgoose reports entries directly inside them, such as
  `.git/index.lock`, but doesn't watch their subdirectories.
- For `.jj`, watchgoose doesn't open the directory, so nothing inside it is reported.
- This only applies at the root. In a nested repository, watchgoose reports every change, including
  those inside `.git` and `.jj`.

Put build directories with many short-lived files in `ignore_dirs` so they don't crowd out other
deleted files watchgoose remembers. If you filter a build directory out in a query instead of adding
it to `ignore_dirs`, watchgoose still watches the directory, so changes inside it can still delay
subscriptions.

### Submodules { #submodules }

To make a watch smaller in a jj repository with large Git submodules, add the submodule directories
to `ignore_dirs`. Watchgoose watches submodules like any other directory. Since jj never inspects
files in submodules recorded in the current commit, ignoring them doesn't change `jj status`. Every
client of the same watch shares the [ignored directories](#ignores), so make sure no other client,
such as a build tool, needs those files.

1. At the repository root, list the submodule paths:

   ```bash
   git config -f .gitmodules --get-regexp path
   ```

2. Before creating `.watchmanconfig`, add it to `info/exclude` so Git and jj keep it local. Both
   tools read `info/exclude`, and adding it first prevents jj from tracking the new file
   automatically.

   - At the root of a Git or colocated jj repository:

     ```bash
     echo '/.watchmanconfig' >> "$(git rev-parse --git-path info/exclude)"
     ```

   - In a jj repository without a `.git` directory:

     ```bash
     echo '/.watchmanconfig' >> "$(jj git root)/info/exclude"
     ```

3. Create `.watchmanconfig` at the repository root with the submodules to ignore. For example, in a
   checkout of `rust-lang/rust`, `src/llvm-project` and `src/gcc` have most of the files:

   ```json
   {"ignore_dirs": ["src/llvm-project", "src/gcc"]}
   ```

4. To apply the setting, [watch the directory again](#project).

If the repository already has a checked-in `.watchmanconfig`, editing it locally shows up as a
modification. Add the directories to `ignore-dirs` in your [user settings](#user) instead. That
setting applies across all watched roots.

## Full-tree crawls { #crawl }

Sometimes the operating system reports a change late or not at all, for example on
[macOS](platforms.md#macos) or when a file changes through a hard link watchgoose hasn't seen. To
include those changes in every normal query, watchgoose can read the metadata of every path in the
directory tree, which is called a _crawl_. To turn this on for all directories, set
`always-crawl = true` in `config.toml`. For a single project, set `"watchgoose_always_crawl": true`
in `.watchmanconfig`.

For examples of how long a crawl takes, see [Query performance](guarantees.md#cost).

!!! limit "Limits of `always-crawl`"

    - Subscriptions and triggers still wait for file system events and background checks, so
      `always-crawl` doesn't apply to them.
    - A crawl can't detect a change that doesn't show up in the file's metadata.

To run a crawl for a single query in the Rust library, use `SyncMode::Crawl`.

## Security and permissions { #access }

Each user runs their own daemon with their own permissions. Other users can't connect to it:

- On Linux, macOS, and illumos, the daemon directory has mode `0700` and the socket has mode
  `0600`. Only that user and the superuser can connect.
- On Windows, other users can't open the daemon's named pipe. A daemon started by an administrator
  uses a separate pipe and files.

The only external commands the daemon runs are:

- Triggers defined by a client over the socket.
- `git` and `jj`, for queries relative to a merge base.

You can't define commands in `.watchmanconfig`.

Watchgoose writes these files to disk:

- The state file stores watched paths, triggers, and their arguments. A damaged state file may
  remain as `state.bad`.
- The log can contain paths, client text, and unredirected trigger output.

Before sharing command output, check what it includes: `watchgoose root-status` shows trigger
commands, `watchgoose path-status` shows file names, and `watchgoose daemon-status` shows paths and
settings.

In the Rust library, `watch_file` and `Gander::new` don't use a daemon or write files to disk.

## Migrating from Watchman global settings { #migration }

Watchgoose doesn't use Watchman's system-level or user-level settings. To keep a setting, add its
equivalent to `config.toml`:

--8<-- "docs/watchman-compatibility.md:global-settings"
