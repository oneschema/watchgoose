<!-- SPDX-License-Identifier: MPL-2.0 -->

# Daemon protocol versions

Besides Watchman's commands, the daemon has commands of its own. Their messages are Rust types in
`watchgoose-types-versions`, and each set of these types is a _protocol version_. This page explains
what a version promises and how to change a message type.

**A change in meaning also requires a new version**, even if no type changes. For example, if
`count` in `QueryStatus` started leaving out failed queries, old clients would display the wrong
number and no test would catch it. The schemas only reflect changes to the types.

## Version guarantees

- The daemon and a client can be updated in any order, so either one can be newer. The client sends
  `watchgoose-hello` to learn which versions the daemon speaks, picks the newest version both
  support, and includes that version with each command:

  ```json
  ["root-status", "/home/me/project", {"protocol_version": 1}]
  ```

- If a status command omits `protocol_version` or sets it to `null`, the daemon responds in version
  1, so updating the daemon doesn't change what scripts receive. Every response includes its
  `protocol_version`, including errors. If a client asks for a version the daemon doesn't speak,
  the daemon sends the error in its newest version, so never change the `unsupported_version`
  error. Only errors returned before the daemon knows the version, such as a missing permission or
  invalid options, omit `protocol_version`.
- Every message on a connection uses the version of the request it belongs to. That includes the
  message that ends a watch, which can arrive hours later.
- If the daemon and client have no version in common, the client reports which versions each side
  speaks and which one to update.
- Once a version is released, its types never change. Until release, they can change from one build
  to the next, so the daemon and client also compare a hash of the version's schema called its
  _fingerprint_. The daemon puts it in the `fingerprint` field of `watchgoose-hello` responses,
  status command responds, and error responses to native commands (except `other_instance`, which is
  sent before the daemon checks the version). Successful responses to native commands never include
  it. In a release, `fingerprint` is `null` or omitted. In a status command, a client can send
  `fingerprint` alongside `protocol_version`, and the request fails if the daemon has a different
  one. Watchgoose's own programs do this, and on a mismatch they report that the daemon is from
  another development build and what to do about it.
- An unknown field or duplicate key in a request is an error. Otherwise, a client could ask for
  something an old daemon doesn't support and get a response without it. Responses ignore unknown
  fields. Unknown enum variants are an error, so adding a new variant requires a new version. The
  exceptions are names a client can do without, such as the source of events, the reason a path is
  uncovered, or why the whole tree was read. Those enums have an `Other` variant that accepts any
  name without details, and the library's own types have it too.
- `watchgoose-hello` itself has no version, because the client doesn't know which versions the
  daemon speaks until it gets the response. Never remove or change any field of `HelloAnswer`.

These promises apply only to the messages between a program and the daemon. [The `watchgoose`
command line](watchman-compatibility.md#the-watchgoose-command-line) documents what scripts can rely
on.

## Command types

- **Status commands** are for people and any program. They work in both JSON and BSER and don't
  require `watchgoose-hello` first.
- **Native commands**, such as `watchgoose-query`, are only for `Gander::connect_watchgoose`. They
  work only in BSER, because BSER can represent any path. Their requests and responses use a fixed
  frame:

  ```json
  ["watchgoose-query", {"protocol_version": 1, "instance_id": "...", "request": {...}}]
  {"protocol_version": 1, "answer": {...}}
  ```

  As with status commands, an error response has `error` and `watchgoose_error` instead of `answer`.
  The client sends the `instance_id` from `watchgoose-hello`, so that a daemon that has replaced an
  earlier one refuses the request. Because of this, native requests don't need `fingerprint`. The
  daemon checks `instance_id` before anything else in the request, even if the command or version is
  unknown, or if another key is duplicated elsewhere in the request. If `instance_id` itself is
  duplicated, the daemon returns the duplicate-key error instead. (When several keys are repeated,
  only the first one counts for this.) When a request is refused with `other_instance`, the
  program's handles fail with `DaemonGone`, regardless of which version the new daemon speaks. So
  never change or move `instance_id` or the `other_instance` error.

  `watchgoose-watch` starts a watch and keeps its connection open as a _lease_. Every other native
  request uses its own connection and identifies the watch by its ID.

  Because BSER supports only signed integers, any unsigned number that can exceed 2^63 - 1, such as
  an inode number, is sent as the signed integer with the same bits (`Unsigned`). File metadata is
  sent as a `NativeStat`, which preserves every value exactly as the library has it. The `Stat`
  used by status commands is easier to read, but it is larger and omits some of those values.

Two development builds can share both a version number and a fingerprint while still behaving
differently. To tell them apart, the responses to `watchgoose-hello` and `daemon-status` include
`program_modified`, the last modification time of the daemon's executable, and `watchgoose version`
prints that time for the `watchgoose` executable itself. In a release, `program_modified` is `null`.

## Source layout

| | |
| --- | --- |
| `crates/types/versions/src/initial/` | The types for version 1, named `INITIAL`. Each version has a directory with its name holding only the types it adds or changes. |
| `crates/types/versions/src/latest.rs` | The newest version of each type. |
| `crates/types/versions/src/impls/` | Methods on the newest types. |
| `crates/types/versions/src/version.rs` | The list of versions and which ones are released. |
| `crates/types/versions/schemas/` | A JSON Schema for each version. BSER messages have the same shape. |
| `crates/types/versions/golden/` | Examples of every message in JSON and BSER. `first-contact` holds the messages that no version can change. |
| `crates/cli/golden/frames-v1.jsonl` | Full messages from a real daemon, including the fields it adds to each response, such as `version`. |
| `crates/gander/src/wire/convert.rs` | Conversions in both directions between the library's types and the newest message types. |
| `crates/types/` | The newest types for all other crates. Only code that speaks the protocol names a specific version such as `v1`. |
| `crates/cli/src/commands/command.rs` | The tables of all commands. `WATCHGOOSE_COMMANDS` lists the commands in this protocol, each either `status` or `native`. |

## Changing a type

This design follows [RFD 619](https://rfd.shared.oxide.computer/rfd/0619), which describes how
Oxide versions the types of its HTTP APIs. In short, a version never changes, a new version defines
only the types that differ from the version before it, and each new type has conversions to and
from its predecessor.

There is one difference. At Oxide, the server is always at least as new as its clients, whereas a
watchgoose daemon can be older than the program connecting to it. So **each conversion is needed in
both directions**: the daemon needs one for an older client, and the client needs the other for an
older daemon.

| | Daemon with an older client | Client with an older daemon |
| --- | --- | --- |
| Request | old → new, before handling it | new → old, before sending |
| Response or error | new → old, before sending | old → new, before using it |

### Version bump rules

- If the newest version isn't released yet (see `NEWEST_RELEASED` in `version.rs`), edit that
  version in place. Skip the next section and update its files directly.
- If the newest version is released, every change requires a new version, including adding an
  optional field to a response or a change in meaning.
- Never change any type in `first-contact.jsonl`, because clients read these messages before they
  know the daemon's versions.

### Adding a new version

Suppose version 1 is released and you want to add a new field to `QueryStatus`.

1. In `version.rs`, add `pub const QUERY_DETAILS: Self = Self(2);`, set `LATEST` to it, and add it
   to `ALL`. Name the constant after the change, because the number may have to change in a merge.
2. Create `src/query_details/mod.rs` and add it to `lib.rs` with no blank line before it:

   ```rust
   #[path = "query_details/mod.rs"]
   pub mod v2;
   ```

   Also add `pub use watchgoose_types_versions::v1;` to `watchgoose-types`, so the daemon and client
   can name the old types.
3. Copy `QueryStatus` into `query_details/root_status.rs` (using the same file name as in version
   1) and change it there.
4. Copy every type that contains `QueryStatus`, up to the top-level messages: `WatchedRoot`,
   `RootState`, `RootStatus`, and `DaemonStatus`. Import all other types from `crate::v1`, and
   never refer to `latest` or a later version.
5. In the same files, write the conversions in both directions, as in the examples below.
   Destructure each struct with a pattern that names every field, so the compiler catches any field
   you forget. A third version converts to and from the second version, never directly to the
   first.
6. In `latest.rs`, replace the types that changed. If they have methods in `impls`, move those
   methods to the new types.
7. Convert the message everywhere it is sent or read:

   | | Daemon | Client |
   | --- | --- | --- |
   | Status command | `protocol.rs`, to `session.protocol_version` | `cli/watchgoose/client.rs` and `doctor/collect.rs` |
   | Native command | `native.rs` | `daemon/imp.rs` in `crates/gander/src/` |
   | End of a watch | `native.rs`, to the version of the lease | `daemon/leases.rs` |

   Also extend `wire/convert.rs`, which knows only the newest message types.
8. Create an empty `schemas/v2.json` and add it to `ProtocolVersion::fingerprint`. Then add the new
   version to `schemas.rs` and `golden.rs` in `tests/integration/`. The golden file needs only the
   messages that differ from the previous version. Add any new statuses to
   `a_status_has_none_of_the_fields_that_every_answer_can_have` too.
9. Run `EXPECTORATE=overwrite cargo nextest run -p watchgoose-types-versions`, and then run the same
   command for `watchgoose-cli`, because `--json` prints the newest types and gets the new field
   too.
10. Compare each new schema with the one before it. It should contain only the change you intended.

So far only version 1 exists, so nothing in the daemon or client chooses between versions yet.
Whoever adds version 2 will need to build that part of step 7.

### `From` and `TryFrom` conversions

Use `From` when the conversion always produces a true result. Use `TryFrom` when the other version
can't represent some values, and name what's missing in the error. **Never make up a value**: a
default that looks like real data is worse than an error.

**A new field in a response.** An older daemon doesn't send the field, so make it an `Option` where
`None` means the value is unknown.

```rust
impl From<v1::QueryStatus> for QueryStatus {
    fn from(old: v1::QueryStatus) -> Self {
        let v1::QueryStatus { count, running, times } = old;
        Self { count, running, times, not_recorded: None }
    }
}

impl From<QueryStatus> for v1::QueryStatus {
    fn from(new: QueryStatus) -> Self {
        let QueryStatus { count, running, times, not_recorded: _ } = new;
        Self { count, running, times }
    }
}
```

If a program would do the wrong thing without the field, add
`#[serde(deserialize_with = "Option::deserialize")]`. With that attribute, a message that omits the
key fails to deserialize, while `null` still means the value is unknown.

**A new field in a request.** An older daemon can't handle what the new field asks for, so the
conversion fails before the request is sent. Without the field, the request still works.
(`Unavailable` stands for an error type that version 2 would add.)

```rust
impl TryFrom<Wait> for v1::Wait {
    type Error = Unavailable;

    fn try_from(new: Wait) -> Result<Self, Unavailable> {
        let Wait { after, settle, timeout, max_settle } = new;
        match max_settle {
            None => Ok(Self { after, settle, timeout }),
            Some(_) => Err(Unavailable("max_settle")),
        }
    }
}
```

**A removed field.** In a response, the daemon still has to populate the field with its real value
for older clients. If that value isn't in the new type, write a method that takes it as an argument,
such as `status.into_v1(process_memory())`. In a request, the daemon still has to do what an older
client asks for, so it inspects the old request before converting it.

**Another type.** For example, a time in nanoseconds might change to seconds and nanoseconds.
Usually one direction always works (so it uses `From`), and the other is a `TryFrom` that checks
the range. The exception is a duration: `Duration::MAX` means _never_, so take the longest duration
that fits. For a number that can exceed 2^63 - 1, use `Unsigned` instead of `u64`.

**A new variant.**

- If the older enum has an `Other` variant, implement `From` to pass the variant's name through and
  drop any details. Never choose another reason instead, because the client would show something
  that isn't true.
- If a program acts on the variant, use `TryFrom`. In a response, choose an older variant only if it
  is still true. In a request, always return an error.
- An error with a new reason can always be sent without its details, because older clients show the
  text in `error`.

**Another meaning.** Give the field a new name even if its type stays the same, so nobody can mix
the two meanings up and the schema shows the change. The conversion has to compute the value. If
that isn't always possible, make the new field an `Option` so that only this value is unknown rather
than the whole response.

**A new command.** Add it to `WATCHGOOSE_COMMANDS` in `commands/command.rs`. A client must not send
it to a daemon that only speaks an older version. Instead, it fails with an error that names the
feature. A script has to send `protocol_version`, because version 1 doesn't have the command, and
the daemon's error should say so. The name of a native command must start with `watchgoose-`.

**A removed command.** The daemon keeps supporting the command for as long as it speaks any version
that includes it. A subcommand of the command-line tool stays even longer, because scripts run
`watchgoose NAME --json`.

Don't use enum variants with named fields, such as `Failing { error: SystemError }`, because
`serde_bser` 0.4 writes them in a format that it can't read back. Wrap the fields in their own
struct instead, such as `Failing(FailingTree)`.

### Unchecked invariants

The compiler catches a forgotten field or variant, but it doesn't catch a forgotten conversion
because the functions that send and read messages accept any type. The test
`each_answer_has_the_form_of_the_version_that_was_asked_for` catches a forgotten conversion in the
daemon's responses, and other tests catch changes to a released version's schema or messages.
Nothing catches these:

- [ ] A forgotten conversion in the client.
- [ ] A changed meaning, unit, or default when the type itself hasn't changed.
- [ ] A conversion that compiles but isn't true, for example returning `None` when the value is
      known.
- [ ] A type that contains a changed type and still uses the old one from `latest.rs`.
- [ ] A different order in a list where order matters. If two ignore rules are equally strong, the
      first one wins, and `unreadable` is sorted by path, so a different order would look like a
      change.
- [ ] A changed limit, such as the maximum request size (32 MiB) or the maximum filter depth (50).
- [ ] A new field or variant in the library's public types, which also requires a new major version
      of the library.

## `--json` output

This format has no protocol version. Like `cargo metadata`, there is a single format (format 1),
and **it only gets additions**. A script written for one release works with every later release.

- Its types are the newest protocol types together with the types in
  `crates/cli/src/display/answers.rs` and `crates/cli/src/doctor/answer.rs`, so a new protocol
  version changes this format too.
- The schema is in `crates/cli/schemas/`, and examples are in `crates/cli/golden/`. After the first
  release, a test fails if a change could break a script, even with `EXPECTORATE=overwrite`. New
  enum variants are allowed only in the places listed in
  [the command-line documentation](watchman-compatibility.md#the-watchgoose-command-line).
- A bare string, number, or `true` can never gain another field, so lists contain objects even when
  those objects only have one field at first.
- If a protocol version removes or renames a field, format 1 still needs it. If the value can't be
  calculated from the newest version, `watchgoose --json` has to ask for the last version that has
  it. Keep that version for as long as format 1 exists.
- The library runs `watchgoose socket --json` to find the daemon. Because the library and the
  command-line tool can come from different releases and this response has no version, never change
  this command, its options, or `socket` in its response. If the command fails, the last line on
  stderr has the `error`.

## The state file

The daemon saves its watches and their triggers in a state file. An older daemon can encounter a
state file written by a newer one, for example after a downgrade, and there is no peer to ask which
version it wants. Because of that, the file has its own version number in `state_version`. If a
daemon doesn't recognize the number, it doesn't start, leaves the file alone, and says so.

Raise `FORMAT` in `crates/cli/src/registry/state_file.rs` whenever an older daemon would do
something wrong with the file. For example, an older daemon would erase a new field on a watch when
saving the file, or ignore a new condition on a trigger and run the trigger's command too often.
Newer daemons have to keep reading older formats, so add a sample of the new format to `FORMATS` in
the tests and keep the older ones. The file must always stay BSER version 2 with a top-level
object, because otherwise an older daemon can't find `state_version` and treats the file as damaged.

## Releasing a version

When watchgoose is released, set `NEWEST_RELEASED` in `version.rs` to the newest protocol version
and set the release version in `Cargo.toml`. Right after the release, bump the version in
`Cargo.toml` to the next `-dev` version, such as `0.3.0-dev`. Otherwise, `doctor` can't tell later
builds apart from the release, because they have no fingerprint until a new protocol version is
added.

From then on, a test fails if that version's schema or any of its golden messages changes, even
with `EXPECTORATE=overwrite`. Because `schemars` writes a variant or newtype with a doc comment
differently from one without, the test also fails if you add the first doc comment to one of these.
Changing an existing doc comment is fine.

## Removing a version

In its hello message, a daemon lists the protocol versions it speaks. For now, that's every version
that has ever been released, though we don't promise for how long.

To remove the oldest version, take it out of `ALL` and delete the conversions that only it needs. A
client that speaks no newer version then gets an error telling it to update. Keep all of that
version's types, its schema, and its golden messages. Later versions still use some of those types,
and the tests keep checking that none of them change. Only `frames-v1.jsonl` and its test can be
deleted, because no daemon sends those messages anymore. From then on, a status command without
`protocol_version` fails, because a script may rely on version 1.
