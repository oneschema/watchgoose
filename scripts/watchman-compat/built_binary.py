# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Finds the path of the `watchy` binary in the output of
# `cargo build --message-format=json-render-diagnostics`, and prints it. We don't assume it's in
# `target/`, because Cargo's target directory is configurable.
#
# Don't use `--message-format=json`, which puts compiler errors into the JSON that this script
# skips.
# </llm-prose>

import json
import sys

path = None
for line in sys.stdin:
    message = json.loads(line)
    # <llm-prose>
    # Cargo's message about the library in `crates/watchy` passes this check too, because the
    # library is also called `watchy`. Its `executable` is null, so `or path` leaves `path` alone.
    # </llm-prose>
    if message["reason"] == "compiler-artifact" and message["target"]["name"] == "watchy":
        path = message["executable"] or path
if path is None:
    sys.exit("error: Cargo didn't build a `watchy` binary")
print(path)
