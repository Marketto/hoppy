//! LAN discovery over UDP multicast + broadcast (spec §2), the unicast sweep for nodes that
//! cannot use multicast (spec §2.1, iOS without the multicast entitlement), plus the
//! `callback` datagram that lets a firewalled receiver connect back to the sender (spec §6).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::protocol::{
    DISCOVERY_PORT, DeviceInfo, DiscoveryMessage, LINKS_VERSION, MULTICAST_ADDR, MessageKind,
};

pub const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(5);
pub const PEER_TTL: Duration = Duration::from_secs(15);
/// Most peers listed at once (spec §2 rule 7): a flood of made-up ids cannot grow the table;
/// when full, the unprotected peer heard least recently makes room.
pub const MAX_PEERS: usize = 256;
/// Most distinct peer ids listed per source IP (spec §2 rule 7; IPv4-mapped IPv6 counts as
/// the IPv4 address; loopback is exempt): one host cannot fill the table with made-up ids.
pub const MAX_PEERS_PER_IP: usize = 4;
/// How long a sender keeps its callback listener open and keeps asking (spec §6).
pub const CALLBACK_WINDOW: Duration = Duration::from_secs(20);
/// Sender re-sends the `callback` datagram this often (and on every announce/query of the target).
pub const CALLBACK_RESEND: Duration = Duration::from_secs(2);
/// Receiver-side TCP connect timeout when connecting back.
pub const CALLBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Receiver-side cap on callback attempts started per rolling minute, per source IP.
pub const MAX_CALLBACKS_PER_MINUTE: usize = 10;
/// Receiver-side cap on callback attempts started per rolling minute, all sources together.
pub const MAX_CALLBACKS_PER_MINUTE_TOTAL: usize = 30;
/// Receiver remembers tokens that connected back this long to drop the sender's re-sends.
const TOKEN_MEMORY: Duration = Duration::from_secs(120);
const MAX_REMEMBERED_TOKENS: usize = 256;
/// A sweeping node queries every host of its local subnets this often (spec §2.1). Shorter
/// than `PEER_TTL`, so nodes that only hear us through the sweep keep listing us.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// Gap between two sweep datagrams (≈ 0.5 s for a /24): no burst of ARP requests.
const SWEEP_PACING: Duration = Duration::from_millis(2);
/// `refresh()` sweeps at most this often.
const SWEEP_MIN_GAP: Duration = Duration::from_secs(3);
/// Upper bound of sweep targets over all interfaces.
pub const MAX_SWEEP_HOSTS: usize = 256;

/// Unicast discovery for nodes that cannot send or hear multicast/broadcast (spec §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Sweep {
    /// Multicast/broadcast + seeds only (spec §2 rule 2).
    #[default]
    Off,
    /// Query every host of each private IPv4 subnet of this machine (at most its /24, see
    /// [`sweep_targets`]) on [`DISCOVERY_PORT`], and query known peers every interval.
    LocalSubnets,
    /// Like `LocalSubnets` with fixed targets (tests, loopback).
    Hosts(Vec<SocketAddr>),
}

#[derive(Debug, Clone)]
pub struct DiscoveryConfig {
    pub me: DeviceInfo,
    /// TCP port where this node accepts transfers (announced to others).
    pub transfer_port: u16,
    /// UDP port to bind. `DISCOVERY_PORT` in production; tests use others.
    pub bind_port: u16,
    /// Extra unicast targets (for networks without multicast, or tests).
    pub seeds: Vec<SocketAddr>,
    /// Send to multicast/broadcast. Disable in tests to stay on loopback.
    pub use_multicast: bool,
    /// Unicast sweep (spec §2.1). Off by default.
    pub sweep: Sweep,
    /// Advertise `"links":2` (spec §8.1, §8.5). Off by default: turn it on only where the
    /// receiver handles links (a [`crate::Local`] with links and a handler that asks).
    pub links: bool,
}

impl DiscoveryConfig {
    pub fn new(me: DeviceInfo, transfer_port: u16) -> Self {
        Self {
            me,
            transfer_port,
            bind_port: DISCOVERY_PORT,
            seeds: Vec::new(),
            use_multicast: true,
            sweep: Sweep::Off,
            links: false,
        }
    }

    /// A datagram of this node (with `links` when [`Self::links`]).
    pub fn message(&self, kind: MessageKind, port: u16) -> DiscoveryMessage {
        DiscoveryMessage::new(kind, &self.me, port).with_links(self.links_field())
    }

    /// A `callback` datagram of this node (spec §6).
    pub fn callback_message(&self, port: u16, token: &str, to: &str) -> DiscoveryMessage {
        DiscoveryMessage::callback(&self.me, port, token, to).with_links(self.links_field())
    }

    fn links_field(&self) -> Option<u8> {
        self.links.then_some(LINKS_VERSION)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub device: DeviceInfo,
    /// Address for the TCP transfer connection.
    pub addr: SocketAddr,
    /// `crypto` of its last datagram: `Some(1)` = v1 (encrypted sessions), `Some(0)` = a v0
    /// node (old app), `None` = not discovered (an address typed by the user).
    pub crypto: Option<u8>,
    /// `links` of its last datagram (spec §8.1): `Some(1)` = accepts links and messages,
    /// `Some(2)` = also files them by channel (§8.5).
    /// `None` = not advertised (or not discovered).
    pub links: Option<u8>,
}

impl Peer {
    /// A peer known only by its address (no id: no callback, no trust lookup).
    pub fn at(addr: SocketAddr) -> Self {
        Self {
            device: DeviceInfo {
                id: String::new(),
                name: addr.to_string(),
                platform: "?".into(),
            },
            addr,
            crypto: None,
            links: None,
        }
    }

    /// Advertised links (spec §8.1) **and** encryption: links and messages may go to it.
    pub fn supports_links(&self) -> bool {
        self.links.unwrap_or(0) >= crate::protocol::MIN_LINKS_VERSION
            && self.crypto.unwrap_or(0) >= crate::protocol::CRYPTO_VERSION
    }
}

struct Seen {
    peer: Peer,
    /// UDP source of the peer's last datagram: where `callback` datagrams go.
    udp: SocketAddr,
    last: Instant,
    /// [`ProtectHook`] verdict at the last datagram (spec §2 rule 7).
    protected: bool,
}

/// A receiver-side request to connect back (spec §6), already validated and rate-limited.
#[derive(Clone)]
pub struct CallbackRequest {
    /// The sender as it described itself in the datagram (display only, not authenticated).
    pub sender: DeviceInfo,
    /// UDP source IP of the datagram + the requested port. Never an IP from the JSON.
    pub addr: SocketAddr,
    pub token: String,
    connected: Arc<dyn Fn() + Send + Sync>,
}

impl CallbackRequest {
    /// Call once the TCP connect succeeded and the callback hello was written: only then
    /// is the token recorded as used, so a re-send after a failed connect can retry.
    pub fn mark_connected(&self) {
        (self.connected)();
    }
}

impl std::fmt::Debug for CallbackRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackRequest")
            .field("sender", &self.sender)
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Receiver-side hook: connect to `addr`, send the callback hello, receive. Runs on its
/// own thread and may block for the whole transfer.
pub type CallbackHook = Arc<dyn Fn(CallbackRequest) + Send + Sync>;

/// Called with the id of a peer that sent `bye` (see [`Discovery::on_peer_gone`]).
pub type PeerGoneHook = Arc<dyn Fn(&str) + Send + Sync>;

/// `true` for a peer id the user knows (trust store, link): see [`Discovery::set_protected`].
/// Called on the discovery thread once per datagram, so it must be cheap.
pub type ProtectHook = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Upper bound of the "last datagram per id" map ([`Discovery::last_heard`]).
const MAX_HEARD: usize = 1024;
/// Entries of that map older than this are dropped when it is full.
const HEARD_MEMORY: Duration = Duration::from_secs(120);

/// A handle that answers [`Discovery::last_heard`] without keeping the discovery alive
/// (after it stops, every peer counts as silent).
#[derive(Clone)]
pub struct PeerWatch(std::sync::Weak<Inner>);

impl PeerWatch {
    /// See [`Discovery::last_heard`].
    pub fn last_heard(&self, id: &str) -> Option<Instant> {
        self.0.upgrade().and_then(|inner| inner.last_heard(id))
    }
}

/// Sender-side outstanding request (see [`Discovery::request_callback`]).
struct Pending {
    peer_id: String,
    /// The IP the peer was discovered at: only datagrams from it may carry its id (spec §6).
    peer_ip: IpAddr,
    port: u16,
    token: String,
}

struct Inner {
    socket: UdpSocket,
    config: DiscoveryConfig,
    peers: Mutex<HashMap<String, Seen>>,
    hook: Mutex<Option<CallbackHook>>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_ticket: AtomicU64,
    limiter: Mutex<CallbackLimiter>,
    /// Stop flag of the announce listener (see [`Discovery::request_callback`]), if running.
    announce_listener: Mutex<Option<Arc<AtomicBool>>>,
    /// Current TCP transfer port (0 = send-only); starts as `config.transfer_port`.
    transfer_port: AtomicU16,
    /// `refresh()` asked for a sweep; the tx thread runs it.
    sweep_requested: AtomicBool,
    /// Last valid datagram per peer id (any type, any port; removed on `bye`). Unlike
    /// `peers` it is not cut at `PEER_TTL`: links (spec §8.4) wait 60 s.
    heard: Mutex<HashMap<String, Instant>>,
    gone_hook: Mutex<Option<PeerGoneHook>>,
    protect_hook: Mutex<Option<ProtectHook>>,
}

impl Inner {
    /// [`ProtectHook`] verdict for `id`; never called while the peer map is locked (the hook
    /// may take other locks, e.g. the link table's).
    fn is_protected(&self, id: &str) -> bool {
        let hook = self.protect_hook.lock().expect("hook poisoned").clone();
        hook.is_some_and(|h| h(id))
    }

    fn last_heard(&self, id: &str) -> Option<Instant> {
        self.heard
            .lock()
            .expect("heard map poisoned")
            .get(id)
            .copied()
    }

    fn record_heard(&self, id: &str, now: Instant) {
        let mut heard = self.heard.lock().expect("heard map poisoned");
        if heard.len() >= MAX_HEARD && !heard.contains_key(id) {
            heard.retain(|_, t| now.duration_since(*t) < HEARD_MEMORY);
            if heard.len() >= MAX_HEARD {
                return; // a flood of made-up ids: keep the ones we have
            }
        }
        heard.insert(id.to_string(), now);
    }

    fn port(&self) -> u16 {
        self.transfer_port.load(Ordering::Relaxed)
    }

    fn sweeping(&self) -> bool {
        self.config.sweep != Sweep::Off
    }

    /// Discovery addresses of the live peers (where unicast to them goes).
    fn known_udp(&self) -> Vec<SocketAddr> {
        let mut map = self.peers.lock().expect("peer map poisoned");
        map.retain(|_, s| s.last.elapsed() < PEER_TTL);
        map.values()
            .map(|s| s.udp)
            .filter(|udp| is_local_address(udp.ip()))
            .collect()
    }

    /// A node whose datagrams do not reach everyone by multicast (sweeping, or multicast
    /// off) also unicasts query/announce/bye to the peers it knows.
    fn unicast_known(&self) -> bool {
        self.sweeping() || !self.config.use_multicast
    }

    /// Seeds + multicast/broadcast (spec §2 rule 2), and the known peers when
    /// [`Self::unicast_known`].
    fn send_everywhere(&self, kind: MessageKind) {
        let payload = self.config.message(kind, self.port()).encode();
        send_payload_everywhere(self, &payload);
    }

    /// One unicast `query` to every sweep target, paced; stops early when `stop` is set.
    fn sweep_once(&self, stop: &AtomicBool) {
        let targets = match &self.config.sweep {
            Sweep::Off => return,
            Sweep::Hosts(hosts) => hosts.clone(),
            Sweep::LocalSubnets => sweep_targets(&sweep_interfaces())
                .into_iter()
                .map(|ip| SocketAddr::from((ip, DISCOVERY_PORT)))
                .collect(),
        };
        let payload = self
            .config
            .message(MessageKind::Query, self.port())
            .encode();
        for target in targets {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let _ = self.socket.send_to(&payload, target); // unreachable hosts just fail
            thread::sleep(SWEEP_PACING);
        }
    }
}

/// Running discovery. Dropping it sends `bye` (receiving nodes only) and stops the threads.
pub struct Discovery {
    inner: Arc<Inner>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Discovery {
    pub fn start(config: DiscoveryConfig) -> io::Result<Self> {
        let socket = bind_socket(config.bind_port, config.use_multicast)?;
        let config_port = config.transfer_port;
        let inner = Arc::new(Inner {
            socket,
            config,
            peers: Mutex::new(HashMap::new()),
            hook: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_ticket: AtomicU64::new(1),
            limiter: Mutex::new(CallbackLimiter::default()),
            announce_listener: Mutex::new(None),
            transfer_port: AtomicU16::new(config_port),
            sweep_requested: AtomicBool::new(false),
            heard: Mutex::new(HashMap::new()),
            gone_hook: Mutex::new(None),
            protect_hook: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let rx = {
            let (inner, stop) = (inner.clone(), stop.clone());
            thread::Builder::new()
                .name("hoppy-discovery-rx".into())
                .spawn(move || receive_loop(&inner, &inner.socket, &stop))?
        };
        let tx = {
            let (inner, stop) = (inner.clone(), stop.clone());
            thread::Builder::new()
                .name("hoppy-discovery-tx".into())
                .spawn(move || tx_loop(&inner, &stop))?
        };
        Ok(Self {
            inner,
            stop,
            threads: vec![rx, tx],
        })
    }

    /// UDP port actually bound (useful when `bind_port` is 0).
    pub fn local_port(&self) -> u16 {
        self.inner
            .socket
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(0)
    }

    /// The identity this node announces.
    pub fn me(&self) -> &DeviceInfo {
        &self.inner.config.me
    }

    /// Asks everyone to announce themselves now (e.g. when the picker opens). A sweeping
    /// node also sweeps its subnets again (at most every few seconds).
    pub fn refresh(&self) {
        self.inner.send_everywhere(MessageKind::Query);
        if self.inner.sweeping() {
            self.inner.sweep_requested.store(true, Ordering::Relaxed);
        }
    }

    /// The TCP transfer port this node announces; 0 = send-only (spec §2 rule 6).
    pub fn transfer_port(&self) -> u16 {
        self.inner.port()
    }

    /// Switches between receiving (`port != 0`) and send-only (`0`) without rebinding the
    /// UDP socket. Going send-only sends `bye` (others drop us at once); going back to
    /// receiving announces right away.
    pub fn set_transfer_port(&self, port: u16) {
        let old = self.inner.transfer_port.swap(port, Ordering::Relaxed);
        if old == port {
            return;
        }
        if port == 0 {
            // `bye` carries the old port only for display; receivers just drop the id.
            let bye = self.inner.config.message(MessageKind::Bye, old).encode();
            send_payload_everywhere(&self.inner, &bye);
        } else {
            self.inner.send_everywhere(MessageKind::Announce);
            if self.inner.sweeping() {
                // Hosts we swept while send-only never recorded us: sweep again soon.
                self.inner.sweep_requested.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Receiver side (spec §6): run `hook` for every valid `callback` datagram addressed to
    /// this node. Only effective on receiving nodes (`transfer_port != 0`). Replaces any
    /// previous hook. Normally installed via `transfer::accept_callbacks`.
    pub fn on_callback(&self, hook: CallbackHook) {
        *self.inner.hook.lock().expect("hook poisoned") = Some(hook);
    }

    /// Sender side (spec §6): asks `peer` to connect back to our TCP `port`, proving itself
    /// with `token`. Sends one datagram now, and one more each time `peer` announces or
    /// queries while the ticket lives; call [`CallbackTicket::resend`] periodically too.
    ///
    /// A multicast node bound to another port than [`DISCOVERY_PORT`] (send-only nodes)
    /// cannot hear the peer's multicast announces, so while tickets live it also listens on
    /// a second socket bound to `DISCOVERY_PORT` with address reuse (see
    /// [`bind_announce_listener`]). Replies still leave from the main socket.
    pub fn request_callback(&self, peer: &Peer, port: u16, token: &str) -> CallbackTicket {
        let key = self.inner.next_ticket.fetch_add(1, Ordering::Relaxed);
        self.inner.pending.lock().expect("pending poisoned").insert(
            key,
            Pending {
                peer_id: peer.device.id.clone(),
                peer_ip: peer.addr.ip(),
                port,
                token: token.to_string(),
            },
        );
        // After the insert, so a concurrent last-ticket drop cannot stop our listener.
        if self.inner.config.use_multicast && self.local_port() != DISCOVERY_PORT {
            start_announce_listener(&self.inner);
        }
        let ticket = CallbackTicket {
            inner: self.inner.clone(),
            key,
            peer_id: peer.device.id.clone(),
            peer_ip: peer.addr.ip(),
            fallback: SocketAddr::new(peer.addr.ip(), DISCOVERY_PORT),
            payload: self
                .inner
                .config
                .callback_message(port, token, &peer.device.id)
                .encode(),
        };
        ticket.resend();
        ticket
    }

    /// When the last valid datagram (announce, query or callback) from device `id` arrived;
    /// `None` if none in the last minutes or if it sent `bye` since. Spec §8.4: a link ends
    /// 60 s after this.
    pub fn last_heard(&self, id: &str) -> Option<Instant> {
        self.inner.last_heard(id)
    }

    /// A [`Self::last_heard`] handle that does not keep the discovery alive.
    pub fn watch(&self) -> PeerWatch {
        PeerWatch(Arc::downgrade(&self.inner))
    }

    /// Runs `hook` (on the discovery thread) with the id of every peer that sends `bye`.
    /// Replaces any previous hook. Normally installed by `LinkTable::watch`.
    pub fn on_peer_gone(&self, hook: PeerGoneHook) {
        *self.inner.gone_hook.lock().expect("hook poisoned") = Some(hook);
    }

    /// Marks peer ids the user knows (trust store, link) as protected (spec §2 rule 7): with
    /// the table full they are never evicted to make room for an unprotected new id, and the
    /// per-IP cap does not apply to them. Checked on every datagram (the verdict is kept until
    /// the next one), so `hook` must be cheap. Replaces any previous hook.
    pub fn set_protected(&self, hook: ProtectHook) {
        *self.inner.protect_hook.lock().expect("hook poisoned") = Some(hook);
    }

    /// Live peers, sorted by name.
    pub fn peers(&self) -> Vec<Peer> {
        let mut map = self.inner.peers.lock().expect("peer map poisoned");
        map.retain(|_, s| s.last.elapsed() < PEER_TTL);
        let mut list: Vec<Peer> = map.values().map(|s| s.peer.clone()).collect();
        list.sort_by(|a, b| {
            a.device
                .name
                .to_lowercase()
                .cmp(&b.device.name.to_lowercase())
        });
        list
    }

    /// Blocks until at least `min` peers are known or `timeout` expires.
    pub fn wait_for_peers(&self, min: usize, timeout: Duration) -> Vec<Peer> {
        let deadline = Instant::now() + timeout;
        loop {
            let peers = self.peers();
            if peers.len() >= min || Instant::now() >= deadline {
                return peers;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // A send-only node is never anyone's peer, and on desktops it shares its id with the
        // tray receiver: its `bye` would only make others drop the tray for a while.
        if self.inner.port() != 0 {
            self.inner.send_everywhere(MessageKind::Bye);
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// An outstanding sender-side callback request. Dropping it stops the re-sends.
pub struct CallbackTicket {
    inner: Arc<Inner>,
    key: u64,
    peer_id: String,
    peer_ip: IpAddr,
    /// Used when the peer's discovery address is unknown (e.g. it already expired).
    fallback: SocketAddr,
    payload: Vec<u8>,
}

impl CallbackTicket {
    /// Sends the `callback` datagram again to the peer's last known discovery address.
    pub fn resend(&self) {
        let target = self
            .inner
            .peers
            .lock()
            .expect("peer map poisoned")
            .get(&self.peer_id)
            .map(|s| s.udp)
            .filter(|udp| same_ip(udp.ip(), self.peer_ip))
            .unwrap_or(self.fallback);
        let _ = self.inner.socket.send_to(&self.payload, target);
    }
}

impl Drop for CallbackTicket {
    fn drop(&mut self) {
        let Ok(mut pending) = self.inner.pending.lock() else {
            return;
        };
        pending.remove(&self.key);
        if pending.is_empty()
            && let Ok(mut listener) = self.inner.announce_listener.lock()
            && let Some(stop) = listener.take()
        {
            stop.store(true, Ordering::Relaxed); // the thread exits within one read timeout
        }
    }
}

/// Starts the announce listener thread unless it already runs. Best effort: without it the
/// periodic [`CallbackTicket::resend`] still lands in the peer's response window sometimes.
fn start_announce_listener(inner: &Arc<Inner>) {
    let mut slot = inner
        .announce_listener
        .lock()
        .expect("listener slot poisoned");
    if slot.is_some() {
        return;
    }
    let Ok(socket) = bind_announce_listener() else {
        return;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (inner2, stop2) = (inner.clone(), stop.clone());
    if thread::Builder::new()
        .name("hoppy-discovery-listen".into())
        .spawn(move || receive_loop(&inner2, &socket, &stop2))
        .is_ok()
    {
        *slot = Some(stop);
    }
}

/// Listen-only socket on [`DISCOVERY_PORT`], shared (address reuse) with a receiver that may
/// run on the same machine (e.g. the Windows tray while `hoppyw send` runs).
///
/// Unicast datagrams to a shared UDP port reach only one of the sockets (Linux: hashed per
/// source with `SO_REUSEPORT`; Windows: unspecified), so this socket must not take the
/// receiver's unicast (query answers, `callback` datagrams). Where the OS allows it, it is
/// bound to the multicast group address, which filters unicast out; Windows cannot bind to
/// a multicast address, so there it binds to 0.0.0.0 and the window is kept short: it lives
/// only while a callback request is outstanding (at most `CALLBACK_WINDOW`).
fn bind_announce_listener() -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    let local = if cfg!(windows) {
        Ipv4Addr::UNSPECIFIED
    } else {
        MULTICAST_ADDR
    };
    socket.bind(&SocketAddrV4::new(local, DISCOVERY_PORT).into())?;
    let mut joined = false;
    for ip in local_ipv4s() {
        joined |= socket.join_multicast_v4(&MULTICAST_ADDR, &ip).is_ok();
    }
    if !joined {
        socket.join_multicast_v4(&MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED)?;
    }
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(socket.into())
}

/// Receiver-side admission control for callbacks (spec §6 "Limits").
#[derive(Default)]
pub(crate) struct CallbackLimiter {
    /// Tokens that connected back (see [`Self::mark_used`]).
    used: VecDeque<(String, Instant)>,
    outstanding: HashSet<IpAddr>,
    started: VecDeque<(IpAddr, Instant)>,
}

impl CallbackLimiter {
    /// `true` if a callback from `ip` with `token` may start now; then the caller must
    /// call [`Self::release`] when it ends, and [`Self::mark_used`] if it connected.
    pub(crate) fn admit(&mut self, ip: IpAddr, token: &str, now: Instant) -> bool {
        while self
            .used
            .front()
            .is_some_and(|(_, t)| now.duration_since(*t) > TOKEN_MEMORY)
        {
            self.used.pop_front();
        }
        while self
            .started
            .front()
            .is_some_and(|(_, t)| now.duration_since(*t) >= Duration::from_secs(60))
        {
            self.started.pop_front();
        }
        let from_ip = self.started.iter().filter(|(i, _)| *i == ip).count();
        if self.used.iter().any(|(t, _)| t == token)
            || self.outstanding.contains(&ip)
            || from_ip >= MAX_CALLBACKS_PER_MINUTE
            || self.started.len() >= MAX_CALLBACKS_PER_MINUTE_TOTAL
        {
            return false;
        }
        self.outstanding.insert(ip);
        self.started.push_back((ip, now));
        true
    }

    /// The connect-back with `token` succeeded: drop its re-sends from now on.
    pub(crate) fn mark_used(&mut self, token: &str, now: Instant) {
        if self.used.len() >= MAX_REMEMBERED_TOKENS {
            self.used.pop_front();
        }
        self.used.push_back((token.to_string(), now));
    }

    pub(crate) fn release(&mut self, ip: IpAddr) {
        self.outstanding.remove(&ip);
    }
}

/// IP equality that treats IPv4-mapped IPv6 (`::ffff:a.b.c.d`) as the IPv4 address.
pub(crate) fn same_ip(a: IpAddr, b: IpAddr) -> bool {
    a.to_canonical() == b.to_canonical()
}

/// Spec §6: a receiver only connects back to loopback, private (RFC 1918), CGNAT
/// (100.64/10), link-local, or IPv6 ULA/link-local addresses.
pub fn is_local_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local_v4(v4);
            }
            let first = v6.segments()[0];
            v6 == Ipv6Addr::LOCALHOST || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..128).contains(&b))
}

fn bind_socket(port: u16, multicast: bool) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    socket.set_broadcast(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    if multicast {
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(1)?;
        let mut joined = false;
        for ip in local_ipv4s() {
            joined |= socket.join_multicast_v4(&MULTICAST_ADDR, &ip).is_ok();
        }
        if !joined {
            // Fall back to the default interface; broadcast still works without it.
            let _ = socket.join_multicast_v4(&MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
        }
    }
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(socket.into())
}

/// Non-loopback IPv4 addresses of this machine.
pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
            _ => None,
        })
        .collect()
}

fn send_all(socket: &UdpSocket, config: &DiscoveryConfig, kind: MessageKind, port: u16) {
    let payload = config.message(kind, port).encode();
    send_payload(socket, config, &payload);
}

/// [`send_all`] for a prepared payload, plus the known peers (see [`Inner::unicast_known`]).
fn send_payload_everywhere(inner: &Inner, payload: &[u8]) {
    send_payload(&inner.socket, &inner.config, payload);
    if inner.unicast_known() {
        for udp in inner.known_udp() {
            if !inner.config.seeds.contains(&udp) {
                let _ = inner.socket.send_to(payload, udp);
            }
        }
    }
}

fn send_payload(socket: &UdpSocket, config: &DiscoveryConfig, payload: &[u8]) {
    for seed in &config.seeds {
        let _ = socket.send_to(payload, seed);
    }
    if !config.use_multicast {
        return;
    }
    let group = SocketAddrV4::new(MULTICAST_ADDR, DISCOVERY_PORT);
    // One copy per interface so multi-adapter PCs (VPN, Hyper-V, Wi-Fi + Ethernet) all work.
    let sock = socket2::SockRef::from(socket);
    for ip in local_ipv4s() {
        if sock.set_multicast_if_v4(&ip).is_ok() {
            let _ = socket.send_to(payload, group);
        }
    }
    let _ = sock.set_multicast_if_v4(&Ipv4Addr::UNSPECIFIED);
    let _ = socket.send_to(payload, group);
    let _ = socket.send_to(
        payload,
        SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT),
    );
}

/// Reads datagrams from `rx` (the main socket or the announce listener) until `stop`.
/// Replies always leave from the main socket.
fn receive_loop(inner: &Arc<Inner>, rx: &UdpSocket, stop: &AtomicBool) {
    let (socket, config) = (&inner.socket, &inner.config);
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        let (len, from) = match rx.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue, // timeout or transient error; re-check stop flag
        };
        let Some(msg) = DiscoveryMessage::decode(&buf[..len]) else {
            continue;
        };
        if msg.id == config.me.id {
            continue;
        }
        if msg.kind == MessageKind::Callback {
            inner.record_heard(&msg.id, Instant::now());
            handle_callback(inner, msg, from);
            continue;
        }
        // Before the peer map is locked (see `Inner::is_protected`).
        let protected =
            msg.kind != MessageKind::Bye && msg.port != 0 && inner.is_protected(&msg.id);
        let mut map = inner.peers.lock().expect("peer map poisoned");
        match msg.kind {
            MessageKind::Callback => {}
            MessageKind::Bye => {
                map.remove(&msg.id);
                drop(map);
                inner
                    .heard
                    .lock()
                    .expect("heard map poisoned")
                    .remove(&msg.id);
                let hook = inner.gone_hook.lock().expect("hook poisoned").clone();
                if let Some(hook) = hook {
                    hook(&msg.id);
                }
            }
            MessageKind::Announce | MessageKind::Query => {
                // While we wait for this id to connect back, only its known IP may speak
                // for it: a claim from elsewhere would collect the token (spec §6 step 2).
                let claimed = inner
                    .pending
                    .lock()
                    .expect("pending poisoned")
                    .values()
                    .any(|p| p.peer_id == msg.id && !trusted_source(p.peer_ip, from.ip()));
                if claimed {
                    continue;
                }
                inner.record_heard(&msg.id, Instant::now());
                let mut learned = false;
                if msg.port != 0 {
                    let peer = Peer {
                        device: msg.device(),
                        addr: SocketAddr::new(from.ip(), msg.port),
                        crypto: Some(msg.crypto.unwrap_or(0)),
                        links: msg.links,
                    };
                    let seen = Seen {
                        peer,
                        udp: from,
                        last: Instant::now(),
                        protected,
                    };
                    learned = remember_peer(&mut map, &msg.id, seen);
                }
                drop(map);
                // Spec §2.1 rule 3: a sweeping receiver that learns a peer from its announce
                // queries it at once, so that peer lists us too (our first sweep may have
                // gone out before we were receiving) and gets our `bye` later.
                if learned
                    && msg.kind == MessageKind::Announce
                    && inner.sweeping()
                    && inner.port() != 0
                {
                    let q = config.message(MessageKind::Query, inner.port());
                    let _ = socket.send_to(&q.encode(), from);
                }
                // A firewalled receiver accepts unicast replies to its own announces for a
                // few seconds only: answer pending callback requests right now (spec §6).
                for p in inner.pending.lock().expect("pending poisoned").values() {
                    if p.peer_id == msg.id {
                        let cb = config.callback_message(p.port, &p.token, &p.peer_id);
                        let _ = socket.send_to(&cb.encode(), from);
                    }
                }
                let port = inner.port();
                if msg.kind == MessageKind::Query && port != 0 {
                    let reply = config.message(MessageKind::Announce, port);
                    let _ = socket.send_to(&reply.encode(), from);
                }
            }
        }
    }
}

/// Records `seen` as peer `id` (spec §2 rule 7); true when the id was not listed and now is.
///
/// - An unprotected id is ignored when [`MAX_PEERS_PER_IP`] other live ids already came from
///   its source IP (a listed id heard again from the same IP is always refreshed; loopback
///   sources are exempt).
/// - At [`MAX_PEERS`] a new id first drops the expired peers, then the unprotected peer heard
///   least recently (a protected newcomer may also replace the oldest protected one when
///   every peer is protected); if nothing may go, the new id is ignored.
fn remember_peer(map: &mut HashMap<String, Seen>, id: &str, seen: Seen) -> bool {
    let now = seen.last;
    let live = |s: &Seen| now.saturating_duration_since(s.last) < PEER_TTL;
    let ip = seen.udp.ip().to_canonical();
    let same_ip = |s: &Seen| s.udp.ip().to_canonical() == ip;
    let listed_here = map.get(id).is_some_and(|s| live(s) && same_ip(s));
    // Loopback = processes on this machine (tests, several nodes); the LAN cannot send from it.
    if !seen.protected && !listed_here && !ip.is_loopback() {
        let from_ip = map
            .iter()
            .filter(|(k, s)| k.as_str() != id && live(s) && same_ip(s))
            .count();
        if from_ip >= MAX_PEERS_PER_IP {
            return false;
        }
    }
    if !map.contains_key(id) && map.len() >= MAX_PEERS {
        map.retain(|_, s| live(s));
        while map.len() >= MAX_PEERS {
            let oldest = |protected: bool| {
                map.iter()
                    .filter(|(_, s)| s.protected == protected)
                    .min_by_key(|(_, s)| s.last)
                    .map(|(k, _)| k.clone())
            };
            let victim = match oldest(false) {
                Some(k) => k,
                None if seen.protected => match oldest(true) {
                    Some(k) => k,
                    None => break,
                },
                None => return false, // every slot holds a protected peer
            };
            map.remove(&victim);
        }
    }
    map.insert(id.to_string(), seen).is_none()
}

/// Receiver side of spec §6: validate, rate-limit, then run the hook on its own thread.
/// `from` may speak for a peer discovered at `known` (spec §6 sender step 2).
fn trusted_source(known: IpAddr, from: IpAddr) -> bool {
    same_ip(known, from) && is_local_address(from)
}

fn handle_callback(inner: &Arc<Inner>, msg: DiscoveryMessage, from: SocketAddr) {
    if inner.port() == 0 || msg.to.as_deref() != Some(inner.config.me.id.as_str()) {
        return;
    }
    if !is_local_address(from.ip()) {
        return;
    }
    let Some(hook) = inner.hook.lock().expect("hook poisoned").clone() else {
        return;
    };
    let token = msg.token.clone().unwrap_or_default();
    let ip = from.ip();
    if !inner
        .limiter
        .lock()
        .expect("limiter poisoned")
        .admit(ip, &token, Instant::now())
    {
        return;
    }
    let marker = (inner.clone(), token.clone());
    let request = CallbackRequest {
        sender: msg.device(),
        addr: SocketAddr::new(ip, msg.port),
        token,
        connected: Arc::new(move || {
            let (inner, token) = &marker;
            if let Ok(mut limiter) = inner.limiter.lock() {
                limiter.mark_used(token, Instant::now());
            }
        }),
    };
    let inner2 = inner.clone();
    let spawned = thread::Builder::new()
        .name("hoppy-callback".into())
        .spawn(move || {
            hook(request);
            inner2.limiter.lock().expect("limiter poisoned").release(ip);
        });
    if spawned.is_err() {
        inner.limiter.lock().expect("limiter poisoned").release(ip);
    }
}

/// Periodic sends: `query` at start, then every `ANNOUNCE_INTERVAL` an `announce` (or a
/// `query` while send-only, spec §2 rule 6). A sweeping node (spec §2.1) also queries its
/// known peers each interval (they answer and keep listing us) and sweeps its subnets.
fn tx_loop(inner: &Inner, stop: &AtomicBool) {
    inner.send_everywhere(MessageKind::Query);
    let mut next_periodic = Instant::now() + ANNOUNCE_INTERVAL;
    inner.send_everywhere(if inner.port() == 0 {
        MessageKind::Query
    } else {
        MessageKind::Announce
    });
    let mut last_sweep: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_periodic {
            if inner.port() == 0 {
                inner.send_everywhere(MessageKind::Query);
            } else if !inner.sweeping() {
                // Without multicast the known peers get the announce by unicast too.
                inner.send_everywhere(MessageKind::Announce);
            } else {
                send_all(
                    &inner.socket,
                    &inner.config,
                    MessageKind::Announce,
                    inner.port(),
                );
                // Sweeping: known peers get a query instead, which they answer with an
                // announce (both sides stay fresh; the query also registers us).
                let q = inner.config.message(MessageKind::Query, inner.port());
                let payload = q.encode();
                for udp in inner.known_udp() {
                    let _ = inner.socket.send_to(&payload, udp);
                }
            }
            next_periodic = now + ANNOUNCE_INTERVAL;
        }
        if inner.sweeping()
            && sweep_due(
                last_sweep,
                now,
                inner.sweep_requested.load(Ordering::Relaxed),
            )
        {
            inner.sweep_requested.store(false, Ordering::Relaxed);
            last_sweep = Some(now);
            inner.sweep_once(stop);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// First sweep at once, then every [`SWEEP_INTERVAL`], or sooner on request but never
/// within [`SWEEP_MIN_GAP`] of the previous one.
fn sweep_due(last: Option<Instant>, now: Instant, requested: bool) -> bool {
    match last {
        None => true,
        Some(t) => {
            let gap = now.duration_since(t);
            gap >= SWEEP_INTERVAL || (requested && gap >= SWEEP_MIN_GAP)
        }
    }
}

/// An IPv4 interface as the sweep sees it (pure input of [`select_sweep_interfaces`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepInterface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub up: bool,
    pub point_to_point: bool,
    pub broadcast: bool,
}

/// Name prefixes/fragments of interfaces never swept: containers, VMs, VPNs, cellular, Apple
/// peer-to-peer links. (if-addrs does not expose the Windows IfType, so WWAN adapters are
/// caught by name, by having no broadcast address, or by not carrying the default route.)
const VIRTUAL_INTERFACE_HINTS: [&str; 22] = [
    "docker",
    "virbr",
    "vboxnet",
    "vmnet",
    "veth",
    "br-",
    "cni",
    "flannel",
    "tailscale",
    "zt",
    "wg",
    "tun",
    "tap",
    "utun",
    "awdl",
    "llw",
    "pdp_ip",
    "rmnet",
    "wwan",
    "vethernet",
    "virtualbox",
    "vmware",
];
const CELLULAR_HINTS: [&str; 3] = ["cellular", "mobile broadband", "cellulare"];

fn looks_virtual(name: &str) -> bool {
    let n = name.to_lowercase();
    VIRTUAL_INTERFACE_HINTS
        .iter()
        .any(|h| n.starts_with(h) || (h.len() > 4 && n.contains(h)))
        || CELLULAR_HINTS.iter().any(|h| n.contains(h))
}

/// Which interfaces to sweep: up, broadcast-capable, not point-to-point, not loopback,
/// private address, not an obvious virtual/VPN/cellular adapter; and if one of them carries
/// the default route (`default_ip`), only that one.
pub fn select_sweep_interfaces(
    all: &[SweepInterface],
    default_ip: Option<Ipv4Addr>,
) -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let usable: Vec<&SweepInterface> = all
        .iter()
        .filter(|i| {
            i.up && i.broadcast
                && !i.point_to_point
                && !i.ip.is_loopback()
                && i.ip.is_private()
                && !looks_virtual(&i.name)
        })
        .collect();
    let preferred: Vec<&SweepInterface> = usable
        .iter()
        .copied()
        .filter(|i| Some(i.ip) == default_ip)
        .collect();
    let chosen = if preferred.is_empty() {
        usable
    } else {
        preferred
    };
    chosen.iter().map(|i| (i.ip, i.netmask)).collect()
}

/// The local address the OS would use for the default route (no packet is sent: a UDP
/// "connect" only picks a route). `None` without a default route.
fn default_route_ip() -> Option<Ipv4Addr> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    probe.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?; // TEST-NET-1
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// The interfaces this machine sweeps now (see [`select_sweep_interfaces`]).
pub fn sweep_interfaces() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let all: Vec<SweepInterface> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match &i.addr {
            if_addrs::IfAddr::V4(v4) => Some(SweepInterface {
                name: i.name.clone(),
                ip: v4.ip,
                netmask: v4.netmask,
                up: i.is_oper_up(),
                point_to_point: i.is_p2p(),
                broadcast: v4.broadcast.is_some(),
            }),
            _ => None,
        })
        .collect();
    select_sweep_interfaces(&all, default_route_ip())
}

/// Hosts a sweep queries (spec §2.1): for each interface with a private RFC 1918 address,
/// every host of its subnet, but at most its /24 (a /16 office network is not swept);
/// never the interface's own address, network or broadcast address; /31 and /32 are
/// skipped. Deduplicated, at most [`MAX_SWEEP_HOSTS`].
pub fn sweep_targets(interfaces: &[(Ipv4Addr, Ipv4Addr)]) -> Vec<Ipv4Addr> {
    let own: HashSet<Ipv4Addr> = interfaces.iter().map(|(ip, _)| *ip).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (ip, mask) in interfaces {
        if !ip.is_private() {
            continue;
        }
        let mask = u32::from(*mask);
        if mask.leading_ones() + mask.trailing_zeros() != 32 || mask.leading_ones() > 30 {
            continue; // not a contiguous netmask, or /31 /32
        }
        let mask = mask | 0xFFFF_FF00; // at most the /24 around the address
        let net = u32::from(*ip) & mask;
        let broadcast = net | !mask;
        for host in net + 1..broadcast {
            let host = Ipv4Addr::from(host);
            if out.len() >= MAX_SWEEP_HOSTS {
                return out;
            }
            if !own.contains(&host) && seen.insert(host) {
                out.push(host);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// A peer heard from `udp_ip` at `last`.
    fn seen(udp_ip: &str, last: Instant, protected: bool) -> Seen {
        Seen {
            peer: Peer {
                device: DeviceInfo {
                    id: "x".into(),
                    name: "x".into(),
                    platform: "linux".into(),
                },
                addr: SocketAddr::new(ip(udp_ip), 1),
                crypto: Some(1),
                links: None,
            },
            udp: SocketAddr::new(ip(udp_ip), 2),
            last,
            protected,
        }
    }

    /// A distinct private IPv4 address per `i`.
    fn nth_ip(i: u64) -> String {
        format!("10.0.{}.{}", i / 250, 1 + i % 250)
    }

    /// Spec §2 rule 7: at most `MAX_PEERS`; a new id evicts the peer heard least recently,
    /// a known id only refreshes.
    #[test]
    fn peer_table_is_capped() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut map = HashMap::new();
        for i in 0..MAX_PEERS as u64 {
            assert!(remember_peer(
                &mut map,
                &format!("p{i}"),
                seen(&nth_ip(i), at(i), false)
            ));
        }
        // Refreshing p0 makes p1 the oldest.
        assert!(!remember_peer(
            &mut map,
            "p0",
            seen(&nth_ip(0), at(1000), false)
        ));
        assert!(remember_peer(
            &mut map,
            "new",
            seen("10.9.9.9", at(1001), false)
        ));
        assert_eq!(map.len(), MAX_PEERS);
        assert!(map.contains_key("p0") && map.contains_key("new"));
        assert!(!map.contains_key("p1"));
        // Expired peers go first, all at once.
        let late = at(500) + PEER_TTL; // p0 and "new" are still fresh
        assert!(remember_peer(
            &mut map,
            "late",
            seen("10.9.9.8", late, false)
        ));
        assert_eq!(map.len(), 3, "{:?}", map.keys().collect::<Vec<_>>());
    }

    /// Spec §2 rule 7: at most `MAX_PEERS_PER_IP` live ids per source IP; listed ids refresh;
    /// IPv4-mapped IPv6 is the same IP; expired ids free their slot.
    #[test]
    fn peer_table_caps_ids_per_ip() {
        let t0 = Instant::now();
        let mut map = HashMap::new();
        for i in 0..MAX_PEERS_PER_IP {
            assert!(remember_peer(
                &mut map,
                &format!("a{i}"),
                seen("192.168.1.5", t0, false)
            ));
        }
        assert!(!remember_peer(
            &mut map,
            "a-extra",
            seen("192.168.1.5", t0, false)
        ));
        assert!(
            !remember_peer(&mut map, "a-mapped", seen("::ffff:192.168.1.5", t0, false)),
            "IPv4-mapped IPv6 is the same IP"
        );
        assert!(!map.contains_key("a-extra") && !map.contains_key("a-mapped"));
        // Refresh of a listed id still works, also through the mapped form.
        let t1 = t0 + Duration::from_secs(1);
        assert!(!remember_peer(
            &mut map,
            "a0",
            seen("::ffff:192.168.1.5", t1, false)
        ));
        assert_eq!(map["a0"].last, t1);
        // Other IPs are not affected; a protected id is exempt.
        assert!(remember_peer(
            &mut map,
            "b0",
            seen("192.168.1.6", t0, false)
        ));
        assert!(remember_peer(
            &mut map,
            "known",
            seen("192.168.1.5", t0, true)
        ));
        // Loopback (this machine) is exempt, also mapped.
        for i in 0..2 * MAX_PEERS_PER_IP {
            assert!(remember_peer(
                &mut map,
                &format!("lo{i}"),
                seen("127.0.0.1", t0, false)
            ));
        }
        assert!(remember_peer(
            &mut map,
            "lo-mapped",
            seen("::ffff:127.0.0.1", t0, false)
        ));
        assert!(remember_peer(&mut map, "lo-v6", seen("::1", t0, false)));
        map.retain(|k, _| !k.starts_with("lo"));
        // Once the four expire, new ids from that IP are listed again.
        let late = t0 + PEER_TTL + Duration::from_millis(1);
        assert!(remember_peer(
            &mut map,
            "a-late",
            seen("192.168.1.5", late, false)
        ));
        // A listed id moving to a full IP counts as new there.
        for i in 1..MAX_PEERS_PER_IP {
            assert!(remember_peer(
                &mut map,
                &format!("c{i}"),
                seen("192.168.1.7", late, false)
            ));
        }
        let mut full = map.len();
        assert!(remember_peer(
            &mut map,
            "c0",
            seen("192.168.1.7", late, false)
        ));
        full += 1;
        assert!(!remember_peer(
            &mut map,
            "b0",
            seen("192.168.1.7", late, false)
        ));
        assert_eq!(map.len(), full);
        assert_eq!(map["b0"].udp.ip(), ip("192.168.1.6"), "b0 not moved");
    }

    /// Spec §2 rule 7: a flood of new ids from many IPs never evicts a protected peer;
    /// unprotected ones go, least recently heard first.
    #[test]
    fn peer_table_keeps_protected_peers() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut map = HashMap::new();
        assert!(remember_peer(
            &mut map,
            "trusted",
            seen("192.168.1.2", at(0), true)
        ));
        assert!(remember_peer(
            &mut map,
            "stranger",
            seen("192.168.1.3", at(0), false)
        ));
        for i in 0..300u64 {
            remember_peer(
                &mut map,
                &format!("fake-{i}"),
                seen(&nth_ip(i), at(1 + i), false),
            );
        }
        assert_eq!(map.len(), MAX_PEERS);
        assert!(
            map.contains_key("trusted"),
            "protected peer survived the flood"
        );
        assert!(!map.contains_key("stranger"), "unprotected peer evicted");
        assert!(map.contains_key("fake-299"), "newest listed");
        // A table full of protected peers ignores unprotected newcomers...
        let mut map = HashMap::new();
        for i in 0..MAX_PEERS as u64 {
            remember_peer(&mut map, &format!("k{i}"), seen(&nth_ip(i), at(i), true));
        }
        assert!(!remember_peer(
            &mut map,
            "fake",
            seen("10.9.9.9", at(999), false)
        ));
        assert!(!map.contains_key("fake"));
        // ...a protected newcomer replaces the oldest protected peer...
        assert!(remember_peer(
            &mut map,
            "k-new",
            seen("10.9.9.9", at(999), true)
        ));
        assert!(!map.contains_key("k0") && map.len() == MAX_PEERS);
        // ...and expired protected peers still go.
        let late = at(500) + PEER_TTL;
        assert!(remember_peer(
            &mut map,
            "fake2",
            seen("10.9.9.8", late, false)
        ));
        assert!(!map.contains_key("k1"));
    }

    #[test]
    fn local_addresses_only() {
        for ok in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.20",
            "100.64.0.1",
            "100.127.255.254",
            "169.254.3.4",
            "::1",
            "fd00::1",
            "fc12::1",
            "fe80::1",
            "::ffff:192.168.0.2",
        ] {
            assert!(is_local_address(ip(ok)), "{ok}");
        }
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "100.63.255.255",
            "192.169.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
        ] {
            assert!(!is_local_address(ip(bad)), "{bad}");
        }
    }

    /// The send-side announce listener shares DISCOVERY_PORT with a receiver on the same
    /// machine and must leave unicast to it (Windows is checked by hand: no group bind).
    #[cfg(unix)]
    #[test]
    fn announce_listener_leaves_unicast_to_the_receiver() {
        let Ok(receiver) = bind_socket(DISCOVERY_PORT, false) else {
            eprintln!("skipped: UDP {DISCOVERY_PORT} not available here");
            return;
        };
        let Ok(listener) = bind_announce_listener() else {
            eprintln!("skipped: no multicast-capable interface here");
            return;
        };
        let probe = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        // Fail instead of hanging if this OS hands the unicast to the listener (macOS CI).
        receiver
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut buf = [0u8; 16];
        for i in 0..8u8 {
            probe
                .send_to(&[i], (Ipv4Addr::LOCALHOST, DISCOVERY_PORT))
                .unwrap();
            let (n, _) = receiver
                .recv_from(&mut buf)
                .expect("receiver got the unicast");
            assert_eq!(&buf[..n], &[i]);
        }
        listener
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        assert!(
            listener.recv_from(&mut buf).is_err(),
            "listener took unicast"
        );
        // ...while it does hear the group (when this host can loop multicast back).
        let mcast = bind_socket(0, true).unwrap();
        if mcast
            .send_to(b"m", SocketAddrV4::new(MULTICAST_ADDR, DISCOVERY_PORT))
            .is_ok()
        {
            let (n, _) = listener
                .recv_from(&mut buf)
                .expect("listener heard the group");
            assert_eq!(&buf[..n], b"m");
        }
    }

    #[test]
    fn limiter_dedupes_and_caps() {
        let mut l = CallbackLimiter::default();
        let now = Instant::now();
        let a = ip("192.168.1.2");
        assert!(l.admit(a, "t1", now));
        assert!(!l.admit(a, "t2", now), "one outstanding per source IP");
        l.release(a);
        assert!(l.admit(a, "t1", now), "failed connect: the token may retry");
        l.mark_used("t1", now);
        l.release(a);
        assert!(!l.admit(a, "t1", now), "token that connected back");
        for i in 3..=MAX_CALLBACKS_PER_MINUTE {
            assert!(l.admit(a, &format!("t{i}"), now), "attempt {i}");
            l.release(a);
        }
        assert!(!l.admit(a, "fresh", now), "per-IP cap");
        let mut n = MAX_CALLBACKS_PER_MINUTE;
        for i in 0..MAX_CALLBACKS_PER_MINUTE_TOTAL - n {
            assert!(l.admit(ip(&format!("10.0.0.{i}")), &format!("u{i}"), now));
            n += 1;
        }
        assert_eq!(n, MAX_CALLBACKS_PER_MINUTE_TOTAL);
        assert!(!l.admit(ip("10.0.1.1"), "other", now), "global cap");
        let later = now + Duration::from_secs(61);
        assert!(l.admit(ip("10.0.1.1"), "other", later));
        assert!(
            !l.admit(ip("10.0.1.2"), "t1", later),
            "used tokens remembered for 2 min"
        );
        assert!(l.admit(ip("10.0.1.2"), "t1", now + Duration::from_secs(181)));
    }

    fn v4(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn sweep_covers_the_local_slash_24_at_most() {
        let t = sweep_targets(&[(v4("192.168.1.20"), v4("255.255.255.0"))]);
        assert_eq!(t.len(), 253, "254 hosts minus our own address");
        assert_eq!(t[0], v4("192.168.1.1"));
        assert_eq!(*t.last().unwrap(), v4("192.168.1.254"));
        assert!(!t.contains(&v4("192.168.1.20")));
        // A /16 is narrowed to the /24 around us.
        let t = sweep_targets(&[(v4("10.7.42.9"), v4("255.255.0.0"))]);
        assert_eq!(t.len(), 253);
        assert!(t.iter().all(|h| h.octets()[..3] == [10, 7, 42]));
        // A small subnet (iPhone hotspot /28) stays small.
        let t = sweep_targets(&[(v4("172.20.10.2"), v4("255.255.255.240"))]);
        assert_eq!(
            t,
            (1..15)
                .filter(|&h| h != 2)
                .map(|h| Ipv4Addr::new(172, 20, 10, h))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn sweep_skips_public_tiny_and_odd_subnets() {
        assert!(sweep_targets(&[(v4("8.8.8.8"), v4("255.255.255.0"))]).is_empty());
        assert!(
            sweep_targets(&[(v4("100.64.1.2"), v4("255.255.255.0"))]).is_empty(),
            "CGNAT"
        );
        assert!(
            sweep_targets(&[(v4("169.254.1.2"), v4("255.255.0.0"))]).is_empty(),
            "link-local"
        );
        assert!(sweep_targets(&[(v4("192.168.1.2"), v4("255.255.255.254"))]).is_empty());
        assert!(sweep_targets(&[(v4("192.168.1.2"), v4("255.255.255.255"))]).is_empty());
        assert!(sweep_targets(&[(v4("192.168.1.2"), v4("255.0.255.0"))]).is_empty());
    }

    #[test]
    fn sweep_dedupes_and_caps() {
        let two = [
            (v4("192.168.1.20"), v4("255.255.255.0")),
            (v4("192.168.1.21"), v4("255.255.255.0")),
        ];
        let t = sweep_targets(&two);
        assert_eq!(t.len(), 252, "same /24 twice, both own addresses left out");
        let many: Vec<_> = (0..10)
            .map(|i| (Ipv4Addr::new(10, 0, i, 1), v4("255.255.255.0")))
            .collect();
        assert_eq!(sweep_targets(&many).len(), MAX_SWEEP_HOSTS);
        assert_eq!(MAX_SWEEP_HOSTS, 256, "one /24 at most");
    }

    fn iface(name: &str, ip: &str) -> SweepInterface {
        SweepInterface {
            name: name.into(),
            ip: v4(ip),
            netmask: v4("255.255.255.0"),
            up: true,
            point_to_point: false,
            broadcast: true,
        }
    }

    #[test]
    fn sweep_interface_selection() {
        let wifi = iface("en0", "192.168.1.20");
        let mut down = iface("eth1", "192.168.5.2");
        down.up = false;
        let mut p2p = iface("ppp0", "10.64.0.2");
        p2p.point_to_point = true;
        let mut nobcast = iface("Ethernet 3", "10.9.0.2");
        nobcast.broadcast = false;
        let all = vec![
            wifi.clone(),
            down,
            p2p,
            nobcast,
            iface("docker0", "172.17.0.1"),
            iface("virbr0", "192.168.122.1"),
            iface("vboxnet0", "192.168.56.1"),
            iface("vEthernet (Default Switch)", "172.25.16.1"),
            iface("VirtualBox Host-Only Network", "192.168.57.1"),
            iface("Cellular", "10.20.30.40"),
            iface("pdp_ip0", "10.1.1.1"),
            iface("lo", "127.0.0.1"),
            iface("Wi-Fi 2", "8.8.4.4"),
        ];
        let only = vec![(wifi.ip, wifi.netmask)];
        assert_eq!(select_sweep_interfaces(&all, None), only);
        assert_eq!(select_sweep_interfaces(&all, Some(wifi.ip)), only);
        // Two real LANs: the one with the default route wins; without one, both.
        let eth = iface("Ethernet", "10.0.0.5");
        let both = vec![wifi.clone(), eth.clone()];
        assert_eq!(
            select_sweep_interfaces(&both, Some(eth.ip)),
            vec![(eth.ip, eth.netmask)]
        );
        assert_eq!(
            select_sweep_interfaces(&both, Some(v4("100.70.1.1"))).len(),
            2
        );
    }

    #[test]
    fn sweep_schedule() {
        let t0 = Instant::now();
        assert!(sweep_due(None, t0, false));
        assert!(!sweep_due(Some(t0), t0 + Duration::from_secs(1), true));
        assert!(sweep_due(Some(t0), t0 + SWEEP_MIN_GAP, true));
        assert!(!sweep_due(Some(t0), t0 + SWEEP_MIN_GAP, false));
        assert!(sweep_due(Some(t0), t0 + SWEEP_INTERVAL, false));
    }

    #[test]
    fn trusted_source_needs_known_local_ip() {
        let known = ip("192.168.1.20");
        assert!(trusted_source(known, ip("192.168.1.20")));
        assert!(trusted_source(known, ip("::ffff:192.168.1.20")));
        assert!(!trusted_source(known, ip("192.168.1.21")));
        assert!(!trusted_source(ip("8.8.8.8"), ip("8.8.8.8")));
    }
}
