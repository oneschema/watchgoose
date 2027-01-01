<!-- SPDX-License-Identifier: MPL-2.0 -->

Many clients look for a program called `watchman` in your `PATH`. To create it next to `watchy`, run
`watchy install`:

- On Linux, macOS, and illumos, `watchman` is a symlink to `watchy`.
- On Windows, `watchman.exe` is a launcher that starts watchy.

To create `watchman` without installing the service, run `watchy install --no-service`.

`watchy install` fails without changing anything if:

- the directory containing `watchy` isn't in `PATH`,
- another `watchman` already exists anywhere in `PATH`,
- a file named `watchman` already exists in that directory, or
- `watchy` is in a package manager's directory (under `/nix/store`, `/etc/profiles`,
  `~/.nix-profile`, `/usr`, `/opt/homebrew`, or `/home/linuxbrew`).

To install only the service, run `watchy install --no-watchman`.

To place `watchman` in a different directory in `PATH`, pass `--watchman-dir DIR` with an absolute
path. With `--watchman-dir`, you can choose a package manager's directory, or a directory that
comes before another `watchman` in `PATH` (but not a directory that comes after it). When you later
run `watchy uninstall`, pass the same `--watchman-dir` option so watchy removes `watchman` from
that directory.
