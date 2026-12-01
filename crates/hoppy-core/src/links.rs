//! Links and messages (spec §8, ADR 0012): the in-memory link table and message inbox.
//!
//! A [`Link`] is the tuple *(id, peer device id, peer static key, directions, ai)*; the
//! directions of files ([`Link::dir`]) and of messages ([`Link::msg`]) may differ (spec §8.6). Links
//! are **never persisted**: a restart ends them. They end on `close`, on the peer's `bye`,
//! after [`LINK_IDLE`] without a sign of life from the peer (a datagram, or a session on the
//! link), and on `link_unknown`. A session that claims a linked peer's id with another key is
//! refused ([`Verdict::Blocked`]) but does not end the link: `bye` and the idle rule are
//! unauthenticated, so a LAN attacker can end a link early (denial of service) but never use
//! it. [`LinkTable::watch`] connects a table to [`Discovery`] for the datagram rules and
//! prunes idle links every few seconds; lookups prune too ([`LinkTable::prune`]).
//!
//! [`judge`] is the receiver's decision table (spec §8.3, in the spec's order); the
//! `receiver_cases` vectors check it against the Kotlin and Python implementations.
//!
//! The [`Inbox`] keeps delivered messages (≤ [`INBOX_MAX_MESSAGES`], ≤ [`INBOX_MAX_BYTES`],
//! oldest dropped first) for UIs, the CLI and the MCP server; it is never written to disk.
//! Each entry carries its channel (spec §8.5); [`Inbox::take`] gives a channel's entries to
//! one reader, and delivered files offers with a `channel` become [`InboxKind::Files`] notes.
//! Message text is untrusted data from another device: show it through
//! [`crate::sanitize::display_text`], never execute it.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use crate::crypto;
use crate::discovery::{Discovery, PeerWatch};
use crate::protocol::{self, LinkAi, LinkDir, LinkOp, Offer, TextKind};
use crate::sanitize::sanitize_file_name;
use crate::trust::TrustState;

/// Links per node (spec §8.3).
pub const MAX_LINKS: usize = 8;
/// A link ends after this long without a discovery datagram from the peer (spec §8.4).
pub const LINK_IDLE: Duration = Duration::from_secs(60);
/// How often a watched table ([`LinkTable::watch`]) drops idle links on its own, so UIs and
/// `on_end` hooks do not wait for the next lookup.
pub const PRUNE_EVERY: Duration = Duration::from_secs(5);
/// Inbox bounds (spec §8.3).
pub const INBOX_MAX_MESSAGES: usize = 256;
pub const INBOX_MAX_BYTES: usize = 4 << 20;

/// One open link, as this device sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// 32 lowercase hex characters, chosen by the opener.
    pub id: String,
    pub peer_id: String,
    /// Display only (from the handshake).
    pub peer_name: String,
    /// The peer's static public key from the session that opened the link: every `use`
    /// and `close` must come from a session with this key.
    pub peer_key: [u8; 32],
    /// Direction of **files**, seen from **this** device.
    pub dir: LinkDir,
    /// Direction of **messages**, seen from this device (spec §8.6; the same as `dir` when the
    /// `open` had no `msg`). `ai` `off` still refuses every message.
    pub msg: LinkDir,
    pub ai: LinkAi,
    /// This device sent the `open`.
    pub opened_by_me: bool,
    pub created: Instant,
    /// Wall-clock creation time, for UIs (seconds since the Unix epoch).
    pub created_unix: u64,
    /// Last sign of life of the peer (a valid announce, query or callback datagram from its
    /// id, or an accepted session on this link).
    pub last_seen: Instant,
}

impl Link {
    /// A link record for a session with `peer_key` (fresh `created`/`last_seen`); messages go
    /// the same way as files (see [`Link::with_msg`]).
    pub fn new(
        id: &str,
        peer_id: &str,
        peer_name: &str,
        peer_key: [u8; 32],
        dir: LinkDir,
        ai: LinkAi,
        opened_by_me: bool,
    ) -> Self {
        let now = Instant::now();
        Self {
            id: id.to_string(),
            peer_id: peer_id.to_string(),
            peer_name: peer_name.to_string(),
            peer_key,
            dir,
            msg: dir,
            ai,
            opened_by_me,
            created: now,
            created_unix: crate::trust::unix_now(),
            last_seen: now,
        }
    }

    /// Sets the messages direction (spec §8.6), seen from this device.
    pub fn with_msg(mut self, msg: LinkDir) -> Self {
        self.msg = msg;
        self
    }

    /// May this device send messages on the link (direction and `ai`)?
    pub fn can_send_messages(&self) -> bool {
        self.msg.can_send() && self.ai != LinkAi::Off
    }

    /// The peer's key fingerprint (spec §7.5), for UIs.
    pub fn peer_fingerprint(&self) -> String {
        crypto::fingerprint(&self.peer_key)
    }
}

/// A fresh link id (128 bits from the OS CSPRNG, 32 lowercase hex characters).
pub fn new_link_id() -> String {
    protocol::new_token()
}

/// Why a link left the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEnd {
    /// This device's user (or app) closed it.
    Closed,
    /// The peer sent `close`.
    ClosedByPeer,
    /// No datagram from the peer for [`LINK_IDLE`].
    Idle,
    /// The peer sent `bye` (switched off, stopped receiving).
    Bye,
    /// Not produced any more: a session with another key is refused and the link stays
    /// (spec §8.4). Kept so UIs that name every reason keep compiling.
    KeyChanged,
    /// An accepted `open` with the same device replaced it.
    Replaced,
    /// The peer answered `link_unknown` (it restarted or dropped the link).
    Unknown,
}

/// Why [`LinkTable::insert`] refused a link; the receiver answers `busy` (spec §8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRoom {
    /// Already [`MAX_LINKS`] links with other devices.
    Full,
    /// A link with another device holds this id (never replaced).
    IdTaken,
}

/// Called after a link ended (outside the table lock).
pub type LinkEndHook = Arc<dyn Fn(&Link, LinkEnd) + Send + Sync>;

#[derive(Default)]
struct TableState {
    links: Vec<Link>,
    watch: Option<PeerWatch>,
    on_end: Option<LinkEndHook>,
    /// A [`PRUNE_EVERY`] pruner thread runs for this table.
    pruner: bool,
}

/// Thread-safe, cheap to clone (shared state). At most [`MAX_LINKS`] links and one per peer
/// device id.
#[derive(Clone, Default)]
pub struct LinkTable(Arc<Mutex<TableState>>);

impl std::fmt::Debug for LinkTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkTable")
            .field("links", &self.lock().links.len())
            .finish_non_exhaustive()
    }
}

impl LinkTable {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, TableState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Uses `discovery` for the 60 s idle rule (its last datagram per peer id) and ends a
    /// peer's link at once when it sends `bye`. Replaces the discovery's peer-gone hook.
    /// Also starts a light thread that prunes idle links every [`PRUNE_EVERY`] (it holds
    /// only a weak reference and stops when the table is dropped).
    pub fn watch(&self, discovery: &Discovery) {
        let start_pruner = {
            let mut st = self.lock();
            st.watch = Some(discovery.watch());
            !std::mem::replace(&mut st.pruner, true)
        };
        let table = self.clone();
        discovery.on_peer_gone(Arc::new(move |id: &str| {
            table.end_peer(id, LinkEnd::Bye);
        }));
        if start_pruner {
            let weak = Arc::downgrade(&self.0);
            let spawned = std::thread::Builder::new()
                .name("hoppy-link-pruner".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(PRUNE_EVERY);
                        let Some(inner) = weak.upgrade() else { return };
                        LinkTable(inner).prune(Instant::now());
                    }
                });
            if spawned.is_err() {
                self.lock().pruner = false; // lookups still prune
            }
        }
    }

    /// Called with every link that ends (any [`LinkEnd`]), e.g. to notify the user.
    pub fn on_end(&self, hook: LinkEndHook) {
        self.lock().on_end = Some(hook);
    }

    fn notify(&self, ended: &[(Link, LinkEnd)]) {
        if ended.is_empty() {
            return;
        }
        let hook = self.lock().on_end.clone();
        if let Some(hook) = hook {
            for (link, why) in ended {
                hook(link, *why);
            }
        }
    }

    /// Ends links whose peer was silent for [`LINK_IDLE`] (using the watched discovery, if
    /// any). Returns the links that ended. Lookups call this too.
    pub fn prune(&self, now: Instant) -> Vec<Link> {
        let watch = self.lock().watch.clone();
        match watch {
            Some(w) => self.prune_with(now, |id| w.last_heard(id)),
            None => self.prune_with(now, |_| None),
        }
    }

    /// [`Self::prune`] with an explicit "last datagram from this peer id" source (tests,
    /// other transports).
    pub fn prune_with(
        &self,
        now: Instant,
        last_heard: impl Fn(&str) -> Option<Instant>,
    ) -> Vec<Link> {
        let ended: Vec<(Link, LinkEnd)> = {
            let mut st = self.lock();
            let mut ended = Vec::new();
            st.links.retain_mut(|l| {
                if let Some(t) = last_heard(&l.peer_id)
                    && t > l.last_seen
                {
                    l.last_seen = t;
                }
                let alive = now.saturating_duration_since(l.last_seen) < LINK_IDLE;
                if !alive {
                    ended.push((l.clone(), LinkEnd::Idle));
                }
                alive
            });
            ended
        };
        self.notify(&ended);
        ended.into_iter().map(|(l, _)| l).collect()
    }

    /// Active links, oldest first.
    pub fn list(&self) -> Vec<Link> {
        self.prune(Instant::now());
        self.lock().links.clone()
    }

    pub fn get(&self, id: &str) -> Option<Link> {
        self.prune(Instant::now());
        self.lock().links.iter().find(|l| l.id == id).cloned()
    }

    /// The link with this peer device, if any (at most one).
    pub fn for_peer(&self, peer_id: &str) -> Option<Link> {
        self.prune(Instant::now());
        self.lock()
            .links
            .iter()
            .find(|l| l.peer_id == peer_id)
            .cloned()
    }

    /// `false` if a new link with `peer_id` would exceed [`MAX_LINKS`].
    pub fn has_room_for(&self, peer_id: &str) -> bool {
        self.room_for(None, peer_id).is_ok()
    }

    /// Could an `open` with link `id` from `peer_id` be recorded now? (Spec §8.3: at most
    /// [`MAX_LINKS`], one per device, an id held by another device is never replaced.)
    pub fn room_for(&self, id: Option<&str>, peer_id: &str) -> Result<(), NoRoom> {
        self.prune(Instant::now());
        Self::room_in(&self.lock().links, id, peer_id)
    }

    fn room_in(links: &[Link], id: Option<&str>, peer_id: &str) -> Result<(), NoRoom> {
        if id.is_some_and(|id| links.iter().any(|l| l.id == id && l.peer_id != peer_id)) {
            return Err(NoRoom::IdTaken);
        }
        if links.len() >= MAX_LINKS && !links.iter().any(|l| l.peer_id == peer_id) {
            return Err(NoRoom::Full);
        }
        Ok(())
    }

    /// Records `link`, replacing the older link with the same peer device. Refused (nothing
    /// changes) at [`MAX_LINKS`] links with other devices, or when another device's link
    /// holds the same id.
    pub fn insert(&self, link: Link) -> Result<(), NoRoom> {
        self.prune(Instant::now());
        let ended: Vec<(Link, LinkEnd)> = {
            let mut st = self.lock();
            Self::room_in(&st.links, Some(&link.id), &link.peer_id)?;
            let mut ended = Vec::new();
            st.links.retain(|l| {
                let same = l.peer_id == link.peer_id;
                if same {
                    ended.push((l.clone(), LinkEnd::Replaced));
                }
                !same
            });
            st.links.push(link);
            ended
        };
        self.notify(&ended);
        Ok(())
    }

    /// Removes the link with this id, for `why`.
    pub fn remove(&self, id: &str, why: LinkEnd) -> Option<Link> {
        let removed = {
            let mut st = self.lock();
            let pos = st.links.iter().position(|l| l.id == id)?;
            st.links.remove(pos)
        };
        self.notify(&[(removed.clone(), why)]);
        Some(removed)
    }

    /// Spec §8.3 `close` from a session with `peer_key`: removes the link only if the key
    /// matches. Returns the removed link.
    pub fn close_from(&self, id: &str, peer_key: &[u8; 32]) -> Option<Link> {
        let matches = self
            .lock()
            .links
            .iter()
            .any(|l| l.id == id && &l.peer_key == peer_key);
        if matches {
            self.remove(id, LinkEnd::ClosedByPeer)
        } else {
            None
        }
    }

    /// Ends every link with this peer device (bye).
    pub fn end_peer(&self, peer_id: &str, why: LinkEnd) -> Vec<Link> {
        let ended: Vec<(Link, LinkEnd)> = {
            let mut st = self.lock();
            let mut ended = Vec::new();
            st.links.retain(|l| {
                let hit = l.peer_id == peer_id;
                if hit {
                    ended.push((l.clone(), why));
                }
                !hit
            });
            ended
        };
        self.notify(&ended);
        ended.into_iter().map(|(l, _)| l).collect()
    }

    /// Changes the AI mode of the link with this id **on this device only** (memory only,
    /// like the link; nothing is sent to the peer). Used when the local user ticks "don't ask
    /// again until Hoppy closes" on a message question (spec §8.3): `ask` → `auto` here, so
    /// [`judge`] delivers the link's next messages without asking. Directions are unchanged.
    /// Returns the updated link, `None` if there is no such link.
    pub fn set_ai(&self, id: &str, ai: LinkAi) -> Option<Link> {
        let mut st = self.lock();
        let link = st.links.iter_mut().find(|l| l.id == id)?;
        link.ai = ai;
        Some(link.clone())
    }

    /// Records a sign of life of the link's peer (an accepted session on the link).
    pub fn touch(&self, id: &str, now: Instant) {
        if let Some(l) = self.lock().links.iter_mut().find(|l| l.id == id)
            && now > l.last_seen
        {
            l.last_seen = now;
        }
    }
}

/// The remote end of a v1 session, as [`judge`] needs it.
#[derive(Debug, Clone, Copy)]
pub struct RemoteEnd<'a> {
    /// Device id from the handshake.
    pub id: &'a str,
    /// Static public key from the handshake.
    pub key: &'a [u8; 32],
    /// Trust state of that id + key (spec §7.5).
    pub trust: TrustState,
}

/// What a receiver does with an offer that parsed as JSON (spec §3, §7.5, §8.3), decided
/// before anyone is asked. Pure: it changes nothing in the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Decision `{"accept":false,"reason":…}` without asking.
    Reject(&'static str),
    /// KeyChanged (spec §7.5), or a session claiming a linked device's id with another key
    /// (spec §8.4): wire `declined` without asking, the user is warned (`key_changed`). The
    /// link, if any, stays.
    Blocked,
    /// Plain files: ask the user. Carries the sanitized names (spec §4).
    AskFiles(Vec<String>),
    /// `open`: ask the user; `dir` (files) and `msg` (messages, spec §8.6) are seen from this
    /// device.
    AskLink {
        dir: LinkDir,
        msg: LinkDir,
        ai: LinkAi,
    },
    /// A message without a link, or on a link with `ai: ask`: ask the user.
    AskMessage(Option<Link>),
    /// `close`: accept and answer Result ok, no question (the caller removes the link if the
    /// key matches).
    Close,
    /// Files on a link: accepted without asking. Carries the sanitized names.
    LinkFiles(Link, Vec<String>),
    /// A message on a link with `ai: auto`: delivered without asking.
    DeliverMessage(Link),
}

impl Verdict {
    /// `"accept"`, `"ask"` or the wire reason: the `expect` of the `receiver_cases` vectors.
    pub fn summary(&self) -> &'static str {
        match self {
            Self::Reject(reason) => reason,
            Self::Blocked => "declined",
            Self::AskFiles(_) | Self::AskLink { .. } | Self::AskMessage(_) => "ask",
            Self::Close | Self::LinkFiles(..) | Self::DeliverMessage(_) => "accept",
        }
    }
}

/// The receiver's checks in the order of spec §8.3: offer shape (the sender must be the
/// handshake's id; [`Offer::validate`]), KeyChanged (and a linked id with another key), no
/// link table → `declined`, `open` room → `busy`, link lookup → `link_unknown`, direction →
/// `link_direction`, file names → `invalid_offer`, then `ai` / asking. `session`: `None` for
/// a v0 (plaintext) session; `links`: `None` when this node does not take part in links.
pub fn judge(offer: &Offer, session: Option<RemoteEnd<'_>>, links: Option<&LinkTable>) -> Verdict {
    if session.is_some_and(|s| offer.sender.id != s.id) {
        return Verdict::Reject("invalid_offer"); // the offer must come from the handshake's id
    }
    if let Err(reason) = offer.validate(session.is_some()) {
        return Verdict::Reject(reason);
    }
    let names = || -> Option<Vec<String>> {
        offer
            .files
            .iter()
            .map(|f| sanitize_file_name(&f.name))
            .collect()
    };
    let Some(s) = session else {
        // v0: `validate` refused any link or message.
        return names().map_or(Verdict::Reject("invalid_offer"), Verdict::AskFiles);
    };
    if s.trust == TrustState::KeyChanged
        || links.is_some_and(|t| t.for_peer(s.id).is_some_and(|l| &l.peer_key != s.key))
    {
        return Verdict::Blocked;
    }
    if offer.link.is_none() && offer.message.is_none() {
        return names().map_or(Verdict::Reject("invalid_offer"), Verdict::AskFiles);
    }
    let Some(table) = links else {
        return Verdict::Reject("declined"); // this node does not take part in links
    };
    let Some(field) = &offer.link else {
        return Verdict::AskMessage(None); // a message without a link always asks
    };
    match field.op {
        LinkOp::Open => {
            let Some((dir, msg, ai)) = field.open_terms() else {
                return Verdict::Reject("invalid_offer"); // `validate` already refused it
            };
            if table.room_for(Some(&field.id), s.id).is_err() {
                return Verdict::Reject("busy");
            }
            Verdict::AskLink {
                dir: dir.flipped(),
                msg: msg.flipped(),
                ai,
            }
        }
        LinkOp::Close => Verdict::Close,
        LinkOp::Use => {
            let found = table
                .get(&field.id)
                .filter(|l| l.peer_id == s.id && &l.peer_key == s.key);
            let Some(link) = found else {
                return Verdict::Reject("link_unknown");
            };
            // Spec §8.6: files and messages each have their own direction.
            let way = if offer.message.is_some() {
                link.msg
            } else {
                link.dir
            };
            if !way.can_receive() {
                return Verdict::Reject("link_direction");
            }
            if offer.message.is_some() {
                return match link.ai {
                    LinkAi::Off => Verdict::Reject("declined"),
                    LinkAi::Ask => Verdict::AskMessage(Some(link)),
                    LinkAi::Auto => Verdict::DeliverMessage(link),
                };
            }
            match names() {
                Some(names) => Verdict::LinkFiles(link, names),
                None => Verdict::Reject("invalid_offer"),
            }
        }
    }
}

/// What an [`InboxEntry`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxKind {
    /// A delivered message (spec §8.2); its text is [`InboxEntry::text`].
    Message(TextKind),
    /// Local note (spec §8.5, no wire counterpart): a files offer that carried a `channel`
    /// was delivered. `names`: the published file names (after §4 and de-duplication) in
    /// `dir`; never the contents. [`InboxEntry::text`] is empty.
    Files { names: Vec<String>, dir: PathBuf },
}

impl InboxKind {
    /// `"text"`, `"prompt"` or `"files"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Message(kind) => kind.as_str(),
            Self::Files { .. } => "files",
        }
    }

    /// The message kind, `None` for a files entry.
    pub fn text_kind(&self) -> Option<TextKind> {
        match self {
            Self::Message(kind) => Some(*kind),
            Self::Files { .. } => None,
        }
    }
}

/// One delivered message (or files note, [`InboxKind::Files`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxEntry {
    /// Increases by one per entry, from 1; never reused while the process runs.
    pub seq: u64,
    pub from_id: String,
    /// Display only (from the handshake); pass through `display_text` before showing.
    pub from_name: String,
    /// The link it came on, if any.
    pub link_id: Option<String>,
    /// Spec §8.5: the channel it was sent on; `""` = the default channel. Valid by
    /// construction ([`protocol::is_valid_channel`] checked it on the wire).
    pub channel: String,
    pub kind: InboxKind,
    /// Untrusted data from another device (empty for a files entry).
    pub text: String,
    pub received: SystemTime,
    /// Already given to a channel reader by [`Inbox::take`] (UIs that list everything with
    /// [`Inbox::since`] still see it).
    pub taken: bool,
}

impl InboxEntry {
    /// A message (not a files note).
    pub fn is_message(&self) -> bool {
        matches!(self.kind, InboxKind::Message(_))
    }

    /// Bytes counted against [`INBOX_MAX_BYTES`].
    fn weight(&self) -> usize {
        match &self.kind {
            InboxKind::Message(_) => self.text.len(),
            InboxKind::Files { names, dir } => {
                names.iter().map(String::len).sum::<usize>() + dir.as_os_str().len()
            }
        }
    }
}

#[derive(Default)]
struct InboxState {
    entries: VecDeque<InboxEntry>,
    bytes: usize,
    last_seq: u64,
}

/// Bounded in-memory message inbox with a blocking wait. Cheap to clone (shared state).
///
/// Two ways to read it: UIs list everything with [`Self::since`] / [`Self::wait_since`]
/// (reading changes nothing); channel readers (the MCP server, `hoppy msg recv --channel`)
/// use [`Self::take`], which hands each entry of a channel to **one** reader only (spec
/// §8.5).
#[derive(Clone, Default)]
pub struct Inbox(Arc<(Mutex<InboxState>, Condvar)>);

impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("last_seq", &self.last_seq())
            .finish_non_exhaustive()
    }
}

impl Inbox {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, InboxState> {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a message on the default channel; see [`Self::push_entry`].
    pub fn push(
        &self,
        from_id: &str,
        from_name: &str,
        link_id: Option<&str>,
        kind: TextKind,
        text: &str,
    ) -> InboxEntry {
        self.push_entry(
            from_id,
            from_name,
            link_id,
            "",
            InboxKind::Message(kind),
            text,
        )
    }

    /// Adds an entry on `channel` (`""` = default), dropping the oldest ones beyond the
    /// bounds, wakes the waiters and returns the stored entry.
    pub fn push_entry(
        &self,
        from_id: &str,
        from_name: &str,
        link_id: Option<&str>,
        channel: &str,
        kind: InboxKind,
        text: &str,
    ) -> InboxEntry {
        let entry = {
            let mut st = self.lock();
            st.last_seq += 1;
            let entry = InboxEntry {
                seq: st.last_seq,
                from_id: from_id.to_string(),
                from_name: from_name.to_string(),
                link_id: link_id.map(str::to_string),
                channel: channel.to_string(),
                kind,
                text: text.to_string(),
                received: SystemTime::now(),
                taken: false,
            };
            st.bytes += entry.weight();
            st.entries.push_back(entry.clone());
            while st.entries.len() > INBOX_MAX_MESSAGES
                || (st.bytes > INBOX_MAX_BYTES && st.entries.len() > 1)
            {
                if let Some(old) = st.entries.pop_front() {
                    st.bytes -= old.weight();
                }
            }
            entry
        };
        self.0.1.notify_all();
        entry
    }

    /// Entries with `seq > after`, oldest first, every channel, taken or not.
    pub fn since(&self, after: u64) -> Vec<InboxEntry> {
        Self::collect(&self.lock(), after)
    }

    fn collect(st: &InboxState, after: u64) -> Vec<InboxEntry> {
        st.entries
            .iter()
            .filter(|e| e.seq > after)
            .cloned()
            .collect()
    }

    /// Like [`Self::since`], but waits up to `timeout` for at least one such entry.
    pub fn wait_since(&self, after: u64, timeout: Duration) -> Vec<InboxEntry> {
        self.wait_for(timeout, |st| {
            let found = Self::collect(st, after);
            (!found.is_empty()).then_some(found)
        })
    }

    /// Spec §8.5: the entries of `channel` (`""` = default) not taken yet, oldest first,
    /// marked taken so no other reader of the channel gets them; waits up to `timeout` for
    /// at least one. They stay listed by [`Self::since`] for UIs.
    pub fn take(&self, channel: &str, timeout: Duration) -> Vec<InboxEntry> {
        self.wait_for(timeout, |st| {
            let mut found = Vec::new();
            for e in st.entries.iter_mut() {
                if !e.taken && e.channel == channel {
                    e.taken = true;
                    found.push(e.clone());
                }
            }
            (!found.is_empty()).then_some(found)
        })
    }

    /// Runs `check` now and after every push until it returns `Some` or `timeout` passes.
    fn wait_for<T>(
        &self,
        timeout: Duration,
        mut check: impl FnMut(&mut InboxState) -> Option<Vec<T>>,
    ) -> Vec<T> {
        let deadline = Instant::now() + timeout;
        let mut st = self.lock();
        loop {
            if let Some(found) = check(&mut st) {
                return found;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Vec::new();
            }
            st = self
                .0
                .1
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Seq of the newest entry ever stored (0 = none yet).
    pub fn last_seq(&self) -> u64 {
        self.lock().last_seq
    }

    /// Entries held now (messages and files notes).
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes held now (message text, file names).
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Forgets every entry (seq keeps increasing).
    pub fn clear(&self) {
        let mut st = self.lock();
        st.entries.clear();
        st.bytes = 0;
    }
}

/// Devices whose messages **without a link** this user said to stop asking about "until
/// Hoppy closes" (spec §8.3): `(peer device id, peer static key)` pairs, **memory only**,
/// never written to disk, gone when the process exits (and when the user forgets the
/// device: [`Self::revoke`]). Messages on a link follow only the link's `ai`. A session with the same id but another key never matches
/// (and a KeyChanged sender is blocked by [`judge`] before this is consulted). Never applies
/// to link opening. Cheap to clone (shared state).
#[derive(Clone, Default)]
pub struct MessageTrust(Arc<Mutex<Vec<TrustedPeer>>>);

/// `(peer device id, peer static key)`.
type TrustedPeer = (String, [u8; 32]);

impl std::fmt::Debug for MessageTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageTrust")
            .field("devices", &self.lock().len())
            .finish()
    }
}

impl MessageTrust {
    fn lock(&self) -> MutexGuard<'_, Vec<TrustedPeer>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Messages from `peer_id` with `peer_key` are delivered without asking from now on (for
    /// this process). Replaces an older entry for the same id.
    pub fn allow(&self, peer_id: &str, peer_key: &[u8; 32]) {
        let mut st = self.lock();
        st.retain(|(id, _)| id != peer_id);
        st.push((peer_id.to_string(), *peer_key));
    }

    /// `true` only for the exact id **and** key given to [`Self::allow`].
    pub fn allows(&self, peer_id: &str, peer_key: &[u8; 32]) -> bool {
        !peer_id.is_empty()
            && self
                .lock()
                .iter()
                .any(|(id, key)| id == peer_id && key == peer_key)
    }

    /// Ask again for this device (e.g. the user forgot it).
    pub fn revoke(&self, peer_id: &str) {
        self.lock().retain(|(id, _)| id != peer_id);
    }

    /// The device ids allowed now (for UIs: "AI messages: automatic").
    pub fn ids(&self) -> Vec<String> {
        self.lock().iter().map(|(id, _)| id.clone()).collect()
    }
}

/// Link table + inbox of one device: give it to [`crate::Local::with_links`] to accept
/// links and messages (spec §8.3) and to open links as a sender (spec §8.4).
#[derive(Debug, Clone, Default)]
pub struct Links {
    pub table: LinkTable,
    pub inbox: Inbox,
    /// Devices whose messages arrive without asking until this process exits (the user
    /// ticked "don't ask again" on a message without a link).
    pub message_trust: MessageTrust,
}

impl Links {
    pub fn new() -> Self {
        Self::default()
    }

    /// Would a message **without a link** from `peer_id` / `peer_key` be delivered without
    /// asking because the user stopped the questions for that device ([`MessageTrust`])?
    pub fn messages_trusted(&self, peer_id: &str, peer_key: &[u8; 32]) -> bool {
        self.message_trust.allows(peer_id, peer_key)
    }

    /// The user accepted a message and ticked "don't ask again until Hoppy closes" (spec
    /// §8.3, memory only). On a link (`link` = the link it came on): that link's `ai` becomes
    /// [`LinkAi::Auto`] here, only if the link still has the same key. Without a link: the
    /// device (id + key) goes into [`Self::message_trust`], and its link, if any, with the
    /// same key and `ai: ask`, becomes `auto` too. `ai: off` links are never changed.
    pub fn stop_asking(&self, peer_id: &str, peer_key: &[u8; 32], link: Option<&Link>) {
        let upgrade = |l: &Link| {
            if l.peer_id == peer_id && &l.peer_key == peer_key && l.ai == LinkAi::Ask {
                self.table.set_ai(&l.id, LinkAi::Auto);
            }
        };
        match link {
            Some(l) => {
                if let Some(now) = self.table.get(&l.id) {
                    upgrade(&now);
                }
            }
            None => {
                self.message_trust.allow(peer_id, peer_key);
                if let Some(now) = self.table.for_peer(peer_id) {
                    upgrade(&now);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: &str, peer: &str) -> Link {
        Link::new(id, peer, peer, [7u8; 32], LinkDir::Both, LinkAi::Ask, false)
    }

    #[test]
    fn one_per_peer_and_eight_in_total() {
        let t = LinkTable::new();
        let ended = Arc::new(Mutex::new(Vec::new()));
        let e2 = ended.clone();
        t.on_end(Arc::new(move |l: &Link, why| {
            e2.lock().unwrap().push((l.id.clone(), why))
        }));
        for i in 0..MAX_LINKS {
            t.insert(link(&format!("id{i}"), &format!("p{i}"))).unwrap();
        }
        assert!(!t.has_room_for("new"));
        assert_eq!(t.insert(link("idx", "new")), Err(NoRoom::Full));
        // An id held by another device is never replaced (spec §8.3: `busy`).
        assert_eq!(t.room_for(Some("id2"), "p5"), Err(NoRoom::IdTaken));
        assert_eq!(t.insert(link("id2", "p5")), Err(NoRoom::IdTaken));
        assert_eq!(t.get("id2").unwrap().peer_id, "p2");
        assert_eq!(t.list().len(), MAX_LINKS);
        // Same peer: replaces, even when full.
        assert!(t.has_room_for("p3"));
        t.insert(link("id3b", "p3")).unwrap();
        assert_eq!(t.list().len(), MAX_LINKS);
        assert!(t.get("id3").is_none());
        assert_eq!(t.for_peer("p3").unwrap().id, "id3b");
        assert_eq!(
            ended.lock().unwrap().as_slice(),
            &[("id3".to_string(), LinkEnd::Replaced)]
        );
        // close needs the pinned key.
        assert!(t.close_from("id3b", &[8u8; 32]).is_none());
        assert!(t.close_from("id3b", &[7u8; 32]).is_some());
        assert!(t.close_from("id3b", &[7u8; 32]).is_none(), "idempotent");
        assert_eq!(t.end_peer("p4", LinkEnd::Bye).len(), 1);
        assert_eq!(t.list().len(), MAX_LINKS - 2);
    }

    /// Spec §8.3 decision table: the `receiver_cases` vectors (shared with Kotlin and Python).
    #[test]
    fn receiver_cases_vectors() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/test-vectors.json")).unwrap();
        let cases = v["links"]["receiver_cases"].as_array().unwrap();
        assert!(cases.len() >= 30);
        // Spec §8.5: a channel changes no decision (same format).
        let channel_cases = v["links"]["channel_receiver_cases"].as_array().unwrap();
        assert!(channel_cases.len() >= 10);
        let cases = cases.iter().chain(channel_cases);
        let key = |hex: &str| -> [u8; 32] {
            let mut k = [0u8; 32];
            for (i, b) in k.iter_mut().enumerate() {
                *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
            }
            k
        };
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let table = case["link_table"].as_array().map(|entries| {
                let t = LinkTable::new();
                for e in entries {
                    let s = |k: &str| e[k].as_str().unwrap();
                    let dir = LinkDir::parse(s("dir")).unwrap();
                    // Spec §8.6: `msg` (messages, this device's view) absent = `dir`.
                    let msg = e["msg"]
                        .as_str()
                        .map_or(dir, |m| LinkDir::parse(m).unwrap());
                    let link = Link::new(
                        s("id"),
                        s("peer_id"),
                        "P",
                        key(s("peer_key")),
                        dir,
                        LinkAi::parse(s("ai")).unwrap(),
                        false,
                    )
                    .with_msg(msg);
                    t.insert(link).unwrap();
                }
                t
            });
            let trust = match case["session_trust"].as_str().unwrap() {
                "new" => TrustState::New,
                "known" => TrustState::Known,
                "verified" => TrustState::Verified,
                "key_changed" => TrustState::KeyChanged,
                other => panic!("{name}: trust {other}"),
            };
            let session_key = key(case["session_key"].as_str().unwrap());
            let remote = RemoteEnd {
                id: case["session_id"].as_str().unwrap(),
                key: &session_key,
                trust,
            };
            let got = match serde_json::from_str::<Offer>(case["offer_json"].as_str().unwrap()) {
                Ok(offer) => judge(&offer, Some(remote), table.as_ref()).summary(),
                Err(_) => "invalid_offer",
            };
            assert_eq!(got, case["expect"].as_str().unwrap(), "{name}");
        }
    }

    #[test]
    fn set_ai_changes_only_this_device_view() {
        let t = LinkTable::new();
        t.insert(link("a", "pa")).unwrap();
        assert_eq!(t.set_ai("a", LinkAi::Auto).unwrap().ai, LinkAi::Auto);
        let l = t.get("a").unwrap();
        assert_eq!((l.ai, l.dir), (LinkAi::Auto, LinkDir::Both));
        assert!(t.set_ai("missing", LinkAi::Auto).is_none());
    }

    #[test]
    fn stop_asking_on_a_link_upgrades_only_that_link() {
        let links = Links::new();
        links.table.insert(link("a", "pa")).unwrap();
        let l = links.table.get("a").unwrap();
        links.stop_asking("pa", &[7u8; 32], Some(&l));
        assert_eq!(links.table.get("a").unwrap().ai, LinkAi::Auto);
        // On a link: the device itself is not remembered.
        assert!(!links.messages_trusted("pa", &[7u8; 32]));
        // Another key (the link was replaced meanwhile, or a stale record): nothing changes.
        links.table.insert(link("b", "pb")).unwrap();
        let mut stale = links.table.get("b").unwrap();
        stale.peer_key = [9u8; 32];
        links.stop_asking("pb", &[9u8; 32], Some(&stale));
        assert_eq!(links.table.get("b").unwrap().ai, LinkAi::Ask);
        // `ai: off` is never upgraded.
        let mut off = link("c", "pc");
        off.ai = LinkAi::Off;
        links.table.insert(off.clone()).unwrap();
        links.stop_asking("pc", &[7u8; 32], Some(&off));
        assert_eq!(links.table.get("c").unwrap().ai, LinkAi::Off);
    }

    #[test]
    fn message_trust_is_bound_to_the_key() {
        let links = Links::new();
        links.table.insert(link("a", "pa")).unwrap();
        links.stop_asking("pa", &[7u8; 32], None);
        assert!(links.messages_trusted("pa", &[7u8; 32]));
        // Same id, another key (KeyChanged, impostor): never matches.
        assert!(!links.messages_trusted("pa", &[8u8; 32]));
        assert!(!links.messages_trusted("other", &[7u8; 32]));
        assert!(!links.messages_trusted("", &[7u8; 32]));
        // Its `ask` link was upgraded too.
        assert_eq!(links.table.get("a").unwrap().ai, LinkAi::Auto);
        assert_eq!(links.message_trust.ids(), ["pa"]);
        // A new key for the same id replaces the old entry.
        links.message_trust.allow("pa", &[8u8; 32]);
        assert!(!links.messages_trusted("pa", &[7u8; 32]));
        assert!(links.messages_trusted("pa", &[8u8; 32]));
        links.message_trust.revoke("pa");
        assert!(!links.messages_trusted("pa", &[8u8; 32]));
        // Memory only: a new `Links` (a restart) remembers nothing.
        assert!(!Links::new().messages_trusted("pa", &[7u8; 32]));
        // The link of a trusted device with another key is not upgraded.
        let links = Links::new();
        links.table.insert(link("b", "pb")).unwrap();
        links.stop_asking("pb", &[1u8; 32], None);
        assert_eq!(links.table.get("b").unwrap().ai, LinkAi::Ask);
    }

    #[test]
    fn idle_links_end_after_60_s() {
        let t = LinkTable::new();
        t.insert(link("a", "pa")).unwrap();
        t.insert(link("b", "pb")).unwrap();
        let start = t.get("a").unwrap().created;
        let heard_b = start + Duration::from_secs(50);
        let heard = |id: &str| (id == "pb").then_some(heard_b);
        assert!(
            t.prune_with(start + Duration::from_secs(59), heard)
                .is_empty()
        );
        let ended = t.prune_with(start + Duration::from_secs(61), heard);
        assert_eq!(
            ended.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
        assert!(
            t.prune_with(start + Duration::from_secs(109), heard)
                .is_empty()
        );
        assert_eq!(
            t.prune_with(start + Duration::from_secs(111), heard).len(),
            1
        );
    }

    #[test]
    fn inbox_bounds_and_wait() {
        let inbox = Inbox::new();
        assert!(inbox.wait_since(0, Duration::from_millis(20)).is_empty());
        for i in 0..300 {
            inbox.push("p", "P", None, TextKind::Text, &format!("m{i}"));
        }
        assert_eq!(inbox.len(), INBOX_MAX_MESSAGES);
        assert_eq!(inbox.since(0)[0].seq, 300 - INBOX_MAX_MESSAGES as u64 + 1);
        assert_eq!(inbox.last_seq(), 300);
        let big = "x".repeat(protocol::MAX_MESSAGE_BYTES);
        for _ in 0..70 {
            inbox.push("p", "P", Some("l"), TextKind::Prompt, &big);
        }
        assert!(inbox.bytes() <= INBOX_MAX_BYTES);
        assert_eq!(inbox.len(), INBOX_MAX_BYTES / protocol::MAX_MESSAGE_BYTES);
        let waiter = {
            let inbox = inbox.clone();
            std::thread::spawn(move || inbox.wait_since(370, Duration::from_secs(5)))
        };
        std::thread::sleep(Duration::from_millis(50));
        inbox.push("q", "Q", None, TextKind::Text, "hello");
        let got = waiter.join().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].seq, got[0].text.as_str()), (371, "hello"));
    }

    /// Spec §8.5: a reader takes only its channel, each entry once; UIs still list all.
    #[test]
    fn inbox_take_per_channel() {
        let inbox = Inbox::new();
        let msg = |channel: &str, text: &str| {
            inbox.push_entry(
                "p",
                "P",
                None,
                channel,
                InboxKind::Message(TextKind::Prompt),
                text,
            )
        };
        msg("a", "a1");
        msg("b", "b1");
        inbox.push_entry(
            "p",
            "P",
            Some("l"),
            "a",
            InboxKind::Files {
                names: vec!["x.txt".into()],
                dir: PathBuf::from("/in"),
            },
            "",
        );
        inbox.push("p", "P", None, TextKind::Text, "d1");
        let a = inbox.take("a", Duration::ZERO);
        assert_eq!(a.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(a[1].kind.as_str(), "files");
        assert!(!a[1].is_message());
        assert!(
            inbox.take("a", Duration::from_millis(20)).is_empty(),
            "taken once"
        );
        assert_eq!(inbox.take("b", Duration::ZERO)[0].text, "b1");
        assert_eq!(inbox.take("", Duration::ZERO)[0].text, "d1");
        let all = inbox.since(0);
        assert_eq!(all.len(), 4, "UIs still see every entry");
        assert!(all.iter().all(|e| e.taken));
        // A waiting reader of one channel is not woken by another channel's message.
        let waiter = {
            let inbox = inbox.clone();
            std::thread::spawn(move || inbox.take("a", Duration::from_secs(5)))
        };
        std::thread::sleep(Duration::from_millis(50));
        msg("b", "b2");
        msg("a", "a2");
        let got = waiter.join().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].channel.as_str(), got[0].text.as_str()), ("a", "a2"));
        assert!(!inbox.take("b", Duration::ZERO).is_empty());
    }
}
