#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

set -euo pipefail

# <llm-prose>
# In a Git hook, variables such as `GIT_DIR` would point Git to the repository of the hook.
# </llm-prose>
unset "${!GIT_@}"

if [[ $# -lt 1 ]]; then
    cat >&2 <<'USAGE'
Runs Watchman's own Python and Node.js integration tests against the watchgoose daemon.

Usage: scripts/watchman-compat.sh WATCHMAN_CHECKOUT [TEST_FILTER...]

A test filter is a substring of a test's name, such as `test_subscribe`. Without one, every test
runs. The checkout is never modified: the tests run from a copy.

Environment variables:
  WATCHGOOSE_COMPAT_DIR   where the copy, the virtualenv and temporary files go. Keep this path
                          short, because the tests put Unix sockets below it (default:
                          /tmp/watchgoose-compat-$UID)
  WATCHGOOSE_BINARY       the binary to test (default: build it in release mode)
  WATCHGOOSE_COMPAT_JOBS  how many tests run at once (default: 16)
USAGE
    exit 2
fi

checkout=$(realpath "$1")
shift
if [[ ! -d $checkout/watchman/integration ]]; then
    echo "error: $checkout isn't a Watchman checkout: it has no watchman/integration directory" >&2
    exit 2
fi

repo=$(realpath "$(dirname "${BASH_SOURCE[0]}")/..")
helpers=$repo/scripts/watchman-compat
work=${WATCHGOOSE_COMPAT_DIR:-/tmp/watchgoose-compat-$UID}
mkdir -p "$work"
chmod 700 "$work"

if [[ -n ${WATCHGOOSE_BINARY:-} ]]; then
    binary=$(realpath "$WATCHGOOSE_BINARY")
else
    binary=$(cd "$repo" &&
        cargo build --release -p watchgoose-cli --message-format=json-render-diagnostics |
        python3 -I "$helpers/built_binary.py")
fi

copy=$work/src
# <llm-prose>
# We only copy and build the checkout again when `$source` changes. So uncommitted changes don't
# cause a new copy, and the tests still run from the old one. If `git rev-parse` fails, for example
# outside a Git repository, `$source` only changes when the path does.
# </llm-prose>
revision=$(git -C "$checkout" rev-parse HEAD 2>/dev/null || echo "unknown revision")
source="$checkout at $revision"
if [[ ! -e $work/prepared-from || $(cat "$work/prepared-from") != "$source" ]]; then
    # <llm-prose>
    # We remove `prepared-from` before we change the copy, and write it again once the copy is ready.
    # Otherwise, if preparing checkout B failed halfway, the file would still name the earlier
    # checkout A, and the next run for A would test the unfinished copy of B.
    # </llm-prose>
    rm -f "$work/prepared-from"
    rm -rf "$copy"
    mkdir -p "$copy"
    cp -r "$checkout/watchman" "$copy/watchman"
    if [[ ! -x $work/venv/bin/python ]]; then
        python3 -m venv "$work/venv"
    fi
    "$work/venv/bin/pip" install --quiet setuptools wheel
    (cd "$copy/watchman/python" &&
        "$work/venv/bin/python" setup.py --quiet build_ext --inplace)
    echo "$source" >"$work/prepared-from"
fi
# <llm-prose>
# Watchman's asyncio tests fail to import `WatchmanInstance`, so we put a shim in `$copy`, which
# run_tests.py adds to their Python path. We copy it on every run, because it's part of this
# repository, and can change while `$source` stays the same.
# </llm-prose>
cp "$helpers/asyncio_shims/"*.py "$copy/"

# <llm-prose>
# run_tests.py puts `$work/bin` first on the tests' PATH, so we symlink watchgoose there as
# `watchman`. The Node.js tests run `yarn`, so if yarn isn't installed but npm is, we also symlink a
# `yarn` shim that runs npm. Otherwise we remove any old shim, so that it can't shadow a yarn
# installed since.
# </llm-prose>
mkdir -p "$work/bin"
ln -sfn "$binary" "$work/bin/watchman"
if ! command -v yarn >/dev/null && command -v npm >/dev/null; then
    ln -sfn "$helpers/yarn-with-npm.sh" "$work/bin/yarn"
else
    rm -f "$work/bin/yarn"
fi

exec "$work/venv/bin/python" "$helpers/run_tests.py" \
    --work-dir "$work" \
    --expected-failures "$helpers/expected-failures.toml" \
    --jobs "${WATCHGOOSE_COMPAT_JOBS:-16}" \
    "$@"
