<!-- SPDX-License-Identifier: MPL-2.0 -->

# Working on watchgoose

- The library comes first, and the daemon is a layer over it. All state is in the process that uses the
  library.
- The library and the daemon use Tokio actors. Each part with state is a task that owns it, and others
  send it messages. Don't add locks around shared state, threads made by hand, or `parking_lot`.
  `core`, `sim` and `sys` don't depend on Tokio.
  There are two exceptions for locks, both held only briefly: the daemon's cache of content hashes
  (`HashCache`), because queries that run at the same time look up each file in it, and the count of
  open directories (`DirectoryFds`), because all roots share one limit and `core` has no tasks.
  There is one exception for threads: a function in `sys` can use scoped threads for many system calls
  at once, such as looking at thousands of files. The threads end before the function returns, and
  share nothing that changes.
- Whether watchgoose prints text or JSON, and what it says, never depends on whether its output is a
  terminal. Only the style does: colors, the width of lines, and backticks, which are only there
  without colors. If the program is called `watchman`, it does what Watchman does, including where
  Watchman looks at the terminal.
- The text that `watchgoose` prints isn't a stable interface. `--json` is, and it is append-only:
  new fields can appear, and the existing ones keep their names and meanings. The protocol with the
  daemon is versioned strictly instead (see `docs/protocol-versions.md`).
- Queries read snapshots of the view, which share unchanged parts with the live view. A query never
  waits for an update, and an update never waits for a query.
- The daemon and CLI should be compatible with Watchman's commands, protocols and query expressions,
  so that existing clients work.
- A normal query is always right, and only fast where the system's events allow it. Where events are
  reliable, it only runs `lstat` on what an event points to. The paths that we know to be uncovered,
  such as files with several hard links or a whole network drive, are looked at before each answer,
  even if that is as slow as a scan. Only a caller that says so (`sync_timeout: 0`) gets an answer
  that can be outdated. Subscriptions and triggers can hear about uncovered paths late.
- Queries make up for what a system does by design, such as an event that only has the name of one of
  a file's hard links. They don't make up for clear defects of a system. Those are found by the
  background check, or are a known limit.
- Apart from that, don't add anything that every query rechecks. The exceptions are the first read of
  the tree, a full reread when the system says that it lost events, and one constant-cost check of the
  root. What kernels don't report and we can't know about is found by a slow background check with a
  CPU limit, or is a known limit.
- Weigh each fix against the code that it adds. A rare case that ordinary programs don't cause belongs in
  "Known limits".
- Use newtypes for values that mean something specific, such as paths, IDs, ticks and times, in tests and
  the simulator too. Don't pass them around as `Vec<u8>`, `String`, `u64` or tuples.
- Use Hegel (`hegeltest`) for property-based tests, not proptest.
- The whole project is licensed under the MPL 2.0. Start each new file with
  `SPDX-License-Identifier: MPL-2.0` in a comment, and an empty line after it.
  The exception is example code: the files in `crates/*/examples` and the code snippets in the
  documentation are licensed under 0BSD, so that people can copy them freely. The files start with
  `SPDX-License-Identifier: 0BSD`.
- Read and write BSER with `serde_bser`. If it lacks something, tell Rain, who can add it there.
- Tests must never be flaky. If a test fails once, even if it passes when it runs again, find the cause
  and fix it before anything else. Don't add retries, longer timeouts or looser assertions to hide it.
- Test the daemon's logic on Linux only, with exact checks. Only tests about events, processes, the
  daemon's own life and the loss of a root run everywhere (see `tests/integration/main.rs`).
- Except on Linux, watchgoose can report an earlier change again at any moment, and an answer that
  relies on events can lack an earlier write. A test that runs everywhere has to pass in both cases.
  Most of them read the whole tree in each query: the daemon's do unless they use
  `start_with_events`, and the library's do with `RELIABLE`. A test of the library's events uses
  `Mirror::check` or `written_file`.
- Get to the bottom of every behavior that nobody can explain, even if the results are correct, such as
  an unexpected full reread or a slow query. Measure the cause instead of guessing it, and don't put it
  off for other work.
- Run tests only with `cargo nextest run`, never with `cargo test`. The exhaustive tests use every CPU,
  and only nextest's configuration keeps them from running at the same time.
- The library's enums of reasons and errors are `#[non_exhaustive]`. A match on one of them in another
  crate lists every known variant, and has a `_` for the others. This command names the variants that
  are missing. It can't see `if let` or `matches!`, so don't use these where a new variant needs a
  decision:

  ```sh
  RUSTC_BOOTSTRAP=1 cargo clippy --config .cargo/nightly-config.toml --workspace --all-targets --locked
  ```
- A module with submodules is `foo/mod.rs`, never `foo.rs` beside a directory `foo/`. It only has `mod`
  lines and re-exports, and `lib.rs` too. All other code is in leaf modules, such as `foo/imp.rs` if no
  other name fits better.
- Each crate has at most one integration test binary, `tests/integration/main.rs`. It only has `mod`
  lines, and the tests are in modules beside it. Don't add files directly to `tests/`.
- Write each finding about a kernel or a system library into the platform investigations, a separate
  repository, under a short name such as `refs-silent-delete`. Mark it as measured or read. If it shapes
  the design, add one or two sentences to `docs/platform-defects.md`, and refer to it by that name.
- Tests assert something. A program that only measures or shows something belongs in the platform
  investigations.
- Documents and comments never refer to our own commits, because the history gets rewritten.
- `docs/design.md` has the correctness contract. A change to behavior starts there.
- Gemini Neon writes all prose, following the `rain-prose-style` skill: comments, documents, help
  and error texts, and commit messages. Claude agents give it the facts, and check each text against
  the code. If a text is wrong, they send it back with the reason instead of rewording it. `SAFETY:`
  comments and `# Safety` sections keep every premise and reason. Doc comments and comments of several lines are
  fine. Every comment goes between an `<llm-prose>` line and an
  `</llm-prose>` line until Rain has reviewed it. Don't use `TODO-RAINCLAUDE` markers here.
  The tag lines always start with `//`, also around a doc comment (`///` or `//!`). Otherwise
  they'd become part of the documentation.
  Section headings, short labels at the end of a line of code, and the doc comments that clap
  prints as help text have no tags.
- Write comments for a good Rust programmer who opened the file for the first time today, and leave
  out the ones that nobody needs. They should be grippy, but not attention grabbing:
  - Say the point first. One line is often enough.
  - Not everything has to be a paragraph. Use bulleted lists for cases, numbered lists for steps,
    and examples of an input and its result.
  - Use plain language that is easy to understand. Avoid typical model prose, such as groups of
    three for the rhythm, contrasts for effect, dramatic short sentences and clever closing lines.
    "Note that ..." is fine.
  - Use the ordinary technical term, and don't describe it in other words. Write "including zero
    padding", not "including the zero bytes that pad it".
- On illumos, set `WATCHGOOSE_TEST_DIR` and `TMPDIR` to a directory on ZFS.
- On macOS and Windows, run the tests in a virtual machine, because they put a heavy load on the
  file system.
- If a finding could be a security problem, don't write it into this repository, its commit messages
  or the platform investigations. Tell Rain first.
- For particularly difficult reasoning, such as whether a design is sound, ask Fable and Astra
  independently, and compare their answers before deciding.
- Write and review all `unsafe` code with the `unsafe-rust-review-experimental` skill.
