//! The tray receiver: `GuiReceiver` (offers, links, messages, key-change warnings).

use super::*;

pub(super) struct GuiReceiver {
    pub(super) s: &'static Strings,
    pub(super) waker: Waker,
    pub(super) notices: Arc<Mutex<VecDeque<Notice>>>,
    /// This device and its trust store ("They match", "Forget device").
    pub(super) local: Local,
    /// Sender names by connection, remembered at accept time for the final balloon.
    pub(super) names: Mutex<HashMap<SocketAddr, String>>,
    /// One question at a time (offers, links, messages, and the control channel's
    /// `GuiControlUi`); those arriving meanwhile are declined.
    pub(super) asking: Arc<AtomicBool>,
    /// Last "suspicious interrupted connections" balloon.
    pub(super) last_aborts: Mutex<Option<Instant>>,
    /// Links and messages (spec §8).
    pub(super) link: Arc<LinkCtx>,
    /// The text of the message just accepted in `message_request` (already read: no
    /// "click to read" balloon for it).
    pub(super) accepted_text: Mutex<Option<String>>,
}

/// One key-change warning dialog at a time (the core already limits them to one a minute
/// per device).
pub(super) static WARNING_OPEN: AtomicBool = AtomicBool::new(false);
/// One About dialog at a time.
pub(super) static ABOUT_OPEN: AtomicBool = AtomicBool::new(false);

impl GuiReceiver {
    fn notice(&self, title: String, text: String, error: bool) {
        self.push(Notice {
            title,
            text,
            error,
            action: BalloonAction::Nothing,
        });
    }

    fn push(&self, notice: Notice) {
        lock(&self.notices).push_back(notice);
        self.waker.wake();
    }

    /// "They match" on an incoming question: the sender becomes verified (file I/O: we are
    /// on the connection's thread).
    fn mark_session_verified(&self, session: &SessionInfo) {
        if let Some(peer) = &session.peer
            && let Err(e) = self.local.trust.mark_verified(peer)
        {
            diag::log(format!(
                "trust: marking verified failed: {}",
                diag::error_kind(&e)
            ));
            self.notice(
                fill(
                    self.s.trust_problem,
                    &[("error", &display_text(&e.to_string(), SHOW_TEXT_MAX))],
                ),
                String::new(),
                true,
            );
        }
    }

    /// A discovered device's name for a connection without an accept question (files on a
    /// link), else the address.
    fn name_by_ip(&self, from: SocketAddr) -> String {
        self.link
            .discovery
            .peers()
            .into_iter()
            .find(|p| p.addr.ip() == from.ip() && !p.device.name.is_empty())
            .map_or_else(|| from.ip().to_string(), |p| display_name(&p.device.name))
    }
}

impl ReceiveHandler for GuiReceiver {
    fn decide(&self, offer: &Offer, from: SocketAddr, session: &SessionInfo) -> bool {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log(format!("receive: offer from {} declined (busy)", from.ip()));
            return false; // another offer is waiting for an answer
        };
        // The themed window (on top, not taking the keyboard), else the native dialog.
        let answer = host::ask_offer(self.s, offer, from, session, &DialogLive::new())
            .unwrap_or(BTN_DECLINE);
        let accepted = matches!(answer, BTN_ACCEPT | BTN_MATCH);
        diag::log(format!(
            "receive: offer of {} file(s) from {}: accepted={accepted} encrypted={} trust={:?} \
             match={}",
            offer.files.len(),
            from.ip(),
            session.encrypted,
            session.trust,
            answer == BTN_MATCH
        ));
        if answer == BTN_MATCH {
            self.mark_session_verified(session);
        }
        if accepted {
            lock(&self.names).insert(from, display_name(&offer.sender.name));
        }
        accepted
    }

    fn finished(&self, from: SocketAddr, result: &Result<Vec<PathBuf>, Error>) {
        let known = lock(&self.names).remove(&from);
        let name = known.unwrap_or_else(|| self.name_by_ip(from));
        let notice = match result {
            Ok(paths) => Notice {
                title: fill(
                    self.s.received_title,
                    &[("n", &paths.len().to_string()), ("name", &name)],
                ),
                text: self.s.received_text.to_owned(),
                error: false,
                action: BalloonAction::OpenDir,
            },
            Err(e) => {
                diag::log(format!(
                    "receive: from {} failed: {}",
                    from.ip(),
                    diag::error_kind(e)
                ));
                Notice {
                    title: fill(self.s.receive_failed, &[("name", &name)]),
                    text: display_text(&e.to_string(), SHOW_TEXT_MAX),
                    error: true,
                    action: BalloonAction::Nothing,
                }
            }
        };
        lock(&self.notices).push_back(notice);
        self.waker.wake();
    }

    fn blocked(&self, from: SocketAddr, offer: &Offer, session: &SessionInfo, reason: &str) {
        let name = display_name(&offer.sender.name);
        diag::log(format!(
            "receive: offer from {} refused: {reason}",
            from.ip()
        ));
        if reason != "key_changed" {
            self.notice(
                fill(self.s.plain_refused_title, &[("name", &name)]),
                String::new(),
                true,
            );
            return;
        }
        // A clear warning with "Forget device", on its own thread: the connection is not
        // kept waiting for the user.
        let id = session
            .peer
            .as_ref()
            .map_or_else(|| offer.sender.id.clone(), |p| p.id.clone());
        let (s, trust, notices, waker) = (
            self.s,
            self.local.trust.clone(),
            Arc::clone(&self.notices),
            self.waker.clone(),
        );
        thread::spawn(move || {
            let Some(_open) = DialogGuard::try_take(&WARNING_OPEN) else {
                diag::log("receive: key-change warning already open");
                return;
            };
            warn_key_changed(s, &trust, &id, &name, &notices, &waker);
        });
    }

    fn warning(&self, from: SocketAddr, warning: &Warning) {
        let (title, text) = match warning {
            Warning::HandshakeAborts { recent } => {
                diag::log(format!(
                    "receive: {recent} aborted handshakes from {}",
                    from.ip()
                ));
                let mut last = lock(&self.last_aborts);
                if last.is_some_and(|t| t.elapsed() < ABORTS_BALLOON_EVERY) {
                    return;
                }
                *last = Some(Instant::now());
                (
                    fill(self.s.aborts_title, &[("n", &recent.to_string())]),
                    self.s.aborts_text.to_owned(),
                )
            }
            Warning::PartNotRemoved { path, error } => {
                // Only clutter next to a saved file: logged, no balloon.
                diag::log(format!(
                    "receive: could not remove {} ({error})",
                    path.display()
                ));
                return;
            }
            Warning::TrustNotSaved(e) => {
                diag::log("trust: the list of known devices could not be saved");
                (
                    fill(
                        self.s.trust_problem,
                        &[("error", &display_text(e, SHOW_TEXT_MAX))],
                    ),
                    String::new(),
                )
            }
        };
        self.notice(title, text, true);
    }

    fn link_request(
        &self,
        from: SocketAddr,
        offer: &Offer,
        session: &SessionInfo,
        dir: LinkDir,
        msg: LinkDir,
        ai: LinkAi,
    ) -> bool {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log(format!("links: request from {} declined (busy)", from.ip()));
            return false;
        };
        // `dir` (files) and `msg` (messages, spec §8.6) are already seen from this device
        // (the core flips the opener's view).
        let req = LinkRequest::new(
            &offer.sender,
            way_of(dir),
            way_of(msg),
            mode_of(ai),
            session,
        );
        let answer = host::ask_link_request(&req, &DialogLive::new());
        diag::log(format!(
            "links: request from {} (files {}, messages {}, ai {}): {answer:?} trust={:?}",
            from.ip(),
            dir.as_str(),
            msg.as_str(),
            ai.as_str(),
            session.trust
        ));
        if answer == LinkAnswer::AcceptVerified {
            self.mark_session_verified(session);
        }
        answer != LinkAnswer::Decline
    }

    fn link_opened(&self, from: SocketAddr, link: &Link) {
        diag::log(format!("links: opened by {}", from.ip()));
        self.link.refresh();
        self.push(link_opened_notice(self.s, link));
    }

    fn message_request(
        &self,
        from: SocketAddr,
        offer: &Offer,
        _session: &SessionInfo,
        link: Option<&Link>,
        message: &Message,
    ) -> MessageAnswer {
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            diag::log(format!("links: message from {} declined (busy)", from.ip()));
            return MessageAnswer::Decline;
        };
        // "Don't ask again until Hoppy closes" (spec §8.3): for this link, or for this device
        // without a link; the core keeps it in memory ([`Links::stop_asking`]).
        let page = MessagePage::new(
            &offer.sender.name,
            kind_of(message.kind),
            &message.text,
            true,
        )
        .on_channel(offer.channel.as_deref().unwrap_or(""))
        .remembering(self.s, link.is_some());
        let answer = host::ask_message(&page, &DialogLive::new());
        diag::log(format!(
            "links: {} from {}: {answer:?}",
            message.kind.as_str(),
            from.ip()
        ));
        if answer == MessageAnswer::AcceptUntilExit {
            self.link.note_until_exit(&offer.sender.id, link);
        }
        if answer.accepted() {
            *lock(&self.accepted_text) = Some(message.text.clone());
        }
        answer
    }

    fn message_received(&self, from: SocketAddr, entry: &InboxEntry) {
        let Some(kind) = entry.kind.text_kind() else {
            return; // files notes (spec §8.5) are for channel readers; `finished` notifies
        };
        diag::log(format!(
            "links: {} #{} delivered from {}",
            entry.kind.as_str(),
            entry.seq,
            from.ip()
        ));
        let just_read = {
            let mut accepted = lock(&self.accepted_text);
            if accepted.as_deref() == Some(entry.text.as_str()) {
                *accepted = None;
                true
            } else {
                false
            }
        };
        if just_read {
            self.link.mark_seen(entry.seq);
        }
        self.link.refresh();
        if just_read {
            self.waker.wake(); // menu counts
            return;
        }
        let name = display_name(&entry.from_name);
        let title = match kind {
            TextKind::Prompt => self.s.prompt_received_title,
            _ => self.s.msg_received_title,
        };
        // "Prompt da PC-B · canale hoppy-website" (spec §8.5; the default channel shows none).
        let title = MessagePage::new(&name, kind_of(kind), "", false)
            .on_channel(&entry.channel)
            .titled(fill(title, &[("name", &name)]), self.s.italian);
        self.push(Notice {
            title,
            text: self.s.msg_received_text.to_owned(),
            error: false,
            action: BalloonAction::Message(entry.seq),
        });
    }
}

/// The blocking key-change warning (worker thread). "Forget device" removes the remembered
/// key so the next contact is New; the result is reported as a balloon.
pub(super) fn warn_key_changed(
    s: &'static Strings,
    trust: &Trust,
    id: &str,
    name: &str,
    notices: &Mutex<VecDeque<Notice>>,
    waker: &Waker,
) {
    let answer = host::show_dialog(&key_changed_dialog(s, name), &DialogLive::new());
    if answer != Some(BTN_FORGET) {
        return;
    }
    lock(notices).push_back(forget_device(s, trust, id, name));
    waker.wake();
}

/// Forgets a device (worker: file I/O); the balloon to show about it.
pub(super) fn forget_device(s: &Strings, trust: &Trust, id: &str, name: &str) -> Notice {
    let (title, error) = match trust.forget(id) {
        Ok(_) => {
            diag::log("trust: a device was forgotten");
            (fill(s.forgotten, &[("name", name)]), false)
        }
        Err(e) => {
            diag::log(format!(
                "trust: forgetting failed: {}",
                diag::error_kind(&e)
            ));
            (fill(s.forget_failed, &[("name", name)]), true)
        }
    };
    Notice {
        title,
        text: String::new(),
        error,
        action: BalloonAction::Nothing,
    }
}
