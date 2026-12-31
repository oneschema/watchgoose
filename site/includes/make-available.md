<!-- SPDX-License-Identifier: MPL-2.0 -->

Many clients look for a program called `watchman` in your `PATH`.

=== "Linux, macOS, illumos"

    Put a symlink called `watchman` in a directory that comes before the one of a real Watchman:

    ```bash
    ln -s "$(command -v watchy)" ~/.local/bin/watchman
    ```

=== "Windows"

    Copy `watchy.exe` to `watchman.exe` in a directory that is in your `PATH`, or create a symlink
    with this name. If you use a copy, replace it too when you update watchy.

    A `watchman.cmd` or `watchman.bat` isn't enough, because Rust's `watchman_client` only finds an
    `.exe` file.
