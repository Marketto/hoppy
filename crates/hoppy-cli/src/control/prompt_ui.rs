//! The `hoppy receive` console [`ControlUi`] (`PromptUi`) and the trust line of its questions.

use super::*;

/// The `hoppy receive` [`ControlUi`]: the same console/dialog question as the receiver's
/// other questions, one at a time (`asking` is shared with the receive handler).
pub struct PromptUi {
    /// Tests only (`hoppy receive --accept-control-links`): answer yes without asking.
    pub auto_yes: bool,
    pub asking: Arc<AtomicBool>,
    /// `--dir` (for `received`).
    pub receive_dir: Option<PathBuf>,
}

/// The trust line of a consent question, and the §8.4 warning when not verified.
pub fn trust_note(trust: Option<TrustState>, fingerprint: &str) -> String {
    let key: String = fingerprint
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    let key = if key.is_empty() {
        String::new()
    } else {
        format!(" (key {key}…)")
    };
    match trust {
        Some(TrustState::Verified) => format!("Security: verified device{key}."),
        Some(TrustState::Known) => format!(
            "Security: seen before, NOT verified{key}.\n⚠ Not verified: compare the 4 emoji \
             first (send it a file and check that both screens show the same 4 emoji)."
        ),
        Some(TrustState::KeyChanged) => {
            "Security: ⚠ its security key CHANGED: someone may be pretending to be it.".into()
        }
        Some(TrustState::New) | None => "Security: NEW device, never seen.\n⚠ Not verified: \
             compare the 4 emoji first (send it a file and check that both screens show the \
             same 4 emoji)."
            .into(),
    }
}

impl PromptUi {
    /// `remember`: also offer "don't ask again until Hoppy closes" (`scope` says for what).
    fn ask(&self, title: &str, body: &str, remember: Option<&str>) -> Consent {
        if self.auto_yes {
            println!("\n{body}\n→ allowed automatically (--accept-control-links)");
            return Consent::Yes;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ refused: another question is waiting for an answer");
            return Consent::No;
        };
        match remember {
            None => crate::platform::ask_accept(title, body).into(),
            Some(scope) => match crate::platform::ask_accept_remember(title, body, scope) {
                (false, _) => Consent::No,
                (true, false) => Consent::Yes,
                (true, true) => Consent::YesUntilExit,
            },
        }
    }
}

impl ControlUi for PromptUi {
    fn confirm_ai_link(
        &self,
        device: &Peer,
        terms: LinkTerms,
        requested_by: &str,
        trust: Option<TrustState>,
        fingerprint: &str,
    ) -> Consent {
        let body = format!(
            "{} asks to open a link with {} ({}): {}.\n{}\nThe other device will be asked too.",
            requester_label(requested_by),
            display_name(&device.device.name),
            display_platform(&device.device.platform),
            describe_link(terms),
            trust_note(trust, fingerprint),
        );
        let remember = (!fingerprint.is_empty()).then_some(
            "Don't ask again until Hoppy closes for links with this device with these same \
             options?",
        );
        self.ask("Hoppy — open a link?", &body, remember)
    }

    fn confirm_ai_files(&self, device: &Peer, ask: &AiFiles) -> Consent {
        let list = |body: &mut String, paths: &[PathBuf]| {
            for p in paths.iter().take(20) {
                body.push_str(&format!("\n  {}", crate::display_text(&shown_path(p), 200)));
            }
            if paths.len() > 20 {
                body.push_str(&format!("\n  … and {} more", paths.len() - 20));
            }
        };
        let via = match ask.link_ai {
            Some(ai) => format!("on a link with AI messages '{}'", ai.as_str()),
            None => "(its user will be asked too)".to_owned(),
        };
        let mut body = format!(
            "{} asks to send {} file(s) to {} {via}.",
            requester_label("ai"),
            ask.paths.len(),
            display_name(&device.device.name),
        );
        if !ask.outside.is_empty() {
            let project = match ask.project {
                Some(p) => format!(
                    "its project folder {}",
                    crate::display_text(&shown_path(p), 200)
                ),
                None => "a project folder (it gave none)".to_owned(),
            };
            body.push_str(&format!(
                "\n⚠ {} of them are OUTSIDE {project}: check that you want to share them:",
                ask.outside.len()
            ));
            list(&mut body, ask.outside);
            let inside = ask.paths.len() - ask.outside.len();
            if inside > 0 {
                body.push_str(&format!("\n  (+ {inside} from the project folder)"));
            }
        } else {
            body.push_str("\nFiles:");
            list(&mut body, ask.paths);
        }
        let remember = match (ask.can_remember, ask.outside.is_empty()) {
            (false, _) => None,
            (true, true) => Some(
                "Don't ask again until Hoppy closes for files the AI sends to this device on \
                 links?",
            ),
            (true, false) => Some(
                "Don't ask again until Hoppy closes for files the AI sends to this device from \
                 these same folders?",
            ),
        };
        self.ask("Hoppy — send files for an AI?", &body, remember)
    }

    fn notify(&self, text: &str) {
        println!("{text}");
    }

    fn receive_dir(&self) -> Option<PathBuf> {
        self.receive_dir.clone()
    }

    fn confirm_forget(&self, id: &str, entry: &TrustEntry, requested_by: &str) -> Consent {
        if self.auto_yes {
            return Consent::No; // the test bypass is for links only
        }
        let body = format!(
            "{} asks to forget {} (id {}, {}).\nIt becomes a new device: its next transfer is \
             asked again and it must be verified again.",
            requester_label(requested_by),
            display_name(&entry.name),
            crate::display_text(id, 64),
            if entry.verified {
                "verified"
            } else {
                "not verified"
            },
        );
        self.ask("Hoppy — forget a device?", &body, None)
            .allowed()
            .into()
    }

    fn can_confirm_code(&self) -> bool {
        !self.auto_yes
    }

    fn confirm_code(&self, device: &PeerKey, sas: &Sas) -> Consent {
        let body = format!(
            "An AI assistant shows you the verification code of your last connection with {}:\n\
             \n    {}   ({})\n\nDoes {} show the SAME 4 emoji for that connection? Answer yes \
             only if you compared them yourself.",
            display_name(&device.name),
            sas.text,
            sas.words(false).join(", "),
            display_name(&device.name),
        );
        self.ask("Hoppy — do the 4 emoji match?", &body, None)
            .allowed()
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_answers_offer_until_exit() {
        use crate::platform::console_answer;
        assert_eq!(console_answer("y\n"), (true, false));
        assert_eq!(console_answer("Sì"), (true, false));
        assert_eq!(console_answer("a"), (true, true));
        assert_eq!(console_answer("sempre"), (true, true));
        assert_eq!(console_answer(""), (false, false), "No is the default");
        assert_eq!(console_answer("maybe"), (false, false));
    }

    #[test]
    fn trust_note_warns_unless_verified() {
        assert!(trust_note(None, "").contains("compare the 4 emoji first"));
        assert!(trust_note(Some(TrustState::Known), "abcd").contains("compare the 4 emoji"));
        let v = trust_note(Some(TrustState::Verified), "abcd");
        assert!(!v.contains("compare") && v.contains("abcd"), "{v}");
    }
}
