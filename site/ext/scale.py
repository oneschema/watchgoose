# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
The code blocks `scale` and `changes`. The site's README shows how to write them.
</llm-prose>
"""

from __future__ import annotations

from dataclasses import dataclass
from html import escape

from pymdownx.superfences import SuperFencesException

# <llm-prose>
# Each kind of change has a sign as well as a color.
# </llm-prose>
SIGNS = {"added": "+", "changed": "~", "removed": "\N{MINUS SIGN}"}
KINDS = {"+": "added", "~": "changed", "-": "removed"}

# <llm-prose>
# With more ticks than this, they run together on a phone.
# </llm-prose>
MAX_TICKS = 60


@dataclass(frozen=True)
class Change:
    kind: str
    path: str
    tick: int | None = None

    def to_html(self) -> str:
        tick = "" if self.tick is None else f'<span class="change__tick">{self.tick}</span>'
        return (
            f'<li class="change change--{self.kind}">{tick}'
            f'<span class="change__sign" aria-hidden="true">{SIGNS[self.kind]}</span>'
            f'<span class="change__kind">{self.kind}</span>'
            f"<code>{escape(self.path)}</code></li>"
        )


@dataclass(frozen=True)
class Question:
    tick: int
    label: str


def format_changes(source, language, css_class, options, md, **kwargs) -> str:
    changes = []
    for line in _lines(source):
        sign, _, path = line.partition(" ")
        if sign not in KINDS or not path.strip():
            raise SuperFencesException(f"changes: expected `+`, `~` or `-` and a path, got `{line}`")
        changes.append(Change(KINDS[sign], path.strip()))
    return _list(changes)


def format_scale(source, language, css_class, options, md, **kwargs) -> str:
    changes: dict[int, Change] = {}
    questions: list[Question] = []
    for line in _lines(source):
        fields = line.split(maxsplit=2)
        if len(fields) != 3 or not fields[0].isdecimal():
            raise SuperFencesException(f"scale: expected a tick, a word and a text, got `{line}`")
        tick, word, text = int(fields[0]), fields[1], fields[2]
        if word == "asked":
            questions.append(Question(tick, text))
        elif word in SIGNS and tick not in changes:
            changes[tick] = Change(word, text, tick)
        else:
            raise SuperFencesException(
                f"scale: expected `asked`, or one of {', '.join(SIGNS)} once per tick, got `{line}`"
            )

    if len(questions) != 2:
        raise SuperFencesException("scale: expected two lines with `asked`")
    first, last = questions
    if not 1 <= first.tick < last.tick <= MAX_TICKS:
        raise SuperFencesException(f"scale: ticks must go up, and end at {MAX_TICKS} at the latest")
    if any(not first.tick < tick <= last.tick for tick in changes):
        raise SuperFencesException("scale: each change must be between the two questions")

    ticks = "".join(
        f'<i class="{_tick_class(tick, first, last, changes)}"></i>'
        for tick in range(1, last.tick + 1)
    )
    return (
        f'<div class="scale" style="--ticks: {last.tick}; --asked: {first.tick}">'
        f'<div class="scale__ruler" aria-hidden="true">{ticks}</div>'
        f'<div class="scale__questions">{_question(first)}{_question(last)}</div>'
        f"{_list(changes[tick] for tick in sorted(changes))}</div>"
    )


def _tick_class(tick: int, first: Question, last: Question, changes: dict[int, Change]) -> str:
    classes = ["scale__tick"]
    if tick in changes:
        classes.append(f"scale__tick--{changes[tick].kind}")
    if tick in (first.tick, last.tick):
        classes.append("scale__tick--asked")
    if tick > first.tick:
        classes.append("scale__tick--answered")
    return " ".join(classes)


def _question(question: Question) -> str:
    return f"<p><strong>Tick {question.tick}</strong> {escape(question.label)}</p>"


def _list(changes) -> str:
    return f'<ul class="changes">{"".join(change.to_html() for change in changes)}</ul>'


def _lines(source: str) -> list[str]:
    return [line.strip() for line in source.splitlines() if line.strip()]
