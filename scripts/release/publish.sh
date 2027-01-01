#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Publishes crates to crates.io in the order of their dependencies.
#
#     scripts/release/publish.sh libraries
#     scripts/release/publish.sh program
#
# cargo-release skips versions that crates.io already has, so this can run again after a failure.
# </llm-prose>

set -e -o pipefail

case "$1" in
    libraries) packages=(--workspace --exclude watchgoose-cli --exclude watchgoose-sim) ;;
    program) packages=(--package watchgoose-cli) ;;
    *)
        echo "usage: publish.sh libraries|program" >&2
        exit 2
        ;;
esac

# <llm-prose>
# cargo-release refuses to work without a branch, and a workflow for a tag has none.
# </llm-prose>
git checkout -B to-release

for attempt in 1 2 3; do
    if cargo release publish --publish --execute --no-confirm "${packages[@]}"; then
        exit 0
    fi
    # crates.io sometimes answers with a transient error.
    [[ "$attempt" == 3 ]] || sleep $((attempt * 15))
done
echo "error: couldn't publish the $1 after 3 attempts" >&2
exit 1
