#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Puts target/signed/watchgoose.exe into the same archives that upload-rust-binary-action makes for
# the other targets, and uploads them to the GitHub release. It needs TAG, TARGET and GH_TOKEN.
# </llm-prose>

set -e -u -o pipefail

prefix="$TAG-$TARGET"
cd target/signed
tar -czf "$prefix.tar.gz" watchgoose.exe
7z a "$prefix.zip" watchgoose.exe
sha256sum --binary "$prefix.tar.gz" "$prefix.zip" > "$prefix.sha256"
b2sum --binary "$prefix.tar.gz" "$prefix.zip" > "$prefix.b2"
gh release upload --clobber "$TAG" "$prefix.tar.gz" "$prefix.zip" "$prefix.sha256" "$prefix.b2"
