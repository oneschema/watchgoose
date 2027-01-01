# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Implements the `messages` code block, which shows JSON messages in color. `>` marks a message that a
client sends, and `<` one that the daemon sends. A line can also be a shell command (`$ `), or JSON
without a mark. The build fails if a message isn't valid JSON.
</llm-prose>
"""

from __future__ import annotations

import json
from html import escape

from pygments import format as format_tokens
from pygments import highlight
from pygments.formatters import HtmlFormatter
from pygments.lexers.data import JsonLexer
from pygments.lexers.shell import BashSessionLexer
from pygments.token import Punctuation
from pymdownx.superfences import SuperFencesException

DIRECTIONS = {"> ": "sent", "< ": "received"}


def format_json(message: str) -> str:
    # <llm-prose>
    # Each part ends with a comma. On wide screens, lines only break between parts.
    # </llm-prose>
    parts = [[]]
    for kind, value in JsonLexer(ensurenl=False).get_tokens(message):
        if value.isspace() and not parts[-1] and len(parts) > 1:
            parts[-2].append((kind, value))
            continue
        pieces = value.split(",") if kind in Punctuation else [value]
        for piece in pieces[:-1]:
            parts[-1].append((kind, piece + ","))
            parts.append([])
        if pieces[-1]:
            parts[-1].append((kind, pieces[-1]))
    formatter = HtmlFormatter(nowrap=True)
    return "<wbr>".join(f'<span class="part">{format_tokens(part, formatter)}</span>' for part in parts)


def format_line(line: str) -> str:
    direction = DIRECTIONS.get(line[:2])
    message = line[2:] if direction else line
    if direction or message.startswith(("{", "[")):
        try:
            json.loads(message)
        except json.JSONDecodeError as error:
            raise SuperFencesException(f"messages: `{line}` isn't valid JSON: {error}") from error
        mark = f'<span class="{direction}">{escape(line[:2])}</span>' if direction else ""
        return f'<span class="message">{mark}{format_json(message)}</span>'
    return highlight(line, BashSessionLexer(), HtmlFormatter(nowrap=True))


def format_messages(source, language, css_class, options, md, **kwargs) -> str:
    html = "".join(map(format_line, source.splitlines()))
    return f'<div class="highlight messages"><pre><span></span><code>{html}</code></pre></div>'
