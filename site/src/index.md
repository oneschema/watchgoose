---
template: home.html
title: watchy
hide:
    - navigation
    - toc
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# What changed since I last asked?

watchy watches a directory tree, and answers this question. It is a Rust library that can run
entirely in your process, and a daemon that speaks [Watchman's](watchman/index.md) protocol.

```scale
9 asked Your program lists 650 files.
35 changed watchy/src/lib.rs
38 added watchy/src/scan.rs
39 removed watchy/src/subscription.rs
39 asked It asks again, and gets three.
```

Let's say your program watches `src`, and reads everything in it once:

```rust
let watchy = Watchy::new();
let root = watchy.watch("src").await?;
let first = root.query(Query::default()).await?;
```

Then you save `src/lib.rs`. The next result can tell the program that `lib.rs` changed:

```rust
let later = root.since(first.clock).await?;
```

You can find the whole program in [Watch files from Rust](rust.md#ask-what-changed).

[Use with jj](jj.md){ .md-button .md-button--primary }
[Use from Rust](rust.md){ .md-button }
[Install watchy](start.md){ .md-button }
[Can I replace Watchman?](watchman/index.md){ .md-button }

## Files with several names

If a file has several hard links, Linux only reports a write under the name that was used. So watchy
looks at the files that it knows to have several links before it answers a normal query, and the
answer has all of their names. [What a query guarantees](guarantees.md#queries) has the rules, and
[What a query costs](guarantees.md#cost) says what this costs.

## Which clients work

--8<-- "site/includes/tested-clients.md"

## Where it runs

| System | State |
| --- | --- |
| Linux | *Works.*{ .yes } |
| macOS | *Works.*{ .yes } A query can miss some changes. See the [limits on macOS](platforms.md#macos). |
| illumos | *Works.*{ .yes } |
| Windows | *Not finished.*{ .partly } All commands work, but it hasn't been used much yet. |

## Go on

- [Find and fix problems](troubleshooting.md)
- [How watchy works and what it guarantees](guarantees.md)
