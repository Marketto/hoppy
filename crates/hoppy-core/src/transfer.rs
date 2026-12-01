//! TCP file transfer (spec §3), encrypted with protocol v1 (spec §7) when both sides can,
//! plus the callback ("reverse connect") fallback of spec §6. Blocking I/O, one thread per
//! connection.
//!
//! Sender: connect (direct, else callback) → choose v1 or v0 (spec §7.1) → handshake →
//! `Progress::Session` (SAS + trust state for the UI) → Offer → Decision → files → Result.
//! Receiver: hello byte picks v0 or v1 → handshake → the UI's `decide` sees the offer with
//! the session's trust state and SAS → files → Result. The v1 stream inside Noise carries
//! exactly the v0 bytes after the hello.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::Error;
use crate::crypto::DeviceKey;
use crate::discovery::{
    CALLBACK_CONNECT_TIMEOUT, CALLBACK_RESEND, CALLBACK_WINDOW, CallbackRequest, Discovery, Peer,
    same_ip,
};
use crate::guard::{ConnectionLimit, Guard, MAX_ABORTS_PER_IP};
use crate::links::{
    InboxEntry, InboxKind, Link, LinkEnd, Links, RemoteEnd, Verdict, judge, new_link_id,
};
use crate::protocol::{
    self, CRYPTO_VERSION, CallbackHello, Decision, DeviceInfo, FileEntry, HASH_LEN, LINKS_VERSION,
    LinkAi, LinkDir, LinkField, MAX_MESSAGE_BYTES, MIN_MESSAGE_BYTES, Message, Offer, TextKind,
    TransferResult, VERSION_V1,
};
use crate::sanitize::candidate_paths;
use crate::session::{
    Cipher, Initiator, MAX_HANDSHAKE_MESSAGE, NoiseReader, NoiseWriter, Responder, read_frame,
    write_frame,
};
use crate::trust::{PeerKey, SessionInfo, Trust, TrustState, TrustStore};

const CHUNK: usize = 256 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Direct connect timeout before `send_to_peer` falls back to a callback (spec §6).
pub const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Deadline for the whole callback hello on an accepted connection (not per read).
const CALLBACK_HELLO_TIMEOUT: Duration = Duration::from_secs(3);
/// The receiver may be waiting for a human to press "Accept".
const DECISION_TIMEOUT: Duration = Duration::from_secs(120);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Sender: one wall-clock deadline for handshake + Decision (spec §7.3), so a man in the
/// middle cannot keep the sender waiting while it grinds codes against the receiver.
pub const SESSION_DEADLINE: Duration = Duration::from_secs(130);
/// Receiver: from the accepted connection, the hello and then the first v0 Offer, or v1
/// handshake messages 1 and 3 and the first encrypted frame, within this (spec §3, §7.2).
pub const RECEIVER_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

/// Transition period (ADR 0010): v1 nodes still talk to v0 peers (old apps) without
/// encryption, flagged in the UI. A later release sets this to `false` (then v0 peers are
/// refused on both sides) — see `docs/protocol.md` §7.1.
pub const ALLOW_PLAINTEXT_DEFAULT: bool = true;

/// What this node accepts besides encrypted sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CryptoPolicy {
    /// Talk to v0 peers in plaintext (never to a device whose key is already known).
    pub allow_plaintext: bool,
}

impl Default for CryptoPolicy {
    fn default() -> Self {
        Self {
            allow_plaintext: ALLOW_PLAINTEXT_DEFAULT,
        }
    }
}

/// This device as a party to sessions: who it says it is, its static key, the trust store
/// and the plaintext policy. Cheap to clone (the key and store are shared).
#[derive(Debug, Clone)]
pub struct Local {
    pub device: DeviceInfo,
    pub key: Arc<DeviceKey>,
    pub trust: Trust,
    pub policy: CryptoPolicy,
    /// Aborted-handshake limits and warning rate limits (shared by all connections).
    pub(crate) guard: Arc<Mutex<Guard>>,
    /// [`SESSION_DEADLINE`]; shorter only in tests.
    pub(crate) session_deadline: Duration,
    /// Links and messages (spec §8), when this device takes part in them.
    pub links: Option<Links>,
}

impl Local {
    pub fn new(device: DeviceInfo, key: DeviceKey, trust: Trust) -> Self {
        Self {
            device,
            key: Arc::new(key),
            trust,
            policy: CryptoPolicy::default(),
            guard: Arc::new(Mutex::new(Guard::default())),
            session_deadline: SESSION_DEADLINE,
            links: None,
        }
    }

    /// Takes part in links and messages (spec §8) with this table and inbox: incoming
    /// `open`/`use`/messages are handled (asking through [`ReceiveHandler`]) and the
    /// callback hello advertises `links`. Without it, such offers are declined.
    pub fn with_links(mut self, links: Links) -> Self {
        self.links = Some(links);
        self
    }

    /// The link table + inbox, if enabled.
    pub fn links(&self) -> Option<&Links> {
        self.links.as_ref()
    }

    /// Tests only: a shorter sender deadline than [`SESSION_DEADLINE`].
    #[doc(hidden)]
    pub fn with_session_deadline(mut self, deadline: Duration) -> Self {
        self.session_deadline = deadline;
        self
    }

    fn guard(&self) -> MutexGuard<'_, Guard> {
        self.guard.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A throw-away identity: fresh key, empty in-memory trust store (tests, tools).
    pub fn ephemeral(device: DeviceInfo) -> Self {
        Self::new(
            device,
            DeviceKey::generate(),
            Trust::in_memory(TrustStore::new()),
        )
    }

    /// This device's key fingerprint (spec §7.5).
    pub fn fingerprint(&self) -> String {
        self.key.fingerprint()
    }

    /// The [`Discovery::set_protected`] hook of a receiver: ids in the trust store or with a
    /// link (spec §2 rule 7). The trust ids are re-read at most every [`KNOWN_IDS_REFRESH`].
    pub fn known_peers(&self) -> crate::discovery::ProtectHook {
        let (trust, links) = (self.trust.clone(), self.links.clone());
        let cache: Mutex<Option<(Instant, std::collections::HashSet<String>)>> = Mutex::new(None);
        Arc::new(move |id: &str| {
            if links
                .as_ref()
                .is_some_and(|l| l.table.for_peer(id).is_some())
            {
                return true;
            }
            let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
            let stale = cache
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() >= KNOWN_IDS_REFRESH);
            if stale {
                let ids = trust.snapshot().peers.into_keys().collect();
                *cache = Some((Instant::now(), ids));
            }
            cache.as_ref().is_some_and(|(_, ids)| ids.contains(id))
        })
    }
}

/// How long [`Local::known_peers`] trusts its copy of the trust store's ids.
pub const KNOWN_IDS_REFRESH: Duration = Duration::from_secs(5);

/// Progress callbacks, shared by sender and receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    FileStarted {
        index: usize,
        name: String,
        size: u64,
    },
    Bytes {
        done: u64,
        total: u64,
    },
    FileDone {
        index: usize,
        path: Option<PathBuf>,
    },
    /// Sender only: the direct connection failed; asking the peer to connect back
    /// (spec §6), which can take up to `CALLBACK_WINDOW`.
    Fallback,
    /// Sender only, before the offer goes out: how the session is protected (encrypted or
    /// not, trust state, SAS to show while waiting for the receiver).
    Session(SessionInfo),
    /// Sender only: something to tell the user that does not stop the transfer.
    Warning(Warning),
}

/// Non-fatal security problems for the UI (spec §7.3, §7.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Encrypted connections from this source (or from many sources) were abandoned right
    /// after this device's half of the handshake, `recent` times in the last minute: someone
    /// may be trying to guess the verification code. Further attempts are slowed down.
    HandshakeAborts { recent: usize },
    /// The list of known devices could not be saved (the device will look new next time).
    TrustNotSaved(String),
    /// A received file was published but its `.hoppy-part` name could not be removed, even
    /// after a retry (e.g. an antivirus held it): leftover clutter the user may delete.
    PartNotRemoved { path: PathBuf, error: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    Delivered,
    Declined(Option<String>),
}

/// Sends regular files to an address (no discovery: no id, no callback). Directories are
/// rejected (v0 has no folders). Encrypted unless the receiver is a v0 node and the policy
/// allows plaintext.
pub fn send_files(
    to: SocketAddr,
    local: &Local,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<SendOutcome, Error> {
    let offer = build_offer(&local.device, paths)?;
    let peer = Peer::at(to);
    let stream = TcpStream::connect_timeout(&to, CONNECT_TIMEOUT)?;
    let plain = SessionRules::default();
    send_session(
        stream,
        Route::Direct,
        &peer,
        local,
        &offer,
        paths,
        plain,
        progress,
    )
    .map(|(outcome, _)| outcome)
}

/// Sends to a discovered peer: direct TCP first (3 s timeout); if that cannot connect and
/// `discovery` is given, asks the peer to connect back (spec §6). Fails with
/// [`Error::Unreachable`] if neither works, [`Error::KeyChanged`] if the peer's key is not
/// the remembered one. `local.device` should equal `discovery.me()`.
pub fn send_to_peer(
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<SendOutcome, Error> {
    let offer = build_offer(&local.device, paths)?;
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let plain = SessionRules::default();
    send_session(stream, route, peer, local, &offer, paths, plain, progress)
        .map(|(outcome, _)| outcome)
}

/// Like [`send_to_peer`] but skips the direct attempt (tests, `--no-direct` debugging).
pub fn send_via_callback(
    peer: &Peer,
    local: &Local,
    discovery: &Discovery,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<SendOutcome, Error> {
    let offer = build_offer(&local.device, paths)?;
    let (stream, route) = connect(peer, Some(discovery), false, progress)?;
    let plain = SessionRules::default();
    send_session(stream, route, peer, local, &offer, paths, plain, progress)
        .map(|(outcome, _)| outcome)
}

/// Answer to [`open_link`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOpenOutcome {
    /// The peer's user accepted: the link is in `local.links` now.
    Opened(Link),
    /// `declined`, `busy`, … (spec §8.3).
    Declined(Option<String>),
}

/// Answer to a `close`, a `use` or a message (spec §8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkSendOutcome {
    Delivered,
    /// `declined`, `link_direction`, … The reason comes from the peer.
    Declined(Option<String>),
    /// The peer does not know the link (it restarted, or ended it): it was removed from
    /// `local.links` too.
    LinkUnknown,
}

/// Opens a link with `peer` (spec §8.3–8.4): `dir` and `ai` as seen from this device
/// (`SendOnly` = only this device sends); messages go the same way as files. The peer's
/// user is asked; on acceptance the link is recorded in `local.links` (replacing an older
/// link with that device). Direct first, then the callback of spec §6 when `discovery` is
/// given. Errors: [`Error::Input`] if `local` has no links or the peer does not advertise
/// `links` and `crypto`, or this device already holds [`crate::links::MAX_LINKS`] links with
/// others.
pub fn open_link(
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    dir: LinkDir,
    ai: LinkAi,
    progress: &mut dyn FnMut(Progress),
) -> Result<LinkOpenOutcome, Error> {
    open_link_split(peer, local, discovery, dir, dir, ai, progress)
}

/// The `link` member of an `open` for these terms (spec §8.6), seen from this device, toward
/// a peer advertising `links` (`peer_links`): `msg` only to peers with `links ≥ 2`. Toward a
/// `links:1` peer, files and messages share one direction: messages off (`msg` `none` or `ai`
/// `off`) become `ai` `off` with the files direction; other differing directions, and links
/// without files, are refused ([`Error::Input`]). Returns the field and the terms recorded
/// here (files, messages, ai). A link that allows nothing is refused too.
pub fn link_open_field(
    id: &str,
    peer_name: &str,
    peer_links: Option<u8>,
    files: LinkDir,
    msg: LinkDir,
    ai: LinkAi,
) -> Result<(LinkField, (LinkDir, LinkDir, LinkAi)), Error> {
    let messages_off = msg == LinkDir::None || ai == LinkAi::Off;
    if files == LinkDir::None && messages_off {
        return Err(Error::Input(
            "a link must allow files or messages (files none needs messages and ai not off)".into(),
        ));
    }
    if peer_links.unwrap_or(0) >= protocol::LINKS_VERSION {
        let field = LinkField::open_split(id, files, msg, ai);
        return Ok((field, (files, msg, ai)));
    }
    if files == msg {
        return Ok((LinkField::open(id, files, ai), (files, msg, ai)));
    }
    if files != LinkDir::None && messages_off {
        let field = LinkField::open(id, files, LinkAi::Off);
        return Ok((field, (files, LinkDir::None, LinkAi::Off)));
    }
    Err(Error::Input(format!(
        "{peer_name} runs an older Hoppy whose links carry files and messages in the same \
         direction (files {}, messages {} cannot be expressed): use the same direction for \
         both, turn messages off, or update Hoppy on {peer_name}",
        files.as_str(),
        msg.as_str()
    )))
}

/// [`open_link`] with separate directions for files (`files`) and messages (`msg`), both seen
/// from this device (spec §8.6). See [`link_open_field`] for peers with `links:1`.
pub fn open_link_split(
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    files: LinkDir,
    msg: LinkDir,
    ai: LinkAi,
    progress: &mut dyn FnMut(Progress),
) -> Result<LinkOpenOutcome, Error> {
    let links = link_capable(peer, local)?;
    if !links.table.has_room_for(&peer.device.id) {
        return Err(Error::Input(format!(
            "already {} links open: close one first",
            crate::links::MAX_LINKS
        )));
    }
    let id = new_link_id();
    let (field, (dir, msg, ai)) =
        link_open_field(&id, &peer.device.name, peer.links, files, msg, ai)?;
    let offer = control_offer(local, field, None);
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let rules = SessionRules::link(None);
    let (outcome, key) = send_session(stream, route, peer, local, &offer, &[], rules, progress)?;
    match (outcome, key) {
        (SendOutcome::Delivered, Some((key, name))) => {
            // The peer recorded the link before its accept. If ours cannot be recorded now
            // (another `open` filled the table meanwhile), the peer holds a link we do not:
            // it ends there by the idle rule or at our next `link_unknown`, and is harmless
            // meanwhile (only this device could use it).
            let link = Link::new(&id, &peer.device.id, &name, key, dir, ai, true).with_msg(msg);
            links
                .table
                .insert(link.clone())
                .map_err(|_| Error::Input("too many links open: close one first".into()))?;
            Ok(LinkOpenOutcome::Opened(link))
        }
        (SendOutcome::Declined(reason), _) => Ok(LinkOpenOutcome::Declined(reason)),
        (SendOutcome::Delivered, None) => Err(Error::Unencrypted("link without encryption".into())),
    }
}

/// Closes link `link_id` (spec §8.4): forgets it at once, then tells `peer` (best effort:
/// an error here leaves the peer to end it by its own rules).
pub fn close_link(
    link_id: &str,
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    progress: &mut dyn FnMut(Progress),
) -> Result<LinkSendOutcome, Error> {
    // Forgotten first: even when the peer cannot be told (no capability, unreachable).
    let pinned = local
        .links
        .as_ref()
        .and_then(|l| l.table.remove(link_id, LinkEnd::Closed))
        .map(|l| l.peer_key);
    let links = link_capable(peer, local)?;
    let offer = control_offer(local, LinkField::close(link_id), None);
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let rules = SessionRules::link(pinned);
    let (outcome, _) = send_session(stream, route, peer, local, &offer, &[], rules, progress)?;
    Ok(link_outcome(links, link_id, outcome))
}

/// Sends files on link `link_id` (spec §8.3 `use`): the peer accepts them without asking
/// when the link allows this direction. `channel` (spec §8.5; `None` or `""` = default): the
/// receiver notes the delivery in that channel of its inbox. Fails with [`Error::Input`] if
/// the link is not in `local.links`, belongs to another device, or does not let this device
/// send, or if `channel` is not a valid label.
#[allow(clippy::too_many_arguments)]
pub fn send_files_on_link(
    link_id: &str,
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    channel: Option<&str>,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<LinkSendOutcome, Error> {
    let channel = channel_field(channel)?;
    let links = link_capable(peer, local)?;
    let link = sendable_link(links, link_id, peer, false)?;
    let mut offer = build_offer(&local.device, paths)?;
    offer.link = Some(LinkField::use_link(link_id));
    offer.channel = channel;
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let rules = SessionRules::link(Some(link.peer_key));
    let (outcome, _) = send_session(stream, route, peer, local, &offer, paths, rules, progress)?;
    Ok(link_outcome(links, link_id, outcome))
}

/// Sends files without a link but on `channel` (spec §8.5): a plain files offer (the peer's
/// user is asked as usual) that also carries the channel, so the receiver notes the delivery
/// in that channel of its inbox. Encrypted only, to a peer that advertises `links` (§8.1).
pub fn send_files_on_channel(
    channel: &str,
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<SendOutcome, Error> {
    let channel = channel_field(Some(channel))?;
    link_capable(peer, local)?;
    let mut offer = build_offer(&local.device, paths)?;
    offer.channel = channel;
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let rules = SessionRules::link(None);
    send_session(stream, route, peer, local, &offer, paths, rules, progress)
        .map(|(outcome, _)| outcome)
}

/// Sends a text message (spec §8.2): on link `link_id` (delivered per the link's `ai`), or
/// without a link (the peer's user is asked). `channel` (spec §8.5; `None` or `""` =
/// default): the receiver files it under that channel. `text`: 1 – 65 536 UTF-8 bytes.
#[allow(clippy::too_many_arguments)]
pub fn send_message(
    peer: &Peer,
    local: &Local,
    discovery: Option<&Discovery>,
    link_id: Option<&str>,
    channel: Option<&str>,
    kind: TextKind,
    text: &str,
    progress: &mut dyn FnMut(Progress),
) -> Result<LinkSendOutcome, Error> {
    if !(MIN_MESSAGE_BYTES..=MAX_MESSAGE_BYTES).contains(&text.len()) {
        return Err(Error::Input(format!(
            "a message is {MIN_MESSAGE_BYTES} to {MAX_MESSAGE_BYTES} bytes"
        )));
    }
    let channel = channel_field(channel)?;
    let links = link_capable(peer, local)?;
    let pinned = match link_id {
        Some(id) => Some(sendable_link(links, id, peer, true)?.peer_key),
        None => None,
    };
    let message = Message {
        kind,
        text: text.to_string(),
    };
    let field = link_id.map(LinkField::use_link);
    let offer = Offer {
        link: field,
        channel,
        message: Some(message),
        ..Offer::files(local.device.clone(), Vec::new())
    };
    let (stream, route) = connect(peer, discovery, true, progress)?;
    let rules = SessionRules::link(pinned);
    let (outcome, _) = send_session(stream, route, peer, local, &offer, &[], rules, progress)?;
    Ok(match link_id {
        Some(id) => link_outcome(links, id, outcome),
        None => match outcome {
            SendOutcome::Delivered => LinkSendOutcome::Delivered,
            SendOutcome::Declined(r) => LinkSendOutcome::Declined(r),
        },
    })
}

/// The Offer's `channel` (spec §8.5): `None`/`""` = default (absent on the wire).
fn channel_field(channel: Option<&str>) -> Result<Option<String>, Error> {
    match channel {
        None | Some("") => Ok(None),
        Some(c) if protocol::is_valid_channel(c) => Ok(Some(c.to_string())),
        Some(c) => Err(Error::Input(format!(
            "invalid channel {:?}: 1 to {} characters among A-Z a-z 0-9 . _ -",
            crate::sanitize::display_text(c, 80),
            protocol::MAX_CHANNEL_LEN
        ))),
    }
}

/// Spec §8.1: links and messages only with `links` + encryption on both sides.
fn link_capable<'a>(peer: &Peer, local: &'a Local) -> Result<&'a Links, Error> {
    let links = local
        .links
        .as_ref()
        .ok_or_else(|| Error::Input("links are not enabled on this device".into()))?;
    if !peer.supports_links() || peer.device.id.is_empty() {
        return Err(Error::Input(format!(
            "{} does not support links and messages (older Hoppy?)",
            peer.device.name
        )));
    }
    Ok(links)
}

/// The link `id` with `peer`, if it lets this device send files (`message: false`) or
/// messages (`message: true`, spec §8.6).
fn sendable_link(links: &Links, id: &str, peer: &Peer, message: bool) -> Result<Link, Error> {
    let link = links
        .table
        .get(id)
        .ok_or_else(|| Error::Input(format!("no open link {id}")))?;
    if link.peer_id != peer.device.id {
        return Err(Error::Input(format!(
            "link {id} is with {}, not {}",
            link.peer_name, peer.device.name
        )));
    }
    let (way, what) = if message {
        (link.msg, "messages")
    } else {
        (link.dir, "files")
    };
    if !way.can_send() {
        return Err(Error::Input(format!(
            "link {id} does not let this device send {what} to {} ({what}: {})",
            link.peer_name,
            way_text(way)
        )));
    }
    Ok(link)
}

/// A direction seen from this device, for error texts.
fn way_text(way: LinkDir) -> &'static str {
    match way {
        LinkDir::SendOnly => "this device only sends",
        LinkDir::RecvOnly => "this device only receives",
        LinkDir::Both => "both ways",
        LinkDir::None => "none",
    }
}

fn control_offer(local: &Local, link: LinkField, message: Option<Message>) -> Offer {
    Offer {
        link: Some(link),
        message,
        ..Offer::files(local.device.clone(), Vec::new())
    }
}

/// `link_unknown` drops our copy of the link too; an accepted session on the link keeps it
/// alive (spec §8.4).
fn link_outcome(links: &Links, id: &str, outcome: SendOutcome) -> LinkSendOutcome {
    match outcome {
        SendOutcome::Delivered => {
            links.table.touch(id, Instant::now());
            LinkSendOutcome::Delivered
        }
        SendOutcome::Declined(Some(r)) if r == "link_unknown" => {
            links.table.remove(id, LinkEnd::Unknown);
            LinkSendOutcome::LinkUnknown
        }
        SendOutcome::Declined(r) => LinkSendOutcome::Declined(r),
    }
}

/// Extra sender rules for one session.
#[derive(Debug, Clone, Copy, Default)]
struct SessionRules {
    /// Links/messages: encrypted or nothing (spec §8).
    encrypted_only: bool,
    /// The peer must present this static key (the one pinned by the link).
    expected_key: Option<[u8; 32]>,
}

impl SessionRules {
    fn link(expected_key: Option<[u8; 32]>) -> Self {
        Self {
            encrypted_only: true,
            expected_key,
        }
    }
}

/// How the connection came about; a callback hello may say whether the peer encrypts.
#[derive(Debug, Clone, Copy)]
enum Route {
    Direct,
    Callback { crypto: Option<u8> },
}

/// Direct connect (when `direct`), else/then the callback fallback when `discovery` is set.
fn connect(
    peer: &Peer,
    discovery: Option<&Discovery>,
    direct: bool,
    progress: &mut dyn FnMut(Progress),
) -> Result<(TcpStream, Route), Error> {
    if direct {
        match TcpStream::connect_timeout(&peer.addr, DIRECT_CONNECT_TIMEOUT) {
            Ok(stream) => return Ok((stream, Route::Direct)),
            Err(e) if discovery.is_none() || peer.device.id.is_empty() => {
                return Err(Error::Unreachable(format!("{}: {e}", peer.addr)));
            }
            Err(_) => {}
        }
    }
    let discovery = discovery.ok_or_else(|| Error::Input("a callback needs discovery".into()))?;
    progress(Progress::Fallback);
    let (stream, hello) = connect_via_callback(peer, discovery)?;
    Ok((
        stream,
        Route::Callback {
            crypto: hello.crypto,
        },
    ))
}

/// Sender side of spec §6: listen on an ephemeral port, send `callback` datagrams for up to
/// [`CALLBACK_WINDOW`], and return the first connection that proves the token.
fn connect_via_callback(
    peer: &Peer,
    discovery: &Discovery,
) -> Result<(TcpStream, CallbackHello), Error> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let token = protocol::new_token();
    let ticket = discovery.request_callback(peer, port, &token);
    let start = Instant::now();
    let mut next_resend = start + CALLBACK_RESEND;
    loop {
        match listener.accept() {
            // Only the peer's known IP may connect back (spec §6 step 3); anything else is
            // closed before we read a byte. A wrong or silent client is dropped too.
            Ok((stream, from)) if same_ip(from.ip(), peer.addr.ip()) => {
                if let Ok(found) = check_callback_hello(stream, &token, &peer.device.id) {
                    return Ok(found);
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(_) => {} // e.g. ECONNABORTED: transient, retry until the window closes
        }
        let now = Instant::now();
        if now.duration_since(start) >= CALLBACK_WINDOW {
            return Err(Error::Unreachable(format!(
                "{} did not connect directly or back within {} s",
                peer.device.name,
                CALLBACK_WINDOW.as_secs()
            )));
        }
        if now >= next_resend {
            ticket.resend();
            next_resend = now + CALLBACK_RESEND;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn check_callback_hello(
    stream: TcpStream,
    token: &str,
    peer_id: &str,
) -> Result<(TcpStream, CallbackHello), Error> {
    stream.set_nonblocking(false)?; // accepted sockets may inherit non-blocking mode
    let mut reader = DeadlineReader {
        stream: &stream,
        deadline: Instant::now() + CALLBACK_HELLO_TIMEOUT,
    };
    let hello = protocol::read_callback_hello(&mut reader)?;
    if protocol::tokens_equal(&hello.token, token) && hello.id == peer_id {
        Ok((stream, hello))
    } else {
        Err(Error::Protocol("callback token mismatch".into()))
    }
}

/// Reads from a socket until one overall deadline, so a peer trickling one byte at a time
/// cannot hold the reader longer than that (slow-loris).
struct DeadlineReader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        (&mut &*self.stream).read(buf)
    }
}

/// Per-read timeout plus an optional overall deadline, shared between a session's readers
/// and changeable while they live (the sender clears the deadline once the Decision is in).
#[derive(Clone)]
struct Timing(Arc<Mutex<(Duration, Option<Instant>)>>);

impl Timing {
    fn new(per_read: Duration, deadline: Option<Instant>) -> Self {
        Self(Arc::new(Mutex::new((per_read, deadline))))
    }

    fn set(&self, per_read: Duration, deadline: Option<Instant>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = (per_read, deadline);
    }

    fn get(&self) -> (Duration, Option<Instant>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A socket reader that honours [`Timing`]: each read waits at most the per-read timeout
/// and never past the deadline (trickled bytes cannot extend it).
struct TimedStream {
    stream: TcpStream,
    timing: Timing,
}

impl TimedStream {
    fn new(stream: &TcpStream, timing: &Timing) -> std::io::Result<Self> {
        Ok(Self {
            stream: stream.try_clone()?,
            timing: timing.clone(),
        })
    }
}

impl Read for TimedStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let (per_read, deadline) = self.timing.get();
        let wait = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "no answer in time",
                    ));
                }
                per_read.min(left)
            }
            None => per_read,
        };
        self.stream.set_read_timeout(Some(wait))?;
        self.stream.read(buf)
    }
}

fn build_offer(me: &DeviceInfo, paths: &[PathBuf]) -> Result<Offer, Error> {
    if paths.is_empty() {
        return Err(Error::Input("no files to send".into()));
    }
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let meta = fs::metadata(path)?;
        if !meta.is_file() {
            return Err(Error::Input(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::Input(format!("{} has no file name", path.display())))?;
        files.push(FileEntry {
            name,
            size: meta.len(),
        });
    }
    Ok(Offer::files(me.clone(), files))
}

/// Which session version the sender uses (spec §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    Plaintext,
    /// `fallback`: if the peer closes right after our v1 hello (a v0 node), reconnect and
    /// speak v0.
    Encrypted {
        fallback: bool,
    },
}

/// `crypto`: what the peer advertised (`None` = unknown); `pinned`: we hold a key for its
/// id, so it is a v1 device and plaintext would be a downgrade.
fn plan(crypto: Option<u8>, pinned: bool, policy: CryptoPolicy) -> Plan {
    match crypto {
        Some(c) if c >= CRYPTO_VERSION => Plan::Encrypted { fallback: false },
        _ if pinned || !policy.allow_plaintext => Plan::Encrypted { fallback: false },
        Some(_) => Plan::Plaintext,
        None => Plan::Encrypted { fallback: true },
    }
}

/// Why the initiator's handshake did not complete.
enum Handshake {
    /// The peer closed (or reset) the connection without answering our v1 hello: a v0 node.
    PeerClosed,
    Failed(Error),
}

impl From<Error> for Handshake {
    fn from(e: Error) -> Self {
        Handshake::Failed(e)
    }
}

fn closed_by_peer(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
    )
}

/// Initiator side of spec §7.3 on a fresh connection: `HOPY 0x01` + message 1, read
/// message 2 (from `reader`, which bounds the time), check the responder (expected id, then
/// the trust store: a changed key aborts before we reveal anything), write message 3.
fn open_initiator(
    stream: &TcpStream,
    reader: &mut dyn Read,
    local: &Local,
    expected_id: Option<&str>,
) -> Result<(Cipher, SessionInfo, [u8; 32]), Handshake> {
    let io = |e: std::io::Error| Handshake::Failed(e.into());
    stream.set_nodelay(true).map_err(io)?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(io)?;
    let mut init = Initiator::new(&local.key)?;
    let mut first = Vec::new();
    protocol::write_hello_v1(&mut first)?;
    write_frame(&mut first, &init.write_msg1()?).map_err(io)?;
    match (&mut &*stream).write_all(&first) {
        Err(e) if closed_by_peer(&e) => return Err(Handshake::PeerClosed),
        other => other.map_err(io)?,
    }
    let msg2 = match read_frame(reader, MAX_HANDSHAKE_MESSAGE) {
        // An empty frame: a v1 receiver refusing for now (aborted-handshake limit, §7.3).
        Ok(Some(m)) if m.is_empty() => {
            return Err(Handshake::Failed(Error::Remote(
                "busy: the receiver is limiting connections, try again in a minute".into(),
            )));
        }
        Ok(Some(m)) => m,
        Ok(None) => return Err(Handshake::PeerClosed),
        Err(e) if closed_by_peer(&e) => return Err(Handshake::PeerClosed),
        Err(e) => return Err(io(e)),
    };
    let remote = init.read_msg2(&msg2)?;
    let peer = PeerKey::new(&remote.device, remote.fingerprint());
    if let Some(id) = expected_id.filter(|id| !id.is_empty())
        && peer.id != id
    {
        return Err(Handshake::Failed(Error::Crypto(format!(
            "the device at this address is not the one chosen ({})",
            remote.device.name
        ))));
    }
    let state = local.trust.state(&peer.id, &peer.fingerprint);
    if state == TrustState::KeyChanged {
        return Err(Handshake::Failed(Error::KeyChanged(remote.device.name)));
    }
    let msg3 = init.write_msg3(&local.device)?;
    write_frame(&mut &*stream, &msg3).map_err(io)?;
    let cipher = init.finish()?;
    let name_matches_known =
        state == TrustState::New && local.trust.name_taken_by_other(&peer.id, &peer.name);
    Ok((
        cipher,
        SessionInfo {
            encrypted: true,
            peer: Some(peer),
            trust: Some(state),
            sas: Some(remote.sas),
            name_matches_known,
        },
        remote.public,
    ))
}

/// The peer's static key and handshake name, when the session was encrypted.
type SessionPeer = Option<([u8; 32], String)>;

/// Picks v1 or v0 for this connection (spec §7.1) and runs the sender side.
#[allow(clippy::too_many_arguments)]
fn send_session(
    stream: TcpStream,
    route: Route,
    peer: &Peer,
    local: &Local,
    offer: &Offer,
    paths: &[PathBuf],
    rules: SessionRules,
    progress: &mut dyn FnMut(Progress),
) -> Result<(SendOutcome, SessionPeer), Error> {
    // A known id, or an address where a remembered device completed an encrypted transfer:
    // that device speaks v1, plaintext would be a downgrade (spec §7.1).
    let pinned = (!peer.device.id.is_empty() && local.trust.get(&peer.device.id).is_some())
        || local.trust.encrypted_at(peer.addr);
    let advertised = match route {
        Route::Direct => peer.crypto,
        Route::Callback { crypto } => crypto.max(peer.crypto),
    };
    let expected = Some(peer.device.id.as_str());
    let new_timing = || Timing::new(IO_TIMEOUT, Some(Instant::now() + local.session_deadline));
    let mut policy = local.policy;
    if rules.encrypted_only {
        policy.allow_plaintext = false;
    }
    let plan = plan(advertised, pinned, policy);
    let Plan::Encrypted { fallback } = plan else {
        progress(Progress::Session(SessionInfo::plaintext()));
        return send_over(
            stream,
            new_timing(),
            None,
            peer,
            local,
            offer,
            paths,
            progress,
        )
        .map(|o| (o, None));
    };
    let timing = new_timing();
    let mut timed = TimedStream::new(&stream, &timing)?;
    match open_initiator(&stream, &mut timed, local, expected) {
        Ok((cipher, info, public)) => {
            let peer_key = info.peer.clone();
            let name = peer_key
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_default();
            // Spec §8.4: nothing goes to a linked device that answers with another key. The
            // link stays: only its real peer (close, bye, silence) or this user ends it.
            let linked_elsewhere = |l: &Links| {
                peer_key.as_ref().is_some_and(|p| {
                    l.table
                        .for_peer(&p.id)
                        .is_some_and(|link| link.peer_key != public)
                })
            };
            if rules.expected_key.is_some_and(|k| k != public)
                || local.links.as_ref().is_some_and(linked_elsewhere)
            {
                return Err(Error::KeyChanged(name));
            }
            progress(Progress::Session(info));
            let secure = Some((cipher, peer_key));
            send_over(stream, timing, secure, peer, local, offer, paths, progress)
                .map(|o| (o, Some((public, name))))
        }
        Err(Handshake::PeerClosed) if fallback && matches!(route, Route::Direct) => {
            drop(stream);
            let stream = TcpStream::connect_timeout(&peer.addr, CONNECT_TIMEOUT)?;
            progress(Progress::Session(SessionInfo::plaintext()));
            send_over(
                stream,
                new_timing(),
                None,
                peer,
                local,
                offer,
                paths,
                progress,
            )
            .map(|o| (o, None))
        }
        Err(Handshake::PeerClosed) if advertised.unwrap_or(0) >= CRYPTO_VERSION => Err(
            Error::Protocol("connection closed during the encrypted handshake".into()),
        ),
        Err(Handshake::PeerClosed) => Err(Error::Unencrypted(format!(
            "{} cannot encrypt{}",
            peer.device.name,
            if pinned {
                " although it did before: possible downgrade attack"
            } else {
                " (old Hoppy version?)"
            }
        ))),
        // A remembered key that changed (KeyChanged) leaves any link as it is (spec §8.4).
        Err(Handshake::Failed(e)) => Err(e),
    }
}

/// Spec §3 from the sender's side, over an already-open connection (direct or callback),
/// in plaintext (`secure` = None, writes the v0 hello first) or inside the v1 session.
/// `timing` carries the session deadline (handshake + Decision, [`SESSION_DEADLINE`]).
#[allow(clippy::too_many_arguments)]
fn send_over(
    stream: TcpStream,
    timing: Timing,
    secure: Option<(Cipher, Option<PeerKey>)>,
    to: &Peer,
    local: &Local,
    offer: &Offer,
    paths: &[PathBuf],
    progress: &mut dyn FnMut(Progress),
) -> Result<SendOutcome, Error> {
    let total = offer.total_size();
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let timed = TimedStream::new(&stream, &timing)?;
    let (mut reader, mut writer, peer): (Box<dyn Read>, Box<dyn Write>, Option<PeerKey>) =
        match secure {
            None => {
                let mut w = BufWriter::with_capacity(CHUNK, stream.try_clone()?);
                protocol::write_hello(&mut w)?;
                (Box::new(BufReader::new(timed)), Box::new(w), None)
            }
            Some((cipher, peer)) => (
                Box::new(NoiseReader::new(BufReader::new(timed), cipher.clone())),
                Box::new(NoiseWriter::new(stream.try_clone()?, cipher)),
                peer,
            ),
        };

    protocol::write_json(&mut writer, offer)?;
    writer.flush()?;

    let (_, deadline) = timing.get();
    timing.set(DECISION_TIMEOUT, deadline);
    let decision: Decision = protocol::read_json(&mut reader)?;
    timing.set(IO_TIMEOUT, None);
    if !decision.accept {
        return Ok(SendOutcome::Declined(decision.reason));
    }
    // TOFU: remembered once a transfer was accepted, with the address it was reached at.
    if let Some(peer) = &peer
        && let Err(e) = local.trust.pin_at(peer, Some(to.addr))
    {
        progress(Progress::Warning(Warning::TrustNotSaved(e.to_string())));
    }

    let mut done = 0u64;
    let mut buf = vec![0u8; CHUNK];
    for (index, (path, entry)) in paths.iter().zip(&offer.files).enumerate() {
        progress(Progress::FileStarted {
            index,
            name: entry.name.clone(),
            size: entry.size,
        });
        let mut file = File::open(path)?;
        let mut hasher = Sha256::new();
        let mut remaining = entry.size;
        while remaining > 0 {
            let want = remaining.min(CHUNK as u64) as usize;
            let n = file.read(&mut buf[..want])?;
            if n == 0 {
                return Err(Error::Input(format!(
                    "{} shrank while sending",
                    path.display()
                )));
            }
            hasher.update(&buf[..n]);
            writer.write_all(&buf[..n])?;
            remaining -= n as u64;
            done += n as u64;
            progress(Progress::Bytes { done, total });
        }
        let hash: [u8; HASH_LEN] = hasher.finalize().into();
        writer.write_all(&hash)?;
        progress(Progress::FileDone { index, path: None });
    }
    writer.flush()?;

    let result: TransferResult = protocol::read_json(&mut reader)?;
    if result.ok {
        Ok(SendOutcome::Delivered)
    } else {
        Err(Error::Remote(
            result.error.unwrap_or_else(|| "unknown error".into()),
        ))
    }
}

/// The user's answer to [`ReceiveHandler::message_request`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAnswer {
    /// Declined, closed, timed out (the default).
    Decline,
    /// Deliver this message; ask again next time.
    Accept,
    /// Deliver it, and stop asking until this process exits (spec §8.3, memory only, bound
    /// to the peer's static key): on a link its `ai` becomes `auto` on this device; without a
    /// link the device goes into [`Links::message_trust`] (and its `ask` link, if any,
    /// becomes `auto`). See [`Links::stop_asking`].
    AcceptUntilExit,
}

impl MessageAnswer {
    pub fn accepted(self) -> bool {
        self != MessageAnswer::Decline
    }
}

impl From<bool> for MessageAnswer {
    /// `true` = [`MessageAnswer::Accept`] (ask again next time).
    fn from(yes: bool) -> Self {
        if yes {
            MessageAnswer::Accept
        } else {
            MessageAnswer::Decline
        }
    }
}

/// Decides whether to accept an incoming offer and observes progress.
pub trait ReceiveHandler: Send + Sync {
    /// Blocking; may ask the user. Return `false` to decline. `session` says whether the
    /// connection is encrypted, the sender's trust state (New/Known/Verified; KeyChanged
    /// offers never get here) and the SAS to show next to the question.
    fn decide(&self, offer: &Offer, from: SocketAddr, session: &SessionInfo) -> bool;
    fn progress(&self, _from: SocketAddr, _event: Progress) {}
    /// Called once per connection that got past the offer stage.
    fn finished(&self, _from: SocketAddr, _result: &Result<Vec<PathBuf>, Error>) {}
    /// An offer was declined without asking (spec §7.5): `reason` is `key_changed` (the
    /// sender's key is not the remembered one: warn, possible impersonation) or
    /// `encryption_required` (plaintext from a device known to encrypt, or plaintext not
    /// allowed).
    fn blocked(&self, _from: SocketAddr, _offer: &Offer, _session: &SessionInfo, _reason: &str) {}
    /// Something to tell the user (rate-limited by the core; spec §7.3, §7.5).
    fn warning(&self, _from: SocketAddr, _warning: &Warning) {}
    /// `true` if `decide` accepts without asking a person (`hoppy receive --yes`): such
    /// transfers do not remember the sender's key (trust on first use needs a human yes).
    fn auto_accepts(&self) -> bool {
        false
    }
    /// Spec §8.3 `open`: may `offer.sender` open a link with this device? Blocking; ask the
    /// user, showing the device, `session` (trust state, SAS) and the directions **from this
    /// device's view** (`RecvOnly` = "only receive from it"): `dir` for files, `msg` for
    /// messages (spec §8.6; `ai` `off` refuses messages whatever `msg` says). Default: decline.
    fn link_request(
        &self,
        _from: SocketAddr,
        _offer: &Offer,
        _session: &SessionInfo,
        _dir: LinkDir,
        _msg: LinkDir,
        _ai: LinkAi,
    ) -> bool {
        false
    }
    /// Spec §8.3: a message without a link, or on a link with `ai: ask`. Blocking; ask the
    /// user, showing the text (through `display_text`). `link`: the link it came on.
    /// [`MessageAnswer::AcceptUntilExit`] = the user also ticked "don't ask again until Hoppy
    /// closes": the core then calls [`Links::stop_asking`] (memory only). Not called for a
    /// message without a link from a device the user already stopped asking about
    /// ([`Links::messages_trusted`]).
    /// Default: decline.
    fn message_request(
        &self,
        _from: SocketAddr,
        _offer: &Offer,
        _session: &SessionInfo,
        _link: Option<&Link>,
        _message: &Message,
    ) -> MessageAnswer {
        MessageAnswer::Decline
    }
    /// A message was delivered to the inbox (notify the user, wake an AI client).
    fn message_received(&self, _from: SocketAddr, _entry: &InboxEntry) {}
    /// A link was opened by the peer and recorded (after `link_request` said yes).
    fn link_opened(&self, _from: SocketAddr, _link: &Link) {}
}

/// Accepts connections forever, one thread each, at most [`crate::guard::MAX_CONNECTIONS`]
/// at once ([`crate::guard::MAX_CONNECTIONS_PER_IP`] per source IP); a connection over a cap
/// is closed unread.
pub fn serve(
    listener: TcpListener,
    dir: PathBuf,
    local: Local,
    handler: Arc<dyn ReceiveHandler>,
) -> ! {
    let limit = ConnectionLimit::new();
    loop {
        match listener.accept() {
            Ok((stream, from)) => {
                let Some(permit) = limit.try_acquire(from.ip()) else {
                    drop(stream);
                    continue;
                };
                let dir = dir.clone();
                let handler = Arc::clone(&handler);
                let local = local.clone();
                thread::spawn(move || {
                    let _permit = permit;
                    let result = receive_one(stream, from, &dir, &local, handler.as_ref());
                    if let Some(result) = result {
                        handler.finished(from, &result);
                    }
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Receiver side of spec §6: makes `discovery` answer callback requests by connecting
/// back and receiving into `dir` with `handler` (which still decides: invariant 3).
pub fn accept_callbacks(
    discovery: &Discovery,
    dir: PathBuf,
    local: Local,
    handler: Arc<dyn ReceiveHandler>,
) {
    discovery.on_callback(Arc::new(move |request: CallbackRequest| {
        if let Some(result) = answer_callback(&request, &local, &dir, handler.as_ref()) {
            handler.finished(request.addr, &result);
        }
    }));
}

/// Connects to `request.addr`, sends the callback hello, then behaves like [`receive_one`].
pub fn answer_callback(
    request: &CallbackRequest,
    local: &Local,
    dir: &Path,
    handler: &dyn ReceiveHandler,
) -> Option<Result<Vec<PathBuf>, Error>> {
    let stream = TcpStream::connect_timeout(&request.addr, CALLBACK_CONNECT_TIMEOUT).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    let hello = CallbackHello {
        id: local.device.id.clone(),
        token: request.token.clone(),
        crypto: Some(CRYPTO_VERSION),
        links: local.links.as_ref().map(|_| LINKS_VERSION),
    };
    protocol::write_callback_hello(&mut &stream, &hello).ok()?;
    request.mark_connected();
    receive_one(stream, request.addr, dir, local, handler)
}

/// Handles a single connection (v0 or v1, chosen by the hello byte). Returns `None` if the
/// offer was declined or invalid.
pub fn receive_one(
    stream: TcpStream,
    from: SocketAddr,
    dir: &Path,
    local: &Local,
    handler: &dyn ReceiveHandler,
) -> Option<Result<Vec<PathBuf>, Error>> {
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    // One deadline for the hello and the first frames (spec §3, §7.2): a peer trickling a
    // byte every 29 s cannot hold one of the capped connection slots.
    let timing = Timing::new(
        IO_TIMEOUT,
        Some(Instant::now() + RECEIVER_HANDSHAKE_DEADLINE),
    );
    let mut timed = TimedStream::new(&stream, &timing).ok()?;
    // Unbuffered: nothing past the hello may be consumed before we know the version.
    let version = protocol::read_hello(&mut timed).ok()?;
    if version == VERSION_V1 {
        return receive_v1(stream, timed, timing, from, dir, local, handler);
    }
    // Without the transition allowance every v0 sender is refused, before its offer is read.
    if !local.policy.allow_plaintext {
        refuse_unread(&stream, timed, "encryption_required");
        return None;
    }
    let mut reader: Box<dyn Read> = Box::new(BufReader::with_capacity(CHUNK, timed));
    let first: serde_json::Value = protocol::read_json(&mut reader).ok()?;
    timing.set(IO_TIMEOUT, None);
    let mut writer: Box<dyn Write> = Box::new(stream);
    let Ok(offer) = serde_json::from_value::<Offer>(first) else {
        reject(&mut writer, "invalid_offer");
        return None;
    };
    let session = SessionInfo::plaintext();
    // A device whose key we hold speaks v1: plaintext from its id is a downgrade (or an
    // impersonation).
    if local.trust.get(&offer.sender.id).is_some() {
        // The specific reason stays local: an impostor learns nothing (spec §7.4).
        reject(&mut writer, "declined");
        report_blocked(
            local,
            handler,
            from,
            &offer,
            &session,
            "encryption_required",
        );
        return None;
    }
    let ctx = Ctx {
        from,
        dir,
        local,
        handler,
        remote_key: None,
    };
    let verdict = judge(&offer, None, local.links.as_ref().map(|l| &l.table));
    receive_offer(&mut reader, &mut writer, offer, session, verdict, &ctx)
}

fn reject(writer: &mut dyn Write, reason: &str) {
    let _ = protocol::write_json(writer, &Decision::reject(reason));
    let _ = writer.flush();
}

/// Answers `reason` without reading the offer, then discards what the sender still writes
/// (at most one JSON frame, within the deadline of `unread`): closing with unread bytes would
/// reset the connection and could drop the Decision before the sender reads it.
fn refuse_unread(stream: &TcpStream, unread: TimedStream, reason: &str) {
    reject(&mut &*stream, reason);
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = std::io::copy(
        &mut unread.take(u64::from(protocol::MAX_JSON_FRAME) + 4),
        &mut std::io::sink(),
    );
}

/// `handler.blocked`, at most once a minute per sender id and reason.
fn report_blocked(
    local: &Local,
    handler: &dyn ReceiveHandler,
    from: SocketAddr,
    offer: &Offer,
    session: &SessionInfo,
    reason: &str,
) {
    let key = format!("blocked:{}:{reason}", offer.sender.id);
    if local.guard().should_warn(&key, Instant::now()) {
        handler.blocked(from, offer, session, reason);
    }
}

/// `handler.warning(HandshakeAborts)`, at most once a minute per source IP.
fn report_aborts(local: &Local, handler: &dyn ReceiveHandler, from: SocketAddr, recent: usize) {
    let key = format!("aborts:{}", from.ip().to_canonical());
    if local.guard().should_warn(&key, Instant::now()) {
        handler.warning(from, &Warning::HandshakeAborts { recent });
    }
}

/// Responder side of spec §7.3, then the offer (§7.4: any other first frame is an invalid
/// offer). Sessions that end
/// after message 2 without a first frame count as aborted handshakes ([`Guard`]).
fn receive_v1(
    stream: TcpStream,
    mut timed: TimedStream,
    timing: Timing,
    from: SocketAddr,
    dir: &Path,
    local: &Local,
    handler: &dyn ReceiveHandler,
) -> Option<Result<Vec<PathBuf>, Error>> {
    let ip = from.ip().to_canonical();
    let started = Instant::now();
    let admitted = local.guard().admit(ip, started);
    let msg1 = read_frame(&mut timed, MAX_HANDSHAKE_MESSAGE).ok()??;
    if let Err(refused) = admitted {
        // An empty frame instead of message 2: "busy, not now" (never read as a v0 close).
        let _ = write_frame(&mut &stream, &[]);
        report_aborts(local, handler, from, refused.recent);
        return None;
    }
    let mut resp = Responder::new(&local.key).ok()?;
    resp.read_msg1(&msg1).ok()?;
    let msg2 = resp.write_msg2(&local.device).ok()?;
    write_frame(&mut &stream, &msg2).ok()?;

    // From here on the sender knows this session's code: ending before the first frame is
    // an aborted handshake.
    let opened = (|| {
        let msg3 = read_frame(&mut timed, MAX_HANDSHAKE_MESSAGE).ok()??;
        let remote = resp.read_msg3(&msg3).ok()?;
        let cipher = resp.finish().ok()?;
        let mut reader: Box<dyn Read> = Box::new(NoiseReader::new(
            BufReader::with_capacity(CHUNK, timed),
            cipher.clone(),
        ));
        let first: serde_json::Value = protocol::read_json(&mut reader).ok()?;
        Some((remote, cipher, reader, first))
    })();
    let Some((remote, cipher, mut reader, first)) = opened else {
        let recent = local.guard().record_abort(ip, Instant::now());
        if recent >= MAX_ABORTS_PER_IP {
            report_aborts(local, handler, from, recent);
        }
        return None;
    };
    timing.set(IO_TIMEOUT, None);

    let peer = PeerKey::new(&remote.device, remote.fingerprint());
    let state = local.trust.state(&peer.id, &peer.fingerprint);
    let session = SessionInfo {
        encrypted: true,
        peer: Some(peer.clone()),
        trust: Some(state),
        sas: Some(remote.sas),
        name_matches_known: state == TrustState::New
            && local.trust.name_taken_by_other(&peer.id, &peer.name),
    };
    let mut writer: Box<dyn Write> = Box::new(NoiseWriter::new(stream, cipher));

    let offer: Offer = match serde_json::from_value(first) {
        Ok(o) => o,
        Err(_) => {
            reject(&mut writer, "invalid_offer");
            return None;
        }
    };
    // Spec §8.3 order: shape (incl. the handshake's id), KeyChanged, then the link rules.
    let verdict = judge(
        &offer,
        Some(RemoteEnd {
            id: &peer.id,
            key: &remote.public,
            trust: state,
        }),
        local.links.as_ref().map(|l| &l.table),
    );
    let ctx = Ctx {
        from,
        dir,
        local,
        handler,
        remote_key: Some(remote.public),
    };
    receive_offer(&mut reader, &mut writer, offer, session, verdict, &ctx)
}

/// What a connection's offer is handled with.
struct Ctx<'a> {
    from: SocketAddr,
    dir: &'a Path,
    local: &'a Local,
    handler: &'a dyn ReceiveHandler,
    /// The sender's static key (v1 sessions).
    remote_key: Option<[u8; 32]>,
}

/// Common to v0 and v1 once the offer is read and judged ([`judge`]): ask, receive, answer.
fn receive_offer(
    reader: &mut Box<dyn Read>,
    writer: &mut Box<dyn Write>,
    offer: Offer,
    session: SessionInfo,
    verdict: Verdict,
    ctx: &Ctx<'_>,
) -> Option<Result<Vec<PathBuf>, Error>> {
    match verdict {
        Verdict::Reject(reason) => {
            reject(writer, reason);
            None
        }
        Verdict::Blocked => {
            // The specific reason stays local: an impostor learns nothing (spec §7.4).
            reject(writer, "declined");
            report_blocked(
                ctx.local,
                ctx.handler,
                ctx.from,
                &offer,
                &session,
                "key_changed",
            );
            None
        }
        Verdict::AskFiles(names) => {
            if !ctx.handler.decide(&offer, ctx.from, &session) {
                reject(writer, "declined");
                return None;
            }
            pin_on_yes(ctx, &session);
            accept_and_receive(reader, writer, &offer, &names, ctx)
        }
        link_verdict => receive_link_offer(reader, writer, offer, session, link_verdict, ctx),
    }
}

/// TOFU: remembered once a person accepted (never on automatic accepts).
fn pin_on_yes(ctx: &Ctx<'_>, session: &SessionInfo) {
    if let Some(peer) = &session.peer
        && !ctx.handler.auto_accepts()
        && let Err(e) = ctx.local.trust.pin(peer)
    {
        ctx.handler
            .warning(ctx.from, &Warning::TrustNotSaved(e.to_string()));
    }
}

fn accept(writer: &mut Box<dyn Write>) -> Result<(), Error> {
    protocol::write_json(writer, &Decision::accept())?;
    writer.flush()?;
    Ok(())
}

/// Decision accept, the files, then the Result.
fn accept_and_receive(
    reader: &mut Box<dyn Read>,
    writer: &mut Box<dyn Write>,
    offer: &Offer,
    names: &[String],
    ctx: &Ctx<'_>,
) -> Option<Result<Vec<PathBuf>, Error>> {
    if let Err(e) = accept(writer) {
        return Some(Err(e));
    }
    let result = receive_files(reader, offer, names, ctx.dir, ctx.from, ctx.handler);
    let reply = match &result {
        Ok(_) => TransferResult {
            ok: true,
            error: None,
        },
        Err(e) => TransferResult {
            ok: false,
            error: Some(e.to_string()),
        },
    };
    let _ = protocol::write_json(writer, &reply);
    let _ = writer.flush();
    if let Ok(saved) = &result {
        note_channel_files(offer, saved, ctx); // after the Result, like Kotlin and Python
    }
    Some(result)
}

/// Spec §8.5: a delivered files offer that carried a `channel` becomes a files note in that
/// channel of the inbox (published names, no contents), so the reader of the channel learns
/// the files arrived. Only v1 sessions carry a channel (`validate`), only nodes with links
/// keep an inbox.
fn note_channel_files(offer: &Offer, saved: &[PathBuf], ctx: &Ctx<'_>) {
    let (Some(channel), Some(links)) = (offer.channel.as_deref(), ctx.local.links.as_ref()) else {
        return;
    };
    if ctx.remote_key.is_none() || saved.is_empty() {
        return;
    }
    let names = saved
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    let link_id = offer.link.as_ref().map(|l| l.id.as_str());
    links.inbox.push_entry(
        &offer.sender.id,
        &offer.sender.name,
        link_id,
        channel,
        InboxKind::Files {
            names,
            dir: ctx.dir.to_path_buf(),
        },
        "",
    );
}

/// Decision accept + Result ok, no file loop (spec §8.3 open/close/message).
fn accept_without_files(writer: &mut Box<dyn Write>) {
    if accept(writer).is_ok() {
        let ok = TransferResult {
            ok: true,
            error: None,
        };
        let _ = protocol::write_json(writer, &ok);
        let _ = writer.flush();
    }
}

/// Spec §8.3 after [`judge`] (so the offer came in a v1 session on a node with links).
/// Returns `Some` only for files sent on a link; open/close/messages end here.
fn receive_link_offer(
    reader: &mut Box<dyn Read>,
    writer: &mut Box<dyn Write>,
    offer: Offer,
    session: SessionInfo,
    verdict: Verdict,
    ctx: &Ctx<'_>,
) -> Option<Result<Vec<PathBuf>, Error>> {
    let (from, handler) = (ctx.from, ctx.handler);
    let (Some(links), Some(key), Some(peer)) =
        (&ctx.local.links, ctx.remote_key, session.peer.as_ref())
    else {
        reject(writer, "declined"); // unreachable: `judge` needs all three for these verdicts
        return None;
    };
    match verdict {
        Verdict::AskLink { dir, msg, ai } => {
            let id = offer
                .link
                .as_ref()
                .map(|f| f.id.clone())
                .unwrap_or_default();
            if !handler.link_request(from, &offer, &session, dir, msg, ai) {
                reject(writer, "declined");
                return None;
            }
            let link = Link::new(&id, &peer.id, &peer.name, key, dir, ai, false).with_msg(msg);
            if links.table.insert(link.clone()).is_err() {
                reject(writer, "busy"); // filled up (or the id got taken) while asking
                return None;
            }
            pin_on_yes(ctx, &session);
            accept_without_files(writer);
            handler.link_opened(from, &link);
            None
        }
        Verdict::Close => {
            if let Some(field) = &offer.link {
                links.table.close_from(&field.id, &key);
            }
            accept_without_files(writer);
            None
        }
        Verdict::AskMessage(link) => {
            let message = offer.message.as_ref()?;
            // Without a link: the user may have stopped the questions for this device (id +
            // this very key; `judge` already blocked KeyChanged and a linked id with another
            // key). On an `ask` link only the link's own `ai` counts.
            if link.is_some() || !links.messages_trusted(&peer.id, &key) {
                match handler.message_request(from, &offer, &session, link.as_ref(), message) {
                    MessageAnswer::Decline => {
                        reject(writer, "declined");
                        return None;
                    }
                    MessageAnswer::Accept => {}
                    MessageAnswer::AcceptUntilExit => {
                        links.stop_asking(&peer.id, &key, link.as_ref());
                    }
                }
                pin_on_yes(ctx, &session);
            }
            if let Some(link) = &link {
                links.table.touch(&link.id, Instant::now());
            }
            deliver_message(
                writer,
                links,
                peer,
                link.as_ref().map(|l| l.id.as_str()),
                offer.channel.as_deref(),
                message,
                ctx,
            );
            None
        }
        Verdict::DeliverMessage(link) => {
            let message = offer.message.as_ref()?;
            links.table.touch(&link.id, Instant::now());
            let channel = offer.channel.as_deref();
            deliver_message(writer, links, peer, Some(&link.id), channel, message, ctx);
            None
        }
        Verdict::LinkFiles(link, names) => {
            // Files on the link: accepted without asking (the user opted in at `open`).
            links.table.touch(&link.id, Instant::now());
            accept_and_receive(reader, writer, &offer, &names, ctx)
        }
        Verdict::Reject(_) | Verdict::Blocked | Verdict::AskFiles(_) => {
            reject(writer, "declined"); // handled by `receive_offer`
            None
        }
    }
}

/// Decision accept, inbox, notification, Result ok.
fn deliver_message(
    writer: &mut Box<dyn Write>,
    links: &Links,
    peer: &PeerKey,
    link_id: Option<&str>,
    channel: Option<&str>,
    message: &Message,
    ctx: &Ctx<'_>,
) {
    if accept(writer).is_err() {
        return;
    }
    let entry = links.inbox.push_entry(
        &peer.id,
        &peer.name,
        link_id,
        channel.unwrap_or(""),
        InboxKind::Message(message.kind),
        &message.text,
    );
    let ok = TransferResult {
        ok: true,
        error: None,
    };
    let _ = protocol::write_json(writer, &ok);
    let _ = writer.flush();
    ctx.handler.message_received(ctx.from, &entry);
}

fn receive_files(
    reader: &mut impl Read,
    offer: &Offer,
    names: &[String],
    dir: &Path,
    from: SocketAddr,
    handler: &dyn ReceiveHandler,
) -> Result<Vec<PathBuf>, Error> {
    fs::create_dir_all(dir)?;
    let total = offer.total_size();
    let mut done = 0u64;
    let mut saved = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut buf = vec![0u8; CHUNK];

    for (index, (entry, name)) in offer.files.iter().zip(names).enumerate() {
        handler.progress(
            from,
            Progress::FileStarted {
                index,
                name: name.clone(),
                size: entry.size,
            },
        );
        let mut out = PartFile::create(dir, &format!("{name}.hoppy-part"))?;
        let mut hasher = Sha256::new();
        let mut remaining = entry.size;
        while remaining > 0 {
            let want = remaining.min(CHUNK as u64) as usize;
            let n = reader.read(&mut buf[..want])?;
            if n == 0 {
                return Err(Error::Protocol("connection closed mid-file".into()));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            remaining -= n as u64;
            done += n as u64;
            handler.progress(from, Progress::Bytes { done, total });
        }
        let mut expected = [0u8; HASH_LEN];
        reader.read_exact(&mut expected)?;
        let actual: [u8; HASH_LEN] = hasher.finalize().into();
        if actual != expected {
            failed.push(name.clone());
            handler.progress(from, Progress::FileDone { index, path: None });
            continue; // PartFile drop deletes the partial file; stream is still in sync.
        }
        let Published {
            path: final_path,
            part_left,
        } = out.commit(dir, name)?;
        if let Some((part, e)) = part_left {
            handler.warning(
                from,
                &Warning::PartNotRemoved {
                    path: part,
                    error: e.to_string(),
                },
            );
        }
        handler.progress(
            from,
            Progress::FileDone {
                index,
                path: Some(final_path.clone()),
            },
        );
        saved.push(final_path);
    }

    if failed.is_empty() {
        Ok(saved)
    } else {
        Err(Error::Remote(format!(
            "hash mismatch: {}",
            failed.join(", ")
        )))
    }
}

/// A temporary file deleted on drop unless committed.
/// The handle is closed before rename/delete because Windows forbids both on open files.
struct PartFile {
    path: PathBuf,
    file: Option<BufWriter<File>>,
    committed: bool,
}

impl PartFile {
    /// Creates the first free `name`, `name (1)`, … in `dir` (exclusive create, so two
    /// parallel receives of the same name never share a part file).
    fn create(dir: &Path, name: &str) -> Result<Self, Error> {
        for path in candidate_paths(dir, name) {
            match File::create_new(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(BufWriter::with_capacity(CHUNK, file)),
                        committed: false,
                    });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!("candidate_paths is endless")
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), Error> {
        self.file
            .as_mut()
            .expect("open until commit")
            .write_all(data)?;
        Ok(())
    }

    /// Publishes the verified file as the first free `name`, `name (1)`, … in `dir`, never
    /// replacing an existing file (spec §4), and returns where it went, with the error if the
    /// `.hoppy-part` name could not be removed afterwards (the file itself is published).
    fn commit(mut self, dir: &Path, name: &str) -> Result<Published, Error> {
        let mut writer = self.file.take().expect("open until commit");
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        let published = publish_no_replace(&self.path, dir, name)?;
        self.committed = true;
        Ok(published)
    }
}

/// Where [`publish_no_replace`] put a file.
#[derive(Debug)]
struct Published {
    path: PathBuf,
    /// The part name is still there (after a retry): e.g. an antivirus held it open on
    /// Windows. Only clutter; the caller reports it ([`Warning::PartNotRemoved`]).
    part_left: Option<(PathBuf, std::io::Error)>,
}

/// Serialises the fallback publish of [`publish_no_replace`] within this process.
static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

/// Moves `from` to the first free `name`, `name (1)`, … in `dir` without ever overwriting.
/// A plain "exists? then rename" races: two receives of the same name pick the same target
/// and the second rename replaces the first file (on every OS). A hard link fails with
/// `AlreadyExists` instead, so each receive gets its own name; then the part name is removed
/// (retried once). Filesystems without hard links (FAT/exFAT, some shares) fall back to
/// [`publish_locked`].
fn publish_no_replace(from: &Path, dir: &Path, name: &str) -> Result<Published, Error> {
    for to in candidate_paths(dir, name) {
        match fs::hard_link(from, &to) {
            Ok(()) => {
                // Both names point at the data now; a leftover part name is only clutter.
                let part_left = remove_part(from).err().map(|e| (from.to_path_buf(), e));
                return Ok(Published {
                    path: to,
                    part_left,
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => {
                if publish_locked(from, &to)? {
                    return Ok(Published {
                        path: to,
                        part_left: None,
                    });
                }
            }
        }
    }
    unreachable!("candidate_paths is endless")
}

/// Removes the part name after a hard-link publish, once more after a short pause if the
/// first try fails (Windows antivirus scanners briefly hold new files open).
fn remove_part(part: &Path) -> std::io::Result<()> {
    let attempt = || match fs::remove_file(part) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    };
    attempt().or_else(|_| {
        thread::sleep(Duration::from_millis(200));
        attempt()
    })
}

/// Fallback of [`publish_no_replace`]: renames `from` to `to` only if nothing is there (not
/// even a dangling symlink). `Ok(false)` = taken, try the next name. Linux and Apple systems
/// rename atomically without replacing (`renameat2(RENAME_NOREPLACE)`,
/// `renamex_np(RENAME_EXCL)`), which also holds against other processes. Elsewhere (Windows,
/// filesystems without that flag) it checks and renames under [`PUBLISH_LOCK`]: safe within
/// this process, but another program creating the same name in between could be replaced.
fn publish_locked(from: &Path, to: &Path) -> Result<bool, Error> {
    if let Some(renamed) = rename_no_replace(from, to)? {
        return Ok(renamed);
    }
    let _guard = PUBLISH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if fs::symlink_metadata(to).is_ok() {
        return Ok(false);
    }
    fs::rename(from, to)?;
    Ok(true)
}

/// An atomic rename that fails if `to` exists: `Some(true)` renamed, `Some(false)` taken,
/// `None` = not available on this system or filesystem.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<Option<bool>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))
    };
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both arguments are valid NUL-terminated paths that outlive the call.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    // SAFETY: as above.
    #[cfg(target_vendor = "apple")]
    let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        return Ok(Some(true));
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EEXIST) => Ok(Some(false)),
        // EPERM: a sandbox (e.g. an older seccomp profile) that blocks the syscall.
        Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP | libc::EPERM) => Ok(None),
        _ => Err(e),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_no_replace(_from: &Path, _to: &Path) -> std::io::Result<Option<bool>> {
    Ok(None)
}

impl Drop for PartFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_plan() {
        let allow = CryptoPolicy {
            allow_plaintext: true,
        };
        let strict = CryptoPolicy {
            allow_plaintext: false,
        };
        let enc = |fallback| Plan::Encrypted { fallback };
        assert_eq!(plan(Some(1), false, allow), enc(false));
        assert_eq!(plan(Some(2), false, allow), enc(false), "future versions");
        assert_eq!(plan(Some(0), false, allow), Plan::Plaintext, "old app");
        assert_eq!(
            plan(Some(0), true, allow),
            enc(false),
            "known key: no downgrade"
        );
        assert_eq!(
            plan(None, false, allow),
            enc(true),
            "typed address: try v1 first"
        );
        assert_eq!(plan(None, true, allow), enc(false));
        assert_eq!(plan(Some(0), false, strict), enc(false));
        assert_eq!(plan(None, false, strict), enc(false));
    }

    /// Many receives of the same name publishing at the same instant: each file keeps its
    /// own name and content, nothing is overwritten, no part file is left behind.
    fn concurrent_publish(publish: fn(&Path, &Path, &str) -> Result<PathBuf, Error>) {
        const N: usize = 12;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"already here").unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(N));
        let threads: Vec<_> = (0..N)
            .map(|i| {
                let dir = dir.path().to_path_buf();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let part = dir.join(format!("part{i}"));
                    fs::write(&part, format!("content {i}")).unwrap();
                    barrier.wait();
                    publish(&part, &dir, "a.txt").unwrap()
                })
            })
            .collect();
        let mut paths: Vec<PathBuf> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), N, "every publish got its own name");
        let mut contents: Vec<String> = paths
            .iter()
            .map(|p| fs::read_to_string(p).unwrap())
            .collect();
        contents.sort();
        let mut expected: Vec<String> = (0..N).map(|i| format!("content {i}")).collect();
        expected.sort();
        assert_eq!(contents, expected, "no file was overwritten");
        assert_eq!(
            fs::read(dir.path().join("a.txt")).unwrap(),
            b"already here",
            "the existing file is untouched"
        );
        let left = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left, N + 1, "part files are gone");
    }

    #[test]
    fn concurrent_publish_never_overwrites() {
        concurrent_publish(|from, dir, name| {
            let p = publish_no_replace(from, dir, name)?;
            assert!(p.part_left.is_none());
            Ok(p.path)
        });
    }

    #[test]
    fn concurrent_publish_without_hard_links_never_overwrites() {
        fn locked_only(from: &Path, dir: &Path, name: &str) -> Result<PathBuf, Error> {
            for to in candidate_paths(dir, name) {
                if publish_locked(from, &to)? {
                    return Ok(to);
                }
            }
            unreachable!()
        }
        concurrent_publish(locked_only);
    }

    /// The fallback rename never replaces a file, even one another process created.
    #[test]
    fn fallback_rename_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let (part, taken, free) = (
            dir.path().join("p.hoppy-part"),
            dir.path().join("a.txt"),
            dir.path().join("a (1).txt"),
        );
        fs::write(&part, b"new").unwrap();
        fs::write(&taken, b"old").unwrap();
        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        assert_eq!(rename_no_replace(&part, &taken).unwrap(), Some(false));
        assert!(!publish_locked(&part, &taken).unwrap());
        assert_eq!(fs::read(&taken).unwrap(), b"old");
        assert!(publish_locked(&part, &free).unwrap());
        assert_eq!(fs::read(&free).unwrap(), b"new");
        assert!(!part.exists());
        // Removing a part name that is already gone is fine.
        remove_part(&part).unwrap();
    }
}
