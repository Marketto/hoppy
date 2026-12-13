#!/usr/bin/env python3
"""Accessibility audit + screenshots of the desktop send window and of the themed dialogs
(crates/hoppy-cli/src/sendui: accept question, warnings, About, trusted devices, link pages).

    python3 tools/sendui_audit.py [--shots DIR] [--lang it|en]

Renders the real page (index.html with the mascot inlined, app.css, mascot.css, app.js, fonts) in
Playwright Chromium at the window's size, feeds it every sample view produced by Rust
(`hoppyw --dump-views`, built with cargo), in every theme, and runs axe-core (WCAG 2.2 AA +
best practice) on each; with reduced motion so nothing moves. The screens include the legal
(terms acceptance) screen and every `hoppyw dialog` page (`sendui::dialog::sample_views`); the
keyboard checks cover the device list, the legal boxes, Enter = Decline on the accept question,
the radio groups of "open a link", the "don't ask again until Hoppy closes" checkbox, the
"Connect an AI" checkboxes (`ai_clients`) and the "Send text" page (`compose`: Enter is a new
line, Ctrl+Enter = Next, Esc keeps a typed text, the counter); the six legal pages are audited too, as the window serves them
(with the "back" link and their own CSP), in light and dark. `--shots DIR` also saves
`send-ui-chromium-<lang>-<theme>-<screen>.png` (and `legal-page-<lang>-<page>-<scheme>.png`).
Exits 1 on any violation.

Needs: cargo, npm (axe-core), Playwright for Python (+ chromium).
"""
from __future__ import annotations

import functools
import http.server
import json
import subprocess
import sys
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "crates/hoppy-cli/src/sendui/web"
BRAND = ROOT / "assets/brand"
THEMES = ["purikura", "showa", "manga", "yume", "night"]
PORT = 8798

sys.path.insert(0, str(ROOT / "tools"))
from site_audit import axe_source  # noqa: E402

IPC_STUB = "window.ipc = { postMessage: (m) => { (window.__sent = window.__sent || []).push(m); } };"


def page_html() -> str:
    html = (WEB / "index.html").read_text(encoding="utf-8")
    return html.replace("<!--MASCOT:live-->", (BRAND / "mascot-live.svg").read_text(encoding="utf-8").strip())


def dump_views(lang: str) -> dict:
    out = subprocess.run(["cargo", "run", "-q", "-p", "hoppy", "--bin", "hoppyw", "--", "--dump-views", "--lang", lang],
                         cwd=ROOT, check=True, capture_output=True, text=True).stdout
    return json.loads(out.strip().splitlines()[-1])


def main() -> int:
    from playwright.sync_api import sync_playwright

    args = sys.argv[1:]
    shots = Path(args[args.index("--shots") + 1]) if "--shots" in args else None
    lang = args[args.index("--lang") + 1] if "--lang" in args else "it"
    data = dump_views(lang)
    html = page_html().encode()
    pages = {p["path"]: p for p in data.get("pages", [])}

    class Handler(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_GET(self):  # noqa: N802
            if self.path in pages:
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Security-Policy", pages[self.path]["csp"])
                self.end_headers()
                self.wfile.write(pages[self.path]["html"].encode())
                return
            if self.path.startswith("/legal/"):
                self.send_error(404)
                return
            if self.path == "/mascot.css":
                self.send_response(200)
                self.send_header("Content-Type", "text/css; charset=utf-8")
                self.end_headers()
                self.wfile.write((BRAND / "mascot-live.css").read_bytes())
                return
            if self.path in ("/", "/index.html"):
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.end_headers()
                self.wfile.write(html)
                return
            super().do_GET()

    server = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), functools.partial(Handler, directory=str(WEB)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    axe = axe_source()
    failures = 0
    with sync_playwright() as p:
        browser = p.chromium.launch()
        ctx = browser.new_context(viewport={"width": 420, "height": 580}, reduced_motion="reduce", locale=f"{lang}-IT",
                                  bypass_csp=True)  # only to inject axe; the page itself never needs it
        page = ctx.new_page()
        page.add_init_script(IPC_STUB)
        page.goto(f"http://127.0.0.1:{PORT}/index.html")
        page.wait_for_function("window.hoppy && (window.__sent || []).length > 0")
        page.add_script_tag(content=axe)
        for theme in THEMES:
            for item in data["views"]:
                page.evaluate("([i, v]) => { hoppy.init(i); hoppy.render(v); }",
                              [{"theme": theme, "lang": data["lang"], "title": data["title"]}, item["view"]])
                page.evaluate("document.fonts.ready")
                page.wait_for_timeout(60)
                res = page.evaluate("""async () => axe.run(document, { runOnly: { type: 'tag',
                    values: ['wcag2a', 'wcag2aa', 'wcag21aa', 'wcag22aa', 'best-practice'] } })""")
                problems = [(v["id"], n["target"], n.get("failureSummary", "").split("\n")[-1].strip())
                            for v in res["violations"] for n in v["nodes"]]
                # Keyboard: something is focused, and it is a button (legal: the first checkbox).
                focus = page.evaluate("document.activeElement && document.activeElement.tagName")
                want = {"legal": "INPUT", "compose": "TEXTAREA"}.get(item["view"]["screen"], "BUTTON")
                if focus != want:
                    problems.append(("focus", item["name"], f"focus on {focus}, not {want}"))
                if shots:
                    shots.mkdir(parents=True, exist_ok=True)
                    page.screenshot(path=str(shots / f"send-ui-chromium-{lang}-{theme}-{item['name']}.png"))
                mark = "✓" if not problems else "✗"
                print(f"{mark} {theme:<9} {item['name']:<14} {len(problems)} problem(s)")
                for pid, target, why in problems:
                    print(f"   - {pid} {target} {why}")
                failures += len(problems)
        # Keyboard flow on the device list: arrows move, Enter picks, Esc asks to leave.
        devices = next(i for i in data["views"] if i["name"] == "devices")
        page.evaluate("v => { window.__sent = []; hoppy.render(v); }", devices["view"])
        page.keyboard.press("ArrowDown")
        page.keyboard.press("Enter")
        page.keyboard.press("Escape")
        sent = page.evaluate("window.__sent")
        if sent != ['{"t":"pick","i":1}', '{"t":"escape"}']:
            print(f"✗ keyboard: sent {sent}")
            failures += 1
        else:
            print("✓ keyboard: ↓ Enter picks the 2nd device, Esc asks to close")
        # "Send text": labelled fields, the text area focused; Enter = new line, Esc with a
        # text does nothing, Ctrl+Enter sends name + text in one message; the counter follows.
        compose = next(i for i in data["views"] if i["name"] == "compose")
        page.evaluate("v => { window.__sent = []; hoppy.render({...v, screen: 'dialog'}); hoppy.render(v); }",
                      compose["view"])
        labels = page.evaluate("""() => ['compose-name', 'compose-text'].map(id =>
            (document.querySelector('label[for="' + id + '"]') || {}).textContent || '')""")
        focus = page.evaluate("document.activeElement && document.activeElement.dataset.key")
        page.keyboard.type("riga 1")
        page.keyboard.press("Enter")
        page.keyboard.type("è 🐰")
        page.keyboard.press("Escape")
        counter = page.evaluate("document.getElementById('compose-count').textContent")
        page.keyboard.press("Control+Enter")
        sent = page.evaluate("window.__sent")
        want = [json.dumps({"t": "compose", "name": "", "text": "riga 1\nè 🐰"}, ensure_ascii=False,
                           separators=(",", ":"))]
        if (not all(x.strip() for x in labels) or focus != "compose:text" or sent != want
                or not counter.startswith("10 ")):
            print(f"✗ keyboard (compose): labels {labels}, focus {focus}, counter {counter!r}, sent {sent}")
            failures += 1
        else:
            print("✓ keyboard (compose): labelled fields, Enter = new line, Esc keeps the text, Ctrl+Enter sends")
        # Legal screen: Space ticks the focused box; "Accept" stays disabled until Rust says
        # every box is ticked (here: never, the stub does not answer).
        legal = next(i for i in data["views"] if i["name"] == "legal")
        page.evaluate("v => { window.__sent = []; hoppy.render(v); }", legal["view"])
        page.keyboard.press("Space")
        sent = page.evaluate("window.__sent")
        disabled = page.evaluate("document.querySelector('.footer .btn.primary').disabled")
        if sent != ['{"t":"tick","k":"terms","on":true}'] or not disabled:
            print(f"✗ keyboard (legal): sent {sent}, accept disabled={disabled}")
            failures += 1
        else:
            print("✓ keyboard (legal): Space ticks the first box, Accept stays disabled")
        # Accept question (dialog.rs): Decline has the focus, so Enter / Space decline and
        # never accept (invariant 3); Esc = closed (= declined).
        offer = next(i for i in data["views"] if i["name"] == "offer")
        page.evaluate("v => { window.__sent = []; hoppy.render({...v, screen: 'dialog'}); hoppy.render(v); }",
                      offer["view"])
        page.keyboard.press("Enter")
        page.keyboard.press("Escape")
        sent = page.evaluate("window.__sent")
        if sent != ['{"t":"choose","i":1}', '{"t":"escape"}']:
            print(f"✗ keyboard (offer): sent {sent}")
            failures += 1
        else:
            print("✓ keyboard (offer): Enter declines, Esc closes")
        # Open a link: arrows move the radio choice; the primary button opens.
        link = next(i for i in data["views"] if i["name"] == "link_open")
        page.evaluate("v => { window.__sent = []; hoppy.render({...v, screen: 'dialog'}); hoppy.render(v); }",
                      link["view"])
        page.focus('[data-key="opt:0:0"]')
        page.keyboard.press("ArrowDown")
        page.focus('[data-key="btn:choose:105"]')
        page.keyboard.press("Enter")
        sent = page.evaluate("window.__sent")
        if sent != ['{"t":"opt","g":0,"v":1}', '{"t":"choose","i":105}']:
            print(f"✗ keyboard (link_open): sent {sent}")
            failures += 1
        else:
            print("✓ keyboard (link_open): ↓ picks the next direction, Enter on Link opens")
        # "Don't ask again until Hoppy closes": a real, labelled checkbox, unticked; Decline
        # keeps the focus (Enter never accepts); Space on the box only reports the tick.
        ask = next(i for i in data["views"] if i["name"] == "message_ask")
        page.evaluate("v => { window.__sent = []; hoppy.render({...v, screen: 'dialog'}); hoppy.render(v); }",
                      ask["view"])
        info = page.evaluate("""() => { const b = document.querySelector('[data-key="chk:remember"]');
            return b && { type: b.type, checked: b.checked, label: b.closest('label').textContent,
                          focus: document.activeElement.dataset.key }; }""")
        page.focus('[data-key="chk:remember"]')
        page.keyboard.press("Space")
        sent = page.evaluate("window.__sent")
        if (not info or info["type"] != "checkbox" or info["checked"] or not info["label"].strip()
                or info["focus"] != "btn:choose:111" or sent != ['{"t":"remember","on":true}']):
            print(f"✗ keyboard (remember): {info}, sent {sent}")
            failures += 1
        else:
            print("✓ keyboard (remember): unticked labelled checkbox, Decline focused, Space ticks it")
        # "Connect an AI…": one real checkbox per app, each inside its label, all ticked; the
        # primary "Connect" has the focus; Space on a box only reports it (Rust keeps state).
        ai = next(i for i in data["views"] if i["name"] == "ai_clients")
        page.evaluate("v => { window.__sent = []; hoppy.render({...v, screen: 'home'}); hoppy.render(v); }",
                      ai["view"])
        boxes = page.evaluate("""() => [...document.querySelectorAll('[data-key^="pick:"]')].map(b => ({
            type: b.type, checked: b.checked, label: (b.closest('label') || {}).textContent || '',
            legend: ((b.closest('fieldset') || document).querySelector('legend') || {}).textContent || '' }))""")
        focus = page.evaluate("document.activeElement && document.activeElement.dataset.key")
        page.focus('[data-key="pick:1"]')
        page.keyboard.press("Space")
        sent = page.evaluate("window.__sent")
        want = len(ai["view"]["picks"]["items"])
        if (len(boxes) != want or any(b["type"] != "checkbox" or not b["checked"] or not b["label"].strip()
                                      or not b["legend"].strip() for b in boxes)
                or focus != "btn:choose:162" or sent != ['{"t":"toggle","i":1,"on":false}']):
            print(f"✗ keyboard (ai_clients): {boxes}, focus {focus}, sent {sent}")
            failures += 1
        else:
            print("✓ keyboard (ai_clients): labelled checkboxes all ticked, Connect focused, Space unticks")
        # The legal pages as served in the window (no theme: light/dark from the system).
        for path, item in pages.items():
            for scheme in ("light", "dark"):
                pg = ctx.new_page()
                pg.emulate_media(color_scheme=scheme, reduced_motion="reduce")
                pg.goto(f"http://127.0.0.1:{PORT}{path}")
                pg.add_script_tag(content=axe)
                res = pg.evaluate("""async () => axe.run(document, { runOnly: { type: 'tag',
                    values: ['wcag2a', 'wcag2aa', 'wcag21aa', 'wcag22aa', 'best-practice'] } })""")
                problems = [(v["id"], n["target"], n.get("failureSummary", "").split("\n")[-1].strip())
                            for v in res["violations"] for n in v["nodes"]]
                back = pg.evaluate("document.querySelector('main > p:first-child a')?.getAttribute('href')")
                if back != "../index.html":
                    problems.append(("back-link", path, f"first link is {back}"))
                if shots:
                    name = path.rsplit("/", 1)[-1].replace(".html", "")
                    pg.screenshot(path=str(shots / f"legal-page-{name}-{scheme}.png"))
                mark = "✓" if not problems else "✗"
                print(f"{mark} page     {path:<26} {scheme:<5} {len(problems)} problem(s)")
                for pid, target, why in problems:
                    print(f"   - {pid} {target} {why}")
                failures += len(problems)
                pg.close()
        browser.close()
    server.shutdown()
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
