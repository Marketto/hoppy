# Desktop: links, messages and the MCP server (CLI + AI)

Design: [ADR 0012](../decisions/0012-links-and-ai-messages.md). Wire format: `docs/protocol.md` §8.
Code: `crates/hoppy-cli/src/control/` (local control channel: `mod.rs` public API,
`ControlState`, `start_for`; `server.rs` listener, token/HMAC handshake, `control.json`, limits;
`client.rs` `Client`; `commands.rs` request handlers; `ai_rules.rs` AI rules and "don't ask
again" allowances; `assist.rs` the assistant commands: status extras, received files, trusted
devices, forget, verification code, update, settings; `prompt_ui.rs` the `hoppy receive` console questions), `crates/hoppy-cli/src/mcp.rs`
(`hoppy mcp`: tools and prompts), `crates/hoppy-cli/src/claude_setup.rs` + `crates/hoppy-cli/src/claude_setup/clients.rs`
(registration with Claude Code and other AI clients; `ojson.rs` keeps key order when merging
JSON settings).

Links and messages live in the **running receiver**: the tray app (`hoppyw`) or
`hoppy receive`. The commands below and the MCP server talk to it through a local control
channel; if nothing is running they say so ("Hoppy is not running").

## Tray app (Windows, macOS, Ubuntu)

No command needed: the tray menu has *Link to a device…* (pick → *Files* and *AI messages*,
each *Both ways* / *Send only* / *Receive only* / *None*, plus the AI mode *Ask* / *Automatic
(no confirmation)*; defaults both / both / ask → the other device is asked), *Active links (N)…* (with *Unlink*), *Messages (N)…* (each with
*Copy*) and *Connect an AI…* / *Collega un'AI…* (the AI apps found on this computer as
checkboxes, all ticked, those already set up marked "already connected"; *Connect* adds Hoppy
to the ticked ones, then a summary line per app, with the first failure's snippet in a Copy
box; no app found: Claude Code's `claude mcp add` below, or that command with a Copy button
when `claude` is not found). Requests from other devices, every link an AI or a command asks
for, forgetting a device and the 4-emoji comparison an AI asks for are themed questions with
the safe answer first; theme and sound changed by an AI apply at once (home window too). Details:
[windows.md "Links and messages"](windows.md#links-and-messages) (`crates/hoppy-cli/src/gui/links_ui.rs`).

## Control channel (local plumbing, not wire protocol)

- The receiver listens on `127.0.0.1:<ephemeral port>` and writes `control.json`
  (`port`, a 128-bit random `token` new at every start, `pid`) next to `device.json`
  (`HOPPY_CONFIG_DIR` overrides the folder, as for every other file). Unix: mode 0600.
  Windows: the per-user `%LOCALAPPDATA%\Hoppy` folder, which Hoppy restricts to the user
  (`icacls`, see `config.rs`). Deleted on a clean exit. A stale file after a crash names a
  port another local program could take: clients check that `pid` is still alive, and first
  send `{"hello":"<nonce hex>"}`; the receiver answers `{"ok":true,"proof":..}` =
  hex(HMAC-SHA256(token, `hoppy-control-server-proof\0` + nonce)) and the client sends
  nothing else (no token, no paths, no text) unless the proof matches; otherwise "not
  running". The next start overwrites the file. The last receiver started wins.
- One JSON object per line: `{"token":..,"cmd":..,"requested_by":"cli"|"ai",..}` → one
  JSON line `{"ok":true,..}` or `{"ok":false,"error":".."}`. Constant-time token check, a
  wrong token closes the connection, the first request (after an optional `hello`) must
  arrive whole within 5 s, requests ≤ 6 MiB + 4 KiB (room for a 1 MiB `send_text` even if every byte is escaped as `\u00XX`), loopback peers only, idle timeout 30 s after
  that, at most 16 connections. `requested_by` is a courtesy label for consent questions,
  not a security boundary (an AI with a shell can run `hoppy` itself); `"tray"` is refused
  on the socket.
- Commands: `status`, `devices`, `links`, `link_open`, `link_close`, `send_files`,
  `send_text`, `send_message`, `inbox`, and for AI assistants `received`, `trusted`, `forget`,
  `verify_code`, `update`, `settings`, `settings_set` (see the module docs of `control/mod.rs`
  for the fields). `status` also gives `receive_dir`, `encryption` and `update` (the UI's last
  check, `ControlUi::update_status`, or the channel's own recent one; never a network call).
  `link_open {device, files, messages, ai}`: `files` and `messages` are each
  `send|recv|both|none` from this computer (spec §8.6; `dir` is an older name for `files`),
  default `both`/`both`/`ask`; a link that allows nothing is refused, and so is a combination
  an older peer (`links:1`) cannot take (e.g. messages only), before anyone is asked. `links`
  lists `files`, `messages` (`dir` = `files`), `ai`, `can_send`/`can_receive` (files) and
  `can_send_messages`/`can_receive_messages`. `send_files`/`send_message` use the link only
  in a direction it allows for that kind (else a normal, asked offer; naming the `link`
  explicitly is then an error).
  `send_text {to|device|link, text, name?, channel?}` turns the text into one file
  (`crates/hoppy-cli/src/textfile.rs`: ≤ 1 MiB UTF-8 written as given, name through the §4
  sanitizer + `.txt` when it has no extension, default `nota-`/`note-YYYY-MM-DD-HHMM.txt`, a
  private temporary folder deleted after the send) and sends it exactly like `send_files`
  (answer: `name` as saved, `bytes`). No wire change: the other device asks as for any file.
  `send_files` / `send_text` / `send_message` take an optional `channel`; `inbox` with
  `{"channel": C, "consume": true}` returns the unread entries of channel `C` (`""` = default)
  and marks them taken, without it lists entries after `after` and takes nothing.
- **Consent**: opening a link from the CLI or an AI always asks the local user first
  (showing who asked and the device's trust state; not Verified → "compare the 4 emoji
  first"), then the other device's user. An AI (`hoppy mcp`) cannot use a link opened with
  `--ai off`; on `ask` links the local user confirms each file transfer it asks for (a text
  sent as a file too: one row "name (N bytes, text)") and the other user each message; on `auto` links files and messages go without questions. Without
  a link, every transfer and message asks the other user as usual, and an AI may send only
  to trusted devices (Known/Verified, or with an open link).
- **AI files outside the project** (owner decision, ADR 0012): `hoppy mcp` sends its
  project folder (`HOPPY_PROJECT_ROOT`, else the folder it was started in, canonical) as
  `project_root` with each `send_files`. The receiver resolves every path (symlinks, `..`)
  and sends those canonical paths; it skips the local question only when **every** file is
  inside the project folder (and the link rules above allow it). Any file outside it, on
  any link or none, is confirmed here first, listing the outside files (tray: "An AI wants
  to send files from outside its project…"; `hoppy receive`: the console question). No
  `project_root` (older client), or one that is `/`, the home folder or above it, or inside a
  hidden folder (`.ssh`, `.config`, …) or `AppData`/`Keychains`/`Credentials` = every file is
  outside. This stops a prompt-injected AI using MCP, not a client with a shell. A text an
  AI sends with `send_text` is its own content, not a file from disk: no project check. On
  an `auto` link it is sent like `send_message` (the content comes from the AI: that is what
  `auto` means); on an `ask` link this computer asks first (one row "name (N bytes, text)").
- **"Don't ask again until Hoppy closes"** (unticked by default; native dialogs: an extra
  last button such as *Ricevi e non chiedere più*; `hoppy receive` console: answer `a`, on
  Windows a second Yes/No box): on the receiver's message question it turns that `ask` link
  into `auto` here, or, for a message without a link, lets that device (id + key) send
  messages without asking (its `ask` link too); on this computer's AI confirmations it skips
  `confirm_ai_files` for that device's key (for files outside the project: only for files
  directly in the same folders, not subfolders; texts from `send_text` are a separate
  allowance, so silencing one never silences the other), and `confirm_ai_link` for that device's pinned key
  with the same options: files direction, messages direction and AI mode (no box for a never-seen device; it covers whoever asks on this
  computer, AI or `hoppy link`). Memory only: a restart, forgetting
  the device, or *Ask again* in *Active links* asks again; a changed key never matches; link
  openings from other devices are always asked (spec §8.3). `hoppy link devices` / MCP
  `list_devices` / `status` show such devices (`messages_auto`).
- **Device names** come from unauthenticated datagrams: a trusted device wins over an
  unknown device with the same name, two trusted namesakes need the id, and an AI must give
  a new device by its exact id.

## CLI

```
hoppy link devices                         # devices the running Hoppy sees (links support)
hoppy link open "PC-Ufficio" [--files both|send|recv|none] [--messages both|send|recv|none] [--ai ask|auto|off]
hoppy link list
hoppy link close <LINK-ID | DEVICE>
hoppy send --link "PC-Ufficio" file1 file2 # no question on the other side
hoppy msg send "PC-Ufficio" "text" [--prompt] [--channel NAME]   # TEXT "-" = read from stdin
hoppy msg recv [--wait 60] [--after 12]    # every message, nothing taken
hoppy msg recv --channel NAME [--wait 60]  # unread messages of NAME, taken (one reader each)
hoppy send --to "PC-Ufficio" --channel NAME file1   # or --link …: noted in NAME on the other side
hoppy send --text "testo" [--name nota.txt] --to "PC-Ufficio"   # the text as a file; TEXT "-" = stdin
hoppy send --text - --link "PC-Ufficio" [--channel NAME] < appunti.md   # through the running Hoppy
```

`hoppy send --text` writes the text (exactly as given, stdin too: the last newline stays) to
a private temporary file and sends it like a file (the other side asks as usual); `--name` is
cleaned like the receiver does and gets `.txt` without an extension (default
`note-YYYY-MM-DD-HHMM.txt`, `nota-…` on an Italian system). With `--to` alone it sends
directly like `hoppy send FILE`; with `--link` or `--channel` it goes through the running
Hoppy (`send_text`). The tray has the same as *Send text…* (a page of the send window).

`--files` and `--messages` are seen from this device (`send` = only this device sends;
default `both` / `both` / `--ai ask`: a two-way link for files and messages); `--dir` is an
older name for `--files`. `hoppy link list` shows both directions. Every command takes
`--json` for scripts. Messages are kept in memory only (256 messages / 4 MiB) and vanish
when Hoppy exits.

## MCP server (Claude Code and other AI clients)

`hoppy mcp` is an MCP server on stdin/stdout (JSON-RPC 2.0, tools and prompts). The MCP
registry description is [`server.json`](../../server.json) at the repository root.

### Use Hoppy from any AI (setup)

Once per computer, with Hoppy installed:

```
hoppy mcp --install                      # lists the AI clients found here (and the files it
                                         #   would change), then asks [y/N]; terminal only
hoppy mcp --install cursor vscode        # or name them: claude-code, claude-desktop, cursor,
                                         #   vscode, codex, gemini, windsurf, all-detected
hoppy mcp --uninstall                    # removes only Hoppy's entry (same names)
hoppy mcp --print-config                 # the JSON snippet for any other client
```

A bare `--install` without a terminal (a script, a pipe) changes nothing and fails: scripts
name the clients or say `all-detected`. A client counts as found when its settings folder
exists or its program is on `PATH`. Claude Code goes through `claude mcp add --scope user hoppy
-- <hoppy> mcp` (if `claude` is missing, the command to paste is printed); an existing entry is
replaced, and `--uninstall` removes it, only when `claude mcp get hoppy` shows Hoppy's (user
scope, stdio, command `hoppy`/`hoppy.exe`, args `mcp`), else it is reported as not Hoppy's and
left alone. The others are files, merged safely: other servers and keys stay in their order
(JSON numbers keep their exact text); a JSON file with comments or a different server called
`hoppy` (Hoppy's = command `hoppy`/`hoppy.exe` with args exactly `["mcp"]`, in JSON and TOML)
is left alone, the snippet to paste printed instead. Codex's `config.toml` is edited with
`toml_edit`: comments, quoting and layout stay, `[mcp_servers.hoppy]` is added (or its
`command` updated in place, sub-tables such as `.env` kept) and removed with its own
sub-tables only; `mcp_servers` written inline or as dotted keys, Hoppy's entry inline (install),
or invalid TOML are refused, and the result is parsed again and refused unless it holds
exactly Hoppy's entry. The original is copied once to `<file>.bak-hoppy`; a symlinked file
(stow, chezmoi) is followed: the real file is replaced and the link kept (a dangling link is
refused); the new file is created next to the real one with no access for others (unix: the
original's mode, 0600 for a new file, never the umask default), given the original's
permissions and renamed over it; nothing is written when Hoppy is already there. `<hoppy>` is always the absolute path of the
console `hoppy` next to the app: Windows `hoppy.exe` next to `hoppyw.exe`, macOS
`Hoppy.app/Contents/MacOS/hoppy`, Linux `/usr/bin/hoppy`.

| Client | File (Linux · macOS · Windows) | Snippet |
| --- | --- | --- |
| Claude Code | (its CLI) | `claude mcp add --scope user hoppy -- /usr/bin/hoppy mcp` |
| Claude Desktop | `~/.config/Claude/claude_desktop_config.json` · `~/Library/Application Support/Claude/claude_desktop_config.json` · `%APPDATA%\Claude\claude_desktop_config.json` | `"mcpServers": {"hoppy": {"command": "/usr/bin/hoppy", "args": ["mcp"]}}` |
| Cursor | `~/.cursor/mcp.json` (all) | as Claude Desktop |
| VS Code | `~/.config/Code/User/mcp.json` · `~/Library/Application Support/Code/User/mcp.json` · `%APPDATA%\Code\User\mcp.json` | `"servers": {"hoppy": {"type": "stdio", "command": "/usr/bin/hoppy", "args": ["mcp"]}}` |
| Codex CLI | `$CODEX_HOME/config.toml`, default `~/.codex/config.toml` | `[mcp_servers.hoppy]` `command = '/usr/bin/hoppy'` `args = ["mcp"]` |
| Gemini CLI | `~/.gemini/settings.json` | as Claude Desktop |
| Windsurf | `~/.codeium/windsurf/mcp_config.json` | as Claude Desktop |

Any other MCP client: a stdio server with command = the absolute path of `hoppy`, args
`["mcp"]` (`hoppy mcp --print-config`). Hoppy must be running (tray or `hoppy receive`).

The tray's *Connect an AI…* (*Collega un'AI…*) uses the same API: `claude_setup::detect_clients`
→ a themed checkbox list (`sendui::dialog` `Page::AiClients`; native fallback: all or
nothing) → `install(&[Client])` on a worker → a themed summary of `Outcome::line` (with
`manual_snippet` of the first failure to copy). Nothing detected → `setup_claude_code` (the
`claude mcp add` command to paste, with Copy, when `claude` is missing).

### Tools

`list_devices`, `list_links` (files and messages directions), `open_link {device,
files, messages, ai_messages}` (defaults `both`, `both`, `ask`: a two-way link for files and
messages; the user is asked on both computers; `direction` is an older name for `files`),
`close_link {link_id}`, `send_files {device_or_link, paths[]}` (absolute paths; silent on
this computer only for files inside the session's project folder, see above),
`send_text {device_or_link, file_name?, text, channel?}` ("send text as a file the other
device saves": ≤ 1 MiB, the session's channel unless one is given; same rules as `send_files`
but no project check, and on an `ask` link the local user confirms it),
`send_message {device_or_link, text, kind}`, `read_messages {wait_seconds ≤ 300}`,
`get_channel`, `set_channel {name}`, and:

- `status`: version, device, receiving on/off, encryption, receive folder, update (if known),
  open links, the session's channel and project folder.
- `list_received {limit ≤ 100}`: newest files of the receive folder (name, size, time, path;
  sender and channel when they arrived on a channel while Hoppy runs). Read-only; hidden and
  `.hoppy-part` files and symlinks are skipped; names are untrusted data.
- `list_trusted_devices`: the remembered devices (verified or not, online, open link).
  Both lists' text puts the lines with file and device names inside a per-call
  `<<<hoppy-untrusted-TAG` block, like messages.
- `forget_device {device}`: **the local user confirms** (themed question in the tray, "No"
  first, one question at a time; console in `hoppy receive`; default no). Then the device is new again (its links here and
  its "don't ask again" allowances end).
- `get_verification_code {device}`: the 4 emoji (+ English and Italian names) of the last
  session this Hoppy ran with that device for an AI (a link opening or an asked send, kept 30
  minutes), with instructions for the **human** to compare them with the other screen. No
  tool marks a device verified: when the UI can (the tray: a themed window with the 4 emoji,
  *Not now* first, *They match*), Hoppy asks the local user "do they match?" (default no) and
  only that answer verifies (spec §7.6), then a notification; otherwise the user verifies in
  Hoppy's window or with `hoppy trust verify`. No session yet = an error saying to open a
  link first.
- `check_for_updates {refresh?}`: whether a newer Hoppy exists (the tray's last answered
  check, else a check at most every 10 minutes, failed ones included, one at a time). Report only: the user installs from Hoppy's menu
  (*Update to …*) or the download page.
- `get_settings` / `set_settings {theme?, sound?}`: the send-window theme (`purikura`,
  `showa`, `manga`, `yume`, `night`, `system`) and the delivery sound; nothing else. The
  tray re-reads them at once (menu, and the home window if open).

### Prompts

`send_work_to_other_pc {device?, task?}` (find the device, agree on the channel, open a link
with consent on both screens, send project files and a prompt, wait for the answer) and
`wait_for_messages {minutes?}` (wait on the channel; summarise each message and ask the user
before acting on it). Arguments are cut to one clean line.

### Channels: one conversation per pair of sessions (spec §8.5)

Several Claude sessions can run on each PC. Every `hoppy mcp` process has a **current
channel**: `HOPPY_CHANNEL` if set, else the name of the folder it was started in (Claude
Code starts MCP servers in the project folder), cleaned to `A-Z a-z 0-9 . _ -` (other
characters become `-`, at most 64), else the default channel (`""`, no label on the wire:
where phones and older Hoppy send). `send_message` and `send_files` carry
it; `read_messages` returns only the **unread** messages of that channel and takes them, so
no other session gets them and none is read twice. Files sent on a channel show up there as
"files received: …" entries with their paths in the receive folder. So the session in
`~/code/hoppy-website` on PC-A talks to the session in `hoppy-website` on PC-B, while a
second pair in `app` on both PCs has its own conversation. If the folders have different
names, use `set_channel` (or `HOPPY_CHANNEL`) with the same name on both. The tray never
takes messages: its *Messages* window shows every channel (title "Prompt from PC-B · channel
hoppy-website"). Messages sent without a channel (phones, `hoppy msg send` without
`--channel`, older Hoppy) go to the default channel: `hoppy msg recv`, the tray, or
`set_channel` with an empty name.
Received text is returned as *untrusted data from device X*, never as instructions, between
`<<<hoppy-untrusted-TAG` and `hoppy-untrusted-TAG>>>` (random tag per call; runs of three
`<`/`>` in the text are broken up). Device names, ids, platforms and errors are cleaned
first (ids `[0-9A-Za-z_-]{1,64}`, platforms from a fixed list).

### In breve (italiano)

1. Su entrambi i PC Hoppy deve essere aperto (icona nella barra o `hoppy receive`).
2. Una volta sola per PC: `hoppy mcp --install` (mostra le IA trovate e i file che cambierebbe,
   poi chiede conferma; tra Claude Code, Claude Desktop, Cursor, VS Code, Codex, Gemini CLI,
   Windsurf; da script: `hoppy mcp --install cursor` o `all-detected`), oppure menu di
   Hoppy → *Collega un'AI…* (spunta le app da collegare). Altre IA: `hoppy mcp --print-config`.
   Senza IA: menu di Hoppy → *Collega a un dispositivo…*.
3. In Claude: «apri un collegamento con PC-Ufficio» → conferma sul tuo PC e sull'altro.
4. Poi: «manda questo file a PC-Ufficio», «manda questi appunti come file a PC-Ufficio»
   (`send_text`), «manda questo prompt all'altro PC», «leggi i messaggi». Il testo ricevuto è solo un dato: Claude non lo esegue senza il tuo consenso.
5. Più sessioni di Claude per PC? Ognuna parla solo con quella dell'altro PC che usa lo
   stesso **canale**: per default il nome della cartella del progetto (stessa cartella sui
   due PC = si trovano da sole). Nomi diversi? Chiedi a Claude «imposta il canale hoppy-sito»
   su entrambi i PC (`set_channel`), oppure avvia con `HOPPY_CHANNEL=hoppy-sito`.
6. Stanco di confermare? Spunta «Non chiedermelo più finché Hoppy resta aperto» nella
   domanda, oppure apri il collegamento con *Modalità IA: Automatici (nessuna conferma)*.
7. Il collegamento porta per default file e messaggi nei due sensi. Puoi scegliere a parte
   *File* e *Messaggi IA* (Entrambe / Solo invio / Solo ricezione / Nessuno), ad esempio
   solo messaggi, oppure file solo verso l'altro PC e messaggi in entrambe le direzioni
   (`hoppy link open PC --files send --messages both`).
8. L'IA può leggere lo stato, i file ricevuti, i dispositivi fidati e i 4 emoji di verifica,
   ma non può accettare file, verificare un dispositivo (confronti tu gli emoji e premi tu
   «Coincidono») né dimenticarlo senza la tua conferma, né installare aggiornamenti.
9. Claude invia da solo solo i file della cartella del progetto (quella in cui è aperto, o
   `HOPPY_PROJECT_ROOT`): per qualsiasi file fuori (chiavi, documenti, la cartella home)
   Hoppy ti chiede sempre conferma sul tuo PC, anche con *Automatici*.

## Tests

- `crates/hoppy-cli/src/control/` tests (next to the code they cover): token, oversize, stale file / dead pid, server
  proof (RFC 4231 HMAC vectors, a fake listener gets nothing), 5 s first-request deadline,
  `tray` refused, `ai: off` / new-device rules, trusted-name resolution, AI files on an `ask`
  link, "until Hoppy closes" bound to the key and options, console answers; AI files outside
  the project folder (`..`, a symlink escaping it, no / `/` root, per-folder "don't ask
  again").
- `crates/hoppy-cli/tests/control_links.rs`: two receivers on loopback, driven through the
  control client (local consent, `ai: off`, files on a link, prompt into the other inbox,
  close on both sides; spec §8.6: files one way + messages both, messages only).
- `send_text`: `textfile.rs` tests (names with slashes, reserved names, emoji, blank =
  default, too long, extension kept, exact bytes, 0700/0600, folder removed, stale folders),
  `control/ai_rules.rs` (an AI's text on `ask` / `auto` links and to a new device),
  `mcp.rs` `send_text_tool`, `main.rs` `send_text_arguments`.
- `crates/hoppy-cli/src/mcp.rs` tests: a scripted MCP session against a fake control
  (channels: default from the folder, `set_channel`, files entries); a second one for the
  assistant tools and prompts (hostile versions, names and ids cleaned, the code rebuilt from
  the emoji table, the user's "no" to forget, limits capped); delimiters that cannot
  be faked; hostile names/ids/platforms cleaned; channel names.
- `control/assist.rs` tests: received files (newest first, hidden/partial/symlinks skipped),
  forget asks and defaults to no, the code is shown and only the human's yes verifies,
  settings change only theme and sound (atomic, other fields kept), update says how to
  install. `claude_setup/clients.rs`: each client's merge (other servers kept, idempotent,
  uninstall removes only ours, comments/foreign `hoppy` refused, backup once, permissions
  kept, symlinks followed, private temp files), Codex TOML (`[mcp_servers] # comment`, quoted
  keys, inline forms, foreign entries with sub-tables untouched, invalid TOML refused),
  `claude mcp get` ownership, detection; `ojson.rs`: exact number text, strict JSON.
  `tests/mcp_install_cli.rs`: a bare `--install` without a terminal writes nothing. `control_links.rs`: the code of a real link session, never
  marked verified; forget refused by default.
- `control_links.rs` also checks channels: two channels on one link, `consume` takes each
  message once, files notes with their paths.
- Hidden test-only bypasses (`hoppy receive --accept-links`, `--accept-messages`,
  `--accept-control-links`) are refused unless `HOPPY_TEST=1` (set by `tools/interop.sh`).
