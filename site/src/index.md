---
template: home.html
title: watchgoose
hide:
    - navigation
    - toc
    - path
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

<div class="hero" markdown>

# What changed since I last asked?

Watchgoose watches a directory tree and answers this question. It's a Rust library that can run
entirely in your process, and a daemon that speaks [Watchman's](watchman/index.md) protocol.

[Install watchgoose](start.md){ .md-button .md-button--primary }
[Use with jj](jj.md){ .md-button }

</div>

Use watchgoose to:

- let `jj status` [ask which files changed](jj.md) instead of looking at every file,
- [reload a settings file or follow a directory tree](rust.md) from Rust,
- run an existing [Watchman client](watchman/index.md) with watchgoose, or
- find out [why a build used an old file](troubleshooting.md#stale).

Let's say your program watches `src` and reads everything in it once:

```rust
let gander = Gander::new();
let root = gander.watch("src").await?;
let first = root.query(Query::default()).await?;
```

Then you save `src/lib.rs`. To ask what changed since that first query, your program can pass
`first.clock` to `root.since` and see that `lib.rs` changed:

```rust
let later = root.since(first.clock).await?;
```

For the full program, see [Watch files from Rust](rust.md#ask-what-changed).

[Use from Rust](rust.md){ .md-button }
[Can I replace Watchman?](watchman/index.md){ .md-button }

## Supported clients

--8<-- "site/includes/tested-clients.md"

See [Can I replace Watchman?](watchman/index.md) for how to switch, and for currently unsupported
features.

## Supported platforms

| System | Status |
| --- | --- |
| Linux | *Works*{ .yes } |
| macOS | *Works*{ .yes }, with [some limits](platforms.md#macos) |
| illumos | *Works*{ .yes }, with [some limits](platforms.md#illumos) |
| Windows | *Works*{ .yes } on NTFS and ReFS (Dev Drives), with [some limits](platforms.md#windows), especially without a [change journal](platforms.md#journal) |

## Further reading

- [Comparison with other tools](comparison.md)
- [Troubleshooting](troubleshooting.md)
- [Architecture and guarantees](guarantees.md)
- [Known limits](guarantees.md#limits)

Watchgoose is licensed under the Mozilla Public License 2.0 (MPL 2.0), and the examples and code
snippets are licensed under 0BSD. Watchgoose doesn't have a release yet.
