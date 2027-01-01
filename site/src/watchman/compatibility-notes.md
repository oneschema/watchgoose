<!-- SPDX-License-Identifier: MPL-2.0 -->

# Compatibility notes

This page lists setup steps and known issues for Watchman clients.

## Buck2 { #buck2 }

Before running a build, start watchy with `watchy install` or `watchy start`. If watchy isn't
running, the build fails with "watchy isn't running. Run `watchy start`, then try again". Once you
start watchy, the next build works without restarting Buck2.

We tested Buck2 on Linux, macOS, and Windows.

On macOS, if your project has more than about 2,500 directories, raise `max-open-directories` in
[`config.toml`](../settings.md#user), for example:

```toml
max-open-directories = 8000
```

Then restart watchy with `watchy stop` and `watchy start`.

The default limit is usually 2,560 across all watched directories. If there are more directories
than that, watchy doesn't keep all of them open. For directories that aren't open, watchy can
temporarily [miss deletions of files with several hard links](../platforms.md#macos), so a build can
use the old file.

To check how many directories aren't open, run `watchy watchman debug-root-status DIR` and look at
`unregistered` in `watchy_uncovered`.

On Linux, macOS, and Windows, writing through a hard link outside the project can change a watched
file without generating a file system event, so watchy can miss the change. See
[Known limits](../guarantees.md#limits).

## jj { #jj }

To set up jj, follow [Use watchy with jj](../jj.md). On Windows, jj needs the `watchman.exe`
launcher. To create it, run `watchy install`. We tested jj on Linux, macOS, illumos, and Windows.

If watchy isn't running, `jj status` silently falls back to looking at every file itself. To check
that jj is using watchy, run `jj debug watchman status`.

## Git { #git }

Don't use Git's `fsmonitor-watchman.sample` hook with watchy. Once watchy is on `PATH` as
`watchman`, Git calls watchy wherever that hook is enabled, even if you only want watchy for jj.
This affects every user on the machine who runs that `watchman`.

With the hook enabled, `git status` can miss:

- directories deleted while watchy wasn't running
- files whose names aren't valid UTF-8

To turn the hook off, run this command and then run `git status` again:

```bash
git config --local core.fsmonitor false
```

## Other clients

We haven't tested Mercurial, Sapling, Metro, or Jest. If something doesn't work, check the
[differences from Watchman](index.md#differences-from-watchman) and
[report it](../troubleshooting.md#report).
