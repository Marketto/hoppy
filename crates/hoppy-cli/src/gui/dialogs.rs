//! Pure builders of the tray's and the sender's dialogs and labels (offer, code, key change,
//! About, trusted devices, peer labels), shared by the receiver, the tray and the send flow.

use super::*;

/// "Pixel 8 · Android" (network text cleaned by `display_name`/`display_platform`).
pub fn peer_label(peer: &Peer) -> String {
    let platform = match peer.device.platform.as_str() {
        "android" => "Android".to_owned(),
        "windows" => "Windows".to_owned(),
        "linux" => "Linux".to_owned(),
        "macos" => "macOS".to_owned(),
        "ios" => "iOS".to_owned(),
        other => display_platform(other),
    };
    format!("{} · {platform}", display_name(&peer.device.name))
}

/// Longest file name shown in the send menu's header (characters).
pub const HEADER_FILE_MAX: usize = 40;

/// Header of the device menu: the first file's name (cleaned and cut like network text, so
/// a long or odd name cannot stretch or garble the menu), "+N" for the others, total size.
pub fn send_header(s: &Strings, files: &[PathBuf], total: u64) -> String {
    let first = files
        .first()
        .and_then(|f| f.file_name())
        .map(|n| display_text(&n.to_string_lossy(), HEADER_FILE_MAX))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "?".to_owned());
    let size = human(total);
    match files.len().saturating_sub(1) {
        0 => fill(s.send_header, &[("file", &first), ("size", &size)]),
        more => fill(
            s.send_header_more,
            &[
                ("file", &first),
                ("more", &more.to_string()),
                ("size", &size),
            ],
        ),
    }
}

/// Waits up to `max` for peers, returning early `settle` after the first one appears.
pub fn collect_peers(discovery: &Discovery, max: Duration, settle: Duration) -> Vec<Peer> {
    let start = Instant::now();
    let mut first_seen: Option<Instant> = None;
    loop {
        let peers = discovery.peers();
        let now = Instant::now();
        if !peers.is_empty() && first_seen.is_none() {
            first_seen = Some(now);
        }
        let settled = first_seen.is_some_and(|t| now.duration_since(t) >= settle);
        if settled || now.duration_since(start) >= max {
            return peers;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Body of the Yes/No dialog for an incoming offer. Everything from the network is
/// cleaned first: names via `display_*`, file names as the §4 sanitizer will save them.
pub fn offer_body(s: &Strings, offer: &Offer, from: SocketAddr) -> String {
    let n = offer.files.len().to_string();
    let mut body = fill(
        s.incoming_body,
        &[
            ("name", &display_name(&offer.sender.name)),
            ("platform", &display_platform(&offer.sender.platform)),
            ("ip", &from.ip().to_string()),
            ("n", &n),
            ("size", &human(offer.total_size())),
        ],
    );
    for f in offer.files.iter().take(5) {
        body.push_str("\n• ");
        body.push_str(&display_file_name(&f.name));
    }
    let more = offer.files.len().saturating_sub(5);
    if more > 0 {
        body.push('\n');
        body.push_str(&fill(s.incoming_more, &[("n", &more.to_string())]));
    }
    body
}

/// Buttons of the verification and warning dialogs (`verify::DialogView`).
pub const BTN_DECLINE: u32 = 1;
pub const BTN_ACCEPT: u32 = 2;
/// "They match": accept (receiver) and mark the other device verified.
pub const BTN_MATCH: u32 = 3;
pub const BTN_CLOSE: u32 = 4;
pub const BTN_FORGET: u32 = 5;
/// Buttons of the About dialog.
pub const BTN_CHECK_UPDATES: u32 = 6;
pub const BTN_GITHUB: u32 = 7;
pub const BTN_DIAGNOSTICS: u32 = 8;
/// About: the legal pages (terms, with links to privacy and licences) in the browser.
pub const BTN_LEGAL: u32 = 9;
/// The native legal fallback (`legal_native`): Quit is the default.
pub const BTN_LEGAL_QUIT: u32 = 10;
pub const BTN_LEGAL_ACCEPT: u32 = 11;
pub const BTN_LEGAL_READ: u32 = 12;
/// An AI confirmation answered "yes" with "don't ask again until Hoppy closes" ticked (the
/// native dialogs: its own last button).
pub const BTN_ACCEPT_ALWAYS: u32 = 13;

/// The project page, shown and opened by the About dialog.
pub const REPO_URL: &str = "https://github.com/Marketto/hoppy";
/// Credited in the About dialog (AGENTS.md invariant 9).
pub const AUTHOR: &str = "Marco Ricupero";

/// The About dialog: name, version (`dev` = a development build, which never checks for
/// updates and so has no such button), author, project link and the legal pages ("Terms ·
/// Privacy · Licences", opened by "Legal…"); "Close" is the default.
pub fn about_dialog(s: &Strings, version: &str, dev: bool) -> DialogView {
    let mut version = fill(s.about_version, &[("version", version)]);
    if dev {
        version.push_str(s.about_dev);
    }
    let mut buttons = vec![(BTN_CLOSE, s.close.to_owned())];
    if !dev {
        buttons.push((BTN_CHECK_UPDATES, s.menu_check_updates.to_owned()));
    }
    buttons.extend([
        (BTN_GITHUB, s.about_github.to_owned()),
        (BTN_LEGAL, s.about_legal.to_owned()),
        (BTN_DIAGNOSTICS, s.about_diagnostics.to_owned()),
    ]);
    let ls = legal::strings(s.italian);
    DialogView {
        title: "Hoppy".to_owned(),
        text: format!(
            "{version}\n{}\n\n{REPO_URL}\n{}: {} · {} · {}",
            fill(s.about_author, &[("author", AUTHOR)]),
            ls.legal,
            ls.terms,
            ls.privacy,
            ls.licenses
        ),
        buttons,
        ..Default::default()
    }
}

/// How long the accept question waits (the sender gives up 130 s after its hello).
pub const ASK_TIMEOUT: Duration = Duration::from_secs(110);
/// At most one "suspicious interrupted connections" balloon this often.
pub(super) const ABORTS_BALLOON_EVERY: Duration = Duration::from_secs(60);

pub(super) fn state_word(s: &Strings, trust: Option<TrustState>) -> &'static str {
    if trust == Some(TrustState::New) {
        s.sec_new
    } else {
        s.sec_known
    }
}

/// How the session is protected, for the accept question and the code window: encrypted
/// and verified, encrypted with a code to compare, or not encrypted (old app); plus the
/// warning about a new device reusing a known name.
pub fn security_note(s: &Strings, session: &SessionInfo, name: &str) -> String {
    let line = match (session.encrypted, session.trust) {
        (true, Some(TrustState::Verified)) => fill(s.sec_verified, &[("name", name)]),
        (true, trust) => fill(
            s.sec_code,
            &[("state", state_word(s, trust)), ("name", name)],
        ),
        (false, _) => fill(s.sec_plain, &[("name", name)]),
    };
    if session.name_matches_known {
        format!("{line}\n{}", s.sec_name_clash)
    } else {
        line
    }
}

/// The code to compare: only for an encrypted session with a New or Known device.
pub fn code_view(s: &Strings, session: &SessionInfo) -> Option<CodeView> {
    match (session.encrypted, session.trust, &session.sas) {
        (true, Some(TrustState::New | TrustState::Known), Some(sas)) => {
            Some(CodeView::new(sas, s.italian))
        }
        _ => None,
    }
}

/// The receiver's accept question. Decline is the first (default) button; "They match,
/// accept" appears with a code.
pub fn offer_dialog(
    s: &Strings,
    offer: &Offer,
    from: SocketAddr,
    session: &SessionInfo,
) -> DialogView {
    let name = display_name(&offer.sender.name);
    let code = code_view(s, session);
    let mut buttons = vec![
        (BTN_DECLINE, s.decline.to_owned()),
        (BTN_ACCEPT, s.accept.to_owned()),
    ];
    if code.is_some() {
        buttons.push((BTN_MATCH, s.match_accept.to_owned()));
    }
    DialogView {
        title: s.incoming_title.to_owned(),
        text: offer_body(s, offer, from),
        note: security_note(s, session, &name),
        details: code.is_some().then(|| s.verify_details.to_owned()),
        code,
        buttons,
        timeout: Some(ASK_TIMEOUT),
        kind: DialogKind::Confirm,
        remember: None,
    }
}

/// The sender's code window while the receiver decides (New/Known devices only): the same
/// 4 emoji as on the other screen, "They match" marks the receiver verified here, "Later"
/// (the default) just closes it.
pub fn code_dialog(s: &Strings, name: &str, session: &SessionInfo) -> Option<DialogView> {
    let code = code_view(s, session)?;
    let state = state_word(s, session.trust);
    Some(DialogView {
        title: fill(s.code_title, &[("name", name)]),
        text: fill(s.code_text, &[("name", name), ("state", state)]),
        note: if session.name_matches_known {
            s.sec_name_clash.to_owned()
        } else {
            String::new()
        },
        code: Some(code),
        buttons: vec![
            (BTN_CLOSE, s.later.to_owned()),
            (BTN_MATCH, s.match_only.to_owned()),
        ],
        ..Default::default()
    })
}

/// A remembered device answered with another key (spec §7.5): blocked; "Forget device"
/// is offered but never the default.
pub fn key_changed_dialog(s: &Strings, name: &str) -> DialogView {
    DialogView {
        title: fill(s.key_changed_title, &[("name", name)]),
        text: fill(s.key_changed_text, &[("name", name)]),
        buttons: vec![
            (BTN_CLOSE, s.close.to_owned()),
            (BTN_FORGET, s.forget_device.to_owned()),
        ],
        kind: DialogKind::Warning,
        ..Default::default()
    }
}

/// "Forget X?" from the trusted-devices list.
pub fn forget_dialog(s: &Strings, name: &str) -> DialogView {
    DialogView {
        title: fill(s.forget_title, &[("name", name)]),
        text: s.forget_text.to_owned(),
        buttons: vec![
            (BTN_CLOSE, s.cancel.to_owned()),
            (BTN_FORGET, s.forget.to_owned()),
        ],
        kind: DialogKind::Confirm,
        ..Default::default()
    }
}

/// "Restart File Explorer now?" after the classic-menu switch (Windows): "Not now" first
/// (the default), "Restart now" second.
pub fn restart_explorer_dialog(s: &Strings) -> DialogView {
    let t = sendui::dialog::texts(s.italian);
    DialogView {
        title: "Hoppy".to_owned(),
        text: s.restart_explorer.to_owned(),
        buttons: vec![
            (BTN_CLOSE, t.not_now.to_owned()),
            (BTN_ACCEPT, t.restart_now.to_owned()),
        ],
        kind: DialogKind::Confirm,
        ..Default::default()
    }
}

/// Asks [`restart_explorer_dialog`] (worker). `true` = restart.
pub(super) fn ask_restart_explorer(s: &Strings) -> bool {
    host::show_dialog(&restart_explorer_dialog(s), &DialogLive::new()) == Some(BTN_ACCEPT)
}

/// A device in the send menu: ✓ verified, 🔒 encrypted (it announces v1 or its key is
/// remembered), "⚠ not encrypted" for an old app.
pub fn device_label(s: &Strings, peer: &Peer, known: Option<&TrustEntry>) -> String {
    let label = peer_label(peer);
    let template = match known {
        Some(entry) if entry.verified => s.dev_verified,
        Some(_) => s.dev_encrypted,
        None if peer.crypto.is_some_and(|c| c >= 1) => s.dev_encrypted,
        None => s.dev_plain,
    };
    fill(template, &[("label", &label)])
}

/// A remembered device in the "Trusted devices" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub id: String,
    pub name: String,
    pub label: String,
    /// Start of the key fingerprint, "ABCD EFGH".
    pub fp: String,
    pub verified: bool,
}

/// Remembered devices, by name: "✓ Pixel · ABCD EFGH" (start of the key fingerprint, to
/// tell two devices with the same name apart).
pub fn trusted_devices(s: &Strings, store: &TrustStore) -> Vec<TrustedDevice> {
    let mut list: Vec<TrustedDevice> = store
        .peers
        .iter()
        .map(|(id, entry)| {
            let name = display_name(&entry.name);
            let fp: String = entry.fingerprint.chars().take(8).collect();
            let fp = match fp.char_indices().nth(4) {
                Some((i, _)) => format!("{} {}", &fp[..i], &fp[i..]),
                None => fp,
            };
            let template = if entry.verified {
                s.trusted_verified
            } else {
                s.trusted_unverified
            };
            TrustedDevice {
                id: id.clone(),
                label: fill(template, &[("name", &name), ("fp", &fp)]),
                name,
                fp,
                verified: entry.verified,
            }
        })
        .collect();
    list.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoppy_core::{DeviceInfo, DiscoveryConfig};

    #[test]
    fn send_header_names_the_first_file() {
        let one = [PathBuf::from("/x/foto-mare.jpg")];
        assert_eq!(
            send_header(&IT, &one, 1536),
            "Invia «foto-mare.jpg» (1.5 KB) a:"
        );
        let three = [
            PathBuf::from("/x/foto-mare.jpg"),
            PathBuf::from("/x/b.txt"),
            PathBuf::from("/x/c.txt"),
        ];
        assert_eq!(
            send_header(&EN, &three, 5 * 1024 * 1024),
            "Send “foto-mare.jpg” +2 (5.0 MB) to:"
        );
        // Long, bidi-spoofed or control-character names are cleaned and cut.
        let odd = [PathBuf::from(format!(
            "/x/{}\u{202E}gpj.exe\n",
            "a".repeat(100)
        ))];
        let h = send_header(&EN, &odd, 1);
        assert!(!h.contains('\u{202E}') && !h.contains('\n'), "{h}");
        assert!(
            h.contains(&format!("{}…", "a".repeat(HEADER_FILE_MAX - 1))),
            "{h}"
        );
        assert_eq!(send_header(&EN, &[], 0), "Send “?” (0 B) to:");
    }

    #[test]
    fn peer_labels() {
        let peer = Peer {
            device: DeviceInfo {
                id: "x".into(),
                name: "Pixel & co".into(),
                platform: "android".into(),
            },
            addr: "10.0.0.2:47471".parse().unwrap(),
            crypto: Some(1),
            links: None,
        };
        assert_eq!(peer_label(&peer), "Pixel & co · Android");
        let spoof = Peer {
            device: DeviceInfo {
                id: "y".into(),
                name: "Mario\u{202E}\u{0}".into(),
                platform: "\u{2066}toaster".into(),
            },
            ..peer
        };
        assert_eq!(peer_label(&spoof), "Mario · toaster");
    }

    #[test]
    fn offer_body_shows_cleaned_text() {
        let file = |name: &str| hoppy_core::protocol::FileEntry {
            name: name.into(),
            size: 1,
        };
        let offer = Offer {
            sender: DeviceInfo {
                id: "x".into(),
                name: "Pixel\u{202E}\n".into(),
                platform: "android\u{200F}".into(),
            },
            files: vec![file("../../a\u{202E}gpj.exe"), file("..")],
            link: None,
            channel: None,
            message: None,
        };
        let body = offer_body(&EN, &offer, "10.0.0.9:1".parse().unwrap());
        assert_eq!(
            body,
            "Pixel (android, 10.0.0.9) wants to send you 2 file(s), 2 B:\n• agpj.exe\n• (?)"
        );
    }

    fn session(trust: Option<TrustState>, platform: &str) -> SessionInfo {
        SessionInfo {
            encrypted: trust.is_some(),
            peer: trust.map(|_| PeerKey {
                id: "id-pixel".into(),
                name: "Pixel".into(),
                platform: platform.into(),
                fingerprint: "ABCDEFGHIJKL".into(),
            }),
            trust,
            sas: trust.map(|_| hoppy_core::Sas::from_value(0)),
            name_matches_known: false,
        }
    }

    fn offer() -> Offer {
        Offer {
            sender: DeviceInfo {
                id: "id-pixel".into(),
                name: "Pixel".into(),
                platform: "android".into(),
            },
            files: vec![hoppy_core::protocol::FileEntry {
                name: "a.jpg".into(),
                size: 3,
            }],
            link: None,
            channel: None,
            message: None,
        }
    }

    #[test]
    fn security_notes() {
        let plain = SessionInfo::plaintext();
        assert_eq!(
            security_note(&EN, &plain, "Pixel"),
            "⚠ Not encrypted: Pixel runs a version of Hoppy without encryption"
        );
        assert_eq!(
            security_note(&IT, &session(Some(TrustState::New), "android"), "Pixel"),
            "🔒 Cifrato · dispositivo nuovo. Per essere sicuro che sia davvero Pixel, controlla \
             che sul suo schermo ci siano le stesse 4 immagini:"
        );
        let mut verified = session(Some(TrustState::Verified), "android");
        assert_eq!(
            security_note(&EN, &verified, "Pixel"),
            "🔒 Encrypted · ✓ Pixel is a verified device"
        );
        verified.name_matches_known = true;
        assert!(security_note(&EN, &verified, "Pixel").ends_with(EN.sec_name_clash));
    }

    #[test]
    fn accept_question_offers_the_emoji_code() {
        let from: SocketAddr = "10.0.0.9:1".parse().unwrap();
        let new = session(Some(TrustState::New), "android");
        let view = offer_dialog(&IT, &offer(), from, &new);
        let ids: Vec<u32> = view.buttons.iter().map(|b| b.0).collect();
        assert_eq!(
            ids,
            [BTN_DECLINE, BTN_ACCEPT, BTN_MATCH],
            "Decline is the default"
        );
        assert_eq!(view.buttons[2].1, "Coincide, accetta");
        let code = view.code.as_ref().unwrap();
        assert_eq!(code.emoji, ["🐘"; 4]);
        assert_eq!(code.names, ["elefante"; 4]);
        assert_eq!(view.details.as_deref(), Some("Verifica…"));
        assert_eq!(view.timeout, Some(ASK_TIMEOUT));
        assert!(
            view.text
                .starts_with("Pixel (android, 10.0.0.9) vuole inviarti 1 file")
        );

        // Verified or plaintext: no code, no "They match".
        for s in [
            session(Some(TrustState::Verified), "android"),
            SessionInfo::plaintext(),
        ] {
            let view = offer_dialog(&EN, &offer(), from, &s);
            assert!(view.code.is_none() && view.details.is_none());
            assert_eq!(view.buttons.len(), 2);
            assert_eq!(view.default_id(), BTN_DECLINE);
        }
    }

    #[test]
    fn sender_code_window_and_warnings_default_to_closing() {
        let known = session(Some(TrustState::Known), "linux");
        let view = code_dialog(&EN, "Laptop", &known).unwrap();
        assert_eq!(view.title, "Hoppy — verify Laptop");
        assert!(
            view.text
                .starts_with("Sending to Laptop (seen before, not verified)")
        );
        assert_eq!(view.buttons[0], (BTN_CLOSE, "Later".to_owned()));
        assert_eq!(view.buttons[1], (BTN_MATCH, "They match".to_owned()));
        assert!(view.timeout.is_none());
        let it = code_dialog(&IT, "Laptop", &known).unwrap();
        assert_eq!(it.buttons[0].1, "Più tardi");
        assert_eq!(it.buttons[1].1, "Coincide");
        assert!(code_dialog(&EN, "x", &session(Some(TrustState::Verified), "linux")).is_none());
        assert!(code_dialog(&EN, "x", &SessionInfo::plaintext()).is_none());

        let warn = key_changed_dialog(&IT, "Pixel");
        assert_eq!(warn.default_id(), BTN_CLOSE);
        assert_eq!(
            warn.buttons[1],
            (BTN_FORGET, "Dimentica dispositivo".to_owned())
        );
        assert!(warn.text.contains("«Dimentica dispositivo»"));
        assert_eq!(forget_dialog(&EN, "Pixel").default_id(), BTN_CLOSE);
    }

    #[test]
    fn device_labels_show_trust() {
        let peer = |crypto| Peer {
            device: DeviceInfo {
                id: "x".into(),
                name: "Pixel".into(),
                platform: "android".into(),
            },
            addr: "10.0.0.2:47471".parse().unwrap(),
            crypto,
            links: None,
        };
        let entry = |verified| TrustEntry {
            fingerprint: "F".into(),
            name: "Pixel".into(),
            first_seen: 0,
            verified,
            addr: None,
        };
        assert_eq!(
            device_label(&EN, &peer(Some(1)), Some(&entry(true))),
            "✓ Pixel · Android"
        );
        assert_eq!(
            device_label(&EN, &peer(Some(1)), Some(&entry(false))),
            "🔒 Pixel · Android"
        );
        assert_eq!(
            device_label(&EN, &peer(Some(1)), None),
            "🔒 Pixel · Android"
        );
        // An old app, unless its key is remembered (then the sender insists on v1).
        assert_eq!(
            device_label(&IT, &peer(Some(0)), None),
            "Pixel · Android · ⚠ non cifrato"
        );
        assert_eq!(
            device_label(&EN, &peer(None), None),
            "Pixel · Android · ⚠ not encrypted"
        );
        assert_eq!(
            device_label(&EN, &peer(Some(0)), Some(&entry(false))),
            "🔒 Pixel · Android"
        );
    }

    #[test]
    fn trusted_devices_are_sorted_and_tell_keys_apart() {
        let mut store = TrustStore::new();
        for (id, name, fp, verified) in [
            ("b", "pixel", "ZZZZYYYYXXXX", false),
            ("a", "Mac\u{202E}", "ABCDEFGHIJKL", true),
            ("c", "Pixel", "QQ", true),
        ] {
            store.peers.insert(
                id.into(),
                TrustEntry {
                    fingerprint: fp.into(),
                    name: name.into(),
                    first_seen: 0,
                    verified,
                    addr: None,
                },
            );
        }
        let list = trusted_devices(&EN, &store);
        let labels: Vec<&str> = list.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "✓ Mac · ABCD EFGH",
                "pixel · ZZZZ YYYY · not verified",
                "✓ Pixel · QQ"
            ]
        );
        assert_eq!(list[0].id, "a");
        assert_eq!(list[0].name, "Mac");
    }

    fn quiet_discovery(name: &str, transfer_port: u16, seed: Option<u16>) -> Discovery {
        let me = DeviceInfo {
            id: format!("id-{name}"),
            name: name.into(),
            platform: "linux".into(),
        };
        let mut cfg = DiscoveryConfig::new(me, transfer_port);
        cfg.bind_port = 0;
        cfg.use_multicast = false;
        cfg.seeds = seed
            .map(|p| vec![SocketAddr::from(([127, 0, 0, 1], p))])
            .unwrap_or_default();
        Discovery::start(cfg).unwrap()
    }

    #[test]
    fn collect_peers_times_out_when_alone() {
        let alone = quiet_discovery("alone", 0, None);
        let t = Instant::now();
        let peers = collect_peers(&alone, Duration::from_millis(300), SEARCH_SETTLE);
        assert!(peers.is_empty());
        assert!(t.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn collect_peers_returns_soon_after_the_first_peer() {
        let receiver = quiet_discovery("receiver", 47999, None);
        let sender = quiet_discovery("sender", 0, Some(receiver.local_port()));
        let t = Instant::now();
        let peers = collect_peers(&sender, Duration::from_secs(10), Duration::from_millis(200));
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device.name, "receiver");
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
