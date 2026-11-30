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
//! `send_message {to | device | link, text, kind: text|prompt, channel?}`,
//! `inbox {after, wait_ms ≤ 300000, channel?, consume?}`. A device is an id or a
//! (case-insensitive) name; `to` is a link id or a device. `channel` (spec §8.5): a label of
//! 1–64 `[A-Za-z0-9._-]`, `""`/absent = the default channel. `inbox` with `consume: true`
//! returns the entries of `channel` that no reader took yet and marks them taken (one AI
//! session per channel: `hoppy mcp`, `hoppy msg recv --channel`); without it, it lists the
//! entries after `after` (of `channel` only, when given) and changes nothing (UIs). Entries
//! with `kind: "files"` note files delivered on a channel (`names`, `paths`, empty `text`).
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
    LinkSendOutcome, Local, Peer, Progress, SendOutcome, TextKind, TrustState, close_link,
    open_link_split, send_files_on_channel, send_files_on_link, send_message, send_to_peer,
};
use serde_json::{Value, json};

use crate::{DialogGuard, config, display_name, display_platform};

/// Next to `device.json`.
pub const CONTROL_FILE: &str = "control.json";
/// Longest request line (bytes, newline included).
pub const MAX_REQUEST: usize = 1 << 20;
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

/// The `hoppy receive` [`ControlUi`]: the same console/dialog question as the receiver's
/// other questions, one at a time (`asking` is shared with the receive handler).
pub struct PromptUi {
    /// Tests only (`hoppy receive --accept-control-links`): answer yes without asking.
    pub auto_yes: bool,
    pub asking: Arc<AtomicBool>,
}

/// The trust line of a consent question, and the §8.4 warning when not verified.
pub fn trust_note(trust: Option<TrustState>, fingerprint: &str) -> String {
    let key: String = fingerprint
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    let key = if key.is_empty() {
        String::new()
    } else {
        format!(" (key {key}…)")
    };
    match trust {
        Some(TrustState::Verified) => format!("Security: verified device{key}."),
        Some(TrustState::Known) => format!(
            "Security: seen before, NOT verified{key}.\n⚠ Not verified: compare the 4 emoji \
             first (send it a file and check that both screens show the same 4 emoji)."
        ),
        Some(TrustState::KeyChanged) => {
            "Security: ⚠ its security key CHANGED: someone may be pretending to be it.".into()
        }
        Some(TrustState::New) | None => "Security: NEW device, never seen.\n⚠ Not verified: \
             compare the 4 emoji first (send it a file and check that both screens show the \
             same 4 emoji)."
            .into(),
    }
}

impl PromptUi {
    /// `remember`: also offer "don't ask again until Hoppy closes" (`scope` says for what).
    fn ask(&self, title: &str, body: &str, remember: Option<&str>) -> Consent {
        if self.auto_yes {
            println!("\n{body}\n→ allowed automatically (--accept-control-links)");
            return Consent::Yes;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ refused: another question is waiting for an answer");
            return Consent::No;
        };
        match remember {
            None => crate::platform::ask_accept(title, body).into(),
            Some(scope) => match crate::platform::ask_accept_remember(title, body, scope) {
                (false, _) => Consent::No,
                (true, false) => Consent::Yes,
                (true, true) => Consent::YesUntilExit,
            },
        }
    }
}

impl ControlUi for PromptUi {
    fn confirm_ai_link(
        &self,
        device: &Peer,
        terms: LinkTerms,
        requested_by: &str,
        trust: Option<TrustState>,
        fingerprint: &str,
    ) -> Consent {
        let body = format!(
            "{} asks to open a link with {} ({}): {}.\n{}\nThe other device will be asked too.",
            requester_label(requested_by),
            display_name(&device.device.name),
            display_platform(&device.device.platform),
            describe_link(terms),
            trust_note(trust, fingerprint),
        );
        let remember = (!fingerprint.is_empty()).then_some(
            "Don't ask again until Hoppy closes for links with this device with these same \
             options?",
        );
        self.ask("Hoppy — open a link?", &body, remember)
    }

    fn confirm_ai_files(&self, device: &Peer, ask: &AiFiles) -> Consent {
        let list = |body: &mut String, paths: &[PathBuf]| {
            for p in paths.iter().take(20) {
                body.push_str(&format!("\n  {}", crate::display_text(&shown_path(p), 200)));
            }
            if paths.len() > 20 {
                body.push_str(&format!("\n  … and {} more", paths.len() - 20));
            }
        };
        let via = match ask.link_ai {
            Some(ai) => format!("on a link with AI messages '{}'", ai.as_str()),
            None => "(its user will be asked too)".to_owned(),
        };
        let mut body = format!(
            "{} asks to send {} file(s) to {} {via}.",
            requester_label("ai"),
            ask.paths.len(),
            display_name(&device.device.name),
        );
        if !ask.outside.is_empty() {
            let project = match ask.project {
                Some(p) => format!(
                    "its project folder {}",
                    crate::display_text(&shown_path(p), 200)
                ),
                None => "a project folder (it gave none)".to_owned(),
            };
            body.push_str(&format!(
                "\n⚠ {} of them are OUTSIDE {project}: check that you want to share them:",
                ask.outside.len()
            ));
            list(&mut body, ask.outside);
            let inside = ask.paths.len() - ask.outside.len();
            if inside > 0 {
                body.push_str(&format!("\n  (+ {inside} from the project folder)"));
            }
        } else {
            body.push_str("\nFiles:");
            list(&mut body, ask.paths);
        }
        let remember = match (ask.can_remember, ask.outside.is_empty()) {
            (false, _) => None,
            (true, true) => Some(
                "Don't ask again until Hoppy closes for files the AI sends to this device on \
                 links?",
            ),
            (true, false) => Some(
                "Don't ask again until Hoppy closes for files the AI sends to this device from \
                 these same folders?",
            ),
        };
        self.ask("Hoppy — send files for an AI?", &body, remember)
    }

    fn notify(&self, text: &str) {
        println!("{text}");
    }
}

/// Everything the control channel acts on.
pub struct ControlState {
    pub discovery: Arc<Discovery>,
    /// Must have links ([`Local::with_links`]).
    pub local: Local,
    pub ui: Arc<dyn ControlUi>,
    /// What the local user said "don't ask again until Hoppy closes" to (memory only).
    allowed: Allowances,
}

/// A question the local user stopped ([`Consent::YesUntilExit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allow {
    /// `link_open` with exactly these options (files, messages and AI mode).
    Link(LinkTerms),
    /// AI `send_files` on an `ask` link (files inside the AI's project folder).
    Files,
    /// AI `send_files` of files directly in this folder (canonical; not its subfolders)
    /// outside the AI's project folder.
    Folder(PathBuf),
}

/// `(what, device id, key fingerprint)` the local user allowed until this process exits.
/// Memory only; an empty id or fingerprint never matches, so a device whose key is not known
/// (or changed: the session would refuse it anyway) is always asked.
#[derive(Debug, Default)]
pub struct Allowances(std::sync::Mutex<Vec<(Allow, String, String)>>);

impl Allowances {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(Allow, String, String)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn allow(&self, what: Allow, id: &str, fingerprint: &str) {
        if id.is_empty() || fingerprint.is_empty() {
            return;
        }
        let mut st = self.lock();
        if !st
            .iter()
            .any(|(w, i, f)| *w == what && i == id && f == fingerprint)
        {
            st.push((what, id.to_owned(), fingerprint.to_owned()));
        }
    }

    pub fn allows(&self, what: &Allow, id: &str, fingerprint: &str) -> bool {
        !id.is_empty()
            && !fingerprint.is_empty()
            && self
                .lock()
                .iter()
                .any(|(w, i, f)| w == what && i == id && f == fingerprint)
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

/// Binds `127.0.0.1:0`, writes [`CONTROL_FILE`] in [`config::state_dir`], serves until the
/// guard drops.
pub fn serve(state: Arc<ControlState>) -> io::Result<ControlGuard> {
    let dir = config::state_dir().map_err(|e| io::Error::other(format!("{e:#}")))?;
    serve_at(state, &dir.join(CONTROL_FILE))
}

/// [`serve`] with an explicit control file (tests).
pub fn serve_at(state: Arc<ControlState>, file: &Path) -> io::Result<ControlGuard> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let token = new_token();
    write_control_file(file, port, &token)?;
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    {
        let (stop, token) = (stop.clone(), token.clone());
        thread::Builder::new()
            .name("hoppy-control".into())
            .spawn(move || accept_loop(listener, state, token, stop, active))?;
    }
    Ok(ControlGuard {
        file: file.to_path_buf(),
        port,
        token,
        stop,
    })
}

/// Keeps the control channel open; dropping it stops accepting and deletes the file (if it
/// is still ours).
#[derive(Debug)]
pub struct ControlGuard {
    file: PathBuf,
    port: u16,
    token: String,
    stop: Arc<AtomicBool>,
}

impl ControlGuard {
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn file(&self) -> &Path {
        &self.file
    }
}

impl Drop for ControlGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(200),
        );
        if read_control_file(&self.file).is_ok_and(|(_, t, _)| t == self.token) {
            let _ = fs::remove_file(&self.file);
        }
    }
}

fn write_control_file(file: &Path, port: u16, token: &str) -> io::Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let body = json!({"port": port, "token": token, "pid": std::process::id()}).to_string();
    let tmp = dir.join(format!(
        ".{CONTROL_FILE}.{}.{}.tmp",
        std::process::id(),
        &new_token()[..8]
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let written = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, file));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// `(port, token, pid)` from a control file.
fn read_control_file(file: &Path) -> io::Result<(u16, String, u32)> {
    let v: Value = serde_json::from_slice(&fs::read(file)?)?;
    let port = v["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0);
    let token = v["token"].as_str().filter(|t| !t.is_empty());
    let pid = v["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p != 0);
    match (port, token, pid) {
        (Some(p), Some(t), Some(pid)) => Ok((p, t.to_string(), pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "damaged control file",
        )),
    }
}

fn accept_loop(
    listener: TcpListener,
    state: Arc<ControlState>,
    token: String,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
) {
    for conn in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = conn else { continue };
        if !stream.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
            continue;
        }
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = reply(&mut stream, &err("busy: too many control connections"));
            continue;
        }
        let (state, token, counter) = (state.clone(), token.clone(), active.clone());
        let spawned = thread::Builder::new()
            .name("hoppy-control-conn".into())
            .spawn(move || {
                let _ = serve_connection(stream, &state, &token);
                counter.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // The closure (and its counter decrement) never ran.
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn reply(stream: &mut TcpStream, v: &Value) -> io::Result<()> {
    let mut line = v.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

fn err(msg: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": msg.to_string()})
}

/// HMAC-SHA256 (RFC 2104) over `sha2`, for the server proof of the `hello` handshake.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |b: u8| k.map(|x| x ^ b);
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the receiver answers to `{"hello": nonce}`: proof that it knows the token, so a
/// client never sends a request (paths, texts, the token) to whatever process took a stale
/// port. Bound to this purpose so it is never a valid token or request.
pub fn server_proof(token: &str, nonce: &str) -> String {
    let mut msg = b"hoppy-control-server-proof\0".to_vec();
    msg.extend_from_slice(nonce.as_bytes());
    hex(&hmac_sha256(token.as_bytes(), &msg))
}

/// A `hello` nonce: 32..=128 hex characters.
fn valid_nonce(n: &str) -> bool {
    (32..=128).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One request line (newline included), at most `MAX_REQUEST + 1` bytes kept. With a
/// `deadline`, the whole line must arrive before it (each read waits only for what is left),
/// else `TimedOut`; without one, each read waits [`READ_TIMEOUT`]. `Ok(empty)` = EOF.
fn read_request_line(
    reader: &mut BufReader<TcpStream>,
    deadline: Option<Instant>,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let timeout = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "first request too slow",
                    ));
                }
                left
            }
            None => READ_TIMEOUT,
        };
        reader.get_ref().set_read_timeout(Some(timeout))?;
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(line);
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        let room = (MAX_REQUEST + 1).saturating_sub(line.len());
        line.extend_from_slice(&buf[..take.min(room)]);
        reader.consume(take);
        if done || line.len() > MAX_REQUEST {
            return Ok(line);
        }
    }
}

/// Requests on one connection, one line each, until EOF, an error or a bad token. Before
/// the first valid token the whole exchange (an optional `hello`, then the first request)
/// must arrive within [`PRE_AUTH_DEADLINE`].
fn serve_connection(stream: TcpStream, state: &ControlState, token: &str) -> io::Result<()> {
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let pre_auth = Instant::now() + PRE_AUTH_DEADLINE;
    let mut authenticated = false;
    let mut said_hello = false;
    loop {
        let line = read_request_line(&mut reader, (!authenticated).then_some(pre_auth))?;
        if line.is_empty() {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return reply(&mut out, &err("request too large"));
        }
        let req: Value = match serde_json::from_slice(&line) {
            Ok(v @ Value::Object(_)) => v,
            _ => return reply(&mut out, &err("invalid request: one JSON object per line")),
        };
        if !authenticated && !said_hello && req.get("token").is_none() {
            match req["hello"].as_str() {
                Some(nonce) if valid_nonce(nonce) => {
                    said_hello = true;
                    reply(
                        &mut out,
                        &json!({"ok": true, "proof": server_proof(token, nonce)}),
                    )?;
                    continue;
                }
                Some(_) => return reply(&mut out, &err("invalid hello")),
                None => {}
            }
        }
        let given = req["token"].as_str().unwrap_or("");
        if !tokens_equal(given, token) {
            return reply(&mut out, &err("bad token"));
        }
        authenticated = true;
        // Only in-process callers are the tray; the label is a courtesy, not a boundary.
        if req["requested_by"] == "tray" {
            reply(
                &mut out,
                &err("requested_by \"tray\" is reserved to the app itself"),
            )?;
            continue;
        }
        reply(&mut out, &state.handle(&req))?;
    }
}

/// Who asked (`requested_by`), for consent and the `ai: off` rule. Unknown values count as
/// `"cli"`.
fn requested_by(req: &Value) -> &str {
    match req["requested_by"].as_str() {
        Some(r @ ("ai" | "tray" | "cli")) => r,
        _ => "cli",
    }
}

fn str_arg<'a>(req: &'a Value, key: &str) -> Result<&'a str> {
    req[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing \"{key}\""))
}

fn unix(t: std::time::SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// JSON view of a link (directions from this device): `files` (also as `dir`, older clients)
/// and `messages` (spec §8.6); `can_send`/`can_receive` are about files,
/// `can_send_messages`/`can_receive_messages` about messages (`ai` `off` = neither).
pub fn link_json(l: &Link) -> Value {
    let messages_on = l.ai != LinkAi::Off;
    json!({
        "id": l.id,
        "device_id": l.peer_id,
        "device_name": l.peer_name,
        "files": l.dir.as_str(),
        "messages": l.msg.as_str(),
        "dir": l.dir.as_str(),
        "ai": l.ai.as_str(),
        "summary": describe_link(LinkTerms::of(l)),
        "can_send": l.dir.can_send(),
        "can_receive": l.dir.can_receive(),
        "can_send_messages": messages_on && l.msg.can_send(),
        "can_receive_messages": messages_on && l.msg.can_receive(),
        "opened_by_me": l.opened_by_me,
        "created_unix": l.created_unix,
        "fingerprint": l.peer_fingerprint(),
    })
}

/// JSON view of an inbox entry (text as received: untrusted, not sanitized). `channel`:
/// `""` = default. A files note (`kind: "files"`) adds `names` (published, already cleaned
/// by spec §4) and `paths` (where they are on this computer).
pub fn message_json(e: &InboxEntry) -> Value {
    let mut v = json!({
        "seq": e.seq,
        "from_id": e.from_id,
        "from_name": e.from_name,
        "link_id": e.link_id,
        "channel": e.channel,
        "kind": e.kind.as_str(),
        "text": e.text,
        "received_unix": unix(e.received),
    });
    if let InboxKind::Files { names, dir } = &e.kind {
        v["names"] = json!(names);
        v["paths"] = json!(
            names
                .iter()
                .map(|n| dir.join(n).to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        );
    }
    v
}

/// The optional `channel` of a request (spec §8.5): `None` = default.
pub fn channel_arg(req: &Value) -> Result<Option<String>> {
    match &req["channel"] {
        Value::Null => Ok(None),
        Value::String(c) if c.is_empty() => Ok(None),
        Value::String(c) if hoppy_core::protocol::is_valid_channel(c) => Ok(Some(c.clone())),
        _ => bail!(
            "\"channel\" is 1 to {} characters among A-Z a-z 0-9 . _ -",
            hoppy_core::protocol::MAX_CHANNEL_LEN
        ),
    }
}

/// The AI session's project folder from a request (`project_root`, sent by `hoppy mcp`),
/// canonical. `None` when absent, not an existing folder, the root of a drive, the user's
/// home folder or one above it, or inside a hidden or secrets folder ([`is_secret_dir`]):
/// such a "project" would cover keys and personal files, so every file then counts as
/// outside the project. This guards against a prompt-injected AI using MCP, not against a
/// local client with a shell (ADR 0012).
pub fn project_root_arg(req: &Value) -> Option<PathBuf> {
    let raw = req["project_root"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    let root = fs::canonicalize(raw).ok().filter(|r| r.is_dir())?;
    root.parent()?;
    if let Some(home) = dirs::home_dir().and_then(|h| fs::canonicalize(h).ok())
        && home.starts_with(&root)
    {
        return None;
    }
    if is_secret_dir(&root) {
        return None;
    }
    Some(root)
}

/// Folders a project root may not be in: any hidden component (`.ssh`, `.gnupg`, `.aws`,
/// `.config`, `.kube`, …) or a well-known credentials folder (`AppData` with
/// `%APPDATA%\Microsoft\Credentials`, macOS `Library/Keychains`), ASCII case-insensitive.
fn is_secret_dir(path: &Path) -> bool {
    const SECRET: [&str; 3] = ["AppData", "Keychains", "Credentials"];
    path.components().any(|c| match c {
        std::path::Component::Normal(name) => {
            let name = name.to_string_lossy();
            name.starts_with('.') || SECRET.iter().any(|s| s.eq_ignore_ascii_case(&name))
        }
        _ => false,
    })
}

/// Where a send goes: a peer, and the link to use (if any).
struct Target {
    peer: Peer,
    link: Option<Link>,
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
        })
    }

    fn links(&self) -> &hoppy_core::Links {
        self.local.links().expect("checked in new")
    }

    /// Answers one request (the token was checked already).
    pub fn handle(&self, req: &Value) -> Value {
        let cmd = req["cmd"].as_str().unwrap_or("");
        let result = match cmd {
            "status" => Ok(self.status()),
            "devices" => Ok(self.devices()),
            "links" => Ok(
                json!({"links": self.links().table.list().iter().map(link_json).collect::<Vec<_>>()}),
            ),
            "link_open" => self.link_open(req),
            "link_close" => self.link_close(req),
            "send_files" => self.send_files(req),
            "send_message" => self.send_message(req),
            "inbox" => self.inbox(req),
            "" => Err(anyhow!("missing \"cmd\"")),
            other => Err(anyhow!("unknown command {other:?}")),
        };
        match result {
            Ok(Value::Object(mut map)) => {
                map.insert("ok".into(), Value::Bool(true));
                Value::Object(map)
            }
            Ok(other) => json!({"ok": true, "result": other}),
            Err(e) => err(format!("{e:#}")),
        }
    }

    fn status(&self) -> Value {
        let d = &self.local.device;
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "device": {"id": d.id, "name": d.name, "platform": d.platform},
            "fingerprint": self.local.fingerprint(),
            "receiving": self.discovery.transfer_port() != 0,
            "links": self.links().table.list().len(),
            "inbox_last_seq": self.links().inbox.last_seq(),
            // Devices whose messages without a link arrive here without asking until this
            // process exits (the local user's "don't ask again"; memory only).
            "messages_auto": self.links().message_trust.ids(),
        })
    }

    fn device_json(&self, p: &Peer) -> Value {
        let entry = self.local.trust.get(&p.device.id);
        let trust = match &entry {
            None => "new",
            Some(e) if e.verified => "verified",
            Some(_) => "known",
        };
        let link = self.links().table.for_peer(&p.device.id);
        json!({
            "id": p.device.id,
            "name": p.device.name,
            "platform": p.device.platform,
            "addr": p.addr.to_string(),
            "trust": trust,
            "verified": entry.as_ref().is_some_and(|e| e.verified),
            "encrypted": p.crypto.unwrap_or(0) >= 1,
            "links": p.supports_links(),
            "link_id": link.map(|l| l.id),
            "messages_auto": self.links().message_trust.ids().contains(&p.device.id),
        })
    }

    fn devices(&self) -> Value {
        let list: Vec<Value> = self
            .discovery
            .peers()
            .iter()
            .filter(|p| !p.device.id.is_empty() && p.device.id != self.local.device.id)
            .map(|p| self.device_json(p))
            .collect();
        json!({"devices": list})
    }

    /// What this device remembers about `id`: `(None, "")` = never seen. A discovered peer
    /// has not proven its key yet, so this is the pinned entry for its id (a session with
    /// another key is refused as KeyChanged before anything is sent).
    fn trust_of(&self, id: &str) -> (Option<TrustState>, String) {
        match self.local.trust.get(id) {
            None => (None, String::new()),
            Some(e) => (
                Some(if e.verified {
                    TrustState::Verified
                } else {
                    TrustState::Known
                }),
                e.fingerprint,
            ),
        }
    }

    /// Known/Verified in the trust store, or with an open link (whose key is pinned).
    fn is_trusted(&self, id: &str) -> bool {
        !id.is_empty()
            && (self.local.trust.get(id).is_some() || self.links().table.for_peer(id).is_some())
    }

    /// A discovered device by exact id, or by (case-insensitive) name; waits up to
    /// [`FIND_WAIT`] for it to show up. Names come from unauthenticated datagrams, so a
    /// trusted device ([`Self::is_trusted`]) wins over unknown namesakes (for every
    /// requester), two trusted namesakes need the id, and an AI (`by == "ai"`) never gets a
    /// new device by name: it must give the exact id.
    fn find_peer(&self, wanted: &str, by: &str) -> Result<Peer> {
        let w = wanted.to_lowercase();
        let deadline = Instant::now() + FIND_WAIT;
        let mut refreshed = false;
        loop {
            let peers = self.discovery.peers();
            if let Some(p) = peers
                .iter()
                .find(|p| !p.device.id.is_empty() && p.device.id == wanted)
            {
                return Ok(p.clone());
            }
            let (trusted, unknown): (Vec<&Peer>, Vec<&Peer>) = peers
                .iter()
                .filter(|p| !p.device.id.is_empty() && p.device.name.to_lowercase() == w)
                .partition(|p| self.is_trusted(&p.device.id));
            match trusted.len() {
                1 => return Ok(trusted[0].clone()),
                0 => {}
                _ => bail!(
                    "several known devices are called {:?}: use the id (see `hoppy link \
                     devices`)",
                    display_name(wanted)
                ),
            }
            if by != "ai" {
                match unknown.len() {
                    1 => return Ok(unknown[0].clone()),
                    0 => {}
                    _ => bail!(
                        "several devices are called {:?}: use the id (see `hoppy link devices`)",
                        display_name(wanted)
                    ),
                }
            }
            if Instant::now() >= deadline {
                if !unknown.is_empty() {
                    bail!(
                        "{:?} is a new device (never used from this computer): an AI may address \
                         it only by its exact id (see list_devices), and the user should verify \
                         it first",
                        display_name(wanted)
                    );
                }
                bail!(
                    "no nearby device called {:?} (is Hoppy open there, on the same network?)",
                    display_name(wanted)
                );
            }
            if !refreshed {
                self.discovery.refresh();
                refreshed = true;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The peer of a known link (it must still be discovered to reach it).
    fn link_peer(&self, link: &Link) -> Result<Peer> {
        self.find_peer(&link.peer_id, "cli").with_context(|| {
            format!(
                "{} is not reachable now (switched off or out of the network?)",
                display_name(&link.peer_name)
            )
        })
    }

    /// `to` (link id or device), or `link`, or `device`.
    fn target(&self, req: &Value) -> Result<Target> {
        let table = &self.links().table;
        if let Some(id) = req["link"].as_str() {
            let link = table
                .get(id)
                .with_context(|| format!("no open link {id} (see `hoppy link list`)"))?;
            return Ok(Target {
                peer: self.link_peer(&link)?,
                link: Some(link),
            });
        }
        let wanted = match req["device"].as_str() {
            Some(d) => d,
            None => str_arg(req, "to").context("missing \"to\" (a device or a link id)")?,
        };
        if let Some(link) = table.get(wanted) {
            return Ok(Target {
                peer: self.link_peer(&link)?,
                link: Some(link),
            });
        }
        let peer = self.find_peer(wanted, requested_by(req))?;
        let link = table.for_peer(&peer.device.id);
        Ok(Target { peer, link })
    }

    fn link_open(&self, req: &Value) -> Result<Value> {
        let by = requested_by(req);
        let device = str_arg(req, "device")?;
        let terms = link_terms_arg(req)?;
        let peer = self.find_peer(device, by)?;
        if !peer.supports_links() {
            bail!(
                "{} does not support links (older Hoppy, or not encrypted)",
                display_name(&peer.device.name)
            );
        }
        // ADR 0012 point 3: never silent, whoever asked, unless the user ticked "don't ask
        // again until Hoppy closes" for this device (same key) and these options (files,
        // messages and AI mode); spec §8.4: show the trust state. A combination an older peer
        // cannot take (spec §8.6) is refused before asking.
        let id = hoppy_core::links::new_link_id();
        hoppy_core::link_open_field(
            &id,
            &display_name(&peer.device.name),
            peer.links,
            terms.files,
            terms.messages,
            terms.ai,
        )
        .map_err(friendly)?;
        let (trust, fingerprint) = self.trust_of(&peer.device.id);
        let what = Allow::Link(terms);
        if !self.allowed.allows(&what, &peer.device.id, &fingerprint) {
            match self
                .ui
                .confirm_ai_link(&peer, terms, by, trust, &fingerprint)
            {
                Consent::No => {
                    bail!("not allowed on this device: the user said no (or did not answer)")
                }
                Consent::Yes => {}
                Consent::YesUntilExit => self.allowed.allow(what, &peer.device.id, &fingerprint),
            }
        }
        let mut code = None;
        let outcome = open_link_split(
            &peer,
            &self.local,
            Some(&self.discovery),
            terms.files,
            terms.messages,
            terms.ai,
            &mut |p| {
                if let Progress::Session(s) = p {
                    code = s.sas.map(|s| s.text);
                }
            },
        )
        .map_err(friendly)?;
        match outcome {
            LinkOpenOutcome::Opened(link) => {
                self.ui.link_opened(&link);
                let mut v = json!({"link": link_json(&link)});
                if let Some(code) = code {
                    v["code"] = Value::String(code);
                }
                Ok(v)
            }
            LinkOpenOutcome::Declined(reason) => bail!(
                "{} declined the link ({})",
                display_name(&peer.device.name),
                peer_reason(reason.as_deref())
            ),
        }
    }

    fn link_close(&self, req: &Value) -> Result<Value> {
        let table = &self.links().table;
        let wanted = match req["id"].as_str() {
            Some(id) => id,
            None => str_arg(req, "device").context("missing \"id\" (a link id or a device)")?,
        };
        let w = wanted.to_lowercase();
        let link = table
            .get(wanted)
            .or_else(|| {
                table
                    .list()
                    .into_iter()
                    .find(|l| l.peer_id == wanted || l.peer_name.to_lowercase() == w)
            })
            .with_context(|| format!("no open link {wanted:?} (see `hoppy link list`)"))?;
        let told = match self.link_peer(&link) {
            Ok(peer) => close_link(
                &link.id,
                &peer,
                &self.local,
                Some(&self.discovery),
                &mut |_| {},
            )
            .is_ok(),
            Err(_) => false,
        };
        // close_link forgets it first; make sure it is gone even if the peer is not around.
        table.remove(&link.id, LinkEnd::Closed);
        self.ui.link_closed(&link);
        Ok(json!({"closed": link.id, "device_name": link.peer_name, "peer_told": told}))
    }

    /// ADR 0012: an AI may not use a link opened with `ai: off`, and without a link it may
    /// send only to a trusted device ([`Self::is_trusted`]; the other user is still asked).
    /// The `off` rule follows the device: a receive-only `ai: off` link is not used to send,
    /// yet it still forbids an AI the plain-offer fallback to that device (the link would
    /// otherwise even make the device count as trusted).
    fn check_ai_allowed(&self, req: &Value, peer: &Peer, link: Option<&Link>) -> Result<()> {
        if requested_by(req) != "ai" {
            return Ok(());
        }
        let device_link = link
            .cloned()
            .or_else(|| self.links().table.for_peer(&peer.device.id));
        if let Some(l) = device_link.filter(|l| l.ai == LinkAi::Off) {
            bail!(
                "the link with {} was opened without AI use (ai: off): ask the user to open a \
                 link that allows it",
                display_name(&l.peer_name)
            );
        }
        match link {
            Some(_) => Ok(()),
            None if self.is_trusted(&peer.device.id) => Ok(()),
            None => bail!(
                "{} is a new device: an AI may send only to devices already used from this \
                 computer, or on an open link (ask the user to open one, or to send something \
                 to it first)",
                display_name(&peer.device.name)
            ),
        }
    }

    /// ADR 0012 (owner decision 2026-11-30): files an AI asks to send. Every path is
    /// canonicalized (symlinks and `..` resolved) and the canonical paths are what is sent, so
    /// a link cannot point elsewhere after the check. The local user is asked when a file is
    /// outside the AI's project folder ([`project_root_arg`]; none given = every file is
    /// outside), unless they said "don't ask again until Hoppy closes" for this device's key
    /// and that file's folder; and, as before, on a link whose AI mode is not `auto`, unless
    /// they said it for this device's key. A device forgotten since then (no longer in the
    /// trust store with that key) is asked again. Returns the paths to send.
    fn confirm_ai_send(
        &self,
        req: &Value,
        peer: &Peer,
        link: Option<&Link>,
        paths: &[PathBuf],
    ) -> Result<Vec<PathBuf>> {
        let project = project_root_arg(req);
        let mut real = Vec::with_capacity(paths.len());
        for p in paths {
            let c =
                fs::canonicalize(p).with_context(|| format!("{} cannot be read", p.display()))?;
            if !c.is_file() {
                bail!("{} is not a file", p.display());
            }
            real.push(c);
        }
        let outside: Vec<PathBuf> = real
            .iter()
            .filter(|p| !project.as_ref().is_some_and(|r| p.starts_with(r)))
            .cloned()
            .collect();
        let mut folders: Vec<PathBuf> = outside
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        folders.sort();
        folders.dedup();
        let (id, fp) = match link {
            Some(l) => (l.peer_id.clone(), l.peer_fingerprint()),
            None => (peer.device.id.clone(), self.trust_of(&peer.device.id).1),
        };
        let known = !fp.is_empty() && self.trust_of(&id).1 == fp;
        let allowed = |what: Allow| known && self.allowed.allows(&what, &id, &fp);
        let ask_link = link.is_some_and(|l| l.ai != LinkAi::Auto);
        let need = (ask_link && !allowed(Allow::Files))
            || folders.iter().any(|f| !allowed(Allow::Folder(f.clone())));
        if need {
            let ask = AiFiles {
                paths: &real,
                outside: &outside,
                project: project.as_deref(),
                link_ai: link.map(|l| l.ai),
                can_remember: known,
            };
            match self.ui.confirm_ai_files(peer, &ask) {
                Consent::No => {
                    bail!("not sent: the user of this computer said no (or did not answer)")
                }
                // Without a known key there is nothing to bind the answer to.
                Consent::Yes | Consent::YesUntilExit if !known => {}
                Consent::Yes => {}
                Consent::YesUntilExit => {
                    if ask_link {
                        self.allowed.allow(Allow::Files, &id, &fp);
                    }
                    for f in folders {
                        self.allowed.allow(Allow::Folder(f), &id, &fp);
                    }
                }
            }
        }
        Ok(real)
    }

    /// The link to send files (`message: false`) or a message on, if it lets this device
    /// send them (spec §8.6; else a normal offer is used).
    fn sending_link(target: &Target, message: bool) -> Option<&Link> {
        target.link.as_ref().filter(|l| {
            if message {
                l.msg.can_send()
            } else {
                l.dir.can_send()
            }
        })
    }

    fn send_files(&self, req: &Value) -> Result<Value> {
        let channel = channel_arg(req)?;
        let raw = req["paths"]
            .as_array()
            .filter(|a| !a.is_empty())
            .context("missing \"paths\" (absolute file paths)")?;
        let mut paths = Vec::new();
        for p in raw {
            let p = PathBuf::from(p.as_str().context("\"paths\" are strings")?);
            if !p.is_absolute() {
                bail!("{} is not an absolute path", p.display());
            }
            if !p.is_file() {
                bail!(
                    "{} is not a file (folders arrive in a later version)",
                    p.display()
                );
            }
            paths.push(p);
        }
        let target = self.target(req)?;
        if let Some(l) = &target.link
            && !l.dir.can_send()
            && req["link"].is_string()
        {
            bail!(
                "link {} does not let this device send files to {} (files: {})",
                l.id,
                display_name(&l.peer_name),
                way_words(l.dir)
            );
        }
        let link = Self::sending_link(&target, false);
        self.check_ai_allowed(req, &target.peer, link)?;
        let name = display_name(&target.peer.device.name);
        if requested_by(req) == "ai" {
            paths = self.confirm_ai_send(req, &target.peer, link, &paths)?;
        }
        match link {
            Some(l) => {
                let out = send_files_on_link(
                    &l.id,
                    &target.peer,
                    &self.local,
                    Some(&self.discovery),
                    channel.as_deref(),
                    &paths,
                    &mut |_| {},
                )
                .map_err(friendly)?;
                link_result(out, &name, &l.id)?;
                Ok(
                    json!({"delivered": true, "via": "link", "link_id": l.id, "device_name": name, "files": paths.len()}),
                )
            }
            None => {
                let d = Some(&*self.discovery);
                let out = match &channel {
                    Some(c) => {
                        send_files_on_channel(c, &target.peer, &self.local, d, &paths, &mut |_| {})
                    }
                    None => send_to_peer(&target.peer, &self.local, d, &paths, &mut |_| {}),
                }
                .map_err(friendly)?;
                if let SendOutcome::Declined(r) = out {
                    bail!("{name} declined ({})", peer_reason(r.as_deref()));
                }
                Ok(
                    json!({"delivered": true, "via": "offer", "device_name": name, "files": paths.len()}),
                )
            }
        }
    }

    fn send_message(&self, req: &Value) -> Result<Value> {
        let text = req["text"].as_str().context("missing \"text\"")?;
        let channel = channel_arg(req)?;
        let kind = match req["kind"].as_str() {
            Some("prompt") => TextKind::Prompt,
            _ => TextKind::Text,
        };
        let target = self.target(req)?;
        let link = Self::sending_link(&target, true);
        if link.is_none()
            && let Some(l) = &target.link
            && req["link"].is_string()
        {
            bail!(
                "link {} does not let this device send messages to {} (messages: {})",
                l.id,
                display_name(&l.peer_name),
                way_words(l.msg)
            );
        }
        self.check_ai_allowed(req, &target.peer, link)?;
        let name = display_name(&target.peer.device.name);
        let out = send_message(
            &target.peer,
            &self.local,
            Some(&self.discovery),
            link.map(|l| l.id.as_str()),
            channel.as_deref(),
            kind,
            text,
            &mut |_| {},
        )
        .map_err(friendly)?;
        let link_id = link.map(|l| l.id.clone()).unwrap_or_default();
        link_result(out, &name, &link_id)?;
        Ok(json!({
            "delivered": true,
            "via": if link.is_some() { "link" } else { "offer" },
            "link_id": link.map(|l| l.id.clone()),
            "device_name": name,
        }))
    }

    fn inbox(&self, req: &Value) -> Result<Value> {
        let inbox = &self.links().inbox;
        let after = req["after"].as_u64().unwrap_or(0);
        let wait = Duration::from_millis(req["wait_ms"].as_u64().unwrap_or(0).min(MAX_WAIT_MS));
        let channel = channel_arg(req)?;
        let found = if req["consume"].as_bool() == Some(true) {
            // One reader per channel (spec §8.5): taken entries go to nobody else.
            inbox.take(channel.as_deref().unwrap_or(""), wait)
        } else if let Some(c) = &channel {
            // A UI view of one channel: nothing is taken.
            let deadline = Instant::now() + wait;
            let mut cursor = after;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let batch = inbox.wait_since(cursor, left);
                cursor = batch.last().map_or(cursor, |e| e.seq);
                let mine: Vec<InboxEntry> = batch.into_iter().filter(|e| &e.channel == c).collect();
                if !mine.is_empty() || Instant::now() >= deadline {
                    break mine;
                }
            }
        } else if !wait.is_zero() {
            inbox.wait_since(after, wait)
        } else {
            inbox.since(after)
        };
        Ok(json!({
            "messages": found.iter().map(message_json).collect::<Vec<_>>(),
            "last_seq": inbox.last_seq(),
        }))
    }
}

fn link_result(out: LinkSendOutcome, name: &str, link_id: &str) -> Result<()> {
    match out {
        LinkSendOutcome::Delivered => Ok(()),
        LinkSendOutcome::Declined(r) => {
            let r = peer_reason(r.as_deref());
            let hint = if r == "link_direction" {
                ": the link does not allow this direction"
            } else {
                ""
            };
            bail!("{name} declined ({r}){hint}")
        }
        LinkSendOutcome::LinkUnknown => bail!(
            "{name} no longer knows link {link_id} (it restarted or closed it): open a new link"
        ),
    }
}

/// A decline reason sent by the other device: untrusted, shown short and clean.
fn peer_reason(r: Option<&str>) -> String {
    let r = crate::display_text(r.unwrap_or(""), 64);
    if r.is_empty() { "no reason".into() } else { r }
}

/// Core errors with the hints the CLI gives elsewhere.
fn friendly(e: Error) -> anyhow::Error {
    match e {
        Error::Unreachable(detail) => anyhow!(
            "cannot reach the device ({detail}): check that Hoppy is open there, on the same \
             network (Windows: `hoppy firewall --fix` there)"
        ),
        Error::KeyChanged(name) => {
            let name = display_name(&name);
            anyhow!(
                "the security key of {name} has changed: nothing was sent (if it was reinstalled, \
             `hoppy trust forget \"{name}\"`; otherwise someone may be pretending to be it)"
            )
        }
        other => anyhow!(other),
    }
}

/// Client of the control channel (CLI subcommands, `hoppy mcp`).
#[derive(Debug, Clone)]
pub struct Client {
    port: u16,
    token: String,
}

impl Client {
    /// Reads [`CONTROL_FILE`] from [`config::state_dir`]; fails with [`NOT_RUNNING`].
    pub fn connect() -> Result<Self> {
        let file = config::state_dir()?.join(CONTROL_FILE);
        Self::from_file(&file)
    }

    /// Reads a control file (tests); [`NOT_RUNNING`] if it is missing or damaged, or its
    /// process is gone (a stale file after a crash).
    pub fn from_file(file: &Path) -> Result<Self> {
        let (port, token, pid) = read_control_file(file).map_err(|_| anyhow!(NOT_RUNNING))?;
        if !crate::platform::process_alive(pid) {
            bail!(NOT_RUNNING);
        }
        Ok(Self { port, token })
    }

    /// Sends one command (`{"cmd":..,..}`; the token is added) and returns the reply, or its
    /// `error` as an `Err`. Blocks as long as the command runs (a transfer, a question to a
    /// user, an inbox wait). The receiver first proves it knows the token (`hello` →
    /// [`server_proof`]); nothing else is sent to a listener that cannot.
    pub fn request(&self, cmd: Value) -> Result<Value> {
        let Value::Object(mut map) = cmd else {
            bail!("a command is a JSON object");
        };
        map.insert("token".into(), Value::String(self.token.clone()));
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|_| anyhow!(NOT_RUNNING))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let nonce = new_token();
        stream.write_all(format!("{}\n", json!({"hello": nonce})).as_bytes())?;
        stream.set_read_timeout(Some(PRE_AUTH_DEADLINE))?;
        let mut hello = String::new();
        (&mut reader)
            .take(4096)
            .read_line(&mut hello)
            .map_err(|_| anyhow!(NOT_RUNNING))?;
        let proof = serde_json::from_str::<Value>(&hello)
            .ok()
            .and_then(|v| v["proof"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if !tokens_equal(&proof, &server_proof(&self.token, &nonce)) {
            bail!("{NOT_RUNNING} (another program answers on its control port; nothing was sent)");
        }
        stream.set_read_timeout(None)?;
        let mut line = Value::Object(map).to_string();
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        reader
            .take(64 << 20)
            .read_line(&mut answer)
            .context("reading the answer of the running Hoppy")?;
        if answer.is_empty() {
            bail!("the running Hoppy closed the connection without answering");
        }
        let v: Value = serde_json::from_str(&answer).context("invalid answer from Hoppy")?;
        if v["ok"].as_bool() == Some(true) {
            Ok(v)
        } else {
            bail!("{}", v["error"].as_str().unwrap_or("unknown error"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoppy_core::{DeviceInfo, DiscoveryConfig, Links, PeerKey};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeUi {
        answer: Mutex<Consent>,
        asked: Mutex<Vec<String>>,
    }

    impl ControlUi for FakeUi {
        fn confirm_ai_link(
            &self,
            d: &Peer,
            _: LinkTerms,
            by: &str,
            trust: Option<TrustState>,
            fp: &str,
        ) -> Consent {
            self.asked
                .lock()
                .unwrap()
                .push(format!("{}:{by}:{trust:?}:{fp}", d.device.id));
            *self.answer.lock().unwrap()
        }

        /// `files:ID:AI|none:N:OUTSIDE NAMES:remember`.
        fn confirm_ai_files(&self, d: &Peer, ask: &AiFiles) -> Consent {
            let outside: Vec<String> = ask
                .outside
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            self.asked.lock().unwrap().push(format!(
                "files:{}:{}:{}:{}:{}",
                d.device.id,
                ask.link_ai.map_or("none", LinkAi::as_str),
                ask.paths.len(),
                outside.join(","),
                ask.can_remember
            ));
            *self.answer.lock().unwrap()
        }
    }

    fn device(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            platform: "linux".into(),
        }
    }

    fn state_with(ui: Arc<FakeUi>) -> Arc<ControlState> {
        let me = device("me-id", "Me");
        let mut cfg = DiscoveryConfig::new(me.clone(), 0);
        cfg.use_multicast = false;
        cfg.bind_port = 0;
        cfg.links = true;
        let discovery = Arc::new(Discovery::start(cfg).unwrap());
        let local = Local::ephemeral(me).with_links(Links::new());
        Arc::new(ControlState::new(discovery, local, ui).unwrap())
    }

    fn state() -> Arc<ControlState> {
        state_with(Arc::new(FakeUi::default()))
    }

    /// A discovery-only node announcing `id`/`name` to `st` (kept alive by the caller).
    fn neighbour(st: &ControlState, id: &str, name: &str) -> Discovery {
        let mut cfg = DiscoveryConfig::new(device(id, name), 1);
        cfg.use_multicast = false;
        cfg.bind_port = 0;
        cfg.links = true;
        cfg.seeds = vec![SocketAddr::from((
            Ipv4Addr::LOCALHOST,
            st.discovery.local_port(),
        ))];
        Discovery::start(cfg).unwrap()
    }

    fn wait_peers(st: &ControlState, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while st.discovery.peers().len() < n {
            assert!(Instant::now() < deadline, "peers never showed up");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn pin(st: &ControlState, id: &str, name: &str, fp: &str) {
        st.local
            .trust
            .pin(&PeerKey::new(&device(id, name), fp.into()))
            .unwrap();
    }

    fn raw(port: u16, payload: &[u8]) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.write_all(payload).unwrap();
        let mut out = String::new();
        BufReader::new(s).read_line(&mut out).unwrap();
        out
    }

    #[test]
    fn round_trip_token_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let st = state();
        let guard = serve_at(st.clone(), &file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let client = Client::from_file(&file).unwrap();
        let status = client.request(json!({"cmd": "status"})).unwrap();
        assert_eq!(status["device"]["name"], "Me");
        assert_eq!(status["inbox_last_seq"], 0);
        assert_eq!(
            client.request(json!({"cmd": "devices"})).unwrap()["devices"],
            json!([])
        );
        let e = client.request(json!({"cmd": "nope"})).unwrap_err();
        assert!(e.to_string().contains("unknown command"), "{e}");

        // Bad token: refused, connection closed.
        let bad = raw(guard.port(), b"{\"token\":\"00\",\"cmd\":\"status\"}\n");
        assert!(bad.contains("bad token"), "{bad}");
        // Not an object.
        assert!(raw(guard.port(), b"[1]\n").contains("invalid request"));
        // Oversize line: refused without reading it all as a request.
        let mut big = vec![b'x'; MAX_REQUEST + 10];
        big.push(b'\n');
        assert!(raw(guard.port(), &big).contains("request too large"));

        // Several requests on one connection.
        let token = read_control_file(&file).unwrap().1;
        // `tray` is only for in-process callers: refused on the socket, connection kept.
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let line =
            format!("{{\"token\":\"{token}\",\"cmd\":\"status\",\"requested_by\":\"tray\"}}\n");
        s.write_all(line.as_bytes()).unwrap();
        let mut r = BufReader::new(s);
        let mut out = String::new();
        r.read_line(&mut out).unwrap();
        assert!(out.contains("reserved"), "{out}");
        // Hello: the server proves it knows the token (and only once, before the token).
        let nonce = "ab".repeat(16);
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        s.write_all(format!("{{\"hello\":\"{nonce}\"}}\n").as_bytes())
            .unwrap();
        let mut r = BufReader::new(s);
        let mut out = String::new();
        r.read_line(&mut out).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["proof"], server_proof(&token, &nonce));
        assert_ne!(v["proof"], server_proof(&new_token(), &nonce));
        assert!(raw(guard.port(), b"{\"hello\":\"short\"}\n").contains("invalid hello"));

        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let line = format!("{{\"token\":\"{token}\",\"cmd\":\"links\"}}\n");
        s.write_all(format!("{line}{line}").as_bytes()).unwrap();
        let mut r = BufReader::new(s);
        for _ in 0..2 {
            let mut out = String::new();
            r.read_line(&mut out).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap(),
                json!({"ok": true, "links": []})
            );
        }

        // Inbox: wait, then a message arrives.
        let links = st.local.links().unwrap().clone();
        let waiter = {
            let c = client.clone();
            thread::spawn(move || c.request(json!({"cmd": "inbox", "after": 0, "wait_ms": 5000})))
        };
        thread::sleep(Duration::from_millis(100));
        links
            .inbox
            .push("p", "Peer", None, TextKind::Prompt, "hello\nworld");
        let got = waiter.join().unwrap().unwrap();
        assert_eq!(got["messages"][0]["text"], "hello\nworld");
        assert_eq!(got["messages"][0]["kind"], "prompt");
        assert_eq!(got["last_seq"], 1);

        // Unknown device: clear error after a short wait; the UI is not asked.
        // (`Client::request` itself goes through the hello handshake above.)
        let e = client
            .request(json!({"cmd": "link_open", "device": "ghost", "requested_by": "ai"}))
            .unwrap_err();
        assert!(e.to_string().contains("no nearby device"), "{e}");
        let e = client
            .request(json!({"cmd": "send_files", "to": "ghost", "paths": ["relative.txt"]}))
            .unwrap_err();
        assert!(e.to_string().contains("absolute"), "{e}");

        drop(guard);
        assert!(!file.exists(), "control.json removed on drop");
        let e = Client::from_file(&file).unwrap_err();
        assert!(e.to_string().contains("Hoppy is not running"));
    }

    #[test]
    fn stale_file_means_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        // A port nobody listens on (bound then dropped).
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        write_control_file(&file, port, &new_token()).unwrap();
        let c = Client::from_file(&file).unwrap();
        let e = c.request(json!({"cmd": "status"})).unwrap_err();
        assert_eq!(e.to_string(), NOT_RUNNING);
        fs::write(&file, b"{}").unwrap();
        assert!(Client::from_file(&file).is_err());
        // A pid that is gone: not running, without connecting.
        #[cfg(unix)]
        {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let dead = child.id();
            child.wait().unwrap();
            let body = json!({"port": port, "token": new_token(), "pid": dead}).to_string();
            fs::write(&file, body).unwrap();
            let e = Client::from_file(&file).unwrap_err();
            assert_eq!(e.to_string(), NOT_RUNNING);
        }
        assert!(crate::platform::process_alive(std::process::id()));
        assert!(!crate::platform::process_alive(0));
    }

    #[test]
    fn client_refuses_a_listener_without_the_token() {
        // Another program on the stale port: it answers hello, but cannot prove the token.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            (&s).write_all(b"{\"ok\":true,\"proof\":\"00\"}\n").unwrap();
            let mut rest = String::new();
            let _ = r.read_line(&mut rest);
            (first, rest)
        });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        write_control_file(&file, port, &new_token()).unwrap();
        let c = Client::from_file(&file).unwrap();
        let e = c
            .request(json!({"cmd": "send_message", "text": "secret"}))
            .unwrap_err();
        assert!(e.to_string().starts_with(NOT_RUNNING), "{e}");
        let (first, rest) = seen.join().unwrap();
        assert!(
            first.contains("hello") && !first.contains("token"),
            "{first}"
        );
        assert!(rest.is_empty(), "nothing after a failed proof: {rest}");
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Case 6: a key longer than the block.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn first_request_has_a_whole_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let guard = serve_at(state(), &file).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, guard.port())).unwrap();
        let start = Instant::now();
        // One byte a second never completes a line: closed at the deadline, not after 30 s.
        let closed = loop {
            if s.write_all(b" ").is_err() {
                break true;
            }
            let mut probe = [0u8; 1];
            s.set_read_timeout(Some(Duration::from_millis(1000)))
                .unwrap();
            match s.read(&mut probe) {
                Ok(0) => break true,
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut => {}
                Err(_) => break true,
            }
            if start.elapsed() > Duration::from_secs(15) {
                break false;
            }
        };
        assert!(closed, "slow first request was not cut");
        let took = start.elapsed();
        assert!(
            took >= Duration::from_secs(4) && took < Duration::from_secs(9),
            "{took:?}"
        );
    }

    #[test]
    fn requester_and_ai_rule() {
        assert_eq!(requested_by(&json!({"requested_by": "ai"})), "ai");
        assert_eq!(requested_by(&json!({"requested_by": "root"})), "cli");
        assert_eq!(requested_by(&json!({})), "cli");
        let st = state();
        let mut l = Link::new(
            "00112233445566778899aabbccddeeff",
            "p",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Off,
            true,
        );
        let peer = Peer {
            device: device("p", "Peer"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let stranger = Peer {
            device: device("q", "Stranger"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let ai = json!({"requested_by": "ai"});
        assert!(st.check_ai_allowed(&ai, &peer, Some(&l)).is_err());
        assert!(
            st.check_ai_allowed(&json!({}), &peer, Some(&l)).is_ok(),
            "the CLI may"
        );
        l.ai = LinkAi::Ask;
        assert!(st.check_ai_allowed(&ai, &peer, Some(&l)).is_ok());
        // No link: an AI sends only to trusted devices (the other user is still asked).
        let e = st.check_ai_allowed(&ai, &stranger, None).unwrap_err();
        assert!(e.to_string().contains("new device"), "{e}");
        assert!(st.check_ai_allowed(&json!({}), &stranger, None).is_ok());
        pin(&st, "q", "Stranger", "ff00");
        assert!(st.check_ai_allowed(&ai, &stranger, None).is_ok());
        // A receive-only `ai: off` link: nothing to send on (`sending_link` is None), but an AI
        // still may not fall back to a plain offer to that device; the CLI may.
        let recv_off = Link::new(
            "ffeeddccbbaa99887766554433221100",
            "p",
            "Peer",
            [1; 32],
            LinkDir::RecvOnly,
            LinkAi::Off,
            true,
        );
        st.links().table.insert(recv_off).unwrap();
        let e = st.check_ai_allowed(&ai, &peer, None).unwrap_err();
        assert!(e.to_string().contains("ai: off"), "{e}");
        assert!(st.check_ai_allowed(&json!({}), &peer, None).is_ok());
        st.links()
            .table
            .set_ai("ffeeddccbbaa99887766554433221100", LinkAi::Ask);
        assert!(
            st.check_ai_allowed(&ai, &peer, None).is_ok(),
            "ask: allowed"
        );
    }

    #[test]
    fn names_prefer_trusted_devices_and_ai_needs_an_id_for_new_ones() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let _n = [
            neighbour(&st, "twin-new", "Twin"),
            neighbour(&st, "twin-known", "Twin"),
            neighbour(&st, "solo-new", "Solo"),
            neighbour(&st, "pair-1", "Pair"),
            neighbour(&st, "pair-2", "Pair"),
        ];
        wait_peers(&st, 5);
        pin(&st, "twin-known", "Twin", "aa11");
        pin(&st, "pair-1", "Pair", "bb22");
        pin(&st, "pair-2", "Pair", "cc33");
        // A trusted device wins over an unknown namesake, for every requester.
        for by in ["ai", "cli"] {
            assert_eq!(st.find_peer("twin", by).unwrap().device.id, "twin-known");
        }
        // Two trusted namesakes: ask for the id.
        let e = st.find_peer("Pair", "cli").unwrap_err();
        assert!(e.to_string().contains("use the id"), "{e}");
        // A new device: the CLI may use its name, an AI only its exact id.
        assert_eq!(st.find_peer("solo", "cli").unwrap().device.id, "solo-new");
        let e = st.find_peer("Solo", "ai").unwrap_err();
        assert!(e.to_string().contains("exact id"), "{e}");
        assert_eq!(
            st.find_peer("solo-new", "ai").unwrap().device.id,
            "solo-new"
        );

        // link_open shows the trust state to the local user (who says no here).
        let e = st
            .handle(&json!({"cmd": "link_open", "device": "Twin", "requested_by": "ai"}))
            .to_string();
        assert!(e.contains("said no"), "{e}");
        let e = st
            .handle(&json!({"cmd": "link_open", "device": "solo-new", "requested_by": "ai"}))
            .to_string();
        assert!(e.contains("said no"), "{e}");
        assert_eq!(
            *ui.asked.lock().unwrap(),
            ["twin-known:ai:Some(Known):aa11", "solo-new:ai:None:"]
        );
    }

    /// A temporary folder that can be a project root (`tempfile`'s default `.tmp…` name is
    /// hidden, so it never counts as a project).
    fn project_tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("hoppy-proj")
            .tempdir()
            .unwrap()
    }

    /// A prompt-injected AI cannot declare a hidden or secrets folder its "project".
    #[test]
    fn project_root_refuses_hidden_and_secret_folders() {
        let tmp = project_tmp();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let ok = base.join("site");
        fs::create_dir_all(&ok).unwrap();
        assert_eq!(project_root_arg(&json!({"project_root": ok})), Some(ok));
        for bad in [
            ".ssh",
            ".gnupg/private",
            "work/.config/app",
            ".aws",
            ".kube",
            "Library/Keychains",
            "AppData/Roaming/Microsoft/Credentials",
            "appdata/x",
        ] {
            let dir = base.join(bad);
            fs::create_dir_all(&dir).unwrap();
            assert_eq!(
                project_root_arg(&json!({"project_root": dir})),
                None,
                "{bad}"
            );
        }
        // The hidden folder's real path counts, not the name it was given.
        #[cfg(unix)]
        {
            let alias = base.join("innocent");
            std::os::unix::fs::symlink(base.join(".ssh"), &alias).unwrap();
            assert_eq!(project_root_arg(&json!({"project_root": alias})), None);
        }
    }

    #[test]
    fn ai_files_on_an_ask_link_need_the_local_user() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let _n = neighbour(&st, "peer-id", "Peer");
        wait_peers(&st, 1);
        let link = Link::new(
            "00112233445566778899aabbccddeeff",
            "peer-id",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Ask,
            true,
        );
        st.links().table.insert(link).unwrap();
        let dir = project_tmp();
        let f = dir.path().join("a.txt");
        fs::write(&f, b"x").unwrap();
        // Inside the project folder: asked only because the link is `ask`.
        let req = json!({"cmd": "send_files", "to": "Peer", "paths": [f], "requested_by": "ai",
                         "project_root": dir.path()});
        let r = st.handle(&req);
        assert!(r["error"].as_str().unwrap().contains("said no"), "{r}");
        assert_eq!(*ui.asked.lock().unwrap(), ["files:peer-id:ask:1::false"]);
    }

    /// ADR 0012 (owner decision 2026-11-30): an AI sends silently only files whose canonical
    /// path is inside its project folder; symlinks and `..` cannot escape it; "don't ask
    /// again" is per (device key, folder).
    #[test]
    fn ai_files_outside_the_project_need_the_local_user() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let fp = "ab".repeat(16);
        pin(&st, "peer-id", "Peer", &fp);
        pin(&st, "other-id", "Other", &"cd".repeat(16));
        let peer = |id: &str| Peer {
            device: device(id, "Peer"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let tmp = project_tmp();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let (proj, out) = (base.join("proj"), base.join("secrets"));
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::create_dir_all(out.join("deeper")).unwrap();
        let inside = proj.join("src").join("a.txt");
        let key = out.join("id_ed25519");
        let key2 = out.join("token.txt");
        let deeper = out.join("deeper").join("x.txt");
        for f in [&inside, &key, &key2, &deeper] {
            fs::write(f, b"x").unwrap();
        }
        let ask = |paths: &[&Path], root: Option<&Path>, who: &str, link: Option<&Link>| {
            let mut req = json!({"requested_by": "ai"});
            if let Some(r) = root {
                req["project_root"] = json!(r);
            }
            let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
            st.confirm_ai_send(&req, &peer(who), link, &paths)
        };
        let asked = || ui.asked.lock().unwrap().drain(..).collect::<Vec<_>>();

        // Inside the project, no link: no local question (the other user is asked).
        let sent = ask(&[&inside], Some(&proj), "peer-id", None).unwrap();
        assert_eq!(sent, std::slice::from_ref(&inside));
        assert!(asked().is_empty());
        // Outside: asked, the outside file listed; "no" stops it.
        let e = ask(&[&inside, &key], Some(&proj), "peer-id", None).unwrap_err();
        assert!(e.to_string().contains("said no"), "{e}");
        assert_eq!(asked(), ["files:peer-id:none:2:id_ed25519:true"]);
        // `..` and a symlink inside the project that points out of it do not escape.
        let dotdot = proj
            .join("src")
            .join("..")
            .join("..")
            .join("secrets/id_ed25519");
        assert!(ask(&[&dotdot], Some(&proj), "peer-id", None).is_err());
        assert_eq!(asked(), ["files:peer-id:none:1:id_ed25519:true"]);
        #[cfg(unix)]
        {
            let link = proj.join("innocent.txt");
            std::os::unix::fs::symlink(&key, &link).unwrap();
            assert!(ask(&[&link], Some(&proj), "peer-id", None).is_err());
            assert_eq!(asked(), ["files:peer-id:none:1:id_ed25519:true"]);
            // A project root that is itself a symlink is resolved too.
            let alias = base.join("alias");
            std::os::unix::fs::symlink(&proj, &alias).unwrap();
            assert!(ask(&[&inside], Some(&alias), "peer-id", None).is_ok());
            assert!(asked().is_empty());
        }
        // No project folder (an older client), or a useless one: everything is outside.
        for root in [None, Some(Path::new("/")), Some(&base.join("missing"))] {
            assert!(ask(&[&inside], root, "peer-id", None).is_err());
            assert_eq!(asked(), ["files:peer-id:none:1:a.txt:true"], "{root:?}");
        }
        if let Some(home) = dirs::home_dir() {
            assert!(project_root_arg(&json!({"project_root": home})).is_none());
        }

        // "Don't ask again" covers that folder for that device key only.
        *ui.answer.lock().unwrap() = Consent::YesUntilExit;
        assert!(ask(&[&key], Some(&proj), "peer-id", None).is_ok());
        assert_eq!(asked().len(), 1);
        *ui.answer.lock().unwrap() = Consent::No;
        assert!(ask(&[&key2, &inside], Some(&proj), "peer-id", None).is_ok());
        assert!(asked().is_empty(), "same folder, same device");
        assert!(ask(&[&deeper], Some(&proj), "peer-id", None).is_err());
        assert_eq!(asked().len(), 1, "a subfolder is another folder");
        assert!(ask(&[&key], Some(&proj), "other-id", None).is_err());
        assert_eq!(asked().len(), 1, "another device");
        // A device that is not known: asked, without "don't ask again".
        assert!(ask(&[&key], Some(&proj), "stranger", None).is_err());
        assert_eq!(asked(), ["files:stranger:none:1:id_ed25519:false"]);

        // Links: `auto` is silent only inside the project; `ask` always asks.
        let mut l = Link::new(
            "00112233445566778899aabbccddeeff",
            "other-id",
            "Other",
            [7; 32],
            LinkDir::Both,
            LinkAi::Auto,
            true,
        );
        assert!(ask(&[&inside], Some(&proj), "other-id", Some(&l)).is_ok());
        assert!(asked().is_empty());
        assert!(ask(&[&key], Some(&proj), "other-id", Some(&l)).is_err());
        assert_eq!(asked(), ["files:other-id:auto:1:id_ed25519:false"]);
        l.ai = LinkAi::Ask;
        assert!(ask(&[&inside], Some(&proj), "other-id", Some(&l)).is_err());
        assert_eq!(asked(), ["files:other-id:ask:1::false"]);
    }

    /// "Don't ask again until Hoppy closes": AI files on an `ask` link with that device's key
    /// are not asked again; another key, or a link opening, still is.
    #[test]
    fn until_exit_skips_the_question_for_the_same_key_only() {
        let ui = Arc::new(FakeUi {
            answer: Mutex::new(Consent::YesUntilExit),
            ..FakeUi::default()
        });
        let st = state_with(ui.clone());
        let _n = neighbour(&st, "peer-id", "Peer");
        wait_peers(&st, 1);
        let link = Link::new(
            "00112233445566778899aabbccddeeff",
            "peer-id",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Ask,
            true,
        );
        st.links().table.insert(link.clone()).unwrap();
        // Remembered only while the device stays in the trust store with that key.
        st.local
            .trust
            .pin(&hoppy_core::trust::PeerKey::new(
                &device("peer-id", "Peer"),
                link.peer_fingerprint(),
            ))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        fs::write(&f, b"x").unwrap();
        let req = json!({"cmd": "send_files", "to": "Peer", "paths": [f], "requested_by": "ai"});
        // Allowed (the send itself fails: nobody listens there), then not asked again.
        for _ in 0..2 {
            let r = st.handle(&req);
            assert!(
                !r["error"].as_str().unwrap_or("").contains("said no"),
                "{r}"
            );
        }
        assert_eq!(ui.asked.lock().unwrap().len(), 1);
        // The same id with another key (a new link record): asked again.
        st.links()
            .table
            .insert(Link {
                peer_key: [2; 32],
                ..link
            })
            .unwrap();
        st.handle(&req);
        assert_eq!(ui.asked.lock().unwrap().len(), 2);
        // Empty ids / fingerprints never match.
        let a = Allowances::default();
        a.allow(Allow::Files, "x", "");
        assert!(!a.allows(&Allow::Files, "x", ""));
        let both = LinkTerms::DEFAULT;
        a.allow(Allow::Link(both), "x", "fp");
        assert!(a.allows(&Allow::Link(both), "x", "fp"));
        // Spec §8.6: files, messages and AI mode must all match.
        for other in [
            LinkTerms {
                ai: LinkAi::Auto,
                ..both
            },
            LinkTerms {
                files: LinkDir::SendOnly,
                ..both
            },
            LinkTerms {
                messages: LinkDir::None,
                ..both
            },
        ] {
            assert!(!a.allows(&Allow::Link(other), "x", "fp"), "{other:?}");
        }
        assert!(!a.allows(&Allow::Files, "x", "fp"));
        assert!(!a.allows(&Allow::Link(both), "x", "other"));
    }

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

    #[test]
    fn console_answers_offer_until_exit() {
        use crate::platform::console_answer;
        assert_eq!(console_answer("y\n"), (true, false));
        assert_eq!(console_answer("Sì"), (true, false));
        assert_eq!(console_answer("a"), (true, true));
        assert_eq!(console_answer("sempre"), (true, true));
        assert_eq!(console_answer(""), (false, false), "No is the default");
        assert_eq!(console_answer("maybe"), (false, false));
    }

    #[test]
    fn trust_note_warns_unless_verified() {
        assert!(trust_note(None, "").contains("compare the 4 emoji first"));
        assert!(trust_note(Some(TrustState::Known), "abcd").contains("compare the 4 emoji"));
        let v = trust_note(Some(TrustState::Verified), "abcd");
        assert!(!v.contains("compare") && v.contains("abcd"), "{v}");
    }
}
