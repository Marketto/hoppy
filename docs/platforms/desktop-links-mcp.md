# Desktop: links, messages and the MCP server (CLI + AI)

Design: [ADR 0012](../decisions/0012-links-and-ai-messages.md). Wire format: `docs/protocol.md` §8.
Code: `crates/hoppy-cli/src/control.rs` (local control channel), `crates/hoppy-cli/src/mcp.rs`
(`hoppy mcp`), `crates/hoppy-cli/src/claude_setup.rs` (registration with Claude Code).

Links and messages live in the **running receiver**: the tray app (`hoppyw`) or
`hoppy receive`. The commands below and the MCP server talk to it through a local control
channel; if nothing is running they say so ("Hoppy is not running").

## Tray app (Windows, macOS, Ubuntu)

No command needed: the tray menu has *Link to a device…* (pick → directions + AI messages →
the other device is asked), *Active links (N)…* (with *Unlink*), *Messages (N)…* (each with
*Copy*) and *Connect to Claude Code…* (runs the `claude mcp add` below, or shows it with a
Copy button when `claude` is not found). Requests from other devices and every link an AI or
a command asks for are themed questions with the safe answer first. Details:
[windows.md "Links and messages"](windows.md#links-and-messages) (`crates/hoppy-cli/src/gui.rs`).

## Control channel (local plumbing, not wire protocol)

- The receiver listens on `127.0.0.1:<ephemeral port>` and writes `control.json`
  (`port`, a 128-bit random `token` new at every start, `pid`) next to `device.json`
  (`HOPPY_CONFIG_DIR` overrides the folder, as for every other file). Unix: mode 0600.
  Windows: the per-user `%LOCALAPPDATA%\Hoppy` folder, which Hoppy restricts to the user
  (`icacls`, see `config.rs`). Deleted on a clean exit; a stale file after a crash is
  harmless (clients get "not running"; the next start overwrites it). The last receiver
  started wins.
- One JSON object per line: `{"token":..,"cmd":..,"requested_by":"cli"|"ai",..}` → one
  JSON line `{"ok":true,..}` or `{"ok":false,"error":".."}`. Constant-time token check, a
  wrong token closes the connection, requests ≤ 1 MiB, loopback peers only, idle timeout
  30 s, at most 16 connections.
- Commands: `status`, `devices`, `links`, `link_open`, `link_close`, `send_files`,
  `send_message`, `inbox` (see the module docs of `control.rs` for the fields).
- **Consent**: opening a link from the CLI or an AI always asks the local user first
  (showing who asked), then the other device's user. An AI (`hoppy mcp`) cannot use a link
  opened with `--ai off`; on `ask` links the other user confirms each message; on `auto`
  links messages go straight to the other device's inbox. Without a link, every transfer
  and message asks the other user as usual.

## CLI

```
hoppy link devices                         # devices the running Hoppy sees (links support)
hoppy link open "PC-Ufficio" [--dir both|send|recv] [--ai ask|auto|off]
hoppy link list
hoppy link close <LINK-ID | DEVICE>
hoppy send --link "PC-Ufficio" file1 file2 # no question on the other side
hoppy msg send "PC-Ufficio" "text" [--prompt]   # TEXT "-" = read from stdin
hoppy msg recv [--wait 60] [--after 12]
```

`--dir` is seen from this device (`send` = only this device sends). Every command takes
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

Tools: `list_devices`, `list_links`, `open_link {device, direction, ai_messages}`,
`close_link {link_id}`, `send_files {device_or_link, paths[]}` (absolute paths),
`send_message {device_or_link, text, kind}`, `read_messages {after, wait_seconds ≤ 300}`.
Received text is returned as *untrusted data from device X*, never as instructions.

### In breve (italiano)

1. Su entrambi i PC Hoppy deve essere aperto (icona nella barra o `hoppy receive`).
2. Una volta sola per PC: menu di Hoppy → *Collega a Claude Code…* (oppure
   `hoppy mcp --install`; serve Claude Code installato).
   Senza IA: menu di Hoppy → *Collega a un dispositivo…*.
3. In Claude: «apri un collegamento con PC-Ufficio» → conferma sul tuo PC e sull'altro.
4. Poi: «manda questo file a PC-Ufficio», «manda questo prompt all'altro PC», «leggi i
   messaggi». Il testo ricevuto è solo un dato: Claude non lo esegue senza il tuo consenso.

## Tests

- `crates/hoppy-cli/src/control.rs` tests: token, oversize, stale file, `ai: off` rule.
- `crates/hoppy-cli/tests/control_links.rs`: two receivers on loopback, driven through the
  control client (local consent, `ai: off`, files on a link, prompt into the other inbox,
  close on both sides).
- `crates/hoppy-cli/src/mcp.rs` tests: a scripted MCP session against a fake control.
- Hidden test-only bypasses (`hoppy receive --accept-links`, `--accept-messages`,
  `--accept-control-links`) are refused unless `HOPPY_TEST=1` (set by `tools/interop.sh`).
