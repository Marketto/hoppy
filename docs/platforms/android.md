# Android

## PoC experience
- Send: *Share → Hoppy* from any app, or *Send files* in the app → tap a device.
- Share sheet: besides the normal app grid entry (where new apps often rank last), Hoppy
  publishes **sharing shortcuts** so it shows in the sheet's top row: a generic
  *Hoppy · nearby* one (pushed at every app start) and one long-lived shortcut per recent
  destination device (pushed after each successful send, max 4, most recent first).
  Picking a device shortcut opens the send screen with that device **preselected, never
  auto-sent**: once discovery finds it, it is framed at the top of the list and a primary
  *Send to <name> / <IP>* button appears; the user must tap. After ~6 s without it the
  normal list is left to the user. `SendActivity` and `MainActivity`'s
  `app.hoppy.action.SEND_FILES` are exported, so a requested device is honoured only if it
  is a recent target (`Prefs.recentTargets`) or comes from our own home screen (per-process
  token). The same shortcuts appear on a long-press of the launcher icon and open the file
  picker.
  Files: `res/xml/shortcuts.xml` (share-target category `app.hoppy.category.SHARE_TARGET`
  → `SendActivity`), `ui/ShareShortcuts.kt` (publishing), `ui/ShareTargets.kt` (pure ids,
  ranking and storage, unit-tested).
- Callback (reverse connect, protocol §6, ADR 0006): `SendActivity` sends with
  `TransferClient.sendToPeer(peer, Security.local(ctx), sources, Node.node(), listener)` — direct TCP for 3 s, then it
  asks the receiver over UDP to connect back (up to ~20 s more). The send holds a `Node`
  reference so the discovery socket (bound to UDP 47470, where the PC's announces arrive)
  stays open even if the screen stops. When the direct attempt fails and callback mode
  starts, `:core` calls `SendListener.onFallback` (Rust `Progress::Fallback`) and the status reads
  "<name> isn't answering right away, trying another way…"; a direct send never shows it.
  Receiving: `ReceiveService` sets `Node.callbackHandler` (re-applied after a `Node`
  restart) to `CallbackReceiver.answer` with the same sink and per-connection handler as
  the TCP accept loop, so the accept prompt, `receiving` flag (music silence) and
  end-of-receive notification apply to connected-back transfers too. The node only
  answers while `receivePort != 0`. Callback transfers run on `DiscoveryNode` threads, not
  on the service pool, so the service tracks every transfer socket (direct and callback,
  via `answer(..., onSocket)`) and closes them in `onDestroy`; an open Accept prompt is
  declined, partial files are aborted.
- Send errors: if neither the direct connection nor the callback works (connect timeout /
  refused / no route, `PeerUnreachableException` from `:core`), the send screen says it cannot reach the device
  and suggests allowing Hoppy in the Windows firewall (*Private networks*) and checking both
  are on the same Wi-Fi; the raw exception goes to logcat only (tag `HoppySend`). A refusal
  shows "<name> said no"; other failures show "Could not send: <reason>".
- *Send files* on the home screen opens the system document picker and hands the URIs to
  `SendActivity` as `ACTION_SEND` / `ACTION_SEND_MULTIPLE` (EXTRA_STREAM + ClipData + read
  grant), the same shape as an external share.
- *Send text* (text button under *Send files*; `ui/TextActivity.kt`, `layout/activity_text.xml`)
  sends a typed text as an ordinary `.txt` file transfer (no wire change): a file name field
  (empty = `note-YYYY-MM-DD-HHMM.txt`, Italian `nota-…`) and a multi-line text with a size
  counter, at most 1 MiB of UTF-8; *Next* opens the usual device picker. The name is trimmed,
  line breaks/tabs become spaces, `/` and `\` become `_`, it goes through the §4 sanitizer
  (so it is exactly what the receiver keeps) and gets `.txt` when it has no extension. The
  text is written off the main thread to a private `cache/hoppy-text/<random uuid>/<name>`
  (`ui/TextNote.kt`, pure, `TextNoteTest`); `SendActivity` gets only that id plus the
  in-process token (`SendActivity.noteIntent`, it is exported) and deletes the directory when
  it closes (sent or not). Back from the picker the text is still there; after a delivery both
  screens close. Leftovers of a killed process are deleted once at app start, before the first
  new text is written. Texts over 64 KB are not put in the saved instance state (binder limit):
  they survive rotation/theme changes in memory, not process death.
- Plain text shared by another app (`ACTION_SEND` with `EXTRA_TEXT` and no `EXTRA_STREAM`)
  opens *Send text* prefilled (`EXTRA_SUBJECT`, if any, → file name) instead of sending a
  fixed-name file; a sharing shortcut's device travels along and is still only a preselection
  checked against recent targets. A caption shared together with files is ignored, as before.
- Shared URIs: only other apps' `content:` URIs are read; `file:` URIs and our own
  providers (`app.hoppy*`, also `<user>@app.hoppy…`) are refused (`ui/SafeText.kt`).
  Provider `DISPLAY_NAME`s go through the §4 sanitizer; unknown-size streams are copied to
  a fresh `cache/outgoing/<random>/` directory (canonical path checked), deleted when the
  send screen finishes, stale ones pruned after 24 h.
- Peer-supplied text shown in the UI/notifications (device names, offered file names) is
  stripped of control and Unicode format characters (bidi overrides); offered file names
  are shown as the §4 sanitizer would save them.
- Receive: switch **Ready to receive** → foreground notification; each transfer asks with
  Accept/Decline (60 s timeout = decline). One prompt at a time, as on Windows: an offer
  arriving while another awaits an answer is declined (auto-accept skips the prompt). Files land in `Download/Hoppy`.
- End of every accepted receive: a system notification on the *Received files* channel
  (id `done`, default importance/sound), one per transfer: "Received N files from X" (or
  "Transfer from X failed"); tap opens the file (single file with a known type, `ACTION_VIEW`
  + read grant on its MediaStore item) or the Downloads app. Needs the notification
  permission, asked when the receive switch is turned on.
- First launch: **terms acceptance** first (`ui/LegalActivity.kt`, contract in
  `docs/legal/README.md`), then the theme picker (Purikura, Showa, Manga, Yume, Night),
  pre-selected from the OS. The acceptance screen (stored theme, else Purikura; mascot) shows
  `title` + `body` from `apps/android/app/src/main/assets/legal/legal.json` in the system language (Italian if the
  locale is Italian, else English), small links *Terms · Privacy · Licences* and three
  checkboxes (`accept_terms`, `approve_clauses` for arts. 1341–1342 c.c., `read_privacy`);
  *Continue* stays disabled until all are ticked, *Quit* / back leaves without doing anything.
  Accepted versions + timestamp go to `Prefs` (`legal_terms`, `legal_privacy`,
  `legal_accepted_at`, committed synchronously). When either number in the bundled
  `legal.json` is higher than the stored one the screen comes back with `updated_title` /
  `updated_body`. Gate points: `MainActivity.onCreate` (replaces itself with the screen,
  which reopens home), `SendActivity` (launches it for a result so the share keeps its URI
  grants; no discovery or send until OK, *Quit* closes the share screen only), and defensively
  `Node.acquire` (returns `false` and holds nothing before acceptance: no UDP traffic) and
  `ReceiveService` (`start` is a no-op; the service stops itself if started anyway). The
  update check runs only from home, hence after acceptance. Pure rules (version compare,
  language, which URLs a page may load or hand to the browser) in `legal/LegalLogic.kt`
  (+ test).
- Legal pages: `ui/LegalPageActivity.kt` shows the bundled `assets/legal/*.html` (generated by
  `tools/legal.py`, never edited by hand) in a WebView with JavaScript off, file/content
  access off (assets stay readable), network loads blocked and every request outside
  `file:///android_asset/legal/<page>.<it|en>.html` refused; links between the pages stay
  in-app, `https://` links open in the browser, anything else is ignored. Not exported; the
  intent carries a page key, never a URL.
- Theme music (`audio/Music.kt`, rules in `docs/design/themes.md` "Music"): idle loop while
  the app is visible, faster loop on the sender during a send, jingle on delivery, silence
  on the receiver while receiving and whenever another app plays audio.
- Overflow menu: theme, device name, music (on by default), accept automatically (with warning),
  *About* / *Informazioni*: dialog (`MainActivity.showAbout`, `layout/dialog_about.xml`) with
  the theme mascot, "Hoppy", "Version X.Y.Z (build N)" (`versionName` / `versionCode`), "by
  Marco Ricupero", the link https://github.com/Marketto/hoppy (`ACTION_VIEW`), *Check for
  updates* (see "Updates") and the small links *Termini d'uso · Privacy · Licenze* /
  *Terms · Privacy · Licences* (`LegalLinks`, labels from `legal.json`) opening the bundled
  pages; the licences page lists every shipped component, fonts included. All text is
  `colorOnSurface` on the dialog surface, the contrast-checked pair every dialog already uses.

## Encryption and device verification (protocol v1, ADR 0010)
- `:core` speaks v1 (spec §7) itself, pure JVM: `Crypto.kt` (X25519 + ChaCha20-Poly1305 from
  BouncyCastle's lightweight API, SHA-256/HMAC from the JDK; fingerprints, SAS + emoji table,
  `DeviceKey`), `Noise.kt` (Noise XX with the commit/reveal payloads, `u16`
  framing, `NoiseInputStream`/`NoiseOutputStream`, `Text.display`), `Trust.kt` (trust store,
  `HandshakeGuard`), `Transfer.kt` (`Local`, version choice, sender/receiver sessions). Tests: `V1Test` (every `v1` vector incl. `negative`,
  RFC KATs, sessions over TCP) + `CoreTest`; interop legs K1–K10 in `tools/interop.sh`.
- Identity: `security/Security.kt` — `noBackupFilesDir/identity.key` (created on first run,
  never overwritten if a newer app wrote it: then a temporary key and a warning) and
  `noBackupFilesDir/trust.json` (moved once from `filesDir`), one `HandshakeGuard` per
  process. Never in a backup or a device-to-device transfer (`allowBackup=false`,
  `res/xml/data_extraction_rules.xml`, `backup_rules.xml`): a copied key would give two
  phones one identity. The device id (`Prefs`) is bound to the key: a new key ⇒ a new id
  (peers see a New device, not a changed key). The key loads in `HoppyApp.onCreate` before
  anything reads the id; an unreadable key is retried once, then sessions are refused and
  the home screen says so (never a silent new key).
- Device rows: `Windows · 🔒` (encrypted), `· 🔒 ✓` (verified), `· ⚠ not encrypted` (old v0
  app); TalkBack reads "encrypted / verified / not encrypted" (`PeerAdapter.trusted`, loaded
  off the main thread by `refreshTrustBadges`). A remembered id always gets 🔒.
- Sending (`SendActivity`): the session line under the status (🔒 / ✓ / ⚠ not encrypted);
  for a New/Known device `view_verify.xml` (`ui/VerifyPanel.kt`) covers the list while the
  receiver decides: 4 large emoji (system emoji font, names as contentDescription and
  caption), *They match* (marks verified), *Later*. The 4 emoji are the only verification
  method (owner decision): no numeric form, no QR, no camera. After delivery the screen
  stays until the code is answered.
  `KeyChangedException` → blocking dialog with *Forget device* (nothing was sent);
  `ReceiverBusyException` → "busy, try again in a minute" (never a plaintext retry);
  `UnencryptedException` → "did not answer with encryption, nothing sent".
- Receiving (`ReceiveService`): the offer notification has a session line (🔒 New/Not
  verified + code, ✓ verified, ⚠ not encrypted) and, for unverified encrypted senders, a
  *Verify* action → `VerifyActivity` (not exported; the session stays in memory,
  `PendingVerifications`) with the same panel; verifying refreshes the notification to ✓.
  Accept/Decline and the 60 s default decline are unchanged. The sender's key is pinned only
  when a person accepts (not with *Accept automatically*). Refused senders (changed key,
  plaintext from a device that encrypts) and code-guessing warnings go to the *Security
  warnings* channel (`security`), rate-limited by the core; a changed-key notification opens
  `VerifyActivity` with *Forget device*.

## Links and messages (protocol §8, ADR 0012)
- `:core` `Links.kt`: `LinkDir` (`flipped()`: the opener's `send` is the receiver's `recv`),
  `LinkAi`, the Offer's `link`/`message` (`LinkRules.check` = spec §8.2 validity, same order
  as the Rust core), `Links` (≤ 8 links, one per peer device id, each pinned to the peer's
  key fingerprint, direction stored **from this device's view**, 60 s idle end, listeners)
  and `Inbox` (≤ 256 messages, ≤ 4 MiB; entries filed per channel, spec §8.5:
  `Inbox.take(channel)` consumes one channel's entries, `""` = default; a files offer with a
  `channel` that arrived completely adds a `files` entry with the published names, after the
  Result). `LinkRules.isValidChannel` / the Offer's `channel` (field order sender, files,
  link, channel, message; invalid on open/close, in v0, or malformed). `Local.links` enables §8
  (null: nothing advertised, link/message offers are `invalid_offer`); `DiscoveryNode.links`
  adds `"links":2` (`LinkRules.LINKS_VERSION`; peers count from `links ≥ 1`) to every
  datagram, keeps links alive on announce/query/callback (and accepted sessions on the link),
  ends them on `bye` and after 60 s;
  `CallbackReceiver` adds `"links":2` to the callback hello. Sender:
  `TransferClient.openLink` / `closeLink` / `sendMessage` / `sendToPeer(…, link)` (only to
  peers with `links ≥ 1` and `crypto ≥ 1`, else `LinksUnsupportedException`; `link_unknown`
  forgets the link). Receiver rules in `TransferServer` via `ReceiveHandler.decideLink` /
  `decideMessage` / `onLinkFiles` / `onMessage`. Tests: `LinksTest` (the `links` vectors,
  table, inbox, sessions over TCP; channel vectors `channel_valid_offers` /
  `channel_invalid_offers`). Interop: `InteropMain link UDP DIR AI [--channel C] [FILE…]` /
  `msg UDP TEXT [--channel C]`; its `receive` accepts links and messages like
  `hoppy receive --yes` and prints `{"event":"inbox","channel":…}` lines (legs KC1–KC3 of
  `tools/interop.sh` check that two channels never mix).
- App: one `Links` per process in `Security.links` (memory only, never persisted: links end
  when the process dies, like a restart). A session from a linked device's id with another
  key is refused (sender: `KeyChangedException`; receiver: declined, `onBlocked`
  `key_changed`); the link stays until its peer closes it, says `bye`, goes silent for 60 s,
  or the user closes it.
- Receiving (`ReceiveService`, needs *Ready to receive*): a link request always asks (also
  with *Accept automatically*) with the usual notification: device, session line (code,
  *Verify*), direction from this phone's view, AI messages mode. Files on a link in our
  direction arrive without a question but still get the *Received files* notification.
  A message without a link, or on a link with AI *ask*, asks with the text and a third
  button *Accetta sempre (fino alla chiusura)* / *Always accept (until closed)* (memory only,
  spec §8.3): on an *ask* link it turns that link's AI mode into *auto* on this phone; without
  a link the device (id + key) goes on `Links.messageAllow` for messages without a link and
  its *ask* link, if any, becomes *auto*. Never for link openings or files, never for another
  key, gone when the process ends or the device is forgotten. Delivered
  messages get a notification on the *Messages* channel (`messages`) with *Copy*
  (`service/MessageReceiver.kt`, not exported: the intent carries only the inbox number;
  the clip is marked sensitive on Android 13+); tap opens the list on home.
- Home: a *Links* card (hidden when empty) lists active links with *Close* (removes it and
  sends `close`, best effort), and the devices allowed by *Always accept* with *Close* (= ask
  again; nothing is sent) and an *N messages* button (newest first, tap copies, *Clear*);
  linked devices show `· 🔗`. Long press on a device, or the menu *Link a device*, opens
  `SendActivity.linkIntent` (link mode; the device is only preselected).
- Sending screen: *🔗 Link a device instead* (or long press) → `LinkUi.askOptions` (files:
  both / only I send / only I receive; AI messages: off / ask / deliver without asking; a hint
  to compare the emoji when the device is not Verified). The open runs like a send, so the
  4 emoji show while the other side decides. Files to a device linked in our direction use
  the link (`Security.links.outgoing`). The phone does not send messages itself and runs no
  MCP server (ADR 0012).

## Updates (in-app, from GitHub Releases)
The APK is distributed from GitHub Releases, not the Play Store; every release is signed
with the same key (docs/release.md), so a new APK installs over the old one in place.
Code: `update/Updater.kt` (Android side), `update/UpdateLogic.kt` (pure: semver, release
JSON, `SHA256SUMS.txt` parsing; unit-tested), `update/InstallReceiver.kt`.
- **Check**: when the home screen starts or comes back to the foreground (`onStart`), at
  most once every 3 h (`UpdateLogic.CHECK_INTERVAL_MS`, `Prefs.updateCheckedAt`), a
  background thread GETs `https://api.github.com/repos/Marketto/hoppy/releases/latest`
  (`HttpURLConnection`, `User-Agent: Hoppy/<versionName>`, 15 s/30 s timeouts). Silent on any
  error; the timestamp is stored only after a complete response, so a failed check
  retries on the next start. Builds whose `versionName` contains `-dev` (local/CI builds)
  never check. A release counts only if its `tag_name` is exactly `[vV]?X.Y.Z` (it is
  used in the download URL) and it carries both `Hoppy-android.apk` and `SHA256SUMS.txt`;
  version and tag are stored together. Pre-releases are never offered (as on Windows).
- **Check now**: *About* dialog → *Check for updates* / *Controlla aggiornamenti*
  (`Updater.checkNow`) ignores the 3 h interval and always answers: «Hoppy è aggiornato
  (x.y.z)» / "Hoppy is up to date (x.y.z)" or the error, in the dialog (live region); when a
  newer release exists the dialog closes and the update banner shows (plus the
  notification, once per version). On `-dev` builds it says that updates are not checked.
  It never downloads by itself.
- **Newer version**: one notification per version on the *Updates* channel (`updates`,
  default importance): "Hoppy <ver> is available — tap to update"; plus a small banner on
  the home screen (peer-row card + `colorOnSurface`, so it inherits the contrast-checked
  pair) with an *Update* button. The banner uses the last seen version and disappears
  once the installed version catches up.
- **Update**: the notification tap (it carries a secret token from private prefs, since
  `MainActivity` is exported) or the banner button. If Hoppy may not install unknown apps
  (`canRequestPackageInstalls()` false) the system page
  `Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES` for our package opens first and the update
  continues when the user comes back with it allowed. Then: `SHA256SUMS.txt` and
  `Hoppy-android.apk` from `releases/download/<tag>/` of the stored tag, so both come
  from the same release (redirects stay on https; no stored tag → error and a new check) into
  `cacheDir/updates/`, progress in a silent notification, SHA-256 compared with the listed
  hash, package name checked, then a `PackageInstaller` session (`createSession` /
  `openWrite` / `commit`) and the file is deleted. `InstallReceiver` gets the status:
  `STATUS_PENDING_USER_ACTION` → starts the system confirmation (`EXTRA_INTENT`) if a
  Hoppy screen is visible, else posts "tap to install"; errors and hash mismatches → an
  error notification and the download is deleted. The system rejects an APK signed with a
  different key.
- Permission: `REQUEST_INSTALL_PACKAGES`. Notifications need the notification permission
  (asked when receiving is turned on); without it the banner still works.

## Platform constraints
- minSdk 29 (MediaStore Downloads without storage permission), targetSdk 35.
- Receiver is a `dataSync` foreground service: Android 15 limits it to ~6 h/day; the
  service stops itself in `onTimeout`. A long-lived receiver will need a different design
  (e.g. on-demand wake via BLE or push) — tracked in the roadmap.
- Discovery needs `CHANGE_WIFI_MULTICAST_STATE` and a held `MulticastLock` (`Node`).
- Notifications permission (Android 13+) is required to ask before receiving; without it
  incoming transfers are declined unless auto-accept is on.
- No camera permission and no camera feature: verification is by emoji only.
- APK size: BouncyCastle (`bcprov-jdk18on`) is packaged unshrunk while R8 is off.
- Newer Android versions are adding local-network permission rules; re-check on each
  targetSdk bump.
- Sending runs inside `SendActivity` in the PoC; leaving the screen keeps the thread alive
  but a service-based sender is planned.
