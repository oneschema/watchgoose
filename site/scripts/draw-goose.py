# SPDX-License-Identifier: MPL-2.0

"""
<llm-prose>
Draws the goose of the site from tiles: the picture on the home page, the mark in the header, and
the icons. The mark and the icons are the head of the picture. Also draws the background of the
pictures that link previews show, where the goose fades out towards the text.
</llm-prose>
"""

import struct
import zlib
from pathlib import Path

GOOSE = """
..................
...........###....
..........##k##GG.
..........#####G..
..........###.....
..........###.....
..........####....
..##......####....
..####...#####....
...###########....
...##wwwww####....
....##wwww####....
.....########.....
.......G..G.......
......GG.GG.......
..................
""".split()
HEAD = [row[9:17] for row in GOOSE[:8]]

COLORS = {
    "#": ["#ffffff", "#e3ebf9", "#f6f9ff"],
    "w": ["#b9cdec", "#a7bfe4"],
    "k": ["#0c1b3a"],
    "G": ["#f2c14e", "#f7d27a"],
    ".": ["#1c4187", "#19397a", "#234b96"],
}
FLAT = {"#": ["#ffffff"], "G": ["#f2c14e"]}


def tiles(grid, size, gap, colors):
    side = size - gap
    for y, row in enumerate(grid):
        for x, tile in enumerate(row):
            if tile in colors:
                color = colors[tile][(x * 3 + y * 5) % len(colors[tile])]
                left, top = x * size + gap / 2, y * size + gap / 2
                yield f'<path fill="{color}" d="M{left:g} {top:g}h{side:g}v{side:g}h-{side:g}z"/>'


def png(grid, size, margin, colors, ground):
    """Each tile is `size` pixels wide, and the ground goes around them."""
    width = len(grid[0]) * size + 2 * margin
    rows = [[ground] * width for _ in range(width)]
    for y in range(len(grid) * size + margin):
        for x in range(len(grid[0]) * size):
            # <llm-prose>
            # The neck goes on to the lower edge.
            # </llm-prose>
            tile = grid[min(y // size, len(grid) - 1)][x // size]
            if tile in colors:
                rows[y + margin][x + margin] = colors[tile][0]
    return encode(rows)


def encode(rows):
    """Rows of colors such as `#0c1b3a`, as a PNG."""
    pixels = b"".join(b"\0" + b"".join(bytes.fromhex(color[1:]) for color in row) for row in rows)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", len(rows[0]), len(rows), 8, 2, 0, 0, 0)
    chunks = chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(pixels, 9)) + chunk(b"IEND", b"")
    return b"\x89PNG\r\n\x1a\n" + chunks


def backdrop(ground):
    width, height, size, gap = 2400, 1260, 76, 6
    left, top = width - size * len(GOOSE[0]) + 48, 24 - size // 2
    # The strength of each color beside the text, and how much is added up to the right edge.
    strengths = {".": (0.06, 0.5), "#": (0.15, 0.65), "w": (0.15, 0.55), "G": (0.2, 0.75), "k": (1, 0)}
    rows = [[ground] * width for _ in range(height)]
    for y in range(-1, height // size + 2):
        for x in range(-left // size, len(GOOSE[0]) + 1):
            on_goose = 0 <= y < len(GOOSE) and 0 <= x < len(GOOSE[0])
            tile = GOOSE[y][x] if on_goose else "."
            start = left + x * size
            least, more = strengths[tile]
            strength = least + more * max(0, min(1, (start - 960) / 1240))
            color = COLORS[tile][(x * 3 + y * 5) % len(COLORS[tile])]
            pairs = zip(bytes.fromhex(ground[1:]), bytes.fromhex(color[1:]))
            mixed = "#" + "".join(f"{round(a + (b - a) * strength):02x}" for a, b in pairs)
            columns = slice(max(start + gap // 2, 0), max(min(start + size - gap // 2, width), 0))
            for row in rows[max(top + y * size + gap // 2, 0) : max(top + (y + 1) * size - gap // 2, 0)]:
                row[columns] = [mixed] * len(row[columns])
    return encode(rows)


def svg(attributes, content):
    return f'<svg {attributes} xmlns="http://www.w3.org/2000/svg">{"".join(content)}</svg>\n'


site = Path(__file__).parent.parent
license = "SPDX-License-Identifier: MPL-2.0"
width, height = 20 * len(GOOSE[0]), 20 * len(GOOSE)
picture = svg(f'viewBox="0 0 {width} {height}"', tiles(GOOSE, 20, 2, COLORS))
(site / "src/static/goose.svg").write_text(f"<!-- {license} -->\n{picture}")
ground = '<path fill="#12306b" d="M0 0h16v16H0z"/>'
icon = svg('viewBox="0 0 16 16" shape-rendering="crispEdges"', [ground, *tiles(HEAD, 2, 0, FLAT)])
(site / "src/static/favicon.svg").write_text(f"<!-- {license} -->\n{icon}")
(site / "src/static/favicon-32.png").write_bytes(png(HEAD, 4, 0, FLAT, "#12306b"))
(site / "src/static/apple-touch-icon.png").write_bytes(png(HEAD, 20, 10, FLAT, "#12306b"))
mark = svg('class="logo" viewBox="2 2 14 14" aria-hidden="true"', tiles(HEAD, 2, 0.3, FLAT))
(site / "overrides/partials/logo.html").write_text(f"{{#- {license} -#}}\n{mark}")
(site / "layouts/goose.png").write_bytes(backdrop("#0c1b3a"))
