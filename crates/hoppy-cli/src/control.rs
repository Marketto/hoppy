//! Local control channel of the running receiver (ADR 0012 §4). Local plumbing, **not** wire
//! protocol: nothing here leaves the machine.
//!
//! The receiver (`hoppyw` or `hoppy receive`) owns the links and the message inbox (spec
//! §8). It listens on `127.0.0.1:<ephemeral>` and writes [`CONTROL_FILE`]
//! `{"port":..,"token":"<32 hex>","pid":..}` next to `device.json` ([`config::state_dir`]),
//! atomically (temp file + rename). On Unix the file is created with mode 0600; on Windows
//! it inherits the user-only ACL that `config::local` puts on the per-user
//! `%LOCALAPPDATA%\Hoppy` folder (`HOPPY_CONFIG_DIR` folders are left as they are). The
//! token is new at every start and the file is deleted when the [`ControlGuard`] drops (a
//! killed process leaves a stale file: clients then get "connection refused", i.e. "Hoppy
//! is not running", and the next start overwrites it). The last receiver started wins.
//!
//! Protocol: one JSON object per line, `{"token":..,"cmd":..,"requested_by":"cli|ai|tray",..}`,
//! answered by one JSON line, `{"ok":true,..}` or `{"ok":false,"error":".."}`. A wrong token
//! closes the connection; requests over [`MAX_REQUEST`] bytes are refused; only loopback
//! peers are served; an idle connection is closed after [`READ_TIMEOUT`].
//!
//! Commands (see [`ControlState::handle`]): `status`, `devices`, `links`,
//! `link_open {device, dir: send|recv|both (this device's view), ai: off|ask|auto}`,
//! `link_close {id | device}`, `send_files {to | device | link, paths: [absolute]}`,
//! `send_message {to | device | link, text, kind: text|prompt}`,
//! `inbox {after, wait_ms ≤ 300000}`. A device is an id or a (case-insensitive) name; `to`
//! is a link id or a device.
//!
//! Consent rules: `link_open` from this channel **always** asks the local user first
//! ([`ControlUi::confirm_ai_link`], showing who asked); the peer's user is asked too (spec
//! §8.3). `send_files`/`send_message` from `requested_by: "ai"` on a link with `ai: off` are
//! refused here; `ask` → the peer's user confirms each message; `auto` → delivered.
//!
//! Clients: [`Client`] (the `hoppy link|msg` CLI and `hoppy mcp`).
//!
//! ## Wiring it into a receiver (one call)
//!
//! `hoppy receive` does it in `main.rs`; `hoppyw` (gui.rs) does the same where it starts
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
    Discovery, Error, InboxEntry, Link, LinkAi, LinkDir, LinkEnd, LinkOpenOutcome, LinkSendOutcome,
    Local, Peer, Progress, SendOutcome, TextKind, close_link, open_link, send_files_on_link,
    send_message, send_to_peer,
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
/// Connections served at the same time (each `inbox` wait holds one).
pub const MAX_CONNECTIONS: usize = 16;
/// How long a command waits for a device that is not in the discovery list yet.
const FIND_WAIT: Duration = Duration::from_secs(3);

/// Shown by every client when there is no receiver to talk to.
pub const NOT_RUNNING: &str =
    "Hoppy is not running: start Hoppy (tray) or `hoppy receive`, then try again";

/// What the control channel needs from the app's user interface.
pub trait ControlUi: Send + Sync {
    /// ADR 0012 point 3: a program (`requested_by`: `"ai"` for `hoppy mcp`, `"cli"` for
    /// `hoppy link open`) asks to open a link with `device`. Blocking; ask the local user,
    /// showing who asked, the device and `dir` (this device's view) / `ai`. `false` = no.
    fn confirm_ai_link(&self, device: &Peer, dir: LinkDir, ai: LinkAi, requested_by: &str) -> bool;
    /// Something worth a notification (a link opened or closed through this channel).
    fn notify(&self, _text: &str) {}
    /// A link opened through this channel (default: [`Self::notify`] with an English line;
    /// the tray words it in its own language).
    fn link_opened(&self, link: &Link) {
        self.notify(&format!(
            "🔗 Link {} opened with {} ({})",
            link.id,
            display_name(&link.peer_name),
            describe_link(link.dir, link.ai)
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

/// "an AI assistant" / "a command" for consent questions.
pub fn requester_label(requested_by: &str) -> &'static str {
    match requested_by {
        "ai" => "An AI assistant (through `hoppy mcp`)",
        "tray" => "This app",
        _ => "A command (`hoppy link open`)",
    }
}

/// One line describing what a link lets each side do, from this device's view.
pub fn describe_link(dir: LinkDir, ai: LinkAi) -> String {
    let directions = match dir {
        LinkDir::SendOnly => "this device only sends",
        LinkDir::RecvOnly => "this device only receives",
        LinkDir::Both => "files both ways",
    };
    let messages = match ai {
        LinkAi::Off => "no messages",
        LinkAi::Ask => "each message confirmed by the receiving user",
        LinkAi::Auto => "messages delivered without asking",
    };
    format!("{directions} without a question per file, {messages}")
}

/// The `hoppy receive` [`ControlUi`]: the same console/dialog question as the receiver's
/// other questions, one at a time (`asking` is shared with the receive handler).
pub struct PromptUi {
    /// Tests only (`hoppy receive --accept-control-links`): answer yes without asking.
    pub auto_yes: bool,
    pub asking: Arc<AtomicBool>,
}

impl ControlUi for PromptUi {
    fn confirm_ai_link(&self, device: &Peer, dir: LinkDir, ai: LinkAi, requested_by: &str) -> bool {
        let body = format!(
            "{} asks to open a link with {} ({}): {}.\nThe other device will be asked too.",
            requester_label(requested_by),
            display_name(&device.device.name),
            display_platform(&device.device.platform),
            describe_link(dir, ai),
        );
        if self.auto_yes {
            println!("\n{body}\n→ allowed automatically (--accept-control-links)");
            return true;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ refused: another question is waiting for an answer");
            return false;
        };
        crate::platform::ask_accept("Hoppy — open a link?", &body)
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
        if read_control_file(&self.file).is_ok_and(|(_, t)| t == self.token) {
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

/// `(port, token)` from a control file.
fn read_control_file(file: &Path) -> io::Result<(u16, String)> {
    let v: Value = serde_json::from_slice(&fs::read(file)?)?;
    let port = v["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0);
    let token = v["token"].as_str().filter(|t| !t.is_empty());
    match (port, token) {
        (Some(p), Some(t)) => Ok((p, t.to_string())),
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

/// Requests on one connection, one line each, until EOF, an error or a bad token.
fn serve_connection(stream: TcpStream, state: &ControlState, token: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        let n = (&mut reader)
            .take(MAX_REQUEST as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return reply(&mut out, &err("request too large"));
        }
        let req: Value = match serde_json::from_slice(&line) {
            Ok(v @ Value::Object(_)) => v,
            _ => return reply(&mut out, &err("invalid request: one JSON object per line")),
        };
        let given = req["token"].as_str().unwrap_or("");
        if !tokens_equal(given, token) {
            return reply(&mut out, &err("bad token"));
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

/// JSON view of a link (directions from this device).
pub fn link_json(l: &Link) -> Value {
    json!({
        "id": l.id,
        "device_id": l.peer_id,
        "device_name": l.peer_name,
        "dir": l.dir.as_str(),
        "ai": l.ai.as_str(),
        "can_send": l.dir.can_send(),
        "can_receive": l.dir.can_receive(),
        "opened_by_me": l.opened_by_me,
        "created_unix": l.created_unix,
        "fingerprint": l.peer_fingerprint(),
    })
}

/// JSON view of an inbox message (text as received: untrusted, not sanitized).
pub fn message_json(e: &InboxEntry) -> Value {
    json!({
        "seq": e.seq,
        "from_id": e.from_id,
        "from_name": e.from_name,
        "link_id": e.link_id,
        "kind": e.kind.as_str(),
        "text": e.text,
        "received_unix": unix(e.received),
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
            "inbox" => Ok(self.inbox(req)),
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

    /// A discovered device by id or (case-insensitive, unambiguous) name; waits up to
    /// [`FIND_WAIT`] for it to show up.
    fn find_peer(&self, wanted: &str) -> Result<Peer> {
        let w = wanted.to_lowercase();
        let deadline = Instant::now() + FIND_WAIT;
        let mut refreshed = false;
        loop {
            let peers = self.discovery.peers();
            if let Some(p) = peers.iter().find(|p| p.device.id == wanted) {
                return Ok(p.clone());
            }
            let named: Vec<&Peer> = peers
                .iter()
                .filter(|p| p.device.name.to_lowercase() == w)
                .collect();
            match named.len() {
                1 => return Ok(named[0].clone()),
                0 => {}
                _ => bail!(
                    "several devices are called {wanted:?}: use the id (see `hoppy link devices`)"
                ),
            }
            if Instant::now() >= deadline {
                bail!(
                    "no nearby device called {wanted:?} (is Hoppy open there, on the same network?)"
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
        self.find_peer(&link.peer_id).with_context(|| {
            format!(
                "{} is not reachable now (switched off or out of the network?)",
                link.peer_name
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
        let peer = self.find_peer(wanted)?;
        let link = table.for_peer(&peer.device.id);
        Ok(Target { peer, link })
    }

    fn link_open(&self, req: &Value) -> Result<Value> {
        let by = requested_by(req);
        let device = str_arg(req, "device")?;
        let dir = match req["dir"].as_str() {
            None => LinkDir::Both,
            Some(s) => LinkDir::parse(s).context("\"dir\" is send, recv or both")?,
        };
        let ai = match req["ai"].as_str() {
            None => LinkAi::Ask,
            Some(s) => LinkAi::parse(s).context("\"ai\" is off, ask or auto")?,
        };
        let peer = self.find_peer(device)?;
        if !peer.supports_links() {
            bail!(
                "{} does not support links (older Hoppy, or not encrypted)",
                peer.device.name
            );
        }
        // ADR 0012 point 3: never silent, whoever asked.
        if !self.ui.confirm_ai_link(&peer, dir, ai, by) {
            bail!("not allowed on this device: the user said no (or did not answer)");
        }
        let mut code = None;
        let outcome = open_link(
            &peer,
            &self.local,
            Some(&self.discovery),
            dir,
            ai,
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
                peer.device.name,
                reason.as_deref().unwrap_or("no reason")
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

    /// ADR 0012: an AI may not use a link opened with `ai: off`.
    fn check_ai_allowed(&self, req: &Value, link: Option<&Link>) -> Result<()> {
        if requested_by(req) == "ai"
            && let Some(l) = link
            && l.ai == LinkAi::Off
        {
            bail!(
                "the link with {} was opened without AI use (ai: off): ask the user to open a \
                 link that allows it",
                l.peer_name
            );
        }
        Ok(())
    }

    /// The link to send on, if it lets this device send (else a normal offer is used).
    fn sending_link(target: &Target) -> Option<&Link> {
        target.link.as_ref().filter(|l| l.dir.can_send())
    }

    fn send_files(&self, req: &Value) -> Result<Value> {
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
                "link {} only lets {} send to this device",
                l.id,
                l.peer_name
            );
        }
        let link = Self::sending_link(&target);
        self.check_ai_allowed(req, link)?;
        let name = target.peer.device.name.clone();
        match link {
            Some(l) => {
                let out = send_files_on_link(
                    &l.id,
                    &target.peer,
                    &self.local,
                    Some(&self.discovery),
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
                let out = send_to_peer(
                    &target.peer,
                    &self.local,
                    Some(&self.discovery),
                    &paths,
                    &mut |_| {},
                )
                .map_err(friendly)?;
                if let SendOutcome::Declined(r) = out {
                    bail!("{name} declined ({})", r.as_deref().unwrap_or("no reason"));
                }
                Ok(
                    json!({"delivered": true, "via": "offer", "device_name": name, "files": paths.len()}),
                )
            }
        }
    }

    fn send_message(&self, req: &Value) -> Result<Value> {
        let text = req["text"].as_str().context("missing \"text\"")?;
        let kind = match req["kind"].as_str() {
            Some("prompt") => TextKind::Prompt,
            _ => TextKind::Text,
        };
        let target = self.target(req)?;
        let link = Self::sending_link(&target);
        if link.is_none()
            && let Some(l) = &target.link
            && req["link"].is_string()
        {
            bail!(
                "link {} only lets {} send to this device",
                l.id,
                l.peer_name
            );
        }
        self.check_ai_allowed(req, link)?;
        let name = target.peer.device.name.clone();
        let out = send_message(
            &target.peer,
            &self.local,
            Some(&self.discovery),
            link.map(|l| l.id.as_str()),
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

    fn inbox(&self, req: &Value) -> Value {
        let inbox = &self.links().inbox;
        let after = req["after"].as_u64().unwrap_or(0);
        let wait = req["wait_ms"].as_u64().unwrap_or(0).min(MAX_WAIT_MS);
        let found = if wait > 0 {
            inbox.wait_since(after, Duration::from_millis(wait))
        } else {
            inbox.since(after)
        };
        json!({
            "messages": found.iter().map(message_json).collect::<Vec<_>>(),
            "last_seq": inbox.last_seq(),
        })
    }
}

fn link_result(out: LinkSendOutcome, name: &str, link_id: &str) -> Result<()> {
    match out {
        LinkSendOutcome::Delivered => Ok(()),
        LinkSendOutcome::Declined(r) => {
            let r = r.as_deref().unwrap_or("no reason");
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

/// Core errors with the hints the CLI gives elsewhere.
fn friendly(e: Error) -> anyhow::Error {
    match e {
        Error::Unreachable(detail) => anyhow!(
            "cannot reach the device ({detail}): check that Hoppy is open there, on the same \
             network (Windows: `hoppy firewall --fix` there)"
        ),
        Error::KeyChanged(name) => anyhow!(
            "the security key of {name} has changed: nothing was sent (if it was reinstalled, \
             `hoppy trust forget \"{name}\"`; otherwise someone may be pretending to be it)"
        ),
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

    /// Reads a control file (tests).
    pub fn from_file(file: &Path) -> Result<Self> {
        let (port, token) = read_control_file(file).map_err(|_| anyhow!(NOT_RUNNING))?;
        Ok(Self { port, token })
    }

    /// Sends one command (`{"cmd":..,..}`; the token is added) and returns the reply, or its
    /// `error` as an `Err`. Blocks as long as the command runs (a transfer, a question to a
    /// user, an inbox wait).
    pub fn request(&self, cmd: Value) -> Result<Value> {
        let Value::Object(mut map) = cmd else {
            bail!("a command is a JSON object");
        };
        map.insert("token".into(), Value::String(self.token.clone()));
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|_| anyhow!(NOT_RUNNING))?;
        let mut line = Value::Object(map).to_string();
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream)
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
    use hoppy_core::{DeviceInfo, DiscoveryConfig, Links};
    use std::sync::Mutex;

    struct FakeUi {
        answer: bool,
        asked: Mutex<Vec<String>>,
    }

    impl ControlUi for FakeUi {
        fn confirm_ai_link(&self, d: &Peer, _: LinkDir, _: LinkAi, by: &str) -> bool {
            self.asked
                .lock()
                .unwrap()
                .push(format!("{}:{by}", d.device.name));
            self.answer
        }
    }

    fn state() -> Arc<ControlState> {
        let me = DeviceInfo {
            id: "me-id".into(),
            name: "Me".into(),
            platform: "linux".into(),
        };
        let mut cfg = DiscoveryConfig::new(me.clone(), 0);
        cfg.use_multicast = false;
        cfg.bind_port = 0;
        let discovery = Arc::new(Discovery::start(cfg).unwrap());
        let local = Local::ephemeral(me).with_links(Links::new());
        let ui = Arc::new(FakeUi {
            answer: false,
            asked: Mutex::new(Vec::new()),
        });
        Arc::new(ControlState::new(discovery, local, ui).unwrap())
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
        let ai = json!({"requested_by": "ai"});
        assert!(st.check_ai_allowed(&ai, Some(&l)).is_err());
        assert!(
            st.check_ai_allowed(&json!({}), Some(&l)).is_ok(),
            "the CLI may"
        );
        assert!(
            st.check_ai_allowed(&ai, None).is_ok(),
            "no link: the peer asks"
        );
        l.ai = LinkAi::Ask;
        assert!(st.check_ai_allowed(&ai, Some(&l)).is_ok());
    }
}
