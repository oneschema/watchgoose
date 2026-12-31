<!-- SPDX-License-Identifier: MPL-2.0 -->

| Client | What we know |
| --- | --- |
| jj | *Tested*{ .yes } on Linux and Windows. |
| Buck2 | *Partly tested.*{ .partly } Its queries get the right answers. The test with Buck2 itself isn't finished. |
| Mercurial, Sapling, Metro, Jest | *Not tested.*{ .unknown } |
| Git's `fsmonitor-watchman.sample` hook | *Don't use it.*{ .no } See the warning below. |

!!! danger "Don't use Git's sample hook with watchy"

    With Git's own `fsmonitor-watchman.sample` hook, `git status` can miss changes after the daemon
    restarts, or when a file name isn't valid UTF-8.
