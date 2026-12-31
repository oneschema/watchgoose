#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# A `yarn` shim that runs npm, for Watchman's Node.js tests.
#
# `scripts/watchman-compat.sh` puts it on their PATH as `yarn` if yarn isn't installed but npm is.
# The Node.js tests we run skip if `yarn --version` fails, and otherwise only use `yarn install`.
# </llm-prose>

set -euo pipefail

case ${1:-} in
--version) exec npm --version ;;
install) exec npm install --no-audit --no-fund --no-package-lock --ignore-scripts ;;
*)
    echo "error: this stand-in for yarn only supports \`install\` and \`--version\`" >&2
    exit 2
    ;;
esac
