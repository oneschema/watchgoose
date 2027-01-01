---
description: "Setup steps and known issues for Buck2, jj, Git, and other Watchman clients, including macOS directory limits and watchman.exe on Windows"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Compatibility notes

This page lists setup steps and known issues for Watchman clients.

## Buck2 { #buck2 }

Before running a build, start watchgoose with `watchgoose install` or `watchgoose start`. If
watchgoose isn't running, the build fails with "watchgoose isn't running. Run `watchgoose start`,
then try again". Once you start watchgoose, the next build works without restarting Buck2.

We tested Buck2 on Linux, macOS, and Windows.

On macOS, if your project has more than about 2,500 directories, raise `max-open-directories` in
[`config.toml`](../settings.md#user), for example:

```toml
max-open-directories = 8000
```

Then restart watchgoose with `watchgoose stop` and `watchgoose start`.

The default limit is usually 2,560 across all watched directories. If there are more directories
than that, watchgoose doesn't keep all of them open. For directories that aren't open, watchgoose
can temporarily [miss deletions of files with several hard links](../platforms.md#macos), so a build
can use the old file.

To check how many directories aren't open, run `watchgoose watchman debug-root-status DIR` and look
at `unregistered` in `watchgoose_uncovered`.

On Linux, macOS, and Windows, writing through a hard link outside the project can change a watched
file without generating a file system event, so watchgoose can miss the change. See
[Known limits](../guarantees.md#limits).

## jj { #jj }

To set up jj, follow [Use watchgoose with jj](../jj.md). On Windows, jj needs the `watchman.exe`
launcher. To create it, run `watchgoose install`. We tested jj on Linux, macOS, illumos, and
Windows.

If watchgoose isn't running, `jj status` silently falls back to looking at every file itself. To
check that jj is using watchgoose, run `jj debug watchman status`.

## Git { #git }

Don't use Git's `fsmonitor-watchman.sample` hook with watchgoose. Once watchgoose is on `PATH` as
`watchman`, Git calls watchgoose wherever that hook is enabled, even if you only want watchgoose for
jj. This affects every user on the machine who runs that `watchman`.

With the hook enabled, `git status` can miss:

- directories deleted while watchgoose wasn't running
- files whose names aren't valid UTF-8

To turn the hook off, run this command and then run `git status` again:

```bash
git config --local core.fsmonitor false
```

## Other clients

We haven't tested Mercurial, Sapling, Metro, or Jest. If something doesn't work, check the
[differences from Watchman](index.md#differences-from-watchman) and
[report it](../troubleshooting.md#report).
