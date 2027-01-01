#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

# <llm-prose>
# Adds a release to a checkout of the release-meta repository, which is the current directory.
# mukti downloads every archive for its checksum, so the GitHub release must be public already.
#
# It needs MUKTI (the path of mukti-bin), VERSION, RELEASE_URL, ARCHIVE_PREFIX, BASE_URL and DOCS_URL.
# </llm-prose>

set -e -u -o pipefail

# <llm-prose>
# Each line has a target, a format, and the alias in addresses such as /latest/linux.
# release.yml builds these targets.
# </llm-prose>
archives='
x86_64-unknown-linux-gnu tar.gz linux
x86_64-unknown-linux-musl tar.gz linux-musl
aarch64-unknown-linux-gnu tar.gz linux-arm
aarch64-unknown-linux-musl tar.gz linux-arm-musl
universal-apple-darwin tar.gz mac
x86_64-pc-windows-msvc zip windows
x86_64-pc-windows-msvc tar.gz windows-tar
aarch64-pc-windows-msvc zip windows-arm
aarch64-pc-windows-msvc tar.gz windows-arm-tar
x86_64-unknown-illumos tar.gz illumos
'
release_args=()
redirect_args=()
while read -r target format alias; do
    [[ -n "$target" ]] || continue
    release_args+=(--archive "$target:$format=watchgoose-$VERSION-$target.$format")
    redirect_args+=(--alias "$alias=$target:$format")
done <<< "$archives"

# mukti doesn't add a project by itself.
if [[ ! -e releases.json ]]; then
    echo '{"projects": {"watchgoose": {"latest": null, "ranges": {}}}}' > releases.json
fi

"$MUKTI" --json releases.json add-release \
    --version "$VERSION" \
    --release-url "$RELEASE_URL" \
    --archive-prefix "$ARCHIVE_PREFIX" \
    "${release_args[@]}"
"$MUKTI" --json releases.json generate-redirects --flavor cloudflare "${redirect_args[@]}" .
echo "/ $DOCS_URL 302" >> _redirects
"$MUKTI" --json releases.json generate-install-manifests .
"$MUKTI" --json releases.json generate-install-scripts \
    --bin-name watchgoose \
    --base-url "$BASE_URL" \
    --docs-url "$DOCS_URL" \
    --env-prefix WATCHGOOSE_INSTALL \
    .

# <llm-prose>
# With this, a browser shows the scripts instead of downloading them.
# </llm-prose>
cat > _headers <<'HEADERS'
/install.sh
  Content-Type: text/plain; charset=utf-8

/install.ps1
  Content-Type: text/plain; charset=utf-8
HEADERS
