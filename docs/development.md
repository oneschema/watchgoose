<!-- SPDX-License-Identifier: MPL-2.0 -->

# Development

## Crates

- `watchy` provides the library's public API. Its `daemon` feature is enabled by default and
  includes `Watchy::connect`.
- `watchy-core` implements the engine and the event logic for each operating system, and makes no
  system calls.
- `watchy-sys` contains the code that makes the system calls.
- `watchy-sim` provides simulated kernels for testing.
- `watchy-scm` is used by the daemon to find which files differ from a Git or jj commit.
- `watchy-types` defines the messages exchanged between the daemon and its clients, while
  `watchy-types-versions` holds every version of them.
- `watchy-cli` builds the `watchy` binary, which serves as both the command-line tool and the
  daemon.

## Tests

To run the test suite:

```bash
cargo nextest run
```

That command omits the simulator's exhaustive tests, which take most of the run time. Run them as
well after changing `watchy-core` or `watchy-sim`:

```bash
cargo nextest run --ignore-default-filter
```

Also check that the library builds without its `daemon` feature:

```bash
cargo check -p watchy --no-default-features
```

You can adjust how the tests run with these environment variables:

- `WATCHY_TEST_SCALE=100` runs 100 times as many random test cases.
- `WATCHY_EXHAUSTIVE_DEPTH=3` has the exhaustive tests check every way three changes can overlap
  with a query instead of two. This takes hours, and about a day on illumos.
- `WATCHY_TEST_DIR=/some/directory` places the test files on a specific file system. On illumos, it
  must be a directory on ZFS for all of the tests to run.

The default nextest profile terminates a test after 5 minutes, or after 15 minutes for the
simulator's exhaustive tests. For long runs, use `cargo nextest run --profile long`, which runs all
tests and never terminates a slow one.

Before a release, run all tests on each operating system with
`python3 scripts/release-tests/run.py`. If a test needs something that isn't available, such as jj
or an ordinary user, it passes without doing anything. The script lists those tests, and fails if
an entire family of tests couldn't run.

You can also run Watchman's own integration tests against the daemon with
`scripts/watchman-compat.sh`.
