<!-- SPDX-License-Identifier: MPL-2.0 -->

# Releasing watchy

A release is one signed tag, such as `watchy-0.1.0`. All crates have the same version. When you push
the tag, [`release.yml`](../.github/workflows/release.yml) does the rest:

1. It checks that everything is set up. If something is missing, it lists all of it and stops before
   it publishes anything.
2. It publishes the libraries to crates.io, and drafts the GitHub release.
3. It builds the program for each target, and uploads the archives to the draft.
4. It makes the GitHub release public, and updates the release-meta repository, which has the
   download addresses and the install scripts.
5. It publishes `watchy-cli` to crates.io.

If a job fails, you can run it again. The steps skip what is already done.

## Before the first release

Until this is done, the workflow stops at its first step.

1. **Decide the crates' names.** On crates.io, `watchy` belongs to another project. The library needs
   another name, or its owner has to hand it over. In that case, the first version has to be newer
   than 0.1.2, the last version there. Nothing checks this: `cargo release` takes a version that is
   already on crates.io for ours, and skips the crate.
2. **Create the repository**, and set `repository = "https://github.com/OWNER/NAME"` in
   `[workspace.package]` of the root `Cargo.toml`. Add `repository.workspace = true` to each published
   crate.
3. **Allow publishing.** Set `publish = true` in `[workspace.package]`, and `publish = false` in
   `crates/sim/Cargo.toml`, because `watchy-sim` is only for tests.
4. **Create the GitHub environments** `release`, `release-binaries` and `site`. Let only tags that
   match `watchy-*` use the first two, and only `main` use `site`. Require an approval for `release`
   if a pushed tag alone shouldn't be enough.
5. **Set up trusted publishing** on crates.io. This only works for crates that exist, so first
   publish an empty version 0.0.0 of each one with an API token. Then add this repository and
   `release.yml` to each crate, with the environment `release-binaries` for `watchy-cli` and `release`
   for all others. After that, turn off publishing with tokens.
6. **Create the release-meta repository** with a `main` branch that has at least one commit. The
   workflow adds the files.
7. **Create a GitHub App** that can write to the contents of that repository, and install it there. In
   `release-binaries`, store its client ID as the variable `RELEASE_META_CLIENT_ID`, and its private
   key as the secret `RELEASE_META_APP_PRIVATE_KEY`.
8. **Choose the addresses.** Serve the release-meta repository at one of them with Cloudflare Pages,
   which understands its `_redirects` file. Create a second Pages project for the site, and store
   `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` as secrets in `site`. Set `site_url` in
   `site/mkdocs.yml`.
9. **Decide about signing on Windows.** With `signing = "none"`, the programs aren't signed. With
   `"signpath"`, you need a project at SignPath with the policies `release-signing` and `test-signing`,
   and its token as the secret `SIGNPATH_API_TOKEN` in `release-binaries`.
10. **Fill in [`scripts/release/config.toml`](../scripts/release/config.toml).**
11. **Tell `cargo binstall` where the archives are.** Their names start with `watchy`, and not with the
    name of the crate, so `crates/cli/Cargo.toml` needs this:

    ```toml
    [package.metadata.binstall]
    pkg-url = "{ repo }/releases/download/watchy-{ version }/watchy-{ version }-{ target }.tar.gz"
    bin-dir = "{ bin }{ binary-ext }"
    pkg-fmt = "tgz"

    [package.metadata.binstall.overrides.x86_64-apple-darwin]
    pkg-url = "{ repo }/releases/download/watchy-{ version }/watchy-{ version }-universal-apple-darwin.tar.gz"

    [package.metadata.binstall.overrides.aarch64-apple-darwin]
    pkg-url = "{ repo }/releases/download/watchy-{ version }/watchy-{ version }-universal-apple-darwin.tar.gz"
    ```

To see what is still missing, run the workflow's check yourself:

```bash
python3 scripts/release/config.py release watchy-0.1.0
python3 scripts/release/config.py site
```

## Each release

You need [cargo-release](https://github.com/crate-ci/cargo-release), and Git has to be able to sign
tags, for example with [gitsign](https://github.com/sigstore/gitsign).

1. Run all tests on each system with `python3 scripts/release-tests/run.py`.
2. If the newest protocol version hasn't been released yet, set `NEWEST_RELEASED` in
   `crates/types/versions/src/version.rs` to it. [Protocol
   versions](../docs/protocol-versions.md) says what this means for later changes.
3. In `CHANGELOG.md`, replace `Unreleased` with today's date.
4. Update the pages that say how to install watchy, and `release` in `site/mkdocs.yml`. For the first
   release, `README.md` and the site still say that there is none.
5. Commit this, and push it to `main`. Wait until CI has passed.
6. Look at what cargo-release would do:

   ```bash
   cargo release 0.1.0 --workspace
   ```

7. Run it again with `--execute`. It sets the version if it has to, commits, signs the tag, and pushes
   both. It doesn't publish anything itself.
8. Watch the workflow, and approve the environments if they ask for it. If it doesn't start, run
   `gh workflow run release.yml --ref watchy-0.1.0`.
9. Try the result: install watchy with the new `install.sh`, and run `watchy version`. It mustn't say
   that this is a development build.
10. Set the next development version, so that `watchy doctor` can tell later builds from the release:

    ```bash
    cargo release 0.2.0-dev --workspace --no-tag --execute
    ```

    Then add a section for the next version to `CHANGELOG.md`.
