<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watchgoose

Watchgoose is a file system watcher: it watches a directory tree and tells you what changed. It
includes a daemon and command line that implement Watchman's protocol, and a Rust library. For more
information, **check out [the website](https://watchgoose.dev/)**.

Watchgoose supports Linux, macOS, illumos, and Windows. See the
[platforms page](https://watchgoose.dev/platforms/) for limits. There is no release yet. To install
watchgoose from source, see the [getting started guide](https://watchgoose.dev/start/).

This repository contains the source code for:

- [**watchgoose-cli**](crates/cli): the `watchgoose` binary, a combination of a command line and a
  daemon
  [![Documentation (website)](https://img.shields.io/badge/docs-watchgoose.dev-blue)](https://watchgoose.dev)
- [**gander**](crates/gander): the Rust library, which can watch files in your process or connect
  to the watchgoose daemon ([guide](https://watchgoose.dev/rust/))
- internal libraries used by watchgoose-cli and gander:
  - [**watchgoose-core**](crates/core): platform-independent engine and platform event logic
  - [**watchgoose-sys**](crates/sys): system calls
  - [**watchgoose-scm**](crates/scm): finds the files that differ from a Git or jj commit
  - [**watchgoose-types**](crates/types): types shared by the daemon and its clients
  - [**watchgoose-sim**](crates/sim): simulated kernels and file systems, used in tests and not
    published

## Minimum supported Rust version

The minimum supported Rust version to build watchgoose is **Rust 1.95.**

## Contributing

See the [contributing guide](https://watchgoose.dev/contributing/) for how to help out.

## License

**Watchgoose is Free Software.** This project is available under the terms of the
[Mozilla Public License 2.0](LICENSE). The examples in
[`crates/gander/examples`](crates/gander/examples) and the code snippets in the documentation are
available under the [0BSD license](crates/gander/examples/LICENSE), so that you can copy them
freely.

**Like all Free Software, watchgoose is a gift.** Watchgoose is provided on an "AS IS" basis and
there is NO WARRANTY attached to it. As a user, please treat the authors and contributors to this
project as if you were treating the giver of a gift.
