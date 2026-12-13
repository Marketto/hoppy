# Windows

## PoC experience
- Install: `Hoppy-Setup-x64.exe` (per user, no admin; only the optional firewall rules ask
  for administrator approval), or `apps/windows/install.ps1` next to
  `hoppy.exe` + `hoppyw.exe` from the portable zip, or `hoppy install`. It adds the
  right-click entry **Send with Hoppy** (see [Right-click send](#right-click-send)),
  **Send to → Hoppy**, and starts the Hoppy icon in the notification area at login.
- Two binaries: `hoppyw.exe` (GUI, never opens a console) is what users see; `hoppy.exe` is
  the CLI for scripts and tests. Without `hoppyw.exe`, `hoppy install` falls back to the
  console flow (`hoppy send --pause`, `hoppy receive` minimized).
- Receive: the tray icon (tooltip "Hoppy · *device name*") means Hoppy is ready. A themed
  Hoppy window (see [Themed dialogs](#themed-dialogs)) appears on top for each incoming
  transfer, without taking the keyboard from the app in use: who sends what, how the
  connection is protected and, for a device not verified yet, the 4-emoji code to compare
  (see [Device verification](#device-verification)); buttons **Decline** (focused, so a
  stray Enter, Space or Esc does not accept), **Accept** and, with a code, **They match,
  accept** (the main button), both disabled for the first 1.2 s. No answer within 110 s =
  declined; while it is open, further offers are declined. It shows
  file names as they will be saved (§4 sanitizer) and strips control/bidi characters from
  names. Files go to `Downloads\Hoppy`; a notification says what arrived and opens the
  folder when clicked. `hoppy receive --yes` (CLI) skips the question (trusted networks
  only).
- Tray menu (left or right click; it opens at the point Windows reports for the click):
  *Send files…*, *Send text…* (see [Send text](#send-text)), *Link to a device…*, *Active links (N)…* and *Messages (N)…* (only while
  there are some; see [Links and messages](#links-and-messages)), *Open received folder*, *♪ Sound when delivered* (check mark = on),
  *Theme* ▸ (the send window's look; check mark = in use), on
  Windows 11 *"Send with Hoppy" directly on right-click (classic menu)* (check mark = on),
  *Connect an AI…*, *Trusted devices…* (themed list, *Forget…* per device), *About…* (themed window: mascot, version X.Y.Z (+ " · development" in dev builds), author Marco Ricupero, github.com/Marketto/hoppy, "Legal: Terms · Privacy · Licences"; buttons *Check for updates* (the main one; not in dev builds), *GitHub page*, *Legal…* (the terms in the browser, linking to privacy and licences), *Diagnostics* = the log, *Close*; the native fallback keeps *Close* as default), *Quit*. When an update
  is available, a bold
  *Update to X.Y.Z…* comes first.
- The tray's UI thread never does file, registry or network I/O: `device.json` (roaming
  AppData, often redirected to a network share on company PCs) is cached and re-read by a
  worker whenever the menu opens; opening folders, starting processes, UAC prompts and
  settings writes run on worker threads. See [Diagnostics](#diagnostics).
- Updates (tray only, `crates/hoppy-cli/src/update.rs`): it asks
  `api.github.com/repos/Marketto/hoppy/releases/latest` (WinHTTP, system proxy, User-Agent
  `Hoppy/<version>`) on the shared cadence of [docs/release.md](../release.md#when-the-desktop-trays-check-for-updates). A release found while the menu is open shows at the
  next click. Network errors are silent, except for *Check for updates* (button of the
  *About…* dialog; not in dev builds), which checks at once and always answers with a
  notification: "Hoppy is up to date (X.Y.Z)", "Hoppy X.Y.Z is available — click “Update
  to X.Y.Z…”" or "Can't check for updates" + the error. If the release is newer
  (semver; pre-releases are never offered) a notification says "Hoppy X.Y.Z is available —
  click to update". Clicking it (or the menu item) downloads `Hoppy-Setup-x64.exe` into a
  fresh private folder `%TEMP%\Hoppy-update-<random>\Hoppy-Setup-X.Y.Z.exe` (progress in the
  tooltip), hashing it while it is written as `*.part` and renaming it only if the SHA-256
  matches the release's `SHA256SUMS.txt` (mismatch or error: notification, folder removed,
  nothing installed), runs it at once with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART
  /UPDATE=1` (no window, so no Cancel) and quits; the installer restarts the tray, also when
  setup fails (`DeinitializeSetup`). `Hoppy-update-*` folders older than a day are removed
  when the tray starts. The installer is unsigned for now (docs/release.md "Trust model"). Only copies installed by the setup (`%LOCALAPPDATA%\Programs\Hoppy`) update
  themselves; portable copies elsewhere get a notification/menu item that opens the
  download portal. Dev builds (debug, or a `-dev` version) never check.
- Installer upgrades/uninstalls stop only the `hoppy.exe`/`hoppyw.exe` running from the
  install folder (PowerShell, path-filtered), not same-named programs elsewhere.
- Send: right-click one or more files → *Send with Hoppy* (or *Send to* → *Hoppy*, or drop
  them on the desktop icon) → the **send window** opens centred on the screen with the
  pointer, in the theme chosen in the tray (see [Send window](#send-window)): mascot,
  "Invia «file» +N (size) a", device cards (✓ verified, 🔒 encrypted, ⚠ not encrypted) →
  click one (or arrows + Enter) → progress bar, and for a device not verified yet the same 4
  emoji as the receiver's dialog inline with **They match** / **Later** → "Delivered to X ✓"
  (closes by itself after ~3 s), or declined / can't reach / key changed with *Try again* /
  *Close* / *Forget device*. Folders are refused with a message (not supported yet).
  Without WebView2 the previous UI is used: a menu at the mouse, the code window, progress
  in the tray tooltip and a notification.
- Sound (only on the sender): the *Send to* flow is silent while it searches, shows the
  device menu and sends; it plays one short jingle when the files are delivered (instead
  of the system notification sound). Turn it off from the tray menu (*♪ Sound when
  delivered*) or with `hoppy music off` (stored as `"music"` in
  `%APPDATA%\hoppy\device.json`, name kept for compatibility). The tray receiver keeps only
  the system notification sound of its balloon; `hoppy send` and `hoppy receive` are silent. The installer wizard plays music too (checkbox
  *♪ Music* bottom-left; silent installs stay silent).
- Strings follow the Windows display language: Italian, otherwise English.
- Firewall: see [Firewall](#firewall) below.

## Terms and privacy

Owner requirement (docs/legal/README.md). Before the tray announces itself or receives, and
before `hoppyw send` searches or sends, `hoppyw` asks once to accept the Terms of use and the
Privacy policy, and again when `docs/legal/version.json` (bundled as `legal.json`) has a
higher number than the one stored in `device.json` (`"legal": {"terms", "privacy", "at"}`,
`legal::needed`).

- Tray: it runs `hoppyw legal` as a child process and waits (0 = accepted, else it quits
  without binding any port). The child shows the themed window's legal screen (mascot,
  summary, links *Termini d'uso · Privacy · Licenze*, three checkboxes: terms, the specific
  approval of the onerous clauses (arts. 1341–1342 c.c.), privacy read; *Accetto e continuo*
  disabled until all are ticked; *Esci*, Esc or closing the window = quit).
- `hoppyw send`: the same screen inside the send window, then the search (discovery starts
  only after accepting).
- The links open the embedded pages in the window with a "← Back to Hoppy" link at the top
  (the checkboxes keep their state); their `https://` links open in the default browser.
- Without WebView2: a Hoppy dialog with the summary and what accepting declares, buttons
  *Esci* (default), *Accetto termini, clausole e informativa* and *Leggi i testi completi*
  (the pages copied to `%LOCALAPPDATA%\Hoppy\legal\` and opened in the browser; the portal
  if that fails).
- The installer's licence page shows the plain-text terms in the setup language
  (`apps/windows/legal/terms.{it,en}.txt`, generated by `tools/legal.py`; "I accept" is
  required); silent updates skip it. The app's acceptance is the binding one.
- `hoppy` (CLI) never blocks: `--help` names the terms URL, `hoppy legal` prints versions,
  links and whether they were accepted; `send`/`receive` print a one-line notice once per
  version while they are not accepted.

## Send window

`hoppyw send` shows one themed window (ADR 0011, `crates/hoppy-cli/src/sendui/`): a WebView2
page embedded in `hoppyw.exe` (no network, strict CSP), about 420×580, always on top while
choosing, brought to the foreground (Explorer's launch gives us that right). Esc or the
close button = cancel (also cancels a running transfer). Theme: tray menu → *Theme* /
*Tema* (Purikura, Showa, Manga, Yume, Night; saved as `"theme"` in device.json); never
chosen = Manga with a high-contrast theme, Night with dark app mode, else Purikura.
Animations stop with *Settings → Accessibility → Animation effects* off. WebView2's data
folder is `%LOCALAPPDATA%\Hoppy\WebView2`.

Fallback: no WebView2 runtime (some Windows 10 LTSC/Server images), or the page not loading
within 10 s → the native menu at the mouse (log: `send: window unavailable (…); native
picker`). Log lines: `send window: WebView2 <version>`, `send window: shown after N ms`.

### Send text

Tray menu → *Send text…* / *Invia testo…* starts `hoppyw send-text`: the same window opens on
a page with a *File name* field (placeholder = the default `nota-YYYY-MM-DD-HHMM.txt` /
`note-…`, local time) and a multi-line *Text* area with a live counter ("N characters · size of
1 MB"). Enter in the text area is a new line; Ctrl+Enter (⌘+Return on a Mac) or Enter in the
name field = *Next*; Esc closes the window only while the text is empty (else *Cancel*). *Next*
writes the text, byte for byte as typed (UTF-8, no BOM, line breaks untouched), to a private
`%TEMP%\hoppy-text-<random>\<name>` (`crates/hoppy-cli/src/textfile.rs`), then the usual
device cards, progress, emoji and result follow; the other device asks as for any file (no
wire change). The name is cleaned by the receiver's §4 sanitizer first (what you see is what
it keeps), `.txt` is added without an extension; empty text, more than 1 MiB or a name with
nothing usable left are refused on the page. The folder is deleted when the window closes
(sent, declined, cancelled); one left behind (a crash, or a file still open while the window
was torn down) is removed by the next *Send text* after 24 h. No WebView2: a message says the
window needs it (no native editor). CLI: `hoppy send --text "…" [--name nota.txt] --to PC`
(`--text -` = stdin); details in [desktop-links-mcp.md](desktop-links-mcp.md#cli).

Manual checks on a real PC: first start with a fresh `%LOCALAPPDATA%\Hoppy` (legal screen
before the tray icon appears; Quit = no icon, no firewall prompt; links → page → "Back"
keeps the ticks; an `https://` link opens the browser, not the window; accept → icon), the
same on `hoppyw send` before any tray run, the legal dialog on a PC without WebView2; then
Windows 10 and 11, 100/150/200 % scaling and two monitors with
different scaling (sharp text, window on the pointer's screen); right-click → Send with
Hoppy from Explorer comes to the front with keyboard focus (not just flashing in the
taskbar); Tab/arrows/Enter/Esc; Narrator reads the device cards and the emoji names;
high-contrast theme → Manga and system colours; each of the five themes from the tray
submenu; a PC without WebView2 (or with it uninstalled) falls back to the menu; the
installer's uninstall leaves no `hoppyw.exe.WebView2` folder in the install folder.

## Right-click send

All per user (HKCU, no admin), no Store/MSIX:

- **Verb** (`hoppy install`, run by the installer on every install and update; removed by
  `hoppy uninstall`): `HKCU\Software\Classes\*\shell\Hoppy`, default value *Invia con
  Hoppy* / *Send with Hoppy* (display language at install time), `Icon` = `hoppyw.exe`,
  `MultiSelectModel` = `Player`, `command` = `"<install dir>\hoppyw.exe" send "%1"`. Only
  added when `hoppyw.exe` is present. Files only (`*`), not folders.
- **Many files**: Explorer starts one `hoppyw send FILE` per selected file. The first
  instance takes the named mutex `Local\HoppySendCollector`, opens a hidden window of class
  `HoppySendCollector` and waits 500 ms after the last file arrived (3 s at most); the
  others find the window, pass their paths with `WM_COPYDATA` (tag `HOPP`, NUL-separated
  UTF-16, ≤ 4 MB per message; `wParam` = a hidden `HoppySendForwarder` window of the
  sender), allow it to take the foreground and exit. The collector ignores messages whose
  `wParam` window does not belong to a process running its own executable
  (`QueryFullProcessImageNameW`, case-insensitive; this keeps out unrelated programs, not a
  same-user process that passes one of our windows). More than 10 000 files (the protocol
  limit) or 16 MB of paths in total = "Too many files selected". Late arrivals (after 3 s)
  start a second send. Same flow for Send to / drag & drop (one process with every file).
- **Windows 11 classic menu** (opt-in): the new context menu shows classic verbs only under
  *Show more options* (or Shift+right-click). An empty default value in
  `HKCU\Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\InprocServer32`
  brings back the full classic menu for this user, so *Send with Hoppy* is one click away.
  Set by the installer task (checked by default, Windows 11 only, not on tray updates), the
  tray menu toggle, or `hoppy classic-menu on|off`. Explorer reads it at start: the
  installer and the tray ask (Yes/No, default No) before restarting Explorer (`taskkill /f
  /im explorer.exe`; started again if Windows does not do it within ~6 s); otherwise it
  applies at the next sign-in. When Hoppy created the key it sets
  `HKCU\Software\Hoppy\ClassicMenuCreated` = 1, and uninstall removes the key only then.
  **This changes the whole Windows 11 context menu for that user**, not just Hoppy's entry:
  every app's verbs appear in the old menu and the new one is gone. Opt out by unchecking
  the installer task, or later with the tray toggle / `hoppy classic-menu off`.
- **Desktop shortcut** *Hoppy* (installer task, checked by default) → `hoppyw.exe send`:
  drop files on it, or double-click to choose them in the Open dialog.
- *Send to → Hoppy* stays (`%APPDATA%\Microsoft\Windows\SendTo\Hoppy.lnk`).

## Diagnostics

`hoppyw` writes `%LOCALAPPDATA%\Hoppy\hoppy.log` (local, never roamed; one backup
`hoppy.log.1` once it reaches 256 KB). Lines carry a UTC timestamp, the process id and role
(`tray`, `send`). Never logged: file names, paths (anything path-like in an error text
becomes `<path>`) and contents; hoppy-core errors only by category (`I/O error (NotFound)`,
`remote error`, …), since their texts can carry received names. May be logged on
purpose, for network diagnosis: local and peer IP addresses and device names. Logged: start/exit, file
counts and sizes, tray callbacks (event,
`wParam`/`lParam`, delivery = posted/sent/notify; mouse moves skipped), events handled
≥ 200 ms after they arrived, menus shown (position, anchor or cursor, foreground) and their
result, UI handlers taking ≥ 200 ms, a watchdog line when one runs > 2 s, and worker errors
(update check/download, firewall check/fix, receive, send, settings, classic menu). Open it
from the tray (*About…* → *Diagnostics* → Notepad) or print it with `hoppy log [--lines N]`.

Tray clicks answered minutes late (up to 0.2.1): Explorer delivers tray callbacks with
`SendNotifyMessage`. `GetMessageW` runs the window procedure for such *sent* messages
internally and keeps waiting for a *posted* one, so an event only queued by the window
procedure waited for some unrelated message; the menu then opened wherever the mouse was.
The window procedure now posts itself a message whenever it queues an event.

## Firewall

Symptom when it goes wrong: the phone *finds* the PC (discovery replies are outbound) but
the transfer fails with a connect timeout to port 47471.

- **Rules** (`crates/hoppy-cli/src/firewall.rs`): inbound *allow*, tied to the program path,
  profiles **Private + Domain**, never Public (v0 is unencrypted, ADR 0003; Domain is
  included because PCs on a company network usually sit on the Domain profile):
  `Hoppy (hoppyw)` for `hoppyw.exe` and `Hoppy (hoppy)` for `hoppy.exe`, each TCP 47471
  (transfer) + UDP 47470 (discovery). `hoppy receive --port N` with another port is not
  covered. Adding them first deletes every inbound rule for the same program paths: our old
  ones, and the *block* rules Windows creates when its "allow access?" prompt is
  dismissed (a block rule beats an allow rule). Deletion always filters by program path, so
  another Windows user's install on the same PC (same rule names, other path) is untouched.
- **Installer**: task *Allow Hoppy through Windows Firewall* (checked by default). After the
  files are copied, `hoppyw firewall --check` (no admin) decides; if Hoppy is not already
  allowed, `hoppyw firewall --apply` runs hidden through UAC. Declining UAC just skips it.
  Tray updates (`/UPDATE=1`) skip the task (paths never change). Silent IT deployments can
  skip it with `/MERGETASKS="!firewall"`. Uninstall removes the rules (UAC) only if rules
  for the install folder exist.
- **Tray**: at start it checks in the background (PowerShell `Get-NetFirewallRule` on the
  effective store + `Get-NetConnectionProfile`, no admin, silent on errors). If no
  connected network lets `hoppyw.exe` in: on a Private/Domain network a balloon "Other
  devices may not be able to send you files" (click → UAC → rules) and the menu item
  *Allow through firewall…*; on a Public-only network "This network is set to Public" (click
  → Settings → Network status, set it to Private) and *Set the network to Private…*. The
  balloon appears once per Hoppy version (`firewall_hint` in `device.json`); the menu item
  stays while the problem does (re-checked when the menu opens, at most once a minute).
- **CLI**: `hoppy firewall` prints the connected network categories and, for each exe, the
  profiles where it is allowed/blocked; `hoppy firewall --fix` adds the rules (UAC);
  `hoppy firewall --remove` (administrator terminal) deletes them.
- **Company PCs**: a Group Policy can set "Apply local firewall rules: No"; local rules
  (ours and the prompt's) are then ignored. The tray reports "the rules were added but have
  no effect"; IT must allow `hoppyw.exe` (TCP 47471, UDP 47470) by policy. Third-party
  security suites with their own firewall are not detected.
- **Without rules: callback.** If the direct connection to TCP 47471 fails within 3 s, the
  sender asks this PC over UDP to connect back to it (spec §6, ADR 0006), so a PC whose
  inbound is blocked (company PC, UAC declined, no admin) can still receive, as long as
  outbound TCP to the LAN is allowed and Windows' "allow unicast response to
  multicast/broadcast" window (~3 s after each of our announces) is on, which it is by
  default. The accept dialog is the same (one offer at a time across both paths). It
  fails if a GPO sets `DisableUnicastResponsesToMulticastBroadcast` (Group Policy
  "Allow unicast response: No"), if both PCs block inbound, or across subnets. Sending
  side: `hoppy send` / `hoppyw send` say "… is not answering, trying another way…" and
  wait up to 20 s; then "Can't reach …" with the firewall hint. `hoppy send --no-direct`
  forces the callback (debugging).
  Senders keep their discovery socket on an ephemeral port (unicast replies must reach
  them, and the tray must keep getting the unicast sent to 47470); only while a callback
  is pending they open a second, listen-only socket on UDP 47470 (address reuse, joined to
  the group) to hear the receiver's announces and reply at once. On Windows that socket
  cannot be bound to the group address, so for those ≤ 20 s a unicast datagram meant for
  the tray on the same PC could land in the sender instead (the remote side re-sends).
- By hand (admin terminal):
  `netsh advfirewall firewall add rule name="Hoppy (hoppyw)" dir=in action=allow program="<path>\hoppyw.exe" profile=private,domain protocol=TCP localport=47471`
  (and the same with `protocol=UDP localport=47470`).

## Themed dialogs

Every `hoppyw` window uses the send window's page (ADR 0011 amendment,
`crates/hoppy-cli/src/sendui/dialog.rs` + `host.rs`): current theme, mascot, fonts,
reduced motion, WCAG AA, keyboard and Narrator. Each runs as a `hoppyw dialog` child of the
tray (the dialog as JSON on its stdin, the answer as JSON lines on its stdout), so the tray's
message loop never hosts WebView2. Converted: the accept question, the key-changed warning,
"Forget X?", *Trusted devices…*, *About…*, "Restart File Explorer now?" (classic menu),
"Too many files" and the error shown when `hoppyw` stops on an error, and the link pages
(ADR 0012): link request, pick a device, open a link, message, active links, the local
"an AI wants to link" confirmation and the Claude Code setup notice (with a Copy box).

- **Without WebView2** (or the page not ready in 10 s, or `HOPPY_NATIVE_DIALOGS=1`) the
  native dialog below opens instead, with the same buttons, default and remaining timeout.
- **Focus**: windows that arrive by themselves (accept question, link request, message,
  key-changed warning) appear Topmost but are not activated (no `SetForegroundWindow`), so
  typing goes on in the current app; their safe button has the page focus and accepting
  buttons are armed after 1.2 s. Windows opened from the menu come to the front.
- The page gets only cleaned names, sizes and our strings: no paths, no IP address (the
  native accept dialog still shows the IP).

## Links and messages

ADR 0012, spec §8; same on Ubuntu and macOS (`crates/hoppy-cli/src/gui/links_ui.rs`). Everything is in memory: links and
messages end when the tray quits (Quit sends a best-effort `close` to each linked device,
then `bye`), restarts or the PC shuts down. How-to for the CLI and AI side:
[desktop-links-mcp.md](desktop-links-mcp.md).

- **Another device asks to link**: the themed link request (on top, not activated, Decline
  focused, accept buttons armed after 1.2 s, 110 s = declined; "They match, link" also marks
  the device verified). One question at a time with offers. Then "Linked with X 🔗".
- **Link to a device…**: devices nearby that support links (none → a notice with tips; one →
  straight to the options; several → a themed list), then directions and AI messages
  (defaults: both ways, AI asks), *Link*. While the other user decides, a New/Known device
  shows the 4-emoji code here (*They match* marks it verified). Result as a notification
  (linked / declined / can't reach / failed; a changed key gives the usual warning).
- **Active links (N)…**: the list with *Unlink* per row (tells the other device), and the
  devices whose messages arrive without asking until Hoppy closes, with *Ask again*. The tooltip
  says "Hoppy · NAME · N links" while links are open. A link ended by the other side (closed
  there, switched off, 60 s silent, restarted) gives a notification.
- **Messages**: a message without a link, or on a link with "AI asks", is asked first
  (themed page: the text, Copy, Decline focused, and an unticked checkbox «Non chiedermelo
  più finché Hoppy resta aperto» / "Don't ask again until Hoppy closes"; native fallback: a
  third button *Ricevi e non chiedere più*). Ticked + *Receive*: that link's AI mode becomes
  automatic here, or, without a link, that device (same key) is not asked again for messages
  without a link (spec §8.3; memory only). Delivered messages give "Message from X —
  click to read it" (not for the one just accepted); *Messages (N)…* / *New messages (N)…*
  shows the unread ones one after the other (else the latest), each with *Copy*. Files on a
  link arrive without a question and give the normal "Received N files from X".
- **Control channel**: the tray serves `hoppy link|msg` and `hoppy mcp` (`control.json` in
  `%LOCALAPPDATA%\Hoppy`). A link asked by an AI or a command is confirmed here first with a
  themed warning ("An AI wants to link with X…", *No* first and on timeout, not activated),
  and so are files an AI sends on an *ask* link, and files an AI sends from **outside its
  project folder** on any link or none ("An AI wants to send files from outside its project
  to X": only those files listed, with their folder); all have the same "don't ask again
  until Hoppy closes" checkbox (native: *Sì, e non chiedere più*), bound to the device's key
  (for links, also to the same options; for outside files, to those folders; no checkbox for
  a device whose key is not known).
- **AI questions** (`GuiControlUi`, same one-question guard as offers): an AI or a command
  asking to forget a device gets a themed "Forget “X”?" warning (*No* first and on timeout,
  not activated); `get_verification_code` shows the 4 emoji in a themed window (*Not now*
  first, *They match* → verified here, then a balloon). Theme and sound changed through
  `set_settings` are re-read at once (menu, open home window). `check_for_updates` reports
  the tray's last answered check.
- **Connect an AI…** (*Collega un'AI…*): the AI apps found (`claude_setup::detect_clients`:
  Claude Code, Claude Desktop, Cursor, VS Code, Codex CLI, Gemini CLI, Windsurf) as
  checkboxes, all ticked, "already connected" under those with Hoppy; *Connect* →
  `claude_setup::install` on a worker (no console window) → a summary line per app, the first
  failure's snippet in a box with *Copy*. Nothing found → `claude mcp add --scope user hoppy
  -- <hoppy.exe> mcp`; `claude` not found or failing → that command, with *Copy*.

## Device verification

Protocol v1 (docs/protocol.md §7, ADR 0010) encrypts every session with a v1 peer and
remembers device keys. The dialogs are the [themed dialogs](#themed-dialogs) above; their
native fallback is a small window of Hoppy's own (`platform::win::show_dialog`,
`crates/hoppy-cli/src/platform.rs`); both are described by `verify::DialogView` (shared with
Linux and macOS):

- **Code**: the 4 emoji, each with its name under it, Italian or English (the native window
  draws them with GDI in *Segoe UI Emoji*, in one colour). That is the only form of the code: people compare the
  4 emoji by eye with the other screen (no digits, no QR code). Screen readers read the
  names as text.
- **Receiver** (tray): the accept dialog above. *They match, accept* = accept + mark the
  sender verified.
- **Sender** (`hoppyw send`): after the handshake with a New/Known device, a window with the
  same code, **Later** (default; Italian *Più tardi*) and **They match** (marks the receiver
  verified); it closes by itself when the transfer ends. The tray tooltip says "Waiting for X
  to accept… code 🐘🐢🐙🦋".
- **Key changed** (a remembered device answers with another key): the sender refuses before
  the offer, the receiver declines without asking (spec §7.5); both show a warning dialog
  with **Close** (default) and **Forget device** (the next contact is a new device).
- **Trusted devices…** (tray menu): remembered devices (✓ = verified, start of the key
  fingerprint to tell same-named devices apart); picking one asks "Forget X?".
- Warnings as notifications: a new device using the name of a known one (in the accept
  dialog too), sessions abandoned mid-handshake (someone may be guessing codes; at most one
  a minute), a damaged `trust.json` set aside, a trust change that could not be saved.

The native dialog runs its own message loop on a worker thread (never the tray thread), Topmost,
centred on the work area, `IsDialogMessageW` for Tab / Enter (= default button) / Esc
(= closed = default answer); it polls its `DialogLive` (close) every 200 ms.

## Known limits
- Windows 11's new (compact) context menu only lists `IExplorerCommand` handlers from a
  signed MSIX package (roadmap); until then *Send with Hoppy* is there only with the
  classic-menu option, otherwise under "Show more options".
- The Windows 11 **Share** sheet ("Condividi") only lists packaged apps with a share
  target, so Hoppy needs an MSIX package to appear there (roadmap).
- Emoji in the dialogs are monochrome (GDI); the names under them keep look-alikes apart.
- Network profile "Public" blocks Hoppy (our rules exclude it on purpose): set the Wi-Fi to
  Private; the tray says so.

## For contributors

Developer notes for `crates/hoppy-cli` and `apps/windows/` (the agent skill
`.claude/skills/hoppy-windows/SKILL.md` keeps only a short map and the rules and points here).

### Code map

- `crates/hoppy-cli/src/main.rs` — `hoppy` CLI (console): `send`, `receive`, `peers`,
  `name`, `music [on|off]`, `install`, `uninstall`, `classic-menu [on|off]
  [--restart-explorer]`, `log [--lines N]`, `firewall [--fix|--remove]` (these three run
  before `config::load_or_create`; for `firewall` the elevated copy may be another user). The CLI itself never plays sound. Kept intact for scripts, tests, Linux/macOS, and as a
  fallback (`send --pause` when `hoppyw.exe` is missing).
- `crates/hoppy-cli/src/control/` — local control channel of the running receiver (ADR 0012
  §4): `127.0.0.1:0` + `control.json` (port, token, pid; 0600 / user-only folder) next to
  `device.json`; JSON lines; `start_for(discovery, local_with_links, Arc<dyn ControlUi>)` returns
  the guard (keep it alive). `hoppy receive` wires it with `PromptUi`; `hoppyw` with
  `gui::GuiControlUi` (themed "an AI wants to link" / "forget X?" warnings and the 4-emoji
  comparison, safe answer first; `link_opened`/`link_closed` balloons; `update_status` from
  the tray's `Updates::status`; `settings_changed` → `Ctx::settings_changed`). `Client` is used by `hoppy link
  open|list|close|devices`, `hoppy msg send|recv`, `hoppy send --link` (all handled before
  `config::load_or_create`). Link openings asked through it ALWAYS get a local question.
- `crates/hoppy-cli/src/mcp.rs` — `hoppy mcp`: MCP server on stdio (JSON-RPC 2.0, tools
  only) over the control client (`requested_by: "ai"`); stdout is JSON-RPC only.
  `claude_setup.rs` (+ `clients.rs`) — `hoppy mcp --install [CLIENT…]` (`run_cli`) and the
  tray's *Connect an AI…* (`detect_clients` → `host::pick_ai_clients` (`Page::AiClients`,
  checkboxes) → `install` → `gui::ai_setup_page`, Copy box; nothing detected →
  `setup_claude_code()` → `gui::claude_setup_page`) register `<hoppy CLI next to this exe>
  mcp` with each client (Claude Code: `claude mcp add --scope user hoppy -- … mcp`). Hidden consent
  bypasses of `hoppy receive` (`--accept-links`, `--accept-messages`, `--accept-control-links`)
  need `HOPPY_TEST=1`. How-to: `docs/platforms/desktop-links-mcp.md`.
- Tray links (spec §8, `gui/links_ui.rs` + `gui/tray.rs`): `tray_mode` builds `Local::with_links`, announces links
  (`start_discovery_links(.., true)`), `table.watch` + `on_end` (balloon unless closed here),
  `LinkCtx` (counts in atomics refreshed by a 2 s poller: the UI thread never takes the link
  table/inbox locks), `GuiReceiver::{link_request, link_opened, message_request,
  message_received}` (shared `asking` guard with offers and `GuiControlUi`), menu items
  `ID_LINK`/`ID_LINKS`/`ID_MESSAGES`/`ID_AI`, tooltip `tip_text`, `end_links_on_exit`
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
  `mod.rs` pure state machine `Flow` + `View` JSON + `parse_action` / `parse_text` (IPC
  validation; `Screen::Compose` = the *Send text* page), unit-tested on Linux;
  `crates/hoppy-cli/src/textfile.rs` the text → private temporary file (`TextFile`, removed
  on drop) used by the window, `hoppy send --text`, `send_text` and MCP; `window.rs` wry/tao (`run` → `Unavailable` before showing anything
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

### Gotchas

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

### Manual tests on a real PC

Linux cannot run the Windows build; after a change, check by hand the items it touches (the
send window's own list is in [Send window](#send-window)):

- **First start** with a fresh `%LOCALAPPDATA%\Hoppy`: legal screen before the icon; Quit = no
  icon and no firewall prompt; page → Back keeps the ticks; an https link opens the browser;
  the no-WebView2 legal dialog. Installer licence page in IT/EN (accents right = BOM read).
- **Tray**: left/right click opens the menu at once at the icon (`hoppy log`:
  `delivery=notify`, no "waited" lines); balloon click; *About…* (4 buttons fit at
  100/150/200 %, Enter = Close, GitHub page → browser, Diagnostics → Notepad).
- **Right-click send**: *Send with Hoppy* on 1 and 20 files (one menu); classic-menu task /
  toggle + Explorer restart; desktop shortcut drop / double-click; *Send to* menu.
- **Accept dialog** (themed): Topmost while typing in Notepad without stealing the keys (Enter
  typed in Notepad stays there), Accept greyed for ~1 s, Tab/Enter in the window = Decline,
  Narrator reads title/files/emoji names; with `HOPPY_NATIVE_DIALOGS=1` the native one.
- **Themed windows** About / Trusted devices / key-changed / "Restart File Explorer" /
  too-many-files in each theme and at 100/150/200 %.
- **Send text**: tray → *Send text…*: the window comes to the front with the caret in the
  text area; type Italian accents, emoji and several lines (also pasted CRLF text), Enter = new
  line, Ctrl+Enter = Next; empty name → `nota-<today, local time>.txt` arrives on a phone and
  on another PC with the same bytes (Notepad shows the lines; no BOM); a name like `CON` or
  `a:b` arrives as `_CON.txt` / `a_b.txt`; > 1 MB pasted → Next disabled with the message;
  Esc with text does nothing, *Cancel* closes; after sending, declining and cancelling no
  `%TEMP%\hoppy-text-*` folder is left; Narrator reads the two labels, the counter and the
  key hint; 100/150/200 %; the no-WebView2 message.
- **Sound**: send silent until delivery, then the jingle once; "♪ Sound when delivered"
  toggle; installer music + checkbox.
- **Updates**: balloon → download % → silent install → tray back; portable → portal;
  *About… → Check for updates* answers up to date / available / offline error; `hoppy log`
  shows `(MenuOpened)` checks at most every 10 min and one `(Resumed)` check ~1 min after
  waking from sleep.
- **Firewall**: installer task (UAC yes/no, rules in `wf.msc`), tray firewall/Public balloons +
  menu item, `hoppy firewall`; callback receive with the Hoppy rules removed (phone → PC;
  `hoppyw send` while the tray runs on the same PC still receives); "trying another way" tip
  and "Can't reach" balloon.
- **Verification**: receiver emoji + names legible at 100/150/200 %, no digits or QR code,
  Tab/Enter/Esc, Enter declines, Narrator reads the names, high-contrast theme; sender code
  window "Later"/"They match" closes when the send ends (fallback only; the send window shows
  it inline); key-change warning + "Forget device"; "Trusted devices…".
- **Links** ([Links and messages](#links-and-messages)): request from a phone/PC, *Link to a
  device…* with code, unlink, messages + Copy, tooltip count, AI confirmation via
  `hoppy link open`, AI files from outside the project (`hoppy mcp` `send_files` with a path
  outside its folder: themed warning listing only those files; "don't ask again" then covers
  the same folder only), *Connect an AI…* (list of the AI apps installed, untick one,
  summary; with no AI app: the `claude mcp add` command with Copy), an AI's
  `forget_device` (No is the default) and `get_verification_code` (the emoji window, *They
  match* verifies), `set_settings` theme change shows at once, Quit ends links on the other
  side.
