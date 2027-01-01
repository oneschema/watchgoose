# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Implements the `output` code block, which shows recorded terminal output with its colors.

The recordings are in `site/outputs/`, and `site/README.md` shows how to make one and how to
write the block.
</llm-prose>
"""

from __future__ import annotations

import re
from collections.abc import Iterator
from html import escape
from itertools import groupby
from pathlib import Path

from pygments import format as format_tokens
from pygments.formatters import HtmlFormatter
from pygments.lexers.shell import BashSessionLexer
from pygments.token import Generic, Text, _TokenType
from pygments_ansi_color import AnsiColorLexer
from pymdownx.superfences import SuperFencesException

REPOSITORY = Path(__file__).resolve().parent.parent.parent
ESCAPE = re.compile(r"\x1b(?:\[([0-9;]*)m)?")

# <llm-prose>
# The style sheet only has colors for these codes, which are all that the program prints.
# </llm-prose>
KNOWN_CODES = {"0", "1", "2", "36", "31;1", "32;1", "33;1", "34;1", "36;1"}


def is_command(line: str) -> bool:
    return line.startswith("$ ")


def tokens(text: str) -> Iterator[tuple[_TokenType, str]]:
    for command, lines in groupby(text.splitlines(keepends=True), is_command):
        lexer = BashSessionLexer if command else AnsiColorLexer
        for kind, value in lexer(stripnl=False).get_tokens("".join(lines)):
            yield (Generic.Output if kind is Text and not command else kind), value


def format_output(source, language, css_class, options, md, classes=None, **kwargs) -> str:
    name = source.strip()
    path = REPOSITORY / name
    if path.suffix != ".ansi" or not path.is_file():
        raise SuperFencesException(f"output: expected the path of an .ansi file, got `{name}`")
    text = path.read_text(encoding="utf-8")
    for code in ESCAPE.finditer(text):
        if code[1] not in KNOWN_CODES:
            raise SuperFencesException(f"output: `{name}` has an unknown escape code: {code[0]!r}")
    html = format_tokens(tokens(text), HtmlFormatter(nowrap=True))
    names = escape(" ".join(["highlight", *(classes or [])]))
    return f'<div class="{names}"><pre><span></span><code>{html}</code></pre></div>'
