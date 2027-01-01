<!-- SPDX-License-Identifier: MPL-2.0 -->

# Upstream issues

This document lists bugs and missing features we found in Watchman and in the crates watchgoose
uses. For operating-system defects, see [platform-defects.md](platform-defects.md).

## `serde_bser` 0.4.0

We found several decoder bugs in tests that feed arbitrary bytes to `serde_bser`. To reproduce any
case in the table below, prepend the header `00 02 00 00 00 00`, followed by the body length as a
BSER integer.

| Body | What happens |
| --- | --- |
| `02 03 ff`, a string with a length of -1 | `from_slice` panics in a debug build because an addition overflows. |
| `02 06` and 2^40 as an `i64` | `from_reader` tries to allocate 1 TiB, and the process aborts. |
| `0b 00 03 00 05` and 20,000,000 as an `i32`, a _template_ (a compact list of objects) without keys | 9 bytes decode into 20 million objects. |
| `07` and a NaN | The decoder accepts it. The BSER documentation doesn't mention NaN, and JSON has no way to represent it. |

Two more bugs affect header decoding and serialization:

- If the header reports a message length of `i64::MAX` bytes, a debug build panics because of an
  overflow.
- `serialize` never returns if the writer returns `Ok(0)`.

`serde_bser` is also missing several features, so watchgoose implements them itself in
`crates/cli/src/bser.rs`:

- BSER version 1, which shares version 2's body format and differs only in the header.
- Setting capabilities in the header when encoding, and writing byte strings instead of UTF-8
  strings for clients that ask for them.
- Encoding templates, which Watchman uses for lists of files.
- A public error type, so a caller can distinguish an incomplete message from an invalid one.

## `rustix` 1.1.7

On Linux, `net::sockopt::socket_peercred` has undefined behavior when the kernel can't see the
peer's process. That happens when the peer isn't in the caller's PID namespace (for example, when a
daemon in a container receives a connection from the host), in which case the kernel reports
process ID 0.

The problem is that `socket_peercred` copies the kernel's `struct ucred` into a `UCred` and calls
`assume_init` on it. Because `UCred` holds a `Pid`, which wraps a `NonZeroI32`, 0 isn't a valid
value. In our tests, the caller got an `Err` with the user ID as its error number, even though the
system call had succeeded.

`UCred::pid` should be an `Option<Pid>`. Watchgoose uses `nix` instead.

## `libc`

On illumos, `libc` provides `port_associate` and `PORT_SOURCE_FILE`, but omits `struct file_obj`
and the accompanying `FILE_*` constants. Watchgoose defines them in `crates/sys/src/illumos.rs`.

## Watchman

In each of these cases, Watchman returns a wrong response without saying so. We measured the first
case with v2026.12.14.00. We measured the others with version 4.9.0 on Linux, and the current
source (commit `fcdb502a2`) has the same logic.

- **On macOS, responses can leave out changes while `fseventsd` is behind.** When that happens, the
  event for Watchman's cookie file can arrive before the event for an earlier change. We created a
  file two directories below the root and queried Watchman for changes while another process
  replaced one path about 7,000 times per second. Out of 73 responses, 12 left the new file out
  without a warning, and the missing files were reported up to six minutes later. (This is
  `fsevents-order` in [platform-defects.md](platform-defects.md#macos).)
- **Events dropped during a crawl are forgotten.** When Watchman finishes reading the whole tree (a
  _crawl_), it clears `shouldRecrawl` even if `scheduleRecrawl` set that flag while the crawl was
  running (`root/iothread.cpp:76`). We created files in 800 directories while Watchman was reading
  them so that the queue overflowed, and between 363 and 530 of the last 800 files stayed missing.
- **Files in a directory with mode 0444 are missing.** They stay missing after `chmod 755`.
- **A write through one hard link leaves the old size on the other hard links.**
- **If a file system is mounted over a watched directory, Watchman still reports the old contents.**
- **A failed query still moves its named cursor,** so the next query leaves out changes.
  `Clock.cpp:196` moves the cursor before the query runs.
