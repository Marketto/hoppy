//! Links, messages and the control channel in the tray (spec §8, ADR 0012): link pages and
//! vocabulary, AI confirmations (`ai_link_dialog`, `ai_files_dialog`, `forget_ask_dialog`,
//! `code_ask_dialog`), "Connect an AI…" pages, `LinkCtx`, `GuiControlUi`.

use super::*;

/// A direction of a core link (files or messages, always seen from this device) for the
/// link pages.
pub fn way_of(dir: LinkDir) -> LinkWay {
    match dir {
        LinkDir::Both => LinkWay::Both,
        LinkDir::SendOnly => LinkWay::SendOnly,
        LinkDir::RecvOnly => LinkWay::RecvOnly,
        LinkDir::None => LinkWay::None,
    }
}

/// [`way_of`] backwards: what the user chose → the `open` we send.
pub fn dir_of(way: LinkWay) -> LinkDir {
    match way {
        LinkWay::Both => LinkDir::Both,
        LinkWay::SendOnly => LinkDir::SendOnly,
        LinkWay::RecvOnly => LinkDir::RecvOnly,
        LinkWay::None => LinkDir::None,
    }
}

/// "Files: Both ways · AI messages: Both ways · Ask each time" (spec §8.6), from this
/// device's view.
pub fn link_terms_text(s: &Strings, terms: LinkTerms, name: &str) -> String {
    let t = pages::texts(s.italian);
    format!(
        "{}: {} · {}: {}",
        t.files_label,
        pages::way_text(t, way_of(terms.files), name),
        t.ai_label,
        pages::messages_text(t, way_of(terms.messages), mode_of(terms.ai), name)
    )
}

pub fn mode_of(ai: LinkAi) -> AiMode {
    match ai {
        LinkAi::Off => AiMode::Off,
        LinkAi::Ask => AiMode::Ask,
        LinkAi::Auto => AiMode::Auto,
    }
}

pub fn ai_of(mode: AiMode) -> LinkAi {
    match mode {
        AiMode::Off => LinkAi::Off,
        AiMode::Ask => LinkAi::Ask,
        AiMode::Auto => LinkAi::Auto,
    }
}

pub(super) fn kind_of(kind: TextKind) -> MessageKind {
    match kind {
        TextKind::Prompt => MessageKind::Prompt,
        _ => MessageKind::Text,
    }
}

/// "Hoppy · PC · 2 links" (the tray tooltip).
pub fn tip_text(s: &Strings, name: &str, links: usize) -> String {
    match links {
        0 => fill(s.tip_ready, &[("name", name)]),
        1 => fill(s.tip_link_one, &[("name", name)]),
        n => fill(s.tip_link_many, &[("name", name), ("n", &n.to_string())]),
    }
}

/// The local confirmation of `ControlUi::confirm_ai_link` (ADR 0012 point 3): an AI (`hoppy
/// mcp`) or a command (`hoppy link open`) asks to open a link with `device`. "No" is the
/// first button (the answer on close/timeout); shown without taking the keyboard.
/// `trust`/`fingerprint`: what this device remembers about it (`None`/"" = new); anything
/// but Verified gets a "verify it first" warning.
pub fn ai_link_dialog(
    s: &Strings,
    device: &Peer,
    terms: LinkTerms,
    requested_by: &str,
    trust: Option<TrustState>,
    fingerprint: &str,
) -> DialogView {
    let t = pages::texts(s.italian);
    let name = display_name(&device.device.name);
    let (title, who) = if requested_by == "ai" {
        (s.ai_link_title, s.ai_link_who_ai)
    } else {
        (s.cli_link_title, s.ai_link_who_cli)
    };
    let verified = trust == Some(TrustState::Verified);
    let mut text = fill(
        s.ai_link_text,
        &[
            ("who", who),
            ("name", &name),
            ("platform", &pages::platform_label(&device.device.platform)),
            ("direction", t.files_label),
            ("way", &pages::way_text(t, way_of(terms.files), &name)),
            ("ai_label", t.ai_label),
            (
                "ai",
                &pages::messages_text(t, way_of(terms.messages), mode_of(terms.ai), &name),
            ),
        ],
    );
    let state = match trust {
        Some(TrustState::Verified) => t.trust_verified,
        Some(TrustState::Known) => t.trust_known,
        _ => t.trust_new,
    };
    let key = fingerprint_short(fingerprint);
    let mut facts = format!("{}: {state}", t.security);
    if !key.is_empty() {
        facts.push_str(&format!("\n{}: {key}", s.ai_link_key));
    }
    // After the direction / AI lines, before the closing sentence.
    match text.rfind("\n\n") {
        Some(i) => text.insert_str(i, &format!("\n{facts}")),
        None => text.push_str(&format!("\n{facts}")),
    }
    let mut notes = Vec::new();
    if !verified {
        notes.push(fill(s.ai_link_unverified, &[("name", &name)]));
    }
    if terms.ai == LinkAi::Auto && terms.has_messages() {
        notes.push(t.ai_auto_warn.to_owned());
    }
    // A never-seen device has no key to bind the answer to: no checkbox.
    let remember = (!fingerprint.is_empty()).then(|| {
        pages::remember(
            s,
            fill(t.remember_link, &[("name", &name)]),
            t.remember_yes_button,
            BTN_ACCEPT,
            BTN_ACCEPT_ALWAYS,
        )
    });
    DialogView {
        title: fill(title, &[("name", &name)]),
        text,
        note: notes.join("\n"),
        buttons: vec![
            (BTN_DECLINE, s.ai_link_no.to_owned()),
            (BTN_ACCEPT, s.ai_link_yes.to_owned()),
        ],
        timeout: Some(ASK_TIMEOUT),
        kind: DialogKind::Warning,
        remember,
        ..Default::default()
    }
}

/// The answer of [`ai_link_dialog`] / [`ai_files_dialog`] (`None` = closed: no).
pub fn consent_of(answer: Option<u32>) -> Consent {
    match answer {
        Some(BTN_ACCEPT) => Consent::Yes,
        Some(BTN_ACCEPT_ALWAYS) => Consent::YesUntilExit,
        _ => Consent::No,
    }
}

/// "ABCD EFGH IJKL MNOP…": the start of a key fingerprint, grouped (network-free text,
/// but cleaned anyway).
pub(super) fn fingerprint_short(fp: &str) -> String {
    let fp: String = fp.chars().filter(char::is_ascii_alphanumeric).collect();
    if fp.is_empty() {
        return String::new();
    }
    let groups: Vec<String> = fp
        .as_bytes()
        .chunks(4)
        .take(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    let more = if fp.len() > 16 { "…" } else { "" };
    format!("{}{more}", groups.join(" "))
}

/// Files listed in [`ai_files_dialog`], at most.
pub const AI_FILES_SHOWN: usize = 8;

/// The local confirmation of `ControlUi::confirm_ai_files`: an AI asks to send files to
/// `device`, some of them outside its project folder (listed, with the folder) or over a link
/// whose AI mode is `ask`. "No" first (and on close/timeout), not activated; files listed by
/// name with their folder (local paths, cleaned). "Don't ask again" only when the device's
/// key is known (`ask.can_remember`).
pub fn ai_files_dialog(s: &Strings, device: &Peer, ask: &AiFiles) -> DialogView {
    let t = pages::texts(s.italian);
    let name = display_name(&device.device.name);
    let outside = !ask.outside.is_empty();
    let (title, mut text, listed) = if outside {
        let project = match ask.project {
            Some(p) => display_text(&shown_path(p), 80),
            None => s.ai_files_no_project.to_owned(),
        };
        let text = fill(
            s.ai_files_out_text,
            &[
                ("who", s.ai_link_who_ai),
                ("n", &ask.paths.len().to_string()),
                ("name", &name),
                ("project", &project),
            ],
        );
        (s.ai_files_out_title, text, ask.outside)
    } else {
        let text = fill(
            s.ai_files_text,
            &[("who", s.ai_link_who_ai), ("name", &name)],
        );
        (s.ai_files_title, text, ask.paths)
    };
    for path in listed.iter().take(AI_FILES_SHOWN) {
        let file = path
            .file_name()
            .map(|f| display_file_name(&f.to_string_lossy()))
            .unwrap_or_else(|| "?".to_owned());
        let folder = path
            .parent()
            .map(|d| display_text(&shown_path(d), 80))
            .unwrap_or_default();
        text.push_str(&format!("\n• {file}"));
        if !folder.is_empty() {
            text.push_str(&format!(" ({folder})"));
        }
    }
    let more = listed.len().saturating_sub(AI_FILES_SHOWN);
    if more > 0 {
        text.push('\n');
        text.push_str(&fill(s.incoming_more, &[("n", &more.to_string())]));
    }
    let inside = ask.paths.len() - listed.len();
    if inside > 0 {
        text.push('\n');
        text.push_str(&fill(s.ai_files_inside, &[("n", &inside.to_string())]));
    }
    match ask.link_ai {
        Some(ai) => text.push_str(&format!(
            "\n\n{}: {}",
            t.ai_label,
            pages::ai_text(t, mode_of(ai))
        )),
        None => text.push_str(&format!("\n\n{}", s.ai_files_no_link)),
    }
    let (note, hint) = if outside {
        (s.ai_files_out_note, t.remember_folders)
    } else {
        (s.ai_files_note, t.remember_files)
    };
    let remember = ask.can_remember.then(|| {
        pages::remember(
            s,
            fill(hint, &[("name", &name)]),
            t.remember_yes_button,
            BTN_ACCEPT,
            BTN_ACCEPT_ALWAYS,
        )
    });
    DialogView {
        title: fill(
            title,
            &[("n", &ask.paths.len().to_string()), ("name", &name)],
        ),
        text,
        note: note.to_owned(),
        buttons: vec![
            (BTN_DECLINE, s.ai_link_no.to_owned()),
            (BTN_ACCEPT, s.ai_files_yes.to_owned()),
        ],
        timeout: Some(ASK_TIMEOUT),
        kind: DialogKind::Warning,
        remember,
        ..Default::default()
    }
}

/// A program (`requested_by`: `"ai"` or a command) asks to forget `name`
/// (`ControlUi::confirm_forget`): "No" first (also on close/timeout), shown without taking the
/// keyboard.
pub fn forget_ask_dialog(s: &Strings, name: &str, requested_by: &str) -> DialogView {
    let who = if requested_by == "ai" {
        s.ai_link_who_ai
    } else {
        s.ai_link_who_cli
    };
    DialogView {
        title: fill(s.forget_title, &[("name", name)]),
        text: fill(s.forget_ask_text, &[("who", who)]),
        buttons: vec![
            (BTN_CLOSE, s.ai_link_no.to_owned()),
            (BTN_FORGET, s.forget.to_owned()),
        ],
        timeout: Some(ASK_TIMEOUT),
        kind: DialogKind::Warning,
        ..Default::default()
    }
}

/// The 4 emoji an AI asked the user to compare (`ControlUi::confirm_code`, spec §7.6): "Not
/// now" first (also on close/timeout), "They match" second; shown without taking the
/// keyboard. `known`: the device is remembered (else new).
pub fn code_ask_dialog(s: &Strings, name: &str, known: bool, sas: &Sas) -> DialogView {
    let state = if known {
        TrustState::Known
    } else {
        TrustState::New
    };
    DialogView {
        title: fill(s.code_ask_title, &[("name", name)]),
        text: fill(
            s.code_ask_text,
            &[("name", name), ("state", state_word(s, Some(state)))],
        ),
        code: Some(CodeView::new(sas, s.italian)),
        buttons: vec![
            (BTN_CLOSE, pages::texts(s.italian).not_now.to_owned()),
            (BTN_MATCH, s.match_only.to_owned()),
        ],
        timeout: Some(ASK_TIMEOUT),
        kind: DialogKind::Warning,
        ..Default::default()
    }
}

/// One AI app's result of "Connect an AI…" (from `claude_setup::Outcome`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiResult {
    /// `Outcome::line_with` (may hold several lines: an error, then what to paste).
    pub line: String,
    pub ok: bool,
    /// What to paste by hand (`claude_setup::manual_snippet`), for a failure.
    pub snippet: Option<String>,
}

impl AiResult {
    /// `hoppy`: the CLI path (`None`: unknown, no snippet); the line in `s`'s language.
    pub fn of(s: &Strings, o: &claude_setup::Outcome, hoppy: Option<&std::path::Path>) -> Self {
        AiResult {
            line: o.line_with(&s.ai_words),
            ok: o.ok(),
            snippet: (!o.ok())
                .then(|| hoppy.map(|h| claude_setup::manual_snippet(o.client, h)))
                .flatten(),
        }
    }
}

/// The summary of "Connect an AI…": one line per app (`Outcome::line`), then how to start
/// using it; the first failure's text to paste goes in the Copy box (its line keeps only
/// the first line).
pub fn ai_setup_page(s: &Strings, results: &[AiResult]) -> DialogPage {
    let any_ok = results.iter().any(|r| r.ok);
    let copy_from = results.iter().position(|r| !r.ok && r.snippet.is_some());
    let mut text: Vec<String> = results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let lines: Vec<String> = r
                .line
                .lines()
                .take(if Some(i) == copy_from { 1 } else { usize::MAX })
                .map(|l| display_text(l, SHOW_TEXT_MAX))
                .filter(|l| !l.is_empty())
                .collect();
            lines.join("\n")
        })
        .collect();
    if any_ok {
        text.push(String::new());
        text.push(s.ai_done_ok.to_owned());
    }
    let copy = copy_from.and_then(|i| results[i].snippet.clone());
    DialogPage {
        kind: if any_ok {
            DialogKind::Info
        } else {
            DialogKind::Error
        },
        title: s.ai_done_title.to_owned(),
        text: text.join("\n"),
        note: if copy.is_some() {
            s.ai_done_failed.to_owned()
        } else {
            String::new()
        },
        code: None,
        buttons: vec![(BTN_CLOSE, s.close.to_owned())],
        timeout_secs: None,
        copy,
        remember: None,
    }
}

/// What "Connect an AI…" shows when no AI app was found (Claude Code's `claude mcp add`):
/// done, or the command to paste (with Copy).
pub fn claude_setup_page(s: &Strings, setup: &Setup) -> DialogPage {
    let (kind, text, note, copy) = match setup {
        Setup::Added { .. } => (DialogKind::Info, s.claude_added, String::new(), None),
        Setup::NoClaude { command } => (
            DialogKind::Info,
            s.claude_missing,
            String::new(),
            Some(command.clone()),
        ),
        Setup::Failed { detail, command } => (
            DialogKind::Error,
            s.claude_failed,
            display_text(detail, SHOW_TEXT_MAX),
            Some(command.clone()),
        ),
    };
    DialogPage {
        kind,
        title: s.claude_title.to_owned(),
        text: text.to_owned(),
        note,
        code: None,
        buttons: vec![(BTN_CLOSE, s.close.to_owned())],
        timeout_secs: None,
        copy,
        remember: None,
    }
}

/// The balloon for a link that ended without this user closing it (`None`: no balloon).
pub(super) fn link_end_notice(s: &Strings, link: &Link, why: LinkEnd) -> Option<Notice> {
    let text = match why {
        // Closed here (menu, CLI, quit) or replaced by a new one: nothing to tell.
        LinkEnd::Closed | LinkEnd::Replaced => return None,
        LinkEnd::ClosedByPeer => s.link_end_peer,
        LinkEnd::Idle | LinkEnd::Bye => s.link_end_gone,
        LinkEnd::KeyChanged => s.link_end_key,
        LinkEnd::Unknown => s.link_end_unknown,
    };
    Some(Notice {
        title: fill(
            s.link_ended_title,
            &[("name", &display_name(&link.peer_name))],
        ),
        text: text.to_owned(),
        error: false,
        action: BalloonAction::Nothing,
    })
}

/// "Linked with X 🔗" (a link this device opened, or accepted).
pub(super) fn link_opened_notice(s: &Strings, link: &Link) -> Notice {
    let name = display_name(&link.peer_name);
    let way = link_terms_text(s, LinkTerms::of(link), &name);
    Notice {
        title: fill(s.link_opened_title, &[("name", &name)]),
        text: fill(s.link_opened_text, &[("way", &way)]),
        error: false,
        action: BalloonAction::Links,
    }
}

/// The tray's links and messages (in memory only: they end when the tray quits).
pub(super) struct LinkCtx {
    /// This device, with links ([`Local::with_links`]).
    pub(super) local: Local,
    pub(super) discovery: Arc<Discovery>,
    /// Counts for the menu and the tooltip, refreshed by workers ([`LinkCtx::refresh`]): the
    /// UI thread never takes the link table's or the inbox's lock.
    pub(super) links: AtomicUsize,
    pub(super) messages: AtomicUsize,
    pub(super) unread: AtomicUsize,
    /// Highest inbox `seq` the user has read.
    pub(super) seen: AtomicU64,
    /// One "Link to a device…" flow, one message reader, one links window at a time.
    pub(super) opening: AtomicBool,
    pub(super) reading: AtomicBool,
    pub(super) listing: AtomicBool,
    /// Devices whose messages without a link arrive without asking (the user's "don't ask
    /// again until Hoppy closes"; `Links::message_trust`), for the menu.
    pub(super) auto_devices: AtomicUsize,
    /// Links whose `ai` the user's tick turned from `ask` into `auto` here.
    until_exit: Mutex<Vec<String>>,
}

/// How often a worker re-reads the counts (also ends idle links: `LinkTable::list` prunes).
pub(super) const LINK_POLL: Duration = Duration::from_secs(2);
/// On Quit, wait at most this long for the `close`s to reach the peers.
pub(super) const CLOSE_ON_EXIT: Duration = Duration::from_millis(1500);
/// Unread messages shown one after the other per click, at most.
pub(super) const MESSAGES_PER_CLICK: usize = 10;

impl LinkCtx {
    pub(super) fn new(local: Local, discovery: Arc<Discovery>) -> Self {
        LinkCtx {
            local,
            discovery,
            links: AtomicUsize::new(0),
            messages: AtomicUsize::new(0),
            unread: AtomicUsize::new(0),
            seen: AtomicU64::new(0),
            opening: AtomicBool::new(false),
            reading: AtomicBool::new(false),
            listing: AtomicBool::new(false),
            auto_devices: AtomicUsize::new(0),
            until_exit: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn links_state(&self) -> &Links {
        self.local.links().expect("the tray's Local has links")
    }

    /// Remembers which link the core is about to turn `ask` → `auto` after a "don't ask
    /// again" (the message's link, or without one the device's `ask` link), so the links
    /// window can say "automatic until Hoppy closes".
    pub(super) fn note_until_exit(&self, peer_id: &str, link: Option<&Link>) {
        let id = match link {
            Some(l) => Some(l.id.clone()),
            None => self
                .table()
                .for_peer(peer_id)
                .filter(|l| l.ai == LinkAi::Ask)
                .map(|l| l.id),
        };
        if let Some(id) = id {
            let mut ids = lock(&self.until_exit);
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }

    /// The links window's rows: the open links, then the devices whose messages without a
    /// link arrive without asking. Worker threads only.
    pub(super) fn active_rows(&self) -> (Vec<Link>, Vec<(String, String)>, Vec<ActiveLink>) {
        let list = self.table().list();
        let upgraded = lock(&self.until_exit).clone();
        let mut rows: Vec<ActiveLink> = list
            .iter()
            .map(|l| {
                ActiveLink::new(&l.peer_name, way_of(l.dir), way_of(l.msg), mode_of(l.ai))
                    .until_exit(l.ai == LinkAi::Auto && upgraded.contains(&l.id))
            })
            .collect();
        let devices: Vec<(String, String)> = self
            .links_state()
            .message_trust
            .ids()
            .into_iter()
            .map(|id| {
                let name = self
                    .local
                    .trust
                    .get(&id)
                    .map(|e| e.name)
                    .or_else(|| {
                        self.discovery
                            .peers()
                            .into_iter()
                            .find(|p| p.device.id == id)
                            .map(|p| p.device.name)
                    })
                    .unwrap_or_else(|| id.clone());
                (id, name)
            })
            .collect();
        rows.extend(devices.iter().map(|(_, n)| ActiveLink::trusted_device(n)));
        (list, devices, rows)
    }

    pub(super) fn table(&self) -> &hoppy_core::LinkTable {
        &self
            .local
            .links()
            .expect("the tray's Local has links")
            .table
    }

    pub(super) fn inbox(&self) -> &hoppy_core::Inbox {
        &self
            .local
            .links()
            .expect("the tray's Local has links")
            .inbox
    }

    /// Re-reads the counts (worker threads only); `true` if one changed.
    pub(super) fn refresh(&self) -> bool {
        let auto = self.links_state().message_trust.ids().len();
        let auto_changed = self.auto_devices.swap(auto, Ordering::SeqCst) != auto;
        let links = self.table().list().len();
        let inbox = self.inbox();
        // Messages only: files notes of channels (spec §8.5) are not shown by the tray. The
        // tray only reads (never `take`): the MCP server of each channel still gets them.
        let messages = inbox.since(0).iter().filter(|e| e.is_message()).count();
        let unread = inbox
            .since(self.seen.load(Ordering::SeqCst))
            .iter()
            .filter(|e| e.is_message())
            .count();
        let old = (
            self.links.swap(links, Ordering::SeqCst),
            self.messages.swap(messages, Ordering::SeqCst),
            self.unread.swap(unread, Ordering::SeqCst),
        );
        auto_changed || old != (links, messages, unread)
    }

    pub(super) fn mark_seen(&self, seq: u64) {
        self.seen.fetch_max(seq, Ordering::SeqCst);
    }

    /// The peer of a link, if it is still discovered (no waiting).
    fn peer_of(&self, link: &Link) -> Option<Peer> {
        self.discovery
            .peers()
            .into_iter()
            .find(|p| p.device.id == link.peer_id)
    }

    /// Tells the peer (best effort) and forgets the link here. Worker threads only.
    pub(super) fn close(&self, link: &Link) {
        let told = self.peer_of(link).is_some_and(|peer| {
            close_link(
                &link.id,
                &peer,
                &self.local,
                Some(&self.discovery),
                &mut |_| {},
            )
            .is_ok()
        });
        self.table().remove(&link.id, LinkEnd::Closed);
        diag::log(format!("links: closed one (peer told: {told})"));
    }

    /// Devices nearby that can link (not this one), waiting up to `SEARCH_MAX` if none is
    /// known yet.
    pub(super) fn linkable_peers(&self) -> Vec<Peer> {
        let me = self.local.device.id.clone();
        let usable = |peers: Vec<Peer>| -> Vec<Peer> {
            peers
                .into_iter()
                .filter(|p| p.supports_links() && !p.device.id.is_empty() && p.device.id != me)
                .collect()
        };
        let now = usable(self.discovery.peers());
        if !now.is_empty() {
            return now;
        }
        self.discovery.refresh();
        let started = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(100));
            let found = usable(self.discovery.peers());
            if !found.is_empty() || started.elapsed() >= SEARCH_MAX {
                return found;
            }
        }
    }
}

/// Quit: a best-effort `close` to every linked peer (in parallel, at most
/// [`CLOSE_ON_EXIT`]), then `bye` (the discovery outlives this function in worker threads).
pub(super) fn end_links_on_exit(lc: &Arc<LinkCtx>) {
    let links = lc.table().list();
    if !links.is_empty() {
        diag::log(format!("links: closing {} on exit", links.len()));
        let (tx, rx) = mpsc::channel();
        for link in &links {
            let (lc, link, tx) = (Arc::clone(lc), link.clone(), tx.clone());
            thread::spawn(move || {
                lc.close(&link);
                let _ = tx.send(());
            });
        }
        drop(tx);
        let deadline = Instant::now() + CLOSE_ON_EXIT;
        for _ in &links {
            let left = deadline.saturating_duration_since(Instant::now());
            if rx.recv_timeout(left).is_err() {
                break;
            }
        }
    }
    // Other devices drop us (and any link left) at once.
    lc.discovery.set_transfer_port(0);
}

/// The control channel's questions and notices, as themed dialogs and balloons.
pub(super) struct GuiControlUi {
    pub(super) s: &'static Strings,
    pub(super) waker: Waker,
    pub(super) notices: Arc<Mutex<VecDeque<Notice>>>,
    pub(super) link: Arc<LinkCtx>,
    /// Shared with `GuiReceiver`: one question at a time.
    pub(super) asking: Arc<AtomicBool>,
    /// The tray's update checks (`update_status`).
    pub(super) updates: Arc<Mutex<Updates>>,
    /// The tray's workers (`settings_changed`: reload device.json, re-theme the home window).
    pub(super) ctx: Ctx,
}

impl GuiControlUi {
    fn push(&self, notice: Notice) {
        lock(&self.notices).push_back(notice);
        self.link.refresh();
        self.waker.wake();
    }
}

impl ControlUi for GuiControlUi {
    fn confirm_ai_link(
        &self,
        device: &Peer,
        terms: LinkTerms,
        requested_by: &str,
        trust: Option<TrustState>,
        fingerprint: &str,
    ) -> Consent {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log("control: link request refused (another question is open)");
            return Consent::No;
        };
        let view = ai_link_dialog(self.s, device, terms, requested_by, trust, fingerprint);
        let answer = consent_of(host::show_dialog(&view, &DialogLive::new()));
        diag::log(format!(
            "control: {requested_by} asked to link (files {}, messages {}, ai {}): {answer:?}",
            terms.files.as_str(),
            terms.messages.as_str(),
            terms.ai.as_str()
        ));
        answer
    }

    fn confirm_ai_files(&self, device: &Peer, ask: &AiFiles) -> Consent {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log("control: AI file send refused (another question is open)");
            return Consent::No;
        };
        let view = ai_files_dialog(self.s, device, ask);
        let answer = consent_of(host::show_dialog(&view, &DialogLive::new()));
        diag::log(format!(
            "control: ai asked to send {} file(s), {} outside its project (link ai {}): {answer:?}",
            ask.paths.len(),
            ask.outside.len(),
            ask.link_ai.map_or("none", LinkAi::as_str)
        ));
        answer
    }

    fn notify(&self, text: &str) {
        self.push(Notice {
            title: "Hoppy".to_owned(),
            text: display_text(text, SHOW_TEXT_MAX),
            error: false,
            action: BalloonAction::Nothing,
        });
    }

    fn link_opened(&self, link: &Link) {
        self.push(link_opened_notice(self.s, link));
    }

    fn code_verified(&self, name: &str, result: Result<(), String>) {
        let (text, error) = match result {
            Ok(()) => (fill(self.s.code_ask_verified, &[("name", name)]), false),
            Err(e) => (
                fill(self.s.code_ask_failed, &[("name", name), ("error", &e)]),
                true,
            ),
        };
        self.push(Notice {
            title: "Hoppy".to_owned(),
            text: display_text(&text, SHOW_TEXT_MAX),
            error,
            action: BalloonAction::Nothing,
        });
    }

    fn link_closed(&self, link: &Link) {
        self.push(Notice {
            title: fill(
                self.s.link_closed_title,
                &[("name", &display_name(&link.peer_name))],
            ),
            text: String::new(),
            error: false,
            action: BalloonAction::Nothing,
        });
    }

    fn update_status(&self) -> Option<UpdateStatus> {
        lock(&self.updates).status()
    }

    /// "Forget X?" (default No); the control state forgets on yes.
    fn confirm_forget(&self, _id: &str, entry: &TrustEntry, requested_by: &str) -> Consent {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log("control: forget refused (another question is open)");
            return Consent::No;
        };
        let view = forget_ask_dialog(self.s, &display_name(&entry.name), requested_by);
        let answer =
            Consent::from(host::show_dialog(&view, &DialogLive::new()) == Some(BTN_FORGET));
        diag::log(format!(
            "control: {requested_by} asked to forget a device: {answer:?}"
        ));
        answer
    }

    fn can_confirm_code(&self) -> bool {
        true
    }

    /// The 4 emoji with "They match" (default "Not now"); the control state marks the device
    /// verified on yes, then notifies.
    fn confirm_code(&self, device: &PeerKey, sas: &Sas) -> Consent {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log("control: code comparison not shown (another question is open)");
            return Consent::No;
        };
        let known = self.link.local.trust.get(&device.id).is_some();
        let view = code_ask_dialog(self.s, &display_name(&device.name), known, sas);
        let answer = Consent::from(host::show_dialog(&view, &DialogLive::new()) == Some(BTN_MATCH));
        diag::log(format!("control: code comparison asked: {answer:?}"));
        answer
    }

    fn settings_changed(&self) {
        self.ctx.settings_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoppy_core::DeviceInfo;

    #[test]
    fn link_vocabulary_round_trips() {
        for dir in [
            LinkDir::Both,
            LinkDir::SendOnly,
            LinkDir::RecvOnly,
            LinkDir::None,
        ] {
            assert_eq!(dir_of(way_of(dir)), dir);
            // The page's wire name is the core's (both seen from this device).
            assert_eq!(way_of(dir).wire(), dir.as_str());
        }
        for ai in [LinkAi::Off, LinkAi::Ask, LinkAi::Auto] {
            assert_eq!(ai_of(mode_of(ai)), ai);
            assert_eq!(mode_of(ai).wire(), ai.as_str());
        }
    }

    #[test]
    fn ai_link_question_defaults_to_no() {
        let peer = Peer {
            device: DeviceInfo {
                id: "b".repeat(32),
                name: "PC-Ufficio\u{202e}".into(),
                platform: "windows".into(),
            },
            ..Peer::at("127.0.0.1:47471".parse().unwrap())
        };
        let auto = LinkTerms {
            ai: LinkAi::Auto,
            ..LinkTerms::DEFAULT
        };
        let v = ai_link_dialog(&IT, &peer, auto, "ai", None, "");
        assert_eq!(v.default_id(), BTN_DECLINE);
        assert_eq!(v.buttons.len(), 2);
        assert_eq!(
            v.kind,
            DialogKind::Warning,
            "unrequested: does not take the keyboard"
        );
        assert_eq!(v.timeout, Some(ASK_TIMEOUT));
        assert_eq!(v.title, "Un'IA vuole collegarsi a PC-Ufficio");
        assert!(v.text.starts_with("Claude Code"));
        assert!(v.text.contains("In entrambe le direzioni") && v.text.contains("Automatici"));
        assert!(
            v.note.contains("non è un dispositivo verificato"),
            "new device warned"
        );
        assert!(
            v.note.contains("Automatici"),
            "auto messages are warned about"
        );
        assert!(v.text.contains("dispositivo nuovo") && !v.text.contains("Chiave"));
        let files_only = LinkTerms {
            files: LinkDir::SendOnly,
            messages: LinkDir::None,
            ai: LinkAi::Auto,
        };
        let cli = ai_link_dialog(
            &EN,
            &peer,
            files_only,
            "cli",
            Some(TrustState::Verified),
            "ABCDEFGHIJKLMNOPQRST",
        );
        assert!(cli.title.starts_with("A command"));
        assert!(cli.text.contains("Only from you to PC-Ufficio"));
        assert!(cli.text.contains("AI messages: None"), "{}", cli.text);
        assert!(cli.text.contains("Key: ABCD EFGH IJKL MNOP…"));
        assert!(cli.text.ends_with("the other device will be asked too."));
        assert!(
            cli.note.is_empty(),
            "verified, no messages: nothing to warn about"
        );
        let known = ai_link_dialog(
            &EN,
            &peer,
            LinkTerms::DEFAULT,
            "ai",
            Some(TrustState::Known),
            "ABCD",
        );
        assert!(
            known.text.contains("seen before, not verified") && known.text.contains("Key: ABCD\n")
        );
        assert!(known.note.contains("not a verified device"));
    }

    #[test]
    fn ai_files_question_lists_the_files_and_defaults_to_no() {
        let peer = Peer {
            device: DeviceInfo {
                id: "c".repeat(32),
                name: "PC".into(),
                platform: "linux".into(),
            },
            ..Peer::at("127.0.0.1:47471".parse().unwrap())
        };
        let paths: Vec<PathBuf> = (0..10)
            .map(|i| PathBuf::from(format!("/home/u/doc/file{i}.txt")))
            .collect();
        let ask = AiFiles {
            paths: &paths,
            outside: &[],
            project: Some(std::path::Path::new("/home/u/doc")),
            link_ai: Some(LinkAi::Ask),
            can_remember: true,
        };
        let v = ai_files_dialog(&IT, &peer, &ask);
        assert_eq!(v.default_id(), BTN_DECLINE);
        assert_eq!(v.kind, DialogKind::Warning);
        assert_eq!(v.timeout, Some(ASK_TIMEOUT));
        assert_eq!(v.title, "Un'IA vuole inviare 10 file a PC");
        assert!(v.text.contains("• file0.txt (/home/u/doc)"));
        assert!(v.text.contains("file7.txt") && !v.text.contains("file8.txt"));
        assert!(v.text.contains("… e altri 2"));
        assert!(v.text.ends_with("Messaggi IA: Chiedi ogni volta"));
        // "Non chiedermelo più finché Hoppy resta aperto": with Accept, never the default.
        let r = v.remember.as_ref().unwrap();
        assert_eq!((r.accept, r.always), (BTN_ACCEPT, BTN_ACCEPT_ALWAYS));
        assert_eq!(r.label, "Non chiedermelo più finché Hoppy resta aperto");
        assert!(r.hint.contains("PC"));
        let native = v.native();
        assert_eq!(native.default_id(), BTN_DECLINE);
        assert_eq!(native.buttons.last().unwrap().0, BTN_ACCEPT_ALWAYS);

        // Files outside the project: only those are listed, with a warning; no link.
        let outside = [PathBuf::from("/home/u/.ssh/id_ed25519")];
        let mut all = paths[..2].to_vec();
        all.extend_from_slice(&outside);
        let ask = AiFiles {
            paths: &all,
            outside: &outside,
            project: Some(std::path::Path::new("/home/u/doc")),
            link_ai: None,
            can_remember: false,
        };
        let v = ai_files_dialog(&EN, &peer, &ask);
        assert_eq!(
            v.title,
            "An AI wants to send files from outside its project to PC"
        );
        assert!(
            v.text.contains("OUTSIDE its project folder (/home/u/doc)"),
            "{}",
            v.text
        );
        assert!(v.text.contains("• id_ed25519 (/home/u/.ssh)"));
        assert!(!v.text.contains("file0.txt"));
        assert!(v.text.contains("+ 2 from the project folder"));
        assert!(v.text.ends_with("No link: the other device will ask too."));
        assert!(v.note.contains("only the files of its project"));
        assert!(v.remember.is_none(), "unknown key: no checkbox");
        let v = ai_files_dialog(
            &IT,
            &peer,
            &AiFiles {
                project: None,
                can_remember: true,
                ..ask
            },
        );
        assert!(v.text.contains("progetto (non indicata)"), "{}", v.text);
        assert!(v.remember.unwrap().hint.contains("stesse cartelle"));
    }

    #[test]
    fn ai_confirmations_map_to_consent() {
        assert_eq!(consent_of(None), Consent::No);
        assert_eq!(consent_of(Some(BTN_DECLINE)), Consent::No);
        assert_eq!(consent_of(Some(BTN_ACCEPT)), Consent::Yes);
        assert_eq!(consent_of(Some(BTN_ACCEPT_ALWAYS)), Consent::YesUntilExit);
        let peer = Peer::at("127.0.0.1:47471".parse().unwrap());
        // A device with a known key gets the box; a never-seen one does not.
        let known = ai_link_dialog(
            &EN,
            &peer,
            LinkTerms::DEFAULT,
            "ai",
            Some(TrustState::Known),
            "ABCD",
        );
        assert_eq!(
            known.remember.as_ref().map(|r| (r.accept, r.always)),
            Some((BTN_ACCEPT, BTN_ACCEPT_ALWAYS))
        );
        assert!(known.remember.unwrap().hint.contains("same options"));
        let new = ai_link_dialog(&EN, &peer, LinkTerms::DEFAULT, "ai", None, "");
        assert!(new.remember.is_none());
        assert_eq!(new.native().buttons.len(), 2);
        // The message question maps its buttons the same way.
        assert_eq!(
            host::message_answer(Some(pages::MSG_ACCEPT_ALWAYS)),
            MessageAnswer::AcceptUntilExit
        );
        assert_eq!(
            host::message_answer(Some(pages::MSG_ACCEPT)),
            MessageAnswer::Accept
        );
        assert_eq!(host::message_answer(None), MessageAnswer::Decline);
    }

    #[test]
    fn control_questions_default_to_no() {
        let v = forget_ask_dialog(&IT, "PC-B", "ai");
        assert_eq!(v.default_id(), BTN_CLOSE);
        assert_eq!(v.buttons[1].0, BTN_FORGET);
        assert_eq!(v.kind, DialogKind::Warning, "does not take the keyboard");
        assert_eq!(v.timeout, Some(ASK_TIMEOUT));
        assert_eq!(v.title, "Dimenticare «PC-B»?");
        assert!(v.text.starts_with("Claude Code"));
        assert!(
            forget_ask_dialog(&EN, "PC-B", "cli")
                .text
                .starts_with("A command")
        );
        let v = code_ask_dialog(&EN, "PC-B", true, &Sas::from_value(0));
        assert_eq!(v.default_id(), BTN_CLOSE);
        assert_eq!(v.buttons[0].1, "Not now");
        assert_eq!(v.buttons[1], (BTN_MATCH, "They match".to_owned()));
        assert_eq!(v.kind, DialogKind::Warning);
        assert_eq!(v.code.as_ref().unwrap().emoji.len(), 4);
        assert!(
            v.text.contains("PC-B (seen before, not verified)"),
            "{}",
            v.text
        );
        let new = code_ask_dialog(&IT, "PC-B", false, &Sas::from_value(0));
        assert!(new.text.contains("dispositivo nuovo"));
    }

    #[test]
    fn ai_setup_summary() {
        let ok = AiResult {
            line: "✓ Cursor: added (/home/u/.cursor/mcp.json)".into(),
            ok: true,
            snippet: None,
        };
        let failed = AiResult {
            line: "✗ VS Code: /x/mcp.json: not plain JSON. Add this by hand:\n{\"servers\":{}}"
                .into(),
            ok: false,
            snippet: Some("{\"servers\":{}}".into()),
        };
        let p = ai_setup_page(&EN, &[ok.clone(), failed.clone()]);
        assert_eq!(p.kind, DialogKind::Info);
        assert_eq!(p.copy.as_deref(), Some("{\"servers\":{}}"));
        assert!(p.text.starts_with("✓ Cursor: added"));
        assert!(
            p.text.contains("Add this by hand:\n\nRestart the AI app"),
            "{}",
            p.text
        );
        assert!(!p.note.is_empty());
        let p = ai_setup_page(&IT, &[ok]);
        assert_eq!((p.copy, p.note.as_str()), (None, ""));
        assert!(p.text.contains("Riavvia"));
        let p = ai_setup_page(&EN, &[failed.clone(), failed]);
        assert_eq!(p.kind, DialogKind::Error);
        assert!(!p.text.contains("Restart"));
        // The second failure keeps its snippet in the text.
        assert!(p.text.ends_with("{\"servers\":{}}"), "{}", p.text);
        assert!(pages::Page::Dialog(p).valid());
    }

    #[test]
    fn claude_setup_pages() {
        let done = claude_setup_page(
            &EN,
            &Setup::Added {
                cli: "/usr/bin/hoppy".into(),
            },
        );
        assert_eq!(done.copy, None);
        assert_eq!(done.kind, DialogKind::Info);
        let missing = claude_setup_page(
            &IT,
            &Setup::NoClaude {
                command: "claude mcp add".into(),
            },
        );
        assert_eq!(missing.copy.as_deref(), Some("claude mcp add"));
        let failed = claude_setup_page(
            &EN,
            &Setup::Failed {
                detail: "boom\u{202e}".into(),
                command: "claude mcp add".into(),
            },
        );
        assert_eq!(failed.kind, DialogKind::Error);
        assert_eq!(failed.note, "boom");
        assert_eq!(failed.buttons[0].0, BTN_CLOSE);
    }
}
