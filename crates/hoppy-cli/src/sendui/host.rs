//! Shows the themed dialogs of [`super::dialog`] and returns the user's choice. This is the
//! API the rest of `hoppyw` calls instead of `ui::show_dialog` & co.; every function blocks
//! (worker threads only, never the tray's UI thread) and falls back to the native dialog
//! with the same buttons and the same answers when the webview cannot start.
//!
//! **Process model.** Each dialog runs in its own `hoppyw dialog` child process (the page as
//! JSON on its stdin, one JSON [`Reply`] per line on its stdout): the tray's UI thread owns
//! the Win32 / AppKit / D-Bus loop, tao wants the main thread and macOS allows one
//! `NSApplication` + event loop per process, so the tray never hosts a webview itself (like
//! `hoppyw legal`). The child exits 2 when the webview is unavailable before anything was
//! shown (no WebView2, no display, page not ready in 10 s): the caller then shows the native
//! dialog with whatever time is left. Closing through a [`DialogLive`] or a timeout kills
//! the child = the default answer. `HOPPY_NATIVE_DIALOGS=1` skips the webview (debugging).
//!
//! **Link pages** (spec §8, ADR 0012; wired into the tray by `gui/links_ui.rs`: `GuiReceiver` link and
//! message hooks, `GuiControlUi`, the tray's link items). One call each:
//!
//! ```ignore
//! // Another device asks to open a link (always asked; Decline is the default):
//! let req = LinkRequest::new(&offer.sender, LinkWay::from_peer_open(dir)?, LinkWay::from_peer_open(msg)?, AiMode::from_wire(ai)?, session);
//! match host::ask_link_request(&req, &DialogLive::new()) { LinkAnswer::Decline => …, LinkAnswer::Accept => …, LinkAnswer::AcceptVerified => … }
//! // Opening a link from the tray (defaults: files and AI messages both ways, AI asks):
//! if let Some(LinkOptions { way, msg, ai }) = host::choose_link_options(&LinkOpen::new(&peer.device, trust)) { /* way.wire(), msg.wire(), ai.wire() */ }
//! // A message: ask first (link `ai: ask`, or no link; optional "don't ask again until Hoppy
//! // closes" box), or just show it with Copy:
//! let answer: MessageAnswer = host::ask_message(&MessagePage::new(&name, kind, &text, true).remembering(s, on_link), &DialogLive::new());
//! host::show_message(&MessagePage::new(&name, kind, &text, false));
//! // The active links, each with "Unlink" (the window stays open):
//! host::show_links(&rows, |i| close_link(&ids[i]));
//! // "Link to a device…": the device picked, `None` = cancelled.
//! let i = host::pick_device(&rows)?;
//! // A notice with a text to copy (the manual `claude mcp add` command).
//! host::show_page(&DialogPage { copy: Some(cmd), .. });
//! // "Connect an AI…": the rows ticked (all of them by default), `None` = cancelled.
//! let picked: Vec<usize> = host::pick_ai_clients(&rows)?;
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hoppy_core::{MessageAnswer, Offer, SessionInfo};

use super::Init;
use super::dialog::{
    self, AboutPage, ActiveLink, AiClientRow, AiMode, DeviceRow, DialogFlow, DialogPage,
    FALLBACK_ROW_FIRST, LINK_ACCEPT, LINK_MATCH, LINK_OPEN, LIST_DONE, LinkOpen, LinkRequest,
    LinkWay, MSG_ACCEPT, MSG_ACCEPT_ALWAYS, MessagePage, OfferPage, Page, REQUEST_MAX, Reply, Step,
    TrustedRow,
};
use super::window::{self, Input, Options};
use crate::diag;
use crate::gui::{self, BTN_CLOSE, Strings, TrustedDevice};
use crate::platform::ui;
use crate::verify::{DialogKind, DialogLive, DialogView, LIVE_POLL};

/// Exit codes of `hoppyw dialog`.
pub const EXIT_OK: i32 = 0;
pub const EXIT_UNAVAILABLE: i32 = 2;
pub const EXIT_BAD_REQUEST: i32 = 3;

/// The child may take this long to show its window, on top of the dialog's own timeout.
const START_GRACE: Duration = Duration::from_secs(14);

/// The answer to a link request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAnswer {
    /// Declined, closed, timed out (the default).
    Decline,
    Accept,
    /// "They match, link": accept and mark the device verified (`Trust::mark_verified`).
    AcceptVerified,
}

/// What the user chose when opening a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkOptions {
    /// Files, seen from this device ([`LinkWay::wire`] for the `open`).
    pub way: LinkWay,
    /// AI messages, seen from this device (spec §8.6).
    pub msg: LinkWay,
    pub ai: AiMode,
}

// ---------------------------------------------------------------- API

/// A `verify::DialogView` (warning, confirmation, notice): the button id, `None` = closed /
/// timed out (the caller uses the first button).
pub fn show_dialog(view: &DialogView, live: &DialogLive) -> Option<u32> {
    match present(&Page::Dialog(DialogPage::from(view)), live, |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { left } => {
            // No checkbox there: "don't ask again" is an extra last button.
            let mut native = view.native();
            if native.timeout.is_some() {
                native.timeout = left;
            }
            if left.is_some_and(|l| l.is_zero()) {
                return None;
            }
            ui::show_dialog(&native, live)
        }
    }
}

/// The accept question for incoming files (`ReceiveHandler::decide`): `BTN_DECLINE` /
/// `BTN_ACCEPT` / `BTN_MATCH`, `None` = no answer (decline). Shown on top without taking
/// the keyboard; Decline focused; the accepting buttons armed after `dialog::ARM_DELAY`.
pub fn ask_offer(
    s: &Strings,
    offer: &Offer,
    from: std::net::SocketAddr,
    session: &SessionInfo,
    live: &DialogLive,
) -> Option<u32> {
    let page = Page::Offer(OfferPage::new(s, offer, session, gui::ASK_TIMEOUT));
    match present(&page, live, |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { left } => {
            let left = left.unwrap_or(gui::ASK_TIMEOUT);
            if left.is_zero() {
                return None;
            }
            let mut native = gui::offer_dialog(s, offer, from, session);
            native.timeout = Some(left);
            ui::ask_offer(&native, live)
        }
    }
}

/// About (`gui::about_dialog`'s buttons and ids).
pub fn show_about(s: &Strings, version: &str, dev: bool) -> Option<u32> {
    let page = Page::About(AboutPage {
        version: version.to_owned(),
        dev,
    });
    match present(&page, &DialogLive::new(), |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { .. } => {
            ui::show_dialog(&gui::about_dialog(s, version, dev), &DialogLive::new())
        }
    }
}

/// An error with OK (native fallback: `ui::message_box_error`).
pub fn show_error(title: &str, text: &str) {
    let s = gui::strings();
    let page = Page::Dialog(DialogPage {
        kind: DialogKind::Error,
        title: title.to_owned(),
        text: text.to_owned(),
        note: String::new(),
        code: None,
        buttons: vec![(BTN_CLOSE, dialog::texts(s.italian).ok.to_owned())],
        timeout_secs: None,
        copy: None,
        remember: None,
    });
    if let Ran::Unavailable { .. } = present(&page, &DialogLive::new(), |_| {}) {
        ui::message_box_error(title, text);
    }
}

/// A [`DialogPage`] built by the caller (e.g. with a `copy` box): the button id, `None` =
/// closed. Without the webview: the native dialog with the copy text appended to the body.
pub fn show_page(page: &DialogPage) -> Option<u32> {
    match present(&Page::Dialog(page.clone()), &DialogLive::new(), |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { .. } => {
            let mut text = page.text.clone();
            if let Some(copy) = &page.copy {
                text.push_str("\n\n");
                text.push_str(copy);
            }
            let native = DialogView {
                title: page.title.clone(),
                text,
                note: page.note.clone(),
                buttons: page.buttons.clone(),
                kind: page.kind,
                ..Default::default()
            };
            ui::show_dialog(&native, &DialogLive::new())
        }
    }
}

/// "Link to a device…": the index of the device picked, `None` = cancelled.
pub fn pick_device(rows: &[DeviceRow]) -> Option<usize> {
    let rows: Vec<DeviceRow> = rows.iter().take(dialog::MAX_ROWS).cloned().collect();
    match present(
        &Page::Devices { rows: rows.clone() },
        &DialogLive::new(),
        |_| {},
    ) {
        Ran::Answered(Some(Reply::Row { i })) => Some(i as usize).filter(|&i| i < rows.len()),
        Ran::Answered(_) => None,
        Ran::Unavailable { .. } => {
            let native = dialog::devices_fallback(gui::strings(), &rows);
            let id = ui::show_dialog(&native, &DialogLive::new())?;
            let i = id.checked_sub(FALLBACK_ROW_FIRST)? as usize;
            (i < rows.len()).then_some(i)
        }
    }
}

/// "Connect an AI…": the rows the user left ticked (never empty), `None` = cancelled. Without
/// the webview the native question offers all of them or nothing.
pub fn pick_ai_clients(rows: &[AiClientRow]) -> Option<Vec<usize>> {
    let rows: Vec<AiClientRow> = rows.iter().take(dialog::MAX_AI_CLIENTS).cloned().collect();
    let picked = match present(
        &Page::AiClients { rows: rows.clone() },
        &DialogLive::new(),
        |_| {},
    ) {
        Ran::Answered(Some(Reply::Picks { mask })) => dialog::picked_rows(mask, rows.len()),
        Ran::Answered(_) => return None,
        Ran::Unavailable { .. } => {
            let native = dialog::ai_clients_fallback(gui::strings(), &rows);
            if ui::show_dialog(&native, &DialogLive::new()) != Some(dialog::AI_CONNECT) {
                return None;
            }
            (0..rows.len()).collect()
        }
    };
    (!picked.is_empty()).then_some(picked)
}

/// The trusted-devices list: the index of the device to forget (then ask with
/// `gui::forget_dialog`), `Ok(None)` = closed, `Err(())` = no webview (the tray shows its
/// native menu instead, on its UI thread).
#[allow(clippy::result_unit_err)]
pub fn pick_trusted(list: &[TrustedDevice]) -> Result<Option<usize>, ()> {
    let rows = list
        .iter()
        .take(dialog::MAX_ROWS)
        .map(|d| TrustedRow {
            name: d.name.clone(),
            fp: d.fp.clone(),
            verified: d.verified,
        })
        .collect();
    match present(&Page::Trusted { rows }, &DialogLive::new(), |_| {}) {
        Ran::Answered(Some(Reply::Row { i })) => Ok(Some(i as usize).filter(|&i| i < list.len())),
        Ran::Answered(_) => Ok(None),
        Ran::Unavailable { .. } => Err(()),
    }
}

/// Another device asks to open a link (spec §8.3): Decline unless the user accepts.
pub fn ask_link_request(req: &LinkRequest, live: &DialogLive) -> LinkAnswer {
    let answer = match present(&Page::LinkRequest(req.clone()), live, |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { left } => {
            let mut native = dialog::link_request_fallback(gui::strings(), req);
            native.timeout = left.or(native.timeout);
            if native.timeout.is_some_and(|l| l.is_zero()) {
                None
            } else {
                ui::ask_offer(&native, live)
            }
        }
    };
    match answer {
        Some(LINK_ACCEPT) => LinkAnswer::Accept,
        Some(LINK_MATCH) => LinkAnswer::AcceptVerified,
        _ => LinkAnswer::Decline,
    }
}

/// Opening a link: the directions and AI mode chosen, `None` = cancelled. Without the
/// webview the native question offers only `target`'s preselected options.
pub fn choose_link_options(target: &LinkOpen) -> Option<LinkOptions> {
    match present(&Page::LinkOpen(target.clone()), &DialogLive::new(), |_| {}) {
        Ran::Answered(Some(Reply::Link { way, msg, ai })) => Some(LinkOptions { way, msg, ai }),
        Ran::Answered(_) => None,
        Ran::Unavailable { .. } => {
            let native = dialog::link_open_fallback(gui::strings(), target);
            (ui::show_dialog(&native, &DialogLive::new()) == Some(LINK_OPEN)).then_some(
                LinkOptions {
                    way: target.way,
                    msg: target.msg,
                    ai: target.ai,
                },
            )
        }
    }
}

/// Asks before delivering a message. Decline is the default; with
/// [`MessagePage::remembering`], "Receive" with the box ticked (native: its own button) is
/// [`MessageAnswer::AcceptUntilExit`].
pub fn ask_message(msg: &MessagePage, live: &DialogLive) -> MessageAnswer {
    let msg = MessagePage {
        ask: true,
        timeout_secs: msg.timeout_secs.or(Some(gui::ASK_TIMEOUT.as_secs())),
        ..msg.clone()
    };
    let id = match present(&Page::Message(msg.clone()), live, |_| {}) {
        Ran::Answered(Some(Reply::Choice { id })) => Some(id),
        Ran::Answered(_) => None,
        Ran::Unavailable { left } => {
            let mut native = dialog::message_fallback(gui::strings(), &msg);
            native.timeout = left.or(native.timeout);
            if native.timeout.is_some_and(|l| l.is_zero()) {
                None
            } else {
                ui::show_dialog(&native, live)
            }
        }
    };
    message_answer(id)
}

/// The button id that closed a message question → the answer.
pub fn message_answer(id: Option<u32>) -> MessageAnswer {
    match id {
        Some(MSG_ACCEPT) => MessageAnswer::Accept,
        Some(MSG_ACCEPT_ALWAYS) => MessageAnswer::AcceptUntilExit,
        _ => MessageAnswer::Decline,
    }
}

/// Shows a received message (untrusted text, Copy, Close). Returns when it is closed.
pub fn show_message(msg: &MessagePage) {
    let msg = MessagePage {
        ask: false,
        timeout_secs: None,
        ..msg.clone()
    };
    if let Ran::Unavailable { .. } =
        present(&Page::Message(msg.clone()), &DialogLive::new(), |_| {})
    {
        let native = dialog::message_fallback(gui::strings(), &msg);
        ui::show_dialog(&native, &DialogLive::new());
    }
}

/// The home window (`dialog::HomePage`): `on_pick(id)` runs (on this thread) for each
/// button or theme picked (`dialog::HOME_*`); returns when it closes. `false` = no webview
/// (nothing was shown: the caller says "already running" instead).
pub fn show_home(page: &dialog::HomePage, live: &DialogLive, mut on_pick: impl FnMut(u32)) -> bool {
    let ran = present(&Page::Home(page.clone()), live, |r| {
        if let Reply::Choice { id } = r {
            on_pick(id);
        }
    });
    !matches!(ran, Ran::Unavailable { .. })
}

/// The active links, each with "Unlink": `on_unlink(i)` runs (on this thread) as soon as
/// row `i` is pressed; the window stays open until "Done" / closed.
pub fn show_links(links: &[ActiveLink], mut on_unlink: impl FnMut(usize)) {
    let rows: Vec<ActiveLink> = links.iter().take(dialog::MAX_ROWS).cloned().collect();
    let ran = present(
        &Page::Links { rows: rows.clone() },
        &DialogLive::new(),
        |r| {
            if let Reply::Row { i } = r
                && (i as usize) < rows.len()
            {
                on_unlink(i as usize);
            }
        },
    );
    if let Ran::Unavailable { .. } = ran {
        let s = gui::strings();
        let mut done = vec![false; rows.len()];
        loop {
            let view = dialog::links_fallback(s, &rows, &done);
            match ui::show_dialog(&view, &DialogLive::new()) {
                Some(id) if id != LIST_DONE && id >= FALLBACK_ROW_FIRST => {
                    let i = (id - FALLBACK_ROW_FIRST) as usize;
                    if i < rows.len() && !done[i] {
                        done[i] = true;
                        on_unlink(i);
                    }
                }
                _ => return,
            }
        }
    }
}

// ---------------------------------------------------------------- parent side

enum Ran {
    /// The window was shown; the last answer (`None`: closed, timed out, killed).
    Answered(Option<Reply>),
    /// Nothing was shown: use the native dialog with this much of the timeout left.
    Unavailable { left: Option<Duration> },
}

/// `HOPPY_NATIVE_DIALOGS=1`: never the webview.
fn native_only() -> bool {
    std::env::var_os("HOPPY_NATIVE_DIALOGS").is_some_and(|v| !v.is_empty() && v != "0")
}

/// `hoppyw` (this process, or next to the `hoppy` CLI).
fn dialog_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "hoppyw.exe"
    } else {
        "hoppyw"
    };
    if exe.file_name().is_some_and(|n| n == name) {
        return Some(exe);
    }
    let sibling = exe.with_file_name(name);
    sibling.is_file().then_some(sibling)
}

fn present(page: &Page, live: &DialogLive, on_reply: impl FnMut(Reply)) -> Ran {
    if native_only() || !cfg!(any(windows, target_os = "linux", target_os = "macos")) {
        return Ran::Unavailable {
            left: page.timeout(),
        };
    }
    let Some(exe) = dialog_exe() else {
        diag::log("dialog: hoppyw not found; native dialog");
        return Ran::Unavailable {
            left: page.timeout(),
        };
    };
    present_with(&exe, page, live, on_reply)
}

/// Runs `exe dialog` for `page` (tests pass a stand-in program).
fn present_with(
    exe: &std::path::Path,
    page: &Page,
    live: &DialogLive,
    mut on_reply: impl FnMut(Reply),
) -> Ran {
    let started = Instant::now();
    let timeout = page.timeout();
    let left = || timeout.map(|t| t.saturating_sub(started.elapsed()));
    let Ok(request) = serde_json::to_vec(page) else {
        return Ran::Unavailable { left: left() };
    };
    let child = Command::new(exe)
        .arg("dialog")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            diag::log(format!("dialog: could not start the window ({e}); native"));
            return Ran::Unavailable { left: left() };
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // The child reads all of it before anything else; a failure shows up as its exit.
        let _ = stdin.write_all(&request);
    }
    let (tx, rx) = mpsc::channel::<Reply>();
    let reader = child.stdout.take().map(|out| {
        thread::spawn(move || {
            for line in BufReader::new(out.take(4 * 1024 * 1024)).lines() {
                let Ok(line) = line else { break };
                if let Ok(reply) = serde_json::from_str::<Reply>(&line)
                    && tx.send(reply).is_err()
                {
                    break;
                }
            }
        })
    });
    let hard_limit = timeout.map(|t| t + START_GRACE);
    let mut shown = false;
    let mut last = None;
    let mut take = |reply: Reply, shown: &mut bool, last: &mut Option<Reply>| {
        if reply == Reply::Shown {
            *shown = true;
        } else {
            *last = Some(reply);
            on_reply(reply);
        }
    };
    let status = loop {
        match rx.recv_timeout(LIVE_POLL) {
            Ok(reply) => take(reply, &mut shown, &mut last),
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {}
        }
        if live.closed() || hard_limit.is_some_and(|h| started.elapsed() >= h) {
            stop(&mut child);
            break None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            // stdout closed but still running: `recv_timeout` no longer waits.
            Ok(None) if reader.as_ref().is_some_and(|h| h.is_finished()) => {
                thread::sleep(LIVE_POLL);
            }
            Ok(None) => {}
            Err(_) => {
                stop(&mut child);
                break None;
            }
        }
    };
    // The last lines: the reader ends at EOF, but a helper process of the webview may keep
    // the pipe open after a kill, so wait a little, never for good (the thread then ends
    // on its own).
    if let Some(handle) = reader {
        let until = Instant::now() + Duration::from_secs(1);
        while !handle.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
    }
    while let Ok(reply) = rx.try_recv() {
        take(reply, &mut shown, &mut last);
    }
    match status {
        // Closed by `live` / the hard limit: the default.
        None if shown || live.closed() => Ran::Answered(None),
        None => {
            diag::log("dialog: the window did not appear in time; native");
            Ran::Unavailable { left: left() }
        }
        Some(_) if shown => Ran::Answered(last),
        Some(status) => {
            diag::log(format!("dialog: window unavailable ({status}); native"));
            Ran::Unavailable { left: left() }
        }
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------- child side

/// `hoppyw dialog`: reads a [`Page`] from stdin, shows it, prints [`Reply`] lines. Exit
/// [`EXIT_UNAVAILABLE`] = nothing shown (the parent uses the native dialog).
pub fn child_main(s: &'static Strings) -> i32 {
    let mut raw = Vec::new();
    if std::io::stdin()
        .take(REQUEST_MAX as u64 + 1)
        .read_to_end(&mut raw)
        .is_err()
        || raw.len() > REQUEST_MAX
    {
        return EXIT_BAD_REQUEST;
    }
    let Some(page) = serde_json::from_slice::<Page>(&raw)
        .ok()
        .filter(Page::valid)
    else {
        diag::log(format!("dialog: invalid request ({} bytes)", raw.len()));
        return EXIT_BAD_REQUEST;
    };
    let theme = gui::current_theme();
    let mut flow = DialogFlow::new(page);
    let (width, height) = flow.page().size();
    let home = matches!(flow.page(), Page::Home(_));
    let options = Options {
        width,
        height,
        take_focus: !flow.page().unrequested(),
        clipboard: flow.page().copies(),
        on_top: !home,
    };
    let title = flow.title(s);
    let mut init = Init::new(s, theme);
    init.title = title.clone();
    let timeout = flow.page().timeout();
    // false: the parent is gone (the tray quit while the home window was open).
    let emit = |reply: Reply| -> bool {
        let Ok(line) = serde_json::to_string(&reply) else {
            return true;
        };
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
    };
    let result = window::run_with(&options, &title, theme, &init, |ctl, input| {
        match input {
            Input::Started => {}
            Input::Ready => {
                emit(Reply::Shown);
                if let Some(t) = timeout {
                    ctl.close_after(t);
                }
                if flow.needs_arming() {
                    let waker = ctl.waker();
                    thread::spawn(move || {
                        thread::sleep(dialog::ARM_DELAY);
                        waker.wake();
                    });
                }
            }
            Input::Wake => flow.arm(),
            Input::Text(_) => {}
            Input::Action(action) => {
                for step in flow.action(action, s) {
                    match step {
                        Step::Emit(reply) => {
                            if !emit(reply) {
                                ctl.exit();
                            }
                        }
                        Step::Finish(reply) => {
                            if let Some(reply) = reply {
                                emit(reply);
                            }
                            ctl.exit();
                        }
                        Step::Retheme(theme) => {
                            let mut again = Init::new(s, theme);
                            again.title.clone_from(&title);
                            ctl.reinit(&again);
                        }
                    }
                }
            }
        }
        ctl.render(&flow.view(s));
    });
    match result {
        Ok(()) => EXIT_OK,
        Err(e) => {
            diag::log(format!("dialog: window unavailable: {e}"));
            EXIT_UNAVAILABLE
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for `hoppyw dialog`: a shell script.
    fn fake(dir: &std::path::Path, body: &str) -> PathBuf {
        let path = dir.join(format!("fake-{}", body.len()));
        std::fs::write(&path, format!("#!/bin/sh\ncat > /dev/null\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn about() -> Page {
        Page::About(AboutPage {
            version: "1".into(),
            dev: false,
        })
    }

    #[test]
    fn answers_unavailability_and_kills() {
        let dir = tempfile::tempdir().unwrap();
        let live = DialogLive::new();
        let shown = r#"echo '{"t":"shown"}'"#;
        let exe = fake(
            dir.path(),
            &format!("{shown}\necho '{{\"t\":\"choice\",\"id\":7}}'"),
        );
        assert!(matches!(
            present_with(&exe, &about(), &live, |_| {}),
            Ran::Answered(Some(Reply::Choice { id: 7 }))
        ));
        // Closed without an answer.
        let exe = fake(dir.path(), shown);
        assert!(matches!(
            present_with(&exe, &about(), &live, |_| {}),
            Ran::Answered(None)
        ));
        // Nothing shown (no webview): the native dialog, with the time left.
        let exe = fake(dir.path(), "exit 2");
        let page = Page::Message(MessagePage::new("PC", dialog::MessageKind::Text, "x", true));
        match present_with(&exe, &page, &live, |_| {}) {
            Ran::Unavailable { left: Some(l) } => assert!(l > gui::ASK_TIMEOUT / 2),
            _ => panic!("expected the fallback"),
        }
        // Row events arrive while the window is open, in order.
        let exe = fake(
            dir.path(),
            &format!(
                "{shown}\necho '{{\"t\":\"row\",\"i\":1}}'\necho 'junk'\necho '{{\"t\":\"row\",\"i\":0}}'"
            ),
        );
        let mut rows = Vec::new();
        present_with(&exe, &about(), &live, |r| rows.push(r));
        assert_eq!(rows, [Reply::Row { i: 1 }, Reply::Row { i: 0 }]);
        // `live.close()` kills a window that never answers: the default.
        let exe = fake(dir.path(), &format!("{shown}\nsleep 30"));
        let closer = live.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            closer.close();
        });
        let t = Instant::now();
        assert!(matches!(
            present_with(&exe, &about(), &live, |_| {}),
            Ran::Answered(None)
        ));
        assert!(t.elapsed() < Duration::from_secs(10));
    }
}
