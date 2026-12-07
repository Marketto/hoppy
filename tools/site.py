#!/usr/bin/env python3
"""Build (and optionally preview) the download portal in site/.

    python3 tools/site.py build --out _site --base-url https://<owner>.github.io/<repo> --repo <owner>/<repo>
    python3 tools/site.py serve            # build to a temp dir and serve on http://localhost:8000
    python3 tools/site.py screenshots --out _site   # after build: screenshots/*.png (Playwright)

Steps: copy site/, fill __BASE_URL__/__REPO__, generate qr.svg pointing at the base URL,
convert the bundled app fonts (already subsetted by tools/fonts.py) to WOFF2, copy the
icon, render the legal pages (tools/legal.py → legal/), write sidestore.json
(AltStore/SideStore source of the iPhone/iPad app, from the
latest GitHub release). Needs: pip install segno fonttools brotli.
Deployed by .github/workflows/pages.yml on pushes to main that touch the site, on every
published release and when release.yml asks for it after publishing (so the source always
lists the newest .ipa). `--require-release` (CI) fails instead of writing a source without
versions when the GitHub API cannot be reached; GH_TOKEN/GITHUB_TOKEN raise the rate limit.

`screenshots` renders the Ubuntu "How it works" mockups of a built site to
`screenshots/linux-{send,receive}.png` (English, light). The AppStream metainfo of the .deb
(`apps/linux/app.hoppy.Hoppy.metainfo.xml`) links them, so App Center / GNOME Software /
Discover show them: keep these file names. Needs Playwright + Chromium (pages.yml has both).
"""
from __future__ import annotations

import argparse
import functools
import http.server
import json
import os
import shutil
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
FONTS = ROOT / "apps/android/app/src/main/res/font"
WEB_FONTS = ["mochiy_pop_one", "zen_maru_gothic_medium", "zen_maru_gothic_black"]
DEFAULT_REPO = "Marketto/hoppy"
IOS_ASSET = "Hoppy-ios-unsigned.ipa"  # release.yml job `ios`; never rename (docs/release.md)
IOS_BUNDLE_ID = "app.hoppy.ios"
IOS_MIN_OS = "15.0"
SOURCE_FILE = "sidestore.json"
SUMS_ASSET = "SHA256SUMS.txt"  # release.yml `publish` job: `sha256sum *` of every asset


def latest_release(repo: str, timeout: float = 20) -> dict | None:
    """`releases/latest` of the repository; None when there is no release yet (404)."""
    req = urllib.request.Request(f"https://api.github.com/repos/{repo}/releases/latest",
                                 headers={"Accept": "application/vnd.github+json", "User-Agent": "hoppy-site"})
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:  # noqa: S310 (fixed https URL)
            return json.load(r)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def asset_sha256(release: dict | None, name: str, timeout: float = 20) -> str | None:
    """SHA-256 of asset `name` from the release's SHA256SUMS.txt; None if unavailable."""
    sums = next((a for a in (release or {}).get("assets", []) if a.get("name") == SUMS_ASSET), None)
    url = (sums or {}).get("browser_download_url", "")
    if not url.startswith("https://"):
        return None
    try:
        with urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "hoppy-site"}),
                                    timeout=timeout) as r:  # noqa: S310 (https URL of the release)
            text = r.read(1 << 20).decode("utf-8", "replace")
    except (OSError, ValueError) as e:
        print(f"! {SOURCE_FILE}: {SUMS_ASSET} unavailable ({e}); writing it without sha256")
        return None
    return parse_sha256sums(text).get(name)


def parse_sha256sums(text: str) -> dict[str, str]:
    """`sha256sum` output (`<64 hex>  <name>`, `*name` in binary mode) → {name: hex}."""
    out = {}
    for line in text.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) == 2 and len(parts[0]) == 64 and all(c in "0123456789abcdefABCDEF" for c in parts[0]):
            out[parts[1].lstrip("*")] = parts[0].lower()
    return out


def sidestore_source(base_url: str, repo: str, release: dict | None, sha256: str | None = None) -> dict:
    """AltStore/SideStore source (https://faq.altstore.io/developers/make-a-source) listing the
    iPhone/iPad app with the .ipa of `release`, or no version when it has none. The version must
    equal the app's CFBundleShortVersionString (build-ipa.sh drops a `-suffix`), or SideStore
    refuses the download. `sha256` (of the .ipa, from SHA256SUMS.txt) lets SideStore check the
    download."""
    app = {
        "name": "Hoppy",
        "bundleIdentifier": IOS_BUNDLE_ID,
        "developerName": "Marco Ricupero",
        "subtitle": "Send files to nearby devices with a hop.",
        "localizedDescription": (
            "Hoppy sends files between nearby devices (Windows, Mac, Ubuntu, Android, iPhone and iPad) "
            "on the same Wi-Fi: Share → Hoppy, tap a device, done. Encrypted, with optional device "
            "verification. Receives while the app is open."),
        "iconURL": f"{base_url}/hoppy-512.png",
        "tintColor": "#A82B52",
        "category": "utilities",
        "screenshots": [],
        "versions": [],
        # Declared because SideStore/AltStore compare them with the app's Info.plist.
        "appPermissions": {
            "entitlements": [],
            "privacy": {
                "NSLocalNetworkUsageDescription":
                    "Hoppy looks for your devices on this Wi-Fi network to send and receive files.",
            },
        },
    }
    asset = next((a for a in (release or {}).get("assets", []) if a.get("name") == IOS_ASSET), None)
    if release and asset:
        tag = str(release.get("tag_name", ""))
        version = tag[1:] if tag.startswith("v") else tag
        app["versions"].append({
            "version": version.split("-", 1)[0],
            "date": release.get("published_at") or release.get("created_at"),
            "localizedDescription": f"Hoppy {version}: {release.get('html_url', f'https://github.com/{repo}/releases')}",
            "downloadURL": f"https://github.com/{repo}/releases/download/{tag}/{IOS_ASSET}",
            "size": int(asset.get("size", 0)),
            "minOSVersion": IOS_MIN_OS,
        })
        if sha256:
            app["versions"][-1]["sha256"] = sha256
    return {
        "name": "Hoppy",
        "identifier": "io.github.marketto.hoppy",
        "subtitle": "Hoppy for iPhone and iPad",
        "description": "Official source of Hoppy (unsigned .ipa from the GitHub releases).",
        "iconURL": f"{base_url}/hoppy-512.png",
        "website": f"{base_url}/",
        "tintColor": "#A82B52",
        "featuredApps": [IOS_BUNDLE_ID],
        "apps": [app],
        "news": [],
    }


@functools.cache
def hoppy_legal():
    """tools/legal.py as a module (loaded by path: tools/ is not a package)."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("hoppy_legal", ROOT / "tools" / "legal.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def build(out: Path, base_url: str, repo: str, require_release: bool = False) -> None:
    import segno
    from fontTools.ttLib import TTFont

    base_url = base_url.rstrip("/")
    if out.exists():
        shutil.rmtree(out)
    shutil.copytree(SITE, out)
    # Legal pages: rendered again from docs/legal/ so a deploy never ships stale ones
    # (the committed copies in site/legal/ are checked by `tools/legal.py --check`).
    for path, text in hoppy_legal().outputs().items():
        if path.parent == hoppy_legal().SITE_OUT:
            (out / "legal" / path.name).write_text(text, encoding="utf-8")
    for f in out.rglob("*.html"):
        f.write_text(f.read_text(encoding="utf-8").replace("__BASE_URL__", base_url).replace("__REPO__", repo),
                     encoding="utf-8")
    for f in out.rglob("*.js"):
        f.write_text(f.read_text(encoding="utf-8").replace("__REPO__", repo), encoding="utf-8")

    segno.make(base_url + "/", error="m").save(str(out / "qr.svg"), scale=8, border=2, dark="#5B3A44")
    (out / "fonts").mkdir(exist_ok=True)
    for name in WEB_FONTS:
        font = TTFont(FONTS / f"{name}.ttf")
        font.flavor = "woff2"
        font.save(out / "fonts" / f"{name}.woff2")
    shutil.copy(ROOT / "assets/brand/hoppy-512.png", out / "hoppy-512.png")
    try:
        release = latest_release(repo)
    except (OSError, ValueError) as e:
        if require_release:
            raise SystemExit(f"✗ {SOURCE_FILE}: cannot read the latest release of {repo}: {e}") from e
        print(f"! {SOURCE_FILE}: latest release unavailable ({e}); writing it without versions")
        release = None
    source = sidestore_source(base_url, repo, release, asset_sha256(release, IOS_ASSET))
    (out / SOURCE_FILE).write_text(json.dumps(source, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    versions = [v["version"] for v in source["apps"][0]["versions"]]
    print(f"✓ {SOURCE_FILE}: {', '.join(versions) if versions else 'no iOS release yet'}")
    (out / ".nojekyll").write_text("")
    print(f"✓ site built in {out} for {base_url}")


# AppStream metainfo <screenshot> URLs depend on these names (apps/linux/app.hoppy.Hoppy.metainfo.xml).
SCREENSHOTS = {"linux-send.png": 0, "linux-receive.png": 1}


def screenshots(out: Path, port: int = 8798) -> None:
    """Render the Ubuntu send/receive flows of the built site in `out` to out/screenshots/."""
    import threading

    from playwright.sync_api import sync_playwright

    class Quiet(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), functools.partial(Quiet, directory=str(out)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    linux_ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36"
    fake = {"tag_name": "v1.0.0", "published_at": "2026-01-01T00:00:00Z",
            "assets": [{"name": "Hoppy-linux-amd64.deb"}]}
    (out / "screenshots").mkdir(exist_ok=True)
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page(viewport={"width": 1100, "height": 900}, device_scale_factor=2,
                                    color_scheme="light", reduced_motion="reduce", user_agent=linux_ua,
                                    locale="en-GB")
            page.route("https://api.github.com/**", lambda r: r.fulfill(
                status=200, content_type="application/json", body=json.dumps(fake)))
            page.goto(f"http://127.0.0.1:{port}/")
            page.click("#tab-linux")
            # One column per step (the portal's grid has 4) and no floating music button.
            page.add_style_tag(content="#music { display: none !important; } "
                               ".shots { grid-template-columns: repeat(var(--n), minmax(0, 1fr)) !important; } "
                               ".flow { padding: 16px; }")
            page.wait_for_timeout(400)
            flows = page.query_selector_all("#howto-panel .flow")
            if len(flows) < len(SCREENSHOTS):
                raise SystemExit("✗ screenshots: the Ubuntu flows were not rendered")
            for name, i in SCREENSHOTS.items():
                flows[i].screenshot(path=str(out / "screenshots" / name))
                print(f"✓ screenshots/{name}")
            browser.close()
    finally:
        server.shutdown()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--out", type=Path, default=ROOT / "_site")
    b.add_argument("--base-url", default=f"https://{DEFAULT_REPO.split('/')[0].lower()}.github.io/{DEFAULT_REPO.split('/')[1]}")
    b.add_argument("--repo", default=DEFAULT_REPO)
    b.add_argument("--require-release", action="store_true",
                   help=f"fail if the latest release cannot be read (CI), instead of an empty {SOURCE_FILE}")
    s = sub.add_parser("serve")
    s.add_argument("--port", type=int, default=8000)
    s.add_argument("--repo", default=DEFAULT_REPO)
    sc = sub.add_parser("screenshots", help="render screenshots/*.png of a built site (Playwright)")
    sc.add_argument("--out", type=Path, default=ROOT / "_site")
    a = ap.parse_args()

    if a.cmd == "build":
        build(a.out, a.base_url, a.repo, a.require_release)
        return 0
    if a.cmd == "screenshots":
        screenshots(a.out)
        return 0
    out = Path(tempfile.mkdtemp(prefix="hoppy-site-"))
    build(out, f"http://localhost:{a.port}", a.repo)
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(out))
    print(f"→ http://localhost:{a.port}/  (Ctrl+C to stop)")
    http.server.ThreadingHTTPServer(("127.0.0.1", a.port), handler).serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
