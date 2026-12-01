//! Terms and privacy: `hoppyw legal`, the gate before the tray starts, the native fallback.

use super::*;

/// Stores the acceptance of the bundled versions (worker or before any UI loop).
pub(super) fn save_acceptance() {
    let accepted = legal::Acceptance::now(legal::bundled());
    let _io = lock(&CONFIG_IO);
    match config::set_legal(accepted) {
        Ok(_) => diag::log(format!(
            "legal: accepted terms {} / privacy {}",
            legal::bundled().terms,
            legal::bundled().privacy
        )),
        // Accepted for this run; asked again next time.
        Err(e) => diag::log(format!(
            "legal: accepted, but saving failed: {}",
            diag::error_chain(&e)
        )),
    }
}

/// Opens a legal page in the system browser: the embedded copy written to the settings
/// folder (works offline; the pages link to each other), else the portal. Blocking (file
/// I/O, the browser start): workers or before any UI loop.
pub(super) fn open_legal_page(s: &Strings, doc: legal::Doc) {
    let local =
        config::state_dir().and_then(|d| Ok(legal::write_pages(&d.join("legal"), doc, s.italian)?));
    let opened = match local {
        Ok(path) => ui::open_folder(&path),
        Err(e) => {
            diag::log(format!(
                "legal: writing the pages failed: {}",
                diag::error_chain(&e)
            ));
            false
        }
    };
    if !opened && !ui::open_url(&doc.portal_url(s.italian)) {
        diag::log("legal: opening the page failed");
    }
}

/// The acceptance without the webview: a native dialog with the summary and what accepting
/// declares, "Quit" (the default: Enter, Esc, closing it), "I accept the terms, clauses and
/// privacy policy" and "Read the full texts" (opens them, then asks again). `true` =
/// accepted (stored). Blocking; not on a thread that runs a tray loop.
pub(super) fn legal_native(s: &Strings, need: Need) -> bool {
    let view = legal_dialog(s, need);
    loop {
        match ui::show_dialog(&view, &DialogLive::new()) {
            Some(BTN_LEGAL_ACCEPT) => {
                save_acceptance();
                return true;
            }
            Some(BTN_LEGAL_READ) => open_legal_page(s, legal::Doc::Terms),
            _ => return false,
        }
    }
}

/// The native legal dialog. zenity shows buttons 0 and 1 as Cancel/OK and the rest as
/// extras, kdialog only the first two: Quit (the default) and Accept are always there.
pub fn legal_dialog(s: &Strings, need: Need) -> DialogView {
    let ls = legal::strings(s.italian);
    DialogView {
        title: legal::title(ls, need).to_owned(),
        text: legal::fallback_text(ls, need, s.legal_declares),
        buttons: vec![
            (BTN_LEGAL_QUIT, ls.quit.clone()),
            (BTN_LEGAL_ACCEPT, s.legal_accept_all.to_owned()),
            (BTN_LEGAL_READ, s.legal_read.to_owned()),
        ],
        ..Default::default()
    }
}

/// `hoppyw legal`: the legal screen alone (the tray runs it as a child process before it
/// starts, so its own toolkit stays untouched: macOS allows one AppKit/tao setup per
/// process). Exit code 0 = accepted (stored), 1 = quit; nothing to ask = 0 at once.
pub(super) fn legal_mode(s: &'static Strings) -> i32 {
    let identity = match config::load_or_create() {
        Ok(i) => i,
        Err(e) => {
            diag::log(format!("legal: {}", diag::error_chain(&e)));
            return 1;
        }
    };
    let Some(need) = legal::needed(identity.legal.as_ref(), legal::bundled()) else {
        return 0;
    };
    let theme = window_theme(&identity);
    let mut flow = sendui::Flow::with_legal(need, sendui::AfterLegal::Exit);
    let mut accepted = false;
    let init = sendui::Init::new(s, theme);
    let shown = sendui::window::run(s.legal_window_title, theme, &init, |ctl, input| {
        if let sendui::window::Input::Action(action) = input {
            for effect in flow.action(action) {
                match effect {
                    sendui::Effect::Accepted => accepted = true,
                    sendui::Effect::Exit => ctl.exit(),
                    _ => {}
                }
            }
        }
        ctl.render(&flow.view(s, ""));
    });
    let accepted = match shown {
        Ok(()) => {
            if accepted {
                save_acceptance();
            }
            accepted
        }
        Err(e) => {
            diag::log(format!("legal: window unavailable ({e}); native dialog"));
            legal_native(s, need)
        }
    };
    i32::from(!accepted)
}

/// Tray start: asks in a `hoppyw legal` child (the themed window, or its native fallback);
/// if that cannot start, the native dialog here. `true` = accepted.
pub(super) fn legal_gate_tray(s: &Strings, need: Need) -> bool {
    let child = std::env::current_exe().and_then(|exe| Command::new(exe).arg("legal").status());
    match child {
        Ok(status) => {
            diag::log(format!("legal: asked, {status}"));
            status.success()
        }
        Err(e) => {
            diag::log(format!(
                "legal: could not start the window ({e}); native dialog"
            ));
            legal_native(s, need)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_fallback_dialog_never_accepts_by_default() {
        let view = legal_dialog(&IT, Need::First);
        assert_eq!(view.title, "Prima di iniziare");
        assert_eq!(view.default_id(), BTN_LEGAL_QUIT, "Enter/Esc/close = quit");
        let ids: Vec<u32> = view.buttons.iter().map(|b| b.0).collect();
        assert_eq!(ids, [BTN_LEGAL_QUIT, BTN_LEGAL_ACCEPT, BTN_LEGAL_READ]);
        assert_eq!(view.buttons[1].1, "Accetto termini, clausole e informativa");
        assert!(view.text.contains("artt. 1341 e 1342"));
        assert!(
            view.timeout.is_none(),
            "no answer is not an acceptance, nor a quit"
        );
        let updated = legal_dialog(&EN, Need::Updated);
        assert_eq!(updated.title, "Updated terms");
        assert!(
            updated
                .text
                .starts_with("The Terms of use or the Privacy policy have changed")
        );
    }
}
