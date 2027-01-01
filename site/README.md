<!-- SPDX-License-Identifier: MPL-2.0 -->

# The site of watchgoose

This directory has watchgoose's documentation site. It is built with
[Zensical](https://zensical.org/), and needs [uv](https://docs.astral.sh/uv/).

To look at the site while you work on it, run this in `site/`, and open <http://localhost:8000/>:

```bash
uv run zensical serve
```

To build and check it:

```bash
uv run zensical build --strict --clean
uv run python scripts/check-output.py
uv run python scripts/check-colors.py
```

The first command writes the site to `output/`, and fails if a link or an anchor in Markdown is
broken. The second command finds the broken links that the first one doesn't look at, such as those in
templates and to files that aren't pages. It also fails if a page loads anything from another host.
The third command checks that the colors in tables and terminal output have enough contrast, and that
people with red-green color blindness can tell them apart.

## Where things are

- `mkdocs.yml` has the navigation and all settings. The public address is `site_url`, and nothing else
  names it.
- `src/` has the pages. `src/index.md` is the whole home page.
- `includes/` has passages that several pages share.
- `src/schemas/` has symlinks to the JSON Schemas in `crates/`, so that they are published unchanged. On
  Windows, turn on `core.symlinks` in Git before you build the site.
- `scripts/draw-goose.py` draws the goose on the home page, the mark in the header, the icon, and the
  background of the pictures for link previews. Run it after you change the goose.
- `layouts/goose.yml` is the layout of those pictures. Zensical draws one for each page.
- `src/theme/css/watchgoose.css` has the design. Its colors are at the top, once for light and once
  for dark.
- `ext/example.py` implements the `example` code block, and `ext/output.py` the `output` code block.
- `outputs/` has recorded output of `watchgoose`, which the `output` code block shows.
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

To show messages between a client and the daemon, write a `messages` block. `>` marks what the client
sends, and `<` what the daemon sends (the build fails if a message isn't valid JSON):

````text
```messages
> ["watch-list"]
< {"roots":[],"version":"2026.12.14.00"}
```
````

A code block with long lines, such as messages in JSON, wraps its lines instead of scrolling if you
give it the `messages` class: ```` ``` { .text .messages } ````. The language comes first.

To show a Rust file from the repository, write an `example` block with a path that starts at the
root of the repository (the build fails if the file doesn't exist):

````text
```example
crates/gander/examples/reload.rs
```
````

To show output of `watchgoose` with its colors, record it in `site/outputs/`, with the command in
the first line:

```bash
{ echo '$ watchgoose list'; watchgoose --color always list 2>&1; } > site/outputs/list.ansi
```

Then write an `output` block with the path of the recording:

````text
```output
site/outputs/list.ansi
```
````

- Replace personal names and paths in the recording. The person in our examples is `alex`, with the
  user ID 1000, and the project is `~/project`.
- If the output has long lines, write ```` ``` { .output .messages } ````.
- The build fails if the file doesn't exist, or if it has an escape code that `watchgoose` doesn't
  use.

Notes are `!!! note`, `tip`, `warning`, `danger`, and `limit` for a known limit. `??? note` is a note
that is closed at first. Always give a title: `!!! limit "Late events on macOS"`.

The state of something, for example in a table, is `*Tested.*{ .yes }`, `*Partly tested.*{ .partly }`,
`*Not supported.*{ .no }` or `*Not tested.*{ .unknown }`.

## Fonts

The fonts are Marcellus, Alegreya Sans, Lilex and Adwaita Mono, all under the SIL Open Font License. The
licenses are next to them in `src/theme/fonts/`. If a page needs a character that they lack, the browser
uses a font of the system.

- Marcellus is the complete, unchanged file, because its name is reserved for that.
- Alegreya Sans has Latin letters, in the files that Google Fonts serves.
- Lilex and Adwaita Mono are subsets with Latin letters, arrows, box drawing and the marks that
  `watchgoose` prints. They were made with `pyftsubset` from fontTools, with
  `--layout-features='*' --flavor=woff2`.
