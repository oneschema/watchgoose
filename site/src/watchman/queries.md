---
description: "Use clocks, generators, and Git or jj merge bases to list changed files, and handle is_fresh_instance and files that stop matching"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Queries, expressions, and fields

You can query a watched directory tree for all matching files, or only those that changed since an
earlier response. In watchgoose, a watched directory tree is called a _root_.

## Example

This query asks which Rust files changed since an earlier [clock](#clocks):

```json
["query", "/home/alex/project", {
  "since": "c:1798716539:10:16391535007970390780:3",
  "expression": ["allof", ["type", "f"], ["suffix", "rs"]],
  "fields": ["name", "exists"]
}]
```

If a file changed, the daemon responds with:

```json
{
  "clock": "c:1798716539:10:16391535007970390780:4",
  "debug": {"cookie_files": []},
  "files": [{"name": "src/lib.rs", "exists": true}],
  "is_fresh_instance": false,
  "version": "2026.12.14.00"
}
```

Before responding, watchgoose updates its in-memory view of the root (called a _sync_).

Some notes on `files`:

- If you request only one field, `files` is a list of values instead of objects. For example,
  `"fields": ["name"]` returns `"files": ["src/lib.rs"]`.
- Watchgoose never lists the watched root itself in `files`.

## Clocks and complete lists { #clocks }

Each response includes a _clock_, which marks a position in one watch's history. After successfully
processing a response, save the new clock value to move your logical position forward. Watchgoose
can list a file again even if it hasn't changed. If you inspect the disk yourself, see [Architecture
and guarantees](../guarantees.md#disk-clients).

To handle the response, use the following fields:

- **`"is_fresh_instance": false`.** Update your file list. Add or update paths with
  `"exists": true`, and remove paths with `"exists": false`.
- **`"is_fresh_instance": true`.** Replace your file list with `files`. Queries relative to a
  [merge base](#scm) work differently. Watchgoose can return a complete list even when you pass
  `since`, for example after a daemon restart or dropped events.
- **`"is_fresh_instance": true` with `"empty_on_fresh_instance": true`.** Read the directory tree
  yourself, because `files` is left empty.
- **`warning`.** Check what may be missing, for example an
  [unreadable directory](../troubleshooting.md#unreadable) or non-UTF-8 file names.
- **`error`.** Keep your old clock, because the query failed.

To let watchgoose remember your logical position, use a _named cursor_ with `n:`, such as `n:name`,
as `since`. There can be up to 1,024 named cursors per root. Note that you cannot rewind a named
cursor, so if your processing can fail, use a logical clock instead.

In `query`, you can also pass a Unix timestamp as `since`, which includes all changes from that
second.

## Generators and options { #generators }

Before evaluating `expression`, watchgoose selects a starting set of files using one or more
_generators_.

Combining `since` with another generator returns the union of their results. For example, `since`
with `glob` returns all changed files **and** all files matching the glob. To filter changed files,
use `expression` instead.

In [subscriptions](commands.md#subscriptions), watchgoose ignores `path`, `glob`, and `suffix`. In
[triggers](commands.md#triggers), watchgoose refuses them.

| Generator | Value | Notes |
| --- | --- | --- |
| `since` | A clock, named cursor `n:name`, Unix timestamp, or [`scm` object](#scm) | Not allowed in new triggers. Unix timestamps aren't allowed in `subscribe`. |
| `path` | List of strings, or objects like `{"path": "src", "depth": 1}` | Returns all levels by default. To return only direct children of `src`, set `"depth": 0`. |
| `glob` | List of patterns | You can't combine `glob` with `suffix`. To change matching, set `glob_includedotfiles` or `glob_noescape`. |
| `suffix` | String or list of strings | You can't combine `suffix` with `glob`. |

Query options:

| Option | Purpose |
| --- | --- |
| `expression` | Filters the files chosen by the generators. |
| `fields` | Fields to return for each file (default: `name`, `exists`, `new`, `size`, `mode`). |
| `relative_root` | Subdirectory that returned paths and patterns are relative to. |
| `case_sensitive` | Whether name matching is case sensitive (defaults to the root volume's case sensitivity). |
| `sync_timeout` | How long to wait for the sync, in ms (default: 60,000). If the timeout expires, the query fails, though reading file contents can still take longer. To skip the sync and use watchgoose's current view, pass `0`. The response may then be out of date. |
| `settle_period`, `settle_timeout` | Wait until nothing changes for `settle_period` ms, up to `settle_timeout` ms. Pass both together. |
| `empty_on_fresh_instance` | Return an empty `files` list when `is_fresh_instance` is `true`. |
| `omit_changed_files` | Leave out changed files and return only the clock and `is_fresh_instance`. |
| `request_id` | String recorded in the daemon's log. |
| `dedup_results` | Accepted, though watchgoose already lists each path once. |
| `bench`, `lock_timeout`, `fail_if_no_saved_state`, `always_include_directories`, `scope_fresh_instance_threshold` | Accepted for Watchman compatibility, with no effect. |

## Expression terms { #terms }

In the table below:

- `SCOPE` is `"basename"` for the last path component, or `"wholename"` for the whole path. It
  defaults to `"basename"`.
- `OP` is a numeric comparison: `eq`, `ne`, `gt`, `ge`, `lt`, or `le`.

To ignore case in name matching, set `case_sensitive` to `false`. The `suffix`, `iname`, `imatch`,
`ipcre`, and `idirname` terms are always case-insensitive.

| Group | Form | Example | Meaning |
| --- | --- | --- | --- |
| Logic | `["allof", E, ...]` | `["allof", ["type", "f"], ["suffix", "rs"]]` | Matches if every inner expression matches. |
| Logic | `["anyof", E, ...]` | `["anyof", ["suffix", "c"], ["suffix", "h"]]` | Matches if any inner expression matches. |
| Logic | `["not", E]` | `["not", ["type", "d"]]` | Matches if the inner expression doesn't match. |
| Logic | `"true"` | `"true"` | Always matches. |
| Logic | `"false"` | `"false"` | Never matches. |
| Names | `["name", NAME or [NAMES], SCOPE]` | `["name", ["lib.rs", "main.rs"]]` | Matches an exact name or list of names. |
| Names | `["iname", NAME or [NAMES], SCOPE]` | `["iname", "lib.rs", "basename"]` | Like `name`, ignoring case. |
| Names | `["match", GLOB, SCOPE, OPTIONS]` | `["match", "src/*.rs", "wholename", {"includedotfiles": true, "noescape": true}]` | Matches a wildmatch glob, where `*` doesn't cross `/` and `**` does. To match dotfiles, set `includedotfiles` to `true`. To treat a backslash as an ordinary character, set `noescape` to `true`. If you pass `OPTIONS`, you must also pass `SCOPE`. |
| Names | `["imatch", GLOB, SCOPE, OPTIONS]` | `["imatch", "**/*.rs", "wholename"]` | Like `match`, ignoring case. |
| Names | `["pcre", REGEX, SCOPE]` | `["pcre", "^src/.*\\.rs$", "wholename"]` | Matches a PCRE2 regular expression. The query fails if matching a name exceeds 100,000 steps or 8 MiB of memory. |
| Names | `["ipcre", REGEX, SCOPE]` | `["ipcre", "lib\\.rs$"]` | Like `pcre`, ignoring case. |
| Names | `["suffix", SUFFIX or [SUFFIXES]]` | `["suffix", ["c", "h"]]` | Matches one or more suffixes, ignoring case (including multi-dot suffixes like `tar.gz`). |
| Names | `["dirname", DIR, ["depth", OP, N]]` | `["dirname", "src", ["depth", "eq", 0]]` | Matches paths under `DIR`. With the optional depth filter, `0` means directly in `DIR` and `1` means one level deeper. |
| Names | `["idirname", DIR, ["depth", OP, N]]` | `["idirname", "src"]` | Like `dirname`, ignoring case. |
| Metadata | `["type", TYPE]` | `["type", "f"]` | Matches the file type: `f` (regular file), `d` (directory), `l` (symlink), `b` (block device), `c` (character device), `p` (FIFO), `s` (socket), or `D` (door, on illumos). |
| Metadata | `["size", OP, N]` | `["size", "gt", 0]` | Compares the reported size in bytes of existing paths, including directories. |
| Metadata | `"empty"` | `"empty"` | Matches existing regular files or directories with size 0. |
| Metadata | `"exists"` | `"exists"` | Matches paths that currently exist. |
| Time | `["since", CLOCK or TIMESTAMP, "oclock" or "cclock"]` or `["since", TIMESTAMP, "mtime" or "ctime"]` | `["since", 1798716539, "mtime"]` | Matches files changed after a clock or Unix timestamp by default (or with `oclock`). To match files created after a clock or Unix timestamp, pass `cclock`. To match files with `mtime` or `ctime` at or after a Unix timestamp, pass `mtime` or `ctime`. Named cursors and `scm` objects aren't allowed. |

## Fields { #fields }

| Group | Fields | Meaning |
| --- | --- | --- |
| Identity | `name`, `exists`, `new` | The relative path, whether it currently exists, and whether it's new since `since`. For a path that stopped matching, `exists` is also `false`. |
| Metadata | `size`, `mode`, `uid`, `gid`, `ino`, `dev`, `nlink`, `type` | File metadata, with `size` in bytes. If a path is unreadable, `type` is `?` and the other fields are `null`. |
| Clocks | `cclock`, `oclock` | `cclock` is the clock when the path was created, and `oclock` is the clock when it was last observed as changed. |
| Modification time | `mtime`, `mtime_ms`, `mtime_us`, `mtime_ns`, `mtime_f` | Modification time in seconds, milliseconds, microseconds, nanoseconds, or floating-point seconds. |
| Change time | `ctime`, `ctime_ms`, `ctime_us`, `ctime_ns`, `ctime_f` | Change time in the same five units (see below for Windows). |
| Access time | `atime`, `atime_ms`, `atime_us`, `atime_ns`, `atime_f` | Access time in the same five units, read on demand (`null` for deleted files). |
| Contents and symlinks | `content.sha1hex`, `symlink_target` | `content.sha1hex` is a regular file's SHA-1 hash, `null` for symlinks and directories, or an object with an `error` field if the file is unreadable or changing. `symlink_target` is a symlink's target path, or `null` for non-symlinks. |

!!! limit "`ctime` on Windows"

    On Windows, `ctime` fields hold creation time, matching Watchman.

## Files that stop matching { #removed }

Say you track regular files with `["type", "f"]` and `foo` becomes a directory:

```diff
- foo
+ foo/bar.rs
```

Watchgoose reports `foo` with `"exists": false` so you know to remove it from your list. Watchgoose
can also report `"exists": false` for a path that wasn't in your list.

Watchgoose omits paths that stopped matching in these cases:

- You didn't request the `exists` field.
- Your expression includes the `exists` term.
- You are using a trigger.
- You combined `since` with `glob`, `path`, or `suffix`.

## Git and jj merge bases { #scm }

Suppose your branch adds `src/new.rs` on top of `main`, and you query for files changed since their
merge base:

```json
["query", "/home/alex/project", {
  "since": {"scm": {"mergebase-with": "main"}},
  "expression": ["type", "f"],
  "fields": ["name", "exists"]
}]
```

Watchgoose responds with:

```json
{
  "clock": {
    "clock": "c:1798716574:19:16457822333015053823:3",
    "scm": {
      "mergebase": "e2abf761b00279acea3297e1f2f06c4d8d1cb12b",
      "mergebase-with": "main"
    }
  },
  "debug": {"cookie_files": []},
  "files": [{"name": "src/new.rs", "exists": true}],
  "is_fresh_instance": true,
  "version": "2026.12.14.00"
}
```

Here `is_fresh_instance` is `true`, even though `files` lists only changes since the merge base.
For your next query, pass the whole `clock` object as `since`. If `src/main.rs` changes next, the
response has the same `mergebase`, only `src/main.rs` in `files`, and `"is_fresh_instance": false`.

To handle the response, follow these steps in order:

--8<-- "docs/watchman-compatibility.md:merge-base-answers"

| `mergebase` in the response | Valid clock | Missing or unknown clock |
| --- | --- | --- |
| You didn't send a `mergebase`, or the response has a different one | Apply `files` to the tree of the commit in the response. | Apply `files` to the tree of the commit in the response. |
| The response has the same `mergebase` | Update your list. | Replace your list. |

Some notes:

- In a Git repository, `mergebase-with` can be any commit that `git rev-parse` recognizes.
- In a jj repository, `mergebase-with` can be any revset that stands for one commit, such as `main`
  or `trunk()`. Names that jj doesn't know, such as `origin/main`, are looked up with Git. Fetch
  with `jj git fetch`, because jj doesn't notice a plain `git fetch` until you run a jj command.
- To get the working copy, apply the files from a response with a new merge base to the tree of that
  commit. Ignored untracked files are left out. This is exact unless the ignore rules or Git's index
  change at the same time.
- The daemon runs `git` and `jj` from its `PATH`. If resolving the merge base fails, a `query`
  returns an error, while an existing subscription keeps the previous merge base and includes a
  `warning`.
- In a subscription, watchgoose checks for a new merge base only when something in the root changes,
  so a `git push` alone isn't noticed until a later change. In a `query`, watchgoose always checks.
- If Git converts line endings, every converted file is listed, even if you haven't changed it. To
  avoid this, turn off the conversion with `git config core.autocrlf false`, and check out the files
  again. Files that are converted because of `.gitattributes`, and files in Git LFS, are still
  listed.
- Watchgoose lists new and deleted directories as well as files. To list only files, add
  `["type", "f"]` to your expression.
- Mercurial and Sapling aren't supported.
