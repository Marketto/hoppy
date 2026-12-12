# AGENTS.md — Hoppy

Entry point for AI agents (Claude Code, Codex, Cursor, …). Read this file first,
then **only** the skill/doc the router points you to. Humans: see `README.md`.

Hoppy sends files between nearby devices (Windows, macOS, Linux, Android, iPhone)
as simply as possible: "Send to → Hoppy", tap a device, done. Current stage:
**PoC — Windows + Ubuntu + macOS desktop app + Android app + iPhone/iPad app (sideloaded),
LAN only, protocol v1 (Noise XX end-to-end encryption, ADR 0010) with a flagged v0 fallback**.

## 1. Task router

Match the request to a row, load the skill, follow it. One request may hit several rows.

| If the task is about… | Load skill | Verify with |
| --- | --- | --- |
| Wire format, discovery messages, limits, file-name rules | `.claude/skills/hoppy-protocol-change/SKILL.md` | `python3 tools/dev.py all` |
| Rust core (discovery, transfer, sanitizing) | `.claude/skills/hoppy-rust-core/SKILL.md` | `python3 tools/dev.py check` |
| Desktop CLI, Windows "Send to", installer, the desktop send window (all desktops) | `.claude/skills/hoppy-windows/SKILL.md` | `python3 tools/dev.py check` (+ `python3 tools/sendui_audit.py`) |
| Ubuntu/Linux desktop (tray, notifications, right-click entries, .deb) | `.claude/skills/hoppy-linux/SKILL.md` | `python3 tools/dev.py check` (+ `cargo deb -p hoppy`) |
| Mac desktop (menu-bar app, Finder service, login item, Hoppy.app/.dmg, signing) | `.claude/skills/hoppy-macos/SKILL.md` | `python3 tools/dev.py check` + CI job `macOS · tests + universal Hoppy.app` (annotations) |
| Links, messages, channels, control channel, MCP (all desktops) | `docs/platforms/desktop-links-mcp.md` | `python3 tools/dev.py check` + `python3 tools/dev.py interop` |
| Android app (UI, service, share target, storage) | `.claude/skills/hoppy-android/SKILL.md` | `python3 tools/dev.py android-test` (+ CI build) |
| iPhone/iPad app (SwiftUI, Share extension, Rust FFI, unicast sweep, unsigned .ipa / Sideloadly) | `.claude/skills/hoppy-ios/SKILL.md` | `python3 tools/dev.py check` + CI job `iOS · Rust core + unsigned Hoppy.app + simulator tests` (annotations) |
| Themes, theme picker, animations, mascots, music, fonts, app icon | `.claude/skills/hoppy-themes/SKILL.md` | `python3 tools/dev.py mascots` / `music` (+ CI build) |
| Cross-implementation bugs ("works Rust→Rust, not with Android") | `.claude/skills/hoppy-interop-test/SKILL.md` | `python3 tools/dev.py interop` |
| New transport (BLE, Wi-Fi Direct/Aware, relay) or new platform | `.claude/skills/hoppy-new-transport/SKILL.md` | depends; write an ADR |
| Releases, installers, download portal, enabling a platform | `.claude/skills/hoppy-release/SKILL.md` | `python3 tools/site.py serve` + Release run with *publish* off |
| Terms of use, privacy policy, third-party licences, acceptance modal texts | `docs/legal/README.md` | `python3 tools/dev.py licenses` / `legal` + `check` (+ `a11y`) |
| An architectural decision, or docs for agents | `.claude/skills/hoppy-docs-adr/SKILL.md` | `python3 tools/dev.py docs` |
| Anything else / unsure | read `docs/architecture.md`, then pick a row | `python3 tools/dev.py check` |

Specialised subagents live in `.claude/agents/` (`core-engineer`, `android-engineer`,
`windows-engineer`, `protocol-reviewer`). Use `protocol-reviewer` after any change that
touches bytes on the wire or files written to disk.

## 2. Repository map

`crates/` Rust (core, CLI + tray GUI + MCP, FFI for iOS) · `apps/` per platform (android core/app, windows, linux, macos, ios) · `tools/dev.py` one runner for everything · `site/` download portal · `docs/` protocol, architecture, ADRs, legal.
Full map: `docs/repo-map.md`. Find code with `grep -n` and read only the lines you need (large files such as `tools/hoppy_ref.py` by section).

## 3. Invariants (never break these)

1. **Three implementations, one protocol.** Rust, Kotlin and Python must change together
   with `docs/protocol.md` and `docs/test-vectors.json` (iOS runs the Rust core through
   `crates/hoppy-ffi`: never a 4th implementation in Swift). A wire change without a vector and
   an interop run is not done.
2. **Never trust a received name.** All file names go through the §4 sanitizer; files are
   written to a temporary/pending location and published only after the SHA-256 matches.
3. **Never auto-accept by default.** Receiving asks the user unless they explicitly opt in.
4. **Android `:core` stays pure JVM** (no `android.*` imports) so it is testable off-device.
5. **No network work on the Android main thread**; `DiscoveryNode` already hops threads.
6. **Mascots, music, fonts and legal pages are generated**: edit `tools/gen_mascots.py` /
   `tools/gen_music.py` / run `tools/fonts.py`, never edit the XML/SVG/OGG/WAV/TTF outputs;
   legal texts are edited only in `docs/legal/` (`tools/legal.py` renders the HTML for the
   portal and the apps, `tools/licenses.py` the third-party licences).
7. **Encrypt by default** (ADR 0010). v1↔v1 is always encrypted; plaintext only with v0 peers and
   always flagged in the UI; never send to or auto-accept from a KeyChanged device; never weaken the
   SAS commit/reveal; no internet relay until plaintext is switched off.
8. **Original art only.** Mascots must not resemble existing characters or brands; music
   must not quote or imitate existing tunes (game, anime, pop).
9. **Public repo: never commit sensitive data** — credentials, tokens, keystores, `.env`,
   personal e-mails, IPs or paths of real machines, names of anyone other than the author
   (exception: copyright/attribution lines that third-party licences require, in
   `docs/legal/third-party-licenses.*` and its generated copies, e-mails stripped).
   The author is credited as **Marco Ricupero** (LICENSE, Cargo `authors`, installer
   publisher, .deb maintainer, portal footer); commit as
   `Marco Ricupero <Marketto@users.noreply.github.com>`, never with a personal e-mail. `python3 tools/dev.py secrets` (part of
   `check` and CI) must pass before every commit; signing keys come from CI secrets only.
10. **Accessible by default (WCAG 2.2 AA).** Text contrast ≥ 4.5:1 (large text 3:1) in every
    theme and in light/dark on the portal; pastels are decoration only. Enforced by
    `tools/contrast.py` (app, in `check`) and `tools/site_audit.py` (portal, gates deploy).

## 4. Commands

```
python3 tools/dev.py doctor        # what this machine can build
python3 tools/dev.py check         # fmt + clippy + Rust tests + Python selftest + docs lint + contrast + secrets scan
python3 tools/dev.py a11y          # axe-core audit of the portal (Playwright)
python3 tools/dev.py interop       # cross-language wire tests
python3 tools/dev.py all           # what CI runs on Linux
cargo run -p hoppy -- receive --yes --dir /tmp/in     # desktop receiver
cargo run -p hoppy -- send --to 127.0.0.1 FILE        # desktop sender
python3 tools/hoppy_ref.py peers                      # who is on the LAN?
```

The Android app needs the Android SDK; where it is missing, rely on CI
(`.github/workflows/ci.yml`) and on `python3 tools/dev.py interop` for the networking.
The iOS app needs macOS + Xcode: on Linux only the Rust FFI tests and `tools/ios_check.py`
run; CI builds it (job `ios`).

## 5. Conventions

- Code, comments, commit messages and agent docs: **English**. User-facing strings: English
  + Italian (`values-it`); the product owner is Italian.
- Rust: edition 2024, `cargo fmt`, clippy clean with `-D warnings`, blocking std I/O + threads
  (no async runtime in v0). Errors: `hoppy_core::Error`; CLI uses `anyhow`.
- Kotlin: official style, Views + Material 3 (no Compose in the PoC), minSdk 29.
- Keep the UI minimal: one primary action per screen, mascot on top, no settings screens.
- Commits: imperative mood, scope prefix (`core:`, `cli:`, `android:`, `protocol:`, `docs:`).
- Every behaviour change updates the doc it contradicts in the same commit.
- **Cleanup**: temporary files, reports, screenshots and scratch copies are deleted at the end of the task by whoever created them (agent, skill, tool, test) once no longer needed; only intended archives stay.

## 6. Status and next steps

See `docs/roadmap.md`. Open questions are tracked as "Proposed" ADRs in `docs/decisions/`.
