# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Finds the path of the `watchgoose` binary in the output of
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
        if message["reason"] == "compiler-artifact" and message["target"]["name"] == "watchgoose":
        path = message["executable"]

if path is None:
    sys.exit("error: Cargo didn't build a `watchgoose` binary")
print(path)
