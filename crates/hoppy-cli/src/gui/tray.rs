//! The tray: menu ids, `Prefs`, `Ctx` (menu actions on workers), `TrayMenu`, `tray_mode` (the
//! event loop).

use super::*;

pub(super) const ID_SEND: u32 = 1;
pub(super) const ID_OPEN: u32 = 2;
pub(super) const ID_QUIT: u32 = 3;
pub(super) const ID_MUSIC: u32 = 4;
pub(super) const ID_UPDATE: u32 = 5;
pub(super) const ID_FIREWALL: u32 = 6;
pub(super) const ID_CLASSIC: u32 = 7;
pub(super) const ID_ABOUT: u32 = 8;
pub(super) const ID_LOGIN: u32 = 9;
pub(super) const ID_TRUSTED: u32 = 10;
pub(super) const ID_LINK: u32 = 11;
pub(super) const ID_LINKS: u32 = 12;
pub(super) const ID_MESSAGES: u32 = 13;
pub(super) const ID_AI: u32 = 14;
/// "Send text…" (`hoppyw send-text`).
pub(super) const ID_SEND_TEXT: u32 = 15;
/// Entries of the "Theme" submenu: `ID_THEME_FIRST + index` in `Theme::ALL`.
pub(super) const ID_THEME_FIRST: u32 = 20;
/// Entries of the trusted-devices menu: `ID_TRUSTED_FIRST + index`.
pub(super) const ID_TRUSTED_FIRST: u32 = 1000;
/// At login, how long the panel icon host may take to appear before the hint.
const PANEL_WAIT: Duration = Duration::from_secs(20);

/// What clicking the last balloon does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BalloonAction {
    Nothing,
    OpenDir,
    /// Show the active links.
    Links,
    /// Show the inbox message with this `seq`.
    Message(u64),
    Update,
    Portal,
    /// Add the firewall rules (UAC).
    Firewall,
    /// Open Windows network settings (Public → Private).
    Network,
    /// Open the home window (Linux, no panel icon).
    Home,
}

/// The home window (Linux): the one open now, and the buttons pressed in it, waiting for
/// the UI thread (they run as the tray menu entries they stand for).
#[derive(Default)]
pub(super) struct HomeState {
    /// Closes the window on screen (a new launch replaces it, so it comes to the front).
    live: Option<(u64, DialogLive)>,
    next: u64,
    picks: VecDeque<u32>,
}

/// A home-window button → the tray menu id it stands for.
pub(super) fn home_to_menu(id: u32) -> Option<u32> {
    use crate::sendui::dialog::{
        HOME_ABOUT, HOME_LINK, HOME_LINKS, HOME_MESSAGES, HOME_OPEN, HOME_QUIT, HOME_SEND,
        HOME_SEND_TEXT, HOME_THEME_FIRST,
    };
    Some(match id {
        HOME_SEND => ID_SEND,
        HOME_SEND_TEXT => ID_SEND_TEXT,
        HOME_LINK => ID_LINK,
        HOME_LINKS => ID_LINKS,
        HOME_MESSAGES => ID_MESSAGES,
        HOME_OPEN => ID_OPEN,
        HOME_ABOUT => ID_ABOUT,
        HOME_QUIT => ID_QUIT,
        id if id >= HOME_THEME_FIRST && ((id - HOME_THEME_FIRST) as usize) < Theme::ALL.len() => {
            ID_THEME_FIRST + (id - HOME_THEME_FIRST)
        }
        _ => return None,
    })
}

/// Settings as last read by a worker. The UI thread only ever reads this copy: device.json
/// lives in the roaming AppData folder, which company PCs often redirect to a network
/// share where a read can take seconds (or minutes when the server is unreachable).
pub(super) struct Prefs {
    pub(super) identity: config::Identity,
    /// Windows 11 classic context menu; `None` = not applicable (Windows 10) or unknown.
    classic: Option<bool>,
    refreshing: bool,
    /// A classic-menu change (with its "restart Explorer?" question) is in progress.
    classic_busy: bool,
    /// macOS "Open at login"; `None` = no such switch here.
    login: Option<bool>,
    /// Dark mode / high contrast, for the theme shown as current when none was chosen.
    look: SystemLook,
}

/// Serialises the workers' device.json reads/writes (and their cache updates). Never taken
/// by the UI thread.
pub(super) static CONFIG_IO: Mutex<()> = Mutex::new(());

/// What tray workers need to report back to the UI thread.
#[derive(Clone)]
pub(super) struct Ctx {
    pub(super) s: &'static Strings,
    pub(super) waker: Waker,
    pub(super) prefs: Arc<Mutex<Prefs>>,
    notices: Arc<Mutex<VecDeque<Notice>>>,
    trust: Trust,
    /// The trusted-devices list, read by a worker, waiting to be shown by the UI thread.
    trusted: Arc<Mutex<Option<Vec<TrustedDevice>>>>,
    /// Links and messages (spec §8).
    link: Arc<LinkCtx>,
    home: Arc<Mutex<HomeState>>,
}

impl Ctx {
    /// Error balloon (shown by the UI thread on the next `Wake`), also logged.
    pub(super) fn notify_error(&self, title: &str, text: &str) {
        diag::log(format!("error: {title}: {text}"));
        lock(&self.notices).push_back(Notice {
            title: title.to_owned(),
            text: display_text(text, SHOW_TEXT_MAX),
            error: true,
            action: BalloonAction::Nothing,
        });
        self.waker.wake();
    }

    /// Re-reads device.json and the classic-menu switch in the background (each menu open,
    /// so `hoppy music on|off` is picked up). At most one refresh at a time.
    fn refresh_prefs(&self) {
        {
            let mut p = lock(&self.prefs);
            if p.refreshing {
                return;
            }
            p.refreshing = true;
        }
        let ctx = self.clone();
        thread::spawn(move || {
            let started = Instant::now();
            let classic = platform::classic_menu();
            let login = platform::login_item();
            let look = platform::system_look();
            let io = lock(&CONFIG_IO);
            let identity = config::load_or_create();
            let mut p = lock(&ctx.prefs);
            match identity {
                Ok(identity) => p.identity = identity,
                Err(e) => diag::log(format!("settings: reading device.json failed: {e:#}")),
            }
            if !p.classic_busy {
                p.classic = classic; // else `set_classic` reports the new state itself
            }
            p.login = login;
            p.look = look;
            p.refreshing = false;
            drop((p, io));
            if !ui::NATIVE_POPUPS {
                ctx.waker.wake(); // rebuild the persistent tray menu
            }
            let took = started.elapsed();
            if took >= diag::SLOW_HANDLER {
                diag::log(format!("settings: refresh took {} ms", took.as_millis()));
            }
        });
    }

    /// Runs a device.json change on a worker; its result becomes the cached identity.
    pub(super) fn config_job(
        &self,
        what: &'static str,
        job: impl FnOnce() -> Result<config::Identity> + Send + 'static,
    ) {
        let ctx = self.clone();
        thread::spawn(move || {
            let io = lock(&CONFIG_IO);
            match job() {
                Ok(identity) => lock(&ctx.prefs).identity = identity,
                Err(e) => {
                    drop(io);
                    ctx.notify_error("Hoppy", &format!("{what}: {e:#}"));
                }
            }
        });
    }

    fn set_music(&self, on: bool) {
        lock(&self.prefs).identity.music = on;
        self.config_job("music", move || config::set_music(on));
    }

    /// Tray "Theme" submenu: the send window's look from now on (device.json `theme`).
    fn set_theme(&self, theme: Theme) {
        lock(&self.prefs).identity.theme = theme.id().to_owned();
        diag::log(format!("theme: {}", theme.id()));
        self.config_job("theme", move || config::set_theme(theme.id()));
    }

    /// Turns the classic context menu on/off, then offers to restart Explorer (worker:
    /// registry writes, a Yes/No dialog and taskkill must not block the tray).
    fn set_classic(&self, on: bool) {
        {
            let mut p = lock(&self.prefs);
            if p.classic_busy {
                return;
            }
            p.classic_busy = true;
            p.classic = Some(on);
        }
        let ctx = self.clone();
        thread::spawn(move || {
            let result = platform::set_classic_menu(on);
            lock(&ctx.prefs).classic = platform::classic_menu();
            match result {
                Ok(true) => {
                    if ask_restart_explorer(ctx.s)
                        && let Err(e) = platform::restart_explorer()
                    {
                        ctx.notify_error(ctx.s.classic_failed, &format!("{e:#}"));
                    }
                }
                Ok(false) => {}
                Err(e) => ctx.notify_error(ctx.s.classic_failed, &format!("{e:#}")),
            }
            lock(&ctx.prefs).classic_busy = false;
        });
    }

    /// Turns "Open at login" on/off (worker: launchd/ServiceManagement calls), then
    /// re-reads the real state for the menu.
    fn set_login(&self, on: bool) {
        lock(&self.prefs).login = Some(on);
        let ctx = self.clone();
        thread::spawn(move || {
            let result = platform::set_login_item(on);
            lock(&ctx.prefs).login = platform::login_item();
            if let Err(e) = result {
                ctx.notify_error(ctx.s.login_failed, &format!("{e:#}"));
            }
        });
    }

    fn notify(&self, notice: Notice) {
        lock(&self.notices).push_back(notice);
        self.waker.wake();
    }

    /// device.json changed outside the tray (the control channel's `settings_set`: theme,
    /// sound): re-read it on a worker, republish the menu, and redraw the home window if it
    /// is open, so the change shows at once.
    pub(super) fn settings_changed(&self) {
        let ctx = self.clone();
        thread::spawn(move || {
            let io = lock(&CONFIG_IO);
            match config::load_or_create() {
                Ok(identity) => lock(&ctx.prefs).identity = identity,
                Err(e) => diag::log(format!("settings: reading device.json failed: {e:#}")),
            }
            drop(io);
            ctx.waker.wake();
            let home_open = lock(&ctx.home).live.is_some();
            if home_open {
                ctx.show_home();
            }
        });
    }

    /// The home window (Linux; worker): device name, "Ready to receive", the menu's main
    /// entries as buttons, the theme, and how to get the panel icon when there is none. A
    /// window already open is replaced (so it comes to the front). Without the webview: the
    /// "already running" notification.
    pub(super) fn show_home(&self) {
        let ctx = self.clone();
        thread::spawn(move || {
            let panel = platform::panel_missing();
            let page = {
                let p = lock(&ctx.prefs);
                pages::HomePage {
                    name: display_name(&p.identity.name),
                    theme: theme::effective(&p.identity.theme, p.look).id().to_owned(),
                    links: (ctx.link.links.load(Ordering::SeqCst)
                        + ctx.link.auto_devices.load(Ordering::SeqCst))
                        as u32,
                    messages: ctx.link.messages.load(Ordering::SeqCst) as u32,
                    unread: ctx.link.unread.load(Ordering::SeqCst) as u32,
                    panel,
                }
            };
            let live = DialogLive::new();
            let me = {
                let mut h = lock(&ctx.home);
                if let Some((_, old)) = h.live.take() {
                    old.close();
                }
                h.next += 1;
                h.live = Some((h.next, live.clone()));
                h.next
            };
            diag::log(format!("home: window (panel icon: {})", panel.is_none()));
            let shown = host::show_home(&page, &live, |id| {
                lock(&ctx.home).picks.push_back(id);
                ctx.waker.wake();
            });
            {
                let mut h = lock(&ctx.home);
                if h.live.as_ref().is_some_and(|(n, _)| *n == me) {
                    h.live = None;
                }
            }
            if !shown {
                ctx.notify(Notice {
                    title: "Hoppy".to_owned(),
                    text: ctx.s.already_running.to_owned(),
                    error: false,
                    action: BalloonAction::Nothing,
                });
            }
        });
    }

    /// Tray start (Linux): no panel icon host → the one-time notification on how to get one
    /// (click = the home window). `wait`: give the host time to appear first (GNOME loads
    /// its extensions after the autostart apps).
    fn check_panel(&self, wait: Duration) {
        let ctx = self.clone();
        thread::spawn(move || {
            thread::sleep(wait);
            let Some(hint) = platform::panel_missing() else {
                return;
            };
            diag::log(format!("tray: no panel icon host ({hint:?})"));
            if lock(&ctx.prefs).identity.panel_hint {
                return;
            }
            let t = pages::texts(ctx.s.italian);
            ctx.notify(Notice {
                title: t.panel_note_title.to_owned(),
                text: match hint {
                    platform::PanelHint::Gnome => t.home_hint_gnome,
                    platform::PanelHint::Other => t.home_hint_other,
                }
                .to_owned(),
                error: false,
                action: BalloonAction::Home,
            });
            ctx.config_job("panel hint", config::set_panel_hint_shown);
        });
    }

    /// "Trusted devices…": reads the list on a worker (trust.json) and shows it as a themed
    /// list there ("Forget…" → `confirm_forget`); without the webview (or with nothing to
    /// list) the UI thread shows the native menu / balloon (`TrayEvent::Wake`).
    fn load_trusted(&self) {
        let ctx = self.clone();
        thread::spawn(move || {
            let list = trusted_devices(ctx.s, &ctx.trust.snapshot());
            if !list.is_empty() {
                match host::pick_trusted(&list) {
                    Ok(Some(i)) => {
                        ctx.confirm_forget(list[i].clone());
                        return;
                    }
                    Ok(None) => return,
                    Err(()) => {}
                }
            }
            *lock(&ctx.trusted) = Some(list);
            ctx.waker.wake();
        });
    }

    /// "Forget X?" and the forgetting itself, on a worker.
    fn confirm_forget(&self, device: TrustedDevice) {
        let ctx = self.clone();
        thread::spawn(move || {
            let answer = host::show_dialog(&forget_dialog(ctx.s, &device.name), &DialogLive::new());
            if answer == Some(BTN_FORGET) {
                // A forgotten device is asked again for its messages too.
                ctx.link.links_state().message_trust.revoke(&device.id);
                ctx.link.refresh();
                ctx.notify(forget_device(ctx.s, &ctx.trust, &device.id, &device.name));
            }
        });
    }

    /// "About…": the About dialog on a worker (one at a time); its buttons check for
    /// updates (answered by a balloon), open the project page or open the log.
    fn show_about(&self, mode: UpdateMode, updates: &Arc<Mutex<Updates>>) {
        let (ctx, updates) = (self.clone(), Arc::clone(updates));
        thread::spawn(move || {
            let Some(_open) = DialogGuard::try_take(&ABOUT_OPEN) else {
                return;
            };
            match host::show_about(ctx.s, update::CURRENT_VERSION, mode == UpdateMode::Off) {
                Some(BTN_CHECK_UPDATES) if mode != UpdateMode::Off => {
                    request_update_check(&updates, &ctx.waker, update::Trigger::Manual);
                }
                Some(BTN_GITHUB) => {
                    if !ui::open_url(REPO_URL) {
                        diag::log("about: opening the project page failed");
                    }
                }
                Some(BTN_DIAGNOSTICS) => ctx.open_log(mode),
                Some(BTN_LEGAL) => open_legal_page(ctx.s, legal::Doc::Terms),
                _ => {}
            }
        });
    }

    /// Writes a summary line, then opens the log in Notepad (TextEdit on macOS, the default
    /// editor on Linux).
    fn open_log(&self, mode: UpdateMode) {
        let (music, classic) = {
            let p = lock(&self.prefs);
            (p.identity.music, p.classic)
        };
        diag::log(format!(
            "about: Hoppy {}, updates={}, music={music}, classic_menu={classic:?}",
            update::CURRENT_VERSION,
            match mode {
                UpdateMode::Off => "off",
                UpdateMode::Setup => "setup",
                UpdateMode::Portal => "portable",
            }
        ));
        let ctx = self.clone();
        thread::spawn(move || {
            diag::flush(Duration::from_secs(2));
            let opened = match diag::log_path() {
                Some(path) => log_viewer()
                    .arg(path)
                    .spawn()
                    .map(|_| ())
                    .map_err(anyhow::Error::from),
                None => Err(anyhow::anyhow!("LOCALAPPDATA is not set")),
            };
            if let Err(e) = opened {
                ctx.notify_error(ctx.s.about_failed, &format!("{e:#}"));
            }
        });
    }

    /// "Link to a device…" (worker): pick a device that can link (skipped when there is
    /// only one), choose directions and AI messages (defaults: both ways, AI asks), open
    /// the link; the 4-emoji code is shown while the other user decides (New/Known
    /// devices), the result is a balloon.
    fn link_to_device(&self) {
        let ctx = self.clone();
        thread::spawn(move || {
            let lc = Arc::clone(&ctx.link);
            let Some(_busy) = DialogGuard::try_take(&lc.opening) else {
                return;
            };
            let peers = lc.linkable_peers();
            if peers.is_empty() {
                let view = DialogView {
                    title: ctx.s.link_none_title.to_owned(),
                    text: ctx.s.link_none_text.to_owned(),
                    buttons: vec![(BTN_CLOSE, ctx.s.close.to_owned())],
                    ..Default::default()
                };
                host::show_dialog(&view, &DialogLive::new());
                return;
            }
            let store = ctx.trust.snapshot();
            let linked: Vec<String> = lc.table().list().into_iter().map(|l| l.peer_id).collect();
            let verified = |p: &Peer| store.peers.get(&p.device.id).is_some_and(|e| e.verified);
            let peer = if peers.len() == 1 {
                peers[0].clone()
            } else {
                let rows: Vec<DeviceRow> = peers
                    .iter()
                    .map(|p| DeviceRow::new(&p.device, verified(p), linked.contains(&p.device.id)))
                    .collect();
                match host::pick_device(&rows) {
                    Some(i) => peers[i].clone(),
                    None => return,
                }
            };
            let trust = store.peers.get(&peer.device.id).map(|e| {
                if e.verified {
                    TrustState::Verified
                } else {
                    TrustState::Known
                }
            });
            let Some(options) = host::choose_link_options(&LinkOpen::new(&peer.device, trust))
            else {
                return;
            };
            let terms = LinkTerms {
                files: dir_of(options.way),
                messages: dir_of(options.msg),
                ai: ai_of(options.ai),
            };
            ctx.open_link_now(&peer, terms);
        });
    }

    /// Opens the link (this worker blocks until the other user answers).
    fn open_link_now(&self, peer: &Peer, terms: LinkTerms) {
        let s = self.s;
        let lc = &self.link;
        let name = display_name(&peer.device.name);
        let live = DialogLive::new();
        let mut code_shown = false;
        diag::log(format!(
            "links: opening (files {}, messages {}, ai {})",
            terms.files.as_str(),
            terms.messages.as_str(),
            terms.ai.as_str()
        ));
        let (files, msg, ai) = (terms.files, terms.messages, terms.ai);
        let d = Some(&*lc.discovery);
        let result = open_link_split(peer, &lc.local, d, files, msg, ai, &mut |p| {
            let Progress::Session(session) = p else {
                return;
            };
            if code_shown {
                return;
            }
            let (Some(mut view), Some(key)) = (code_dialog(s, &name, &session), session.peer)
            else {
                return;
            };
            code_shown = true;
            view.text = fill(
                s.link_code_text,
                &[("name", &name), ("state", state_word(s, session.trust))],
            );
            let (ctx, live) = (self.clone(), live.clone());
            thread::spawn(move || {
                if host::show_dialog(&view, &live) == Some(BTN_MATCH) {
                    ctx.notify(mark_verified(ctx.s, &ctx.trust, &key));
                }
            });
        });
        live.close();
        lc.refresh();
        match result {
            Ok(LinkOpenOutcome::Opened(link)) => {
                diag::log("links: opened");
                self.notify(link_opened_notice(s, &link));
            }
            Ok(LinkOpenOutcome::Declined(_)) => {
                diag::log("links: declined");
                self.notify(Notice {
                    title: fill(s.link_declined, &[("name", &name)]),
                    text: String::new(),
                    error: false,
                    action: BalloonAction::Nothing,
                });
            }
            Err(Error::KeyChanged(_)) => {
                diag::log("links: key changed");
                if let Some(_open) = DialogGuard::try_take(&WARNING_OPEN) {
                    warn_key_changed(
                        s,
                        &self.trust,
                        &peer.device.id,
                        &name,
                        &self.notices,
                        &self.waker,
                    );
                }
            }
            Err(Error::Unreachable(_)) => {
                self.notify_error(
                    &fill(s.unreachable_title, &[("name", &name)]),
                    s.unreachable_text,
                );
            }
            Err(e) => {
                diag::log(format!("links: open failed: {}", diag::error_kind(&e)));
                self.notify_error(&fill(s.link_failed, &[("name", &name)]), &e.to_string());
            }
        }
    }

    /// "Active links (N)…" (worker): the list with "Unlink" per row (each close on its own
    /// worker, so the window stays responsive).
    fn show_links(&self) {
        let ctx = self.clone();
        thread::spawn(move || {
            let lc = Arc::clone(&ctx.link);
            let Some(_open) = DialogGuard::try_take(&lc.listing) else {
                return;
            };
            let (list, devices, rows) = lc.active_rows();
            if rows.is_empty() {
                lc.refresh();
                ctx.waker.wake();
                return;
            }
            host::show_links(&rows, |i| {
                if let Some(link) = list.get(i).cloned() {
                    let ctx = ctx.clone();
                    thread::spawn(move || {
                        ctx.link.close(&link);
                        ctx.link.refresh();
                        ctx.waker.wake();
                    });
                } else if let Some((id, _)) = devices.get(i - list.len()) {
                    // "Ask again": messages from it ask again (memory only, nothing sent).
                    lc.links_state().message_trust.revoke(id);
                    diag::log("links: messages from a device ask again");
                    lc.refresh();
                    ctx.waker.wake();
                }
            });
        });
    }

    /// "Messages (N)…" / a message balloon (worker): the unread messages one after the
    /// other (else the latest), or message `seq`; each with Copy.
    fn show_messages(&self, seq: Option<u64>) {
        let ctx = self.clone();
        thread::spawn(move || {
            let lc = Arc::clone(&ctx.link);
            let Some(_open) = DialogGuard::try_take(&lc.reading) else {
                return;
            };
            let inbox = lc.inbox();
            // Messages only (no files notes); reading never takes them (spec §8.5).
            let messages = |after: u64| -> Vec<InboxEntry> {
                inbox
                    .since(after)
                    .into_iter()
                    .filter(InboxEntry::is_message)
                    .collect()
            };
            let entries: Vec<InboxEntry> = match seq {
                Some(seq) => messages(seq.saturating_sub(1))
                    .into_iter()
                    .filter(|e| e.seq == seq)
                    .collect(),
                None => {
                    let unread = messages(lc.seen.load(Ordering::SeqCst));
                    if unread.is_empty() {
                        messages(0).into_iter().last().into_iter().collect()
                    } else {
                        unread.into_iter().take(MESSAGES_PER_CLICK).collect()
                    }
                }
            };
            for e in entries {
                let Some(kind) = e.kind.text_kind() else {
                    continue;
                };
                lc.mark_seen(e.seq);
                lc.refresh();
                ctx.waker.wake();
                host::show_message(
                    &MessagePage::new(&e.from_name, kind_of(kind), &e.text, false)
                        .on_channel(&e.channel),
                );
            }
        });
    }

    /// "Connect an AI…" (worker): the AI apps found on this computer as checkboxes (all
    /// ticked; those with Hoppy already marked), `claude_setup::install` for the ticked ones,
    /// then a themed summary (with the first failure's text to paste, Copy). None found:
    /// Claude Code's `claude mcp add` (or the command to paste, with Copy).
    fn connect_ai(&self) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let s = self.s;
        thread::spawn(move || {
            let Some(_busy) = DialogGuard::try_take(&BUSY) else {
                return;
            };
            let found = claude_setup::detect_clients();
            if found.is_empty() {
                diag::log("ai setup: no AI app found, trying Claude Code");
                connect_claude_code(s);
                return;
            }
            let rows: Vec<pages::AiClientRow> = found
                .iter()
                .map(|d| pages::AiClientRow {
                    label: d.client.label().to_owned(),
                    linked: d.has_hoppy,
                })
                .collect();
            let Some(picked) = host::pick_ai_clients(&rows) else {
                return;
            };
            let clients: Vec<claude_setup::Client> = picked
                .iter()
                .filter_map(|&i| found.get(i).map(|d| d.client))
                .collect();
            let outcomes = claude_setup::install(&clients);
            // Ids and results only: the lines hold local paths.
            diag::log(format!(
                "ai setup: {}",
                outcomes
                    .iter()
                    .map(|o| format!("{} {}", o.client.id(), if o.ok() { "ok" } else { "failed" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            let hoppy = claude_setup::hoppy_cli_path().ok();
            let results: Vec<AiResult> = outcomes
                .iter()
                .map(|o| AiResult::of(s, o, hoppy.as_deref()))
                .collect();
            host::show_page(&ai_setup_page(s, &results));
        });
    }
}

/// "Connect an AI…" with no AI app found: `claude mcp add` for this user, then a themed
/// notice (or the command to paste, with Copy). Worker threads only.
fn connect_claude_code(s: &'static Strings) {
    match claude_setup::setup_claude_code() {
        Ok(setup) => {
            diag::log(format!(
                "claude: {}",
                match &setup {
                    Setup::Added { .. } => "registered",
                    Setup::NoClaude { .. } => "claude not found",
                    Setup::Failed { .. } => "claude mcp add failed",
                }
            ));
            host::show_page(&claude_setup_page(s, &setup));
        }
        Err(e) => {
            diag::log(format!("claude: {}", diag::error_chain(&e)));
            host::show_error(s.claude_title, &display_text(&format!("{e:#}"), 2000));
        }
    }
}

/// The program that shows the diagnostic log (the path is appended).
pub(super) fn log_viewer() -> Command {
    if cfg!(windows) {
        Command::new("notepad.exe")
    } else if cfg!(target_os = "macos") {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-t"); // the default text editor
        open
    } else {
        Command::new("xdg-open")
    }
}

/// Opens a folder/URL on a worker (ShellExecute can block on a slow network folder).
pub(super) fn open_dir(dir: &std::path::Path) {
    let dir = dir.to_path_buf();
    thread::spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        if !ui::open_folder(&dir) {
            diag::log("opening the received folder failed");
        }
    });
}

pub(super) fn open_url(url: &'static str) {
    thread::spawn(move || {
        if !ui::open_url(url) {
            diag::log(format!("opening {url} failed"));
        }
    });
}

/// Short name of an event for the UI timing log.
pub(super) fn event_name(event: &TrayEvent) -> &'static str {
    match event {
        TrayEvent::Click(_) => "click",
        TrayEvent::BalloonClick => "balloon click",
        TrayEvent::Wake => "wake",
        TrayEvent::Reopen => "reopen",
        TrayEvent::Timer(_) => "timer",
        TrayEvent::Menu(_) => "menu",
        TrayEvent::MenuOpening => "menu opening",
    }
}

/// What the tray menu shows besides the fixed entries.
pub(super) struct TrayMenu {
    /// (clickable, text) of the update entry.
    update: Option<(bool, String)>,
    firewall: Option<&'static str>,
    music: bool,
    classic: Option<bool>,
    login: Option<bool>,
    /// The "Theme" submenu, the theme in use checked.
    themes: Vec<MenuItem<'static>>,
    /// "Active links (N)…" while links are open.
    links: Option<String>,
    /// "Messages (N)…" / "New messages (N)…" while the inbox has messages.
    messages: Option<String>,
}

impl TrayMenu {
    /// The link entries' texts from the counts (`LinkCtx`).
    fn link_texts(
        s: &Strings,
        links: usize,
        messages: usize,
        unread: usize,
    ) -> (Option<String>, Option<String>) {
        let links = (links > 0).then(|| fill(s.menu_links, &[("n", &links.to_string())]));
        let messages = match (messages, unread) {
            (0, _) => None,
            (_, 0) => Some(fill(s.menu_messages, &[("n", &messages.to_string())])),
            (_, u) => Some(fill(s.menu_messages_new, &[("n", &u.to_string())])),
        };
        (links, messages)
    }
}

/// The "Theme" submenu entries (`ID_THEME_FIRST + index`), `current` checked.
pub(super) fn theme_items(current: Theme) -> Vec<MenuItem<'static>> {
    Theme::ALL
        .iter()
        .zip(ID_THEME_FIRST..)
        .map(|(&t, id)| MenuItem::Check(id, t.label(), t == current))
        .collect()
}

/// The theme of a "Theme" submenu id.
pub(super) fn theme_of_id(id: u32) -> Option<Theme> {
    let index = usize::try_from(id.checked_sub(ID_THEME_FIRST)?).ok()?;
    Theme::ALL.get(index).copied()
}

impl TrayMenu {
    fn items<'a>(&'a self, s: &'a Strings, header: &'a str) -> Vec<MenuItem<'a>> {
        let mut items = Vec::new();
        if let Some((clickable, text)) = &self.update {
            items.push(if *clickable {
                MenuItem::Bold(ID_UPDATE, text)
            } else {
                MenuItem::Label(text)
            });
            items.push(MenuItem::Separator);
        }
        items.extend([
            MenuItem::Label(header),
            MenuItem::Action(ID_SEND, s.menu_send),
            MenuItem::Action(ID_SEND_TEXT, s.menu_send_text),
            MenuItem::Action(ID_LINK, s.menu_link),
        ]);
        if let Some(text) = &self.links {
            items.push(MenuItem::Action(ID_LINKS, text));
        }
        if let Some(text) = &self.messages {
            items.push(MenuItem::Action(ID_MESSAGES, text));
        }
        items.extend([
            MenuItem::Action(ID_OPEN, s.menu_open),
            MenuItem::Check(ID_MUSIC, s.menu_music, self.music),
            MenuItem::Sub(s.menu_theme, &self.themes),
        ]);
        if let Some(on) = self.classic {
            items.push(MenuItem::Check(ID_CLASSIC, s.menu_classic, on));
        }
        if let Some(on) = self.login {
            items.push(MenuItem::Check(ID_LOGIN, s.menu_login, on));
        }
        if let Some(text) = self.firewall {
            items.push(MenuItem::Action(ID_FIREWALL, text));
        }
        items.extend([
            MenuItem::Separator,
            MenuItem::Action(ID_AI, s.menu_ai),
            MenuItem::Action(ID_TRUSTED, s.menu_trusted),
            MenuItem::Action(ID_ABOUT, s.menu_about),
            MenuItem::Action(ID_QUIT, s.menu_quit),
        ]);
        items
    }
}

/// `opened_by_user`: started from the app launcher (`hoppyw open`), not at login.
pub(super) fn tray_mode(s: &'static Strings, opened_by_user: bool) -> Result<()> {
    let Some(_instance) = ui::single_instance(INSTANCE_MUTEX) else {
        diag::log("tray: already running, asking it to show itself");
        ui::signal_existing(TRAY_WINDOW);
        return Ok(());
    };
    // Before the icon exists, so nothing is waiting on the UI thread yet.
    let mut identity = config::load_or_create()?;
    // The terms first: nothing is announced or received before they are accepted.
    if let Some(need) = legal::needed(identity.legal.as_ref(), legal::bundled()) {
        if !legal_gate_tray(s, need) {
            diag::log("legal: not accepted, quitting");
            return Ok(());
        }
        identity = config::load_or_create()?;
    }
    // Links and messages (spec §8) live in this process only: they end when it exits.
    let local = config::local(&identity)?.with_links(Links::new());
    let trust_warning = local.trust.take_warning();
    if let Some(w) = &trust_warning {
        diag::log(format!("trust: {w}"));
    }
    let me = local.device.clone();
    let dir = default_receive_dir()?;
    let listener = bind_receiver(TRANSFER_PORT)?;
    let discovery = Arc::new(start_discovery_links(
        &me,
        listener.local_addr()?.port(),
        &[],
        DISCOVERY_PORT,
        true,
    )?);
    // Known devices stay listed through an id flood (spec §2 rule 7).
    discovery.set_protected(local.known_peers());

    let tray = Tray::new(TRAY_WINDOW, &fill(s.tip_ready, &[("name", &me.name)]))?;
    let notices = Arc::new(Mutex::new(VecDeque::new()));
    let link = Arc::new(LinkCtx::new(local.clone(), Arc::clone(&discovery)));
    {
        let table = link.table();
        table.watch(&discovery); // 60 s idle + bye end links (spec §8.4)
        let (notices, waker) = (Arc::clone(&notices), tray.waker());
        table.on_end(Arc::new(move |l: &Link, why| {
            diag::log(format!("links: one ended ({why:?})"));
            if let Some(n) = link_end_notice(s, l, why) {
                lock(&notices).push_back(n);
            }
            waker.wake(); // the counts are re-read by the poller below
        }));
    }
    {
        // Counts for the menu/tooltip; `list()` also ends idle links.
        let (link, waker) = (Arc::clone(&link), tray.waker());
        thread::spawn(move || {
            loop {
                if link.refresh() {
                    waker.wake();
                }
                thread::sleep(LINK_POLL);
            }
        });
    }
    let ctx = Ctx {
        s,
        waker: tray.waker(),
        prefs: Arc::new(Mutex::new(Prefs {
            identity,
            classic: None,
            refreshing: false,
            classic_busy: false,
            login: None,
            look: SystemLook::default(),
        })),
        notices: Arc::clone(&notices),
        trust: local.trust.clone(),
        trusted: Arc::new(Mutex::new(None)),
        link: Arc::clone(&link),
        home: Arc::new(Mutex::new(HomeState::default())),
    };
    ctx.refresh_prefs(); // classic-menu state
    // Linux: opened from the apps → the home window; at login → only a hint when the panel
    // cannot show the icon.
    if platform::REOPEN_OPENS_HOME {
        if opened_by_user {
            ctx.show_home();
        }
        ctx.check_panel(if opened_by_user {
            Duration::from_secs(3)
        } else {
            PANEL_WAIT
        });
    }
    if let Some(w) = trust_warning {
        // e.g. a damaged trust.json was set aside: every device looks new again.
        ctx.notify_error(
            &fill(
                s.trust_problem,
                &[("error", &display_text(&w, SHOW_TEXT_MAX))],
            ),
            "",
        );
    }
    let asking = Arc::new(AtomicBool::new(false));
    let updates = Arc::new(Mutex::new(Updates::default()));
    let handler = Arc::new(GuiReceiver {
        s,
        waker: tray.waker(),
        notices: Arc::clone(&notices),
        local: local.clone(),
        names: Mutex::new(HashMap::new()),
        asking: Arc::clone(&asking),
        last_aborts: Mutex::new(None),
        link: Arc::clone(&link),
        accepted_text: Mutex::new(None),
    });
    // `hoppy link|msg` and `hoppy mcp` talk to this process (ADR 0012 §4); dropping the
    // guard (at return) deletes control.json.
    let control_ui = Arc::new(GuiControlUi {
        s,
        waker: tray.waker(),
        notices: Arc::clone(&notices),
        link: Arc::clone(&link),
        asking,
        updates: Arc::clone(&updates),
        ctx: ctx.clone(),
    });
    let _control = control::start_for(Arc::clone(&discovery), local.clone(), control_ui)
        .map_err(|e| diag::log(format!("control channel: {e}")))
        .ok();
    // Same folder and handler for both paths, so `GuiReceiver::asking` covers callbacks too.
    accept_callbacks(&discovery, dir.clone(), local.clone(), handler.clone());
    let serve_dir = dir.clone();
    thread::spawn(move || serve(listener, serve_dir, local, handler));

    let mode = update_mode();
    // Installers of earlier updates (their folder could not be removed while they ran), and
    // what an interrupted Mac update left next to the app.
    thread::spawn(|| {
        update::remove_stale_update_dirs(&std::env::temp_dir(), update::STALE_UPDATE_DIR);
        platform::remove_update_leftovers();
    });
    if mode != UpdateMode::Off {
        spawn_update_checker(&updates, tray.waker());
    }
    let fw = Arc::new(Mutex::new(FirewallState::default()));
    spawn_firewall_check(&fw, tray.waker());

    // Linux: right-click entries, launcher and autostart; macOS: services refresh and
    // "Open at login"; once per version (release builds only: a dev build must not point
    // the user's desktop at target/).
    if !cfg!(windows) && mode != UpdateMode::Off {
        ctx.config_job("desktop integration", platform::first_run_integration);
    }

    let mut tip_links = 0;
    let mut ready_tip = tip_text(s, &me.name, tip_links);
    let header = fill(s.menu_header, &[("name", &me.name)]);
    // The tray menu as of now; on Windows built at each click, on Linux kept up to date
    // after every event (`Tray::set_menu`).
    let menu = || {
        let (music, classic, login, current) = {
            let p = lock(&ctx.prefs);
            let current = theme::effective(&p.identity.theme, p.look);
            (p.identity.music, p.classic, p.login, current)
        };
        // The links window also lists the devices whose messages arrive without asking.
        let (links, messages) = TrayMenu::link_texts(
            s,
            link.links.load(Ordering::SeqCst) + link.auto_devices.load(Ordering::SeqCst),
            link.messages.load(Ordering::SeqCst),
            link.unread.load(Ordering::SeqCst),
        );
        TrayMenu {
            update: update_menu_text(s, &lock(&updates), mode),
            firewall: firewall_menu_text(s, &fw, &tray),
            music,
            classic,
            login,
            themes: theme_items(current),
            links,
            messages,
        }
    };
    // Runs a menu pick; false = quit. `shown`: the menu the user picked from (toggles flip
    // what they saw, not a value refreshed meanwhile).
    let on_pick = |id: u32, shown: &TrayMenu, h: &mut diag::Handler<'_>| -> bool {
        match id {
            ID_UPDATE => start_update(s, &updates, mode, tray.waker()),
            ID_SEND => match h.modal(|| tray.pick_files(s.pick_title)) {
                Ok(files) if files.is_empty() => {}
                Ok(files) => spawn_sender(&ctx, files),
                // A worker: the themed error is another process to wait for.
                Err(TooManyFiles) => {
                    thread::spawn(move || host::show_error("Hoppy", s.too_many_files));
                }
            },
            ID_SEND_TEXT => spawn_text_sender(&ctx),
            ID_OPEN => open_dir(&dir),
            ID_FIREWALL => match lock(&fw).verdict {
                Some(Verdict::PublicNetwork) => open_url(NETWORK_SETTINGS),
                _ => start_firewall_fix(&ctx, &fw),
            },
            ID_MUSIC => ctx.set_music(!shown.music),
            ID_CLASSIC => ctx.set_classic(!shown.classic.unwrap_or(false)),
            ID_LOGIN => ctx.set_login(!shown.login.unwrap_or(false)),
            ID_TRUSTED => ctx.load_trusted(),
            ID_LINK => ctx.link_to_device(),
            ID_LINKS => ctx.show_links(),
            ID_MESSAGES => ctx.show_messages(None),
            ID_AI => ctx.connect_ai(),
            ID_ABOUT => ctx.show_about(mode, &updates),
            ID_QUIT => return false,
            id => {
                if let Some(theme) = theme_of_id(id) {
                    ctx.set_theme(theme);
                }
            }
        }
        true
    };
    let mut balloon_action = BalloonAction::Nothing;
    let watch = diag::UiWatch::start();
    // Linux: the menu currently published (`Tray::set_menu`).
    let mut published = menu();
    if !ui::NATIVE_POPUPS {
        tray.set_menu(&published.items(s, &header));
    }
    while let Some(event) = tray.next_event() {
        let mut h = watch.handler(event_name(&event));
        match event {
            TrayEvent::Click(anchor) => {
                let current = menu();
                // For the next menu: `hoppy music on|off` may have changed it meanwhile,
                // and a new release may be out (throttled; shown at the next click).
                ctx.refresh_prefs();
                if mode != UpdateMode::Off {
                    request_update_check(&updates, &tray.waker(), update::Trigger::MenuOpened);
                }
                let items = current.items(s, &header);
                let picked = h.modal(|| tray.popup_menu(&items, true, anchor));
                if let Some(id) = picked
                    && !on_pick(id, &current, &mut h)
                {
                    break;
                }
            }
            TrayEvent::Menu(id) => {
                if !on_pick(id, &published, &mut h) {
                    break;
                }
            }
            TrayEvent::MenuOpening => {
                ctx.refresh_prefs();
                // Linux: a release found now is published by the `Wake` that follows.
                if mode != UpdateMode::Off {
                    request_update_check(&updates, &tray.waker(), update::Trigger::MenuOpened);
                }
            }
            TrayEvent::Wake => {
                loop {
                    // Pop first so the lock is not held during the UI call.
                    let next = lock(&notices).pop_front();
                    let Some(n) = next else { break };
                    // System sound on: this is the "files arrived" notification.
                    tray.balloon(&n.title, &n.text, n.error, true);
                    balloon_action = n.action;
                }
                if let Some(action) = firewall_wake(&tray, &ctx, &fw) {
                    balloon_action = action;
                }
                // "Hoppy · PC · 1 link" (not while an update shows its progress there).
                let links_now = link.links.load(Ordering::SeqCst);
                if links_now != tip_links {
                    tip_links = links_now;
                    ready_tip = tip_text(s, &me.name, tip_links);
                    let busy = {
                        let u = lock(&updates);
                        u.downloading.is_some() || u.installing.is_some()
                    };
                    if !busy {
                        tray.set_tip(&ready_tip);
                    }
                }
                let trusted = lock(&ctx.trusted).take();
                match trusted {
                    Some(list) if list.is_empty() => {
                        tray.balloon(s.trusted_none, s.trusted_none_text, false, true);
                        balloon_action = BalloonAction::Nothing;
                    }
                    Some(list) => {
                        if let Some(device) = h.modal(|| pick_trusted(&tray, s, &list)) {
                            ctx.confirm_forget(device);
                        }
                    }
                    None => {}
                }
                // Home window buttons: the menu entries they stand for.
                let picks: Vec<u32> = lock(&ctx.home).picks.drain(..).collect();
                if picks
                    .into_iter()
                    .filter_map(home_to_menu)
                    .any(|id| !on_pick(id, &published, &mut h))
                {
                    break;
                }
                let upd = update_wake(&tray, s, &updates, mode, &ready_tip);
                if let Some(action) = upd.balloon {
                    balloon_action = action;
                }
                if upd.restart {
                    match platform::relaunch_after_exit() {
                        Ok(()) => {
                            diag::log("update: installed, restarting");
                            break;
                        }
                        Err(e) => {
                            diag::log(format!("update: restart failed: {e:#}"));
                            let text = display_text(&format!("{e:#}"), SHOW_TEXT_MAX);
                            tray.set_tip(&ready_tip);
                            tray.balloon(s.update_failed, &text, true, true);
                            balloon_action = BalloonAction::Nothing;
                        }
                    }
                }
                if let Some(path) = upd.launch {
                    diag::log("update: starting the verified installer and exiting");
                    match Command::new(&path).args(update::INSTALLER_ARGS).spawn() {
                        // The installer stops running copies anyway; leave cleanly first
                        // (dropping `tray` removes the icon) and let it restart us.
                        Ok(_) => break,
                        Err(e) => {
                            diag::log(format!("update: starting the installer failed: {e}"));
                            let text = display_text(&e.to_string(), SHOW_TEXT_MAX);
                            tray.set_tip(&ready_tip);
                            tray.balloon(s.update_failed, &text, true, true);
                            balloon_action = BalloonAction::Nothing;
                        }
                    }
                }
            }
            TrayEvent::BalloonClick => match balloon_action {
                BalloonAction::OpenDir => open_dir(&dir),
                BalloonAction::Links => ctx.show_links(),
                BalloonAction::Message(seq) => ctx.show_messages(Some(seq)),
                BalloonAction::Update => start_update(s, &updates, mode, tray.waker()),
                BalloonAction::Portal => open_url(update::PORTAL_URL),
                BalloonAction::Firewall => start_firewall_fix(&ctx, &fw),
                BalloonAction::Network => open_url(NETWORK_SETTINGS),
                BalloonAction::Home => ctx.show_home(),
                BalloonAction::Nothing => {}
            },
            TrayEvent::Reopen if platform::REOPEN_OPENS_HOME => ctx.show_home(),
            TrayEvent::Reopen => tray.balloon("Hoppy", s.already_running, false, true),
            _ => {}
        }
        if !ui::NATIVE_POPUPS {
            published = menu();
            tray.set_menu(&published.items(s, &header));
        }
    }
    // Links end with the app (never persisted): tell the peers, then "bye" (the discovery
    // is shared with worker threads, so it is not dropped here). Then the locals drop in
    // reverse order: control.json is deleted, the tray icon goes.
    end_links_on_exit(&link);
    Ok(())
}

/// The trusted-devices menu (a list dialog on Linux): the device picked to forget.
pub(super) fn pick_trusted(
    tray: &Tray,
    s: &Strings,
    list: &[TrustedDevice],
) -> Option<TrustedDevice> {
    let mut items = vec![MenuItem::Label(s.trusted_header), MenuItem::Separator];
    for (i, device) in list.iter().enumerate() {
        let id = ID_TRUSTED_FIRST.checked_add(u32::try_from(i).ok()?)?;
        items.push(MenuItem::Action(id, &device.label));
    }
    let picked = tray.popup_menu(&items, false, None)?;
    let index = picked.checked_sub(ID_TRUSTED_FIRST)?;
    list.get(usize::try_from(index).ok()?).cloned()
}

/// Runs `hoppyw send FILE…` as a separate process (one tray icon per transfer), from a
/// worker: process creation can stall while antivirus software scans the exe.
pub(super) fn spawn_sender(ctx: &Ctx, files: Vec<PathBuf>) {
    let mut args = vec![OsString::from("send")];
    args.extend(files.into_iter().map(OsString::from));
    spawn_hoppyw(ctx, args);
}

/// "Send text…": `hoppyw send-text` (its own window and process, like a send).
pub(super) fn spawn_text_sender(ctx: &Ctx) {
    spawn_hoppyw(ctx, vec![OsString::from("send-text")]);
}

/// Runs this program with `args` on a worker and waits for it there.
fn spawn_hoppyw(ctx: &Ctx, args: Vec<OsString>) {
    let ctx = ctx.clone();
    thread::spawn(move || {
        let child = std::env::current_exe().and_then(|exe| Command::new(exe).args(&args).spawn());
        match child {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(e) => ctx.notify_error("Hoppy", &e.to_string()),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_buttons_are_menu_entries() {
        use crate::sendui::dialog::{HOME_QUIT, HOME_SEND, HOME_SEND_TEXT, HOME_THEME_FIRST};
        assert_eq!(home_to_menu(HOME_SEND), Some(ID_SEND));
        assert_eq!(home_to_menu(HOME_SEND_TEXT), Some(ID_SEND_TEXT));
        assert_eq!(home_to_menu(HOME_QUIT), Some(ID_QUIT));
        let last = HOME_THEME_FIRST + Theme::ALL.len() as u32 - 1;
        assert_eq!(
            home_to_menu(last).and_then(theme_of_id),
            Theme::ALL.last().copied()
        );
        assert_eq!(home_to_menu(last + 1), None);
        assert_eq!(home_to_menu(7), None);
    }

    #[test]
    fn a_separator_after_the_mode_is_dropped() {
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            strip_separator(args(&["send", "--", "--", "-x"])),
            args(&["send", "--", "-x"])
        );
        assert_eq!(strip_separator(args(&["open", "--"])), args(&["open"]));
        assert_eq!(strip_separator(args(&["send", "a"])), args(&["send", "a"]));
        assert_eq!(
            strip_separator(args(&["firewall", "--"])),
            args(&["firewall", "--"])
        );
    }

    #[test]
    fn about_dialog_and_menu() {
        let view = about_dialog(&IT, "0.8.0", false);
        assert_eq!(view.title, "Hoppy");
        assert_eq!(
            view.text,
            "Versione 0.8.0\ndi Marco Ricupero\n\nhttps://github.com/Marketto/hoppy\n\
             Note legali: Termini d'uso · Privacy · Licenze"
        );
        assert_eq!(view.default_id(), BTN_CLOSE);
        let labels: Vec<&str> = view.buttons.iter().map(|b| b.1.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Chiudi",
                "Controlla aggiornamenti",
                "Pagina GitHub",
                "Note legali…",
                "Diagnostica"
            ]
        );
        // Dev builds never check: no such button, and the version says so.
        let dev = about_dialog(&EN, "0.0.0-dev", true);
        assert!(
            dev.text
                .starts_with("Version 0.0.0-dev · development\nby Marco Ricupero")
        );
        let ids: Vec<u32> = dev.buttons.iter().map(|b| b.0).collect();
        assert_eq!(ids, [BTN_CLOSE, BTN_GITHUB, BTN_LEGAL, BTN_DIAGNOSTICS]);
        assert!(dev.text.ends_with("Legal: Terms · Privacy · Licences"));
        assert_eq!(dev.default_id(), BTN_CLOSE);

        // The menu has "About…" (no separate update entry) right before Quit.
        let menu = TrayMenu {
            update: None,
            firewall: None,
            music: true,
            classic: None,
            login: None,
            themes: theme_items(Theme::Night),
            links: None,
            messages: None,
        };
        let items = menu.items(&EN, "Hoppy");
        let tail: Vec<String> = items
            .iter()
            .rev()
            .take(2)
            .map(|i| format!("{i:?}"))
            .collect();
        assert_eq!(tail, ["Action(3, \"Quit\")", "Action(8, \"About…\")"]);
    }

    #[test]
    fn theme_submenu_checks_the_theme_in_use() {
        let menu = TrayMenu {
            update: None,
            firewall: None,
            music: true,
            classic: None,
            login: None,
            themes: theme_items(Theme::Yume),
            links: None,
            messages: None,
        };
        let items = menu.items(&IT, "Hoppy");
        let sub = items
            .iter()
            .find_map(|i| match i {
                MenuItem::Sub(label, sub) => Some((*label, *sub)),
                _ => None,
            })
            .expect("a Theme submenu");
        assert_eq!(sub.0, "Tema");
        let entries: Vec<(u32, &str, bool)> = sub
            .1
            .iter()
            .map(|i| match *i {
                MenuItem::Check(id, label, on) => (id, label, on),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries.iter().filter(|e| e.2).count(), 1);
        assert_eq!(entries[3], (ID_THEME_FIRST + 3, "Yume", true));
        for (id, label, _) in entries {
            assert_eq!(theme_of_id(id).map(Theme::label), Some(label));
        }
        // Ids around the range belong to other entries.
        assert_eq!(theme_of_id(ID_THEME_FIRST - 1), None);
        assert_eq!(theme_of_id(ID_THEME_FIRST + 5), None);
        assert_eq!(theme_of_id(ID_TRUSTED_FIRST), None);
        for id in [
            ID_SEND,
            ID_SEND_TEXT,
            ID_OPEN,
            ID_QUIT,
            ID_MUSIC,
            ID_UPDATE,
            ID_FIREWALL,
            ID_CLASSIC,
            ID_ABOUT,
            ID_LOGIN,
            ID_TRUSTED,
            ID_LINK,
            ID_LINKS,
            ID_MESSAGES,
            ID_AI,
        ] {
            assert_eq!(theme_of_id(id), None);
        }
    }

    #[test]
    fn link_menu_entries_and_tooltip() {
        // Nothing open: only "Link to a device…" and "Connect an AI…".
        let (links, messages) = TrayMenu::link_texts(&IT, 0, 0, 0);
        assert_eq!((links.as_deref(), messages.as_deref()), (None, None));
        let mut menu = TrayMenu {
            update: None,
            firewall: None,
            music: true,
            classic: None,
            login: None,
            themes: theme_items(Theme::Yume),
            links,
            messages,
        };
        let ids = |m: &TrayMenu| -> Vec<u32> {
            m.items(&IT, "Hoppy")
                .iter()
                .filter_map(|i| match *i {
                    MenuItem::Action(id, _) => Some(id),
                    _ => None,
                })
                .collect()
        };
        let plain = ids(&menu);
        assert!(plain.contains(&ID_LINK) && plain.contains(&ID_AI));
        assert!(!plain.contains(&ID_LINKS) && !plain.contains(&ID_MESSAGES));
        // Right after "Send files…" and "Send text…".
        assert_eq!(&plain[..3], [ID_SEND, ID_SEND_TEXT, ID_LINK]);
        (menu.links, menu.messages) = TrayMenu::link_texts(&IT, 2, 3, 0);
        assert_eq!(menu.links.as_deref(), Some("Collegamenti attivi (2)…"));
        assert_eq!(menu.messages.as_deref(), Some("Messaggi (3)…"));
        assert_eq!(
            &ids(&menu)[..5],
            [ID_SEND, ID_SEND_TEXT, ID_LINK, ID_LINKS, ID_MESSAGES]
        );
        let (_, unread) = TrayMenu::link_texts(&EN, 0, 3, 2);
        assert_eq!(unread.as_deref(), Some("New messages (2)…"));

        assert_eq!(tip_text(&IT, "PC", 0), "Hoppy · PC");
        assert_eq!(tip_text(&IT, "PC", 1), "Hoppy · PC · 1 collegamento");
        assert_eq!(tip_text(&EN, "PC", 3), "Hoppy · PC · 3 links");
    }
}
