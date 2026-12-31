<!-- SPDX-License-Identifier: MPL-2.0 -->

# The site of watchy

This directory has watchy's documentation site. It is built with [Zensical](https://zensical.org/),
and needs [uv](https://docs.astral.sh/uv/).

To look at the site while you work on it, run this in `site/`, and open <http://localhost:8000/>:

```bash
uv run zensical serve
```

To build and check it:

```bash
uv run zensical build --strict --clean
uv run python scripts/check-output.py
```

The first command writes the site to `output/`, and fails if a link or an anchor in Markdown is
broken. The second command finds the broken links that the first one doesn't look at, such as those in
templates and to files that aren't pages. It also fails if a page loads anything from another host.

## Where things are

- `mkdocs.yml` has the navigation and all settings. The public address is `site_url`, and nothing else
  names it.
- `src/` has the pages. `src/index.md` is the whole home page.
- `includes/` has passages that several pages share.
- `src/schemas/` has symlinks to the JSON Schemas in `crates/`, so that they are published unchanged. On
  Windows, turn on `core.symlinks` in Git before you build the site.
- `src/theme/css/watchy.css` has the design. Its colors are at the top, once for light and once for
  dark.
- `ext/scale.py` implements the `scale` and `changes` code blocks, and `ext/example.py`
  implements `example`.
- `overrides/` has the templates that differ from Zensical's.

## Including text

To include a file, write its path from the root of the repository:

```text
--8<-- "site/includes/tested-clients.md"
--8<-- "docs/design.md:promises"
```

The second line only includes a section. In the file, the section is between
`<!-- --8<-- [start:promises] -->` and `<!-- --8<-- [end:promises] -->`. The build fails if the file
or the section is missing.

Relative links in included text start at the page that includes it. So in `includes/`, write links
that start at `src/`, such as `/guarantees.md#limits`.

## Blocks and marks

A list of changes, with `+`, `~` or `-` before each path:

````text
```changes
- foo
+ foo/bar.rs
```
````

A scale of ticks, with the changes between two questions. Each line has a tick, then `asked`, `added`,
`changed` or `removed`, and then a text or a path. There are exactly two lines with `asked`, and the
last tick is 60 at most:

````text
```scale
9 asked Your program lists 650 files.
35 changed watchy/src/lib.rs
39 asked It asks again, and gets one.
```
````

A code block with long lines, such as messages in JSON, wraps its lines instead of scrolling if you
give it the `messages` class: ```` ``` { .text .messages } ````. The language comes first.

To show a Rust file from the repository, write an `example` block with a path that starts at the
root of the repository (the build fails if the file doesn't exist):

````text
```example
crates/watchy/examples/reload.rs
```
````

Notes are `!!! note`, `tip`, `warning`, `danger`, and `limit` for a known limit. `??? note` is a note
that is closed at first. Always give a title: `!!! limit "Late events on macOS"`.

The state of something, for example in a table, is `*Tested.*{ .yes }`, `*Partly tested.*{ .partly }`,
`*Not supported.*{ .no }` or `*Not tested.*{ .unknown }`.

## Fonts

The fonts are subsets of Noto Sans, Lilex and Adwaita Mono, all under the SIL Open Font License. The
licenses are next to them in `src/theme/fonts/`. The subsets have Latin letters, arrows, box drawing and
the marks that `watchy` prints. They were made with `pyftsubset` from fontTools, with
`--layout-features='*' --flavor=woff2`. If a page needs a character that they lack, the browser uses a
font of the system.
