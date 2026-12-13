//! Local control channel of the running receiver (ADR 0012 §4). Local plumbing, **not** wire
//! protocol: nothing here leaves the machine.
//!
//! The receiver (`hoppyw` or `hoppy receive`) owns the links and the message inbox (spec
//! §8). It listens on `127.0.0.1:<ephemeral>` and writes [`CONTROL_FILE`]
//! `{"port":..,"token":"<32 hex>","pid":..}` next to `device.json` ([`config::state_dir`]),
//! atomically (temp file + rename). On Unix the file is created with mode 0600; on Windows
//! it inherits the user-only ACL that `config::local` puts on the per-user
//! `%LOCALAPPDATA%\Hoppy` folder (`HOPPY_CONFIG_DIR` folders are left as they are). The
//! token is new at every start and the file is deleted when the [`ControlGuard`] drops. A
//! killed process leaves a stale file whose port another local program could take: clients
//! check that `pid` is alive, and before sending anything the receiver must prove it knows
//! the token (`{"hello":"<nonce hex>"}` → `{"ok":true,"proof":hex(HMAC-SHA256(token,
//! "hoppy-control-server-proof\0" + nonce))}`, [`server_proof`]); otherwise "Hoppy is not
//! running". The next start overwrites the file. The last receiver started wins.
//!
//! Protocol: one JSON object per line, `{"token":..,"cmd":..,"requested_by":"cli|ai",..}`,
//! answered by one JSON line, `{"ok":true,..}` or `{"ok":false,"error":".."}`. A wrong token
//! closes the connection; requests over [`MAX_REQUEST`] bytes are refused; only loopback
//! peers are served; the first request must arrive within [`PRE_AUTH_DEADLINE`], then an
//! idle connection is closed after [`READ_TIMEOUT`]. `requested_by` is a courtesy label for
//! consent questions and the AI rules, **not** a security boundary (anything that can read
//! the token can claim any label; an AI with a shell can run `hoppy` itself); `"tray"` is
//! refused on the socket (only in-process callers are the tray).
//!
//! Commands (see [`ControlState::handle`]): `status`, `devices`, `links`,
//! `link_open {device, files: send|recv|both|none, messages: send|recv|both|none (this
//! device's view; spec §8.6; `dir` = alias of `files`; defaults both/both), ai: off|ask|auto
//! (default ask)}`,
//! `link_close {id | device}`, `send_files {to | device | link, paths: [absolute], channel?,
//! project_root?}`,
//! `send_text {to | device | link, text, name?, channel?}` (the text becomes one file,
//! `crate::textfile`: ≤ 1 MiB, name sanitized, `.txt` added, default `nota-…`/`note-…`; then
//! as `send_files`, an AI's text asked here on a non-`auto` link but never checked against
//! the project folder),
//! `send_message {to | device | link, text, kind: text|prompt, channel?}`,
//! `inbox {after, wait_ms ≤ 300000, channel?, consume?}`. A device is an id or a
//! (case-insensitive) name; `to` is a link id or a device. `channel` (spec §8.5): a label of
//! 1–64 `[A-Za-z0-9._-]`, `""`/absent = the default channel. `inbox` with `consume: true`
//! returns the entries of `channel` that no reader took yet and marks them taken (one AI
//! session per channel: `hoppy mcp`, `hoppy msg recv --channel`); without it, it lists the
//! entries after `after` (of `channel` only, when given) and changes nothing (UIs). Entries
//! with `kind: "files"` note files delivered on a channel (`names`, `paths`, empty `text`).
//!
//! For AI clients (`assist.rs`, MCP tools of the same purpose): `received {limit}` (recent
//! files in the receive folder, read-only), `trusted` (the trust store), `forget {device}`
//! (asks the local user, [`ControlUi::confirm_forget`], default no), `verify_code {device}`
//! (the 4 emoji of the last session this channel ran with it; only the **human** can confirm
//! them, [`ControlUi::confirm_code`]: nothing here marks a device verified on its own),
//! `update {refresh?}` (availability only; never downloads), `settings` and `settings_set
//! {theme?, sound?}` (only these harmless preferences in `device.json`).
//!
//! Consent rules: `link_open` from this channel **always** asks the local user first
//! ([`ControlUi::confirm_ai_link`], showing who asked and the trust state); the peer's user
//! is asked too (spec §8.3). For `requested_by: "ai"`: a device name resolves only among
//! trusted devices (Known/Verified, or with an open link; a new device needs its exact id);
//! to a device whose link is `ai: off` everything is refused here (with or without that link,
//! even if it is receive-only); on `ask` files need the local user
//! ([`ControlUi::confirm_ai_files`]) and the peer's user confirms each message; `auto` →
//! delivered; without a link only trusted devices (the peer's user is asked). For every
//! requester a trusted device wins over an unknown namesake. AI file sends carry
//! `project_root` (the `hoppy mcp` session's folder, [`project_root_arg`]): a file whose
//! canonical path (symlinks resolved) is outside it always needs the local user
//! ([`ControlUi::confirm_ai_files`] with [`AiFiles::outside`]), on any link or none, unless
//! they said "don't ask again until Hoppy closes" for that device's key and that folder; no
//! `project_root` = every file is outside.
//!
//! Clients: [`Client`] (the `hoppy link|msg` CLI and `hoppy mcp`).
//!
//! ## Wiring it into a receiver (one call)
//!
//! `hoppy receive` does it in `main.rs`; `hoppyw` (`gui/tray.rs`) does the same where it starts
//! receiving (`tray_mode`), with its own [`ControlUi`] (`GuiControlUi`: a themed dialog
//! instead of the console, balloons for [`ControlUi::link_opened`] / `link_closed`):
//!
//! ```ignore
//! let local = local.with_links(hoppy_core::Links::new());
//! let discovery = Arc::new(start_discovery_links(&local.device, port, &[], DISCOVERY_PORT, true)?);
//! if let Some(links) = local.links() {
//!     links.table.watch(&discovery); // 60 s idle + bye end links (spec §8.4)
//! }
//! // Keep the guard alive as long as the receiver runs; dropping it deletes control.json.
//! let _control = hoppy::control::start_for(discovery.clone(), local.clone(), Arc::new(MyUi))
//!     .map_err(|e| diag::log(&format!("control channel: {e}")))
//!     .ok();
//! ```

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use hoppy_core::protocol::{new_token, tokens_equal};
use hoppy_core::{
    Discovery, Error, InboxEntry, InboxKind, Link, LinkAi, LinkDir, LinkEnd, LinkOpenOutcome,
    LinkSendOutcome, Local, Peer, PeerKey, Progress, Sas, SendOutcome, TextKind, TrustEntry,
    TrustState, close_link, open_link_split, send_files_on_channel, send_files_on_link,
    send_message, send_to_peer,
};
use serde_json::{Value, json};

use crate::{DialogGuard, config, display_name, display_platform};

/// Next to `device.json`.
pub const CONTROL_FILE: &str = "control.json";
/// Longest request line (bytes, newline included): room for a 1 MiB `send_text` even when
/// every byte is a control character escaped as `\u00XX` (6 bytes each), plus the envelope.
pub const MAX_REQUEST: usize = 6 * crate::textfile::MAX_TEXT_BYTES + 4096;
/// `inbox` waits at most this long.
pub const MAX_WAIT_MS: u64 = 300_000;
/// An idle connection (no complete request line) is closed after this.
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Before its token is checked, a connection must send its whole first request (and an
/// optional `hello` before it) within this time.
pub const PRE_AUTH_DEADLINE: Duration = Duration::from_secs(5);
/// Connections served at the same time (each `inbox` wait holds one).
pub const MAX_CONNECTIONS: usize = 16;
/// How long a command waits for a device that is not in the discovery list yet.
const FIND_WAIT: Duration = Duration::from_secs(3);

/// Shown by every client when there is no receiver to talk to.
pub const NOT_RUNNING: &str =
    "Hoppy is not running: start Hoppy (tray) or `hoppy receive`, then try again";

/// The local user's answer to a [`ControlUi`] question.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Consent {
    /// No, closed, timed out, busy (the default).
    #[default]
    No,
    Yes,
    /// Yes, and "don't ask again until Hoppy closes" for this device (bound to its key
    /// fingerprint; for a link opening, also to the same directions and AI mode): kept in
    /// [`ControlState`]'s memory only.
    YesUntilExit,
}

impl Consent {
    pub fn allowed(self) -> bool {
        self != Consent::No
    }
}

impl From<bool> for Consent {
    fn from(yes: bool) -> Self {
        if yes { Consent::Yes } else { Consent::No }
    }
}

/// What the control channel needs from the app's user interface.
pub trait ControlUi: Send + Sync {
    /// ADR 0012 point 3: a program (`requested_by`: `"ai"` for `hoppy mcp`, `"cli"` for
    /// `hoppy link open`) asks to open a link with `device`. Blocking; ask the local user,
    /// showing who asked, the device and `terms` (files and messages directions from this
    /// device's view, spec §8.6, and the AI mode). `trust` /
    /// `fingerprint`: what this device remembers about it (`None` / `""` = never seen); spec
    /// §8.4: anything but [`TrustState::Verified`] SHOULD warn "compare the 4 emoji first".
    /// Offer "don't ask again until Hoppy closes" only when `fingerprint` is not empty (a
    /// [`Consent::YesUntilExit`] for a never-seen device is taken as a plain yes).
    fn confirm_ai_link(
        &self,
        device: &Peer,
        terms: LinkTerms,
        requested_by: &str,
        trust: Option<TrustState>,
        fingerprint: &str,
    ) -> Consent;
    /// ADR 0012: an AI (`requested_by: "ai"`) asks to send files to `device`, and either some
    /// are outside its project folder ([`AiFiles::outside`]) or the link's AI mode is `ask`.
    /// Blocking; ask the local user, listing the files outside the project first. Offer "don't
    /// ask again until Hoppy closes" only when [`AiFiles::can_remember`]. Default: no.
    fn confirm_ai_files(&self, _device: &Peer, _ask: &AiFiles) -> Consent {
        Consent::No
    }
    /// Something worth a notification (a link opened or closed through this channel).
    fn notify(&self, _text: &str) {}
    /// A link opened through this channel (default: [`Self::notify`] with an English line;
    /// the tray words it in its own language).
    fn link_opened(&self, link: &Link) {
        self.notify(&format!(
            "🔗 Link {} opened with {} ({})",
            link.id,
            display_name(&link.peer_name),
            describe_link(LinkTerms::of(link))
        ));
    }
    /// A link closed through this channel (default: [`Self::notify`]).
    fn link_closed(&self, link: &Link) {
        self.notify(&format!(
            "🔗 Link with {} closed",
            display_name(&link.peer_name)
        ));
    }
    /// Where received files go (`received`); `None` = [`crate::default_receive_dir`].
    fn receive_dir(&self) -> Option<PathBuf> {
        None
    }
    /// The app's last update check (the tray's), if any. `None`: the `update` command checks
    /// itself (at most once an hour).
    fn update_status(&self) -> Option<UpdateStatus> {
        None
    }
    /// A program (`requested_by`) asks to forget the remembered device `id` (`entry`).
    /// Blocking; ask the local user, the safe answer first. Default: no.
    fn confirm_forget(&self, _id: &str, _entry: &TrustEntry, _requested_by: &str) -> Consent {
        Consent::No
    }
    /// [`Self::confirm_code`] is implemented (else the AI is told how the user verifies).
    fn can_confirm_code(&self) -> bool {
        false
    }
    /// Spec §7.6: show the 4 emoji of a session with `device` and ask the **local user** whether
    /// the other screen shows the same ("They match" → verified, locally). Blocking, called on
    /// its own thread. Default: no.
    fn confirm_code(&self, _device: &PeerKey, _sas: &Sas) -> Consent {
        Consent::No
    }
    /// After a "They match" of [`Self::confirm_code`]: `name` (already cleaned) is verified,
    /// or saving that failed (`Err`: why). Default: [`Self::notify`] in English; the tray words
    /// it in its own language.
    fn code_verified(&self, name: &str, result: Result<(), String>) {
        self.notify(&match result {
            Ok(()) => format!("✓ {name} is verified"),
            Err(e) => format!("{name} was not verified: {e}"),
        });
    }
    /// `device.json` changed through this channel (theme, sound): reload it if cached.
    fn settings_changed(&self) {}
}

/// An update check's answer ([`ControlUi::update_status`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateStatus {
    /// The newer version available; `None` = up to date.
    pub latest: Option<String>,
    /// When it was checked (Unix seconds).
    pub checked_unix: u64,
}

/// What [`ControlUi::confirm_ai_files`] asks about. Paths are canonical (symlinks resolved).
#[derive(Debug, Clone, Copy)]
pub struct AiFiles<'a> {
    /// Every file of the request.
    pub paths: &'a [PathBuf],
    /// Those outside [`Self::project`] (all of them without a project): the reason to ask,
    /// whatever the link says. Empty = asked only because the link's AI mode is `ask`.
    pub outside: &'a [PathBuf],
    /// The AI session's project folder (`None`: the client gave none, or an unusable one).
    pub project: Option<&'a Path>,
    /// The AI mode of the link the files go on; `None` = no link (the other user is asked
    /// too).
    pub link_ai: Option<LinkAi>,
    /// The device's key is known: "don't ask again until Hoppy closes" may be offered (for
    /// this device and the folders of [`Self::outside`]).
    pub can_remember: bool,
}

/// `\\?\C:\x` (Windows canonical paths) shown as `C:\x`; other paths unchanged.
pub fn shown_path(p: &Path) -> String {
    crate::claude_setup::plain_path(p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// "an AI assistant" / "a command" for consent questions.
pub fn requester_label(requested_by: &str) -> &'static str {
    match requested_by {
        "ai" => "An AI assistant (through `hoppy mcp`)",
        "tray" => "This app",
        _ => "A command (`hoppy link open`)",
    }
}

/// What a link allows, from this device's view (spec §8.6): the direction of files, the
/// direction of messages and what happens to messages (`ai`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkTerms {
    pub files: LinkDir,
    pub messages: LinkDir,
    pub ai: LinkAi,
}

impl LinkTerms {
    /// What `hoppy link open`, `open_link` (MCP) and the tray propose: files and messages
    /// both ways, each message confirmed by the receiving user.
    pub const DEFAULT: Self = Self {
        files: LinkDir::Both,
        messages: LinkDir::Both,
        ai: LinkAi::Ask,
    };

    pub fn of(link: &Link) -> Self {
        Self {
            files: link.dir,
            messages: link.msg,
            ai: link.ai,
        }
    }

    /// Messages can travel at all (a direction other than `none`, and `ai` not `off`).
    pub fn has_messages(self) -> bool {
        self.messages != LinkDir::None && self.ai != LinkAi::Off
    }
}

/// "both ways" / "only from this device" / … for one direction seen from this device.
pub fn way_words(dir: LinkDir) -> &'static str {
    match dir {
        LinkDir::SendOnly => "only from this device",
        LinkDir::RecvOnly => "only to this device",
        LinkDir::Both => "both ways",
        LinkDir::None => "none",
    }
}

/// One line describing what a link lets each side do, from this device's view.
pub fn describe_link(t: LinkTerms) -> String {
    let files = match t.files {
        LinkDir::None => "no files".to_string(),
        d => format!("files {} without a question per file", way_words(d)),
    };
    let messages = if !t.has_messages() {
        "no messages".to_string()
    } else {
        let how = match t.ai {
            LinkAi::Auto => "delivered without asking",
            _ => "each confirmed by the receiving user",
        };
        format!("messages {}, {how}", way_words(t.messages))
    };
    format!("{files}; {messages}")
}

/// A direction argument (`send`, `recv`, `both`, `none`) of a request.
fn dir_arg(req: &Value, key: &str) -> Result<Option<LinkDir>> {
    match &req[key] {
        Value::Null => Ok(None),
        Value::String(s) => LinkDir::parse(s.trim())
            .map(Some)
            .with_context(|| format!("\"{key}\" is send, recv, both or none")),
        _ => bail!("\"{key}\" is send, recv, both or none"),
    }
}

/// The terms of a `link_open` request: `files` (alias `dir`), `messages`, `ai`; defaults
/// [`LinkTerms::DEFAULT`]. A link must allow files or messages.
pub fn link_terms_arg(req: &Value) -> Result<LinkTerms> {
    let files = match dir_arg(req, "files")? {
        Some(d) => d,
        None => dir_arg(req, "dir")?.unwrap_or(LinkDir::Both),
    };
    let messages = dir_arg(req, "messages")?.unwrap_or(LinkDir::Both);
    let ai = match req["ai"].as_str() {
        None => LinkAi::Ask,
        Some(s) => LinkAi::parse(s.trim()).context("\"ai\" is off, ask or auto")?,
    };
    let terms = LinkTerms {
        files,
        messages,
        ai,
    };
    if files == LinkDir::None && !terms.has_messages() {
        bail!(
            "a link must allow files or messages (files none needs messages other than none, \
             and ai not off)"
        );
    }
    Ok(terms)
}

/// Everything the control channel acts on.
pub struct ControlState {
    pub discovery: Arc<Discovery>,
    /// Must have links ([`Local::with_links`]).
    pub local: Local,
    pub ui: Arc<dyn ControlUi>,
    /// What the local user said "don't ask again until Hoppy closes" to (memory only).
    allowed: Allowances,
    /// The last verification code seen per device id, from sessions this channel ran.
    codes: std::sync::Mutex<std::collections::HashMap<String, SeenCode>>,
    /// The `update` command's own last check attempt (when the UI has none): its time and
    /// answer, or the error (failed attempts count too, see [`assist::UPDATE_MIN_GAP`]).
    update_cache: std::sync::Mutex<Option<(Instant, Result<UpdateStatus, String>)>>,
    /// An `update` check is on the network now (one at a time).
    update_busy: AtomicBool,
    /// Folder of `device.json` (`None` = [`config::state_dir`]; tests use a temp folder).
    state_dir: Option<PathBuf>,
    /// A [`ControlUi::confirm_code`] question is open.
    code_asking: Arc<AtomicBool>,
}

impl ControlState {
    /// `local` must have links.
    pub fn new(
        discovery: Arc<Discovery>,
        local: Local,
        ui: Arc<dyn ControlUi>,
    ) -> io::Result<Self> {
        if local.links().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the control channel needs a Local with links",
            ));
        }
        Ok(Self {
            discovery,
            local,
            ui,
            allowed: Allowances::default(),
            codes: Default::default(),
            update_cache: Default::default(),
            update_busy: AtomicBool::new(false),
            state_dir: None,
            code_asking: Arc::default(),
        })
    }

    /// Settings live in `dir` instead of [`config::state_dir`] (tests).
    pub fn with_state_dir(mut self, dir: PathBuf) -> Self {
        self.state_dir = Some(dir);
        self
    }

    fn links(&self) -> &hoppy_core::Links {
        self.local.links().expect("checked in new")
    }
}

/// Starts the control channel for a receiver: [`ControlState`] + [`serve`]. `local` must
/// have links. Keep the guard for as long as the receiver runs.
pub fn start_for(
    discovery: Arc<Discovery>,
    local: Local,
    ui: Arc<dyn ControlUi>,
) -> io::Result<ControlGuard> {
    serve(Arc::new(ControlState::new(discovery, local, ui)?))
}

// One file per area; each starts with `use super::*`, and the glob imports below keep every
// `crate::control::NAME` path working.
mod ai_rules;
mod assist;
mod client;
mod commands;
mod prompt_ui;
mod server;
#[cfg(test)]
mod test_util;

pub use ai_rules::*;
pub use assist::*;
pub use client::*;
pub use commands::*;
pub use prompt_ui::*;
pub use server::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// `link_open` terms (spec §8.6): `files` (alias `dir`), `messages`, `ai`; defaults
    /// both/both/ask; a link that allows nothing is refused.
    #[test]
    fn link_terms_from_requests() {
        let t = |v: Value| link_terms_arg(&v);
        assert_eq!(t(json!({})).unwrap(), LinkTerms::DEFAULT);
        let got = t(json!({"files": "none", "messages": "both", "ai": "auto"})).unwrap();
        assert_eq!(
            (got.files, got.messages, got.ai),
            (LinkDir::None, LinkDir::Both, LinkAi::Auto)
        );
        assert_eq!(t(json!({"dir": "send"})).unwrap().files, LinkDir::SendOnly);
        assert_eq!(
            t(json!({"dir": "send", "files": "recv"})).unwrap().files,
            LinkDir::RecvOnly,
            "files wins over its alias"
        );
        for bad in [
            json!({"files": "none", "messages": "none"}),
            json!({"files": "none", "ai": "off"}),
            json!({"files": "sideways"}),
            json!({"messages": 3}),
            json!({"ai": "maybe"}),
        ] {
            assert!(t(bad.clone()).is_err(), "{bad}");
        }
        assert_eq!(
            describe_link(LinkTerms::DEFAULT),
            "files both ways without a question per file; messages both ways, each confirmed by \
             the receiving user"
        );
        let one_way = LinkTerms {
            files: LinkDir::SendOnly,
            messages: LinkDir::None,
            ai: LinkAi::Auto,
        };
        assert_eq!(
            describe_link(one_way),
            "files only from this device without a question per file; no messages"
        );
    }
}
