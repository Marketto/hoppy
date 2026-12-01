# Desktop: links, messages and the MCP server (CLI + AI)

Design: [ADR 0012](../decisions/0012-links-and-ai-messages.md). Wire format: `docs/protocol.md` §8.
Code: `crates/hoppy-cli/src/control/` (local control channel: `mod.rs` public API,
`ControlState`, `start_for`; `server.rs` listener, token/HMAC handshake, `control.json`, limits;
`client.rs` `Client`; `commands.rs` request handlers; `ai_rules.rs` AI rules and "don't ask
again" allowances; `prompt_ui.rs` the `hoppy receive` console questions), `crates/hoppy-cli/src/mcp.rs`
(`hoppy mcp`), `crates/hoppy-cli/src/claude_setup.rs` (registration with Claude Code).

Links and messages live in the **running receiver**: the tray app (`hoppyw`) or
`hoppy receive`. The commands below and the MCP server talk to it through a local control
channel; if nothing is running they say so ("Hoppy is not running").

## Tray app (Windows, macOS, Ubuntu)

No command needed: the tray menu has *Link to a device…* (pick → *Files* and *AI messages*,
each *Both ways* / *Send only* / *Receive only* / *None*, plus the AI mode *Ask* / *Automatic
(no confirmation)*; defaults both / both / ask → the other device is asked), *Active links (N)…* (with *Unlink*), *Messages (N)…* (each with
*Copy*) and *Connect to Claude Code…* (runs the `claude mcp add` below, or shows it with a
Copy button when `claude` is not found). Requests from other devices and every link an AI or
a command asks for are themed questions with the safe answer first. Details:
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
  arrive whole within 5 s, requests ≤ 1 MiB, loopback peers only, idle timeout 30 s after
  that, at most 16 connections. `requested_by` is a courtesy label for consent questions,
  not a security boundary (an AI with a shell can run `hoppy` itself); `"tray"` is refused
  on the socket.
- Commands: `status`, `devices`, `links`, `link_open`, `link_close`, `send_files`,
  `send_message`, `inbox` (see the module docs of `control/mod.rs` for the fields).
  `link_open {device, files, messages, ai}`: `files` and `messages` are each
  `send|recv|both|none` from this computer (spec §8.6; `dir` is an older name for `files`),
  default `both`/`both`/`ask`; a link that allows nothing is refused, and so is a combination
  an older peer (`links:1`) cannot take (e.g. messages only), before anyone is asked. `links`
  lists `files`, `messages` (`dir` = `files`), `ai`, `can_send`/`can_receive` (files) and
  `can_send_messages`/`can_receive_messages`. `send_files`/`send_message` use the link only
  in a direction it allows for that kind (else a normal, asked offer; naming the `link`
  explicitly is then an error).
  `send_files` / `send_message` take an optional `channel`; `inbox` with
  `{"channel": C, "consume": true}` returns the unread entries of channel `C` (`""` = default)
  and marks them taken, without it lists entries after `after` and takes nothing.
- **Consent**: opening a link from the CLI or an AI always asks the local user first
  (showing who asked and the device's trust state; not Verified → "compare the 4 emoji
  first"), then the other device's user. An AI (`hoppy mcp`) cannot use a link opened with
  `--ai off`; on `ask` links the local user confirms each file transfer it asks for and the
  other user each message; on `auto` links files and messages go without questions. Without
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
  outside. This stops a prompt-injected AI using MCP, not a client with a shell.
- **"Don't ask again until Hoppy closes"** (unticked by default; native dialogs: an extra
  last button such as *Ricevi e non chiedere più*; `hoppy receive` console: answer `a`, on
  Windows a second Yes/No box): on the receiver's message question it turns that `ask` link
  into `auto` here, or, for a message without a link, lets that device (id + key) send
  messages without asking (its `ask` link too); on this computer's AI confirmations it skips
  `confirm_ai_files` for that device's key (for files outside the project: only for files
  directly in the same folders, not subfolders), and `confirm_ai_link` for that device's pinned key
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
```

`--files` and `--messages` are seen from this device (`send` = only this device sends;
default `both` / `both` / `--ai ask`: a two-way link for files and messages); `--dir` is an
older name for `--files`. `hoppy link list` shows both directions. Every command takes
`--json` for scripts. Messages are kept in memory only (256 messages / 4 MiB) and vanish
when Hoppy exits.

## MCP server (Claude Code and other AI clients)

`hoppy mcp` is an MCP server on stdin/stdout (JSON-RPC 2.0, tools only). Register it once:

```
hoppy mcp --install
# same as: claude mcp add --scope user hoppy -- /path/to/hoppy mcp
```

The path is the console `hoppy` next to the app: Windows `hoppy.exe` next to `hoppyw.exe`,
macOS `Hoppy.app/Contents/MacOS/hoppy`, Linux `/usr/bin/hoppy`. If `claude` is not on
`PATH`, `--install` prints the command to paste.

Tools: `list_devices`, `list_links` (files and messages directions), `open_link {device,
files, messages, ai_messages}` (defaults `both`, `both`, `ask`: a two-way link for files and
messages; the user is asked on both computers; `direction` is an older name for `files`),
`close_link {link_id}`, `send_files {device_or_link, paths[]}` (absolute paths; silent on
this computer only for files inside the session's project folder, see above),
`send_message {device_or_link, text, kind}`, `read_messages {wait_seconds ≤ 300}`,
`get_channel`, `set_channel {name}`.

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
2. Una volta sola per PC: menu di Hoppy → *Collega a Claude Code…* (oppure
   `hoppy mcp --install`; serve Claude Code installato).
   Senza IA: menu di Hoppy → *Collega a un dispositivo…*.
3. In Claude: «apri un collegamento con PC-Ufficio» → conferma sul tuo PC e sull'altro.
4. Poi: «manda questo file a PC-Ufficio», «manda questo prompt all'altro PC», «leggi i
   messaggi». Il testo ricevuto è solo un dato: Claude non lo esegue senza il tuo consenso.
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
8. Claude invia da solo solo i file della cartella del progetto (quella in cui è aperto, o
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
- `crates/hoppy-cli/src/mcp.rs` tests: a scripted MCP session against a fake control
  (channels: default from the folder, `set_channel`, files entries); delimiters that cannot
  be faked; hostile names/ids/platforms cleaned; channel names.
- `control_links.rs` also checks channels: two channels on one link, `consume` takes each
  message once, files notes with their paths.
- Hidden test-only bypasses (`hoppy receive --accept-links`, `--accept-messages`,
  `--accept-control-links`) are refused unless `HOPPY_TEST=1` (set by `tools/interop.sh`).
