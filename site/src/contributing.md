<!-- SPDX-License-Identifier: MPL-2.0 -->

--8<-- "docs/development.md"

## Before you change how watchy behaves

If you want to change how watchy behaves, start in `docs/design.md` in the repository. That
document holds watchy's complete contract, so update the contract there before you change the
code.

Three other files in the repository are also useful before you edit. `AGENTS.md` has the rules
for code, `docs/protocol-versions.md` explains how to change a protocol message, and
`docs/watchman-compatibility.md` describes the differences from Watchman.

The platform investigations, a separate repository, have the measurements behind the short
names in `docs/platform-defects.md`.

## A small change, from start to finish

Let's say you want to change a line that `watchy path-status` prints. Search the source for the
text you want to edit, and you'll find it in `crates/cli/src/display/path_status.rs`.

After you change the line, run only the display tests:

```bash
cargo nextest run -p watchy-cli -E 'test(display)'
```

A snapshot test fails, because the test compares the output with saved files in
`crates/cli/src/display/snapshots/`. Each snapshot test has a `.txt` file and an `.ansi` file
with colors.

To write the new expected files, rerun the display tests with `EXPECTORATE=overwrite`:

```bash
EXPECTORATE=overwrite cargo nextest run -p watchy-cli -E 'test(display)'
```

Look through the difference to make sure the updated output is what you intended, and then run
all tests with `cargo nextest run`.

## Before you run the tests on your machine

- **Always use `cargo nextest run`, never `cargo test`.** Some tests use every CPU, and only
  nextest's configuration keeps them from running at the same time.
- **On macOS and Windows, run the tests in a virtual machine.** The tests put a heavy load on the
  file system.
- **On illumos, use a directory on ZFS.** Set `WATCHY_TEST_DIR` and `TMPDIR` to a directory on ZFS.
- **Don't add retries for failing tests.** Tests must never be flaky. If a test fails even
  once, find the cause instead of adding retries.
