# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Checks the built site: links, anchors and lists, and that it loads nothing from other hosts.

`zensical build --strict` already checks the links in Markdown. This also covers the
templates, the front matter, and the style sheets.
</llm-prose>
"""

import re
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urljoin, urlsplit

import yaml

SITE = Path(__file__).resolve().parent.parent
OUTPUT = SITE / "output"
LITERAL = {"pre", "script", "style"}
# <llm-prose>
# A list whose indentation is wrong ends up as text, with its dashes.
# </llm-prose>
BROKEN_LIST = re.compile(r"(?:^|\n)\s*- \S.*")
CSS_URL = re.compile(r"""url\(\s*["']?([^"')]+)""")

# <llm-prose>
# Links that say what a page is about. The browser doesn't load them.
# </llm-prose>
METADATA = {"canonical", "next", "prev"}


class Page(HTMLParser):
    def __init__(self, text: str) -> None:
        super().__init__()
        self.ids: set[str] = set()
        self.links: list[str] = []
        self.loaded: list[str] = []
        self.broken_lists: list[str] = []
        self.literal = 0
        self.feed(text)

    def handle_starttag(self, tag: str, attributes: list[tuple[str, str | None]]) -> None:
        attrs = {name: value or "" for name, value in attributes}
        self.literal += tag in LITERAL
        if "id" in attrs:
            self.ids.add(attrs["id"])
        if tag == "a" and "href" in attrs:
            self.links.append(attrs["href"])
        elif tag == "link" and not METADATA & set(attrs.get("rel", "").split()):
            self.loaded.append(attrs.get("href", ""))
        elif "src" in attrs:
            self.loaded.append(attrs["src"])

    def handle_endtag(self, tag: str) -> None:
        self.literal -= tag in LITERAL

    def handle_data(self, data: str) -> None:
        if not self.literal:
            self.broken_lists += [line.strip() for line in BROKEN_LIST.findall(data)]


def site_url() -> str:
    # <llm-prose>
    # The file has tags for Python objects, which a safe loader refuses, so only read one line.
    # </llm-prose>
    for line in (SITE / "mkdocs.yml").read_text(encoding="utf-8").splitlines():
        if line.startswith("site_url:"):
            return yaml.safe_load(line)["site_url"]
    sys.exit("mkdocs.yml has no site_url")


def output_file(path: str) -> Path:
    file = OUTPUT / unquote(path).lstrip("/")
    return file / "index.html" if path.endswith("/") or file.is_dir() else file


def main() -> None:
    if not (OUTPUT / "index.html").is_file():
        sys.exit("There is no built site. Run `uv run zensical build --strict --clean` first.")

    base = site_url()
    pages = {file: Page(file.read_text(encoding="utf-8")) for file in OUTPUT.rglob("*.html")}
    problems: list[str] = []

    def check(source: Path, target: str, *, loaded: bool) -> None:
        where = source.relative_to(OUTPUT)
        address = urljoin(urljoin(base, where.as_posix()), target)
        if not address.startswith(base):
            if loaded and not target.startswith("data:"):
                problems.append(f"{where}: loads {target} from another host")
            return
        parts = urlsplit(address)
        file = output_file(parts.path.removeprefix(urlsplit(base).path))
        if not file.is_file():
            problems.append(f"{where}: {target} doesn't exist")
        elif parts.fragment and file in pages and unquote(parts.fragment) not in pages[file].ids:
            problems.append(f"{where}: {target} has no such anchor")

    for file, page in pages.items():
        for line in page.broken_lists:
            problems.append(f"{file.relative_to(OUTPUT)}: this should be a list: {line}")
        for target in page.links:
            check(file, target, loaded=False)
        for target in page.loaded:
            check(file, target, loaded=True)
    for file in OUTPUT.rglob("*.css"):
        for target in CSS_URL.findall(file.read_text(encoding="utf-8")):
            check(file, target, loaded=True)

    if problems:
        sys.exit("\n".join(sorted(problems)))
    print(f"{len(pages)} pages are fine")


if __name__ == "__main__":
    main()
