<!-- SPDX-License-Identifier: MPL-2.0 -->

# Queries, expressions, and fields

A query asks the daemon which files match, or which of them changed since an earlier answer.

## A query and its answer

This query asks which Rust files changed since a clock:

```json
["query", "/home/me/project", {
  "since": "c:1798451057:41327:1:12",
  "expression": ["allof", ["type", "f"], ["suffix", "rs"]],
  "fields": ["name", "exists"]
}]
```

One file did:

```json
{
  "version": "2026.12.14.00",
  "is_fresh_instance": false,
  "clock": "c:1798451057:41327:1:15",
  "files": [
    {"name": "src/lib.rs", "exists": true}
  ],
  "debug": {"cookie_files": []}
}
```

If a query asks for a single field, `files` is a list of values instead of objects.

## Clocks and fresh results { #clocks }

To be written.

## Generators and options { #generators }

Generators choose files before the expression does, or instead of it.

| Generator | Value | Notes |
| --- | --- | --- |
| `since` | A clock, a named cursor `n:name`, a Unix timestamp, or an `scm` object | `subscribe` refuses a timestamp, and triggers ignore `since`. |
| `path` | Strings, or objects such as `{"path": "src", "depth": 1}` | Only has an effect in `query`. |
| `glob` | A list of patterns | Can't be combined with `suffix`. `glob_includedotfiles` and `glob_noescape` change what matches. |
| `suffix` | A string or a list | Can't be combined with `glob`. |

## Expression terms { #terms }

| Term | Meaning |
| --- | --- |
| `allof`, `anyof`, `not` | Boolean combinations of inner expressions. |
| `true`, `false` | Always match or never match. |
| `name`, `iname` | Exact match against a string or list of strings (`basename` by default, or `wholename`). `iname` ignores case. |
| `match`, `imatch` | Wildmatch glob pattern (`basename` or `wholename`), with optional `{"includedotfiles": ..., "noescape": ...}`. `imatch` ignores case. |
| `pcre`, `ipcre` | PCRE2 regular expression (`basename` or `wholename`). Fails the query after 100,000 steps or 8 MiB on one name instead of hanging on catastrophic backtracking. |
| `suffix` | Matches one suffix or a list of suffixes (including multi-dot suffixes such as `tar.gz`). |
| `dirname`, `idirname` | Matches paths below a directory, with an optional `["depth", op, n]` comparison (`eq`, `ne`, `gt`, `ge`, `lt`, `le`). `idirname` ignores case. |
| `type` | File type: `b`, `c`, `d`, `f`, `p`, `l`, or `s` (`D` for illumos doors is refused). |
| `size` | Integer comparison (`eq`, `ne`, `gt`, `ge`, `lt`, `le`) on existing file size in bytes. |
| `empty` | Existing regular files or directories with size 0. |
| `exists` | Whether the path exists now. |
| `since` | Changed (`oclock`, default) or created (`cclock`) after a clock or Unix timestamp, or `mtime` / `ctime` at or after a Unix timestamp. |

## Fields { #fields }

Without `fields`, a query returns `name`, `exists`, `new`, `size`, and `mode`.

| Fields | Meaning |
| --- | --- |
| `name`, `exists`, `new` | Relative path, whether it currently exists (or still matches under P2), and whether it is new since `since`. |
| `size`, `mode`, `uid`, `gid`, `ino`, `dev`, `nlink`, `type` | File metadata (`type` is `?` if metadata couldn't be read). |
| `cclock`, `oclock` | Clocks when the path was created and last observed as changed. |
| `mtime`, `mtime_ms`, `mtime_us`, `mtime_ns`, `mtime_f` | Modification time in seconds, milliseconds, microseconds, nanoseconds, or floating-point seconds. |
| `ctime`, `ctime_ms`, `ctime_us`, `ctime_ns`, `ctime_f` | Change time on Unix, or creation time on Windows (matching Watchman), in all five units. |
| `atime`, `atime_ms`, `atime_us`, `atime_ns`, `atime_f` | Access time, read on demand when the query runs (`null` for deleted files), in all five units. |
| `content.sha1hex`, `symlink_target` | SHA-1 hash of regular file contents, and symlink's target path. |

!!! limit "`ctime` on Windows"

    On Windows, the fields with `ctime` have the time when the file was created, as in Watchman.

## Files that stop matching { #removed }

Say a client asks for files with `["type", "f"]`, and later asks what changed since then. In between,
the file `foo` was replaced with a directory:

```changes
- foo
+ foo/bar.rs
```

watchy reports `foo` with `"exists": false`, so that the client removes it from its list of files.

## Git and jj merge bases { #scm }

To be written.
