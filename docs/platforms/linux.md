# Linux desktop (Ubuntu first)

The same experience as on Windows (ADR 0007): a panel icon that receives, "Send with Hoppy"
on right-click, a device list, notifications, the delivery jingle and an update check.
Target: **Ubuntu 22.04+ (amd64 and arm64)** and every official flavour, plus Linux Mint,
elementary OS and Pop!_OS: GNOME (with or without the AppIndicator extension), KDE Plasma 5
and 6, XFCE, MATE, LXQt, Budgie, Cinnamon, Unity, Pantheon, COSMIC. See the
[support matrix](#support-matrix). macOS has its own backend with the same UX
(`docs/platforms/macos-ios.md`, ADR 0008).

## Install

- **Package**: `Hoppy-linux-amd64.deb` (PCs) or `Hoppy-linux-arm64.deb` (ARM laptops,
  Raspberry Pi) from the release page (portal: Ubuntu button). Open it with App Center /
  Software Install / Discover, or `sudo apt install ./Hoppy-linux-amd64.deb`.
  Installs `/usr/bin/hoppy`, `/usr/bin/hoppyw`, the app launcher
  (`/usr/share/applications/hoppy.desktop`, from `apps/linux/hoppy.desktop`), the AppStream
  metainfo, the icon (hicolor 48/128/256/512 PNG + scalable SVG, from `assets/brand/linux/`),
  the Nautilus extension (`/usr/share/nautilus-python/extensions/hoppy.py`, from
  `apps/linux/hoppy-nautilus.py`) and the elementary Files contract
  (`/usr/share/contractor/hoppy.contract`, from `apps/linux/hoppy.contract`). Recommends
  `zenity | kdialog | qarma | yad`, `python3-nautilus`, `curl | wget`, `xdg-utils`,
  `pkexec | policykit-1` (apt installs Recommends by default; most are preinstalled).
- **First run**: start *Hoppy* from the applications once. The tray then writes the per-user
  pieces below (once per version) and comes back at every login.
- **From source**: `cargo build --release -p hoppy`, then `target/release/hoppy install`
  (needs `hoppyw` next to `hoppy`; also adds a per-user launcher, since there is no system one).
- **Remove**: run `hoppy uninstall` **before** `sudo apt remove hoppy` (as each user who
  used Hoppy): it removes the per-user files and stops the tray from adding them back. The
  package has no `prerm` cleanup (it must not edit users' homes), so removing it first
  leaves those files behind: `TryExec`/`Dependencies` hide the launcher, autostart, Dolphin,
  Nemo, Thunar and file-manager-action entries, but the Nautilus/Caja scripts stay until
  deleted by hand.

## Using it

| | |
| --- | --- |
| **First start** | before the panel icon (and before the first `hoppyw send`): the Terms of use + Privacy policy screen (WebKitGTK; three checkboxes, *Accept and continue* / *Quit*; links open the bundled pages with a "Back" link; asked again when `docs/legal/version.json` increases). Without WebKitGTK: a zenity dialog *Quit* / *I accept the terms, clauses and privacy policy* / *Read the full texts* (kdialog: the first two). Same rules as Windows: [Terms and privacy](windows.md#terms-and-privacy). The .deb also installs the texts in `/usr/share/doc/hoppy/legal/`. |
| **Receive** | `hoppyw` runs at login as a panel icon (top bar, right). An offer shows a notification with **Accept / Decline** (critical urgency: stays until answered) and, for a device not verified yet, the 4-emoji code with names in its text plus a **Verify…** button; clicking **Verify…** or the body opens the verification dialog (see [Device verification](#device-verification)). No answer in 110 s, dismissed, or no way to ask = declined; never auto-accepted. Files go to `~/Downloads/Hoppy` (`Scaricati/Hoppy`); a notification "Received N file(s) from X", click = open the folder. |
| **Send (right-click)** | select files → right-click → **Send with Hoppy** ("Invia con Hoppy" in Italian); where it sits in each file manager: [support matrix](#support-matrix). Several files at once; folders and remote locations get no entry (only local files can be sent). |
| **Send (launcher)** | *Open with → Hoppy*, drop files on the Hoppy icon in the dock, the launcher's *Send files…* action, or tray menu / home window → *Send files…* (file picker). |
| **Send text** | tray menu / home window → *Send text…*: the send window's text page (file name, default `nota-`/`note-YYYY-MM-DD-HHMM.txt`; multi-line text with a counter; Ctrl+Enter = *Next*), then the usual device cards; the text goes as one file (≤ 1 MiB UTF-8, name through the §4 sanitizer, `.txt` added) from a private `/tmp/hoppy-text-<random>` folder (0700) deleted afterwards ([windows.md "Send text"](windows.md#send-text)). Without the webview: zenity/kdialog (an editable text box, then the name). |
| **Home window** | opening *Hoppy* from the applications (app grid, dock, menu) shows a themed window like the phone app's home: mascot, "Hoppy · receiving as NAME", *Ready to receive*, buttons *Send files…*, *Send text…*, *Link to a device…*, *Active links (N)…* / *Messages (N)…* (while there are some), *Open received folder*, *About…*, *Quit Hoppy*, and a *Theme* choice that re-themes it at once. It is an ordinary window (not on top); closing it leaves Hoppy running. Without a panel icon host it also says how to get the icon. At login (autostart) no window opens. A second launch replaces an open home window (so it comes to the front). |
| **Then** | the **send window** (ADR 0011; WebKitGTK): mascot, device cards (✓ verified, 🔒 encrypted, ⚠ not encrypted), *Search again* / *Cancel*; nobody found → tips (open Hoppy on the other device, same Wi-Fi, Windows firewall) + *Search again*; for a device not verified yet the 4 emoji inline (**Later** / **They match**) while it decides; progress bar; "Delivered to X ✓" + jingle (unless muted), closes after ~3 s. Without a display or WebKitGTK failing: the previous zenity list + notifications. |
| **Tray menu** | header "Hoppy · receiving as NAME", *Send files…*, *Send text…*, *Link to a device…*, *Active links (N)…* / *Messages (N)…* (while there are some; [Links and messages](windows.md#links-and-messages)), *Open received folder*, *♪ Sound when delivered* (check), *Theme* ▸ (Purikura, Showa, Manga, Yume, Night: the send window's look), *Connect an AI…*, *Trusted devices…*, *About…* (dialog: "Hoppy", "Version X.Y.Z" (+ " · development" in dev builds), "by Marco Ricupero", https://github.com/Marketto/hoppy; buttons *Close* (default), *Check for updates* (not in dev builds), *GitHub page*, *Legal…* = the terms in the browser (linking to privacy and licences), *Diagnostics* = the log in the text editor), *Quit*; a bold *Update to X…* (installed from the .deb) or *Download Hoppy X…* (other copies) entry on top when an update exists. Left click opens it too. |

Strings: Italian when the message locale is Italian (`LANGUAGE`/`LC_ALL`/`LC_MESSAGES`/`LANG`),
else English (`crates/hoppy-cli/src/gui/strings.rs` string table, shared with Windows).

## How it works

`hoppyw` is one cross-platform GUI binary: `crates/hoppy-cli/src/gui/` holds the logic for
both systems and calls `platform::ui`, which is `platform::win` on Windows and
`crates/hoppy-cli/src/linux/ui.rs` here (same API; `ui::NATIVE_POPUPS = false` switches the
two places where the UIs differ). Pure Rust except the send window, which links WebKitGTK
4.1 and GTK 3 (`hoppyw` only; the `hoppy` CLI needs only libc).

| Piece | File | Notes |
| --- | --- | --- |
| Panel icon + menu | `crates/hoppy-cli/src/linux/sni.rs` | StatusNotifierItem via `ksni` (zbus). Menu kept current with `Tray::set_menu`; picks → `TrayEvent::Menu(id)`; "about to show" → `TrayEvent::MenuOpening` (re-read device.json). Registers later if the host appears after us (GNOME loads extensions after autostart). No host → logged, receiving continues. |
| Notifications | `crates/hoppy-cli/src/linux/notify.rs` | `org.freedesktop.Notifications` over zbus: actions, `urgency`, `transient`, `suppress-sound`, `replaces_id` updates. Body text is markup-escaped when the server renders markup. One dispatcher thread routes `ActionInvoked`/`NotificationClosed`. |
| Dialogs | `crates/hoppy-cli/src/linux/dialog.rs` | `zenity` (default) or `kdialog` (KDE). argv only, values in `--opt=value` form, list entries never start with `-`, `--no-markup` for zenity text, `<`/`>` swapped for look-alikes for kdialog (rich-text guess). The verification dialog is the one zenity text with Pango markup (every value escaped by `markup_escape`). |
| Single instance | `crates/hoppy-cli/src/linux/ui.rs` | session-bus name `app.hoppy.Tray`; a second `hoppyw` calls its `Reopen` method → the home window (`gui/tray.rs` `Ctx::show_home`, `sendui::dialog::HomePage`, a `hoppyw dialog` child; without WebKitGTK the "already running" notification). |
| Panel icon host check | `crates/hoppy-cli/src/linux/sni.rs` (`host_present`), `crates/hoppy-cli/src/linux/mod.rs` (`panel_missing`) | `org.kde.StatusNotifierWatcher` `IsStatusNotifierHostRegistered`. None 20 s after login (3 s when opened from the apps) → one notification ever (`device.json` `panel_hint`) explaining how to get the icon; click = the home window. |
| Jingle | `crates/hoppy-cli/src/linux/sound.rs` | `assets/music/desktop_done.wav` embedded, written to `$XDG_RUNTIME_DIR/hoppy-done-<pid>.wav`, played by `pw-play` → `paplay` → `aplay`. |
| Updates | `crates/hoppy-cli/src/unix/http.rs` (shared with macOS), `crates/hoppy-cli/src/update.rs`, `crates/hoppy-cli/src/unix/selfupdate.rs` | `curl` (redirects to https only) / `wget` (no redirects); 30 s after start, every 3 h, after a wake-up from sleep and when the menu opens (wake-up/menu: at most every 10 min); *About… → Check for updates* answers with a notification. A release counts only once `Hoppy-linux-amd64.deb` and `SHA256SUMS.txt` are attached. See [Updates](#updates). |
| Right-click, launcher, autostart | `crates/hoppy-cli/src/linux/integration.rs` | see below |
| Send window | `crates/hoppy-cli/src/sendui/` | wry + tao on WebKitGTK 4.1 / GTK 3 (`libwebkit2gtk-4.1-0`, a .deb dependency); the page is embedded; theme from device.json `theme`, else the desktop's look (below). Windows have WM_CLASS / Wayland app_id `hoppyw` (GTK takes the program name) = the launcher's `StartupWMClass`, so docks and the Plasma task manager group them under Hoppy's icon. See ADR 0011. |
| Dark / high contrast | `crates/hoppy-cli/src/linux/look.rs` | XDG Settings portal (`org.freedesktop.appearance` `color-scheme`, `contrast`; 1.5 s timeout) → on KDE `~/.config/kdeglobals` (scheme name, else window background), on XFCE `xfconf-query -c xsettings -p /Net/ThemeName` → GNOME `gsettings` (`color-scheme`, `-dark` GTK theme, a11y high contrast). Dark → Night, high contrast → Manga, when no theme was chosen. |
| Log | `crates/hoppy-cli/src/diag.rs` | `~/.local/share/hoppy/hoppy.log` (`hoppy log`). Same privacy rules as Windows. |

## Device verification

Protocol v1 (docs/protocol.md §7, ADR 0010); the dialogs are described by
`verify::DialogView` (shared with Windows and macOS) and drawn as themed WebKitGTK windows
(`hoppyw dialog` children, `sendui::host`, ADR 0011 amendment: theme, mascot, Decline focused,
accepting buttons armed after 1.2 s, the accept question opened on top without taking the
keyboard), like *About…*, *Trusted devices…* and errors. When WebKitGTK cannot start
(or `HOPPY_NATIVE_DIALOGS=1`), the native path below runs: the accept question as a
notification with buttons, the rest with zenity (`ui::show_dialog`, `dialog::dialog_args`):

- **Code**: the 4 emoji large (Noto Color Emoji renders them in colour), their names under
  them. That is the only form of the code: people compare the 4 emoji by eye with the other
  screen (no digits, no QR code).
- **Receiver**: buttons **Decline** (zenity's Cancel with `--default-cancel`: Enter declines),
  **Accept**, **They match, accept** (accept + mark verified).
- **Sender**: code window with **Later** (default) and **They match**; closed by itself when
  the transfer ends.
- **Key changed**: warning dialog with **Close** (default) and **Forget device**, on the
  sender (send refused) and on the receiver (declined without asking).
- **Trusted devices…** (tray menu): list dialog of remembered devices (✓ = verified, start
  of the key fingerprint); picking one asks "Forget X?".
- Notifications for: a device marked verified, a device forgotten, sessions
  abandoned mid-handshake (at most one a minute), a damaged `trust.json` set aside, trust
  changes that could not be saved; a new device reusing a known name is flagged in the
  accept text.
- **kdialog only** (no zenity): the accept question shows the code as text (emoji and
  names) with Accept/Decline; no *They match* (use `hoppy trust verify`).
  No dialog program at all: the notification carries the code as text.

## Updates

Only a copy installed from the .deb (`/usr/bin/hoppyw`, `hoppy` package registered with
dpkg) updates itself; others (built from source) get *Download Hoppy X…*, which opens the
portal.

The tray checks on the shared cadence of [docs/release.md](../release.md#when-the-desktop-trays-check-for-updates). Opening the menu re-publishes it when a release turns up
(`Tray::set_menu`). *About… → Check for updates* checks at once and answers with a notification
("up to date", "X is available — click …", or the error).

1. *Update to X…* (menu or notification) downloads `Hoppy-linux-amd64.deb` of **that**
   release (`releases/download/vX.Y.Z/`, not `latest`) into a fresh private folder
   (`$TMPDIR/Hoppy-update-<random>`, 0700), hashing it while it is written; it is kept only
   if its SHA-256 matches the line in the same release's `SHA256SUMS.txt`.
2. "Installing Hoppy X…" notification, then `/usr/bin/pkexec /usr/lib/hoppy/install-update
   <sha256> <file>`: the desktop's polkit agent asks for the password ("Aggiorna Hoppy",
   action `app.hoppy.update`, `/usr/share/polkit-1/actions/app.hoppy.update.policy`). The
   root-owned helper (`apps/linux/install-update`, shipped in the .deb, 0755 root) never
   installs the user's file: it refuses symlinks and non-regular files, copies it into a
   fresh root-only folder (`mktemp -d /var/tmp/…`), checks the copy's SHA-256 against the
   argument and that `dpkg-deb -f` says `Package: hoppy`, then `apt-get install -y` that
   copy (`dpkg -i` without apt-get) and removes it. So a process of the user that swaps
   the downloaded file cannot get anything else installed as root. Every program is called
   by absolute path, never from `PATH` (a fake `pkexec` there could phish the password).
   Dismissed (exit 126) = "Update cancelled", nothing changed.
3. Installed: the tray starts a tiny helper (`/bin/sh`, values as positional parameters)
   that waits for the tray to exit, then starts `/usr/bin/hoppyw` again; the tray exits.
4. No `pkexec` or helper, or no polkit agent (exit 127): the .deb is opened with the
   system's software installer (`/usr/bin/xdg-open`), which shows the package and asks for
   the password itself (lower risk: the user sees what is installed; the file could still be
   swapped before it opens), and a notification says to finish there. Any other
   failure: "Update failed" (click = the portal).

### Per-user files (`hoppy install`, tray first run of each version)

| File | For |
| --- | --- |
| `~/.local/share/nautilus/scripts/Invia con Hoppy` (or `Send with Hoppy`) | Nautilus: *Scripts* submenu, **only when the .deb's extension is not active** (`/usr/share/nautilus-python/extensions/hoppy.py` present and `libnautilus-python.so` installed: then the top-level entry replaces it, and the tray removes an older script at start) |
| `~/.config/caja/scripts/Invia con Hoppy` (or `Send with Hoppy`) | Caja (MATE): *Scripts* submenu |
| `~/.local/share/nemo/actions/hoppy.nemo_action` | Nemo (Mint, Cinnamon), top level |
| `~/.local/share/kio/servicemenus/hoppy.desktop` (executable) | Dolphin (KDE Frameworks 5.85+ and KF6), `X-KDE-Priority=TopLevel`, `MimeType=all/allfiles;` (KF6 ignores the KF5 `X-KDE-ServiceTypes` line) |
| `~/.local/share/Thunar/sendto/hoppy.desktop` | Thunar (XFCE): *Send To → Hoppy* (`MimeType=application/octet-stream;` = every file, no folders). Thunar's custom actions (`uca.xml`) are left alone: one file shared with the user's own actions |
| `~/.local/share/file-manager/actions/hoppy.desktop` | FreeDesktop file-manager actions: PCManFM-Qt (LXQt), PCManFM (LXDE); `NotShowIn=MATE;` (Caja uses the script, so caja-actions shows no duplicate) |
| `~/.local/share/applications/hoppy.desktop` | launcher, only when the .deb's is missing (source installs) |
| `~/.config/autostart/hoppy.desktop` | tray at login, on every desktop (no `OnlyShowIn`; `X-GNOME-Autostart-Delay=5`, `X-KDE-autostart-after=panel`, `X-LXQt-Need-Tray=true`); created only by `hoppy install` and the very first tray run; upgrades refresh it only if it still exists and leave it alone when disabled (`Hidden=true` (KDE, XFCE, LXQt), `X-GNOME-Autostart-enabled=false` (GNOME, Cinnamon, Budgie), `X-MATE-Autostart-enabled=false`) |

Every entry runs `hoppyw send -- FILES` with an argv (no shell; scripts get the names as
`"$@"`): `hoppyw` reads every argument after `send --` as a file, so names with spaces,
quotes or a leading dash are just files. System-wide (the .deb): the Nautilus extension
(Python, Nautilus 3.x and 43+ API; runs `/usr/bin/hoppyw send -- PATHS` through
`subprocess` with a list, only for local regular files; label in Italian when the locale is)
and the elementary contract (`MimeType=!inode;`).

Each carries the line `# Written by Hoppy (hoppy install); removed by hoppy uninstall.`;
install never overwrites a file without it, uninstall removes only files with it.
`device.json` field `desktop_integration` = the version that wrote them, or `"off"` after
`hoppy uninstall` (the tray then leaves them alone; `hoppy install` turns it back on).
Per-user autostart instead of `/etc/xdg/autostart`: it can be removed per user (GNOME
*Startup Applications*, `hoppy uninstall`) and only starts for users who opened Hoppy.
Dev builds (`cargo run`, debug) never write these by themselves.

## Firewall

Ubuntu's `ufw` is **off** by default, so nothing is needed. If it is on:
`sudo ufw allow 47471/tcp && sudo ufw allow 47470/udp`. Even without that rule, a phone or PC
can still send here: when its direct connection fails it asks Hoppy to connect back
(callback, ADR 0006), which only needs outbound traffic. `hoppy firewall` is Windows-only.

## Support matrix

| Flavour / desktop | Panel icon | Right-click "Send with Hoppy" | Notifications with buttons | Look detection | Known limits |
| --- | --- | --- | --- | --- | --- |
| Ubuntu (GNOME + AppIndicator extension, preinstalled) | top bar, right | Files: top level (extension, `python3-nautilus`), else *Scripts* | yes (critical stays) | portal, gsettings | Wayland may only flash new windows in the dock |
| Vanilla GNOME (Fedora, Debian, no extension) | none: home window from the app grid + one-time hint to install "AppIndicator and KStatusNotifierItem Support" | as Ubuntu | yes | portal, gsettings | no icon until the extension is installed |
| Kubuntu (KDE Plasma 5.24+ / 6) | system tray (SVG from the icon theme, crisp at any scale); left click = menu | Dolphin: top level (KF5 5.85+ and KF6) | yes, inline actions, critical stays | portal, kdeglobals | kdialog fallback has no *They match* button |
| Xubuntu (XFCE) | panel *Status Tray Plugin* (SNI, default since 4.16) | Thunar: *Send To → Hoppy* | xfce4-notifyd: yes | portal (if `xdg-desktop-portal-gtk`), xfconf theme name | an old panel with only the legacy systray shows no icon (home window instead) |
| Ubuntu MATE | *Indicator Applet* / notification area | Caja: *Scripts → Send with Hoppy* | mate-notification-daemon: yes | gsettings (GTK theme) | Scripts submenu, not top level |
| Lubuntu (LXQt) | LXQt panel status notifier | PCManFM-Qt: top level (file-manager actions) | lxqt-notificationd: yes | portal (if a backend), gsettings | without zenity/kdialog: qarma/yad for lists only, accept question in the themed window |
| Ubuntu Budgie | Budgie tray applet | Nautilus (as Ubuntu) or Nemo (Budgie 10.8+) | yes | portal, gsettings | |
| Linux Mint / Ubuntu Cinnamon | Cinnamon panel (xapp status) | Nemo: top level | yes | gsettings | |
| Ubuntu Unity | indicator area | Nautilus (as Ubuntu) | notify-osd: **no buttons** → the themed accept window is used directly | gsettings | notification clicks do nothing (no actions); the menu works |
| elementary OS (Pantheon) | only with the Ayatana indicator for Wingpanel; else home window + hint | Files: right-click → *Send with Hoppy* (contract, from the .deb) | yes | portal | |
| Pop!_OS COSMIC | COSMIC status area applet (SNI) | COSMIC Files has no extension mechanism yet: *Open with → Hoppy*, drop on the dock icon, or the home window's *Send files…* | yes | portal | right-click entry not possible |

The accept question is always the themed window first (ADR 0011 amendment); the notification
with Accept/Decline is only the fallback without WebKitGTK, and a server without the
`actions` capability gets the zenity/kdialog question instead (never auto-accepted).

## Troubleshooting

- **No icon in the panel** (GNOME without the AppIndicator extension, e.g. Fedora/Debian;
  a panel without a tray applet; elementary without the Ayatana indicator): Hoppy still
  receives, the right-click entries work, and opening Hoppy from the apps shows the home
  window. Install/enable "AppIndicator and KStatusNotifierItem Support" (GNOME) or add the
  tray / status notifier applet. The log says "no panel icon host".
- **"Send with Hoppy" twice in Files**: an old Scripts entry next to the extension's; it is
  removed at the next tray start (or delete `~/.local/share/nautilus/scripts/Send with Hoppy`).
- **No entry in Files at the top level**: `sudo apt install python3-nautilus`, then
  `nautilus -q`; until then the Scripts entry works.
- **Send window blank or not shown**: the log says `send window: …`; without a display or
  when WebKitGTK fails Hoppy uses the zenity list instead. A blank white window on some
  NVIDIA + Wayland setups is a WebKitGTK issue (`WEBKIT_DISABLE_DMABUF_RENDERER=1` works
  around it).
- **No device list / file picker** (only without WebKitGTK): install `zenity` (or
  `kdialog`; `qarma` / `yad` work for lists and the file picker); a notification says so.
- **Dialog opens behind windows** (Wayland focus-stealing prevention): it is listed in the
  dock/Alt+Tab; a known limit of external dialog programs.
- **No sound**: needs `pw-play`, `paplay` or `aplay`; toggle with *♪ Sound when delivered* or
  `hoppy music on|off`.

## Device test plan (real Ubuntu desktop)

Automated here (`cargo test`, plus scripted D-Bus runs with a fake notification server and
tray host): see `docs/decisions/0007-linux-desktop.md`. On a real Ubuntu 22.04 and 24.04
(GNOME, Wayland and X11), and once on Kubuntu and Mint:

1. Install the .deb from App Center; icon in the app grid; first start → the terms screen
   (Quit = no icon; links → page → Back keeps the ticks; a GitHub link opens the browser),
   accept → panel icon, header with the device name; log out/in → icon back by itself, no
   terms screen again.
2. Phone → PC: Accept/Decline notification (also on the lock screen / in Do Not Disturb),
   body click → dialog (also on KDE without zenity: does `kdialog --warningyesno` focus No?), decline, 2 offers at once (second declined), files in Scaricati/Hoppy,
   click "Received" → Files opens the folder.
3. Files: right-click 1 and 20 files → Scripts → Invia con Hoppy → device list → progress
   notification (does GNOME re-show the banner on each update?) → *Annulla invio* →
   delivered + jingle once; mute via the menu check.
4. Dolphin/Nemo top-level entry; *Open with → Hoppy*; drop on the dock icon; launcher action.
5. *About…*: version, author, link; *Check for updates* → notification; *GitHub page* opens
   the browser; *Diagnostics* opens the log (kdialog shows only *Close* and *Check for
   updates*: it has no extra buttons); *Quit*; second launch → "already running".
6. Update (.deb installed, older version): bold *Update to X…* + notification → download
   % in the tooltip → "Installing…" → polkit password prompt → tray gone and back on the new
   version (`hoppy --version`, About); cancel the prompt → "Update cancelled"; a copy run
   from `target/release` → *Download Hoppy X…* opens the portal; Kubuntu: KDE's polkit
   agent; a session without an agent → the .deb opens in App Center.
7. Verification (GNOME light + dark theme, Kubuntu): phone → PC: notification shows the
   code and **Verify…** → dialog with the 4 colour emoji + names (nothing else: no
   digits, no QR code); **They match, accept** → ✓ next
   to the phone in the send list next time. PC → PC: code window on the sender matches the
   receiver's dialog. Reinstall the other device → warning with **Forget device** on both
   sides; *Trusted devices…* lists and forgets. Orca reads the names.
8. ufw on without rules: phone → PC still arrives (callback).
9. Send window (GNOME Wayland + X11, KDE): opens in front with keyboard focus (Wayland may
   only flash it in the dock: note it), centred on X11; each theme from *Theme*; GNOME dark
   style / high contrast with no theme chosen → Night / Manga; *Settings → Accessibility →
   Reduce animation* stops the motion; Orca reads cards, buttons and emoji names; HiDPI
   (200 %) sharp; NVIDIA laptop: not blank.
10. Home window (every desktop): with Hoppy running, open it from the app grid / menu →
    home window (not on top, focus on *Send files…*); each button does what the tray entry
    does; *Theme* re-themes the window at once and the next send window; *Quit Hoppy* ends
    the tray; open it twice → one window, in front. Quit Hoppy, open it from the apps → tray
    + home window; after a login (autostart) → no window.
11. Vanilla GNOME (disable the AppIndicator extension, log out/in): no icon; ~20 s after
    login one notification "Hoppy is running, without a panel icon" (once ever; click → home
    window with the extension hint); app grid → home window with the hint.

### Per desktop (once per release that touches `crates/hoppy-cli/src/linux/` or `apps/linux/`)

| Desktop | Check |
| --- | --- |
| Ubuntu 22.04 + 24.04 (GNOME) | with `python3-nautilus`: Files shows **Send with Hoppy** at the top level for 1 and 20 files, names with spaces, quotes, a leading `-`; none for a folder, the trash or an sftp:// folder; no Scripts duplicate; without it: *Scripts → Send with Hoppy*. Dark style / high contrast → Night / Manga (no theme chosen). Windows grouped under the Hoppy dock icon (Wayland and X11). |
| Kubuntu 22.04 (Plasma 5, KF5) and 24.04+ (Plasma 6, KF6) | tray icon crisp at 100 % and 200 %, tooltip "Hoppy · NAME", left click opens the menu; Dolphin top-level entry (also with 2 files and a name with quotes); offer notification stays with inline Accept/Decline; Breeze Dark → Night, Breeze High Contrast → Manga; send window grouped under Hoppy in the task manager (Wayland: no generic Wayland icon); autostart listed in *System Settings → Autostart*, disabling it survives an upgrade; no zenity → kdialog list / file picker. |
| Xubuntu | icon in the panel's status tray; Thunar *Send To → Hoppy*; xfce4-notifyd buttons; dark Adwaita/Greybird-dark → Night; Session and Startup lists Hoppy. |
| Ubuntu MATE | icon in the indicator applet; Caja *Scripts → Send with Hoppy*; no duplicate with caja-actions; *Startup Applications* toggle respected. |
| Lubuntu | icon in the LXQt status notifier; PCManFM-Qt top-level entry; with only qarma: device list and file picker work (without WebKitGTK). |
| Ubuntu Budgie, Mint Cinnamon | tray icon; Nautilus / Nemo entries; notifications with buttons. |
| Ubuntu Unity | indicator icon; offer → themed window (notify-osd has no buttons). |
| elementary OS | without the Ayatana indicator: home window + hint; Files right-click → *Send with Hoppy* (contract; check folders get none). |
| Pop!_OS COSMIC | status area icon; *Open with → Hoppy* and drop on the dock icon send the files; dark/light switch → theme. |
