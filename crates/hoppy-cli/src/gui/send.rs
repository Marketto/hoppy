//! "Send to → Hoppy": `hoppyw send` (themed send window, native fallback), and "Send
//! text…": `hoppyw send-text` (the same window, its text page first; `crate::textfile`).

use super::*;

/// The sender's only sound: the done jingle on delivery. Stops when dropped (before the
/// process exits).
pub(super) struct Jingle {
    enabled: bool,
    playing: bool,
}

impl Jingle {
    fn new(enabled: bool) -> Jingle {
        Jingle {
            enabled,
            playing: false,
        }
    }

    /// Plays the jingle unless muted. Returns whether it plays.
    fn play(&mut self) -> bool {
        if self.enabled {
            ui::play_done_jingle();
            self.playing = true;
        }
        self.enabled
    }
}

impl Drop for Jingle {
    fn drop(&mut self) {
        if self.playing {
            ui::stop_sound();
        }
    }
}

/// A device found by the search, with its menu label and window card (✓ / 🔒 / ⚠, read
/// from the trust store).
pub(super) struct Found {
    peer: Peer,
    label: String,
    card: DeviceCard,
}

#[derive(Default)]
pub(super) struct SendState {
    /// Found devices.
    peers: Option<Vec<Found>>,
    /// The receiver said yes (first `Progress::FileStarted`).
    accepted: bool,
    pct: Option<u64>,
    /// The direct connection failed; waiting for a callback (spec §6).
    fallback: bool,
    /// The session is set up (spec §7): what to show while waiting for "Accept".
    session: Option<SessionInfo>,
    outcome: Option<Result<SendOutcome, SendError>>,
    /// Balloons from workers (code window "They match", "Forget device").
    notices: VecDeque<Notice>,
    /// The key-change warning was closed: the process may exit now.
    warning_closed: bool,
    /// The open code window; the send worker closes it with the outcome (on macOS the UI
    /// loop waits while that window is up, so it cannot do it itself).
    code_window: Option<DialogLive>,
    /// Send window: "They match" / "Forget device" finished (ok, message).
    verify_result: Option<(bool, String)>,
    forget_result: Option<(bool, String)>,
}

/// Workers report to whichever UI drives the send: the tray loop (`ui::Waker`) or the
/// send window (`sendui::window::Waker`).
pub(super) trait Wake: Clone + Send + 'static {
    fn wake(&self);
}

impl Wake for Waker {
    fn wake(&self) {
        Waker::wake(self);
    }
}

impl Wake for sendui::window::Waker {
    fn wake(&self) {
        sendui::window::Waker::wake(self);
    }
}

pub(super) enum SendError {
    /// Neither direct nor callback reached the peer: show the firewall hint.
    Unreachable,
    /// The peer's key is not the remembered one: nothing was sent (spec §7.5).
    KeyChanged,
    Other(String),
}

pub(super) enum Phase {
    Searching,
    Sending(String),
    Done,
}

pub(super) const ID_RETRY: u32 = 1;
pub(super) const ID_CANCEL: u32 = 2;
pub(super) const ID_PEER: u32 = 100;

pub(super) fn send_mode(s: &'static Strings, files: Vec<PathBuf>) -> Result<()> {
    let files = if files.is_empty() {
        // Desktop shortcut double-clicked (dropping files on it passes them as arguments).
        match ui::pick_files_unowned(s.pick_title) {
            Ok(files) if files.is_empty() => return Ok(()),
            Ok(files) => files,
            Err(TooManyFiles) => bail!("{}", s.too_many_files),
        }
    } else {
        // "Send with Hoppy" on several files: one process per file, merged here.
        match platform::gather_send_files(files) {
            Ok(Some(files)) => files,
            Ok(None) => return Ok(()), // handed to the first instance
            Err(TooManyFiles) => bail!("{}", s.too_many_files),
        }
    };
    if files.is_empty() {
        bail!("{}", s.no_files);
    }
    if let Some(f) = files.iter().find(|f| !f.is_file()) {
        bail!(
            "{}",
            fill(s.not_a_file, &[("path", &f.display().to_string())])
        );
    }
    let total: u64 = files
        .iter()
        .filter_map(|f| f.metadata().ok())
        .map(|m| m.len())
        .sum();
    let identity = config::load_or_create()?;
    let local = config::local(&identity)?;
    // Not accepted yet (or a newer version): the legal screen comes first, and discovery
    // starts only after it (nothing is announced before).
    let need = legal::needed(identity.legal.as_ref(), legal::bundled());
    diag::log(format!(
        "send: {} file(s), {}{}",
        files.len(),
        human(total),
        if need.is_some() { ", terms first" } else { "" }
    ));
    let theme = window_theme(&identity);
    // macOS: the file picker (no files given) already started AppKit, and tao must be
    // first; the native panel then.
    let window = if ui::send_window_possible() {
        send_window(s, &files, total, &identity, &local, theme, need, None)
    } else {
        Err(sendui::window::Unavailable("AppKit already started".into()))
    };
    match window {
        Ok(result) => result,
        Err(e) => {
            diag::log(format!("send: window unavailable ({e}); native picker"));
            if let Some(need) = need
                && !legal_native(s, need)
            {
                diag::log("legal: not accepted, nothing sent");
                return Ok(());
            }
            let discovery = Arc::new(start_discovery(&local.device, 0, &[])?);
            discovery.set_protected(local.known_peers());
            send_native(s, files, total, &identity, &local, &discovery)
        }
    }
}

/// `hoppyw send-text` ("Send text…" in the tray menu and the home window): the send window
/// opens on its text page (file name + text); "Next" writes the text to a private temporary
/// file (`textfile::TextFile`, deleted when this returns, whatever happened) and the usual
/// flow sends it. Without the window: a native prompt where there is one (Linux), else a
/// clear message.
pub(super) fn send_text_mode(s: &'static Strings) -> Result<()> {
    let identity = config::load_or_create()?;
    let local = config::local(&identity)?;
    let need = legal::needed(identity.legal.as_ref(), legal::bundled());
    let default = textfile::default_name(s.italian, &textfile::stamp_now());
    diag::log(format!(
        "send text: start{}",
        if need.is_some() { ", terms first" } else { "" }
    ));
    let theme = window_theme(&identity);
    let window = if ui::send_window_possible() {
        send_window(s, &[], 0, &identity, &local, theme, need, Some(&default))
    } else {
        Err(sendui::window::Unavailable("AppKit already started".into()))
    };
    let e = match window {
        Ok(result) => return result,
        Err(e) => e,
    };
    diag::log(format!(
        "send text: window unavailable ({e}); native prompt"
    ));
    if let Some(need) = need
        && !legal_native(s, need)
    {
        diag::log("legal: not accepted, nothing sent");
        return Ok(());
    }
    let prompt = ui::prompt_text(
        s.text_native_title,
        s.text_native_text,
        s.text_native_name,
        &default,
    );
    let (name, text) = match prompt {
        TextPrompt::Entered { name, text } => (name, text),
        TextPrompt::Cancelled => return Ok(()),
        TextPrompt::Unavailable => bail!("{}", s.text_no_window),
    };
    let file = TextFile::create(&name, &text, &default).map_err(|e| {
        diag::log(format!("send text: refused ({})", text_error_kind(&e)));
        anyhow::anyhow!("{}", text_error(s, &e))
    })?;
    let discovery = Arc::new(start_discovery(&local.device, 0, &[])?);
    discovery.set_protected(local.known_peers());
    let sent = send_native(
        s,
        vec![file.path().to_path_buf()],
        file.len(),
        &identity,
        &local,
        &discovery,
    );
    drop(file);
    sent
}

/// What the user is told when a typed text cannot be sent.
pub(super) fn text_error(s: &Strings, e: &TextError) -> String {
    match e {
        TextError::Empty => s.text_empty.to_owned(),
        TextError::TooLarge(n) => fill(s.text_too_big, &[("size", &human(*n as u64))]),
        TextError::BadName => s.text_bad_name.to_owned(),
        TextError::Io(e) => fill(
            s.text_failed,
            &[("error", &display_text(&e.to_string(), SHOW_TEXT_MAX))],
        ),
    }
}

/// The log's word for a refused text (never the name or the text).
fn text_error_kind(e: &TextError) -> String {
    match e {
        TextError::Empty => "empty".into(),
        TextError::TooLarge(n) => format!("{n} bytes"),
        TextError::BadName => "file name".into(),
        TextError::Io(e) => format!("I/O {:?}", e.kind()),
    }
}

/// The themed send window (`sendui`, ADR 0011): the legal screen when `need`, then
/// searching, device cards, progress, the verification panel and the results in one window.
/// `Err` only when the window could not start (nothing was shown yet): the caller then uses
/// the native picker. Discovery starts with the first search (after the legal screen).
/// `compose` (`hoppyw send-text`, `files` empty): the text page first, with this default
/// file name; its "Next" makes the file that is sent, kept until this returns.
#[allow(clippy::too_many_arguments)]
pub(super) fn send_window(
    s: &'static Strings,
    files: &[PathBuf],
    total: u64,
    identity: &config::Identity,
    local: &Local,
    theme: Theme,
    need: Option<Need>,
    compose: Option<&str>,
) -> Result<Result<()>, sendui::window::Unavailable> {
    use sendui::window::{self, Input};
    use sendui::{Effect, Flow, Outcome, Screen};

    let first = files
        .first()
        .and_then(|f| f.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut header = match compose {
        Some(_) => String::new(),
        None => sendui::header(s, &first, files.len(), &human(total)),
    };
    let mut files = files.to_vec();
    // "Send text": the file made at "Next"; its folder goes when this returns.
    let mut text_file: Option<TextFile> = None;
    let state = Arc::new(Mutex::new(SendState::default()));
    let mut flow = match need {
        Some(need) => Flow::with_legal(need, sendui::AfterLegal::Search),
        None => Flow::new(),
    };
    if let Some(default) = compose {
        flow = flow.with_compose(default.to_owned());
    }
    let mut discovery: Option<Arc<Discovery>> = None;
    let mut failed: Option<anyhow::Error> = None;
    // The devices of the last search (the page only knows their index).
    let mut found: Vec<Peer> = Vec::new();
    let mut chosen: Option<Peer> = None;
    let mut session_peer: Option<PeerKey> = None;
    let mut jingle = Jingle::new(identity.music);
    let init = sendui::Init::new(s, theme);
    let title = if need.is_some() {
        s.legal_window_title
    } else {
        s.ui_window_title
    };
    let shown = window::run(title, theme, &init, |ctl, input| {
        let mut effects = Vec::new();
        match input {
            Input::Started if flow.screen() == Screen::Searching => effects.push(Effect::Search),
            Input::Started => {}
            Input::Ready => diag::log("send: window ready"),
            Input::Action(action) => effects = flow.action(action),
            Input::Text(t) if flow.screen() == Screen::Compose && text_file.is_none() => {
                let default = compose.unwrap_or_default();
                match TextFile::create(&t.name, &t.text, default) {
                    Ok(file) => {
                        diag::log(format!("send text: {}", human(file.len())));
                        header = sendui::header(s, file.name(), 1, &human(file.len()));
                        files = vec![file.path().to_path_buf()];
                        text_file = Some(file);
                        effects = flow.composed();
                    }
                    Err(e) => {
                        diag::log(format!("send text: refused ({})", text_error_kind(&e)));
                        flow.compose_error(text_error(s, &e));
                    }
                }
            }
            Input::Text(_) => {}
            Input::Wake => {
                let mut st = lock(&state);
                if let Some(list) = st.peers.take() {
                    diag::log(format!("send: {} device(s) found", list.len()));
                    let (peers, cards): (Vec<Peer>, Vec<DeviceCard>) =
                        list.into_iter().map(|f| (f.peer, f.card)).unzip();
                    found = peers;
                    effects.extend(flow.found(cards));
                }
                if let Some(session) = st.session.take() {
                    session_peer = session.peer.clone();
                    flow.session(session, s.italian);
                }
                flow.progress(st.accepted, st.pct, st.fallback);
                if let Some((ok, message)) = st.verify_result.take() {
                    flow.verify_result(ok, message);
                }
                if let Some((ok, message)) = st.forget_result.take() {
                    flow.forget_result(ok, message);
                }
                if let Some(outcome) = st.outcome.take() {
                    if outcome.is_ok() {
                        diag::log(format!("send: done (callback: {})", st.fallback));
                    }
                    let outcome = match outcome {
                        Ok(SendOutcome::Delivered) => Outcome::Delivered,
                        // "declined" = the user said No; other reasons are protocol limits.
                        Ok(SendOutcome::Declined(reason)) => Outcome::Declined(
                            reason
                                .filter(|r| r != "declined")
                                .map(|r| display_text(&r, SHOW_TEXT_MAX)),
                        ),
                        Err(SendError::Unreachable) => Outcome::Unreachable,
                        Err(SendError::KeyChanged) => Outcome::KeyChanged,
                        Err(SendError::Other(e)) => {
                            Outcome::Failed(display_text(&e, SHOW_TEXT_MAX))
                        }
                    };
                    effects.extend(flow.outcome(outcome));
                }
            }
        }
        for effect in effects {
            match effect {
                Effect::Search => {
                    let d = match &discovery {
                        Some(d) => {
                            d.refresh();
                            Arc::clone(d)
                        }
                        // The first search (after the legal screen, if any).
                        None => match start_discovery(&local.device, 0, &[]) {
                            Ok(d) => {
                                d.set_protected(local.known_peers());
                                Arc::clone(discovery.insert(Arc::new(d)))
                            }
                            Err(e) => {
                                failed = Some(e);
                                ctl.exit();
                                continue;
                            }
                        },
                    };
                    *lock(&state) = SendState::default();
                    spawn_search(s, &d, &local.trust, &state, ctl.waker());
                }
                Effect::Accepted => {
                    // Synchronous: the file is tiny and the window may close right after.
                    save_acceptance();
                }
                Effect::Send(i) => {
                    let (Some(peer), Some(discovery)) = (found.get(i).cloned(), &discovery) else {
                        continue;
                    };
                    chosen = Some(peer.clone());
                    session_peer = None;
                    *lock(&state) = SendState::default();
                    spawn_send(discovery, local, peer, files.clone(), &state, ctl.waker());
                }
                Effect::MarkVerified => {
                    if let Some(peer) = session_peer.clone() {
                        let (trust, state, waker) =
                            (local.trust.clone(), Arc::clone(&state), ctl.waker());
                        thread::spawn(move || {
                            let n = mark_verified(s, &trust, &peer);
                            lock(&state).verify_result = Some((!n.error, n.title));
                            waker.wake();
                        });
                    }
                }
                Effect::Forget => {
                    if let Some(peer) = &chosen {
                        let (id, name) = (peer.device.id.clone(), display_name(&peer.device.name));
                        let (trust, state, waker) =
                            (local.trust.clone(), Arc::clone(&state), ctl.waker());
                        thread::spawn(move || {
                            let n = forget_device(s, &trust, &id, &name);
                            lock(&state).forget_result = Some((!n.error, n.title));
                            waker.wake();
                        });
                    }
                }
                Effect::Jingle => {
                    jingle.play();
                }
                Effect::OnTop(on) => ctl.set_on_top(on),
                Effect::CloseAfter(delay) => ctl.close_after(delay),
                Effect::Exit => ctl.exit(),
            }
        }
        ctl.render(&flow.view(s, &header));
    });
    shown.map(|()| failed.map_or(Ok(()), Err))
}

/// The native send UI (the fallback when the window cannot start): progress in the tray
/// icon, a popup menu (Windows), a panel (macOS) or a zenity list (Linux) of devices.
pub(super) fn send_native(
    s: &'static Strings,
    files: Vec<PathBuf>,
    total: u64,
    identity: &config::Identity,
    local: &Local,
    discovery: &Arc<Discovery>,
) -> Result<()> {
    let tray = Tray::new(SEND_WINDOW, s.searching)?;
    // Linux: a Cancel button on the "Looking for devices…" notification.
    tray.set_menu(&[MenuItem::Action(ID_CANCEL, s.cancel)]);
    // Declared after `tray`, so it is dropped (jingle stopped) before the icon goes.
    let mut jingle = Jingle::new(identity.music);
    let state = Arc::new(Mutex::new(SendState::default()));
    spawn_search(s, discovery, &local.trust, &state, tray.waker());
    // A code window was shown (at most one per send).
    let mut code_shown = false;
    // The device chosen (its id for "Forget device").
    let mut chosen: Option<Peer> = None;

    let header = send_header(s, &files, total);
    let mut phase = Phase::Searching;
    let mut files = Some(files);
    let watch = diag::UiWatch::start();
    while let Some(event) = tray.next_event() {
        let mut h = watch.handler(event_name(&event));
        match (event, &phase) {
            (TrayEvent::Wake, Phase::Searching) => {
                let Some(found) = lock(&state).peers.take() else {
                    continue;
                };
                let (peers, labels): (Vec<Peer>, Vec<String>) =
                    found.into_iter().map(|f| (f.peer, f.label)).unzip();
                let mut items = vec![MenuItem::Label(&header), MenuItem::Separator];
                if peers.is_empty() {
                    items.push(MenuItem::Label(s.no_devices));
                }
                for (i, label) in labels.iter().enumerate() {
                    items.push(MenuItem::Action(ID_PEER + i as u32, label));
                }
                items.extend([MenuItem::Separator, MenuItem::Action(ID_RETRY, s.retry)]);
                if ui::NATIVE_POPUPS {
                    items.push(MenuItem::Action(ID_CANCEL, s.cancel)); // dialogs have their own
                }
                diag::log(format!("send: {} device(s) found", peers.len()));
                match h.modal(|| tray.popup_menu(&items, false, None)) {
                    Some(ID_RETRY) => {
                        tray.set_tip(s.searching);
                        discovery.refresh();
                        spawn_search(s, discovery, &local.trust, &state, tray.waker());
                    }
                    Some(id) if id >= ID_PEER => {
                        let Some(peer) = peers.get((id - ID_PEER) as usize).cloned() else {
                            break;
                        };
                        let name = display_name(&peer.device.name);
                        // Linux: a "Cancel sending" button on the progress notification.
                        tray.set_menu(&[MenuItem::Action(ID_CANCEL, s.cancel_send)]);
                        tray.set_tip(&fill(s.waiting, &[("name", &name)]));
                        let files = files.take().unwrap_or_default();
                        chosen = Some(peer.clone());
                        spawn_send(discovery, local, peer, files, &state, tray.waker());
                        phase = Phase::Sending(name);
                    }
                    _ => break, // "Cancel" or menu dismissed
                }
            }
            (TrayEvent::Wake, Phase::Sending(name)) => {
                let (accepted, pct, fallback, session, outcome, notices) = {
                    let mut st = lock(&state);
                    let session = st.session.clone();
                    let notices = std::mem::take(&mut st.notices);
                    (
                        st.accepted,
                        st.pct,
                        st.fallback,
                        session,
                        st.outcome.take(),
                        notices,
                    )
                };
                for n in notices {
                    tray.balloon(&n.title, &n.text, n.error, false);
                }
                if let Some(outcome) = outcome {
                    if let Some(window) = lock(&state).code_window.take() {
                        window.close();
                    }
                    let key_changed = matches!(outcome, Err(SendError::KeyChanged));
                    let delivered = matches!(outcome, Ok(SendOutcome::Delivered));
                    // Our jingle is the sound of success; skip the system one on top of it.
                    let sound = !(delivered && jingle.play());
                    // Failures were logged by kind in `spawn_send` (texts may hold names).
                    if outcome.is_ok() {
                        diag::log(format!("send: done (callback: {fallback})"));
                    }
                    let (title, text, error) = match outcome {
                        Ok(SendOutcome::Delivered) => (s.delivered, String::new(), false),
                        Ok(SendOutcome::Declined(reason)) => {
                            // "declined" = the user said No; other reasons are protocol limits.
                            let reason = reason.filter(|r| r != "declined").unwrap_or_default();
                            (s.declined, display_text(&reason, SHOW_TEXT_MAX), true)
                        }
                        Err(SendError::Unreachable) => {
                            (s.unreachable_title, s.unreachable_text.to_owned(), true)
                        }
                        Err(SendError::KeyChanged) => (
                            s.key_changed_title,
                            fill(s.key_changed_text, &[("name", name)]),
                            true,
                        ),
                        Err(SendError::Other(e)) => {
                            (s.send_failed, display_text(&e, SHOW_TEXT_MAX), true)
                        }
                    };
                    let title = fill(title, &[("name", name)]);
                    tray.set_tip(&title);
                    if key_changed {
                        // A blocking warning with "Forget device"; exit once it is closed.
                        let peer_id = chosen.as_ref().map(|p| p.device.id.clone());
                        spawn_key_warning(s, local, peer_id, name, &state, tray.waker());
                    } else {
                        tray.balloon(&title, &text, error, sound);
                        tray.set_timer(EXIT_TIMER, EXIT_AFTER_MS);
                    }
                    phase = Phase::Done;
                } else if let Some(pct) = pct {
                    let pct = pct.to_string();
                    tray.set_tip(&fill(s.sending, &[("name", name), ("pct", &pct)]));
                } else if let (Some(session), false) = (&session, accepted) {
                    let tip = match &session.sas {
                        Some(sas) => fill(s.waiting_code, &[("name", name), ("code", &sas.text)]),
                        None => fill(s.waiting_plain, &[("name", name)]),
                    };
                    tray.set_tip(&tip);
                    // New/Known receiver: the same code in a window, with "They match".
                    if !code_shown
                        && let Some(view) = code_dialog(s, name, session)
                        && let Some(peer) = session.peer.clone()
                    {
                        code_shown = true;
                        let live = DialogLive::new();
                        let mut st = lock(&state);
                        if st.outcome.is_none() {
                            st.code_window = Some(live.clone());
                            drop(st);
                            let trust = local.trust.clone();
                            spawn_code_window(view, live, trust, peer, &state, tray.waker());
                        }
                    }
                } else if fallback && !accepted {
                    tray.set_tip(&fill(s.fallback, &[("name", name)]));
                }
            }
            (TrayEvent::Click(anchor), Phase::Sending(_)) => {
                let items = [MenuItem::Action(ID_CANCEL, s.cancel_send)];
                if h.modal(|| tray.popup_menu(&items, true, anchor)) == Some(ID_CANCEL) {
                    break; // closing the process aborts the transfer
                }
            }
            (TrayEvent::Wake, Phase::Done) => {
                let (notices, closed) = {
                    let mut st = lock(&state);
                    (
                        std::mem::take(&mut st.notices),
                        std::mem::take(&mut st.warning_closed),
                    )
                };
                for n in notices {
                    tray.balloon(&n.title, &n.text, n.error, false);
                }
                if closed {
                    tray.set_timer(EXIT_TIMER, EXIT_AFTER_MS);
                }
            }
            (TrayEvent::Click(anchor), Phase::Done) => {
                let items = [MenuItem::Action(ID_CANCEL, s.close)];
                if h.modal(|| tray.popup_menu(&items, true, anchor)) == Some(ID_CANCEL) {
                    break;
                }
            }
            (TrayEvent::Menu(ID_CANCEL), _) => break,
            (TrayEvent::Timer(EXIT_TIMER), _) => {
                tray.kill_timer(EXIT_TIMER);
                break;
            }
            _ => {}
        }
    }
    Ok(()) // dropping `tray` removes the icon
}

/// Searches on a worker; the labels say which devices are verified/encrypted (reading the
/// trust store is file I/O, kept off the UI thread).
pub(super) fn spawn_search(
    s: &'static Strings,
    discovery: &Arc<Discovery>,
    trust: &Trust,
    state: &Arc<Mutex<SendState>>,
    waker: impl Wake,
) {
    let (discovery, state, trust) = (Arc::clone(discovery), Arc::clone(state), trust.clone());
    thread::spawn(move || {
        let peers = collect_peers(&discovery, SEARCH_MAX, SEARCH_SETTLE);
        let store = trust.snapshot();
        let labelled = peers
            .into_iter()
            .map(|peer| {
                let known = store.peers.get(&peer.device.id);
                Found {
                    label: device_label(s, &peer, known),
                    card: sendui::device_card(s, &peer, known),
                    peer,
                }
            })
            .collect();
        lock(&state).peers = Some(labelled);
        waker.wake();
    });
}

/// The sender's code window on a worker (a custom window on Windows, an alert on the Mac's
/// main thread, zenity on Linux). "They match" marks the receiver verified here.
pub(super) fn spawn_code_window(
    view: DialogView,
    live: DialogLive,
    trust: Trust,
    peer: PeerKey,
    state: &Arc<Mutex<SendState>>,
    waker: Waker,
) {
    let state = Arc::clone(state);
    let s = strings();
    thread::spawn(move || {
        if ui::show_dialog(&view, &live) != Some(BTN_MATCH) {
            return;
        }
        let notice = mark_verified(s, &trust, &peer);
        lock(&state).notices.push_back(notice);
        waker.wake();
    });
}

/// "They match" on the sender: marks the receiver verified (worker: file I/O); the message
/// to show about it.
pub(super) fn mark_verified(s: &Strings, trust: &Trust, peer: &PeerKey) -> Notice {
    let name = display_name(&peer.name);
    match trust.mark_verified(peer) {
        Ok(()) => {
            diag::log("send: receiver marked verified");
            Notice {
                title: fill(s.verified_title, &[("name", &name)]),
                text: String::new(),
                error: false,
                action: BalloonAction::Nothing,
            }
        }
        Err(e) => {
            diag::log(format!(
                "send: marking verified failed: {}",
                diag::error_kind(&e)
            ));
            Notice {
                title: fill(
                    s.trust_problem,
                    &[("error", &display_text(&e.to_string(), SHOW_TEXT_MAX))],
                ),
                text: String::new(),
                error: true,
                action: BalloonAction::Nothing,
            }
        }
    }
}

/// `hoppyw send` hit a changed key: the warning dialog with "Forget device" on a worker;
/// the process exits once it is closed (`warning_closed`).
pub(super) fn spawn_key_warning(
    s: &'static Strings,
    local: &Local,
    peer_id: Option<String>,
    name: &str,
    state: &Arc<Mutex<SendState>>,
    waker: Waker,
) {
    let (trust, state, name) = (local.trust.clone(), Arc::clone(state), name.to_owned());
    thread::spawn(move || {
        let answer = ui::show_dialog(&key_changed_dialog(s, &name), &DialogLive::new());
        let mut st = lock(&state);
        if answer == Some(BTN_FORGET)
            && let Some(id) = peer_id
        {
            drop(st);
            let notice = forget_device(s, &trust, &id, &name);
            st = lock(&state);
            st.notices.push_back(notice);
        }
        st.warning_closed = true;
        drop(st);
        waker.wake();
    });
}

pub(super) fn spawn_send(
    discovery: &Arc<Discovery>,
    local: &Local,
    peer: Peer,
    files: Vec<PathBuf>,
    state: &Arc<Mutex<SendState>>,
    waker: impl Wake,
) {
    let (discovery, state, local) = (Arc::clone(discovery), Arc::clone(state), local.clone());
    thread::spawn(move || {
        let mut last = None;
        let result = send_to_peer(&peer, &local, Some(&discovery), &files, &mut |p| match p {
            Progress::Session(session) => {
                diag::log(format!("send: encrypted={}", session.encrypted));
                lock(&state).session = Some(session);
                waker.wake();
            }
            Progress::Warning(w) => diag::log(format!("send: warning {w:?}")),
            // Direct connect failed (firewalled receiver?): asking it to connect back.
            Progress::Fallback => {
                diag::log("send: direct connection failed, trying a callback");
                lock(&state).fallback = true;
                waker.wake();
            }
            // Only sent after the receiver accepted (ends the "trying another way" tip).
            Progress::FileStarted { index: 0, .. } => {
                lock(&state).accepted = true;
                waker.wake();
            }
            Progress::Bytes { done, total } => {
                let pct = done.saturating_mul(100).checked_div(total).unwrap_or(100);
                if last != Some(pct) {
                    last = Some(pct);
                    lock(&state).pct = Some(pct);
                    waker.wake(); // at most ~100 wake-ups per transfer
                }
            }
            _ => {}
        });
        if let Err(e) = &result {
            diag::log(format!("send: failed: {}", diag::error_kind(e)));
        }
        let mut st = lock(&state);
        if let Some(window) = st.code_window.take() {
            window.close();
        }
        st.outcome = Some(result.map_err(|e| match e {
            Error::Unreachable(_) => SendError::Unreachable,
            Error::KeyChanged(_) => SendError::KeyChanged,
            e => SendError::Other(e.to_string()),
        }));
        drop(st);
        waker.wake();
    });
}
