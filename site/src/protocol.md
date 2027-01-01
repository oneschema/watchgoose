---
description: "Negotiate versions with watchgoose-hello, send status and native commands using JSON lines or BSER, and read schemas and example messages"
---

<!-- SPDX-License-Identifier: MPL-2.0 -->

# Watchgoose's daemon protocol

| Program | Documentation |
| --- | --- |
| Watchman client | [Commands and subscriptions](watchman/commands.md) |
| Script | [The watchgoose command line](cli.md#json) |
| Client for watchgoose's own commands | This page |

If you're writing a Rust program, use `Gander::connect_watchgoose` (see [Watch files from
Rust](rust.md)). For other clients, send requests over the same socket as Watchman's commands, using
JSON lines or BSER.

## Version negotiation { #versions }

To negotiate a version, send `watchgoose-hello` to see which protocol versions the daemon supports.
Pick the newest version your client also supports, and pass it in `protocol_version`:

```messages
> ["watchgoose-hello"]
< {"daemon_version":"0.1.0","fingerprint":"8e736a37d4b2ff4a","instance_id":"9c3305f57deebedc3c0c3b1c8c49620b","program_modified":{"nanos":142683856,"secs":1798716518},"protocol_versions":[1],"root_directory":{"dev":95,"ino":256,"ino_high":0},"version":"2026.12.14.00"}
> ["root-status", "/home/alex/project", {"protocol_version": 1}]
```

Anyone who can connect to the socket can run `watchgoose-hello`, without passing `protocol_version`.

The `watchgoose-hello` response has these fields:

| Field | Meaning |
| --- | --- |
| `protocol_versions` | Protocol versions the daemon supports. |
| `daemon_version` | The daemon's watchgoose version. |
| `instance_id` | A random ID for this daemon instance, which changes if another daemon replaces it. |
| `root_directory` | The daemon's `/` directory, so you can tell if it's in a different container or sandbox. |
| `fingerprint` | Hash of the protocol schema. Your client can ignore it. |
| `program_modified` | When the daemon's program file was last modified. |
| `version` | Watchman release number included in every response. |

Future versions of watchgoose keep these fields and may add new ones. In release builds,
`fingerprint` and `program_modified` are `null` or omitted.

Version 1 can still change until the first release. Once a protocol version is released, its types
never change.

Requests and responses follow these compatibility rules:

- Every message tied to a request uses that request's version.
- The daemon rejects requests with unknown fields or duplicate keys.
- Ignore unknown fields in responses.
- Within a protocol version, the daemon won't send unknown enum variants, except for informational
  fields such as the event source or why a path isn't covered by operating-system events. Treat
  unknown values in those fields as "other".

## Status commands { #status }

To inspect the status of the daemon, a watched root directory, or a path, send `["daemon-status"]`,
`["root-status", PATH]`, or `["path-status", PATH]`. You can pass `{"protocol_version": 1}` as an
optional last element.

Some notes:

- Only the daemon's owner can run status commands.
- If you omit `protocol_version` or pass `null`, the daemon defaults to version 1.
- For status commands, the daemon never starts a watch and doesn't sync with the file system to
  pick up recent changes, so it still responds if a file system is unresponsive.

Once the daemon selects a protocol version, every response includes `protocol_version`, even error
responses. If you request an unsupported version, the daemon responds with an error using its
newest version:

``` { .json .messages }
{"error":"this daemon is watchgoose 0.1.0, which doesn't speak version 99 of the protocol. Send `watchgoose-hello` to find out which versions it speaks","fingerprint":"8e736a37d4b2ff4a","protocol_version":1,"version":"2026.12.14.00","watchgoose_error":{"unsupported_version":{"requested":99,"supported":[1]}}}
```

In these responses, `error` is for people and `watchgoose_error` is for programs.

If a request fails before the daemon selects a version, such as with a permission error or an
invalid option, the response contains only `error` and `version`, without `protocol_version`. For
example, if you pass an unknown option, the daemon returns this `error`:

```text
invalid options for 'root-status': unknown field `protocol`. If it's spelled correctly, it needs a newer watchgoose
```

When parsing a status response:

- In a `root-status` response, `state` is `"not_watched"`, an object with a `watched` key, or
  another state from the schema.
- Fields ending in `_ms` are in milliseconds, and fields ending in `_us` are in microseconds.
- Unknown values are `null`.
- JSON has no way to represent non-UTF-8 paths.

## Native commands { #native }

The Rust library uses these BSER-only commands: `watchgoose-watch`, `watchgoose-query`,
`watchgoose-sync`, `watchgoose-wait`, and `watchgoose-look-again`. For clients in other languages,
use [Watchman's commands](watchman/commands.md).

Only the daemon's owner can run these commands. Each request includes the daemon's `instance_id`, so
if another daemon replaces it, the new daemon rejects the request with `other_instance`.

## Schemas and example messages { #schemas }

Watchgoose has several version numbers:

| Number | Meaning |
| --- | --- |
| `1` | Daemon protocol version ([`/schemas/protocol/v1.json`](/schemas/protocol/v1.json)) |
| `1` | Output format of `watchgoose --json` ([`/schemas/json-format-1.json`](/schemas/json-format-1.json)) |
| `2026.12.14.00` | Watchman release number in every response's `version` field |

To print the schema of your version, run `watchgoose self schema protocol`.

In the repository:

- For an example of each message, see
  [`crates/types/versions/golden/v1.jsonl`](https://github.com/watchgoose-dev/watchgoose/blob/main/crates/types/versions/golden/v1.jsonl).
- For complete messages with placeholders for varying values, see
  [`crates/cli/golden/frames-v1.jsonl`](https://github.com/watchgoose-dev/watchgoose/blob/main/crates/cli/golden/frames-v1.jsonl).
- To add a new protocol version, see
  [`docs/protocol-versions.md`](https://github.com/watchgoose-dev/watchgoose/blob/main/docs/protocol-versions.md).
