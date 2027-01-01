<!-- SPDX-License-Identifier: MPL-2.0 -->

# Changelog

This file lists what changed for users in each release of watchy. The library, the daemon, and the
command-line tool always have the same version.

## [0.1.0] - Unreleased

This is the first release.

### Added

- The `watchy` library watches a directory tree in your own process, and answers what changed since
  you last asked.
- The `watchy` program is a daemon and its command-line tool. It understands Watchman's protocol, so
  `jj` and Buck2 can use it in place of Watchman.
  [Watchman compatibility](docs/watchman-compatibility.md) lists the differences.
- With `Watchy::connect`, a Rust program uses the daemon's watches through the same API as the
  library.
- watchy runs on Linux, macOS, illumos, and Windows. Windows support isn't finished yet.
