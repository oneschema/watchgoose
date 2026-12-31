<!-- SPDX-License-Identifier: MPL-2.0 -->

# watchy's daemon protocol

| If you are writing | Go to |
| --- | --- |
| A program for Watchman | [Commands and subscriptions](watchman/commands.md) |
| A script | [The watchy command line](cli.md#json) |
| A client for watchy's own commands | This page |

If you are writing a Rust program, you don't need this page, because `Watchy::connect` handles the
protocol for you (see [Watch files from Rust](rust.md)). For other clients, requests go over the
same socket as Watchman's commands, using JSON lines or BSER.

## Choosing a version { #versions }

The daemon and your client can be updated in any order, so either one can be newer. To agree on a
version, send `watchy-hello`, pick the newest version that both sides speak, and pass it in
`protocol_version`:

``` { .text .messages }
> ["watchy-hello"]
< {"daemon_version":"0.1.0","fingerprint":"8e736a37d4b2ff4a","instance_id":"9c3305f57deebedc3c0c3b1c8c49620b","program_modified":{"nanos":142683856,"secs":1798716518},"protocol_versions":[1],"root_directory":{"dev":95,"ino":256,"ino_high":0},"version":"2026.12.14.00"}
> ["root-status", "/home/alex/project", {"protocol_version": 1}]
```

`watchy-hello` has no version and is open to everyone who can connect. Its answer keeps its fields
in all later versions, and can get new ones. The example above is from a development build, so it
includes `fingerprint` and `program_modified`, which are `null` or omitted in releases:

| Field | Meaning |
| --- | --- |
| `protocol_versions` | Protocol versions the daemon speaks. |
| `daemon_version` | The daemon's watchy version. |
| `instance_id` | Random ID for this daemon instance, so you can tell when another daemon replaced it. |
| `root_directory` | The daemon's `/`, so you can notice a container or sandbox. |
| `fingerprint` | Hash of the protocol schema. |
| `program_modified` | When the daemon's program file was last modified. |
| `version` | Watchman release number included in every answer. |

If the client and the daemon share no version, your client should report both sides' versions and
say which one needs to be updated.

Once a version is released, its types never change. Because no version is released yet, version 1
can still change until the first release. Development builds with the same version number can
differ, so watchy's own programs also compare a hash of the schema, the _fingerprint_. Other
clients can ignore it.

Every message on a connection uses its request's version, including the message that ends a watch
hours later. In a request, an unknown field or a key that appears twice is an error, so an older
daemon can't ignore an option silently. In answers, your client should ignore unknown fields. An
unknown enum variant doesn't occur within a version, except for names that a client can do without,
such as the source of events or the reason why a path isn't covered. Treat those as "other".

## Status commands { #status }

Only the daemon's owner can run `["daemon-status"]`, `["root-status", PATH]`, and
`["path-status", PATH]`, with an optional `{"protocol_version": 1}` as the last element. Omitting
`protocol_version` or passing `null` selects version 1, so daemon updates don't change what scripts
receive. Status commands never start a daemon or a watch, and they don't sync the view, so they
answer even when a file system isn't responding.

Once the daemon knows the version, every answer includes `protocol_version`, including errors. If
you ask for an unsupported version, the daemon answers with an error in its newest version:

``` { .json .messages }
{"error":"this daemon is watchy 0.1.0, which doesn't speak version 99 of the protocol. Send `watchy-hello` to find out which versions it speaks","fingerprint":"8e736a37d4b2ff4a","protocol_version":1,"version":"2026.12.14.00","watchy_error":{"unsupported_version":{"requested":99,"supported":[1]}}}
```

In these answers, `error` is for people and `watchy_error` is for programs. Errors that happen
before the daemon knows the version (such as a missing permission or invalid options) omit
`protocol_version` and have only `error` and the usual `version`. For example, an unknown option
gives this `error` text:

```text
invalid options for 'root-status': unknown field `protocol`. If it's spelled correctly, it needs a newer watchy
```

In `root-status`, `state` is `"not_watched"`, an object with `watched`, or one of the other states
in the schema. Fields ending in `_ms` are in milliseconds, fields ending in `_us` are in
microseconds, and `null` means the value is unknown. JSON can't hold non-UTF-8 paths.

## Native commands { #native }

`watchy-watch`, `watchy-query`, `watchy-sync`, `watchy-wait`, and `watchy-look-again` are
BSER-only commands for the Rust library, and only the daemon's owner can run them. Each request
names `instance_id`, so if another daemon has replaced the old one, it refuses the request with
`other_instance` before checking the version. If you are writing a client in another language, use
[Watchman's commands](watchman/commands.md) instead.

## Schemas and example messages { #schemas }

Don't confuse watchy's three version numbers:

| Number | Meaning |
| --- | --- |
| `1` | Daemon protocol version ([`/schemas/protocol/v1.json`](/schemas/protocol/v1.json)) |
| `1` | Output format of `watchy --json` ([`/schemas/json-format-1.json`](/schemas/json-format-1.json)) |
| `2026.12.14.00` | Watchman release number in every answer's `version` field |

In the repository, `crates/types/versions/golden/v1.jsonl` has an example of each message,
`crates/cli/golden/frames-v1.jsonl` has complete messages with placeholders for values that vary,
and `docs/protocol-versions.md` explains how to add a version.
