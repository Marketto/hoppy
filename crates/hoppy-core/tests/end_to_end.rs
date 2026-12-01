//! Loopback end-to-end tests: discovery + transfer between two in-process nodes, protocol
//! v1 security (encryption, SAS, trust on first use, emoji verification) and v0 fallback.

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use hoppy_core::links::{InboxEntry, InboxKind, Link, LinkEnd, Links};
use hoppy_core::protocol::{
    self, CallbackHello, Decision, DiscoveryMessage, FileEntry, LinkAi, LinkDir, LinkField,
    Message, MessageKind, TextKind,
};
use hoppy_core::session::{
    Initiator, MAX_HANDSHAKE_MESSAGE, NoiseReader, NoiseWriter, Responder, read_frame, write_frame,
};
use hoppy_core::transfer::{receive_one, serve};
use hoppy_core::{
    DeviceInfo, DeviceKey, Discovery, DiscoveryConfig, Error, LinkOpenOutcome, LinkSendOutcome,
    Local, MessageAnswer, Offer, Peer, PeerKey, Progress, ReceiveHandler, SendOutcome, SessionInfo,
    Sweep, TrustState, Warning, accept_callbacks, close_link, link_open_field, open_link,
    open_link_split, send_files, send_files_on_channel, send_files_on_link, send_message,
    send_to_peer,
};

fn device(id: &str, name: &str) -> DeviceInfo {
    DeviceInfo {
        id: id.into(),
        name: name.into(),
        platform: "linux".into(),
    }
}

fn local(id: &str, name: &str) -> Local {
    Local::ephemeral(device(id, name))
}

struct Recorder {
    accept: bool,
    /// Pretend to be `hoppy receive --yes` (accepts without a person).
    auto: bool,
    finished: Mutex<Vec<Result<Vec<PathBuf>, String>>>,
    /// The session of every offer that reached `decide`.
    sessions: Mutex<Vec<SessionInfo>>,
    blocked: Mutex<Vec<String>>,
    warnings: Mutex<Vec<Warning>>,
}

impl Recorder {
    fn new(accept: bool) -> Self {
        Self {
            accept,
            auto: false,
            finished: Mutex::new(Vec::new()),
            sessions: Mutex::new(Vec::new()),
            blocked: Mutex::new(Vec::new()),
            warnings: Mutex::new(Vec::new()),
        }
    }
}

impl ReceiveHandler for Recorder {
    fn decide(&self, _offer: &Offer, _from: SocketAddr, session: &SessionInfo) -> bool {
        self.sessions.lock().unwrap().push(session.clone());
        self.accept
    }
    fn finished(&self, _from: SocketAddr, result: &Result<Vec<PathBuf>, Error>) {
        let r = result.as_ref().cloned().map_err(ToString::to_string);
        self.finished.lock().unwrap().push(r);
    }
    fn blocked(&self, _from: SocketAddr, _offer: &Offer, _session: &SessionInfo, reason: &str) {
        self.blocked.lock().unwrap().push(reason.into());
    }
    fn warning(&self, _from: SocketAddr, warning: &Warning) {
        self.warnings.lock().unwrap().push(warning.clone());
    }
    fn auto_accepts(&self) -> bool {
        self.auto
    }
}

/// A receiver on loopback with its own identity ("rx", "Receiver").
fn start_receiver(accept: bool) -> (SocketAddr, tempfile::TempDir, Arc<Recorder>) {
    let (addr, dir, rec, _) = start_receiver_as(accept, local("rx", "Receiver"));
    (addr, dir, rec)
}

fn start_receiver_as(
    accept: bool,
    me: Local,
) -> (SocketAddr, tempfile::TempDir, Arc<Recorder>, Local) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::new(accept));
    let handler: Arc<dyn ReceiveHandler> = recorder.clone();
    let out = dir.path().to_path_buf();
    let me2 = me.clone();
    thread::spawn(move || serve(listener, out, me2, handler));
    (addr, dir, recorder, me)
}

/// The peer as discovery would list it (v1, with its id).
fn peer_at(me: &Local, addr: SocketAddr) -> Peer {
    Peer {
        device: me.device.clone(),
        addr,
        crypto: Some(1),
        links: None,
    }
}

fn wait_finished(rec: &Recorder) -> Result<Vec<PathBuf>, String> {
    for _ in 0..100 {
        if let Some(r) = rec.finished.lock().unwrap().pop() {
            return r;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("receiver never finished");
}

#[test]
fn sends_multiple_files_and_verifies_content() {
    let (addr, out, rec) = start_receiver(true);
    let src = tempfile::tempdir().unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(src.path().join("big.bin"), &big).unwrap();
    fs::write(src.path().join("empty.txt"), b"").unwrap();
    fs::write(src.path().join("ciao 🐰.txt"), "ciao").unwrap();
    let paths = ["big.bin", "empty.txt", "ciao 🐰.txt"]
        .map(|n| src.path().join(n))
        .to_vec();

    let mut last_done = 0;
    let mut session = None;
    let outcome = send_files(addr, &local("a", "A"), &paths, &mut |p| match p {
        Progress::Bytes { done, .. } => last_done = done,
        Progress::Session(s) => session = Some(s),
        _ => {}
    })
    .unwrap();
    assert!(session.unwrap().encrypted, "v1 ↔ v1 is always encrypted");

    assert_eq!(outcome, SendOutcome::Delivered);
    assert_eq!(last_done, big.len() as u64 + 4);
    let saved = wait_finished(&rec).unwrap();
    assert_eq!(saved.len(), 3);
    assert_eq!(fs::read(out.path().join("big.bin")).unwrap(), big);
    assert_eq!(fs::read(out.path().join("empty.txt")).unwrap(), b"");
    assert_eq!(
        fs::read_to_string(out.path().join("ciao 🐰.txt")).unwrap(),
        "ciao"
    );
    let leftovers: Vec<_> = fs::read_dir(out.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".hoppy-part")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn name_clash_gets_counter() {
    let (addr, out, rec) = start_receiver(true);
    fs::write(out.path().join("doc.txt"), "old").unwrap();
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("doc.txt"), "new").unwrap();
    send_files(
        addr,
        &local("a", "A"),
        &[src.path().join("doc.txt")],
        &mut |_| {},
    )
    .unwrap();
    wait_finished(&rec).unwrap();
    assert_eq!(
        fs::read_to_string(out.path().join("doc.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        fs::read_to_string(out.path().join("doc (1).txt")).unwrap(),
        "new"
    );
}

#[test]
fn parallel_receives_of_the_same_name_never_overwrite() {
    const SENDERS: usize = 6;
    let (addr, out, rec) = start_receiver(true);
    let barrier = Arc::new(std::sync::Barrier::new(SENDERS));
    let senders: Vec<_> = (0..SENDERS)
        .map(|i| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let src = tempfile::tempdir().unwrap();
                let path = src.path().join("same.txt");
                fs::write(&path, format!("from sender {i}")).unwrap();
                let me = local(&format!("s{i}"), &format!("S{i}"));
                barrier.wait();
                send_files(addr, &me, &[path], &mut |_| {}).unwrap()
            })
        })
        .collect();
    for s in senders {
        assert_eq!(s.join().unwrap(), SendOutcome::Delivered);
    }
    for _ in 0..SENDERS {
        wait_finished(&rec).unwrap();
    }
    let mut got: Vec<String> = fs::read_dir(out.path())
        .unwrap()
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    got.sort();
    let mut want: Vec<String> = (0..SENDERS).map(|i| format!("from sender {i}")).collect();
    want.sort();
    assert_eq!(got, want, "every file kept, none overwritten, no part left");
}

#[test]
fn idle_connection_flood_is_capped_per_ip() {
    let (addr, _out, rec) = start_receiver(true);
    // Idle connections that never send a hello each hold a slot (up to the 10 s deadline).
    let idle: Vec<TcpStream> = (0..hoppy_core::guard::MAX_CONNECTIONS_PER_IP)
        .map(|_| TcpStream::connect(addr).unwrap())
        .collect();
    let mut extra = TcpStream::connect(addr).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut byte = [0u8; 1];
    match extra.read(&mut byte) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("over the per-IP cap the connection must be closed at once: {other:?}"),
    }
    // Closing the idle ones frees the slots: a real send goes through again.
    drop(idle);
    thread::sleep(Duration::from_millis(300));
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("x.txt"), "x").unwrap();
    let outcome = send_files(
        addr,
        &local("a", "A"),
        &[src.path().join("x.txt")],
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(outcome, SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
}

/// Slow-loris on v0: a client trickling its hello/offer one byte at a time (each read well
/// within the 30 s per-read timeout) is cut at the receiver's whole deadline (10 s), so it
/// cannot keep the capped slots forever.
#[test]
fn trickling_v0_clients_are_cut_at_the_deadline() {
    let (addr, _out, rec) = start_receiver(true);
    let started = std::time::Instant::now();
    let tricklers: Vec<_> = (0..hoppy_core::guard::MAX_CONNECTIONS_PER_IP)
        .map(|_| {
            thread::spawn(move || {
                let mut s = TcpStream::connect(addr).unwrap();
                s.write_all(b"HOPY\x00").unwrap();
                // A length prefix promising a frame, then one byte every 500 ms.
                let _ = s.write_all(&[0, 0, 0, 200]);
                for _ in 0..60 {
                    thread::sleep(Duration::from_millis(500));
                    if s.write_all(b" ").is_err() {
                        return started.elapsed();
                    }
                }
                panic!("the trickling client was never cut");
            })
        })
        .collect();
    thread::sleep(Duration::from_millis(500));
    // All per-IP slots are held now: an extra connection is closed unread.
    let mut extra = TcpStream::connect(addr).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut byte = [0u8; 1];
    assert!(matches!(extra.read(&mut byte), Ok(0) | Err(_)));
    for t in tricklers {
        let cut = t.join().unwrap();
        assert!(
            cut >= Duration::from_secs(9) && cut < Duration::from_secs(20),
            "{cut:?}"
        );
    }
    // The slots are free again: a real send goes through.
    let (_src, path) = small_file("after.txt", b"ok");
    let outcome = send_files(addr, &local("a", "A"), &[path], &mut |_| {}).unwrap();
    assert_eq!(outcome, SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
}

/// With plaintext disabled a v0 hello is refused at once, before the offer is read, and the
/// sender still reads the Decision.
#[test]
fn v0_refused_right_after_the_hello_when_plaintext_is_off() {
    let mut me = local("rx", "Receiver");
    me.policy.allow_plaintext = false;
    let (addr, _out, rec, _) = start_receiver_as(true, me);
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    protocol::write_hello(&mut s).unwrap();
    // The Decision comes without any offer being sent.
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("encryption_required"));
    // A sender that writes its offer anyway is not reset before it reads the answer.
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        sender: device("tx", "S"),
        files: vec![FileEntry {
            name: "x.txt".into(),
            size: 1,
        }],
        link: None,
        channel: None,
        message: None,
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("encryption_required"));
    assert!(rec.sessions.lock().unwrap().is_empty(), "nobody was asked");
}

#[test]
fn declined_offer_reports_reason() {
    let (addr, out, _rec) = start_receiver(false);
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("x.txt"), "x").unwrap();
    let outcome = send_files(
        addr,
        &local("a", "A"),
        &[src.path().join("x.txt")],
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(outcome, SendOutcome::Declined(Some("declined".into())));
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
}

#[test]
fn rejects_directories_on_send() {
    let src = tempfile::tempdir().unwrap();
    let err = send_files(
        "127.0.0.1:9".parse().unwrap(),
        &local("a", "A"),
        &[src.path().to_path_buf()],
        &mut |_| {},
    );
    assert!(matches!(err, Err(Error::Input(_))));
}

/// A malicious sender (plaintext v0 client): traversal name and a wrong hash.
#[test]
fn receiver_sanitizes_names_and_drops_corrupt_files() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().to_path_buf();
    let rec = Arc::new(Recorder::new(true));
    let rec2 = rec.clone();
    let server = thread::spawn(move || {
        let (stream, from) = listener.accept().unwrap();
        receive_one(stream, from, &dir, &local("rx", "R"), rec2.as_ref())
    });

    let mut s = std::net::TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        sender: device("evil", "Evil"),
        files: vec![
            FileEntry {
                name: "../../escape.txt".into(),
                size: 2,
            },
            FileEntry {
                name: "bad.txt".into(),
                size: 3,
            },
        ],
        link: None,
        channel: None,
        message: None,
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert!(d.accept);
    s.write_all(b"ok").unwrap();
    s.write_all(&sha256(b"ok")).unwrap();
    s.write_all(b"bad").unwrap();
    s.write_all(&[0u8; 32]).unwrap();
    let result: protocol::TransferResult = protocol::read_json(&mut s).unwrap();
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);

    assert!(!result.ok);
    assert!(result.error.unwrap().contains("bad.txt"));
    assert!(server.join().unwrap().unwrap().is_err());
    assert_eq!(
        fs::read_to_string(out.path().join("escape.txt")).unwrap(),
        "ok"
    );
    assert!(!out.path().join("bad.txt").exists());
    assert!(!out.path().parent().unwrap().join("escape.txt").exists());
    // v0 → v1 receiver: accepted during the transition, flagged as not encrypted.
    assert_eq!(*rec.sessions.lock().unwrap(), [SessionInfo::plaintext()]);
}

#[test]
fn invalid_names_reject_the_offer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().to_path_buf();
    let rec = Arc::new(Recorder::new(true));
    let server = thread::spawn(move || {
        let (stream, from) = listener.accept().unwrap();
        receive_one(stream, from, &dir, &local("rx", "R"), rec.as_ref()).is_none()
    });
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        sender: device("e", "E"),
        files: vec![FileEntry {
            name: "..".into(),
            size: 1,
        }],
        link: None,
        channel: None,
        message: None,
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("invalid_offer"));
    assert!(server.join().unwrap());
}

/// Spec §3: sizes that wrap a 64-bit total (two files of 2^63 bytes "add up" to 0) are
/// refused before anyone is asked.
#[test]
fn oversized_offer_is_invalid() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().to_path_buf();
    let rec = Arc::new(Recorder::new(true));
    let rec2 = rec.clone();
    let server = thread::spawn(move || {
        let (stream, from) = listener.accept().unwrap();
        receive_one(stream, from, &dir, &local("rx", "R"), rec2.as_ref()).is_none()
    });
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let file = |name: &str| FileEntry {
        name: name.into(),
        size: 1 << 63,
    };
    let offer = Offer::files(device("e", "E"), vec![file("a.bin"), file("b.bin")]);
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("invalid_offer"));
    assert!(server.join().unwrap());
    assert!(rec.sessions.lock().unwrap().is_empty(), "nobody was asked");
}

#[test]
fn discovery_finds_peer_over_unicast_seed() {
    let mut a_cfg = DiscoveryConfig::new(device("node-a", "Alpha"), 1111);
    a_cfg.bind_port = 0;
    a_cfg.use_multicast = false;
    let a = Discovery::start(a_cfg).unwrap();

    let mut b_cfg = DiscoveryConfig::new(device("node-b", "Beta"), 2222);
    b_cfg.bind_port = 0;
    b_cfg.use_multicast = false;
    b_cfg.seeds = vec![format!("127.0.0.1:{}", a.local_port()).parse().unwrap()];
    let b = Discovery::start(b_cfg).unwrap();

    let seen_by_b = b.wait_for_peers(1, Duration::from_secs(3));
    let seen_by_a = a.wait_for_peers(1, Duration::from_secs(3));
    assert_eq!(seen_by_b[0].device.name, "Alpha");
    assert_eq!(seen_by_b[0].addr.port(), 1111);
    assert_eq!(seen_by_a[0].device.name, "Beta");
    assert_eq!(seen_by_a[0].addr.port(), 2222);

    drop(b); // sends bye
    thread::sleep(Duration::from_millis(300));
    assert!(a.peers().is_empty());
}

fn announce(id: &str) -> Vec<u8> {
    DiscoveryMessage::new(MessageKind::Announce, &device(id, "F"), 9).encode()
}

fn wait_listed(d: &Discovery, id: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if d.peers().iter().any(|p| p.device.id == id) {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Spec §2 rule 7: a flood of made-up ids lists at most `MAX_PEERS` devices, the most
/// recently heard ones. From loopback (exempt from the per-IP cap, which the unit tests of
/// `discovery.rs` cover): several nodes on one machine all get listed.
#[test]
fn discovery_peer_flood_is_capped() {
    use hoppy_core::discovery::{MAX_PEERS, MAX_PEERS_PER_IP};
    let a = loopback_discovery(device("node-a", "Alpha"), 1111, None);
    let flood = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let to = SocketAddr::from(([127, 0, 0, 1], a.local_port()));
    let total = MAX_PEERS + 44;
    for i in 0..total {
        flood.send_to(&announce(&format!("fake-{i}")), to).unwrap();
        if i % 32 == 31 {
            thread::sleep(Duration::from_millis(5)); // stay under the socket buffer
        }
    }
    assert!(
        wait_listed(&a, &format!("fake-{}", total - 1)),
        "newest listed"
    );
    let peers = a.peers();
    assert!(peers.len() <= MAX_PEERS, "{}", peers.len());
    assert!(peers.len() > MAX_PEERS_PER_IP, "loopback is exempt");
    assert!(
        !peers.iter().any(|p| p.device.id == "fake-0"),
        "oldest dropped"
    );
}

/// Spec §2 rule 7: a 300-id flood from many IPs fills the table but never evicts a protected
/// peer (`Discovery::set_protected`); an unprotected real peer is pushed out. Needs the
/// whole 127/8 on loopback (Linux, Windows); skipped where 127.0.1.x cannot be bound (macOS).
#[test]
fn discovery_flood_from_many_ips_keeps_protected_peers() {
    use hoppy_core::discovery::MAX_PEERS;
    let Ok(probe) = std::net::UdpSocket::bind("127.0.1.1:0") else {
        eprintln!("skipped: 127.0.1.1 is not a loopback address here");
        return;
    };
    drop(probe);
    let a = loopback_discovery(device("node-a", "Alpha"), 1111, None);
    a.set_protected(Arc::new(|id: &str| id == "friend"));
    let to = SocketAddr::from(([127, 0, 0, 1], a.local_port()));
    let friend = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    friend.send_to(&announce("friend"), to).unwrap();
    friend.send_to(&announce("stranger"), to).unwrap();
    assert!(wait_listed(&a, "friend") && wait_listed(&a, "stranger"));
    let sockets: Vec<std::net::UdpSocket> = (1..=75)
        .map(|i| std::net::UdpSocket::bind(format!("127.0.1.{i}:0")).unwrap())
        .collect();
    let mut n = 0;
    for round in 0..4 {
        for s in &sockets {
            s.send_to(&announce(&format!("fake-{round}-{n}")), to)
                .unwrap();
            n += 1;
            if n % 32 == 0 {
                thread::sleep(Duration::from_millis(5)); // stay under the socket buffer
            }
        }
    }
    assert_eq!(n, 300);
    let last = format!("fake-3-{}", n - 1);
    assert!(wait_listed(&a, &last), "newest listed");
    let peers = a.peers();
    assert_eq!(peers.len(), MAX_PEERS);
    assert!(
        peers.iter().any(|p| p.device.id == "friend"),
        "protected peer kept"
    );
    assert!(
        !peers.iter().any(|p| p.device.id == "stranger"),
        "unprotected peer evicted"
    );
}

/// The receivers' protection hook: ids in the trust store or with a link.
#[test]
fn known_peers_are_trusted_or_linked() {
    let me = local("me", "Me").with_links(Links::new());
    let known = me.known_peers();
    assert!(!known("pinned") && !known("linked") && !known("other"));
    me.trust
        .pin(&PeerKey {
            id: "pinned".into(),
            name: "P".into(),
            platform: "linux".into(),
            fingerprint: "A".repeat(52),
        })
        .unwrap();
    let link = Link::new(
        "l1",
        "linked",
        "L",
        [7; 32],
        LinkDir::Both,
        LinkAi::Ask,
        true,
    );
    me.links().unwrap().table.insert(link).unwrap();
    assert!(known("linked"), "links are checked every time");
    // The trust ids are cached for KNOWN_IDS_REFRESH.
    let fresh = me.known_peers();
    assert!(fresh("pinned") && fresh("linked") && !fresh("other"));
}

/// Spec §2.1: a node that cannot use multicast (iOS without the entitlement) finds a
/// receiver with unicast queries only, the receiver lists it, and switching it to send-only
/// and back is seen at once (bye / announce to known peers).
#[test]
fn unicast_sweep_finds_and_is_found() {
    let mut a_cfg = DiscoveryConfig::new(device("node-a", "Alpha"), 1111);
    a_cfg.bind_port = 0;
    a_cfg.use_multicast = false;
    let a = Discovery::start(a_cfg).unwrap();

    let mut b_cfg = DiscoveryConfig::new(device("ipad", "iPad"), 2222);
    b_cfg.bind_port = 0;
    b_cfg.use_multicast = false;
    b_cfg.sweep = Sweep::Hosts(vec![SocketAddr::from(([127, 0, 0, 1], a.local_port()))]);
    let b = Discovery::start(b_cfg).unwrap();

    let seen_by_b = b.wait_for_peers(1, Duration::from_secs(3));
    assert_eq!(seen_by_b[0].device.name, "Alpha");
    let seen_by_a = a.wait_for_peers(1, Duration::from_secs(3));
    assert_eq!(seen_by_a[0].device.name, "iPad");
    assert_eq!(seen_by_a[0].addr.port(), 2222);

    b.set_transfer_port(0);
    assert_eq!(b.transfer_port(), 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !a.peers().is_empty() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(a.peers().is_empty(), "bye reached the known peer");

    b.set_transfer_port(3333);
    let seen_by_a = a.wait_for_peers(1, Duration::from_secs(3));
    assert_eq!(seen_by_a[0].addr.port(), 3333);
    drop(b);
    thread::sleep(Duration::from_millis(300));
    assert!(a.peers().is_empty());
}

fn loopback_discovery(me: DeviceInfo, transfer_port: u16, seed: Option<u16>) -> Discovery {
    let mut cfg = DiscoveryConfig::new(me, transfer_port);
    cfg.bind_port = 0;
    cfg.use_multicast = false;
    cfg.seeds = seed
        .map(|p| vec![SocketAddr::from(([127, 0, 0, 1], p))])
        .unwrap_or_default();
    Discovery::start(cfg).unwrap()
}

/// A port nothing listens on, so a direct connect is refused (stands in for a firewall).
fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Spec §6: the receiver's TCP port is unreachable, so the sender asks it to connect back.
#[test]
fn callback_delivers_when_direct_connect_fails() {
    let (addr, out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    let r_disc = loopback_discovery(r_local.device.clone(), addr.port(), None);
    let handler: Arc<dyn ReceiveHandler> = rec.clone();
    accept_callbacks(&r_disc, out.path().to_path_buf(), r_local.clone(), handler);

    let me = local("tx", "Sender");
    let s_disc = loopback_discovery(me.device.clone(), 0, Some(r_disc.local_port()));
    let mut peer = s_disc.wait_for_peers(1, Duration::from_secs(3)).remove(0);
    assert_eq!(peer.device.id, "rx");
    peer.addr.set_port(closed_port());

    let src = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..1_000_000u32).map(|i| (i % 253) as u8).collect();
    fs::write(src.path().join("via callback.bin"), &data).unwrap();
    assert_eq!(peer.crypto, Some(1), "v1 announce");
    let mut sas = None;
    let outcome = send_to_peer(
        &peer,
        &me,
        Some(&s_disc),
        &[src.path().join("via callback.bin")],
        &mut |p| {
            if let Progress::Session(s) = p {
                sas = s.sas;
            }
        },
    )
    .unwrap();
    assert_eq!(outcome, SendOutcome::Delivered);
    assert_eq!(wait_finished(&rec).unwrap().len(), 1);
    assert_eq!(fs::read(out.path().join("via callback.bin")).unwrap(), data);
    // Encrypted over the callback connection too, same SAS on both ends.
    let seen = rec.sessions.lock().unwrap()[0].clone();
    assert!(seen.encrypted);
    assert_eq!(seen.sas, sas);
    assert_eq!(seen.peer.unwrap().fingerprint, me.fingerprint());
}

#[test]
fn direct_failure_without_discovery_is_unreachable() {
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("x.txt"), "x").unwrap();
    let peer = Peer {
        device: device("rx", "R"),
        addr: SocketAddr::from(([127, 0, 0, 1], closed_port())),
        crypto: Some(1),
        links: None,
    };
    let err = send_to_peer(
        &peer,
        &local("tx", "S"),
        None,
        &[src.path().join("x.txt")],
        &mut |_| {},
    );
    assert!(matches!(err, Err(Error::Unreachable(_))), "{err:?}");
}

/// Sender side: only a connection with the right token and receiver id is used. The fake
/// receiver is a v0 node (no `crypto` field), so the session falls back to plaintext.
#[test]
fn callback_sender_verifies_token_and_id() {
    let fake_r = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    fake_r
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let me = local("tx", "Sender");
    let s_disc = loopback_discovery(
        me.device.clone(),
        0,
        Some(fake_r.local_addr().unwrap().port()),
    );

    // Answer the sender's query like a (v0) receiver whose TCP port is closed.
    let mut buf = [0u8; 2048];
    let (_, s_udp) = fake_r.recv_from(&mut buf).unwrap();
    let announce = DiscoveryMessage {
        crypto: None,
        ..DiscoveryMessage::new(MessageKind::Announce, &device("rx", "R"), closed_port())
    };
    fake_r.send_to(&announce.encode(), s_udp).unwrap();
    let peer = s_disc.wait_for_peers(1, Duration::from_secs(3)).remove(0);

    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("x.txt"), "x").unwrap();
    let path = src.path().join("x.txt");
    let sender = thread::spawn(move || {
        let r = send_to_peer(&peer, &me, Some(&s_disc), &[path], &mut |_| {});
        drop(s_disc);
        r
    });

    let callback = loop {
        let (n, from) = fake_r.recv_from(&mut buf).unwrap();
        let Some(m) = DiscoveryMessage::decode(&buf[..n]) else {
            continue;
        };
        if m.kind == MessageKind::Callback {
            assert_eq!(from, s_udp, "sent from the discovery socket");
            break m;
        }
    };
    assert_eq!(callback.to.as_deref(), Some("rx"));
    assert_eq!(callback.id, "tx");
    let token = callback.token.clone().unwrap();
    let target = SocketAddr::from(([127, 0, 0, 1], callback.port));

    for (id, tok) in [("rx", "0".repeat(32)), ("someone-else", token.clone())] {
        let mut s = std::net::TcpStream::connect(target).unwrap();
        let hello = CallbackHello {
            id: id.into(),
            token: tok,
            crypto: None,
            links: None,
        };
        protocol::write_callback_hello(&mut s, &hello).unwrap();
        let mut rest = Vec::new();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.read_to_end(&mut rest);
        assert!(
            rest.is_empty(),
            "sender must close a connection with a bad hello"
        );
    }

    let mut s = std::net::TcpStream::connect(target).unwrap();
    let hello = CallbackHello {
        id: "rx".into(),
        token,
        crypto: None,
        links: None,
    };
    protocol::write_callback_hello(&mut s, &hello).unwrap();
    assert_eq!(
        protocol::read_hello(&mut s).unwrap(),
        protocol::VERSION,
        "v0 peer"
    );
    let offer: Offer = protocol::read_json(&mut s).unwrap();
    assert_eq!(offer.files[0].name, "x.txt");
    protocol::write_json(&mut s, &Decision::reject("declined")).unwrap();
    let outcome = sender.join().unwrap().unwrap();
    assert_eq!(outcome, SendOutcome::Declined(Some("declined".into())));
}

/// A TCP connection from a specific loopback source IP (127.0.0.2 stands in for another
/// LAN host). `None` where the OS has no 127/8 beyond 127.0.0.1 (macOS by default).
fn connect_from(src: [u8; 4], to: SocketAddr) -> Option<std::net::TcpStream> {
    use socket2::{Domain, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    s.bind(&SocketAddr::from((src, 0)).into()).ok()?;
    s.connect(&to.into()).ok()?;
    Some(s.into())
}

/// Spec §6 sender steps 2–3: while a callback is pending, only the receiver's known IP may
/// speak for its id (announces from elsewhere are ignored, connections from elsewhere are
/// closed unread), and the hello must arrive whole within 3 s and fit in 1 KiB.
#[test]
fn callback_sender_ignores_other_ips_and_slow_hellos() {
    use std::time::Instant;
    let fake_r = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    fake_r
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let me = local("tx", "Sender");
    let s_disc = loopback_discovery(
        me.device.clone(),
        0,
        Some(fake_r.local_addr().unwrap().port()),
    );
    let mut buf = [0u8; 2048];
    let (_, s_udp) = fake_r.recv_from(&mut buf).unwrap();
    let rx = device("rx", "R");
    let announce = DiscoveryMessage {
        crypto: None,
        ..DiscoveryMessage::new(MessageKind::Announce, &rx, closed_port())
    };
    fake_r.send_to(&announce.encode(), s_udp).unwrap();
    let peer = s_disc.wait_for_peers(1, Duration::from_secs(3)).remove(0);

    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("x.txt"), "x").unwrap();
    let path = src.path().join("x.txt");
    let sender = thread::spawn(move || {
        let r = send_to_peer(&peer, &me, Some(&s_disc), &[path], &mut |_| {});
        drop(s_disc);
        r
    });
    let next_callback = |sock: &std::net::UdpSocket| {
        let mut buf = [0u8; 2048];
        loop {
            let (n, _) = sock.recv_from(&mut buf).ok()?;
            if let Some(m) = DiscoveryMessage::decode(&buf[..n])
                && m.kind == MessageKind::Callback
            {
                return Some(m);
            }
        }
    };
    let callback = next_callback(&fake_r).expect("callback datagram");
    let token = callback.token.clone().unwrap();
    let target = SocketAddr::from(([127, 0, 0, 1], callback.port));

    if let Ok(spoof) = std::net::UdpSocket::bind("127.0.0.2:0") {
        // Someone else claims the receiver's id: no token for them, re-sends stay put.
        spoof
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        for _ in 0..3 {
            spoof.send_to(&announce.encode(), s_udp).unwrap();
            assert!(next_callback(&spoof).is_none(), "token sent to a spoofer");
        }
        let again = next_callback(&fake_r).expect("re-send still reaches the real receiver");
        assert_eq!(again.token.as_deref(), Some(token.as_str()));
    } else {
        eprintln!("skipped spoofed-announce part: cannot bind 127.0.0.2");
    }

    if let Some(mut s) = connect_from([127, 0, 0, 2], target) {
        // Right token, wrong IP: closed before the hello is even read.
        let hello = CallbackHello {
            id: "rx".into(),
            token: token.clone(),
            crypto: None,
            links: None,
        };
        let _ = protocol::write_callback_hello(&mut s, &hello);
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
        assert!(
            rest.is_empty(),
            "connection from another IP must be dropped"
        );
    } else {
        eprintln!("skipped wrong-IP connection part: cannot bind 127.0.0.2");
    }

    // Oversized hello frame: closed without waiting for the body.
    let mut s = std::net::TcpStream::connect(target).unwrap();
    s.write_all(b"HOPC\0\0\0\x04\x01").unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let t0 = Instant::now();
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    assert!(
        rest.is_empty() && t0.elapsed() < Duration::from_secs(2),
        "oversized hello"
    );

    // Slow-loris: one byte every 400 ms never finishes a hello; cut off after ~3 s total.
    let mut s = std::net::TcpStream::connect(target).unwrap();
    let t0 = Instant::now();
    let slow = b"HOPC\0\0\0\0\x58{\"id\":\"rx\",\"token\":\"";
    let mut closed_after = None;
    for &b in slow.iter().cycle().take(40) {
        if s.write_all(&[b]).is_err() {
            closed_after = Some(t0.elapsed());
            break;
        }
        thread::sleep(Duration::from_millis(400));
    }
    let closed_after = closed_after.expect("slow hello must be cut off");
    assert!(closed_after < Duration::from_secs(6), "{closed_after:?}");

    let mut s = std::net::TcpStream::connect(target).unwrap();
    let hello = CallbackHello {
        id: "rx".into(),
        token,
        crypto: None,
        links: None,
    };
    protocol::write_callback_hello(&mut s, &hello).unwrap();
    protocol::read_hello(&mut s).unwrap();
    let _: Offer = protocol::read_json(&mut s).unwrap();
    protocol::write_json(&mut s, &Decision::reject("declined")).unwrap();
    let outcome = sender.join().unwrap().unwrap();
    assert_eq!(outcome, SendOutcome::Declined(Some("declined".into())));
}

/// Receiver side: ignores callbacks for other ids, connects back once per token.
#[test]
fn callback_receiver_filters_and_dedupes() {
    let out = tempfile::tempdir().unwrap();
    let rec = Arc::new(Recorder::new(false));
    let r_disc = loopback_discovery(device("rx", "R"), 4242, None);
    let handler: Arc<dyn ReceiveHandler> = rec.clone();
    accept_callbacks(&r_disc, out.path().to_path_buf(), local("rx", "R"), handler);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let r_addr = SocketAddr::from(([127, 0, 0, 1], r_disc.local_port()));
    let s_dev = device("tx", "S");
    let token = protocol::new_token();
    let accept_within = |ms: u64| {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            if let Ok((s, _)) = listener.accept() {
                return Some(s);
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    };

    let other = DiscoveryMessage::callback(&s_dev, port, &token, "not-rx");
    udp.send_to(&other.encode(), r_addr).unwrap();
    assert!(accept_within(500).is_none(), "callback for another id");

    // A connect-back that fails (nothing listens yet) does not burn the token: the
    // sender's next re-send with the same token is answered. Re-send like a real sender
    // until a deadline: on Windows a connect to a closed loopback port is not refused at
    // once but retried for ~2 s (up to CALLBACK_CONNECT_TIMEOUT), and re-sends arriving
    // while that attempt is outstanding are ignored by design.
    let refused = DiscoveryMessage::callback(&s_dev, closed_port(), &token, "rx");
    udp.send_to(&refused.encode(), r_addr).unwrap();
    thread::sleep(Duration::from_millis(200));

    let good = DiscoveryMessage::callback(&s_dev, port, &token, "rx");
    let end = std::time::Instant::now() + Duration::from_secs(15);
    let mut s = loop {
        udp.send_to(&good.encode(), r_addr).unwrap();
        if let Some(s) = accept_within(300) {
            break s;
        }
        assert!(
            std::time::Instant::now() < end,
            "receiver never connected back after the failed attempt"
        );
    };
    s.set_nonblocking(false).unwrap();
    let hello = protocol::read_callback_hello(&mut s).unwrap();
    assert_eq!(
        hello,
        CallbackHello {
            id: "rx".into(),
            token: token.clone(),
            crypto: Some(1),
            links: None,
        }
    );

    // The rest is plain spec §3 (a v0 sender), and the receiver still decides (declines).
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        sender: s_dev.clone(),
        files: vec![FileEntry {
            name: "x.txt".into(),
            size: 1,
        }],
        link: None,
        channel: None,
        message: None,
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("declined"));
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);

    // The token connected back, so a later re-send (e.g. after our next announce) is ignored.
    thread::sleep(Duration::from_millis(300)); // let the receiver release this source IP
    udp.send_to(&good.encode(), r_addr).unwrap();
    assert!(accept_within(1000).is_none(), "duplicate token");
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

// ------------------------------------------------------------------ protocol v1 (spec §7)

fn small_file(name: &str, content: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join(name);
    fs::write(&path, content).unwrap();
    (src, path)
}

/// Sends `path` to `peer` and returns the outcome and the session the sender saw.
fn send_and_watch(
    peer: &Peer,
    me: &Local,
    path: &std::path::Path,
) -> (Result<SendOutcome, Error>, Option<SessionInfo>) {
    let mut session = None;
    let r = send_to_peer(peer, me, None, &[path.to_path_buf()], &mut |p| {
        if let Progress::Session(s) = p {
            session = Some(s);
        }
    });
    (r, session)
}

/// Both ends of an encrypted session see each other's real key and the same SAS; the first
/// accepted transfer pins the keys (New → Known), verifying turns them Verified.
#[test]
fn encrypted_session_same_sas_and_tofu() {
    let (addr, out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"secret stuff");
    let peer = peer_at(&r_local, addr);

    let (outcome, seen_by_sender) = send_and_watch(&peer, &me, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
    let s = seen_by_sender.unwrap();
    let r = rec.sessions.lock().unwrap()[0].clone();
    assert!(s.encrypted && r.encrypted);
    assert_eq!(
        (s.trust, r.trust),
        (Some(TrustState::New), Some(TrustState::New))
    );
    assert_eq!(s.peer.as_ref().unwrap().fingerprint, r_local.fingerprint());
    assert_eq!(r.peer.as_ref().unwrap().fingerprint, me.fingerprint());
    assert_eq!(r.peer.as_ref().unwrap().id, "tx");
    let (ss, rs) = (s.sas.clone().unwrap(), r.sas.clone().unwrap());
    assert_eq!(ss, rs, "same code on both screens");
    assert_eq!(
        ss.text.chars().count(),
        4,
        "4 emoji, the only form of the code"
    );
    assert_eq!(fs::read(out.path().join("a.txt")).unwrap(), b"secret stuff");

    // TOFU on both sides after the accepted transfer.
    assert_eq!(
        me.trust.state("rx", &r_local.fingerprint()),
        TrustState::Known
    );
    assert_eq!(
        r_local.trust.state("tx", &me.fingerprint()),
        TrustState::Known
    );
    // The users compared the code and pressed "They match".
    me.trust.mark_verified(s.peer.as_ref().unwrap()).unwrap();
    r_local
        .trust
        .mark_verified(r.peer.as_ref().unwrap())
        .unwrap();
    let (outcome, s2) = send_and_watch(&peer, &me, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
    assert_eq!(s2.unwrap().trust, Some(TrustState::Verified));
    assert_eq!(
        rec.sessions.lock().unwrap()[1].trust,
        Some(TrustState::Verified)
    );
    assert_ne!(
        rec.sessions.lock().unwrap()[1].sas,
        Some(rs),
        "fresh SAS per session"
    );
}

/// A declined first contact is not remembered (TOFU pins only accepted transfers).
#[test]
fn declined_first_contact_is_not_pinned() {
    let (addr, _out, _rec, r_local) = start_receiver_as(false, local("rx", "Receiver"));
    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"x");
    let (outcome, _) = send_and_watch(&peer_at(&r_local, addr), &me, &path);
    assert_eq!(
        outcome.unwrap(),
        SendOutcome::Declined(Some("declined".into()))
    );
    assert_eq!(me.trust.get("rx"), None);
    assert_eq!(r_local.trust.get("tx"), None);
}

/// Man in the middle: terminates the sender's handshake with its own key (claiming to be
/// the receiver) and opens its own session to the real receiver (claiming to be the
/// sender), relaying the decrypted stream. Everything "works", but the two screens show
/// different codes.
fn start_mitm(target: SocketAddr, impersonate: DeviceInfo) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { return };
            let impersonate = impersonate.clone();
            thread::spawn(move || {
                let _ = mitm_one(client, target, &impersonate);
            });
        }
    });
    addr
}

fn mitm_one(client: TcpStream, target: SocketAddr, as_receiver: &DeviceInfo) -> Result<(), Error> {
    let key = DeviceKey::generate();
    let mut c = &client;
    let mut hello = [0u8; 5];
    c.read_exact(&mut hello)?;
    let mut resp = Responder::new(&key)?;
    resp.read_msg1(&read_frame(&mut c, MAX_HANDSHAKE_MESSAGE)?.unwrap())?;
    write_frame(&mut c, &resp.write_msg2(as_receiver)?)?;
    let sender = resp.read_msg3(&read_frame(&mut c, MAX_HANDSHAKE_MESSAGE)?.unwrap())?;
    let to_client = resp.finish()?;

    let server = TcpStream::connect(target)?;
    let mut sv = &server;
    let mut init = Initiator::new(&key)?;
    protocol::write_hello_v1(&mut sv)?;
    write_frame(&mut sv, &init.write_msg1()?)?;
    init.read_msg2(&read_frame(&mut sv, MAX_HANDSHAKE_MESSAGE)?.unwrap())?;
    write_frame(&mut sv, &init.write_msg3(&sender.device)?)?;
    let to_server = init.finish()?;

    let relay = |from: TcpStream, from_c, to: TcpStream, to_c| {
        thread::spawn(move || {
            let mut r = NoiseReader::new(from.try_clone().unwrap(), from_c);
            let mut w = NoiseWriter::new(to.try_clone().unwrap(), to_c);
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 || w.write_all(&buf[..n]).and_then(|()| w.flush()).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Write);
        })
    };
    let a = relay(
        client.try_clone()?,
        to_client.clone(),
        server.try_clone()?,
        to_server.clone(),
    );
    let b = relay(server, to_server, client, to_client);
    let _ = (a.join(), b.join());
    Ok(())
}

#[test]
fn man_in_the_middle_shows_different_codes() {
    let (addr, out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    let mitm = start_mitm(addr, r_local.device.clone());
    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"intercepted");
    let (outcome, s) = send_and_watch(&peer_at(&r_local, mitm), &me, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered, "relayed");
    wait_finished(&rec).unwrap();
    assert_eq!(fs::read(out.path().join("a.txt")).unwrap(), b"intercepted");
    let s = s.unwrap();
    let r = rec.sessions.lock().unwrap()[0].clone();
    assert_ne!(s.sas, r.sas, "the users would see different codes");
    assert_ne!(s.peer.unwrap().fingerprint, r_local.fingerprint());
    assert_ne!(r.peer.unwrap().fingerprint, me.fingerprint());
}

/// After a verified (or just remembered) contact, a different key for the same id blocks
/// the send before the offer goes out.
#[test]
fn key_changed_blocks_the_sender() {
    let (addr, _out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"x");
    // We remember another key for "rx" (e.g. the real device; now an impostor answers).
    me.trust
        .pin(&PeerKey::new(
            &r_local.device,
            DeviceKey::generate().fingerprint(),
        ))
        .unwrap();
    let (outcome, session) = send_and_watch(&peer_at(&r_local, addr), &me, &path);
    assert!(matches!(outcome, Err(Error::KeyChanged(_))), "{outcome:?}");
    assert!(session.is_none(), "nothing shown as a session");
    thread::sleep(Duration::from_millis(200));
    assert!(
        rec.sessions.lock().unwrap().is_empty(),
        "no offer reached the receiver"
    );

    // Through a man in the middle too, once the real receiver is remembered.
    let me = local("tx2", "Sender 2");
    me.trust
        .pin(&PeerKey::new(&r_local.device, r_local.fingerprint()))
        .unwrap();
    let mitm = start_mitm(addr, r_local.device.clone());
    let (outcome, _) = send_and_watch(&peer_at(&r_local, mitm), &me, &path);
    assert!(matches!(outcome, Err(Error::KeyChanged(_))), "{outcome:?}");

    // "Forget this device": the next contact is New again and goes through.
    assert!(me.trust.forget("rx").unwrap());
    let (outcome, s) = send_and_watch(&peer_at(&r_local, addr), &me, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered);
    assert_eq!(s.unwrap().trust, Some(TrustState::New));
}

#[test]
fn key_changed_is_declined_by_the_receiver_with_a_warning() {
    let (addr, out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    r_local
        .trust
        .pin(&PeerKey::new(
            &device("tx", "Sender"),
            DeviceKey::generate().fingerprint(),
        ))
        .unwrap();
    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"x");
    let (outcome, _) = send_and_watch(&peer_at(&r_local, addr), &me, &path);
    // The sender only hears "declined"; the receiver's user gets the specific warning.
    assert_eq!(
        outcome.unwrap(),
        SendOutcome::Declined(Some("declined".into()))
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(*rec.blocked.lock().unwrap(), ["key_changed"]);
    assert!(rec.sessions.lock().unwrap().is_empty(), "never asked");
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
}

/// A v0 receiver (old app) closes the connection on `HOPY 0x01`; a sender that does not know
/// the peer (typed address) reconnects in plaintext and says so.
#[test]
fn v0_receiver_gets_plaintext_flagged() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut versions = Vec::new();
        for _ in 0..2 {
            let (mut s, _) = listener.accept().unwrap();
            let mut hello = [0u8; 5];
            s.read_exact(&mut hello).unwrap();
            versions.push(hello[4]);
            if hello[4] != 0 {
                continue; // v0 implementations reject other versions by closing
            }
            let offer: Offer = protocol::read_json(&mut s).unwrap();
            assert_eq!(offer.files[0].name, "old.txt");
            protocol::write_json(&mut s, &Decision::reject("declined")).unwrap();
        }
        versions
    });
    let (_src, path) = small_file("old.txt", b"x");
    let mut sessions = Vec::new();
    let me = local("tx", "S");
    let outcome = send_files(addr, &me, std::slice::from_ref(&path), &mut |p| {
        if let Progress::Session(s) = p {
            sessions.push(s);
        }
    })
    .unwrap();
    assert_eq!(outcome, SendOutcome::Declined(Some("declined".into())));
    assert_eq!(server.join().unwrap(), [1, 0], "tried v1 first, then v0");
    assert_eq!(sessions, [SessionInfo::plaintext()]);

    // A discovered v0 peer (no `crypto` in its announce) gets plaintext right away, but a
    // device whose key we hold never does (downgrade): the send fails instead.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            let mut hello = [0u8; 5];
            let _ = s.read_exact(&mut hello); // closes: pretends to be v0
        }
    });
    let pinned = Peer {
        device: device("rx", "R"),
        addr,
        crypto: Some(0),
        links: None,
    };
    me.trust
        .pin(&PeerKey::new(
            &pinned.device,
            DeviceKey::generate().fingerprint(),
        ))
        .unwrap();
    let (outcome, _) = send_and_watch(&pinned, &me, &path);
    assert!(matches!(outcome, Err(Error::Unencrypted(_))), "{outcome:?}");
}

/// Plaintext offers claiming the id of a device we hold a key for are refused.
#[test]
fn plaintext_from_a_known_device_is_refused() {
    let (addr, _out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    r_local
        .trust
        .pin(&PeerKey::new(&device("tx", "S"), "SOMEKEY".into()))
        .unwrap();
    let mut s = TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        sender: device("tx", "S"),
        files: vec![FileEntry {
            name: "x.txt".into(),
            size: 1,
        }],
        link: None,
        channel: None,
        message: None,
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(
        d,
        Decision::reject("declined"),
        "the specific reason stays local"
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(*rec.blocked.lock().unwrap(), ["encryption_required"]);
}

/// A byte flipped on the wire after the handshake: the receiver stops at the next message,
/// keeps nothing, and the sender gets an error.
#[test]
fn tampered_ciphertext_is_rejected() {
    let (addr, out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let paddr = proxy.local_addr().unwrap();
    thread::spawn(move || {
        let (client, _) = proxy.accept().unwrap();
        let server = TcpStream::connect(addr).unwrap();
        let (c2, s2) = (client.try_clone().unwrap(), server.try_clone().unwrap());
        thread::spawn(move || {
            let (mut from, mut to) = (s2, c2);
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Write);
        });
        let (mut from, mut to) = (client, server);
        let mut buf = [0u8; 8192];
        let mut seen = 0usize;
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 {
                break;
            }
            const FLIP_AT: usize = 150_000; // inside the file data
            if seen <= FLIP_AT && FLIP_AT < seen + n {
                buf[FLIP_AT - seen] ^= 0x40;
            }
            seen += n;
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    });
    let data: Vec<u8> = (0..400_000u32).map(|i| (i % 249) as u8).collect();
    let (_src, path) = small_file("big.bin", &data);
    let (outcome, _) = send_and_watch(&peer_at(&r_local, paddr), &local("tx", "S"), &path);
    assert!(outcome.is_err(), "{outcome:?}");
    let err = wait_finished(&rec).unwrap_err();
    assert!(err.contains("authentication"), "{err}");
    assert_eq!(
        fs::read_dir(out.path()).unwrap().count(),
        0,
        "nothing published, partial file deleted"
    );
}

/// Verification is local only (spec §7.6): "Coincide" marks the other device verified on
/// this device and sends nothing. A first encrypted frame that is not an Offer (e.g. the
/// `{"verify":…}` request of earlier builds) is an invalid offer (spec §7.4): it is
/// refused, the user is not asked and nothing is marked verified.
#[test]
fn verification_is_local_and_non_offer_first_frame_is_invalid() {
    let (addr, _out, rec, desktop) = start_receiver_as(true, local("pc", "Desktop"));
    let phone = local("phone", "Phone");
    let peer = peer_at(&desktop, addr);
    let (_src, path) = small_file("a.txt", b"x");
    let (outcome, s) = send_and_watch(&peer, &phone, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
    // "Coincide" on the phone: verified there, nothing changes on the desktop.
    phone
        .trust
        .mark_verified(s.unwrap().peer.as_ref().unwrap())
        .unwrap();
    assert_eq!(
        phone.trust.state("pc", &desktop.fingerprint()),
        TrustState::Verified
    );
    assert_eq!(
        desktop.trust.state("phone", &phone.fingerprint()),
        TrustState::Known
    );

    // A raw v1 session whose first frame is the old verification request.
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut s = &stream;
    let mut init = Initiator::new(&phone.key).unwrap();
    protocol::write_hello_v1(&mut s).unwrap();
    write_frame(&mut s, &init.write_msg1().unwrap()).unwrap();
    init.read_msg2(&read_frame(&mut s, MAX_HANDSHAKE_MESSAGE).unwrap().unwrap())
        .unwrap();
    write_frame(&mut s, &init.write_msg3(&phone.device).unwrap()).unwrap();
    let cipher = init.finish().unwrap();
    let mut w = NoiseWriter::new(stream.try_clone().unwrap(), cipher.clone());
    protocol::write_json(&mut w, &serde_json::json!({"verify": "0".repeat(32)})).unwrap();
    w.flush().unwrap();
    let mut r = NoiseReader::new(stream.try_clone().unwrap(), cipher);
    let d: Decision = protocol::read_json(&mut r).unwrap();
    assert_eq!(d, Decision::reject("invalid_offer"));
    assert_eq!(
        rec.sessions.lock().unwrap().len(),
        1,
        "the user was not asked"
    );
    assert_eq!(
        desktop.trust.state("phone", &phone.fingerprint()),
        TrustState::Known
    );
}

// ------------------------------------------------------------------ v1 hardening

/// Plays a man in the middle that grinds codes: completes handshake message 2 with the
/// receiver and walks away. Returns `Some(msg2)` or `None` if refused ("busy" frame).
fn abort_after_msg2(addr: SocketAddr) -> Option<Vec<u8>> {
    let key = DeviceKey::generate();
    let mut s = TcpStream::connect(addr).unwrap();
    let mut init = Initiator::new(&key).unwrap();
    protocol::write_hello_v1(&mut s).unwrap();
    write_frame(&mut s, &init.write_msg1().unwrap()).unwrap();
    let msg2 = read_frame(&mut s, MAX_HANDSHAKE_MESSAGE).unwrap().unwrap();
    (!msg2.is_empty()).then_some(msg2) // and close without message 3
}

/// Spec §7.3: handshakes abandoned after message 2 are capped per source IP; the receiver
/// warns its user and answers "busy" (never something a sender could take for a v0 node).
#[test]
fn aborted_handshakes_are_limited_and_reported() {
    let (addr, _out, rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    for i in 0..hoppy_core::guard::MAX_ABORTS_PER_IP {
        assert!(abort_after_msg2(addr).is_some(), "attempt {i} served");
        thread::sleep(Duration::from_millis(30)); // let the receiver record the abort
    }
    thread::sleep(Duration::from_millis(100));
    assert!(
        abort_after_msg2(addr).is_none(),
        "refused with a busy frame"
    );
    let warned = rec.warnings.lock().unwrap().clone();
    assert!(
        matches!(warned.first(), Some(Warning::HandshakeAborts { recent }) if *recent >= 5),
        "{warned:?}"
    );
    assert_eq!(warned.len(), 1, "warnings are rate-limited");
    // A real sender from the same address now gets a clear "busy", not a plaintext fallback.
    let (_src, path) = small_file("a.txt", b"x");
    let err = send_files(
        addr,
        &local("tx", "S"),
        std::slice::from_ref(&path),
        &mut |_| {},
    );
    assert!(
        matches!(&err, Err(Error::Remote(m)) if m.starts_with("busy")),
        "{err:?}"
    );
    let err = send_and_watch(&peer_at(&r_local, addr), &local("tx", "S"), &path).0;
    assert!(
        matches!(&err, Err(Error::Remote(m)) if m.starts_with("busy")),
        "{err:?}"
    );
}

/// A fake receiver that completes the handshake, then misbehaves while the sender waits for
/// the Decision: `trickle` = one valid byte at a time (each would reset a per-read timeout),
/// else an empty transport message.
fn stalling_receiver(trickle: bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        let key = DeviceKey::generate();
        let mut r = &s;
        let mut hello = [0u8; 5];
        r.read_exact(&mut hello).unwrap();
        let mut resp = Responder::new(&key).unwrap();
        resp.read_msg1(&read_frame(&mut r, MAX_HANDSHAKE_MESSAGE).unwrap().unwrap())
            .unwrap();
        write_frame(&mut r, &resp.write_msg2(&device("rx", "R")).unwrap()).unwrap();
        resp.read_msg3(&read_frame(&mut r, MAX_HANDSHAKE_MESSAGE).unwrap().unwrap())
            .unwrap();
        let cipher = resp.finish().unwrap();
        if trickle {
            let mut w = NoiseWriter::new(s.try_clone().unwrap(), cipher);
            for b in b"\0\0\0\x0f{\"accept\":true}".iter().cycle() {
                if w.write_all(&[*b]).and_then(|()| w.flush()).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(150));
            }
        } else {
            let empty = cipher.seal(0, b"").unwrap();
            let _ = write_frame(&mut r, &empty);
            thread::sleep(Duration::from_secs(5));
        }
    });
    addr
}

#[test]
fn sender_deadline_and_empty_messages() {
    let (_src, path) = small_file("a.txt", b"x");
    let me = local("tx", "S").with_session_deadline(Duration::from_secs(1));
    let t0 = std::time::Instant::now();
    let err = send_files(
        stalling_receiver(true),
        &me,
        std::slice::from_ref(&path),
        &mut |_| {},
    );
    assert!(err.is_err(), "{err:?}");
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "trickled bytes cannot extend the deadline: {:?}",
        t0.elapsed()
    );
    let t0 = std::time::Instant::now();
    let err = send_files(
        stalling_receiver(false),
        &local("tx", "S"),
        &[path],
        &mut |_| {},
    );
    assert!(
        matches!(&err, Err(Error::Io(e)) if e.to_string().contains("empty")),
        "{err:?}"
    );
    assert!(t0.elapsed() < Duration::from_secs(3), "rejected at once");
}

/// A new id using the name of a remembered device is flagged; an automatic accept
/// (`--yes`) does not remember the key; a typed address where a device encrypted before
/// never falls back to plaintext.
#[test]
fn name_collision_auto_accept_and_address_memory() {
    let r_local = local("rx", "Receiver");
    r_local
        .trust
        .pin(&PeerKey::new(&device("old-id", "Sender"), "OLDKEY".into()))
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let out = tempfile::tempdir().unwrap();
    let rec = Arc::new(Recorder {
        auto: true,
        ..Recorder::new(true)
    });
    let handler: Arc<dyn ReceiveHandler> = rec.clone();
    let (dir, r2) = (out.path().to_path_buf(), r_local.clone());
    thread::spawn(move || serve(listener, dir, r2, handler));

    let me = local("tx", "Sender");
    let (_src, path) = small_file("a.txt", b"x");
    let (outcome, _) = send_and_watch(&Peer::at(addr), &me, &path);
    assert_eq!(outcome.unwrap(), SendOutcome::Delivered);
    wait_finished(&rec).unwrap();
    assert!(rec.sessions.lock().unwrap()[0].name_matches_known);
    assert_eq!(r_local.trust.get("tx"), None, "auto-accept never pins");
    // The sender pinned the receiver together with the address it typed.
    let entry = me.trust.get("rx").unwrap();
    assert_eq!(entry.addr.as_deref(), Some(addr.to_string().as_str()));

    // Later an "old app" answers at that same address: refused instead of plaintext.
    let v0 = TcpListener::bind("127.0.0.1:0").unwrap();
    let v0_addr = v0.local_addr().unwrap();
    thread::spawn(move || {
        for s in v0.incoming() {
            let mut hello = [0u8; 5];
            let _ = s.unwrap().read_exact(&mut hello); // and close, like a v0 node
        }
    });
    me.trust
        .pin_at(
            &PeerKey::new(&device("rx", "R"), entry.fingerprint.clone()),
            Some(v0_addr),
        )
        .unwrap();
    let err = send_files(v0_addr, &me, &[path], &mut |_| {});
    assert!(matches!(err, Err(Error::Unencrypted(_))), "{err:?}");
}

// ------------------------------------------------------------------ links and messages (spec §8)

/// A receiver that answers link and message questions with fixed answers and never accepts
/// a normal file offer (so a file that arrives came through a link).
struct LinkRx {
    accept_link: bool,
    accept_message: bool,
    /// Accepted messages also tick "don't ask again until Hoppy closes".
    until_exit: bool,
    decide_calls: Mutex<usize>,
    /// (files, messages, ai) from the receiver's view.
    link_requests: Mutex<Vec<(LinkDir, LinkDir, LinkAi)>>,
    message_requests: Mutex<Vec<String>>,
    received: Mutex<Vec<InboxEntry>>,
    finished: Mutex<Vec<Result<Vec<PathBuf>, String>>>,
}

impl LinkRx {
    fn new(accept_link: bool, accept_message: bool) -> Self {
        Self {
            accept_link,
            accept_message,
            until_exit: false,
            decide_calls: Mutex::new(0),
            link_requests: Mutex::new(Vec::new()),
            message_requests: Mutex::new(Vec::new()),
            received: Mutex::new(Vec::new()),
            finished: Mutex::new(Vec::new()),
        }
    }
}

impl ReceiveHandler for LinkRx {
    fn decide(&self, _offer: &Offer, _from: SocketAddr, _session: &SessionInfo) -> bool {
        *self.decide_calls.lock().unwrap() += 1;
        false
    }
    fn finished(&self, _from: SocketAddr, result: &Result<Vec<PathBuf>, Error>) {
        let r = result.as_ref().cloned().map_err(ToString::to_string);
        self.finished.lock().unwrap().push(r);
    }
    fn link_request(
        &self,
        _from: SocketAddr,
        offer: &Offer,
        session: &SessionInfo,
        dir: LinkDir,
        msg: LinkDir,
        ai: LinkAi,
    ) -> bool {
        assert!(session.encrypted && offer.files.is_empty());
        self.link_requests.lock().unwrap().push((dir, msg, ai));
        self.accept_link
    }
    fn message_request(
        &self,
        _from: SocketAddr,
        _offer: &Offer,
        _session: &SessionInfo,
        _link: Option<&Link>,
        message: &Message,
    ) -> MessageAnswer {
        self.message_requests
            .lock()
            .unwrap()
            .push(message.text.clone());
        match (self.accept_message, self.until_exit) {
            (false, _) => MessageAnswer::Decline,
            (true, false) => MessageAnswer::Accept,
            (true, true) => MessageAnswer::AcceptUntilExit,
        }
    }
    fn message_received(&self, _from: SocketAddr, entry: &InboxEntry) {
        self.received.lock().unwrap().push(entry.clone());
    }
}

/// A receiver with links enabled ("rx").
fn start_link_receiver(rx: LinkRx) -> (SocketAddr, tempfile::TempDir, Arc<LinkRx>, Local) {
    start_link_receiver_as(rx, local("rx", "Receiver").with_links(Links::new()))
}

fn start_link_receiver_as(
    rx: LinkRx,
    me: Local,
) -> (SocketAddr, tempfile::TempDir, Arc<LinkRx>, Local) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rx = Arc::new(rx);
    let handler: Arc<dyn ReceiveHandler> = rx.clone();
    let (out, me2) = (dir.path().to_path_buf(), me.clone());
    thread::spawn(move || serve(listener, out, me2, handler));
    (addr, dir, rx, me)
}

/// The peer as discovery lists a node with links (spec §8.1).
fn link_peer(me: &Local, addr: SocketAddr) -> Peer {
    Peer {
        links: Some(1),
        ..peer_at(me, addr)
    }
}

fn links_of(l: &Local) -> &Links {
    l.links().expect("links enabled")
}

fn open(peer: &Peer, me: &Local, dir: LinkDir, ai: LinkAi) -> Link {
    match open_link(peer, me, None, dir, ai, &mut |_| {}).unwrap() {
        LinkOpenOutcome::Opened(link) => link,
        other => panic!("not opened: {other:?}"),
    }
}

/// The peer as discovery lists a node with separate link directions (spec §8.6: `links ≥ 2`).
fn link_peer2(me: &Local, addr: SocketAddr) -> Peer {
    Peer {
        links: Some(2),
        ..peer_at(me, addr)
    }
}

fn open_split(peer: &Peer, me: &Local, files: LinkDir, msg: LinkDir, ai: LinkAi) -> Link {
    match open_link_split(peer, me, None, files, msg, ai, &mut |_| {}).unwrap() {
        LinkOpenOutcome::Opened(link) => link,
        other => panic!("not opened: {other:?}"),
    }
}

/// Spec §8.6: a messages-only link (files `none`): messages delivered, files refused (locally
/// first; the receiver answers `link_direction` when the sender's copy is wrong).
#[test]
fn messages_only_link() {
    let (addr, out, rx, r_local) = start_link_receiver(LinkRx::new(true, false));
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer2(&r_local, addr);
    let link = open_split(&peer, &me, LinkDir::None, LinkDir::Both, LinkAi::Auto);
    assert_eq!(
        (link.dir, link.msg, link.ai),
        (LinkDir::None, LinkDir::Both, LinkAi::Auto)
    );
    assert_eq!(
        rx.link_requests.lock().unwrap().as_slice(),
        &[(LinkDir::None, LinkDir::Both, LinkAi::Auto)]
    );
    let theirs = links_of(&r_local).table.get(&link.id).unwrap();
    assert_eq!((theirs.dir, theirs.msg), (LinkDir::None, LinkDir::Both));

    let sent = send_message(
        &peer,
        &me,
        None,
        Some(&link.id),
        None,
        TextKind::Prompt,
        "only words",
        &mut |_| {},
    );
    assert_eq!(sent.unwrap(), LinkSendOutcome::Delivered);
    assert!(rx.message_requests.lock().unwrap().is_empty(), "ai auto");

    let (_src, file) = small_file("no.txt", b"x");
    let files = std::slice::from_ref(&file);
    let err = send_files_on_link(&link.id, &peer, &me, None, None, files, &mut |_| {});
    assert!(
        matches!(err, Err(Error::Input(_))),
        "checked locally: {err:?}"
    );
    // A sender whose copy of the link says otherwise: the receiver refuses.
    links_of(&me)
        .table
        .insert(Link {
            dir: LinkDir::Both,
            ..link.clone()
        })
        .unwrap();
    let refused = send_files_on_link(&link.id, &peer, &me, None, None, files, &mut |_| {});
    assert_eq!(
        refused.unwrap(),
        LinkSendOutcome::Declined(Some("link_direction".into()))
    );
    assert_eq!(*rx.decide_calls.lock().unwrap(), 0);
    assert!(!out.path().join("no.txt").exists());
    assert!(
        links_of(&r_local).table.get(&link.id).is_some(),
        "link stays"
    );
}

/// Spec §8.6: files only opener → peer, messages both ways: the peer answers with messages
/// on the link but cannot send files back.
#[test]
fn files_one_way_messages_both() {
    let (rx_addr, rx_out, _rx, r_local) = start_link_receiver(LinkRx::new(true, false));
    let tx_me = local("tx", "Sender").with_links(Links::new());
    let (tx_addr, _tx_out, tx_rx, t_local) =
        start_link_receiver_as(LinkRx::new(true, false), tx_me);
    let to_rx = link_peer2(&r_local, rx_addr);
    let to_tx = link_peer2(&t_local, tx_addr);
    let link = open_split(
        &to_rx,
        &t_local,
        LinkDir::SendOnly,
        LinkDir::Both,
        LinkAi::Auto,
    );
    let theirs = links_of(&r_local).table.get(&link.id).unwrap();
    assert_eq!((theirs.dir, theirs.msg), (LinkDir::RecvOnly, LinkDir::Both));

    // The peer answers on the link: delivered to the opener without a question.
    let reply = send_message(
        &to_tx,
        &r_local,
        None,
        Some(&link.id),
        Some("work"),
        TextKind::Prompt,
        "done",
        &mut |_| {},
    );
    assert_eq!(reply.unwrap(), LinkSendOutcome::Delivered);
    let got = tx_rx.received.lock().unwrap().clone();
    assert_eq!(
        (got.len(), got[0].text.as_str(), got[0].channel.as_str()),
        (1, "done", "work")
    );
    // Files only opener → peer.
    let (_src, file) = small_file("one way.txt", b"files");
    let files = std::slice::from_ref(&file);
    let back = send_files_on_link(&link.id, &to_tx, &r_local, None, None, files, &mut |_| {});
    assert!(matches!(back, Err(Error::Input(_))), "{back:?}");
    let sent = send_files_on_link(&link.id, &to_rx, &t_local, None, None, files, &mut |_| {});
    assert_eq!(sent.unwrap(), LinkSendOutcome::Delivered);
    assert_eq!(
        fs::read(rx_out.path().join("one way.txt")).unwrap(),
        b"files"
    );
}

/// Spec §8.6: `msg` only toward `links ≥ 2`; a `links:1` peer gets a single `dir` (messages
/// off become `ai` `off`), and combinations it cannot express are refused before connecting.
#[test]
fn split_directions_toward_older_peers() {
    use LinkDir::{Both, None as NoDir, RecvOnly, SendOnly};
    let id = "0".repeat(32);
    let field = |links, f, m, ai| link_open_field(&id, "Old", links, f, m, ai);
    // links ≥ 2: `msg` only when it differs from `dir`.
    let (f, terms) = field(Some(2), SendOnly, Both, LinkAi::Auto).unwrap();
    assert_eq!(
        (f.dir, f.msg, terms),
        (Some(SendOnly), Some(Both), (SendOnly, Both, LinkAi::Auto))
    );
    let (f, _) = field(Some(2), Both, Both, LinkAi::Ask).unwrap();
    assert_eq!(
        serde_json::to_string(&f).unwrap(),
        format!(r#"{{"op":"open","id":"{id}","dir":"both","ai":"ask"}}"#)
    );
    let (f, _) = field(Some(2), NoDir, RecvOnly, LinkAi::Ask).unwrap();
    assert_eq!(
        serde_json::to_string(&f).unwrap(),
        format!(r#"{{"op":"open","id":"{id}","dir":"none","ai":"ask","msg":"recv"}}"#)
    );
    // links:1.
    let (f, terms) = field(Some(1), Both, Both, LinkAi::Ask).unwrap();
    assert_eq!((f.dir, f.msg, f.ai), (Some(Both), None, Some(LinkAi::Ask)));
    assert_eq!(terms, (Both, Both, LinkAi::Ask));
    let (f, terms) = field(Some(1), SendOnly, NoDir, LinkAi::Ask).unwrap();
    assert_eq!(
        (f.dir, f.msg, f.ai),
        (Some(SendOnly), None, Some(LinkAi::Off))
    );
    assert_eq!(terms, (SendOnly, NoDir, LinkAi::Off));
    for (f, m, ai) in [(NoDir, Both, LinkAi::Ask), (SendOnly, Both, LinkAi::Auto)] {
        match field(Some(1), f, m, ai) {
            Err(Error::Input(e)) => assert!(e.contains("older Hoppy"), "{e}"),
            other => panic!("{other:?}"),
        }
    }
    // Nothing allowed: refused for every peer.
    for links in [Some(1), Some(2)] {
        assert!(field(links, NoDir, NoDir, LinkAi::Ask).is_err());
        assert!(field(links, NoDir, Both, LinkAi::Off).is_err());
    }

    // On the wire to a links:1 peer: files-only becomes ai off; messages-only never leaves.
    let (addr, _out, rx, r_local) = start_link_receiver(LinkRx::new(true, false));
    let me = local("tx", "Sender").with_links(Links::new());
    let old = link_peer(&r_local, addr);
    let link = open_split(&old, &me, SendOnly, NoDir, LinkAi::Ask);
    assert_eq!(
        (link.dir, link.msg, link.ai),
        (SendOnly, NoDir, LinkAi::Off)
    );
    assert_eq!(
        rx.link_requests.lock().unwrap().as_slice(),
        &[(RecvOnly, RecvOnly, LinkAi::Off)]
    );
    let r = open_link_split(&old, &me, None, NoDir, Both, LinkAi::Auto, &mut |_| {});
    assert!(matches!(r, Err(Error::Input(_))), "{r:?}");
    assert_eq!(rx.link_requests.lock().unwrap().len(), 1, "nothing sent");
}

/// Spec §8.3–8.4: open (asked once, directions flipped for the receiver), files on the
/// link without a question, a message per `ai`, close on both sides, then `link_unknown`.
#[test]
fn link_open_use_message_close() {
    let (addr, out, rx, r_local) = start_link_receiver(LinkRx::new(true, true));
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer(&r_local, addr);
    let (_src, file) = small_file("on link.txt", b"hello link");

    // No link yet: refused locally, nothing on the wire.
    let err = send_files_on_link(
        &"0".repeat(32),
        &peer,
        &me,
        None,
        None,
        std::slice::from_ref(&file),
        &mut |_| {},
    );
    assert!(matches!(err, Err(Error::Input(_))), "{err:?}");

    let link = open(&peer, &me, LinkDir::SendOnly, LinkAi::Ask);
    assert!(link.opened_by_me);
    assert_eq!((link.peer_id.as_str(), link.dir), ("rx", LinkDir::SendOnly));
    assert_eq!(link.peer_key, r_local.key.public());
    assert_eq!(
        rx.link_requests.lock().unwrap().as_slice(),
        &[(LinkDir::RecvOnly, LinkDir::RecvOnly, LinkAi::Ask)],
        "the receiver sees the directions from its side"
    );
    let theirs = links_of(&r_local).table.get(&link.id).unwrap();
    assert_eq!(
        (theirs.peer_id.as_str(), theirs.dir, theirs.opened_by_me),
        ("tx", LinkDir::RecvOnly, false)
    );
    assert_eq!(theirs.peer_key, me.key.public());
    assert!(rx.finished.lock().unwrap().is_empty(), "no file loop");
    // A person accepted the link: the key is remembered (TOFU).
    assert_eq!(
        r_local.trust.state("tx", &me.fingerprint()),
        TrustState::Known
    );

    // Files: no question (decide would decline).
    let outcome = send_files_on_link(
        &link.id,
        &peer,
        &me,
        None,
        None,
        std::slice::from_ref(&file),
        &mut |_| {},
    );
    assert_eq!(outcome.unwrap(), LinkSendOutcome::Delivered);
    assert_eq!(*rx.decide_calls.lock().unwrap(), 0);
    assert_eq!(
        fs::read(out.path().join("on link.txt")).unwrap(),
        b"hello link"
    );
    for _ in 0..100 {
        if !rx.finished.lock().unwrap().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(rx.finished.lock().unwrap().len(), 1);

    // A message with ai=ask: asked, then delivered to the inbox.
    let inbox = links_of(&r_local).inbox.clone();
    let waiter = thread::spawn(move || inbox.wait_since(0, Duration::from_secs(10)));
    let outcome = send_message(
        &peer,
        &me,
        None,
        Some(&link.id),
        None,
        TextKind::Prompt,
        "run the tests",
        &mut |_| {},
    );
    assert_eq!(outcome.unwrap(), LinkSendOutcome::Delivered);
    let got = waiter.join().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(
        (
            got[0].seq,
            got[0].from_id.as_str(),
            got[0].link_id.as_deref(),
            got[0].kind.clone(),
            got[0].text.as_str()
        ),
        (
            1,
            "tx",
            Some(link.id.as_str()),
            InboxKind::Message(TextKind::Prompt),
            "run the tests"
        )
    );
    assert_eq!(rx.message_requests.lock().unwrap().len(), 1);
    assert_eq!(rx.received.lock().unwrap().len(), 1);

    // The receiver's side only receives: it cannot send on this link.
    let me_as_peer = link_peer(&me, closed_addr());
    let err = send_message(
        &me_as_peer,
        &r_local,
        None,
        Some(&link.id),
        None,
        TextKind::Text,
        "x",
        &mut |_| {},
    );
    assert!(matches!(err, Err(Error::Input(_))), "{err:?}");

    // Close: gone on both sides; closing again is still accepted (idempotent).
    let outcome = close_link(&link.id, &peer, &me, None, &mut |_| {}).unwrap();
    assert_eq!(outcome, LinkSendOutcome::Delivered);
    assert!(links_of(&me).table.list().is_empty());
    assert!(links_of(&r_local).table.list().is_empty());
    let again = close_link(&link.id, &peer, &me, None, &mut |_| {}).unwrap();
    assert_eq!(again, LinkSendOutcome::Delivered);

    // A stale copy (e.g. the receiver restarted): link_unknown, and our copy goes too.
    links_of(&me).table.insert(link.clone()).unwrap();
    let outcome = send_files_on_link(&link.id, &peer, &me, None, None, &[file], &mut |_| {});
    assert_eq!(outcome.unwrap(), LinkSendOutcome::LinkUnknown);
    assert!(links_of(&me).table.get(&link.id).is_none());
    assert_eq!(*rx.decide_calls.lock().unwrap(), 0, "never asked");
}

/// Spec §8.5: messages and files on two channels land in their own channel of the
/// receiver's inbox; each reader takes only its channel, once; invalid labels never leave.
#[test]
fn channels_keep_sessions_apart() {
    let (addr, out, rx, r_local) = start_link_receiver(LinkRx::new(true, true));
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer(&r_local, addr);
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Auto);
    let send = |channel: Option<&str>, text: &str| {
        send_message(
            &peer,
            &me,
            None,
            Some(&link.id),
            channel,
            TextKind::Prompt,
            text,
            &mut |_| {},
        )
        .unwrap()
    };
    assert_eq!(send(Some("site"), "for site"), LinkSendOutcome::Delivered);
    assert_eq!(send(Some("app"), "for app"), LinkSendOutcome::Delivered);
    assert_eq!(send(None, "default"), LinkSendOutcome::Delivered);
    assert_eq!(send(Some(""), "default too"), LinkSendOutcome::Delivered);
    // Without a link (the receiver's user is asked; this one accepts).
    let out_msg = send_message(
        &peer,
        &me,
        None,
        None,
        Some("app"),
        TextKind::Text,
        "app, no link",
        &mut |_| {},
    );
    assert_eq!(out_msg.unwrap(), LinkSendOutcome::Delivered);

    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("report.txt");
    fs::write(&file, b"data").unwrap();
    let r = send_files_on_link(
        &link.id,
        &peer,
        &me,
        None,
        Some("site"),
        std::slice::from_ref(&file),
        &mut |_| {},
    );
    assert_eq!(r.unwrap(), LinkSendOutcome::Delivered);
    // Files without a channel leave no inbox entry.
    let r = send_files_on_link(
        &link.id,
        &peer,
        &me,
        None,
        None,
        std::slice::from_ref(&file),
        &mut |_| {},
    );
    assert_eq!(r.unwrap(), LinkSendOutcome::Delivered);
    // Invalid labels are refused before anything is sent.
    for bad in ["a b", "é", &"x".repeat(65)] {
        let err = send_message(
            &peer,
            &me,
            None,
            None,
            Some(bad),
            TextKind::Text,
            "x",
            &mut |_| {},
        );
        assert!(matches!(err, Err(Error::Input(_))), "{bad:?}");
    }
    let err = send_files_on_channel("a/b", &peer, &me, None, &[file], &mut |_| {});
    assert!(matches!(err, Err(Error::Input(_))));

    let inbox = &links_of(&r_local).inbox;
    // The files note is written after the Result: wait for it.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while inbox.len() < 6 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let site = inbox.take("site", Duration::ZERO);
    assert_eq!(site.len(), 2, "{site:?}");
    assert_eq!(site[0].text, "for site");
    assert_eq!(
        site[1].kind,
        InboxKind::Files {
            names: vec!["report.txt".into()],
            dir: out.path().to_path_buf()
        }
    );
    assert_eq!(site[1].link_id.as_deref(), Some(link.id.as_str()));
    assert!(inbox.take("site", Duration::ZERO).is_empty(), "taken once");
    let app: Vec<String> = inbox
        .take("app", Duration::ZERO)
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(app, ["for app", "app, no link"]);
    let default: Vec<String> = inbox
        .take("", Duration::ZERO)
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(default, ["default", "default too"]);
    // The UI still sees everything; message_received is called for messages only.
    assert_eq!(inbox.since(0).len(), 6);
    assert_eq!(rx.received.lock().unwrap().len(), 5);
    assert!(out.path().join("report (1).txt").exists());
}

fn closed_addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], closed_port()))
}

/// Spec §8.3: `link_direction`, `ai` off/auto, messages without a link, declined opens,
/// `busy` at 8 links, one link per device.
#[test]
fn link_rules_on_the_receiver() {
    let (addr, _out, rx, r_local) = start_link_receiver(LinkRx::new(true, false));
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer(&r_local, addr);
    let send_msg = |link: Option<&str>, text: &str| {
        send_message(
            &peer,
            &me,
            None,
            link,
            None,
            TextKind::Text,
            text,
            &mut |_| {},
        )
        .unwrap()
    };

    // Opened as "only the peer sends to me": we lie about it locally, the receiver refuses.
    let link = open(&peer, &me, LinkDir::RecvOnly, LinkAi::Auto);
    let err = send_message(
        &peer,
        &me,
        None,
        Some(&link.id),
        None,
        TextKind::Text,
        "x",
        &mut |_| {},
    );
    assert!(matches!(err, Err(Error::Input(_))), "checked locally first");
    links_of(&me)
        .table
        .insert(Link {
            dir: LinkDir::Both,
            msg: LinkDir::Both,
            ..link.clone()
        })
        .unwrap();
    assert_eq!(
        send_msg(Some(&link.id), "x"),
        LinkSendOutcome::Declined(Some("link_direction".into()))
    );

    // ai=auto: delivered although this handler would decline the question.
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Auto);
    assert_eq!(links_of(&r_local).table.list().len(), 1, "replaced");
    assert_eq!(send_msg(Some(&link.id), "auto"), LinkSendOutcome::Delivered);
    assert!(rx.message_requests.lock().unwrap().is_empty());
    // ai=off: declined without asking.
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Off);
    assert_eq!(
        send_msg(Some(&link.id), "off"),
        LinkSendOutcome::Declined(Some("declined".into()))
    );
    assert!(rx.message_requests.lock().unwrap().is_empty());
    // No link: asked (and declined by this handler).
    assert_eq!(
        send_msg(None, "hello?"),
        LinkSendOutcome::Declined(Some("declined".into()))
    );
    assert_eq!(rx.message_requests.lock().unwrap().as_slice(), ["hello?"]);
    let inbox = &links_of(&r_local).inbox;
    assert_eq!(
        inbox
            .since(0)
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>(),
        ["auto"]
    );
    // Text bounds are checked before connecting.
    let long = "é".repeat(32_769);
    for text in ["", long.as_str()] {
        let err = send_message(
            &peer,
            &me,
            None,
            None,
            None,
            TextKind::Text,
            text,
            &mut |_| {},
        );
        assert!(matches!(err, Err(Error::Input(_))));
    }

    // Busy: eight links with other devices.
    let table = &links_of(&r_local).table;
    table.end_peer("tx", LinkEnd::Closed);
    for i in 0..8 {
        let id = format!("{i:032x}");
        let other = Link::new(
            &id,
            &format!("other{i}"),
            "O",
            [i as u8; 32],
            LinkDir::Both,
            LinkAi::Off,
            false,
        );
        table.insert(other).unwrap();
    }
    let outcome = open_link(&peer, &me, None, LinkDir::Both, LinkAi::Ask, &mut |_| {}).unwrap();
    assert_eq!(outcome, LinkOpenOutcome::Declined(Some("busy".into())));
    table.end_peer("other0", LinkEnd::Closed);

    // A declined open records nothing on either side.
    let (addr2, _o2, rx2, r2) = start_link_receiver_as(
        LinkRx::new(false, false),
        local("rx2", "R2").with_links(Links::new()),
    );
    let outcome = open_link(
        &link_peer(&r2, addr2),
        &me,
        None,
        LinkDir::Both,
        LinkAi::Ask,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(outcome, LinkOpenOutcome::Declined(Some("declined".into())));
    assert_eq!(rx2.link_requests.lock().unwrap().len(), 1);
    assert!(links_of(&r2).table.list().is_empty());
    assert!(links_of(&me).table.for_peer("rx2").is_none());
}

/// Spec §8.1/§8.3: only toward peers that advertise `links` and encrypt; a receiver
/// without links declines; any link/message in a v0 session is `invalid_offer`.
#[test]
fn links_need_capability_encryption_and_v1() {
    let me = local("tx", "Sender").with_links(Links::new());
    let (addr, _out, _rec, r_local) = start_receiver_as(true, local("rx", "Receiver"));
    for peer in [
        peer_at(&r_local, addr),
        Peer {
            crypto: Some(0),
            ..link_peer(&r_local, addr)
        },
        Peer::at(addr),
    ] {
        let r = open_link(&peer, &me, None, LinkDir::Both, LinkAi::Ask, &mut |_| {});
        assert!(matches!(r, Err(Error::Input(_))), "{peer:?}: {r:?}");
    }
    // close_link forgets the local link first, even when the peer cannot be told.
    let stale_id = "b".repeat(32);
    let stale = Link::new(
        &stale_id,
        "rx",
        "Receiver",
        [1u8; 32],
        LinkDir::Both,
        LinkAi::Ask,
        true,
    );
    links_of(&me).table.insert(stale).unwrap();
    let r = close_link(&stale_id, &peer_at(&r_local, addr), &me, None, &mut |_| {});
    assert!(matches!(r, Err(Error::Input(_))), "{r:?}");
    assert!(links_of(&me).table.get(&stale_id).is_none());
    let no_links = local("tx", "Sender");
    let r = open_link(
        &link_peer(&r_local, addr),
        &no_links,
        None,
        LinkDir::Both,
        LinkAi::Ask,
        &mut |_| {},
    );
    assert!(matches!(r, Err(Error::Input(_))), "{r:?}");
    // The receiver has no link table: declined.
    let r = open_link(
        &link_peer(&r_local, addr),
        &me,
        None,
        LinkDir::Both,
        LinkAi::Ask,
        &mut |_| {},
    );
    assert_eq!(
        r.unwrap(),
        LinkOpenOutcome::Declined(Some("declined".into()))
    );

    // v0 session carrying a link: invalid_offer.
    let (addr, _out, rx, _r) = start_link_receiver(LinkRx::new(true, true));
    let mut s = TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let offer = Offer {
        link: Some(LinkField::open(&"a".repeat(32), LinkDir::Both, LinkAi::Ask)),
        ..Offer::files(device("tx", "S"), Vec::new())
    };
    protocol::write_json(&mut s, &offer).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("invalid_offer"));
    // Even with an unknown `op` (not parseable as an Offer).
    let mut s = TcpStream::connect(addr).unwrap();
    protocol::write_hello(&mut s).unwrap();
    let raw = serde_json::json!({"sender": device("tx", "S"), "files": [],
        "link": {"op": "reopen", "id": "a".repeat(32)}});
    protocol::write_json(&mut s, &raw).unwrap();
    let d: Decision = protocol::read_json(&mut s).unwrap();
    assert_eq!(d, Decision::reject("invalid_offer"));
    assert!(rx.link_requests.lock().unwrap().is_empty());
}

/// Spec §8.3: "don't ask again until Hoppy closes" on a message. On a link: that link's
/// `ai` becomes `auto` on the receiver only. Without a link: the device (id + key) is not
/// asked again, its `ask` link is upgraded, and another key with the same id never benefits.
#[test]
fn stop_asking_for_messages_until_exit() {
    let rx = LinkRx {
        until_exit: true,
        ..LinkRx::new(true, true)
    };
    let (addr, _out, rx, r_local) = start_link_receiver(rx);
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer(&r_local, addr);
    let send_msg = |from: &Local, link: Option<&str>, text: &str| {
        send_message(
            &peer,
            from,
            None,
            link,
            None,
            TextKind::Text,
            text,
            &mut |_| {},
        )
        .unwrap()
    };
    let asked = || rx.message_requests.lock().unwrap().len();

    // On a link with ai=ask: asked once, then the link is `auto` on the receiver only.
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Ask);
    assert_eq!(
        send_msg(&me, Some(&link.id), "one"),
        LinkSendOutcome::Delivered
    );
    assert_eq!(asked(), 1);
    assert_eq!(
        links_of(&r_local).table.get(&link.id).unwrap().ai,
        LinkAi::Auto
    );
    assert_eq!(links_of(&me).table.get(&link.id).unwrap().ai, LinkAi::Ask);
    assert!(!links_of(&r_local).messages_trusted("tx", &me.key.public()));
    assert_eq!(
        send_msg(&me, Some(&link.id), "two"),
        LinkSendOutcome::Delivered
    );
    assert_eq!(asked(), 1, "not asked again on that link");
    // Without a link the device is still asked (the tick was for the link only).
    let _ = close_link(&link.id, &peer, &me, None, &mut |_| {});
    assert_eq!(send_msg(&me, None, "three"), LinkSendOutcome::Delivered);
    assert_eq!(asked(), 2);
    // That answer remembered the device (id + key) for messages without a link.
    assert!(links_of(&r_local).messages_trusted("tx", &me.key.public()));
    assert_eq!(send_msg(&me, None, "four"), LinkSendOutcome::Delivered);
    assert_eq!(asked(), 2);
    // A new `ask` link follows its own `ai`: asked (and this tick upgrades that link).
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Ask);
    assert_eq!(
        send_msg(&me, Some(&link.id), "five"),
        LinkSendOutcome::Delivered
    );
    assert_eq!(asked(), 3);
    // `ai: off` is still refused: the tick never widens what a link allows.
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Off);
    assert_eq!(
        send_msg(&me, Some(&link.id), "six"),
        LinkSendOutcome::Declined(Some("declined".into()))
    );
    let _ = close_link(&link.id, &peer, &me, None, &mut |_| {});
    // Same id, another key: KeyChanged, refused before any question or allowlist.
    let impostor = local("tx", "Sender").with_links(Links::new());
    assert_eq!(
        send_msg(&impostor, None, "evil"),
        LinkSendOutcome::Declined(Some("declined".into()))
    );
    assert_eq!(asked(), 3);
    let texts: Vec<String> = links_of(&r_local)
        .inbox
        .since(0)
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(texts, ["one", "two", "three", "four", "five"]);
    // Memory only: another receiver process (new `Links`) asks again.
    let (addr2, _out2, rx2, r2) = start_link_receiver_as(
        LinkRx::new(true, true),
        local("rx-again", "R2").with_links(Links::new()),
    );
    let peer2 = link_peer(&r2, addr2);
    let out = send_message(
        &peer2,
        &me,
        None,
        None,
        None,
        TextKind::Text,
        "x",
        &mut |_| {},
    );
    assert_eq!(out.unwrap(), LinkSendOutcome::Delivered);
    assert_eq!(rx2.message_requests.lock().unwrap().len(), 1);
}

/// Spec §8.4: a session that claims a linked device's id with another key is refused on
/// both sides, and the link stays (only its real peer, bye, silence or the user end it).
#[test]
fn key_mismatch_is_refused_and_the_link_stays() {
    let (addr, _out, rx, r_local) = start_link_receiver(LinkRx::new(true, true));
    let me = local("tx", "Sender").with_links(Links::new());
    let peer = link_peer(&r_local, addr);
    let link = open(&peer, &me, LinkDir::Both, LinkAi::Auto);
    assert!(links_of(&r_local).table.get(&link.id).is_some());

    // Same id "tx", new key, the old link id: KeyChanged, refused; the link is still there.
    let impostor = local("tx", "Sender").with_links(Links::new());
    links_of(&impostor).table.insert(link.clone()).unwrap();
    let r = send_message(
        &peer,
        &impostor,
        None,
        Some(&link.id),
        None,
        TextKind::Text,
        "hi",
        &mut |_| {},
    );
    assert_eq!(
        r.unwrap(),
        LinkSendOutcome::Declined(Some("declined".into())),
        "KeyChanged is declined before any link rule"
    );
    assert!(links_of(&r_local).table.get(&link.id).is_some());
    assert!(rx.received.lock().unwrap().is_empty());
    // Not even a plain file offer from that id + key gets through while the link exists
    // (the trust store did not pin "tx" here: the link's key is enough).
    let (addr_b, _ob, rx_b, r_b) = start_link_receiver_as(
        LinkRx::new(true, true),
        local("rxb", "RB").with_links(Links::new()),
    );
    let peer_b = link_peer(&r_b, addr_b);
    let link_b = open(&peer_b, &me, LinkDir::Both, LinkAi::Auto);
    r_b.trust.forget("tx").unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"x").unwrap();
    let r = send_files(addr_b, &impostor, &[file.path().to_path_buf()], &mut |_| {});
    assert_eq!(r.unwrap(), SendOutcome::Declined(Some("declined".into())));
    assert_eq!(*rx_b.decide_calls.lock().unwrap(), 0, "never asked");
    assert!(links_of(&r_b).table.get(&link_b.id).is_some());

    // Sender side: the peer at that id answers with another key → nothing sent, link kept.
    let (addr2, _o2, _rx2, _r2) = start_link_receiver(LinkRx::new(true, true));
    let me2 = local("tx2", "S2").with_links(Links::new());
    let fake = Link::new(
        &link.id,
        "rx",
        "Receiver",
        [9u8; 32],
        LinkDir::Both,
        LinkAi::Auto,
        true,
    );
    links_of(&me2).table.insert(fake).unwrap();
    let peer2 = link_peer(&r_local, addr2);
    let r = send_message(
        &peer2,
        &me2,
        None,
        Some(&link.id),
        None,
        TextKind::Text,
        "hi",
        &mut |_| {},
    );
    assert!(matches!(r, Err(Error::KeyChanged(_))), "{r:?}");
    assert_eq!(links_of(&me2).table.list().len(), 1);
    // Plain files to that id are refused too while the link pins another key.
    let r = send_files(addr2, &me2, &[file.path().to_path_buf()], &mut |_| {});
    assert!(matches!(r, Err(Error::KeyChanged(_))), "{r:?}");

    // The sender remembers the receiver's key; the receiver comes back with a new one: the
    // handshake stops with KeyChanged; the link stays (it ends by the idle rule or the user).
    let rx3 = || local("rx3", "R3").with_links(Links::new());
    let (addr3, _o3, _x3, r3) = start_link_receiver_as(LinkRx::new(true, true), rx3());
    let link3 = open(&link_peer(&r3, addr3), &me, LinkDir::Both, LinkAi::Auto);
    let (addr4, _o4, _x4, r4) = start_link_receiver_as(LinkRx::new(true, true), rx3());
    let r = send_message(
        &link_peer(&r4, addr4),
        &me,
        None,
        Some(&link3.id),
        None,
        TextKind::Text,
        "hi",
        &mut |_| {},
    );
    assert!(matches!(r, Err(Error::KeyChanged(_))), "{r:?}");
    assert!(links_of(&me).table.get(&link3.id).is_some());
}

/// Spec §8.4 with discovery: `bye` ends a link at once; datagrams keep it alive
/// (`last_heard`); the callback path (spec §6) carries links too.
#[test]
fn links_follow_discovery_and_callbacks() {
    let (addr, out, rx, r_local) = start_link_receiver(LinkRx::new(true, true));
    let mut cfg = DiscoveryConfig::new(r_local.device.clone(), addr.port());
    cfg.bind_port = 0;
    cfg.use_multicast = false;
    cfg.links = true;
    let r_disc = Discovery::start(cfg).unwrap();
    let handler: Arc<dyn ReceiveHandler> = rx.clone();
    accept_callbacks(&r_disc, out.path().to_path_buf(), r_local.clone(), handler);
    links_of(&r_local).table.watch(&r_disc);

    let me = local("tx", "Sender").with_links(Links::new());
    let s_disc = {
        let mut cfg = DiscoveryConfig::new(me.device.clone(), 1);
        cfg.bind_port = 0;
        cfg.use_multicast = false;
        cfg.links = true;
        cfg.seeds = vec![SocketAddr::from(([127, 0, 0, 1], r_disc.local_port()))];
        Discovery::start(cfg).unwrap()
    };
    links_of(&me).table.watch(&s_disc);
    let mut peer = s_disc.wait_for_peers(1, Duration::from_secs(3)).remove(0);
    assert_eq!(
        (peer.links, peer.crypto),
        (Some(protocol::LINKS_VERSION), Some(1))
    );
    assert!(peer.supports_links());
    peer.addr.set_port(closed_port()); // direct fails: the receiver connects back

    let link = match open_link(
        &peer,
        &me,
        Some(&s_disc),
        LinkDir::Both,
        LinkAi::Auto,
        &mut |_| {},
    )
    .unwrap()
    {
        LinkOpenOutcome::Opened(l) => l,
        other => panic!("{other:?}"),
    };
    let r = send_message(
        &peer,
        &me,
        Some(&s_disc),
        Some(&link.id),
        None,
        TextKind::Text,
        "via callback",
        &mut |_| {},
    );
    assert_eq!(r.unwrap(), LinkSendOutcome::Delivered);
    assert!(r_disc.last_heard("tx").is_some(), "the sender's datagrams");
    assert!(s_disc.last_heard("rx").is_some());

    // The sender's node goes away: its bye ends the receiver's link.
    let ended = Arc::new(Mutex::new(Vec::new()));
    let e2 = ended.clone();
    links_of(&r_local)
        .table
        .on_end(Arc::new(move |l: &Link, why| {
            e2.lock().unwrap().push((l.id.clone(), why))
        }));
    drop(s_disc);
    for _ in 0..100 {
        if !ended.lock().unwrap().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        ended.lock().unwrap().as_slice(),
        &[(link.id.clone(), LinkEnd::Bye)]
    );
    assert!(r_disc.last_heard("tx").is_none());
}
