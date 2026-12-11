# Repository map

Where things live (linked from AGENTS.md §2). Find code with `grep -n`, then read only the lines you need; `tools/hoppy_ref.py` is large (≈130 KB): read it by section.

```
crates/hoppy-core/     Rust library: protocol.rs, discovery.rs, transfer.rs, sanitize.rs, crypto.rs/session.rs (v1 Noise), trust.rs (TOFU),
                       guard.rs (receiver limits: aborted handshakes, open connections), links.rs (§8 links + inbox)
crates/hoppy-cli/      `hoppy` CLI (send / receive / peers / install) + `hoppyw` tray/Send GUI (Windows + Linux + macOS; themed send window in src/sendui/, ADR 0011)
                       + links/messages control channel (src/control/; `hoppy link|msg`) and the MCP server `hoppy mcp` (src/mcp.rs, src/claude_setup.rs; ADR 0012)
crates/hoppy-ffi/      C ABI over hoppy-core (staticlib → HoppyFFI.xcframework) for the iOS app
apps/android/core/     Pure-JVM Kotlin: same protocol for Android (unit + interop tested)
apps/android/app/      Android UI shell: share target, receive service, themes
apps/windows/          Windows installer (Inno Setup) and install script
apps/linux/            Linux app launcher (.desktop) shipped in the .deb
apps/macos/            Hoppy.app Info.plist, localised strings, build-app.sh (universal app + .dmg)
apps/ios/              iPhone/iPad: SwiftUI app + Share extension, XcodeGen project.yml, build-xcframework.sh / build-ipa.sh
site/                  Download portal (GitHub Pages), built by tools/site.py
tools/dev.py           ONE command runner for everything (see `--help`)
tools/hoppy_ref.py     Python reference implementation + debugging CLI (stdlib only)
tools/interop.sh       Rust ↔ Python ↔ Kotlin wire tests
tools/gen_mascots.py   Mascot source of truth → SVG + Android vectors + animations
tools/gen_music.py     Theme music source of truth → Android OGG + desktop WAV
tools/ios_check.py     Static checks of apps/ios on Linux (strings, plists, project, header)
tools/fonts.py         Bundles subsetted OFL Japanese fonts into the Android app
tools/licenses.py      Third-party licences (cargo metadata, Gradle catalog, fonts) → docs/legal/third-party-licenses.*
tools/legal.py         docs/legal/ Markdown → portal pages (site/legal/) + app pages and legal.json
docs/                  protocol, architecture, roadmap, decisions (ADRs), design, platforms, legal (terms, privacy, licences)
assets/brand/          Generated mascot SVGs + preview, app icons (linux/, macos/, iOS asset catalogs: tools/gen_icons.py)
assets/music/          Generated desktop music (WAV) + manifest
```
