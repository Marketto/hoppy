#!/usr/bin/env python3
"""Single source of truth for Hoppy (the mascot), his moods, animations and icon artwork.

Hoppy is "Hoppy corriere" (owner's choice P2, docs/proposte/2026-12-08-hoppy-mascotte.json):
the app-forge mascot kit (js/mascot-kit.js, cel style) rewritten as plain paths on its
120x120 canvas, with Hoppy's own parts (straight leaf-shaped ears, a notch on the left one,
a tuft, the parcel with an arrow label held in the right paw). One bunny for the five themes:
only the colours change (THEMES). Eight moods (MOODS) share one drawing; each mood shows or
hides a few parts, like the kit's `data-mood`.

Writes (never edit these by hand):

  assets/brand/mascot-<mood>.svg            one SVG per mood, Purikura colours (docs, iOS, previews)
  assets/brand/mascot-live.svg (+ .css)     every mood and theme in one SVG: `data-mood` on the <svg>,
                                            colours from CSS variables per `[data-theme]` (desktop window)
  assets/brand/mascot-mini.svg              the head only (favicon, small icon sizes)
  res/drawable/mascot_<mood>.xml            VectorDrawable per mood, colours = ?attr/hoppyMascot* (theme)
  res/drawable/mascot_<mood>_anim.xml       AnimatedVectorDrawable per mood (named groups)
  res/animator/mascot_*.xml                 shared animators
  res/values/mascot_themes.xml              the colour attrs + one HoppyMascot.<Theme> parent style per theme
  site/index.html                           the portal's mascot <symbol>s between the "mascots:begin/end" markers

  assets/brand/hoppy-icon.svg               the app icon (R04: P2 bunny with ink outline, shading and gloss on the
                                            mint/sky/lavender gradient), input of tools/gen_icons.py for every platform
  assets/brand/hoppy-icon-small.svg         the head on the same gradient (16-32 px: .ico, favicon)
  assets/brand/hoppy-glyph.svg              head silhouette, eyes and inner ears cut out (macOS menu-bar template)
  res/drawable/ic_notification.xml          status-bar icon (the same silhouette, white)
  res/drawable/ic_launcher_{background,monochrome}.xml   adaptive icon layers (foreground: PNG, gen_icons.py)

Run after editing: python3 tools/gen_mascots.py   (or: python3 tools/dev.py mascots)
Mascot drawings use only paths, fills, strokes, alpha, clip paths and group
rotate/scale/translate, so SVG and VectorDrawable render alike. Spec: docs/design/themes.md.
"""
from __future__ import annotations

import math
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RES = ROOT / "apps/android/app/src/main/res"
BRAND = ROOT / "assets" / "brand"
SITE_INDEX = ROOT / "site" / "index.html"

# ------------------------------------------------------------------ colours (P2, js/mascot.js)
MOODS = ["happy", "joy", "wow", "oops", "sad", "think", "sleep", "love"]
# What each mood means in the apps (docs/design/themes.md "Mascot").
MOOD_USE = {"happy": "idle", "joy": "sending, delivered", "wow": "received", "oops": "error",
            "sad": "waiting, nobody found", "think": "verify (4 emoji)", "sleep": "sleep", "love": "love (petted)"}

COLORS = {  # Purikura, the default theme. Outline = dark warm tint of the body, never black.
    "body": "#fff3e6", "cheek": "#ff9fb2", "iris": "#1f8a84", "line": "#5b3a3a",
    "iris_light": "#a8ece4", "pad": "#ffc0c8", "accent": "#ffc98f",
}
THEMES = {  # same bunny, only colours change; `dark` = Material dark parent on Android
    "purikura": {"dark": False, "colors": {}},
    "showa": {"dark": False, "colors": {"body": "#fffaf0", "line": "#2b2320", "cheek": "#f2a08a", "iris": "#1f7a78",
                                        "iris_light": "#a6dcd6", "pad": "#f6b9a8", "accent": "#e9b93a"}},
    "manga": {"dark": False, "colors": {"body": "#ffffff", "line": "#111111", "cheek": "#f0859a", "iris": "#3a3a3a",
                                        "iris_light": "#c9c9c9", "pad": "#f6c2cc", "accent": "#e6e6e6",
                                        "belly": "#f4f4f4", "dark": "#c9c9c9"}},
    "yume": {"dark": False, "colors": {"body": "#fcf8ff", "line": "#4e3f86", "cheek": "#ee97be", "iris": "#7356d1",
                                       "iris_light": "#8cd6be", "pad": "#f6c3dc", "accent": "#c9b6ff", "dark": "#e2d6f7"}},
    "night": {"dark": True, "colors": {"body": "#e9e9ee", "line": "#3a3c4a", "cheek": "#ff9ebb", "iris": "#2a9d93",
                                       "iris_light": "#4fd1c5", "pad": "#f2b6c8", "accent": "#b8a6ff", "eye": "#101118",
                                       "dark": "#c4c4ce"}},
}
ICON_BG = ["#b9eedb", "#bfe0fa", "#d5c6fb"]  # R04 icon background: mint -> sky -> lavender
ICON_INK = COLORS["line"]


def tint(hex_color: str, k: float) -> str:
    """Lighter (k > 0) or darker (k < 0) tint, exactly like the kit's tint()."""
    n = int(hex_color[1:], 16)
    to, a = (255 if k > 0 else 0), abs(k)
    ch = [(n >> s) & 255 for s in (16, 8, 0)]
    # JavaScript Math.round: halves go up
    return "#" + "".join(f"{math.floor(c + (to - c) * a + 0.5):02x}" for c in ch)


def palette(c: dict) -> dict:
    """Every colour role the drawing uses (the kit's palette() plus the parcel tints)."""
    body = c["body"]
    p = {
        "body": body, "line": c.get("line") or tint(body, -0.62), "belly": c.get("belly") or tint(body, 0.62),
        "dark": c.get("dark") or tint(body, -0.22), "light": c.get("light") or tint(body, 0.35),
        "cheek": c["cheek"], "pad": c["pad"], "eye": c.get("eye") or "#24123f", "iris": c["iris"],
        "iris_light": c["iris_light"], "nose": c.get("nose") or tint(body, -0.7), "accent": c["accent"],
    }
    p["cheek_dash"] = tint(p["cheek"], -0.25)
    p["accent_side"] = tint(p["accent"], -0.18)
    p["accent_lid"] = tint(p["accent"], 0.25)
    return p


PALETTES = {name: palette({**COLORS, **t["colors"]}) for name, t in THEMES.items()}
ROLES = list(PALETTES["purikura"])

# ------------------------------------------------------------------ drawing model
# shape: one path. group: named, animatable (pivot for rotate/scale). rot/xform: static transforms.
# clip: children clipped by a path. `only`: set of moods the node is drawn in (None = all).
# Colours are hex strings or "$role" (resolved per theme / CSS variable / ?attr).


def shape(d, fill=None, stroke=None, width=0.0, opacity=1.0, rotate=None, name=None, cls=None, only=None):
    return {"d": d, "fill": fill, "stroke": stroke, "width": width, "opacity": opacity,
            "rotate": rotate, "name": name, "cls": cls, "only": only}


def group(name, pivot, items, cls=None, only=None):
    """Named group: VectorDrawable group name (AVD target) and SVG class (kit CSS)."""
    return {"group": name, "pivot": pivot, "items": items, "cls": cls or name, "only": only}


def rot(deg, px, py, items, only=None):
    return {"rot": (deg, px, py), "items": items, "only": only}


def xform(scale, tx, ty, items):
    """Unnamed group drawn as translate(tx, ty) scale(scale)."""
    return {"xform": (scale, tx, ty), "items": items, "only": None}


def clip(d, items):
    return {"clip": d, "items": items, "only": None}


def f(n):
    return f"{round(n, 2):g}"


def ellipse(cx, cy, rx, ry=None):
    ry = rx if ry is None else ry
    return f"M{f(cx - rx)},{f(cy)} a{f(rx)},{f(ry)} 0 1,0 {f(2 * rx)},0 a{f(rx)},{f(ry)} 0 1,0 {f(-2 * rx)},0 Z"


def rect(x, y, w, h, r=0.0):
    if not r:
        return f"M{f(x)},{f(y)} h{f(w)} v{f(h)} h{f(-w)} Z"
    return (f"M{f(x + r)},{f(y)} h{f(w - 2 * r)} a{f(r)},{f(r)} 0 0,1 {f(r)},{f(r)} v{f(h - 2 * r)} "
            f"a{f(r)},{f(r)} 0 0,1 {f(-r)},{f(r)} h{f(-(w - 2 * r))} a{f(r)},{f(r)} 0 0,1 {f(-r)},{f(-r)} "
            f"v{f(-(h - 2 * r))} a{f(r)},{f(r)} 0 0,1 {f(r)},{f(-r)} Z")


def star4(x, y, r):
    """Four-point twinkle (kit star4)."""
    return (f"M{f(x)},{f(y - r)} Q{f(x)},{f(y)} {f(x + r)},{f(y)} Q{f(x)},{f(y)} {f(x)},{f(y + r)} "
            f"Q{f(x)},{f(y)} {f(x - r)},{f(y)} Q{f(x)},{f(y)} {f(x)},{f(y - r)} Z")


def heart(x, y, s):
    return (f"M{f(x)},{f(y + s * .9)} C{f(x - s * 1.6)},{f(y - s * .1)} {f(x - s * .7)},{f(y - s * 1.3)} {f(x)},{f(y - s * .4)} "
            f"C{f(x + s * .7)},{f(y - s * 1.3)} {f(x + s * 1.6)},{f(y - s * .1)} {f(x)},{f(y + s * .9)} Z")


def zee(x, baseline, h):
    """A bold 'z' as a stroke (VectorDrawable has no text)."""
    w = h * 0.85
    return f"M{f(x)},{f(baseline - h)} h{f(w)} l{f(-w)},{f(h)} h{f(w)}"


# Hoppy's own parts (js/mascot.js of P2), 120x120 canvas.
EAR_L = "M37,28 C26,20 21,6 27.5,3 C31,1.5 33,4.5 33.2,6.8 C34.4,6 36.5,6.6 37.6,8.4 C42,14 44.5,20 45,25 Z"
EAR_L_PAD = "M38.2,22.5 C32,17 28.5,10 30.6,8.2 C33,6.5 37,12.5 40.5,21.5 Z"
EAR_R = "M75,25 C75.5,20 78,14 82.4,8.4 C87,2.5 93.5,1.5 93,7.5 C92.5,14 88,21 83,28 Z"
EAR_R_PAD = "M79.5,21.5 C82,14 86,8.5 88.8,8.4 C91,8.5 88.5,15 81.8,22.5 Z"
TUFT = "M52,21 c-2,-7 4,-10 7,-5 1,-7 9,-6 8,0 4,-3 8,1 5,5"
HEAD = (60, 50, 40, 33)
EYES = ((44, -1), (76, 1))
EYE_RX, EYE_RY, EYE_CY = 8.6, 10.6, 54
OPEN_EYES = {"happy", "wow", "oops", "sad", "think"}  # joy, love, sleep close them
TWINKLES = [(14, 46, 4, "#ffd36e"), (108, 64, 3.2, "#ffb3c9"), (104, 96, 2.6, "#9fdcff")]


def head_parts(mini: bool) -> list:
    w_out, w_part, w_det = (3.6, 2.6, 1.6) if mini else (2.6, 1.8, 1.1)
    ear_w = 3.6 if mini else 2.6
    cx, cy, rx, ry = HEAD
    items = [
        group("ear_l", (38, 26), [shape(EAR_L, "$body", "$line", ear_w), shape(EAR_L_PAD, "$pad")], cls="m-ear l"),
        group("ear_r", (82, 26), [shape(EAR_R, "$body", "$line", ear_w), shape(EAR_R_PAD, "$pad")], cls="m-ear r"),
        shape(ellipse(cx, cy, rx, ry), "$body"),
        clip(ellipse(cx, cy, rx, ry), [  # cel shading: dark band low right, light band top left
            shape(ellipse(72, 66, 44, 34), "$dark"),
            shape(ellipse(57, 47, 41, 31), "$body"),
            shape("M30,34 c9,-11 25,-15 39,-12 -15,1 -28,7 -35,17 Z", "$light"),
        ]),
        shape(ellipse(cx, cy, rx, ry), None, "$line", w_out, cls="m-ol"),
        group("tuft", (60, 20), [shape(TUFT, "$body", "$line", w_part)], cls="m-tuft"),
    ]
    # face
    for x, name in ((33, "cheek_l"), (87, "cheek_r")):
        items.append(shape(ellipse(x, 64, 8.5, 5), "$cheek", opacity=0.55, name=name))
        if not mini:
            items.append(shape(f"M{x - 4},66 l2,-3.4 M{x},66 l2,-3.4 M{x + 4},66 l2,-3.4", None, "$cheek_dash", 1, 0.8))
    eyes = []
    for ex, side in EYES:
        if mini:
            eyes += [shape(ellipse(ex, EYE_CY, EYE_RX, EYE_RY), "$eye"), shape(ellipse(ex, EYE_CY + 4, 6, 5), "$iris"),
                     shape(ellipse(ex + 3, EYE_CY - 4, 3.6, 4.2), "#ffffff")]
            continue
        eyes += [
            shape(ellipse(ex, EYE_CY, EYE_RX, EYE_RY), "$eye"),
            clip(ellipse(ex, EYE_CY, EYE_RX, EYE_RY), [
                shape(ellipse(ex, EYE_CY + 9, 9, 6.5), "$iris"),
                shape(ellipse(ex, EYE_CY + 11, 6, 3.2), "$iris_light"),
            ]),
            group(f"shine_{'l' if side < 0 else 'r'}", (ex, EYE_CY), [
                shape(ellipse(ex + 2.8, EYE_CY - 4.2, 3.3, 4), "#ffffff"),
                shape(ellipse(ex - 3.4, EYE_CY + 4.4, 1.7), "#ffffff"),
                shape(ellipse(ex + 4, EYE_CY + 3.4, .9), "#ffffff", opacity=0.9),
                shape(star4(ex - 3.8, EYE_CY - 5.2, 1.7), "#ffffff", opacity=0.85),
            ], cls="m-shine"),
            shape(f"M{f(ex - 8.8)},{EYE_CY - 1} C{f(ex - 8)},{EYE_CY - 13} {f(ex + 8)},{EYE_CY - 13} {f(ex + 8.8)},{EYE_CY - 1}",
                  None, "$eye", 1.8, cls="m-lid"),
            shape(f"M{f(ex + side * 7.2)},{EYE_CY - 7} l{f(side * 3.4)},-2.4 M{f(ex + side * 8.6)},{f(EYE_CY - 3.6)} "
                  f"l{f(side * 3.8)},-0.9", None, "$eye", 1.4),
        ]
    items.append(group("look", (60, 54), [group("eyes", (60, 54), eyes, cls="m-eyes-open m-lids", only=OPEN_EYES)],
                       cls="m-look"))
    items.append(shape(ellipse(60, 61.5, 3.3, 2.4), "$nose"))
    if not mini:
        items.append(shape(ellipse(58.8, 60.8, 1.1, .6), "#ffffff", opacity=0.85))
    items.append(shape("M54,65.5 q3,3.2 6,0 q3,3.2 6,0", None, "$line", w_part, cls="m-mouth", only={"happy", "love"}))
    if mini:
        return items
    k = "$line"
    items += [
        shape("M37,56 q7,-8 14,0 M69,56 q7,-8 14,0", None, "$eye", 2.6, only={"joy", "love"}),
        shape("M53.5,65 q6.5,9 13,0 Z", "#b84358", k, w_det, only={"joy"}),
        shape(ellipse(60, 68.4, 2.8, 1.5), "#ff9fb2", only={"joy"}),
        shape(ellipse(60, 68, 3, 3.6), "#7a2140", k, w_det, only={"wow"}),
        shape(star4(52, 46, 2.4) + " " + star4(84, 46, 2.4), "#ffffff", only={"wow"}),
        shape("M56,67 q4,-1.5 8,0", None, k, w_part, only={"think"}),
        shape(ellipse(94, 30, 2), k, opacity=0.5, only={"think"}),
        shape(ellipse(99, 24, 2.8), k, opacity=0.4, only={"think"}),
        shape("M37,55 q7,6 14,0 M69,55 q7,6 14,0", None, "$eye", 2.2, only={"sleep"}),
        shape("M57,67 q3,1.6 6,0", None, "$eye", 2.2, only={"sleep"}),
        group("zzz", (106, 30), [shape(zee(103, 36, 6.4), None, "$iris", 1.9, name="z_1"),
                                 shape(zee(110, 27, 4.6), None, "$iris", 1.5, name="z_2")], cls="m-fx m-zzz",
              only={"sleep"}),
        shape("M55,67.5 q2.5,-2 5,0 t5,0", None, k, w_part, only={"oops"}),
        shape("M92,30 C95,35 97,38 92,41 C87,38 89,35 92,30 Z", "#a8dcff", "#5aa6d6", 1.2, only={"oops"}),
        shape("M55,68 q5,-4 10,0", None, k, w_part, only={"sad"}),
        shape("M37,40 l9,-3 M83,40 l-9,-3", None, k, 1.8, only={"sad"}),
        shape("M36,63 C34,67 34,70 37,71 C40,70 40,67 36,63 Z", "#a8dcff", "#5aa6d6", 1, only={"sad"}),
        group("hearts", (62, 28), [shape(heart(22, 22, 4), "#ff5c8a", k, w_det), shape(heart(100, 18, 3.4), "#ff5c8a", k, w_det),
                                   shape(heart(104, 40, 2.8), "#ff5c8a", k, w_det)], cls="m-fx m-hearts", only={"love"}),
    ]
    return items


def parcel() -> list:
    """The accessory (the app's "logo"): a parcel with lid, pink ribbon and an arrow label, right paw."""
    w_part, w_det = 1.8, 1.1
    return [group("acc", (90, 104), [rot(-8, 90, 92, [
        shape(rect(77, 84, 24, 19), "$accent", "$line", w_part),
        shape(rect(91, 84, 10, 19), "$accent_side"),
        shape(rect(75.5, 79, 27, 6), "$accent_lid", "$line", w_part),
        shape("M86,79 v24", None, "$cheek", 3),
        shape("M86,79 c-5,-6 -10,-3 -6,0 Z M86,79 c5,-6 10,-3 6,0 Z", "$cheek", "$line", w_det),
        shape(rect(89.5, 89, 10, 8, 1.6), "#ffffff", "$line", w_det),
        shape("M91.6,93 h5.4 m-2,-2.2 l2.2,2.2 l-2.2,2.2", None, "$iris", 1.5),
        shape(rect(77, 84, 24, 19) + " " + rect(75.5, 79, 27, 6), None, "$line", w_part),
    ])], cls="m-acc")]


def foot(x):
    return [shape(ellipse(x, 111, 9, 5.2), "$body", "$line", 1.8), shape(ellipse(x, 112, 3.6, 2.2), "$pad"),
            *(shape(ellipse(x + o, 108.6 + abs(o) / 6, 1.3), "$pad") for o in (-4.4, 0, 4.4))]


def paw(x, deg):
    return [shape(ellipse(x, 94, 6, 5.2), "$body", "$line", 1.8, rotate=(deg, x, 94)),
            shape(f"M{f(x - 2)},90.6 v2 M{f(x + 1.4)},90.8 v2", None, "$line", .9)]


def mascot(twinkles=True) -> list:
    """The whole sitting bunny (every mood; filter with `for_mood`)."""
    body = [
        group("tail", (80, 102), [shape(ellipse(86, 100, 8.5), "$body", "$line", 2.6),
                                  shape(ellipse(84, 97.5, 3), "#ffffff", opacity=0.35)], cls="m-tail"),
        shape(ellipse(60, 94, 27, 21), "$body"),
        clip(ellipse(60, 94, 27, 21), [shape(ellipse(74, 104, 28, 24), "$dark")]),
        shape(ellipse(59, 99, 17, 14), "$belly"),
        shape(ellipse(60, 94, 27, 21), None, "$line", 2.6, cls="m-ol"),
        group("feet", (60, 111), [*foot(47), *foot(73)], cls="m-feet"),
        *parcel(),
        group("paws", (60, 94), [*paw(48, -18), *paw(72, 18)], cls="m-paws"),
        group("head", (60, 80), head_parts(False), cls="m-head"),
    ]
    if twinkles:
        body.append(group("twinkles", (60, 70), [shape(star4(x, y, r), c, name=f"tw_{i}", cls="m-twinkle")
                                                for i, (x, y, r, c) in enumerate(TWINKLES, 1)], cls="m-fx m-twinkles"))
    return [
        shape(ellipse(60, 114.5, 31, 4.6), "$line", opacity=0.12, cls="m-ground"),
        shape(ellipse(60, 114.5, 21, 3.1), "$line", opacity=0.12),
        group("body", (60, 112), body, cls="m-body"),
    ]


def mini() -> list:
    """Head only, scaled to fill the canvas (kit fitMini: head box 18,1 - 102,84)."""
    x0, y0, x1, y1 = 18, 1, 102, 84
    k = min(112 / (x1 - x0), 112 / (y1 - y0), 1.32)
    return [xform(k, 60 - k * (x0 + x1) / 2, 60 - k * (y0 + y1) / 2,
                  [it for it in for_mood(head_parts(True), "happy")])]


def for_mood(items, mood):
    out = []
    for it in items:
        if it.get("only") is not None and mood not in it["only"]:
            continue
        if "items" in it:
            it = {**it, "items": for_mood(it["items"], mood), "only": None}
        else:
            it = {**it, "only": None}
        out.append(it)
    return out


# ------------------------------------------------------------------ geometry (silhouettes, fit checks)
TOKEN = re.compile(r"[MmLlHhVvCcQqTtZz]|-?(?:\d+\.?\d*|\.\d+)(?:e-?\d+)?")


def parse(d):
    """Path (no arcs) -> list of subpaths [(start, [(c1, c2, end), ...])] in absolute cubics."""
    toks, i, subs = TOKEN.findall(d), 0, []
    cur = start = (0.0, 0.0)
    segs, cmd, last_ctrl = None, None, None

    def num():
        nonlocal i
        i += 1
        return float(toks[i - 1])

    def line(a, b):
        return (a, b, b)
    while i < len(toks):
        if toks[i].isalpha():
            cmd = toks[i]
            i += 1
        rel = cmd.islower()
        c = cmd.upper()
        ox, oy = cur if rel else (0.0, 0.0)
        if c == "M":
            p = (num() + ox, num() + oy)
            segs = []
            subs.append((p, segs))
            cur = start = p
            cmd = "l" if rel else "L"
            continue
        if c == "Z":
            if cur != start:
                segs.append(line(cur, start))
            cur = start
            continue
        if c == "L":
            p = (num() + ox, num() + oy)
            segs.append(line(cur, p))
        elif c == "H":
            p = (num() + ox, cur[1])
            segs.append(line(cur, p))
        elif c == "V":
            p = (cur[0], num() + oy)
            segs.append(line(cur, p))
        elif c == "C":
            c1 = (num() + ox, num() + oy)
            c2 = (num() + ox, num() + oy)
            p = (num() + ox, num() + oy)
            segs.append((c1, c2, p))
            last_ctrl = c2
        elif c in "QT":
            if c == "Q":
                q = (num() + ox, num() + oy)
            else:
                q = (2 * cur[0] - last_ctrl[0], 2 * cur[1] - last_ctrl[1]) if last_ctrl else cur
            p = (num() + ox, num() + oy)
            segs.append(((cur[0] + 2 / 3 * (q[0] - cur[0]), cur[1] + 2 / 3 * (q[1] - cur[1])),
                         (p[0] + 2 / 3 * (q[0] - p[0]), p[1] + 2 / 3 * (q[1] - p[1])), p))
            last_ctrl = q
        cur = p
    return subs


def ellipse_sub(cx, cy, rx, ry):
    k = 0.5523
    return [((cx + rx, cy), [((cx + rx, cy + k * ry), (cx + k * rx, cy + ry), (cx, cy + ry)),
                             ((cx - k * rx, cy + ry), (cx - rx, cy + k * ry), (cx - rx, cy)),
                             ((cx - rx, cy - k * ry), (cx - k * rx, cy - ry), (cx, cy - ry)),
                             ((cx + k * rx, cy - ry), (cx + rx, cy - k * ry), (cx + rx, cy))])]


def sample(sub, n=24):
    p0, segs = sub
    pts = [p0]
    for c1, c2, p in segs:
        a = pts[-1]
        for j in range(1, n + 1):
            t = j / n
            u = 1 - t
            pts.append(tuple(u ** 3 * a[i] + 3 * u * u * t * c1[i] + 3 * u * t * t * c2[i] + t ** 3 * p[i] for i in (0, 1)))
    return pts


def area(sub):
    pts = sample(sub, 8)
    return sum(pts[i][0] * pts[i - 1][1] - pts[i - 1][0] * pts[i][1] for i in range(len(pts))) / -2


def reverse(sub):
    p0, segs = sub
    pts = [p0] + [s[2] for s in segs]
    out = [(segs[i][1], segs[i][0], pts[i]) for i in range(len(segs) - 1, -1, -1)]
    return (pts[-1], out)


def oriented(sub, clockwise=True):
    """Clockwise on screen (y down) = positive shoelace area here."""
    return sub if (area(sub) > 0) == clockwise else reverse(sub)


def to_d(subs, k=1.0, tx=0.0, ty=0.0):
    def p(q):
        return f"{f(q[0] * k + tx)},{f(q[1] * k + ty)}"
    return " ".join(f"M{p(s0)} " + " ".join(f"C{p(a)} {p(b)} {p(c)}" for a, b, c in segs) + " Z" for s0, segs in subs)


def head_silhouette(pads=True):
    """Ears + head + tuft as one non-zero shape, the eyes as holes (kit mini geometry, 120 canvas)."""
    def tall(subs):  # ears 1.3x longer: at icon sizes the real ones read as horns
        return [((p0[0], EAR_BASE - (EAR_BASE - p0[1]) * EAR_STRETCH),
                 [tuple((q[0], EAR_BASE - (EAR_BASE - q[1]) * EAR_STRETCH) for q in seg) for seg in segs])
                for p0, segs in subs]
    solid = [*tall(parse(EAR_L)), *tall(parse(EAR_R)), *ellipse_sub(*HEAD), *parse(TUFT)]
    holes = [*ellipse_sub(44, EYE_CY + 1, 7.4, 9.4), *ellipse_sub(76, EYE_CY + 1, 7.4, 9.4)]
    if pads:  # inner ears cut out too (36 px and up)
        holes += [*tall(parse(EAR_L_PAD)), *tall(parse(EAR_R_PAD))]
    return [oriented(s, True) for s in solid] + [oriented(s, False) for s in holes]


EAR_BASE, EAR_STRETCH = 28, 1.3
HEAD_BOX = (21, 28 - (28 - 1.5) * 1.3, 99, 83)  # silhouette bounds (stretched ears, tuft, head), 120 canvas


def outline_points():
    """Points on the full mascot's outer edge (stroke included roughly), for the icon fit."""
    pts = []
    for s in (*parse(EAR_L), *parse(EAR_R), *ellipse_sub(*HEAD), *ellipse_sub(60, 94, 27, 21),
              *ellipse_sub(86, 100, 8.5, 8.5), *ellipse_sub(47, 111, 9, 5.2), *ellipse_sub(73, 111, 9, 5.2)):
        pts += sample(s, 12)
    a = math.radians(-8)
    for x, y in ((75.5, 73), (102.5, 73), (102.5, 103), (77, 103)):  # parcel incl. bow, rotated -8 deg about 90,92
        dx, dy = x - 90, y - 92
        pts.append((90 + dx * math.cos(a) - dy * math.sin(a), 92 + dx * math.sin(a) + dy * math.cos(a)))
    return pts


def check_accessory():
    """R04: the parcel never covers eyes, nose or mouth."""
    acc = [p for p in outline_points()[-4:]]
    face_x1, face_y1 = 76 + EYE_RX, 69  # right eye edge, open mouth bottom
    ax0, ay0 = min(x for x, _ in acc), min(y for _, y in acc)
    assert not (ax0 < face_x1 and ay0 < face_y1), "the parcel covers the face: move it down or aside"


# ------------------------------------------------------------------ icon (R04, Ottoteca model)
# The kit (tools/icons.mjs) placed P2 at translate(12.92 8.76) scale(.7847) of a 120 square: its ink outline is
# sized for that scale (the outline keeps the same ratio to the mascot here).
ICON_T = (0.7847, 12.92, 8.76)


def rifinitura(ink, side=120):
    r, s, h = .016 * side, .035 * side, .02 * side
    return (f'<filter id="irif" x="-15%" y="-15%" width="130%" height="130%" color-interpolation-filters="sRGB">'
            f'<feMorphology in="SourceAlpha" operator="dilate" radius="{r:.2f}" result="d"/><feFlood flood-color="{ink}"/>'
            f'<feComposite in2="d" operator="in" result="ink"/><feOffset in="SourceAlpha" dx="-{s:.2f}" dy="-{s * .3:.2f}" result="o1"/>'
            f'<feComposite in="SourceAlpha" in2="o1" operator="out" result="b1"/><feFlood flood-color="{ink}" flood-opacity=".16"/>'
            f'<feComposite in2="b1" operator="in" result="ombra"/><feOffset in="SourceAlpha" dx="{h:.2f}" dy="{h:.2f}" result="o2"/>'
            f'<feComposite in="SourceAlpha" in2="o2" operator="out" result="b2"/><feFlood flood-color="#fff" flood-opacity=".28"/>'
            f'<feComposite in2="b2" operator="in" result="lucido"/><feMerge><feMergeNode in="ink"/><feMergeNode in="SourceGraphic"/>'
            f'<feMergeNode in="ombra"/><feMergeNode in="lucido"/></feMerge></filter>')


def icon_gradient(id_, x0, y0, x1, y1):
    stops = "".join(f'<stop offset="{o:g}" stop-color="{c}"/>' for o, c in zip((0, .5, 1), ICON_BG))
    return (f'<linearGradient id="{id_}" gradientUnits="userSpaceOnUse" x1="{x0:g}" y1="{y0:g}" x2="{x1:g}" y2="{y1:g}">'
            f'{stops}</linearGradient>')


ADAPTIVE_R = 34.0  # dp: everything (ink included) inside the 72dp circle mask of Android, ~2dp of air


def adaptive_fit():
    """Scale and offset (108 canvas) so the mascot, centred on the eyes, fits a circle of ADAPTIVE_R at (54, 54)."""
    pts = outline_points()
    ink = .016 * 120 / ICON_T[0] + 1.3  # filter outline + half the stroke, in mascot units
    best = None
    for cy10 in range(500, 800):
        cy = cy10 / 10
        r = max(math.hypot(x - 60, y - cy) for x, y in pts) + ink
        if best is None or r < best[0]:
            best = (r, cy)
    r, cy = best
    k = ADAPTIVE_R / r
    return k, 54 - 60 * k, 54 - cy * k


def icon_svg():
    """The app icon, one source for every platform (tools/gen_icons.py): a 108x108 canvas = the Android adaptive
    icon (full-bleed PNG foreground); desktop, web and iOS show its central 80 units (14..94) as a rounded square.
    The mascot fits the 72dp circle mask; in the 80-unit crop it is ~98% of the size the kit gave it (ICON_T)."""
    k, tx, ty = adaptive_fit()
    body = svg_items(for_mood(mascot(twinkles=False), "happy")[2:], PALETTES["purikura"], "ic")
    dots = "".join(f'<circle cx="{14 + x * 80:.1f}" cy="{14 + y * 80:.1f}" r="{r * 80:.1f}"/>'
                   for x, y, r in ((.176, .188, .02), (.84, .273, .014), (.82, .82, .021), (.137, .781, .012)))
    foot = 116.5 * k + ty
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 108 108" width="108" height="108">'
            f'<defs>{icon_gradient("ibg", 14, 14, 94, 94)}{rifinitura(ICON_INK, 120 * k / ICON_T[0])}</defs>'
            f'<rect width="108" height="108" fill="url(#ibg)"/><g fill="#fff" opacity=".55">{dots}</g>'
            f'<ellipse cx="54" cy="{foot:.1f}" rx="{26 * k:.1f}" ry="{3.6 * k:.1f}" fill="{ICON_INK}" opacity=".16"/>'
            f'<g filter="url(#irif)"><g transform="translate({tx:.2f} {ty:.2f}) scale({k:.4f})">\n{body}\n</g></g></svg>\n')


def small_icon_svg():
    """16-32 px: the head (kit mini) on the icon background, like the kit's favicon."""
    head = svg_items(mini(), PALETTES["purikura"], "is")
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="120" height="120">'
            f'<defs>{icon_gradient("isbg", 0, 0, 120, 120)}</defs><rect width="120" height="120" rx="26" fill="url(#isbg)"/>'
            f'<g transform="translate(4 5) scale(.933)">\n{head}\n</g></svg>\n')


def glyph_d(size, margin, pads=True):
    """Head silhouette path fitted into a size x size box (pads=False: solid ears, for ~24 px and less)."""
    x0, y0, x1, y1 = HEAD_BOX
    k = (size - 2 * margin) / max(x1 - x0, y1 - y0)
    tx = size / 2 - k * (x0 + x1) / 2
    ty = size / 2 - k * (y0 + y1) / 2
    return to_d(head_silhouette(pads), k, tx, ty)


# ------------------------------------------------------------------ animations (Android)
# name -> (duration ms, [(property, [(fraction, value), ...]), ...]); kit css/mascot.css timings.
ANIMATORS = {
    "mascot_breathe": (4800, [("scaleX", [(0, 1.012), (.5, .992), (1, 1.012)]), ("scaleY", [(0, .988), (.5, 1.012), (1, .988)]),
                              ("translateY", [(0, 0), (.5, -2.5), (1, 0)])]),
    "mascot_breathe_slow": (7000, [("scaleX", [(0, 1.012), (.5, .992), (1, 1.012)]),
                                   ("scaleY", [(0, .988), (.5, 1.012), (1, .988)])]),
    "mascot_tilt": (9000, [("rotation", [(0, 0), (.7, 0), (.78, -5), (.88, -5), (.96, 0), (1, 0)])]),
    "mascot_ear_l": (5200, [("rotation", [(0, 0), (.8, 0), (.84, -10), (.88, 4), (.92, -3), (.96, 0), (1, 0)])]),
    "mascot_ear_r": (5200, [("rotation", [(0, 0), (.3, 0), (.34, 10), (.38, -4), (.42, 3), (.46, 0), (1, 0)])]),
    "mascot_blink": (6400, [("scaleY", [(0, 1), (.44, 1), (.46, .08), (.48, 1), (.9, 1), (.92, .08), (.94, 1), (.96, .08),
                                        (.98, 1), (1, 1)])]),
    "mascot_look": (7000, [("translateX", [(0, 0), (.1, 0), (.16, -2.2), (.36, -2.2), (.42, 1.8), (.62, 1.8), (.68, 0), (1, 0)]),
                           ("translateY", [(0, 0), (.42, 0), (.48, -1), (.62, -1), (.68, 0), (1, 0)])]),
    "mascot_tail": (3600, [("rotation", [(0, -8), (.5, 10), (1, -8)])]),
    "mascot_tuft": (4800, [("rotation", [(0, -6), (.5, 7), (1, -6)])]),
    "mascot_acc": (3200, [("rotation", [(0, 0), (.5, -3), (1, 0)])]),
    "mascot_blush": (2400, [("fillAlpha", [(0, .55), (.5, .3), (1, .55)])]),
    "mascot_twinkle": (2400, [("fillAlpha", [(0, .2), (.5, 1), (1, .2)])]),
    "mascot_twinkle_b": (2400, [("fillAlpha", [(0, 1), (.5, .2), (1, 1)])]),
    "mascot_zzz": (2600, [("translateX", [(0, 0), (1, 3)]), ("translateY", [(0, 2), (1, -5)])]),
    "mascot_zzz_alpha": (2600, [("strokeAlpha", [(0, 0), (.3, 1), (1, 0)])]),
    "mascot_love": (1600, [("scaleX", [(0, .9), (.5, 1.12), (1, .9)]), ("scaleY", [(0, .9), (.5, 1.12), (1, .9)])]),
}
TARGETS = {"body": "mascot_breathe", "head": "mascot_tilt", "ear_l": "mascot_ear_l", "ear_r": "mascot_ear_r",
           "eyes": "mascot_blink", "look": "mascot_look", "tail": "mascot_tail", "tuft": "mascot_tuft", "acc": "mascot_acc",
           "cheek_l": "mascot_blush", "cheek_r": "mascot_blush", "tw_1": "mascot_twinkle", "tw_2": "mascot_twinkle_b",
           "tw_3": "mascot_twinkle", "zzz": "mascot_zzz", "z_1": "mascot_zzz_alpha", "z_2": "mascot_zzz_alpha",
           "hearts": "mascot_love"}
MOOD_TARGETS = {"sleep": {"body": "mascot_breathe_slow", "look": None, "tail": None, "acc": None},
                "joy": {"look": None}, "love": {"look": None}}


def targets_for(mood, names):
    t = {**TARGETS, **MOOD_TARGETS.get(mood, {})}
    return {n: a for n, a in t.items() if a and n in names}


# ------------------------------------------------------------------ writers
def color(c, pal, mode):
    """mode: 'hex' (palette), 'css' (CSS variable with fallback), 'attr' (Android theme attribute)."""
    if not c or not c.startswith("$"):
        return c
    role = c[1:]
    if mode == "css":
        return f"var(--m-{role.replace('_', '-')},{pal[role]})"
    if mode == "attr":
        return "?attr/hoppyMascot" + "".join(w.capitalize() for w in role.split("_"))
    return pal[role]


class Ids:
    def __init__(self, prefix):
        self.prefix, self.n = prefix, 0

    def next(self):
        self.n += 1
        return f"{self.prefix}-c{self.n}"


def svg_shape(s, pal, mode):
    """mode 'hex': literal colours. 'css': literal Purikura colours plus classes f-<role> / s-<role> that
    mascot-live.css recolours per theme (no style attributes: the desktop page's CSP forbids them)."""
    attrs = [f'd="{s["d"]}"', f'fill="{color(s["fill"], pal, "hex") or "none"}"']
    classes = [c for c in (s.get("cls"), s.get("name")) if c]
    if mode == "css" and s["fill"] and s["fill"].startswith("$"):
        classes.append("f-" + s["fill"][1:].replace("_", "-"))
    if s["stroke"]:
        attrs += [f'stroke="{color(s["stroke"], pal, "hex")}"', f'stroke-width="{s["width"]:g}"',
                  'stroke-linecap="round"', 'stroke-linejoin="round"']
        if mode == "css" and s["stroke"].startswith("$"):
            classes.append("s-" + s["stroke"][1:].replace("_", "-"))
    if s["opacity"] != 1.0:
        attrs.append(f'opacity="{s["opacity"]:g}"')
    if s["rotate"]:
        a, x, y = s["rotate"]
        attrs.append(f'transform="rotate({a:g} {x:g} {y:g})"')
    if classes:
        attrs.append(f'class="{" ".join(classes)}"')
    return f'<path {" ".join(attrs)}/>'


def mood_classes(only):
    return "m-st " + " ".join(f"m-st-{m}" for m in MOODS if m in only)


def svg_items(items, pal, prefix, mode="hex", indent="", ids=None):
    ids = ids or Ids(prefix)
    out = []
    for it in items:
        wrap = mode == "css" and it.get("only") is not None
        ind = indent + ("  " if wrap else "")
        if wrap:
            out.append(f'{indent}<g class="{mood_classes(it["only"])}">')
        if "group" in it:
            px, py = it["pivot"]
            origin = "" if mode == "css" else f' style="transform-origin:{px:g}px {py:g}px"'  # css: in mascot-live.css
            out.append(f'{ind}<g class="{it["cls"]}"{origin}>')
            out += svg_items(it["items"], pal, prefix, mode, ind + "  ", ids).split("\n")
            out.append(f"{ind}</g>")
        elif "rot" in it:
            a, x, y = it["rot"]
            out.append(f'{ind}<g transform="rotate({a:g} {x:g} {y:g})">')
            out += svg_items(it["items"], pal, prefix, mode, ind + "  ", ids).split("\n")
            out.append(f"{ind}</g>")
        elif "xform" in it:
            sc, tx, ty = it["xform"]
            out.append(f'{ind}<g transform="translate({tx:.3f} {ty:.3f}) scale({sc:.4f})">')
            out += svg_items(it["items"], pal, prefix, mode, ind + "  ", ids).split("\n")
            out.append(f"{ind}</g>")
        elif "clip" in it:
            cid = ids.next()
            out.append(f'{ind}<clipPath id="{cid}"><path d="{it["clip"]}"/></clipPath>')
            out.append(f'{ind}<g clip-path="url(#{cid})">')
            out += svg_items(it["items"], pal, prefix, mode, ind + "  ", ids).split("\n")
            out.append(f"{ind}</g>")
        else:
            out.append(ind + svg_shape(it, pal, mode))
        if wrap:
            out.append(f"{indent}</g>")
    return "\n".join(out)


def to_svg(items, prefix, pal=None, size=120, px=200, extra=""):
    pal = pal or PALETTES["purikura"]
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{px}" height="{px}"{extra}>\n'
            f'{svg_items(items, pal, prefix)}\n</svg>\n')


def groups_in(items):
    for it in items:
        if "group" in it:
            yield it
        if "items" in it:
            yield from groups_in(it["items"])


def live_css():
    """Companion of mascot-live.svg: moods, theme colours, transform origins (the kit's inline styles)."""
    pal = PALETTES["purikura"]
    rules = ["/* Generated by tools/gen_mascots.py. Do not edit by hand. Hoppy in every mood and theme:",
             "   <svg class=\"m-svg\" data-mood=…> (assets/brand/mascot-live.svg) inside [data-theme=…]. */",
             ".m-svg .m-st{display:none}",
             ",".join(f'.m-svg[data-mood="{m}"] .m-st-{m}' for m in MOODS) + "{display:inline}"]
    for r in ROLES:
        var = f"var(--m-{r.replace('_', '-')},{pal[r]})"
        rules.append(f".m-svg .f-{r.replace('_', '-')}{{fill:{var}}}.m-svg .s-{r.replace('_', '-')}{{stroke:{var}}}")
    for name, p in PALETTES.items():
        if name != "purikura":
            vars_ = ";".join(f"--m-{r.replace('_', '-')}:{p[r]}" for r in ROLES if p[r] != pal[r])
            rules.append(f'[data-theme="{name}"] .m-svg{{{vars_}}}')
    seen = set()
    for g in groups_in(mascot()):
        sel = ".m-svg ." + ".".join(g["cls"].split())
        if sel not in seen:
            seen.add(sel)
            rules.append(f"{sel}{{transform-origin:{g['pivot'][0]:g}px {g['pivot'][1]:g}px}}")
    return "\n".join(rules) + "\n"


def live_svg():
    """Every mood in one drawing; the page sets data-mood, and data-theme on an ancestor (sendui, ADR 0011).
    Needs mascot-live.css; without it, Purikura colours and every mood part shown."""
    body = svg_items(mascot(), PALETTES["purikura"], "hm", mode="css")
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="200" height="200" class="m-svg m-cel" '
            f'data-mood="happy" aria-hidden="true" focusable="false">\n{body}\n</svg>\n')


def vd_shape(s, indent):
    attrs = [f'android:pathData="{s["d"]}"']
    if s.get("name"):
        attrs.insert(0, f'android:name="{s["name"]}"')
    fill, stroke = color(s["fill"], PALETTES["purikura"], "attr"), color(s["stroke"], PALETTES["purikura"], "attr")
    if fill:
        attrs.append(f'android:fillColor="{fill}"')
        if s["opacity"] != 1.0:
            attrs.append(f'android:fillAlpha="{s["opacity"]:g}"')
    if stroke:
        attrs += [f'android:strokeColor="{stroke}"', f'android:strokeWidth="{s["width"]:g}"',
                  'android:strokeLineCap="round"', 'android:strokeLineJoin="round"']
        if s["opacity"] != 1.0:
            attrs.append(f'android:strokeAlpha="{s["opacity"]:g}"')
    path = f"{indent}<path " + f"\n{indent}    ".join(attrs) + " />"
    if s["rotate"]:
        a, x, y = s["rotate"]
        return [f'{indent}<group android:rotation="{a:g}" android:pivotX="{x:g}" android:pivotY="{y:g}">',
                "    " + path, f"{indent}</group>"]
    return [path]


def vd_items(items, indent="    "):
    out = []
    for it in items:
        assert it.get("only") is None, "filter moods before writing a VectorDrawable"
        if "group" in it:
            px, py = it["pivot"]
            out.append(f'{indent}<group android:name="{it["group"]}" android:pivotX="{px:g}" android:pivotY="{py:g}">')
        elif "rot" in it:
            a, x, y = it["rot"]
            out.append(f'{indent}<group android:rotation="{a:g}" android:pivotX="{x:g}" android:pivotY="{y:g}">')
        elif "xform" in it:
            sc, tx, ty = it["xform"]
            # VectorDrawable applies scale, then translate: same as SVG translate() scale().
            out.append(f'{indent}<group android:scaleX="{sc:.4f}" android:scaleY="{sc:.4f}" '
                       f'android:translateX="{tx:.3f}" android:translateY="{ty:.3f}">')
        elif "clip" in it:
            out.append(f"{indent}<group>")
            out.append(f'{indent}    <clip-path android:pathData="{it["clip"]}" />')
        else:
            out += vd_shape(it, indent)
            continue
        out += vd_items(it["items"], indent + "    ")
        out.append(f"{indent}</group>")
    return out


def to_vector(items, size=120, dp=200, extra=""):
    return "\n".join([
        '<?xml version="1.0" encoding="utf-8"?>',
        "<!-- Generated by tools/gen_mascots.py. Do not edit by hand. -->",
        f'<vector xmlns:android="http://schemas.android.com/apk/res/android"{extra}',
        f'    android:width="{dp}dp" android:height="{dp}dp"',
        f'    android:viewportWidth="{size:g}" android:viewportHeight="{size:g}">',
        *vd_items(items), "</vector>\n"])


def to_animator(duration, props):
    holders = []
    for prop, frames in props:
        kfs = "\n".join(f'        <keyframe android:fraction="{fr:g}" android:value="{v:g}" />' for fr, v in frames)
        holders.append(f'    <propertyValuesHolder android:propertyName="{prop}" android:valueType="floatType">\n'
                       f"{kfs}\n    </propertyValuesHolder>")
    return f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by tools/gen_mascots.py. Do not edit by hand. -->
<objectAnimator xmlns:android="http://schemas.android.com/apk/res/android"
    android:duration="{duration}"
    android:repeatCount="infinite"
    android:interpolator="@android:interpolator/accelerate_decelerate">
{chr(10).join(holders)}
</objectAnimator>
"""


def to_avd(name, targets):
    lines = "\n".join(f'    <target android:name="{t}" android:animation="@animator/{a}" />' for t, a in targets.items())
    return f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by tools/gen_mascots.py. Do not edit by hand. Started by MascotView. -->
<animated-vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:drawable="@drawable/mascot_{name}">
{lines}
</animated-vector>
"""


def to_theme_values():
    attrs = "\n".join(f'    <attr name="hoppyMascot{"".join(w.capitalize() for w in r.split("_"))}" format="color" />'
                      for r in ROLES)
    styles = []
    for name, t in THEMES.items():
        parent = "Theme.Material3.Dark.NoActionBar" if t["dark"] else "Theme.Material3.Light.NoActionBar"
        items = "\n".join(f'        <item name="hoppyMascot{"".join(w.capitalize() for w in r.split("_"))}">'
                          f'{PALETTES[name][r]}</item>' for r in ROLES)
        styles.append(f'    <style name="HoppyMascot.{name.capitalize()}" parent="{parent}">\n{items}\n    </style>')
    return ("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- Generated by tools/gen_mascots.py. Do not edit by hand.\n"
            "  Mascot colours per theme: res/drawable/mascot_*.xml read them as ?attr/hoppyMascot*. Each\n"
            "  Theme.Hoppy.<Name> (themes.xml) has HoppyMascot.<Name> as its parent. -->\n<resources>\n"
            f"{attrs}\n\n" + "\n\n".join(styles) + "\n</resources>\n")


def names_in(items):
    for it in items:
        if "group" in it:
            yield it["group"]
        if "items" in it:
            yield from names_in(it["items"])
        elif it.get("name"):
            yield it["name"]


# ------------------------------------------------------------------ Android icon layers
def launcher_background():
    dots = "".join(f'    <path android:fillColor="#FFFFFF" android:fillAlpha="0.55" android:pathData="{ellipse(x, y, r)}" />\n'
                   for x, y, r in ((18 + .176 * 72, 18 + .188 * 72, 1.6), (18 + .84 * 72, 18 + .273 * 72, 1.1),
                                   (18 + .82 * 72, 18 + .82 * 72, 1.6), (18 + .137 * 72, 18 + .781 * 72, 1)))
    items = "\n".join(f'                <item android:offset="{o:g}" android:color="{c}" />' for o, c in zip((0, .5, 1), ICON_BG))
    return f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by tools/gen_mascots.py. Do not edit by hand. R04 icon background (mint, sky, lavender). -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:aapt="http://schemas.android.com/aapt"
    android:width="108dp" android:height="108dp"
    android:viewportWidth="108" android:viewportHeight="108">
    <path android:pathData="M0,0 H108 V108 H0 Z">
        <aapt:attr name="android:fillColor">
            <gradient android:type="linear" android:startX="18" android:startY="18" android:endX="90" android:endY="90">
{items}
            </gradient>
        </aapt:attr>
    </path>
{dots}</vector>
"""


def simple_vector(d, size, dp, comment):
    return f"""<?xml version="1.0" encoding="utf-8"?>
<!-- Generated by tools/gen_mascots.py. Do not edit by hand. {comment} -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="{dp}dp" android:height="{dp}dp"
    android:viewportWidth="{size}" android:viewportHeight="{size}">
    <path android:fillColor="#FFFFFF" android:pathData="{d}" />
</vector>
"""


# ------------------------------------------------------------------ portal symbols
def site_symbols():
    pal = PALETTES["purikura"]
    out = ["<!-- mascots:begin (generated by tools/gen_mascots.py; do not edit by hand) -->"]
    out.append(f'  <symbol id="hb-glyph" viewBox="0 0 24 24"><path fill="currentColor" d="{glyph_d(24, 1, pads=False)}"/></symbol>')
    for sym, mood in (("hb-bunny", "happy"), ("hb-happy", "joy")):
        body = svg_items(for_mood(mascot(), mood), pal, sym).replace("\n", "")
        body = re.sub(r">\s+<", "><", body)
        out.append(f'  <symbol id="{sym}" viewBox="0 0 120 120">{body}</symbol>')
    out.append("  <!-- mascots:end -->")
    return "\n".join(out)


def write_site():
    html = SITE_INDEX.read_text(encoding="utf-8")
    block = re.compile(r"<!-- mascots:begin.*?<!-- mascots:end -->", re.S)
    assert block.search(html), "site/index.html: missing the <!-- mascots:begin --> … <!-- mascots:end --> markers"
    SITE_INDEX.write_text(block.sub(lambda _: site_symbols().lstrip(), html, count=1), encoding="utf-8")


# ------------------------------------------------------------------ checks
def contrast(a, b):
    def lum(h):
        def ch(v):
            v /= 255
            return v / 12.92 if v <= 0.03928 else ((v + 0.055) / 1.055) ** 2.4
        n = int(h[1:], 16)
        r, g, b_ = (ch((n >> s) & 255) for s in (16, 8, 0))
        return 0.2126 * r + 0.7152 * g + 0.0722 * b_
    la, lb = sorted((lum(a), lum(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


def check_icon():
    low = min(contrast(ICON_INK, c) for c in ICON_BG)
    assert low >= 3, f"icon outline/background contrast {low:.1f}:1 < 3:1"
    k, tx, ty = adaptive_fit()
    r = max(math.hypot(tx + x * k - 54, ty + y * k - 54) for x, y in outline_points())
    assert r <= 35.5, f"adaptive icon reaches r={r:.1f}dp: clipped by the 72dp circle mask"
    return low


def main():
    drawable, animator, values = RES / "drawable", RES / "animator", RES / "values"
    for d in (BRAND, drawable, animator, values):
        d.mkdir(parents=True, exist_ok=True)
    check_accessory()
    full = mascot()
    for old in ("kawaii", "pro"):  # the pre-P2 set
        for p in (BRAND / f"mascot-{old}.svg", drawable / f"mascot_{old}.xml", drawable / f"mascot_{old}_anim.xml"):
            p.unlink(missing_ok=True)
    for name in ("mascot_glint", "mascot_ear_l", "mascot_ear_r", "mascot_blink", "mascot_blush"):
        if name not in ANIMATORS:
            (animator / f"{name}.xml").unlink(missing_ok=True)
    for mood in MOODS:
        items = for_mood(full, mood)
        (BRAND / f"mascot-{mood}.svg").write_text(to_svg(items, f"m{mood[:2]}"))
        (drawable / f"mascot_{mood}.xml").write_text(to_vector(items))
        targets = targets_for(mood, set(names_in(items)))
        (drawable / f"mascot_{mood}_anim.xml").write_text(to_avd(mood, targets))
    print(f"wrote mascot-<mood>.svg + mascot_<mood>[_anim].xml for {len(MOODS)} moods")
    for name, (duration, props) in ANIMATORS.items():
        (animator / f"{name}.xml").write_text(to_animator(duration, props))
    (values / "mascot_themes.xml").write_text(to_theme_values())
    (BRAND / "mascot-live.svg").write_text(live_svg())
    (BRAND / "mascot-live.css").write_text(live_css())
    (BRAND / "mascot-mini.svg").write_text(to_svg(mini(), "mm"))
    print(f"wrote {len(ANIMATORS)} animators, values/mascot_themes.xml, mascot-live.svg/.css, mascot-mini.svg")
    write_icon()
    write_site()
    print("wrote the mascot symbols in site/index.html")


def write_icon():
    """App icon (R04, owner's choice of the P2 icon, 2026-12-08) and the icon layers derived from the mascot."""
    drawable = RES / "drawable"
    low = check_icon()
    (BRAND / "hoppy-icon.svg").write_text(icon_svg())
    (BRAND / "hoppy-icon-small.svg").write_text(small_icon_svg())
    (BRAND / "hoppy-glyph.svg").write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="120" height="120">'
        f'<path fill="#000" d="{glyph_d(120, 2)}"/></svg>\n')
    (drawable / "ic_notification.xml").write_text(simple_vector(glyph_d(24, 1.5, pads=False), 24, 24, "Status-bar icon: Hoppy's head."))
    x0, y0, x1, y1 = HEAD_BOX
    k = 44 / max(x1 - x0, y1 - y0)  # themed icon: the head inside the 66dp safe zone
    mono = to_d(head_silhouette(), k, 54 - k * (x0 + x1) / 2, 54 - k * (y0 + y1) / 2)
    (drawable / "ic_launcher_monochrome.xml").write_text(simple_vector(mono, 108, 108, "Themed icon: Hoppy's head."))
    (drawable / "ic_launcher_background.xml").write_text(launcher_background())
    print(f"wrote assets/brand/hoppy-icon.svg, hoppy-icon-small.svg, hoppy-glyph.svg, ic_notification, "
          f"ic_launcher_{{background,monochrome}} (outline/background >= {low:.1f}:1)")


if __name__ == "__main__":
    main()
