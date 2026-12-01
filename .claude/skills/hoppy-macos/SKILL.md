---
name: hoppy-macos
description: Use for the Mac desktop experience - hoppyw on macOS (menu-bar icon, NSAlert accept question, device picker panel, notifications, Finder service, drops on the app icon, Open at login), the Hoppy.app bundle and .dmg, ad-hoc signing and the Developer ID/notarization upgrade path, Gatekeeper first-launch steps.
---

# macOS desktop

UX, files, first launch, test plan: `docs/platforms/macos-ios.md`. Decision:
`docs/decisions/0008-macos-desktop.md`. Shared logic: `crates/hoppy-cli/src/gui/`.

## Where things are

| What | File |
| --- | --- |
| `platform::ui` on macOS (AppKit via objc2; same API as `platform::win`) | `crates/hoppy-cli/src/macos/ui.rs` |
| Open at login (SMAppService 13+, LaunchAgent fallback), `hoppy install/uninstall`, first run | `crates/hoppy-cli/src/macos/login.rs` |
| Pure helpers + Info.plist consistency test (run on Linux) | `crates/hoppy-cli/src/macos/mod.rs` |
| curl update transport (shared with Linux) | `crates/hoppy-cli/src/unix/http.rs` |
| Update check cadence (shared, all desktops) | `crates/hoppy-cli/src/update.rs` (`Cadence`, `check_due`; timings in `docs/release.md` "When the desktop trays check for updates") + `gui/update_ui.rs` (`request_update_check`; *About…* dialog `about_dialog` with *Check for updates*) |
| Links, messages, control channel, MCP, *Connect to Claude Code…* (shared, all desktops; ADR 0012) | read `docs/platforms/desktop-links-mcp.md` first; tray side `crates/hoppy-cli/src/gui/links_ui.rs` (`LinkCtx`, `GuiControlUi`) + `gui/receiver.rs` (`GuiReceiver` link hooks) |
| Self-update (download .dmg, hdiutil/ditto/codesign/PlistBuddy, swap, relaunch) | `crates/hoppy-cli/src/unix/selfupdate.rs` |
| Verification dialogs: themed `hoppyw dialog` child processes first (`sendui::host`, WKWebView, ADR 0011 amendment; one tao/AppKit setup per process, so never in the tray process); fallback `show_dialog`: NSAlert + accessory view with the 4 emoji and their names only; the smoke test checks its 8 labels | `crates/hoppy-cli/src/sendui/host.rs`, `crates/hoppy-cli/src/macos/ui.rs`, model in `crates/hoppy-cli/src/verify.rs` |
| Bundle metadata, Finder service, privacy texts | `apps/macos/Info.plist`, `apps/macos/it.lproj/`, `apps/macos/en.lproj/` |
| Build universal app + dmg / bundle given binaries | `apps/macos/build-app.sh` (`release` / `bundle`) |
| Icons (generated: `python3 tools/gen_icons.py --macos`) | `assets/brand/macos/` |
| CI (clippy arm64 + x86_64, tests, `hoppyw --smoke-test`, dmg) | `.github/workflows/ci.yml` job `macos` |
| Release (ad-hoc; Developer ID + notarization when `APPLE_*` secrets exist) | `.github/workflows/release.yml` job `macos` |

## Rules

- `hoppyw send` uses the themed send window (`crates/hoppy-cli/src/sendui/`, tao + WKWebView,
  ADR 0011): tao must create the `NSApplication` of that process (call nothing from
  `macos::ui` that runs `app()` before it), Accessory policy, then `ui::activate_app` (no
  event pumping inside tao's loop). Its macOS-only lines are checked only by the macos CI
  job (`--smoke-test-window` runs there as its own process). The fallback device list is a
  modal panel (`pick_from_panel`, layout from the pure `macos::picker_layout`), never an
  `NSMenu` popup: the sender is a background process and
  macOS 12 closes such menus at once. Call `bring_to_front` before any window that process
  shows; keep the `activation:` / `picker:` log lines (real-Mac reports depend on them).
  The status-item menu (`above = true`) stays an `NSMenu`.
- AppKit only in `macos/ui.rs` and `macos/login.rs` (`#[cfg(target_os = "macos")]`); logic
  that can be pure goes in `macos/mod.rs` with a test. `gui/` gets no `cfg`; a new `ui`
  function needs twins in `platform::win` and `crate::linux::ui`.
- AppKit objects only on the main thread (`MainThreadMarker`). Workers: `post`/`Waker` to
  reach the event loop, `dispatch2::run_on_main` for a dialog. Every call that runs its own
  event loop (menus, `runModal`) is followed by `after_modal()` (re-arms the wake-up event).
- Never auto-accept: Decline is the alert's first (default) button; timeout = decline.
- Dialogs nest (a warning over an accept question): per-dialog state is keyed by sequence
  number (`OPEN_ASKS`, `ASK_WINDOWS`); `abort_ask` only aborts its own alert when
  it is the modal window on top. While a modal alert runs, `gui/tray.rs`'s loop is blocked: work
  that must happen meanwhile (closing the sender's code window) is done by workers.
- Self-update replaces only `/Applications/Hoppy.app` or `~/Applications/Hoppy.app` in a
  writable folder; the .dmg must keep `Hoppy.app` at its root with `CFBundleIdentifier` and
  `CFBundleShortVersionString` set by `build-app.sh` (checked before the swap).
- Values for `osascript` are script arguments after the `"hoppy"` sentinel, never script
  text (`notification_args`); no other shell/AppleScript strings are built from data.
- Only the receiver registers as services provider (a sender process would take the port).
- macOS 12 is the floor: anything newer (SMAppService 13+, `activate` 14+) behind a runtime
  check or the deprecated 12-compatible call with `#[allow(deprecated)]`; `build-app.sh`
  fails if any architecture's `minos` > 12.0.
- objc2 features are listed one by one in `crates/hoppy-cli/Cargo.toml`; add the header
  feature when a type/method is "not found" in CI.
- Asset name is a contract (`docs/release.md`): `Hoppy-macos-universal.dmg`. Bundle id
  `app.hoppy.desktop` (Info.plist ↔ `macos::BUNDLE_ID`, tested).
- Generated icons: never hand-edit `assets/brand/macos/*`.

## Verify

`python3 tools/dev.py check` on Linux (pure macOS tests included). Linux can type-check the
AppKit code (`cargo clippy -p hoppy --all-targets --target x86_64-apple-darwin` with a stand-in
C compiler; see the Verify section of `.claude/skills/hoppy-windows/SKILL.md`) but not link or
run it: push and read the `macOS · tests + universal Hoppy.app` job's annotations (CI
logs are not readable; failures are re-emitted by `tools/ci-annotate.sh`). The smoke test
runs in a debug build so objc2 verifies message signatures. A person on a real Mac runs the
manual test plan in `docs/platforms/macos-ios.md` (Intel 2015 on macOS 12 + Apple silicon).
