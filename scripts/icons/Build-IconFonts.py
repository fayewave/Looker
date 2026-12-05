"""Builds Looker's fallback icon fonts (native/assets/Fonts/LookerIcons<N>.ttf) for Windows 10.

Looker draws its icons with Segoe Fluent Icons, which only Windows 11 has. On Windows 10 the icon text formats use
these fonts instead: Microsoft's Fluent UI System Icons (MIT, github.com/microsoft/fluentui-system-icons), each icon
put at the Segoe code point Looker already draws (icons.tsv), so no drawing code changes. One font per design size:
Looker's icon formats are 10, 12, 14, 16, 18 and 96 DIPs; Segoe's glyphs fill more of the em than Fluent's, so each
format takes Fluent's next size up (SIZES) and the outlines are scaled by one factor per font (the median of Segoe's
bounding box over Fluent's across the icons), keeping strokes even.

    python -I scripts/icons/Build-IconFonts.py [--sheet out.png]

Needs fontTools (and Pillow for --sheet: Segoe beside each fallback glyph, to check the mapping by eye). The
source fonts are downloaded once from a pinned commit into %LOCALAPPDATA%\\Looker\\fluent-icons and checked by
SHA-256. Reads C:\\Windows\\Fonts\\SegoeIcons.ttf for the scale only (nothing of it goes into the output).
"""
import argparse
import hashlib
import json
import os
import statistics
import sys
import urllib.request
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

COMMIT = "a3de63245b4fa49c30e20d9838593a105affe774"
SOURCES = {
    "FluentSystemIcons-Regular.ttf": "dcbc53cef37733e7b872c9909aec4d09dab7583879ccebc6c8574236280f1efb",
    "FluentSystemIcons-Filled.ttf": "4bca8bf545d00b7a12c226748d78fd483a77fa314c45dbaed1fedd56cb275eaf",
    "FluentSystemIcons-Regular.json": None,
    "FluentSystemIcons-Filled.json": None,
    "LICENSE": "69bc45dc42b9acb96a69823adbc6ae538374e3c0bde169b855b32c48eaaef52f",
}
# Fluent design size per output font; gfx.rs picks the font by the format's size (icon_family).
SIZES = [12, 16, 20, 24, 48]
# The Segoe sizes each output font stands in for (for the scale and the sheet).
SEGOE_SIZE = {12: 10, 16: 13, 20: 16, 24: 18, 48: 96}
EM = 500

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
OUT = ROOT / "native" / "assets" / "Fonts"
SEGOE = Path(r"C:\Windows\Fonts\SegoeIcons.ttf")


def sources() -> Path:
    cache = Path(os.environ.get("LOCALAPPDATA", ".")) / "Looker" / "fluent-icons" / COMMIT[:12]
    cache.mkdir(parents=True, exist_ok=True)
    for name, sha in SOURCES.items():
        path = cache / name
        if not path.exists():
            folder = "" if name == "LICENSE" else "fonts/"
            url = f"https://raw.githubusercontent.com/microsoft/fluentui-system-icons/{COMMIT}/{folder}{name}"
            print("downloading", url)
            urllib.request.urlretrieve(url, path)
        if sha and hashlib.sha256(path.read_bytes()).hexdigest() != sha:
            sys.exit(f"{path}: SHA-256 doesn't match the pinned one")
    return cache


def read_map():
    rows = []
    for line in (HERE / "icons.tsv").read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        code, name, style, *_ = line.split("\t")
        rows.append((int(code, 16), name, {"r": "regular", "f": "filled"}[style]))
    return rows


def bounds(glyphset, name):
    pen = BoundsPen(glyphset)
    glyphset[name].draw(pen)
    return pen.bounds


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sheet", help="write a PNG comparing Segoe with every fallback glyph")
    args = ap.parse_args()
    src = sources()
    fonts, names = {}, {}
    for style in ("regular", "filled"):
        cap = style.capitalize()
        fonts[style] = TTFont(src / f"FluentSystemIcons-{cap}.ttf")
        names[style] = json.loads((src / f"FluentSystemIcons-{cap}.json").read_text(encoding="utf-8"))
    segoe = TTFont(SEGOE)
    seg_cmap, seg_set = segoe.getBestCmap(), segoe.getGlyphSet()
    seg_em = segoe["head"].unitsPerEm
    rows = read_map()

    def pick(name, style, size):
        """The Fluent glyph name for `name` nearest to `size` (larger first on ties)."""
        have = []
        for s in (10, 12, 16, 20, 24, 28, 32, 48):
            key = f"ic_fluent_{name}_{s}_{style}"
            if key in names[style]:
                have.append((abs(s - size), -s, key))
        if not have:
            sys.exit(f"no Fluent icon {name} ({style})")
        key = min(have)[2]
        cmap = fonts[style].getBestCmap()
        return cmap[names[style][key]], key

    built = {}
    for size in SIZES:
        picks = [(code, style, *pick(name, style, size)) for code, name, style in rows]
        ratios = []
        for code, style, glyph, _ in picks:
            sb, fb = bounds(seg_set, seg_cmap[code]), bounds(fonts[style].getGlyphSet(), glyph)
            if sb and fb:
                s = max(sb[2] - sb[0], sb[3] - sb[1]) / seg_em
                f = max(fb[2] - fb[0], fb[3] - fb[1]) / fonts[style]["head"].unitsPerEm
                ratios.append(s / f)
        k = statistics.median(ratios)
        order = [".notdef"] + [f"u{code:04X}" for code, *_ in picks]
        glyphs, metrics, cmap = {}, {}, {}
        glyphs[".notdef"] = TTGlyphPen(None).glyph()
        metrics[".notdef"] = (EM, 0)
        for code, style, glyph, key in picks:
            pen = TTGlyphPen(None)
            c = EM / 2
            upem = fonts[style]["head"].unitsPerEm
            t = TransformPen(pen, (k * EM / upem, 0, 0, k * EM / upem, c - k * c, c - k * c))
            fonts[style].getGlyphSet()[glyph].draw(t)
            name = f"u{code:04X}"
            glyphs[name] = pen.glyph()
            metrics[name] = (EM, 0)
            cmap[code] = name
        family = f"Looker Icons {size}"
        fb = FontBuilder(EM, isTTF=True)
        fb.setupGlyphOrder(order)
        fb.setupCharacterMap(cmap)
        fb.setupGlyf(glyphs)
        fb.setupHorizontalMetrics(metrics)
        fb.setupHorizontalHeader(ascent=EM, descent=0)
        fb.setupNameTable({
            "familyName": family,
            "styleName": "Regular",
            "copyright": "Copyright (c) 2020 Microsoft Corporation (Fluent UI System Icons, MIT licence)",
            "description": "Fluent UI System Icons at Segoe Fluent Icons' code points, for Looker on Windows 10",
        })
        fb.setupOS2(version=4, sTypoAscender=EM, sTypoDescender=0, sTypoLineGap=0, usWinAscent=EM, usWinDescent=0, fsSelection=0x40 | 0x80)
        fb.setupPost()
        out = OUT / f"LookerIcons{size}.ttf"
        fb.save(out)
        built[size] = out
        print(f"{out.name}: {len(picks)} icons, scale {k:.3f}, {out.stat().st_size} bytes")
    (OUT / "FluentSystemIcons-LICENSE.txt").write_bytes((src / "LICENSE").read_bytes())
    if args.sheet:
        sheet(args.sheet, rows, built)


def sheet(path, rows, built):
    from PIL import Image, ImageDraw, ImageFont

    cell, px = 64, 40
    cols = 6
    per = 1 + len(SIZES)
    lines = (len(rows) + cols - 1) // cols
    img = Image.new("RGB", (cols * per * cell + cols * 8, lines * (cell + 14)), (20, 20, 24))
    d = ImageDraw.Draw(img)
    seg = ImageFont.truetype(str(SEGOE), px)
    mine = {s: ImageFont.truetype(str(p), px) for s, p in built.items()}
    label = ImageFont.load_default()
    for i, (code, name, _) in enumerate(rows):
        x0 = (i % cols) * (per * cell + 8)
        y0 = (i // cols) * (cell + 14)
        ch = chr(code)
        d.text((x0 + 12, y0 + 6), ch, font=seg, fill=(255, 255, 255))
        for j, s in enumerate(SIZES):
            d.text((x0 + (j + 1) * cell + 12, y0 + 6), ch, font=mine[s], fill=(120, 170, 255))
        d.text((x0 + 2, y0 + cell - 6), f"{code:04X} {name}"[:40], font=label, fill=(160, 160, 160))
    img.save(path)
    print("sheet:", path)


if __name__ == "__main__":
    main()
