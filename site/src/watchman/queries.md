<!-- SPDX-License-Identifier: MPL-2.0 -->

# Queries, expressions, and fields

A query asks the daemon which files match, or which changed since an earlier answer.

## A query and its answer

This query asks which Rust files changed since a clock:

```json
["query", "/home/alex/project", {
  "since": "c:1798716539:10:16391535007970390780:3",
  "expression": ["allof", ["type", "f"], ["suffix", "rs"]],
  "fields": ["name", "exists"]
}]
```

One file did:

```json
{
  "clock": "c:1798716539:10:16391535007970390780:4",
  "debug": {"cookie_files": []},
  "files": [{"name": "src/lib.rs", "exists": true}],
  "is_fresh_instance": false,
  "version": "2026.12.14.00"
}
```

Before answering, watchy brings its view up to date (a _sync_). With one field, `files` is a list
of values: `"fields": ["name"]` gives `"files": ["src/lib.rs"]`. Without `fields`, watchy returns
`name`, `exists`, `new`, `size`, and `mode`. The root is never listed.

## Clocks and fresh results { #clocks }

A _clock_ marks a position in one watch's history, not a time. Save it only after handling the
answer. Files can be listed again without changing. If you inspect the disk yourself, see
[How watchy works and what it guarantees](../guarantees.md#disk-clients).

| In the answer | What to do |
| --- | --- |
| `"is_fresh_instance": false` | Update your list. Add or update paths with `"exists": true`, and remove paths with `"exists": false`. |
| `"is_fresh_instance": true` | Replace your list. This happens without `since`, after a daemon restart or new watch, after the system lost events, and when watchy has forgotten deleted files since your clock. Watchy remembers at least 10,000 deleted files (or as many as there are files), and once a day forgets those older than 12 hours. |
| `"is_fresh_instance": true` with `"empty_on_fresh_instance": true` | Read the tree yourself. `files` is empty here, which doesn't mean the root has no files. |
| `warning` | Check what may be missing, for example an [unreadable directory](../troubleshooting.md#unreadable) or names that aren't UTF-8. |
| `error` | Keep your old clock, because there is no answer. |

A named cursor (`n:name`, up to 1,024 per root) lets the daemon remember the clock, but it moves
when the daemon answers even if you never get the answer. Unix timestamps work in `query` too,
though they are less exact because the answer includes the whole second.

## Generators and options { #generators }

Generators pick files before `expression` runs. They form a union with `since`: `since` and `glob`
together return all changed files **and** all glob matches, so you can't keep a list current that
way. Use `expression` to restrict changes. [Subscriptions](commands.md#subscriptions) ignore
`path`, `glob`, and `suffix`, and [triggers](commands.md#triggers) refuse them.

| Generator | Value | Notes |
| --- | --- | --- |
| `since` | A clock, named cursor `n:name`, Unix timestamp, or `scm` object | `subscribe` refuses a timestamp, and watchy refuses a new trigger definition with `since`. |
| `path` | A list of strings, or objects such as `{"path": "src", "depth": 1}` | Without `depth`, `path` returns all levels. `"depth": 0` returns only what is directly in `src`. |
| `glob` | A list of patterns | Can't be combined with `suffix`. `glob_includedotfiles` and `glob_noescape` change what matches. |
| `suffix` | A string or a list of strings | Can't be combined with `glob`. |

Options control the query:

| Option | Purpose |
| --- | --- |
| `expression` | Filters the files chosen by the generators. |
| `fields` | Field names to return for each file (default: `name`, `exists`, `new`, `size`, `mode`). |
| `relative_root` | Subdirectory inside the root where returned paths and patterns start. |
| `case_sensitive` | Whether name matching is case sensitive (default: matches the root's volume). |
| `sync_timeout` | Sync timeout in ms (default 60,000). `0` answers from what watchy knows without looking, so the answer can be out of date, except that the first read of the tree still happens. When the timeout expires, the query fails with an error, though reading file contents can take longer. |
| `settle_period`, `settle_timeout` | Wait until nothing has changed for `settle_period` ms, up to `settle_timeout` ms. Pass both together. |
| `empty_on_fresh_instance` | Return an empty `files` list when `is_fresh_instance` is `true`. |
| `omit_changed_files` | Leave out changed files, returning only the clock and freshness. |
| `request_id` | A string recorded in the daemon's log. |
| `dedup_results` | Accepted, though each path is listed once anyway. |
| `bench`, `lock_timeout`, `fail_if_no_saved_state`, `always_include_directories`, `scope_fresh_instance_threshold` | Accepted without effect. |

## Expression terms { #terms }

Here `SCOPE` is optional (`"basename"` by default, or `"wholename"`), and `OP` is `eq`, `ne`, `gt`,
`ge`, `lt`, or `le`. Name terms follow `case_sensitive`, while `suffix` and the `i` terms always
ignore case.

| Group | Form | Example | Meaning |
| --- | --- | --- | --- |
| Logic | `["allof", E, ...]` | `["allof", ["type", "f"], ["suffix", "rs"]]` | Matches if every inner expression matches. |
| Logic | `["anyof", E, ...]` | `["anyof", ["suffix", "c"], ["suffix", "h"]]` | Matches if any inner expression matches. |
| Logic | `["not", E]` | `["not", ["type", "d"]]` | Matches if the inner expression doesn't match. |
| Logic | `"true"` | `"true"` | Always matches. |
| Logic | `"false"` | `"false"` | Never matches. |
| Names | `["name", NAME or [NAMES], SCOPE]` | `["name", ["lib.rs", "main.rs"]]` | Exact match against a name or list of names. |
| Names | `["iname", NAME or [NAMES], SCOPE]` | `["iname", "lib.rs", "basename"]` | Like `name`, ignoring case. |
| Names | `["match", GLOB, SCOPE, OPTIONS]` | `["match", "src/*.rs", "wholename", {"includedotfiles": true, "noescape": true}]` | Wildmatch glob (`*` doesn't cross `/` and `**` does). Dotfiles match only with `includedotfiles`, and with `noescape` a backslash is an ordinary character. `SCOPE` is required before `OPTIONS`. |
| Names | `["imatch", GLOB, SCOPE, OPTIONS]` | `["imatch", "**/*.rs", "wholename"]` | Like `match`, ignoring case. |
| Names | `["pcre", REGEX, SCOPE]` | `["pcre", "^src/.*\\.rs$", "wholename"]` | PCRE2 regular expression. Gives up after 100,000 steps or 8 MiB per name, failing the query. |
| Names | `["ipcre", REGEX, SCOPE]` | `["ipcre", "lib\\.rs$"]` | Like `pcre`, ignoring case. |
| Names | `["suffix", SUFFIX or [SUFFIXES]]` | `["suffix", ["c", "h"]]` | Matches one or more suffixes (including multi-dot ones such as `tar.gz`), ignoring case. |
| Names | `["dirname", DIR, ["depth", OP, N]]` | `["dirname", "src", ["depth", "eq", 0]]` | Matches paths below `DIR`. Optional depth: `0` is directly in `DIR`, and `1` is one directory further down. |
| Names | `["idirname", DIR, ["depth", OP, N]]` | `["idirname", "src"]` | Like `dirname`, ignoring case. |
| Metadata | `["type", TYPE]` | `["type", "f"]` | File type: `f` file, `d` directory, `l` symlink, `b` block device, `c` character device, `p` FIFO, or `s` socket (`D` for illumos doors is refused). |
| Metadata | `["size", OP, N]` | `["size", "gt", 0]` | Compares size in bytes for existing paths, including directories (their size as the system reports it). |
| Metadata | `"empty"` | `"empty"` | Existing regular files or directories with size 0. |
| Metadata | `"exists"` | `"exists"` | Whether the path exists now. |
| Time | `["since", CLOCK or TIMESTAMP, "oclock" or "cclock"]` or `["since", TIMESTAMP, "mtime" or "ctime"]` | `["since", 1798716539, "mtime"]` | Changed (`oclock`, default) or created (`cclock`) after a clock or Unix timestamp, or `mtime` or `ctime` at or after a Unix timestamp. Named cursors and `scm` aren't allowed. |

## Fields { #fields }

| Group | Fields | Meaning |
| --- | --- | --- |
| Identity | `name`, `exists`, `new` | Relative path, whether it currently exists (`exists` is also `false` for a path that no longer matches), and whether it is new since `since`. |
| Metadata | `size`, `mode`, `uid`, `gid`, `ino`, `dev`, `nlink`, `type` | File metadata (`size` is in bytes). If metadata couldn't be read, `type` is `?` and the other metadata fields are `null`. |
| Clocks | `cclock`, `oclock` | Clocks when the path was created and last observed as changed. |
| Modification time | `mtime`, `mtime_ms`, `mtime_us`, `mtime_ns`, `mtime_f` | Modification time in seconds, milliseconds, microseconds, nanoseconds, or floating-point seconds. |
| Change time | `ctime`, `ctime_ms`, `ctime_us`, `ctime_ns`, `ctime_f` | Change time, in all five units (see below for Windows). |
| Access time | `atime`, `atime_ms`, `atime_us`, `atime_ns`, `atime_f` | Access time, read on demand when the query runs (`null` for deleted files), in all five units. |
| Contents and symlinks | `content.sha1hex`, `symlink_target` | SHA-1 hash of a regular file's contents (`null` for symlinks and directories, and an object with `error` if the file keeps changing or can't be read), and the symlink's target path (`null` for everything that isn't a symlink). |

!!! limit "`ctime` on Windows"

    On Windows, `ctime` fields hold creation time, matching Watchman.

## Files that stop matching { #removed }

Say you track regular files with `["type", "f"]` and `foo` becomes a directory:

```changes
- foo
+ foo/bar.rs
```

Watchy reports `foo` with `"exists": false` so you remove it. With
`["allof", ["type", "f"], ["suffix", "rs"]]`, replacing `src/lib.rs` with a directory returns
`{"name": "src/lib.rs", "exists": false}`. You can also get `"exists": false` for a path you never
had.

Four cases are exceptions:

- **No `exists` field.** You couldn't tell these from matches, so watchy omits them.
- **An `exists` term.** The expression already chooses existing or missing paths.
- **Triggers.** Triggers receive only matching files.
- **`since` with `glob`, `path`, or `suffix`.** The answer mixes changes with all chosen files, so
  it can't keep a list current.

## Git and jj merge bases { #scm }

The newest commit shared by the working copy and another branch is their _merge base_. On `feature`,
with one commit adding `src/new.rs` on top of `main`:

```json
["query", "/home/alex/project", {
  "since": {"scm": {"mergebase-with": "main"}},
  "expression": ["type", "f"],
  "fields": ["name", "exists"]
}]
```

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

Here `is_fresh_instance` is `true`, although `files` isn't a complete list. Send the whole `clock`
object as your next `since`. Changing `src/main.rs` then returns the same `mergebase`, only
`src/main.rs`, and `"is_fresh_instance": false`.

**Follow these three steps in order:**

--8<-- "docs/watchman-compatibility.md:merge-base-answers"

| `mergebase` in the answer | Valid clock | Missing or unknown clock |
| --- | --- | --- |
| No `mergebase` sent, or another one came back | Apply `files` to the tree of the commit in the answer. | Apply `files` to the tree of the commit in the answer. |
| The same `mergebase` | Change your list. | Replace your list. |

- `mergebase-with` takes any `git rev-parse` commit, and in jj also a one-commit revset
  (`main@origin`, `trunk()`). In a repository with both `.git` and `.jj`, Git looks up the name
  first, and only names that Git doesn't know go to jj. For example, `@` means Git's `HEAD` there.
- The daemon runs `git` and `jj` on its `PATH`. On failure, a `query` fails (for example,
  ``no commit is called `nope` in this repository``), while an established subscription keeps the
  last merge base with a `warning`.
- Subscriptions check for a new merge base only when the root changes, so a `git push` alone is
  seen later, while a `query` always checks.
- Files that Git LFS or line-ending conversion changes are always listed, even if nobody changed
  them.
- New and deleted directories are listed as well as files, so use `["type", "f"]` for files only.
- Mercurial and Sapling aren't supported.
