# 0012. Persistent links between two devices, messages, and an MCP server for AI sessions
Status: Proposed (becomes Accepted after interop is green and a two-PC manual test passed)
Date: 2026-11-30

## Context
The product owner moves work between two PCs with Hoppy, driving it from a Claude session on
each machine, and must confirm every transfer and copy prompts from one session to the other
by hand. Requests:

- persistent links between two devices, one-way or two-way, until closed by hand or until one
  of the two is switched off or restarted;
- Claude (or other AIs) using them on request, also to exchange prompts with an AI session on
  the other machine, behind an extra consent: per message or persistent (both ways).

Constraints: invariant 3 (never auto-accept by default), invariant 7 (encrypt by default, never
with a KeyChanged device), three implementations in lockstep (invariant 1).

## Decision

1. **Links are a v1 extension of the Offer** (spec §8): `link {op: open|close|use, id, dir,
   ai}` and `message {kind, text}`. No new frame or version byte; only inside an encrypted
   session, only toward peers that advertise `"links":1`. Opening asks the user on the
   receiving side (the explicit opt-in that invariant 3 allows); after that, files in an
   allowed direction are accepted without asking. Everything about names, `.hoppy-part` and
   hashes is unchanged.
2. **Bound to the device key, held in memory only.** A link pins the peer's static key; a
   session from the same id with another key is refused like KeyChanged (and does not end the
   link). Links are never written to disk, so a restart, shutdown or app exit ends them; the
   peer drops them after 60 s without a sign of life (announce, query or callback datagram,
   or an accepted session on the link), on `bye`, or on the next `link_unknown`. No
   keep-alive frame is needed: discovery announces every 5 s already are one.
3. **AI consent is a property of the link** (`ai`): `off` (files only), `ask` (each message is
   confirmed on the receiving device; each file transfer an AI asks for is confirmed by the
   local user first), `auto` (persistent, in the link's directions: messages and files go
   without questions). The local user consents when the link is opened from the tray, or, if
   an AI asks to open it, through a local confirmation before anything goes on the wire; that
   confirmation shows the device's trust state and, unless it is Verified, warns to compare the
   4 emoji first (spec §8.4).
4. **Desktop control channel.** The running receiver (`hoppyw` or `hoppy receive`) owns the
   links and the inbox. It listens on `127.0.0.1` (ephemeral port) and writes
   `control.json` `{port, token}` (128-bit random token, file mode 0600 / user-only ACL) next to
   `device.json`; each request is one JSON line carrying the token, constant-time compared. The
   CLI (`hoppy link …`, `hoppy msg …`) and the MCP server are clients of it. It is local
   plumbing, not wire protocol.
5. **MCP server** `hoppy mcp` (stdio, JSON-RPC 2.0, MCP tools only) so Claude Code and other
   MCP clients can use Hoppy: `claude mcp add hoppy -- hoppy mcp`. Tools: `list_devices`,
   `list_links`, `open_link`, `close_link`, `send_files`, `send_message`, `read_messages`
   (optionally waiting). Tool results that carry received text mark it as untrusted data from
   the named device.
6. **Phones** accept, list and close links and show messages (copy to clipboard); they do not
   run MCP. iOS advertises `links` once its FFI exposes them; until then it is simply a peer
   without the capability.

### Desktop implementation notes (points 4–5)
- `crates/hoppy-cli/src/control/`: `control.json` also carries `pid`; each request names who
  asked (`requested_by`: `cli`, `ai`; `tray` only in-process, refused on the socket). A
  `link_open` through the channel always asks the local user first, whoever asked, showing the
  trust state (unless the user ticked "don't ask again until Hoppy closes" for that device's
  key with the same directions and AI mode; see the amendment below). An AI (`requested_by: "ai"`, i.e. `hoppy mcp`) may not use a link opened with
  `ai: off` at all (files or messages), refused locally — nor send a plain offer to a device
  whose only link is `ai: off` (e.g. receive-only); on an `ask` link its file transfers
  need the local user (`ControlUi::confirm_ai_files`); without a link it may send only to a
  trusted device (Known/Verified, or with an open link), which asks the other user as usual.
  Device names come from unauthenticated datagrams: a trusted device wins over an unknown
  namesake (every requester), two trusted namesakes need the id, and an AI must give a new
  device by its exact id. Clients check that `pid` is alive and make the receiver prove it
  knows the token (`hello` nonce → HMAC-SHA256) before sending anything. Wrong token →
  connection closed; the first request must arrive within 5 s; requests ≤ 1 MiB; loopback
  only. How-to: `docs/platforms/desktop-links-mcp.md`.
- `hoppy mcp` cleans every network field before the model sees it (ids `[0-9A-Za-z_-]{1,64}`,
  platforms from a fixed list, names/errors one clean line without `'` or `<<<`/`>>>` runs) and
  wraps received text between `<<<hoppy-untrusted-TAG` … `hoppy-untrusted-TAG>>>` with a random
  per-call tag.
- `hoppy mcp --install` (`crates/hoppy-cli/src/claude_setup.rs`) runs
  `claude mcp add --scope user hoppy -- <hoppy CLI> mcp`, replacing an older entry.
- **Amendment (2026-11, "don't ask again until Hoppy closes").** Repeated AI confirmations
  carry an unticked checkbox (native dialogs: an extra last button; console: `a`), never the
  default. It is kept **in memory only**, bound to the peer's static key, and ends with the
  process. Receiver (spec §8.3): on an `ask` link the link's `ai` becomes `auto` on this
  device only; without a link the device (id + key) goes on an allowlist for messages without
  a link (`hoppy_core::Links::{message_trust, stop_asking}`, `LinkTable::set_ai`,
  `MessageAnswer::AcceptUntilExit`), and its `ask` link becomes `auto`. It never covers link
  openings from other devices or files, `off` links stay `off`, a KeyChanged or other key
  never matches, and forgetting the device (or "Ask again" in the tray's active-links window,
  Android's links card *Close*) asks again. AI side (`control/`, `Consent::YesUntilExit`):
  `confirm_ai_files` for that device's key, and `confirm_ai_link` for that device's pinned key
  with the same options (never for a never-seen device). The "open a link" page keeps `ask`
  as the default and labels `auto` "no confirmation".
- The hidden consent bypasses used by automated tests (`hoppy receive --accept-links`,
  `--accept-messages`, `--accept-control-links`) are refused unless `HOPPY_TEST=1`.

## Consequences
- A transfer on an open link is silent: the tray still notifies, and the link is always visible
  with a Close action. A stolen phone with an open link can push files until the link ends;
  links end on restart and the receiving user chose to open them.
- Prompts crossing machines are a prompt-injection channel. Hoppy only transports text: it never
  executes it, the MCP tool output labels it as coming from another device, and the receiving
  AI's own permission prompts still apply.
- The control token is as sensitive as the user account it lives in; it is regenerated at every
  start and never leaves the machine.
- `requested_by` is a courtesy label, not a security boundary: anything running as the user can
  read the token and claim to be the CLI, and an AI with shell access can run `hoppy link|msg`
  itself (or `hoppy send`). The AI rules protect a user who gives an AI only the MCP tools;
  the remote user's questions (and the local link confirmation) still apply to every caller.
- Older v1 nodes (no `links`) keep working; they are simply not offered links.
- Link lifetime signals are unauthenticated: `bye` and the 60 s silence rule come from
  plaintext discovery datagrams, so anyone on the LAN can end a link early (denial of service).
  Nobody else can use one: every `use`/`close` needs a session with the pinned key, and a
  session claiming the device's id with another key is refused without ending the link.

## Amendment (2026-11-30): channels
Several Claude sessions per PC got each other's messages (one global inbox, every reader saw
everything), so requests were handled twice. Spec §8.5 adds an optional `channel` label on
messages and files offers (`links:2`). The local inbox is per channel and a read consumes the
messages. `hoppy mcp` picks its channel from `HOPPY_CHANNEL`, else the name of the folder
Claude Code runs in (so the two sessions of the same project on two PCs pair up by
themselves), and a `set_channel` tool changes it.


Implementation notes (channels):
- Core (`hoppy_core`): `Offer::channel` (wire order sender, files, link, channel, message),
  `protocol::is_valid_channel`, `LINKS_VERSION = 2` (`Peer::supports_links` still `links ≥ 1`).
  Senders: `send_message(.., link_id, channel, ..)`, `send_files_on_link(.., channel, ..)`,
  `send_files_on_channel` (no link; encrypted, `links ≥ 1` peers). `InboxEntry` has `channel`
  (`""` = default), `kind: InboxKind::{Message(TextKind), Files { names, dir }}` and `taken`;
  `Inbox::take(channel, wait)` hands each entry of a channel to one reader, `since`/`wait_since`
  still list everything (UIs). A files note is added only when every file of an offer with a
  `channel` arrived, after the Result. Python (`tools/hoppy_ref.py`) and Kotlin match it.
- Control channel: `send_files`/`send_message` take `channel`; `inbox {channel, consume: true}`
  takes. CLI: `hoppy msg send|recv --channel`, `hoppy send --to|--link … --channel`.
- `hoppy mcp`: channel = `HOPPY_CHANNEL`, else the cleaned base name of its working folder,
  else the default channel `""`; `read_messages` takes only that channel (no `after` any more); new tools
  `get_channel`, `set_channel` (empty name = the default channel).
- Tray: reads without taking; message balloons and windows add "· channel NAME" for a
  non-default channel; files notes are not shown as messages (the files balloon already is).
- The MCP fallback channel (no `HOPPY_CHANNEL`, no usable folder name) is the default channel
  `""`, not a channel literally named `default`, so messages from phones and older nodes reach it.

## Amendment (2026-11-30): separate directions for files and messages
The product owner wants an AI to request and set up a two-way connection valid for files and
messages, and one-way or two-way connections for files and/or messages. Spec §8.6: `open`
gains `msg` (messages direction, absent = `dir`) and `dir` may be `none`; a link must allow
something. Only toward `links ≥ 2`; a `links:1` peer gets a single `dir`.

Implementation notes:
- Core: `LinkDir::None`, `LinkField::msg` (member order op, id, dir, ai, msg), `Link::msg`
  (this device's view), `Verdict::AskLink { dir, msg, ai }`,
  `ReceiveHandler::link_request(.., dir, msg, ai)`, `open_link_split(.., files, msg, ai, ..)`
  and `link_open_field` (the `links:1` fallback; refuses what it cannot express).
- Control channel / CLI / MCP: `link_open {device, files, messages, ai}`, defaults
  both/both/ask (`dir` = `files`); `hoppy link open DEVICE --files .. --messages .. --ai ..`;
  MCP `open_link {device, files, messages, ai_messages}` — "opens a two-way link for files and
  messages by default". "Don't ask again" for `link_open` matches files, messages and AI mode.
- Tray: the "open a link" page has *Files* and *AI messages* (Both ways / Send only / Receive
  only / None) and *AI mode* (Ask / Automatic); the request page and *Active links* show both
  directions. Python and Kotlin implement the same rules.

## Amendment (2026-11-30): AI file sends outside the project need consent
An AI could send any absolute path (e.g. `~/.ssh/id_ed25519`) with no local question on an
`ai: auto` link, or to a trusted device without a link: a prompt injection in a received
message could make it exfiltrate keys or documents. **Owner decision:** an AI sends files
silently only from its own project.

- `hoppy mcp` knows its project folder: `HOPPY_PROJECT_ROOT`, else the folder it was started
  in (Claude Code starts MCP servers in the project), canonicalized; it sends it as
  `project_root` with each `send_files` request.
- The control channel canonicalizes every path an AI gives (symlinks and `..` resolved) and
  sends the canonical paths. It sends without a local question (still subject to every rule
  above: `ai: off`, `ask` links, trusted devices only) only when **every** file is inside the
  project folder. Otherwise `ControlUi::confirm_ai_files` asks the local user, listing the
  files outside the project (tray: a themed warning; `hoppy receive`: the console question),
  on any link or none. No `project_root` (an older client), a missing folder, `/`, the home
  folder or above it, or a folder with a hidden component (`.ssh`, `.gnupg`, `.aws`,
  `.config`, `.kube`, …) or inside `AppData`, `Keychains` or `Credentials` count as no
  project: every file is outside.
- The "don't ask again until Hoppy closes" box is offered only for a device whose key is known
  and covers that device's key and the folders of the files listed (files directly in them,
  not subfolders); never global, memory only.

Consequences: a hijacked AI session can still send project files (the project's `.env`
included) on an `auto` link, which the user chose; anything else needs a click on this
computer. The project check guards against a prompt-injected AI that only uses the MCP
tools, not against a client with a shell: `requested_by` and `project_root` are a courtesy of
the MCP client, not a security boundary against software that runs as the user (an AI with a
shell can run `hoppy send` itself). Paths are checked when the request arrives; a local program that swaps
folders between the check and the read is outside this threat model.

## Amendment (2026-12-07): more MCP tools, prompts, and setup for many AI clients

Owner request: "make Hoppy easy to drive from any AI, safely".

- New MCP tools, each a control command (`control/assist.rs`, `requested_by: "ai"`): `status`,
  `list_received` (newest files of the receive folder, read-only, names cleaned as untrusted),
  `list_trusted_devices`, `forget_device` (the local user confirms, default no:
  `ControlUi::confirm_forget`), `get_verification_code`, `check_for_updates` (report only:
  the receiver reuses the tray's last check, else checks at most every 10 minutes; installing
  is always the user's, from Hoppy's menu), `get_settings` / `set_settings` (only the theme and
  the delivery sound, written to `device.json` atomically; `ControlUi::settings_changed`).
- **No tool accepts offers or verifies devices.** `get_verification_code` returns the 4 emoji
  of the last session the control channel ran with that device (a link opening or an asked
  offer, so the other screen showed them; kept 30 minutes, dropped on forget), with an
  instruction that the *human* compares them. When the UI can (`ControlUi::confirm_code`;
  `hoppy receive`: the console question, default no), Hoppy asks the local user "do they
  match?" and only that answer marks the device verified (spec §7.6, local only). Invariant 7
  and the SAS commit/reveal are unchanged.
- MCP `prompts` (`send_work_to_other_pc`, `wait_for_messages`) guide an AI through the link /
  channel flow and repeat that received text is untrusted data.
- `hoppy mcp --install|--uninstall [CLIENT…]` (Claude Code through `claude mcp add --scope
  user`; Claude Desktop, Cursor, VS Code, Codex CLI, Gemini CLI and Windsurf through their
  settings files) and `--print-config`. Files are merged, never overwritten: other servers and
  keys (and their order) stay; files with comments, or a `hoppy` entry that is not Hoppy's,
  are refused with the snippet to paste; one backup `<file>.bak-hoppy`; symlinks followed
  (the real file replaced, the link kept); a private temp file (never world-readable) +
  rename with the original permissions (a Gemini `settings.json` may hold an API key); Codex
  TOML through `toml_edit`, re-parsed before writing; Claude Code entries removed or
  replaced only when `claude mcp get` shows Hoppy's. A bare `--install` lists the clients
  and asks on a terminal; scripts name them (or `all-detected`).
  `server.json` (MCP registry format) at the repository root describes the stdio server.
- The tray (all desktops): *Connect an AI…* (*Collega un'AI…*, was *Connect to Claude Code…*)
  lists the detected clients as checkboxes (all ticked), installs into the ticked ones and
  shows a summary; `GuiControlUi` asks the forget and "do they match?" questions as themed
  windows (safe answer first, one question at a time), reports the tray's last update check
  and re-reads `device.json` when an AI changes the theme or sound.

Consequences: an AI can see more (file names in the receive folder, the trust list), never do
more without the human: every state change that matters to security (forget, verified) is a
local question with "no" as the default.

## Amendment (2026-12-13): AI `send_text`

An AI's `send_text` is its own content, not a file from disk: no project-folder check. On an
`auto` link it is sent like `send_message` (that is what `auto` means); on an `ask` link the
local user confirms it, and "don't ask again until Hoppy closes" for texts is a separate
allowance from the one for project files (neither silences the other).
