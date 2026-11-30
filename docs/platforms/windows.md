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
  *Send files…*, *Link to a device…*, *Active links (N)…* and *Messages (N)…* (only while
  there are some; see [Links and messages](#links-and-messages)), *Open received folder*, *♪ Sound when delivered* (check mark = on),
  *Theme* ▸ (the send window's look; check mark = in use), on
  Windows 11 *"Send with Hoppy" directly on right-click (classic menu)* (check mark = on),
  *Connect to Claude Code…*, *Trusted devices…* (themed list, *Forget…* per device), *About…* (themed window: mascot, version X.Y.Z (+ " · development" in dev builds), author Marco Ricupero, github.com/Marketto/hoppy, "Legal: Terms · Privacy · Licences"; buttons *Check for updates* (the main one; not in dev builds), *GitHub page*, *Legal…* (the terms in the browser, linking to privacy and licences), *Diagnostics* = the log, *Close*; the native fallback keeps *Close* as default), *Quit*. When an update
  is available, a bold
  *Update to X.Y.Z…* comes first.
- The tray's UI thread never does file, registry or network I/O: `device.json` (roaming
  AppData, often redirected to a network share on company PCs) is cached and re-read by a
  worker whenever the menu opens; opening folders, starting processes, UAC prompts and
  settings writes run on worker threads. See [Diagnostics](#diagnostics).
- Updates (tray only, `crates/hoppy-cli/src/update.rs`): it asks
  `api.github.com/repos/Marketto/hoppy/releases/latest` (WinHTTP, system proxy, User-Agent
  `Hoppy/<version>`) 30 s after the tray starts, then every 3 hours of wall-clock time (sleep included), a minute after waking from sleep (seen as a jump of the wall clock between the checker's one-minute ticks) and whenever the tray menu opens; wake-ups and menu opens check at most once every 10 minutes (any check counts, failed ones too: GitHub allows 60 unauthenticated calls per hour per IP). A release found while the menu is open shows at the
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

ADR 0012, spec §8; same on Ubuntu and macOS (`gui.rs`). Everything is in memory: links and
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
  and so are files an AI sends on an *ask* link; both have the same "don't ask again until
  Hoppy closes" checkbox (native: *Sì, e non chiedere più*), bound to the device's key (and,
  for links, to the same options; no checkbox for a never-seen device).
- **Connect to Claude Code…**: runs `claude mcp add --scope user hoppy -- <hoppy.exe> mcp`
  (`claude_setup.rs`; a worker, no console window). Done → a notice; `claude` not found or
  failing → the command to paste, in a box with *Copy*.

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
