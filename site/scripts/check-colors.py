# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Checks the colors of marks and terminal output in both color schemes: each one must have enough
contrast on the background of code, and no two may look alike, also with red-green color blindness.
</llm-prose>
"""

import math
import re
import sys
from itertools import combinations
from pathlib import Path

CSS = Path(__file__).resolve().parent.parent / "src/theme/css/watchgoose.css"
SCHEMES = ("default", "slate")
BACKGROUND = "band"
TEXT = ("ink", "ink-soft")
COLORS = ("green", "yellow", "red", "cyan", "blue")

MIN_CONTRAST = 4.5

# <llm-prose>
# For each kind of vision, the smallest distance between two colors (in OKLab, times 100), and the
# matrix that simulates it in linear RGB, from Machado et al. (2009).
# </llm-prose>
VISION = {
    "normal vision": (6, ((1, 0, 0), (0, 1, 0), (0, 0, 1))),
    "deuteranopia": (
        5,
        ((0.367322, 0.860646, -0.227968), (0.280085, 0.672501, 0.047413), (-0.01182, 0.04294, 0.968881)),
    ),
    "protanopia": (
        5,
        ((0.152286, 1.052583, -0.204868), (0.114503, 0.786281, 0.099216), (-0.003882, -0.048116, 1.051998)),
    ),
}

LINEAR_TO_LMS = (
    (0.4122214708, 0.5363325363, 0.0514459929),
    (0.2119034982, 0.6806995451, 0.1073969566),
    (0.0883024619, 0.2817188376, 0.6299787005),
)
LMS_TO_OKLAB = (
    (0.2104542553, 0.7936177850, -0.0040720468),
    (1.9779984951, -2.4285922050, 0.4505937099),
    (0.0259040371, 0.7827717662, -0.8086757660),
)

Vector = tuple[float, ...]


def dot(a: Vector, b: Vector) -> float:
    return sum(x * y for x, y in zip(a, b, strict=True))


def multiply(matrix: tuple[Vector, ...], vector: Vector) -> Vector:
    return tuple(dot(row, vector) for row in matrix)


def linear(color: str) -> Vector:
    channels = (int(color[i : i + 2], 16) / 255 for i in (1, 3, 5))
    return tuple(c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in channels)


def contrast(a: Vector, b: Vector) -> float:
    dark, light = sorted(dot((0.2126, 0.7152, 0.0722), color) for color in (a, b))
    return (light + 0.05) / (dark + 0.05)


def oklab(color: Vector) -> Vector:
    return multiply(LMS_TO_OKLAB, tuple(math.cbrt(c) for c in multiply(LINEAR_TO_LMS, color)))


def simulate(color: Vector, matrix: tuple[Vector, ...]) -> Vector:
    return tuple(min(1.0, max(0.0, c)) for c in multiply(matrix, color))


def palette(css: str, scheme: str) -> dict[str, Vector]:
    block = re.search(rf'^\[data-md-color-scheme="{scheme}"\] \{{(.*?)^\}}', css, re.DOTALL | re.MULTILINE)
    if block is None:
        sys.exit(f"{CSS.name} has no colors for the scheme `{scheme}`")
    found = dict(re.findall(r"--([\w-]+): (#[0-9a-f]{6});", block[1]))
    missing = {BACKGROUND, *TEXT, *COLORS} - found.keys()
    if missing:
        sys.exit(f"{scheme}: no color for {', '.join(sorted(missing))}")
    return {name: linear(color) for name, color in found.items()}


def main() -> None:
    css = CSS.read_text(encoding="utf-8")
    problems: list[str] = []
    for scheme in SCHEMES:
        colors = palette(css, scheme)
        for name in TEXT + COLORS:
            ratio = contrast(colors[name], colors[BACKGROUND])
            if ratio < MIN_CONTRAST:
                problems.append(f"{scheme}: {name} has a contrast of {ratio:.2f}, less than {MIN_CONTRAST}")
        for vision, (least, matrix) in VISION.items():
            seen = {name: oklab(simulate(colors[name], matrix)) for name in COLORS}
            for a, b in combinations(COLORS, 2):
                distance = 100 * math.dist(seen[a], seen[b])
                if distance < least:
                    problems.append(f"{scheme}: {a} and {b} are too close for {vision}: {distance:.1f}, less than {least}")

    if problems:
        sys.exit("\n".join(problems))
    print("The colors are fine")


if __name__ == "__main__":
    main()
