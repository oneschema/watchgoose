# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Implements the `example` code block, which shows a Rust file from the repository with
highlighting so each example has one source, compiled with the crate. It leaves out the
`// <llm-prose>` and `// </llm-prose>` lines that mark unreviewed comments, and
`site/README.md` shows how to write the block.
</llm-prose>
"""

from __future__ import annotations

from pathlib import Path

from pymdownx.highlight import Highlight
from pymdownx.superfences import SuperFencesException

REPOSITORY = Path(__file__).resolve().parent.parent.parent
REVIEW_TAGS = {"// <llm-prose>", "// </llm-prose>"}


def format_example(source, language, css_class, options, md, **kwargs) -> str:
    path = REPOSITORY / source.strip()
    if path.suffix != ".rs" or not path.is_file():
        raise SuperFencesException(f"example: expected the path of a Rust file, got `{source.strip()}`")
    lines = path.read_text(encoding="utf-8").splitlines()
    kept = [line for line in lines if line.strip() not in REVIEW_TAGS]
    return Highlight(md).highlight("\n".join(kept), "rust")
