---
name: hoppy-windows
description: Use for the Windows experience - the hoppyw tray receiver, the "Send with Hoppy" right-click verb / "Send to → Hoppy" GUI, the hoppy CLI commands, installer script, firewall, startup receiver, diagnostics log, and the future native Windows UI/shell extension.
---

# Windows

PoC UX (no console windows):
- **Receive**: `hoppyw.exe` starts at login as an icon in the notification area (near the
  clock). Each incoming offer asks with the themed accept window (`sendui::host::ask_offer`,
  a `hoppyw dialog` child: on top, not activated, Rifiuta focused / Accetta / "Coincide,
  accetta" armed after 1.2 s + the 4-emoji code with names, compared by eye: no digits, no
  QR code; 110 s timeout = declined; without WebView2 `win::show_dialog`, Rifiuta default); files go to `Downloads\Hoppy`; a
  balloon/toast says "Ricevuti N file da …", clicking it opens the folder. Verification UI:
  docs/platforms/windows.md "Device verification".
- **Send**: Explorer → select files → right click → **Send with Hoppy** (HKCU verb; on Win11
  top-level only with the opt-in classic menu, else *Show more options*), or **Send to →
  Hoppy**, or drop on the desktop shortcut, runs `hoppyw send FILES` (no files = Open
  dialog first; one process per file from the verb, merged by the first one): the themed
  **send window** (WebView2, `sendui`, ADR 0011: searching → device cards / "nobody found"
  tips → progress + inline 4-emoji panel → delivered, auto-close) → the process exits.
  Without WebView2 (or the page not ready in 10 s) the native fallback runs: tray icon
  "Looking for devices…", popup menu at the cursor, progress in the tooltip, final balloon. Sound: silent while
  searching/menu/sending; only the done jingle on delivery (replaces the balloon's system
  sound), unless `music: false` in device.json (tray item "♪ Sound when delivered",
  `hoppy music on|off`; field name kept for compatibility). The tray receiver plays no
  jingle (balloon system sound only). Rules: `docs/design/themes.md` "Music".
  Alternative: click the tray icon → *Send files…* (native Open dialog).

- **Terms + privacy** (docs/legal/README.md, docs/platforms/windows.md "Terms and
  privacy"): accepted once before the tray binds/announces and before `hoppyw send`
  searches; asked again when the bundled `legal.json` version is higher than
  `device.json`'s `legal`. Tray → child `hoppyw legal`; send → the window's first screen.

## Pieces

- `crates/hoppy-cli/src/main.rs` — `hoppy` CLI (console): `send`, `receive`, `peers`,
  `name`, `music [on|off]`, `install`, `uninstall`, `classic-menu [on|off]
  [--restart-explorer]`, `log [--lines N]`, `firewall [--fix|--remove]` (these three run
  before `config::load_or_create`; for `firewall` the elevated copy may be another user). The CLI itself never plays sound. Kept intact for scripts, tests, Linux/macOS, and as a
  fallback (`send --pause` when `hoppyw.exe` is missing).
- `crates/hoppy-cli/src/control.rs` — local control channel of the running receiver (ADR 0012
  §4): `127.0.0.1:0` + `control.json` (port, token, pid; 0600 / user-only folder) next to
  `device.json`; JSON lines; `start_for(discovery, local_with_links, Arc<dyn ControlUi>)` returns
  the guard (keep it alive). `hoppy receive` wires it with `PromptUi`; `hoppyw` with
  `gui::GuiControlUi` (themed "an AI wants to link" warning, No first; `link_opened`/
  `link_closed` balloons). `Client` is used by `hoppy link
  open|list|close|devices`, `hoppy msg send|recv`, `hoppy send --link` (all handled before
  `config::load_or_create`). Link openings asked through it ALWAYS get a local question.
- `crates/hoppy-cli/src/mcp.rs` — `hoppy mcp`: MCP server on stdio (JSON-RPC 2.0, tools
  only) over the control client (`requested_by: "ai"`); stdout is JSON-RPC only.
  `claude_setup.rs` — `hoppy mcp --install` / `register_with_claude_code()` (tray: the
  structured `setup_claude_code()` → `gui::claude_setup_page`, Copy box) runs
  `claude mcp add --scope user hoppy -- <hoppy CLI next to this exe> mcp`. Hidden consent
  bypasses of `hoppy receive` (`--accept-links`, `--accept-messages`, `--accept-control-links`)
  need `HOPPY_TEST=1`. How-to: `docs/platforms/desktop-links-mcp.md`.
- Tray links (spec §8, `gui/links_ui.rs` + `gui/tray.rs`): `tray_mode` builds `Local::with_links`, announces links
  (`start_discovery_links(.., true)`), `table.watch` + `on_end` (balloon unless closed here),
  `LinkCtx` (counts in atomics refreshed by a 2 s poller: the UI thread never takes the link
  table/inbox locks), `GuiReceiver::{link_request, link_opened, message_request,
  message_received}` (shared `asking` guard with offers and `GuiControlUi`), menu items
  `ID_LINK`/`ID_LINKS`/`ID_MESSAGES`/`ID_CLAUDE`, tooltip `tip_text`, `end_links_on_exit`
  (parallel `close`, 1.5 s, then `set_transfer_port(0)` = bye: the `Arc<Discovery>` is not
  dropped). Pages: `host::pick_device` (`Page::Devices`), `host::show_page` (a `DialogPage`
  with `copy`).
- `crates/hoppy-cli/src/bin/hoppyw.rs` — GUI-subsystem binary; calls `hoppy::gui::run`
  (also on Linux: `.claude/skills/hoppy-linux/SKILL.md`, and macOS:
  `.claude/skills/hoppy-macos/SKILL.md`; elsewhere exits 1).
- `crates/hoppy-cli/src/lib.rs` — shared helpers (`start_discovery`, `bind_receiver`,
  `default_receive_dir`, `human`, `parse_direct`, …).
- `crates/hoppy-cli/src/gui/` — `mod.rs` (`run`, shared helpers), `tray.rs` (menu, `Ctx`,
  `tray_mode`), `receiver.rs` (`GuiReceiver`), `send.rs` (send flow), `strings.rs` (IT/EN string table
  + `GetUserDefaultUILanguage`), `dialogs.rs`, `links_ui.rs`, `legal_ui.rs`, `update_ui.rs`,
  `firewall_ui.rs`; safe Rust only, shared with Linux: it calls `platform::ui`
  (= `win` here). The tray menu is built by `TrayMenu::items` and run by `on_pick`;
  `ui::NATIVE_POPUPS` is true on Windows (menu built per click, `Tray::set_menu` is a
  no-op, `TrayEvent::Menu`/`MenuOpening` never occur). Worker threads update `Mutex` state and call
  `Waker::wake` (→ `WM_APP` → `TrayEvent::Wake`); only the UI thread touches the tray.
  **The UI thread does no file/registry/network I/O and never waits on a lock held across
  I/O**: device.json is cached in `Prefs` (refreshed by a worker on each menu open; writes
  via `Ctx::config_job`, serialised by `CONFIG_IO`, which the UI never takes); folders/URLs,
  process spawns, UAC (`run_elevated` takes a `Waker` as owner) and the classic-menu toggle
  run on workers; worker errors become `Notice`s (balloon) + log lines. Handlers run inside
  `diag::UiWatch::handler`; wrap modal calls (menus, dialogs) in `h.modal(...)`.
- `crates/hoppy-cli/src/sendui/` — the send window, shared by all desktops (ADR 0011):
  `mod.rs` pure state machine `Flow` + `View` JSON + `parse_action` (IPC validation),
  unit-tested on Linux; `window.rs` wry/tao (`run` → `Unavailable` before showing anything
  = fallback to `gui::send_native`); `web.rs` embedded page + CSP + custom protocol table;
  `web/` HTML/CSS/JS + WOFF2 fonts (`tools/fonts.py --desktop`); `smoke.rs`
  (`hoppyw --smoke-test-window`, `--dump-views`). Platform glue stays tiny: `ui::activate_app`
  (no-op on Windows: tao's `set_focus` forces the foreground). Theme: `crate::theme` +
  `platform::system_look` (Windows: `AppsUseLightTheme`, `SPI_GETHIGHCONTRAST`) and the
  tray's *Theme* submenu (`MenuItem::Sub`, `build_popup` with `MF_POPUP`).
- **Themed dialogs** (ADR 0011 amendment): `sendui/dialog.rs` (pure: `Page` = the data of
  one dialog, `DialogFlow` state machine + `View`, `Texts` IT/EN, native fallback builders,
  samples for smoke/audit) and `sendui/host.rs` (the API, all blocking, workers only:
  `show_dialog(&DialogView, &live)`, `ask_offer`, `show_about`, `show_error`,
  `pick_trusted`, and for links `ask_link_request`, `choose_link_options` (groups: Files,
  AI messages — `LinkWay` both/send/recv/none, spec §8.6 — and AI mode), `ask_message`,
  `show_message`, `show_links`; child side `child_main` = `hoppyw dialog`). Each call
  spawns `hoppyw dialog` (JSON page on stdin, JSON reply lines on stdout; exit 2 before
  `shown` = native fallback with the remaining timeout). `DialogView::kind` (`DialogKind`:
  Info / Error / Warning / Confirm) picks mascot, sticker, tone and the primary button
  (none for Warning/Confirm). `verify::Remember` (on `DialogView` / `DialogPage` /
  `MessagePage::remembering`) = the "don't ask again until Hoppy closes" checkbox: `accept`
  with the box ticked answers `always` (`BTN_ACCEPT_ALWAYS`, `MSG_ACCEPT_ALWAYS`;
  `Action::Remember`); natively `DialogView::native()` adds it as a last button. Unrequested pages (offer, link request, message, key-changed
  warning) use `window::Options { take_focus: false }` and `ARM_DELAY`. `View::focus` names
  the first focused element (`btn:choose:<id>`, `row:<i>`, `msg:copy`). Kana-only stickers
  (the WOFF2 subsets have all kana; kanji need `tools/fonts.py --desktop`).
- `crates/hoppy-cli/src/legal.rs` — pure: bundled `legal.json` (`include_str!` of
  `sendui/web/legal/`, generated by `tools/legal.py`, never edited), `needed` (First /
  Updated), `Acceptance` (device.json `legal`, `config::set_legal`), the six pages
  (`PAGES`, `write_pages` → `state_dir()/legal/` for the browser), portal URLs. `gui/legal_ui.rs`:
  `legal_mode` (`hoppyw legal`: window → `legal_native` fallback; exit 0 = accepted),
  `legal_gate_tray` (runs it as a child: macOS allows one tao/AppKit setup per process, so
  never two event loops in one process), `legal_dialog` (Quit default, Accept second so
  kdialog has it, Read third), `open_legal_page`, About → *Legal…* (`BTN_LEGAL`). sendui:
  `Screen::Legal`, `Flow::with_legal(need, AfterLegal)`, `Action::{Tick, Accept}`,
  `Effect::Accepted`; `send_window` starts discovery at the first `Effect::Search`. web.rs
  serves `/legal/*.html` with `legal_csp` (style hash) + a back link; window.rs re-sends
  init + view on every `ready` (back from a page) and opens `web::external_link` URLs in
  the browser. CLI: `hoppy legal`, `--help` epilogue, one notice per version
  (`legal_notice` in device.json). Installer licence page: `apps/windows/legal/terms.*.txt`.
- `crates/hoppy-cli/src/diag.rs` — `%LOCALAPPDATA%\Hoppy\hoppy.log` (channel → writer
  thread, rotation at 256 KB, UTC timestamps; no file names/paths: `format_line` runs
  `redact_paths`, core errors are logged via `error_kind`/`error_chain`, never `{e}`; IPs
  and device names allowed), `UiWatch` (handler > 200 ms
  logged, watchdog line > 2 s). Init only in `hoppyw` tray/send (not `firewall`: elevated
  copy may be another user). Tray menu *About…* (`gui::about_dialog`, drawn by `ui::show_dialog`;
  buttons Close / Check for updates / GitHub page / Diagnostics) → *Diagnostics* opens it in
  Notepad.
- `crates/hoppy-cli/src/verify.rs` — what the verification dialogs show (`DialogView`:
  text, `CodeView` = the 4 emoji + their names, buttons — the first is the default and the
  answer on close/timeout, `kind` for the themed look), `DialogLive` (close when the
  transfer ends). Sender code window:
  "Più tardi"/"Later" (default) + "Coincide"/"They match". Built by `gui/dialogs.rs` (`offer_dialog`, `code_dialog`, `key_changed_dialog`,
  `forget_dialog`, `restart_explorer_dialog`, `device_label`, `trusted_devices`, all
  unit-tested), drawn by `sendui::host` (themed) or, as fallback, `ui::show_dialog` /
  `ui::ask_offer` on each platform.
- `crates/hoppy-cli/src/update.rs` — tray update check, pure and Linux-tested: semver
  compare with `CARGO_PKG_VERSION`, `releases/latest` JSON, `SHA256SUMS.txt`, install
  location (`%LOCALAPPDATA%\Programs\Hoppy` = setup, else portable → portal link;
  `platform::can_self_update` / `fetch_update` pick the per-platform path: macOS and Linux
  install themselves, `unix/selfupdate.rs`), and
  `download_fresh` (new `%TEMP%\Hoppy-update-<uuid>` folder via `create_dir`; `*.part`,
  hashed while written, renamed only if the SHA-256 matches; stale folders >1 day removed
  at tray start by `remove_stale_update_dirs`) over an
  `Http` trait (fake in tests). `gui/update_ui.rs` runs it on worker threads (timings: docs/release.md "When the
  desktop trays check for updates", via `update::Cadence` one-minute ticks and
  `update::check_due`; `Updates::claim_check` = one check at a time; menu *Check for
  updates* = `Trigger::Manual`, always answered by a balloon via `CheckAnswer`),
  shows the bold "Update to X…" item / balloon, runs the installer with `/UPDATE=1` and
  exits. Asset names are a contract with `release.yml` (docs/release.md).
- `crates/hoppy-cli/src/firewall.rs` — firewall rules, cross-platform std code + Linux
  tests: netsh argument lists (`add_commands`/`remove_commands`; delete only by program
  path, never by name alone — other users' installs share the names), PowerShell
  `STATUS_SCRIPT` (paths in `$env:HOPPY_EXES`) → `Status::parse` → `verdict` (tray/CLI) and
  `check_code` (`hoppyw firewall --check`, read by the installer). Rule names, ports and
  profiles (Private + Domain, never Public) are documented in docs/platforms/windows.md
  "Firewall". `gui/firewall_ui.rs` checks at tray start, balloon once per version (`firewall_hint` in
  device.json), menu item while needed, fix = UAC `hoppyw firewall --apply`.
- `crates/hoppy-cli/src/platform.rs` — **all Win32 FFI** (`windows-sys` 0.61) in
  `#[cfg(windows)] mod win`: hidden window + `Shell_NotifyIconW` (NOTIFYICON_VERSION_4,
  re-added on `TaskbarCreated`), popup menus (at the click's anchor from `wParam`,
  `TrayEvent::Click(Some((x, y)))`; cursor otherwise), `GetOpenFileNameW` (also unowned
  for `hoppyw send` without files), `ShellExecuteW` (COM-initialised, worker-safe), the
  `hoppyw send` collector (`gather_send_files`: mutex + window `HoppySendCollector`,
  `WM_COPYDATA` from our own exe only (`wParam` = sender window → image path), capped
  by `Collected` at `COLLECT_MAX_FILES`/`COLLECT_MAX_BYTES`, timing in `collect_wait`), HKCU registry helpers (verb
  `Software\Classes\*\shell\Hoppy`, classic menu CLSID override + `Software\Hoppy`
  marker, `restart_explorer`), named
  mutex `Local\HoppyTray` (single instance; a 2nd launch makes the 1st show a balloon),
  `http_get` (WinHTTP, `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`, https only via
  `split_https_url`; bold menu items = `SetMenuDefaultItem`), and
  `install()`, `run_elevated` (`ShellExecuteExW` "runas", hidden, returns an `Elevated`
  process handle to wait on; UAC "No" = `ElevationDeclined`; needs the
  `Win32_System_Registry` feature for `SHELLEXECUTEINFOW`), `no_window` (CREATE_NO_WINDOW
  for netsh/powershell children of the GUI exe), and `play_done_jingle`/`stop_sound` (`PlaySoundW` + `SND_MEMORY|SND_ASYNC`;
  only `assets/music/desktop_done.wav` is embedded, with `include_bytes!`, only in Windows
  builds), and `show_dialog` (verification/warning window: STATIC/BUTTON children, emoji in
  "Segoe UI Emoji" with the names under them, own message loop with `IsDialogMessageW`,
  `DM_GETDEFID` = first button, thread-local `DLG_COMMAND`; worker threads only,
  never the tray thread). On Linux `crate::linux::ui` and on macOS `crate::macos::ui` have the same API, so
  `gui/` compiles, lints and runs there; a new `win` function used by `gui/` needs its
  Linux and macOS twins (and vice versa).
  `install()` writes two `.lnk` via PowerShell `WScript.Shell` (values in env vars, never
  string-interpolated): `%APPDATA%\Microsoft\Windows\SendTo\Hoppy.lnk` → `hoppyw.exe send`
  and `...\Startup\Hoppy receiver.lnk` → `hoppyw.exe`.
- `crates/hoppy-cli/build.rs` — embeds `assets/brand/hoppy.ico` as icon resource **id 1** in
  both exes (the tray loads it with `LoadImageW`).
- `apps/windows/hoppy.iss` — Inno Setup: `LicenseFile` per language in `[Languages]`
  (`legal\terms.{it,en}.txt`, tools/legal.py; silent updates skip the page); tasks `firewall`, `classicmenu` (Win11:
  `hoppy classic-menu on`, then asks before `--restart-explorer`), `desktopicon`
  (`{userdesktop}\Hoppy` → `hoppyw.exe send`), all checked and skipped on `IsUpdate`;
  installs both exes, stops copies running from
  `{app}` (PowerShell, path-filtered) in `PrepareToInstall` (upgrade from the 0.1.0 console
  receiver) and on uninstall (`usUninstall`), Start menu "Hoppy" → `hoppyw.exe`. Wizard
  music: WAVs as `dontcopy` files → `ExtractTemporaryFile` in `InitializeWizard`, winmm
  `PlaySoundW` imported twice (String name / Longint 0 = stop), skipped if `WizardSilent`,
  stopped in `DeinitializeSetup`. Firewall task (checked, hidden when `IsUpdate`): in
  `CurStepChanged(ssPostInstall)` `hoppyw firewall --check`, then `ShellExec('runas', …
  'firewall --apply')` (declined UAC = silent False, so not `[Run]`); uninstall removes
  them the same way only when rules exist. `[Run]` relaunches `hoppyw.exe` when `IsUpdate`
  (`/UPDATE=1`, passed by the tray updater with `/VERYSILENT`); if the update fails or
  stops before `ssPostInstall`, `DeinitializeSetup` relaunches `{app}\hoppyw.exe` instead. Keep every section (`grep -n '^\[' hoppy.iss`) after edits.
- `apps/windows/install.ps1` — portable zip install into `%LOCALAPPDATA%\Programs\Hoppy`.
- Docs: `docs/platforms/windows.md`.

## Gotchas

- **Sent vs posted messages**: Explorer delivers tray callbacks (and `TaskbarCreated`) with
  `SendNotifyMessage`. `GetMessageW` runs `wndproc` for sent messages internally and does
  not return, so anything `wndproc` only queues waits for the next *posted* message (the
  0.2.1 "menu appears minutes later at a random spot" bug). `wndproc` posts `WM_KICK` to
  itself after queuing; keep that for any new queued event. Same reason the send collector
  pumps with `MsgWaitForMultipleObjects` + `PeekMessageW` (WM_COPYDATA is sent).
- Values for PowerShell go through env vars; registry values are written with the API
  (`RegSetValueExW`), never via `reg.exe` command lines.
- Windows 11 shows classic verbs and "Send to" under "Show more options" (or
  Shift+right-click) unless the per-user classic menu is on. A top-level entry in the new
  menu needs an `IExplorerCommand` handler in a signed MSIX package; appearing
  in the Win11 **Share** sheet ("Condividi") also needs a packaged (MSIX) app declaring a
  share target. Both are on the roadmap.
- Tray menus: `SetForegroundWindow(hwnd)` before `TrackPopupMenu`, `PostMessage(WM_NULL)`
  after, or the menu does not close. The send menu relies on the foreground right Explorer
  hands to the process it launches.
- Network text (device names, platforms, file names, remote errors) goes through
  `display_name`/`display_platform`/`display_file_name`/`display_text` (lib.rs) before
  any dialog, menu, tooltip or balloon: no control/bidi chars, capped length.
- `&` in menu text is an accelerator: escape device names (`&&`), done in `popup_menu`; the
  dialog's STATIC controls use `SS_NOPREFIX` instead.
- Dialogs never run on the tray thread (`GetMessageW(null)` in their loop would dispatch the
  tray window's messages too): call `ui::show_dialog` from a worker; the accept question
  runs on the transfer thread.
- Firewall: rules are per exe path. Without our rules the first `hoppyw` receive triggers
  the Windows prompt; dismissing it creates *block* rules that beat any allow rule, hence
  `apply` deletes all inbound rules for our paths first. Values never go into a UAC command
  line or script: the elevated process derives paths from its own `current_exe`.
  Environment variables do not survive UAC elevation.
- **Callback (spec §6)**: receivers (`hoppy receive`, tray) call `accept_callbacks` with
  the same dir/handler as `serve` (`lib::receive_forever` for the CLI), so the
  one-dialog guard covers both paths. Senders use `send_to_peer` (keep the `Discovery`
  alive during the send); `Progress::Fallback` drives the "trying another way" tip/line,
  `Error::Unreachable` the "Can't reach" balloon. Senders stay on an ephemeral UDP port: two
  processes sharing 47470 with SO_REUSEADDR all get multicast but unicast reaches only
  one, which would starve the tray. hoppy-core opens a listen-only 47470 socket just while
  a callback is pending. Bare-IP targets have no device id: direct only.
- `PlaySoundW` is one sound per process: a new call replaces the current one, a null name
  stops it. `SND_MEMORY` + `SND_ASYNC` needs the buffer alive during playback ('static).
- `device.json` fields added later need `#[serde(default)]`; `config::set_music` re-reads
  the file before saving so the long-running tray never overwrites a newer name.
- `std::process::exit` skips destructors: let `Tray` drop (removes the icon) before exiting.
- Open files cannot be renamed/deleted: close handles first (see `PartFile`).
- Paths with emoji/non-ASCII: always `PathBuf`/`OsStr` (`encode_wide`/`from_wide`), never
  `String` round-trips.
- windows-sys 0.61: handles are `*mut c_void`, `BOOL` is `i32`, `PCWSTR` is `*const u16`;
  items are gated by Cargo features (check `#[cfg(feature = …)]` in the registry source).

## Verify

Send window: Linux runs it for real (`xvfb-run target/debug/hoppyw --smoke-test-window`,
`python3 tools/sendui_audit.py`); on Windows check it by hand (docs/platforms/windows.md
"Send window"). Linux can't build the Windows target here. Run `python3 tools/dev.py check`, then rely on
the `windows-latest` CI job (clippy + `cargo test` + artifacts `hoppy.exe`, `hoppyw.exe`);
its failures appear as annotations (`tools/ci-annotate.sh`), not only in the log.
Windows-only code can be type-checked on Linux with a harness that flips `cfg(windows)` and
runs clippy against `windows-sys` (extern declarations compile anywhere); it does not link
or run anything. Manual test on a real PC: first start with a fresh `%LOCALAPPDATA%\Hoppy` (legal screen
before the icon, Quit = no icon and no firewall prompt, page → Back keeps ticks, https link →
browser; no-WebView2 dialog), installer licence page in IT/EN (accents shown right = BOM
read), tray left/right click opens the menu at once at
the icon (check `hoppy log`: `delivery=notify`, no "waited" lines), right-click → Send with
Hoppy on 1 and 20 files (one menu), classic-menu task/toggle + Explorer restart, desktop
shortcut drop/double-click, accept dialog (themed: appears Topmost while typing in
Notepad without stealing the keys, Enter typed in Notepad stays there, Accept greyed for
~1 s, Tab/Enter in the window = Decline, Narrator reads title/files/emoji names; with
`HOPPY_NATIVE_DIALOGS=1` the native one), themed About / Trusted devices / key-changed /
"Restart File Explorer" / too-many-files windows in each theme and at 100/150/200 %,
balloon click, Send to menu,
send sound (silent until delivery, then the jingle once; "♪ Sound when delivered" toggle), installer music + checkbox, update flow
(balloon → download % → silent install → tray back; portable → portal; *About…* dialog (4 buttons fit at 100/150/200 %, Enter = Close,
GitHub page opens the browser, Diagnostics opens Notepad); *About… → Check for updates*
balloon up to date / available / offline error; `hoppy log` shows `(MenuOpened)` checks at
most every 10 min and one `(Resumed)` check ~1 min after waking from sleep), firewall task
(UAC yes/no, rules in `wf.msc`), tray firewall/Public balloons + menu item, `hoppy firewall`,
callback receive with the Hoppy rules removed (phone → PC; `hoppyw send` while the tray
runs on the same PC still receives), "trying another way" tip and "Can't reach" balloon;
verification dialogs (receiver: emoji + names legible at 100/150/200 % scaling, no digits
or QR code, Tab/Enter/Esc, Enter declines, Narrator reads the names, high-contrast theme;
sender code window "Later"/"They match", closes when the send ends (fallback only; the send
window shows it inline);
key-change warning + "Forget device"; "Trusted devices…"); links (docs/platforms/windows.md
"Links and messages": request from a phone/PC, *Link to a device…* with code, unlink,
messages + Copy, tooltip count, AI confirmation via `hoppy link open`, *Connect to Claude
Code…* with/without `claude`, Quit ends links on the other side).
