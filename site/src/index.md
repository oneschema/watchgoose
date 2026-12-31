---
template: home.html
title: watchy
hide:
    - navigation
    - toc
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# What changed since I last asked?

Watchy watches a directory tree and answers this question. It's a Rust library that can run
entirely in your process, and a daemon that speaks [Watchman's](watchman/index.md) protocol.

Use watchy to:

- let `jj status` [ask which files changed](jj.md) instead of looking at every file,
- [reload a settings file or follow a tree](rust.md) from Rust,
- run an existing [Watchman client](watchman/index.md) against another daemon, or
- find out [why a build used an old file](troubleshooting.md#stale).

```scale
9 asked Your program lists 650 files.
35 changed watchy/src/lib.rs
38 added watchy/src/scan.rs
39 removed watchy/src/subscription.rs
39 asked It asks again, and gets three.
```

Let's say your program watches `src` and reads everything in it once:

```rust
let watchy = Watchy::new();
let root = watchy.watch("src").await?;
let first = root.query(Query::default()).await?;
```

Then you save `src/lib.rs`. The next result can tell the program that `lib.rs` changed:

```rust
let later = root.since(first.clock).await?;
```

[Watch files from Rust](rust.md#ask-what-changed) has the full program.

[Use with jj](jj.md){ .md-button .md-button--primary }
[Use from Rust](rust.md){ .md-button }
[Install watchy](start.md){ .md-button }
[Can I replace Watchman?](watchman/index.md){ .md-button }

## Which clients work

--8<-- "site/includes/tested-clients.md"

Watchy is new, while Watchman has been used on very large repositories for years. Watchy lacks
saved states and queries relative to a Mercurial commit. See
[What isn't supported](watchman/index.md#unsupported).

## Where it runs

| System | State |
| --- | --- |
| Linux | *Works.*{ .yes } |
| macOS | *Works.*{ .yes } A query can miss a late event or a write to a file that is still held open. See the [limits on macOS](platforms.md#macos). |
| illumos | *Works.*{ .yes } |
| Windows | *Not finished.*{ .partly } All commands work, but it hasn't been used much yet, and FAT32 and exFAT can't be watched. |

## Files with several names

If a file has several hard links, Linux only reports a write under the name that the program used.
Before answering a normal query, watchy looks at files it knows have several links so the answer
lists every name.

If a file later gets another name outside the watched directory, or in a directory that watchy
skips, watchy can miss writes through that name indefinitely. See
[what a query guarantees](guarantees.md#queries), [what it costs](guarantees.md#cost), and
[known limits](guarantees.md#limits).

## Go on

- [Find and fix problems](troubleshooting.md)
- [How watchy works and what it guarantees](guarantees.md)

Watchy is licensed under the Mozilla Public License 2.0 (MPL 2.0) and has no release yet.
