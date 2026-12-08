#!/usr/bin/env python3
"""Render desktop/web app icons from the generated launcher icon (needs Playwright + Pillow).

Input: assets/brand/hoppy-icon.svg, written by tools/gen_mascots.py (R04, the P2 icon: Hoppy with his
parcel, ink outline and shading, on the mint/sky/lavender gradient). It is a 108x108 adaptive canvas: the
Android foreground PNGs use all of it (the launcher mask crops it); everything else shows its central 80
units as a rounded square. Writes assets/brand/hoppy-512.png (web portal, social preview) and
assets/brand/hoppy.ico (Windows installer/exe: hoppy-icon-small.svg, the head, at 16-32 px, the full icon
from 48 px). Run after tools/gen_mascots.py changes the icon.

Also writes the Linux hicolor set in assets/brand/linux/ (packaged by cargo-deb, the tray
icon is embedded from hoppy-48.png / hoppy-128.png): PNGs resized from hoppy-512.png and a
scalable hoppy.svg with the same crop and rounded corners.
`python3 tools/gen_icons.py --linux` redoes only that part (Pillow only, no browser).

`--preview` writes only assets/brand/mascots-preview.png (Hoppy in the five themes and eight moods, from
mascot-live.svg/.css); `--ios` also renders the in-app mascots from them. `--android` writes the
Android launcher foreground PNGs (mipmap-*/ic_launcher_foreground.png, used by
mipmap-anydpi-v26/ic_launcher.xml), also run by the default (full) mode.

`--macos` writes assets/brand/macos/ (Playwright + Pillow): hoppy-1024.png (the app icon on
Apple's 1024 grid: an 824 px rounded square with a soft shadow), Hoppy.icns (every size,
packaged by apps/macos/build-app.sh) and menubar-template.png (36 px = 18 pt @2x: Hoppy's head
as a black-and-alpha template image for the menu bar, eyes and inner ears cut out, from
assets/brand/hoppy-glyph.svg; embedded by crates/hoppy-cli/src/macos/ui.rs). Also run by the default (full) mode.
"""
import io
import sys
from pathlib import Path

from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
from gen_mascots import ADAPTIVE_R  # noqa: E402  (shared icon: outline radius in the 108dp canvas)

ROOT = Path(__file__).resolve().parent.parent
BRAND = ROOT / "assets" / "brand"
LINUX = BRAND / "linux"
MACOS = BRAND / "macos"
CROP = "14 14 80 80"  # viewBox: everything the 72dp launcher mask shows, plus a margin
RADIUS = 112 / 512  # corner radius as a fraction of the side (same as the PNG)
LINUX_SIZES = (48, 128, 256, 512)
SVG_HEADER = 'viewBox="0 0 108 108" width="108" height="108"'


def write_linux_icons() -> None:
    LINUX.mkdir(exist_ok=True)
    src = Image.open(BRAND / "hoppy-512.png").convert("RGBA")
    for size in LINUX_SIZES:
        img = src if size == 512 else src.resize((size, size), Image.LANCZOS)
        img.save(LINUX / f"hoppy-{size}.png", optimize=True)
    svg = (BRAND / "hoppy-icon.svg").read_text()
    assert SVG_HEADER in svg, "unexpected hoppy-icon.svg header"
    x, y, w, h = (float(v) for v in CROP.split())
    head, body = svg.split(">", 1)  # the <svg …> opening tag, then the drawing
    head = head.replace(SVG_HEADER, f'viewBox="{CROP}" width="256" height="256"')
    body = body.rsplit("</svg>", 1)[0]
    clip = (f'<defs><clipPath id="hoppy-round"><rect x="{x:g}" y="{y:g}" width="{w:g}" '
            f'height="{h:g}" rx="{w * RADIUS:g}"/></clipPath></defs>')
    (LINUX / "hoppy.svg").write_text(f'{head}>{clip}<g clip-path="url(#hoppy-round)">{body}</g></svg>\n')
    print("wrote assets/brand/linux/hoppy-{" + ",".join(map(str, LINUX_SIZES)) + "}.png, hoppy.svg")


def write_macos_icons(page) -> None:
    """Renders the macOS app icon and menu-bar template with a Playwright `page`."""
    MACOS.mkdir(exist_ok=True)
    svg = (BRAND / "hoppy-icon.svg").read_text().replace(
        SVG_HEADER, f'viewBox="{CROP}" width="824" height="824"')
    assert f'viewBox="{CROP}"' in svg, "unexpected hoppy-icon.svg header"
    radius = round(824 * RADIUS)
    page.set_viewport_size({"width": 1024, "height": 1024})
    page.set_content(
        '<body style="margin:0;background:transparent"><div style="position:absolute;left:100px;'
        f'top:88px;width:824px;height:824px;border-radius:{radius}px;overflow:hidden;'
        f'filter:drop-shadow(0 12px 14px rgba(0,0,0,.28))">{svg}</div></body>')
    master = MACOS / "hoppy-1024.png"
    page.screenshot(path=str(master), omit_background=True)
    big = Image.open(master).convert("RGBA")
    sizes = [16, 32, 64, 128, 256, 512]
    big.save(MACOS / "Hoppy.icns", append_images=[big.resize((s, s), Image.LANCZOS) for s in sizes])
    # Template: render large, keep only alpha (black), then downsample for clean edges.
    page.set_viewport_size({"width": 288, "height": 288})
    glyph = (BRAND / "hoppy-glyph.svg").read_text().replace('width="120" height="120"', 'width="288" height="288"')
    page.set_content(f'<body style="margin:0;background:transparent">{glyph}</body>')
    tmp = MACOS / "menubar-template.png"
    page.screenshot(path=str(tmp), omit_background=True)
    alpha = Image.open(tmp).convert("RGBA").getchannel("A").resize((36, 36), Image.LANCZOS)
    out = Image.new("RGBA", (36, 36), (0, 0, 0, 0))
    out.putalpha(alpha)
    out.save(tmp, optimize=True)
    print("wrote assets/brand/macos/hoppy-1024.png, Hoppy.icns, menubar-template.png")


ANDROID_RES = ROOT / "apps" / "android" / "app" / "src" / "main" / "res"
ANDROID_DENSITIES = {"mdpi": 108, "hdpi": 162, "xhdpi": 216, "xxhdpi": 324, "xxxhdpi": 432}


# The launcher foreground (Android only) keeps more air than the shared icon: launchers crop the central 72dp to a
# circle, squircle or teardrop, so the mascot outline goes from ADAPTIVE_R (34dp, sized for the desktop crop) to
# ANDROID_R, well inside the 66dp safe zone (app-forge R04, CERCHIO.adattiva). Scaled about the centre (54, 54),
# where adaptive_fit() centres the outline; the background stays full bleed.
ANDROID_R = 31.0
SHRINK = """(s) => {
  const g = document.querySelector('svg g[filter]'), terra = [...g.parentNode.children].find(e => e.tagName === 'ellipse');
  const w = document.createElementNS('http://www.w3.org/2000/svg', 'g');
  w.setAttribute('transform', `translate(54 54) scale(${s}) translate(-54 -54)`);
  g.parentNode.insertBefore(w, terra || g);
  if (terra) w.appendChild(terra);
  w.appendChild(g);
}"""


def write_android_icons(page) -> None:
    """Android launcher foreground as PNGs (108 dp, every density): the R04 finish uses SVG filters (ink outline,
    shading), which vector drawables cannot express. Full bleed: the launcher mask crops it (the mascot fits the
    72dp circle, tools/gen_mascots.py `check_icon`)."""
    svg = (BRAND / "hoppy-icon.svg").read_text()
    assert SVG_HEADER in svg, "unexpected hoppy-icon.svg header"
    for dens, px in ANDROID_DENSITIES.items():
        page.set_viewport_size({"width": px, "height": px})
        page.set_content('<body style="margin:0;background:transparent">'
                         + svg.replace(SVG_HEADER, f'viewBox="0 0 108 108" width="{px}" height="{px}"') + "</body>")
        page.evaluate(SHRINK, ANDROID_R / ADAPTIVE_R)
        out = ANDROID_RES / f"mipmap-{dens}" / "ic_launcher_foreground.png"
        out.parent.mkdir(parents=True, exist_ok=True)
        page.screenshot(path=str(out), omit_background=True)
        Image.open(out).save(out, optimize=True)
    print("wrote mipmap-*/ic_launcher_foreground.png")


IOS_ASSETS = ROOT / "apps" / "ios" / "Hoppy" / "Assets.xcassets"  # app only (icon)
IOS_SHARED = ROOT / "apps" / "ios" / "Shared" / "Mascots.xcassets"  # app + Share extension
# In-app mascots (points): idle (mood happy) on the home screen, joy after a delivery. Light appearance =
# Purikura colours, dark appearance = Night colours (the iOS app follows the system: Purikura or Night).
IOS_MASCOTS = {"Mascot": "happy", "MascotHappy": "joy"}
IOS_MASCOT_PT = 160


def mascot_html(mood: str, theme: str, px: int) -> str:
    """One mood of assets/brand/mascot-live.svg in one theme, `px` wide (as the desktop page shows it)."""
    css = (BRAND / "mascot-live.css").read_text()
    art = (BRAND / "mascot-live.svg").read_text()
    art = art.replace('m-cel" data-mood="happy"', f'm-cel" data-mood="{mood}"', 1)
    art = art.replace('width="200" height="200"', f'width="{px}" height="{px}"', 1)
    art = art.replace('id="hm-', f'id="{theme}{mood}{px}-').replace('url(#hm-', f'url(#{theme}{mood}{px}-')
    return f'<style>{css}</style><div data-theme="{theme}" style="width:{px}px;height:{px}px">{art}</div>'


def write_ios_assets(page) -> None:
    """App icon (one opaque 1024 px square: iOS rounds the corners itself, and an icon with
    alpha would be shown on black) + the mascot images, into the Xcode asset catalog."""
    import json

    icon_set = IOS_ASSETS / "AppIcon.appiconset"
    icon_set.mkdir(parents=True, exist_ok=True)
    svg = (BRAND / "hoppy-icon.svg").read_text().replace(
        SVG_HEADER, f'viewBox="{CROP}" width="1024" height="1024"')
    assert f'viewBox="{CROP}"' in svg, "unexpected hoppy-icon.svg header"
    page.set_viewport_size({"width": 1024, "height": 1024})
    page.set_content(f'<body style="margin:0;background:#fff">{svg}</body>')
    icon = icon_set / "AppIcon-1024.png"
    page.screenshot(path=str(icon))
    Image.open(icon).convert("RGB").save(icon, optimize=True)
    (icon_set / "Contents.json").write_text(json.dumps({
        "images": [{"filename": icon.name, "idiom": "universal", "platform": "ios", "size": "1024x1024"}],
        "info": {"author": "tools/gen_icons.py", "version": 1},
    }, indent=2) + "\n")
    for name, mood in IOS_MASCOTS.items():
        folder = IOS_SHARED / f"{name}.imageset"
        folder.mkdir(parents=True, exist_ok=True)
        for old in folder.glob("*.png"):
            old.unlink()
        images = []
        for theme, suffix in (("purikura", ""), ("night", "-dark")):
            for scale in (2, 3):
                px = IOS_MASCOT_PT * scale
                page.set_viewport_size({"width": px, "height": px})
                page.set_content('<body style="margin:0;background:transparent">' + mascot_html(mood, theme, px) + "</body>")
                out = folder / f"{name}{suffix}-{scale}x.png"  # no "@": the secrets scan reads it as an e-mail
                page.screenshot(path=str(out), omit_background=True)
                Image.open(out).save(out, optimize=True)
                entry = {"filename": out.name, "idiom": "universal", "scale": f"{scale}x"}
                if suffix:
                    entry["appearances"] = [{"appearance": "luminosity", "value": "dark"}]
                images.append(entry)
        (folder / "Contents.json").write_text(json.dumps({
            "images": [{"idiom": "universal", "scale": "1x"}, *images],
            "info": {"author": "tools/gen_icons.py", "version": 1},
        }, indent=2) + "\n")
    (IOS_SHARED / "Contents.json").write_text(json.dumps(
        {"info": {"author": "tools/gen_icons.py", "version": 1}}, indent=2) + "\n")
    print(f"wrote {icon_set.relative_to(ROOT)} and {', '.join(IOS_MASCOTS)} (light + dark) in {IOS_SHARED.relative_to(ROOT)}")


def write_ico(page) -> None:
    """Windows icon: the head (hoppy-icon-small.svg) at 16/24/32 px, where the whole bunny is a smudge;
    the full icon (hoppy-512.png) from 48 px."""
    small = (BRAND / "hoppy-icon-small.svg").read_text()
    big = Image.open(BRAND / "hoppy-512.png").convert("RGBA")
    frames = {}
    page.set_viewport_size({"width": 256, "height": 256})
    page.set_content('<body style="margin:0;background:transparent">'
                     + small.replace('width="120" height="120"', 'width="256" height="256"', 1) + "</body>")
    head = Image.open(io.BytesIO(page.screenshot(omit_background=True))).convert("RGBA")
    for size in (16, 24, 32):
        frames[size] = head.resize((size, size), Image.LANCZOS)
    for size in (48, 64, 128, 256):
        frames[size] = big.resize((size, size), Image.LANCZOS)
    order = sorted(frames, reverse=True)
    frames[order[0]].save(BRAND / "hoppy.ico", format="ICO", sizes=[(n, n) for n in order],
                          append_images=[frames[n] for n in order[1:]])
    print("wrote assets/brand/hoppy.ico (the head at 16-32 px, the full icon from 48 px)")


PREVIEW_THEMES = {"purikura": "#ffe9f0", "showa": "#f4e9d0", "manga": "#ffffff", "yume": "#e9defb", "night": "#14151b"}
MOODS = ["happy", "joy", "wow", "oops", "sad", "think", "sleep", "love"]


def write_preview(page) -> None:
    """assets/brand/mascots-preview.png (README, docs/design/themes.md): Hoppy in the five themes, then the eight moods."""
    cell = ('<div style="display:inline-block;text-align:center;padding:6px 4px;font:600 13px system-ui,sans-serif;'
            'color:{fg};background:{bg};border-radius:14px;margin:3px">{art}<div>{label}</div></div>')
    row1 = "".join(cell.format(fg="#eceff1" if t == "night" else "#4a3940", bg=bg, art=mascot_html("happy", t, 132),
                               label=t.capitalize()) for t, bg in PREVIEW_THEMES.items())
    row2 = "".join(cell.format(fg="#4a3940", bg="#fff6f9", art=mascot_html(m, "purikura", 96), label=m) for m in MOODS)
    page.set_viewport_size({"width": 1000, "height": 600})
    page.set_content('<body style="margin:0;background:transparent"><div id="p" style="display:inline-block;padding:8px;'
                     f'background:#fdfbfc;border-radius:18px">{row1}<br>{row2}</div></body>')
    out = BRAND / "mascots-preview.png"
    page.locator("#p").screenshot(path=str(out), omit_background=True)
    Image.open(out).save(out, optimize=True)
    print("wrote assets/brand/mascots-preview.png")


def main() -> None:
    args = sys.argv[1:]
    if "--ios" in args:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as p:
            browser = p.chromium.launch()
            write_ios_assets(browser.new_page())
            browser.close()
        return
    if "--preview" in args:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as p:
            browser = p.chromium.launch()
            write_preview(browser.new_page())
            browser.close()
        return
    if "--android" in args:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as p:
            browser = p.chromium.launch()
            write_android_icons(browser.new_page())
            browser.close()
        return
    if "--macos" in args:
        from playwright.sync_api import sync_playwright

        with sync_playwright() as p:
            browser = p.chromium.launch()
            write_macos_icons(browser.new_page())
            browser.close()
        return
    if "--linux" not in args:
        from playwright.sync_api import sync_playwright

        svg = (BRAND / "hoppy-icon.svg").read_text().replace(
            SVG_HEADER, f'viewBox="{CROP}" width="512" height="512"')
        assert f'viewBox="{CROP}"' in svg, "unexpected hoppy-icon.svg header"
        html = ('<body style="margin:0;background:transparent"><div style="width:512px;height:512px;'
                f'border-radius:112px;overflow:hidden">{svg}</div></body>')
        png = BRAND / "hoppy-512.png"
        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page(viewport={"width": 512, "height": 512})
            page.set_content(html)
            page.screenshot(path=str(png), omit_background=True)
            write_macos_icons(page)
            write_ios_assets(page)
            write_android_icons(page)
            write_preview(page)
            write_ico(page)
            browser.close()
        print("wrote assets/brand/hoppy-512.png")
    write_linux_icons()


if __name__ == "__main__":
    main()
