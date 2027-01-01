---
description: "Update docs/design.md before changing behavior, refresh saved snapshot tests, and run the test suite with cargo nextest run"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

--8<-- "docs/development.md"

## Changing behavior

To change how watchgoose behaves, update the contract in
[`docs/design.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/design.md) before
changing the code.

Other files to check:

- For coding rules, see `AGENTS.md`.
- To change a protocol message, see
  [`docs/protocol-versions.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/protocol-versions.md).
- For how watchgoose differs from Watchman, see
  [`docs/watchman-compatibility.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/watchman-compatibility.md).

## Making a small change

Let's say you want to change a line that `watchgoose path-status` prints. After editing
[`crates/cli/src/display/path_status.rs`](https://github.com/watchgoose-dev/watchgoose/blob/main/crates/cli/src/display/path_status.rs),
run the display tests:

```bash
cargo nextest run -p watchgoose-cli -E 'test(display)'
```

A snapshot test will fail because the output changed. To update the saved snapshots in
[`crates/cli/src/display/snapshots/`](https://github.com/watchgoose-dev/watchgoose/tree/main/crates/cli/src/display/snapshots),
rerun the display tests with `EXPECTORATE=overwrite`:

```bash
EXPECTORATE=overwrite cargo nextest run -p watchgoose-cli -E 'test(display)'
```

Look through the diff to make sure the updated output is what you intended, and then run the test
suite with `cargo nextest run`.

## Running the test suite

- **Always use `cargo nextest run`, never `cargo test`.** Some tests use every CPU, so nextest is
  configured not to run them in parallel.
- **On macOS and Windows, run the tests in a virtual machine.** The tests put a heavy load on the
  file system.
- **On illumos, run the tests on ZFS.** Set `WATCHGOOSE_TEST_DIR` and `TMPDIR` to a directory on
  ZFS.
- **Don't add retries for failing tests.** If a test fails even once, find the cause.
