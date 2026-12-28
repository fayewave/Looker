"""Builds Looker's icon fonts (native/assets/Fonts/LookerIcons<N>.ttf) and native/src/lucide.rs from Lucide.

Every icon in Looker is Lucide's (lucide.dev, ISC and MIT; 2026-12-13), drawn as text: each
drawing sits at a code point (icons.tsv) in fonts built into the exe. Lucide's are lines, and a font holds shapes, so
the lines are outlined here at the weight they get on screen: one font per size Looker draws (gfx.rs `make_fonts`:
10, 12, 14, 16, 18 and 96 DIPs), so a small icon's line isn't a thin one (SIZES: the box Lucide's 24 units become, and
the line, both in DIPs).

    uv run --no-project --with fonttools --with skia-pathops --with pillow --with resvg-py python scripts/icons/Build-IconFonts.py
        [--from <lucide-react folder>] [--check] [--sheet out.png]

--from copies the drawings icons.tsv names out of the lucide-react package into lucide.json first (needed for a name
not used before; npm's lucide-react has it). --check compares every glyph
with another renderer's drawing of the SVG; --sheet draws every icon at every size.
"""
import argparse
import json
import re
import sys
from pathlib import Path

import pathops
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.recordingPen import RecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.svgLib.path import SVGPath
from fontTools.ttLib.tables._g_l_y_f import flagOverlapSimple

# Font size in DIPs: (Lucide's 24-unit box, the line), in DIPs.
SIZES = {10: (12.0, 1.2), 12: (14.0, 1.3), 14: (16.0, 1.4), 16: (17.0, 1.5), 18: (20.0, 1.6), 96: (96.0, 4.5)}
EM = 2048

HERE = Path(__file__).resolve().parent
NATIVE = HERE.parent.parent / "native"
OUT = NATIVE / "assets" / "Fonts"
STORE = HERE / "lucide.json"
# The few from Tabler (tabler.io/icons, MIT) picked over Lucide's: "tabler:<name>" in icons.tsv. The same
# 24-unit box and lines, so they're drawn alike.
TABLER = HERE / "tabler.json"
# The cloud status icons, solid with their mark cut out: "status:<name>" in icons.tsv.
STATUS = HERE / "status.json"


def read_map():
    rows = []
    for line in (HERE / "icons.tsv").read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        code, name, style, *_ = line.split("\t")
        rows.append((None if code == "svg" else int(code, 16), name, style))
    codes = [c for c, *_ in rows if c]
    if len(codes) != len(set(codes)):
        sys.exit("icons.tsv has a code point twice")
    return rows


def pull(package: Path, names):
    """The drawings as SVG markup, untouched, out of lucide-react's modules."""
    icons = {}
    for name in sorted(names):
        src = (package / "dist" / "esm" / "icons" / f"{name}.mjs").read_text(encoding="utf-8")
        node = re.search(r"const __iconNode = (\[.*?\n?\]);\nconst ", src.replace("\r\n", "\n"), re.S)
        if not node:
            sys.exit(f"{name} is an alias in Lucide: use the name it points at")
        items = json.loads(re.sub(r"([{,]\s*)([A-Za-z][\w-]*):", r'\1"\2":', node[1]))
        icons[name] = "".join(
            f"<{tag}{''.join(f' {k}={chr(34)}{v}{chr(34)}' for k, v in attrs.items() if k != 'key')}/>" for tag, attrs in items
        )
    version = json.loads((package / "package.json").read_text(encoding="utf-8"))["version"]
    STORE.write_text(json.dumps({"version": version, "icons": icons}, indent=2) + "\n", encoding="utf-8", newline="\n")
    (OUT / "Lucide-LICENSE.txt").write_bytes((package / "LICENSE").read_bytes())


def ring_box(ring):
    pen = BoundsPen(None)
    ring.replay(pen)
    return pen.bounds


def outline(markup, filled, line):
    """Draws the drawing (onto a pen) as shapes, its lines `line` of Lucide's units wide, 100 to a unit; `filled`: its
    inside too."""
    raw = RecordingPen()
    # Up by 100, so Skia's curves and joins are worked out at a fine scale.
    SVGPath.fromstring(f'<svg xmlns="http://www.w3.org/2000/svg">{markup}</svg>').draw(TransformPen(raw, (100, 0, 0, 100, 0, 0)))
    path = pathops.Path()
    pen, start, last = path.getPen(), None, None
    for op, pts in raw.value:
        # fontTools leaves a <circle> open: closed, so its line has no ends.
        if op == "endPath" and max(abs(a - b) for a, b in zip(start, last)) < 0.01:
            op = "closePath"
        elif op == "moveTo":
            start = pts[0]
        last = pts[-1] if pts else last
        getattr(pen, op)(*pts)
    path.stroke(line * 100, pathops.LineCap.ROUND_CAP, pathops.LineJoin.ROUND_JOIN, 4)
    path.convertConicsToQuads(0.1)
    if filled:
        # The outer edge of each of its shapes alone (Pause has two), so nothing is left open inside them.
        rec = RecordingPen()
        path.draw(rec)
        rings = []
        for op in rec.value:
            if op[0] == "moveTo":
                rings.append(RecordingPen())
            rings[-1].value.append(op)
        boxes = [ring_box(r) for r in rings]
        inside = lambda a, b: a[0] > b[0] and a[1] > b[1] and a[2] < b[2] and a[3] < b[3]
        outer = RecordingPen()
        for ring, box in zip(rings, boxes):
            if not any(inside(box, b) for b in boxes):
                outer.value.extend(ring.value)
        return outer.replay
    # The lines stay overlapped where they cross, which fonts draw as one (non-zero winding): Skia's union of them
    # lost some insides (triangle-alert came out solid).
    return path.draw


def solid(icon, line):
    """A status icon (status.json) as shapes: its shape filled in with the mark cut out of it, or the mark in its ring."""
    mark = pathops.Path()
    outline(icon["mark"], False, icon["line"])(mark.getPen())
    mark.simplify()
    if not icon["solid"]:
        outline(icon["ring"], False, icon["ring_line"])(mark.getPen())
        return mark.draw
    shape = pathops.Path()
    outline(icon["solid"], True, line)(shape.getPen())
    return pathops.op(shape, mark, pathops.PathOp.DIFFERENCE).draw


def build(size, rows, icons):
    box, line = SIZES[size]
    glyphs = {".notdef": TTGlyphPen(None).glyph()}
    cmap = {}
    # Lucide's box centred in the em (its y runs down, a font's up).
    k = box / size * EM / 24
    at = (EM - 24 * k) / 2
    for code, name, style in rows:
        if code is None:
            continue
        pen = TTGlyphPen(None)
        shape = solid(icons[name], line * 24 / box) if isinstance(icons[name], dict) else outline(icons[name], style == "f", line * 24 / box)
        shape(Cu2QuPen(TransformPen(pen, (k / 100, 0, 0, -k / 100, at, EM - at)), 0.5))
        glyph = f"u{code:04X}"
        glyphs[glyph] = pen.glyph()
        glyphs[glyph].flags[0] |= flagOverlapSimple
        cmap[code] = glyph
    family = f"Looker Icons {size}"
    fb = FontBuilder(EM, isTTF=True)
    fb.setupGlyphOrder(list(glyphs))
    fb.setupCharacterMap(cmap)
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics({g: (EM, fb.font["glyf"][g].xMin if fb.font["glyf"][g].numberOfContours else 0) for g in glyphs})
    fb.setupHorizontalHeader(ascent=EM, descent=0)
    fb.setupNameTable({
        "familyName": family,
        "styleName": "Regular",
        "copyright": "Lucide: Copyright (c) 2026 Lucide Icons and Contributors (ISC); Copyright (c) 2013-present Cole Bemis (MIT). Tabler Icons: Copyright (c) 2020-2026 Paweł Kuna (MIT)",
        "description": "Lucide's icons (lucide.dev), their lines outlined, for Looker",
    })
    fb.setupOS2(version=4, sTypoAscender=EM, sTypoDescender=0, sTypoLineGap=0, usWinAscent=EM, usWinDescent=0, fsSelection=0x40 | 0x80)
    fb.setupPost()
    # The same bytes from the same drawings.
    fb.font["head"].created = fb.font["head"].modified = 3848601600
    fb.font.recalcTimestamp = False
    out = OUT / f"LookerIcons{size}.ttf"
    fb.save(out)
    print(f"{out.name}: {len(cmap)} icons, {out.stat().st_size} bytes")
    return out


def rust(rows, icons, version):
    """native/src/lucide.rs: the "svg" rows' markup."""
    arms = "".join(f'        "{n}" => r#"{icons[n]}"#,\n' for c, n, _ in rows if c is None)
    (NATIVE / "src" / "lucide.rs").write_text(
        f"//! Lucide {version}'s drawings (lucide.dev, ISC and MIT) for the icons Looker draws as pictures rather than text.\n"
        "//! Written by scripts/icons/Build-IconFonts.py from icons.tsv's \"svg\" rows: don't edit it here.\n\n"
        "/// An icon's shapes on Lucide's 24-unit box, to go in an `<svg>` that sets the stroke (round caps and joins).\n"
        "pub fn markup(name: &str) -> &'static str {\n    match name {\n" + arms + "        _ => \"\",\n    }\n}\n",
        encoding="utf-8", newline="\n")


def sheet(path, rows, built):
    """Every icon at every size, as drawn at 100 % and at 200 %, on Looker's dark surface; then large, with its name."""
    from PIL import Image, ImageDraw, ImageFont

    shown = [r for r in rows if r[0]]
    cols, w, h = 5, 400, 66
    img = Image.new("RGB", (cols * w, (len(shown) + cols - 1) // cols * h), (24, 24, 28))
    d = ImageDraw.Draw(img)
    label = ImageFont.truetype(r"C:\Windows\Fonts\segoeui.ttf", 12)
    for i, (code, name, _) in enumerate(shown):
        x, y = i % cols * w + 8, i // cols * h
        for size in (10, 12, 14, 16, 18):
            d.text((x + 12, y + 12), chr(code), font=ImageFont.truetype(str(built[size]), size), fill=(230, 230, 234), anchor="mm")
            d.text((x + 16, y + 40), chr(code), font=ImageFont.truetype(str(built[size]), size * 2), fill=(230, 230, 234), anchor="mm")
            x += 24 + size
        d.text((x + 26, y + 33), chr(code), font=ImageFont.truetype(str(built[96]), 48), fill=(120, 150, 255), anchor="mm")
        d.text((x + 56, y + 10), f"{code:04X}\n{name}", font=label, fill=(150, 150, 156))
    img.save(path)
    print("sheet:", path)


def check(rows, icons, built):
    """Every glyph of every font against resvg's own drawing of Lucide's SVG: how far apart they are, worst first."""
    import io

    import resvg_py
    from PIL import Image, ImageChops, ImageDraw, ImageFont, ImageStat

    px, worst = 192, []
    for size, (box, line) in SIZES.items():
        font = ImageFont.truetype(str(built[size]), px)
        for code, name, style in rows:
            if code is None:
                continue
            mine = Image.new("L", (px, px))
            ImageDraw.Draw(mine).text((0, 0), chr(code), font=font, fill=255, anchor="la")
            pad = 24 * (size / box - 1) / 2
            svg = (f'<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="{-pad} {-pad} {24 + 2 * pad} {24 + 2 * pad}" '
                   f'fill="{"#fff" if style == "f" else "none"}" stroke="#fff" stroke-width="{line * 24 / box}" stroke-linecap="round" '
                   f'stroke-linejoin="round">{icons[name]}</svg>')
            if isinstance(icons[name], dict):
                i = icons[name]
                cut = f'<g fill="none" stroke-width="{i["line"]}" stroke="{"#000" if i["solid"] else "#fff"}">{i["mark"]}</g>'
                body = f'<mask id="m" maskUnits="userSpaceOnUse" x="-9" y="-9" width="42" height="42"><rect x="-9" y="-9" width="42" height="42" fill="#fff" stroke="none"/>{cut}</mask><g fill="#fff" mask="url(#m)">{i["solid"]}</g>' if i["solid"] else cut + f'<g fill="none" stroke-width="{i["ring_line"]}">{i["ring"]}</g>'
                svg = svg.replace(f"{icons[name]}</svg>", f"{body}</svg>")
            real = Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=svg)))).convert("RGBA").getchannel("A")
            worst.append((ImageStat.Stat(ImageChops.difference(mine, real)).mean[0] / 255, f"{code:04X} {name} at {size}"))
    worst.sort(reverse=True)
    for d, what in worst[:8]:
        print(f"{d:.4f} {what}")
    if worst[0][0] > 0.03:
        sys.exit("a glyph isn't the drawing")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--from", dest="package", type=Path, help="lucide-react's folder: copy the drawings from it first")
    ap.add_argument("--sheet", help="write a PNG of every icon at every size")
    ap.add_argument("--check", action="store_true", help="compare every glyph with the SVG it came from (--with resvg-py)")
    args = ap.parse_args()
    rows = read_map()
    if args.package:
        pull(args.package, {name for _, name, _ in rows if ":" not in name})
    store = json.loads(STORE.read_text(encoding="utf-8"))
    store["icons"].update({f"tabler:{n}": d for n, d in json.loads(TABLER.read_text(encoding="utf-8"))["icons"].items()})
    store["icons"].update({f"status:{n}": d for n, d in json.loads(STATUS.read_text(encoding="utf-8"))["icons"].items()})
    missing = {name for _, name, _ in rows} - set(store["icons"])
    if missing:
        sys.exit(f"not in lucide.json (run with --from), tabler.json or status.json: {', '.join(sorted(missing))}")
    built = {size: build(size, rows, store["icons"]) for size in SIZES}
    rust(rows, store["icons"], store["version"])
    if args.check:
        check(rows, store["icons"], built)
    if args.sheet:
        sheet(args.sheet, rows, built)


if __name__ == "__main__":
    main()
