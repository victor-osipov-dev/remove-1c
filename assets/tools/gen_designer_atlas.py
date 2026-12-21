#!/usr/bin/env python3
"""Generate assets/designer_icons.atlas with original procedural icon sprites.

The atlas format is unchanged (`DSGN` + u16 width + u16 height + 4 pad bytes +
RGBA8 pixels). Every pixel is drawn by this script from simple geometric
primitives; no external screenshots, icon files or third-party artwork are
used. Sprite rectangles and layout offsets are read from `src/ui/designer_skin.rs`
so the atlas stays in sync with the Rust sprite list.
"""
import os
import re
import struct

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def parse_sprites():
    skin = os.path.join(ROOT, "src", "ui", "designer_skin.rs")
    with open(skin, "r", encoding="utf-8") as f:
        text = f.read()
    enum_match = re.search(r"pub enum Spr\s*\{(.*?)\n\}", text, re.S)
    names = re.findall(r"^\s*([A-Z][A-Za-z0-9_]*)\s*,", enum_match.group(1), re.M)
    start = text.index("const SPRITES:")
    block = text[start:text.index("];", start)]
    rows = [
        tuple(float(v) for v in m)
        for m in re.findall(
            r"\(([-\d.]+),\s*([-\d.]+),\s*([-\d.]+),\s*([-\d.]+),\s*([-\d.]+),\s*([-\d.]+)\)",
            block,
        )
    ]
    if len(names) != len(rows):
        raise SystemExit(f"enum has {len(names)} variants but SPRITES has {len(rows)} rows")
    return list(zip(names, rows))


PALETTE = {
    "blue": (54, 104, 166, 255),
    "light": (102, 150, 204, 255),
    "brown": (126, 96, 42, 255),
    "gold": (202, 150, 34, 255),
    "gray": (112, 112, 112, 255),
    "green": (48, 138, 78, 255),
    "red": (176, 64, 56, 255),
}


class Canvas:
    def __init__(self, width, height):
        self.width = width
        self.height = height
        self.pixels = bytearray(width * height * 4)

    def put(self, x, y, color):
        x, y = int(x), int(y)
        if 0 <= x < self.width and 0 <= y < self.height:
            i = (y * self.width + x) * 4
            self.pixels[i:i + 4] = bytes(color)

    def rect(self, x, y, w, h, color):
        for yy in range(max(0, y), min(self.height, y + h)):
            for xx in range(max(0, x), min(self.width, x + w)):
                self.put(xx, yy, color)

    def frame(self, x, y, w, h, color):
        if w <= 0 or h <= 0:
            return
        self.rect(x, y, w, 1, color)
        self.rect(x, y + h - 1, w, 1, color)
        self.rect(x, y, 1, h, color)
        self.rect(x + w - 1, y, 1, h, color)

    def line(self, x0, y0, x1, y1, color):
        dx = abs(x1 - x0)
        dy = -abs(y1 - y0)
        sx = 1 if x0 < x1 else -1
        sy = 1 if y0 < y1 else -1
        err = dx + dy
        while True:
            self.put(x0, y0, color)
            if x0 == x1 and y0 == y1:
                break
            e2 = 2 * err
            if e2 >= dy:
                err += dy
                x0 += sx
            if e2 <= dx:
                err += dx
                y0 += sy

    def circle(self, cx, cy, r, color):
        for y in range(int(cy - r), int(cy + r) + 1):
            for x in range(int(cx - r), int(cx + r) + 1):
                if (x - cx) ** 2 + (y - cy) ** 2 <= r * r:
                    self.put(x, y, color)


def draw_icon(canvas, name, x, y, w, h):
    """Draw a simple original glyph in the sprite rectangle at (x, y)."""
    c1 = PALETTE["blue"]
    c2 = PALETTE["brown"]
    c3 = PALETTE["gray"]
    c4 = PALETTE["gold"]
    low = name.lower()

    def pad(margin=2):
        return x + margin, y + margin, max(1, w - margin * 2), max(1, h - margin * 2)

    if low == "pxwhite":
        canvas.rect(x, y, w, h, (255, 255, 255, 255))
        return
    if low == "appicon":
        canvas.rect(x + 1, y + 1, w - 2, h - 2, c1)
        canvas.rect(x + 3, y + 3, w - 6, h - 6, PALETTE["light"])
        canvas.rect(x + w // 2 - 1, y + 4, 2, h - 8, c4)
        canvas.rect(x + 4, y + h // 2 - 1, w - 8, 2, c4)
        return
    if low == "expplus":
        canvas.circle(x + w // 2, y + h // 2, min(w, h) / 2 - 1, c2)
        canvas.rect(x + w // 2 - 2, y + h // 2 - 1, 5, 2, (255, 255, 255, 255))
        canvas.rect(x + w // 2 - 1, y + h // 2 - 2, 2, 5, (255, 255, 255, 255))
        return
    if low == "expminus":
        canvas.circle(x + w // 2, y + h // 2, min(w, h) / 2 - 1, c2)
        canvas.rect(x + w // 2 - 2, y + h // 2 - 1, 5, 2, (255, 255, 255, 255))
        return
    if "clear" in low or "close" in low or "delete" in low:
        canvas.line(x + 2, y + 2, x + w - 3, y + h - 3, c3)
        canvas.line(x + w - 3, y + 2, x + 2, y + h - 3, c3)
        return
    if "plus" in low or "new" in low or "add" in low:
        bx, by, bw, bh = pad(2)
        canvas.frame(bx, by, bw, bh, c1)
        canvas.rect(x + w // 2 - 1, y + 3, 2, h - 6, c1)
        canvas.rect(x + 3, y + h // 2 - 1, w - 6, 2, c1)
        return
    if "pencil" in low:
        canvas.line(x + 2, y + h - 3, x + w - 3, y + 2, c2)
        canvas.line(x + 3, y + h - 3, x + w - 3, y + 3, c4)
        return
    if "copy" in low or "tabs" in low:
        canvas.frame(x + 1, y + 1, w - 4, h - 2, c1)
        canvas.frame(x + 3, y + 3, w - 4, h - 2, c2)
        return
    if "up" in low or "prev" in low:
        canvas.line(x + 2, y + h // 2, x + w // 2, y + 2, c1)
        canvas.line(x + w - 3, y + h // 2, x + w // 2, y + 2, c1)
        canvas.line(x + 2, y + h - 3, x + w // 2, y + h // 2 + 1, c1)
        canvas.line(x + w - 3, y + h - 3, x + w // 2, y + h // 2 + 1, c1)
        return
    if "down" in low or "next" in low:
        canvas.line(x + 2, y + h // 2, x + w // 2, y + h - 3, c1)
        canvas.line(x + w - 3, y + h // 2, x + w // 2, y + h - 3, c1)
        canvas.line(x + 2, y + 2, x + w // 2, y + h // 2 - 1, c1)
        canvas.line(x + w - 3, y + 2, x + w // 2, y + h // 2 - 1, c1)
        return
    if "find" in low or "search" in low or "question" in low:
        r = max(1, min(w, h) // 3)
        canvas.circle(x + w // 2, y + h // 2 - 1, r, c1)
        if low == "question":
            canvas.rect(x + w // 2 - 1, y + 3, 2, h // 2, (255, 255, 255, 255))
        else:
            canvas.line(x + w // 2 + r - 1, y + h // 2 + r - 2, x + w - 3, y + h - 3, c2)
        return
    if "person" in low:
        canvas.circle(x + w // 2, y + h // 4 + 1, max(1, w // 4), c1)
        canvas.rect(x + 3, y + h // 2 + 1, w - 6, h // 2 - 2, c1)
        return
    if "diagram" in low:
        canvas.rect(x + w // 2 - 1, y + 2, 2, h - 4, c3)
        canvas.rect(x + 2, y + 2, w // 2, 2, c3)
        canvas.rect(x + w // 2, y + h - 4, w // 2 - 2, 2, c3)
        return
    if "table" in low or "list" in low:
        canvas.frame(x + 1, y + 2, w - 2, h - 4, c1)
        line_y = y + 4
        while line_y < y + h - 3:
            canvas.rect(x + 3, line_y, w - 6, 1, c1)
            line_y += 3
        return
    if "db" in low or "disk" in low or "save" in low:
        canvas.frame(x + 1, y + 1, w - 2, h - 2, c2)
        canvas.rect(x + 3, y + 2, w - 6, 3, PALETTE["light"])
        canvas.rect(x + 3, y + h - 5, w - 6, 3, c3)
        return
    if "open" in low or "folder" in low:
        canvas.rect(x + 1, y + 4, w - 2, h - 5, c4)
        canvas.frame(x + 1, y + 4, w - 2, h - 5, c2)
        canvas.rect(x + 3, y + 2, w // 2, 2, c4)
        return
    if "print" in low:
        canvas.rect(x + 2, y + 4, w - 4, h - 6, c3)
        canvas.rect(x + 3, y + 2, w - 6, 3, (255, 255, 255, 255))
        canvas.frame(x + 3, y + 2, w - 6, 3, c3)
        return
    if "paste" in low or "doc" in low or "forms" in low or "report" in low or "template" in low:
        canvas.frame(x + 2, y + 1, w - 4, h - 2, c1)
        for row in (3, h // 2, h - 4):
            if 3 < h - 2:
                canvas.rect(x + 4, y + row, max(1, w - 8), 1, c1)
        return
    if "undo" in low or "redo" in low:
        direction = 1 if "redo" in low else -1
        if direction < 0:
            canvas.line(x + 3, y + h // 2, x + w - 3, y + h // 2, c1)
            canvas.line(x + 3, y + h // 2, x + 6, y + h // 2 - 2, c1)
            canvas.line(x + 3, y + h // 2, x + 6, y + h // 2 + 2, c1)
        else:
            canvas.line(x + 3, y + h // 2, x + w - 3, y + h // 2, c1)
            canvas.line(x + w - 3, y + h // 2, x + w - 6, y + h // 2 - 2, c1)
            canvas.line(x + w - 3, y + h // 2, x + w - 6, y + h // 2 + 2, c1)
        return
    if "cut" in low:
        canvas.circle(x + 3, y + h - 4, 1, c2)
        canvas.circle(x + w - 4, y + h - 4, 1, c2)
        canvas.line(x + 3, y + h - 4, x + w - 3, y + 3, c2)
        canvas.line(x + w - 4, y + h - 4, x + 3, y + 3, c2)
        return
    if "pin" in low or "dropdown" in low:
        canvas.line(x + 1, y + h - 2, x + w // 2, y + 2, c2)
        canvas.line(x + w - 2, y + h - 2, x + w // 2, y + 2, c2)
        return

    # Generic object/register glyph: a small framed tile with a distinct inner mark.
    color = c1 if (len(low) % 2 == 0) else c2
    canvas.frame(x + 1, y + 1, w - 2, h - 2, color)
    if w >= 8 and h >= 8:
        canvas.rect(x + 3, y + 3, max(1, w - 6), 2, c4)
        canvas.rect(x + 3, y + 6, max(1, w - 8), max(1, h - 9), PALETTE["gray"])
    else:
        canvas.rect(x + w // 2, y + 2, 1, max(1, h - 4), color)


def main():
    width, height = 256, 68
    canvas = Canvas(width, height)
    for name, (_, _, sw, sh, ax, ay) in parse_sprites():
        draw_icon(canvas, name, int(ax), int(ay), int(sw), int(sh))
    out = bytearray(b"DSGN")
    out += struct.pack("<HH", width, height)
    out += b"\0\0\0\0"
    out += canvas.pixels
    out_path = os.path.join(ROOT, "assets", "designer_icons.atlas")
    with open(out_path, "wb") as f:
        f.write(out)
    print(f"wrote {out_path} ({len(out)} bytes, {width}x{height})")


if __name__ == "__main__":
    main()
