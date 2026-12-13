//! ADR 0012 AI rules: `ai: off` links, trusted devices, files outside the AI's project
//! folder, and the "don't ask again until Hoppy closes" allowances.

use super::*;

/// A question the local user stopped ([`Consent::YesUntilExit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allow {
    /// `link_open` with exactly these options (files, messages and AI mode).
    Link(LinkTerms),
    /// AI `send_files` on an `ask` link (files inside the AI's project folder).
    Files,
    /// AI `send_text` on an `ask` link: separate from [`Allow::Files`], so silencing one
    /// question never silences the other.
    Text,
    /// AI `send_files` of files directly in this folder (canonical; not its subfolders)
    /// outside the AI's project folder.
    Folder(PathBuf),
}

/// `(what, device id, key fingerprint)` the local user allowed until this process exits.
/// Memory only; an empty id or fingerprint never matches, so a device whose key is not known
/// (or changed: the session would refuse it anyway) is always asked.
#[derive(Debug, Default)]
pub struct Allowances(std::sync::Mutex<Vec<(Allow, String, String)>>);

impl Allowances {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(Allow, String, String)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn allow(&self, what: Allow, id: &str, fingerprint: &str) {
        if id.is_empty() || fingerprint.is_empty() {
            return;
        }
        let mut st = self.lock();
        if !st
            .iter()
            .any(|(w, i, f)| *w == what && i == id && f == fingerprint)
        {
            st.push((what, id.to_owned(), fingerprint.to_owned()));
        }
    }

    pub fn allows(&self, what: &Allow, id: &str, fingerprint: &str) -> bool {
        !id.is_empty()
            && !fingerprint.is_empty()
            && self
                .lock()
                .iter()
                .any(|(w, i, f)| w == what && i == id && f == fingerprint)
    }
}

/// The AI session's project folder from a request (`project_root`, sent by `hoppy mcp`),
/// canonical. `None` when absent, not an existing folder, the root of a drive, the user's
/// home folder or one above it, or inside a hidden or secrets folder ([`is_secret_dir`]):
/// such a "project" would cover keys and personal files, so every file then counts as
/// outside the project. This guards against a prompt-injected AI using MCP, not against a
/// local client with a shell (ADR 0012).
pub fn project_root_arg(req: &Value) -> Option<PathBuf> {
    let raw = req["project_root"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    let root = fs::canonicalize(raw).ok().filter(|r| r.is_dir())?;
    root.parent()?;
    if let Some(home) = dirs::home_dir().and_then(|h| fs::canonicalize(h).ok())
        && home.starts_with(&root)
    {
        return None;
    }
    if is_secret_dir(&root) {
        return None;
    }
    Some(root)
}

/// Folders a project root may not be in: any hidden component (`.ssh`, `.gnupg`, `.aws`,
/// `.config`, `.kube`, …) or a well-known credentials folder (`AppData` with
/// `%APPDATA%\Microsoft\Credentials`, macOS `Library/Keychains`), ASCII case-insensitive.
fn is_secret_dir(path: &Path) -> bool {
    const SECRET: [&str; 3] = ["AppData", "Keychains", "Credentials"];
    path.components().any(|c| match c {
        std::path::Component::Normal(name) => {
            let name = name.to_string_lossy();
            name.starts_with('.') || SECRET.iter().any(|s| s.eq_ignore_ascii_case(&name))
        }
        _ => false,
    })
}

impl ControlState {
    /// ADR 0012: an AI may not use a link opened with `ai: off`, and without a link it may
    /// send only to a trusted device ([`Self::is_trusted`]; the other user is still asked).
    /// The `off` rule follows the device: a receive-only `ai: off` link is not used to send,
    /// yet it still forbids an AI the plain-offer fallback to that device (the link would
    /// otherwise even make the device count as trusted).
    pub(super) fn check_ai_allowed(
        &self,
        req: &Value,
        peer: &Peer,
        link: Option<&Link>,
    ) -> Result<()> {
        if requested_by(req) != "ai" {
            return Ok(());
        }
        let device_link = link
            .cloned()
            .or_else(|| self.links().table.for_peer(&peer.device.id));
        if let Some(l) = device_link.filter(|l| l.ai == LinkAi::Off) {
            bail!(
                "the link with {} was opened without AI use (ai: off): ask the user to open a \
                 link that allows it",
                display_name(&l.peer_name)
            );
        }
        match link {
            Some(_) => Ok(()),
            None if self.is_trusted(&peer.device.id) => Ok(()),
            None => bail!(
                "{} is a new device: an AI may send only to devices already used from this \
                 computer, or on an open link (ask the user to open one, or to send something \
                 to it first)",
                display_name(&peer.device.name)
            ),
        }
    }

    /// ADR 0012 (owner decision 2026-11-30): files an AI asks to send. Every path is
    /// canonicalized (symlinks and `..` resolved) and the canonical paths are what is sent, so
    /// a link cannot point elsewhere after the check. The local user is asked when a file is
    /// outside the AI's project folder ([`project_root_arg`]; none given = every file is
    /// outside), unless they said "don't ask again until Hoppy closes" for this device's key
    /// and that file's folder; and, as before, on a link whose AI mode is not `auto`, unless
    /// they said it for this device's key. A device forgotten since then (no longer in the
    /// trust store with that key) is asked again. Returns the paths to send.
    pub(super) fn confirm_ai_send(
        &self,
        req: &Value,
        peer: &Peer,
        link: Option<&Link>,
        paths: &[PathBuf],
    ) -> Result<Vec<PathBuf>> {
        let project = project_root_arg(req);
        let mut real = Vec::with_capacity(paths.len());
        for p in paths {
            let c =
                fs::canonicalize(p).with_context(|| format!("{} cannot be read", p.display()))?;
            if !c.is_file() {
                bail!("{} is not a file", p.display());
            }
            real.push(c);
        }
        let outside: Vec<PathBuf> = real
            .iter()
            .filter(|p| !project.as_ref().is_some_and(|r| p.starts_with(r)))
            .cloned()
            .collect();
        let mut folders: Vec<PathBuf> = outside
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        folders.sort();
        folders.dedup();
        let (id, fp) = match link {
            Some(l) => (l.peer_id.clone(), l.peer_fingerprint()),
            None => (peer.device.id.clone(), self.trust_of(&peer.device.id).1),
        };
        let known = !fp.is_empty() && self.trust_of(&id).1 == fp;
        let allowed = |what: Allow| known && self.allowed.allows(&what, &id, &fp);
        let ask_link = link.is_some_and(|l| l.ai != LinkAi::Auto);
        let need = (ask_link && !allowed(Allow::Files))
            || folders.iter().any(|f| !allowed(Allow::Folder(f.clone())));
        if need {
            let ask = AiFiles {
                paths: &real,
                outside: &outside,
                project: project.as_deref(),
                link_ai: link.map(|l| l.ai),
                can_remember: known,
            };
            match self.ui.confirm_ai_files(peer, &ask) {
                Consent::No => {
                    bail!("not sent: the user of this computer said no (or did not answer)")
                }
                // Without a known key there is nothing to bind the answer to.
                Consent::Yes | Consent::YesUntilExit if !known => {}
                Consent::Yes => {}
                Consent::YesUntilExit => {
                    if ask_link {
                        self.allowed.allow(Allow::Files, &id, &fp);
                    }
                    for f in folders {
                        self.allowed.allow(Allow::Folder(f), &id, &fp);
                    }
                }
            }
        }
        Ok(real)
    }

    /// ADR 0012 for `send_text` asked by an AI: the text is the AI's own content (nothing is
    /// read from disk), so there is no project-folder check; on a link whose AI mode is not
    /// `auto` the local user confirms it like files ([`ControlUi::confirm_ai_files`] with one
    /// row "name (N bytes, text)"), unless they said "don't ask again until Hoppy closes" for
    /// texts to this device's key ([`Allow::Text`], separate from files). On an `auto` link
    /// it is sent like `send_message`: the content comes from the AI, which is what `auto`
    /// means. Without a link the other user is asked anyway.
    pub(super) fn confirm_ai_text(
        &self,
        peer: &Peer,
        link: Option<&Link>,
        name: &str,
        bytes: u64,
    ) -> Result<()> {
        let Some(l) = link.filter(|l| l.ai != LinkAi::Auto) else {
            return Ok(());
        };
        let (id, fp) = (l.peer_id.clone(), l.peer_fingerprint());
        let known = !fp.is_empty() && self.trust_of(&id).1 == fp;
        if known && self.allowed.allows(&Allow::Text, &id, &fp) {
            return Ok(());
        }
        let row = [PathBuf::from(format!("{name} ({bytes} bytes, text)"))];
        let ask = AiFiles {
            paths: &row,
            outside: &[],
            project: None,
            link_ai: Some(l.ai),
            can_remember: known,
        };
        match self.ui.confirm_ai_files(peer, &ask) {
            Consent::No => bail!("not sent: the user of this computer said no (or did not answer)"),
            Consent::YesUntilExit if known => self.allowed.allow(Allow::Text, &id, &fp),
            Consent::Yes | Consent::YesUntilExit => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::test_util::*;
    use std::sync::Mutex;

    #[test]
    fn requester_and_ai_rule() {
        assert_eq!(requested_by(&json!({"requested_by": "ai"})), "ai");
        assert_eq!(requested_by(&json!({"requested_by": "root"})), "cli");
        assert_eq!(requested_by(&json!({})), "cli");
        let st = state();
        let mut l = Link::new(
            "00112233445566778899aabbccddeeff",
            "p",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Off,
            true,
        );
        let peer = Peer {
            device: device("p", "Peer"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let stranger = Peer {
            device: device("q", "Stranger"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let ai = json!({"requested_by": "ai"});
        assert!(st.check_ai_allowed(&ai, &peer, Some(&l)).is_err());
        assert!(
            st.check_ai_allowed(&json!({}), &peer, Some(&l)).is_ok(),
            "the CLI may"
        );
        l.ai = LinkAi::Ask;
        assert!(st.check_ai_allowed(&ai, &peer, Some(&l)).is_ok());
        // No link: an AI sends only to trusted devices (the other user is still asked).
        let e = st.check_ai_allowed(&ai, &stranger, None).unwrap_err();
        assert!(e.to_string().contains("new device"), "{e}");
        assert!(st.check_ai_allowed(&json!({}), &stranger, None).is_ok());
        pin(&st, "q", "Stranger", "ff00");
        assert!(st.check_ai_allowed(&ai, &stranger, None).is_ok());
        // A receive-only `ai: off` link: nothing to send on (`sending_link` is None), but an AI
        // still may not fall back to a plain offer to that device; the CLI may.
        let recv_off = Link::new(
            "ffeeddccbbaa99887766554433221100",
            "p",
            "Peer",
            [1; 32],
            LinkDir::RecvOnly,
            LinkAi::Off,
            true,
        );
        st.links().table.insert(recv_off).unwrap();
        let e = st.check_ai_allowed(&ai, &peer, None).unwrap_err();
        assert!(e.to_string().contains("ai: off"), "{e}");
        assert!(st.check_ai_allowed(&json!({}), &peer, None).is_ok());
        st.links()
            .table
            .set_ai("ffeeddccbbaa99887766554433221100", LinkAi::Ask);
        assert!(
            st.check_ai_allowed(&ai, &peer, None).is_ok(),
            "ask: allowed"
        );
    }

    /// A temporary folder that can be a project root (`tempfile`'s default `.tmp…` name is
    /// hidden, so it never counts as a project). On Windows the system temp folder is under
    /// `AppData`, which never counts as a project either, so it goes under `target/`.
    fn project_tmp() -> tempfile::TempDir {
        let mut b = tempfile::Builder::new();
        b.prefix("hoppy-proj");
        if cfg!(windows) {
            let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-projects");
            fs::create_dir_all(&base).unwrap();
            b.tempdir_in(base).unwrap()
        } else {
            b.tempdir().unwrap()
        }
    }

    /// A prompt-injected AI cannot declare a hidden or secrets folder its "project".
    #[test]
    fn project_root_refuses_hidden_and_secret_folders() {
        let tmp = project_tmp();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let ok = base.join("site");
        fs::create_dir_all(&ok).unwrap();
        assert_eq!(project_root_arg(&json!({"project_root": ok})), Some(ok));
        for bad in [
            ".ssh",
            ".gnupg/private",
            "work/.config/app",
            ".aws",
            ".kube",
            "Library/Keychains",
            "AppData/Roaming/Microsoft/Credentials",
            "appdata/x",
        ] {
            let dir = base.join(bad);
            fs::create_dir_all(&dir).unwrap();
            assert_eq!(
                project_root_arg(&json!({"project_root": dir})),
                None,
                "{bad}"
            );
        }
        // The hidden folder's real path counts, not the name it was given.
        #[cfg(unix)]
        {
            let alias = base.join("innocent");
            std::os::unix::fs::symlink(base.join(".ssh"), &alias).unwrap();
            assert_eq!(project_root_arg(&json!({"project_root": alias})), None);
        }
    }

    #[test]
    fn ai_files_on_an_ask_link_need_the_local_user() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let _n = neighbour(&st, "peer-id", "Peer");
        wait_peers(&st, 1);
        let link = Link::new(
            "00112233445566778899aabbccddeeff",
            "peer-id",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Ask,
            true,
        );
        st.links().table.insert(link).unwrap();
        let dir = project_tmp();
        let f = dir.path().join("a.txt");
        fs::write(&f, b"x").unwrap();
        // Inside the project folder: asked only because the link is `ask`.
        let req = json!({"cmd": "send_files", "to": "Peer", "paths": [f], "requested_by": "ai",
                         "project_root": dir.path()});
        let r = st.handle(&req);
        assert!(r["error"].as_str().unwrap().contains("said no"), "{r}");
        assert_eq!(*ui.asked.lock().unwrap(), ["files:peer-id:ask:1::false"]);
    }

    /// `send_text` from an AI: its own content, so no project folder is needed, but an `ask`
    /// link still asks here first (one row); an `auto` link does not; bad texts and names are
    /// refused before anything is asked or written.
    #[test]
    fn ai_text_follows_the_link_rules_without_a_project() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let _n = neighbour(&st, "peer-id", "Peer");
        wait_peers(&st, 1);
        let mut link = Link::new(
            "00112233445566778899aabbccddeeff",
            "peer-id",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Ask,
            true,
        );
        st.links().table.insert(link.clone()).unwrap();
        let ask = |text: &str, name: Value| {
            st.handle(
                &json!({"cmd": "send_text", "to": "Peer", "text": text, "name": name,
                              "requested_by": "ai"}),
            )
        };
        let r = ask("ciao", json!("nota"));
        assert!(r["error"].as_str().unwrap().contains("said no"), "{r}");
        assert_eq!(*ui.asked.lock().unwrap(), ["files:peer-id:ask:1::false"]);
        // Refused before any question.
        for (text, name, why) in [
            ("", json!("a"), "empty"),
            ("x", json!(".."), "file name"),
            ("x", json!(7), "string"),
        ] {
            let r = ask(text, name);
            assert!(r["error"].as_str().unwrap().contains(why), "{r}");
        }
        let big = "x".repeat(crate::textfile::MAX_TEXT_BYTES + 1);
        let r = ask(&big, Value::Null);
        assert!(r["error"].as_str().unwrap().contains("1 MiB"), "{r}");
        assert_eq!(ui.asked.lock().unwrap().len(), 1);
        // `auto`, or no link (the other user is asked): no question here.
        let peer = Peer {
            device: device("peer-id", "Peer"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        link.ai = LinkAi::Auto;
        assert!(st.confirm_ai_text(&peer, Some(&link), "n.txt", 4).is_ok());
        assert!(st.confirm_ai_text(&peer, None, "n.txt", 4).is_ok());
        assert_eq!(ui.asked.lock().unwrap().len(), 1, "not asked");
        // "Yes" on an ask link sends.
        link.ai = LinkAi::Ask;
        *ui.answer.lock().unwrap() = Consent::Yes;
        assert!(st.confirm_ai_text(&peer, Some(&link), "n.txt", 4).is_ok());
        assert_eq!(ui.asked.lock().unwrap().len(), 2);
        // No link and a new device: refused for an AI, as for files.
        let _m = neighbour(&st, "new-id", "Newbie");
        wait_peers(&st, 2);
        let r = st.handle(&json!({"cmd": "send_text", "to": "new-id", "text": "x",
                                  "requested_by": "ai"}));
        assert!(r["error"].as_str().unwrap().contains("new device"), "{r}");
    }

    /// ADR 0012 (owner decision 2026-11-30): an AI sends silently only files whose canonical
    /// path is inside its project folder; symlinks and `..` cannot escape it; "don't ask
    /// again" is per (device key, folder).
    #[test]
    fn ai_files_outside_the_project_need_the_local_user() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let fp = "ab".repeat(16);
        pin(&st, "peer-id", "Peer", &fp);
        pin(&st, "other-id", "Other", &"cd".repeat(16));
        let peer = |id: &str| Peer {
            device: device(id, "Peer"),
            ..Peer::at("127.0.0.1:1".parse().unwrap())
        };
        let tmp = project_tmp();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let (proj, out) = (base.join("proj"), base.join("secrets"));
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::create_dir_all(out.join("deeper")).unwrap();
        let inside = proj.join("src").join("a.txt");
        let key = out.join("id_ed25519");
        let key2 = out.join("token.txt");
        let deeper = out.join("deeper").join("x.txt");
        for f in [&inside, &key, &key2, &deeper] {
            fs::write(f, b"x").unwrap();
        }
        let ask = |paths: &[&Path], root: Option<&Path>, who: &str, link: Option<&Link>| {
            let mut req = json!({"requested_by": "ai"});
            if let Some(r) = root {
                req["project_root"] = json!(r);
            }
            let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
            st.confirm_ai_send(&req, &peer(who), link, &paths)
        };
        let asked = || ui.asked.lock().unwrap().drain(..).collect::<Vec<_>>();

        // Inside the project, no link: no local question (the other user is asked).
        let sent = ask(&[&inside], Some(&proj), "peer-id", None).unwrap();
        assert_eq!(sent, std::slice::from_ref(&inside));
        assert!(asked().is_empty());
        // Outside: asked, the outside file listed; "no" stops it.
        let e = ask(&[&inside, &key], Some(&proj), "peer-id", None).unwrap_err();
        assert!(e.to_string().contains("said no"), "{e}");
        assert_eq!(asked(), ["files:peer-id:none:2:id_ed25519:true"]);
        // `..` and a symlink inside the project that points out of it do not escape.
        let dotdot = proj
            .join("src")
            .join("..")
            .join("..")
            .join("secrets/id_ed25519");
        assert!(ask(&[&dotdot], Some(&proj), "peer-id", None).is_err());
        assert_eq!(asked(), ["files:peer-id:none:1:id_ed25519:true"]);
        #[cfg(unix)]
        {
            let link = proj.join("innocent.txt");
            std::os::unix::fs::symlink(&key, &link).unwrap();
            assert!(ask(&[&link], Some(&proj), "peer-id", None).is_err());
            assert_eq!(asked(), ["files:peer-id:none:1:id_ed25519:true"]);
            // A project root that is itself a symlink is resolved too.
            let alias = base.join("alias");
            std::os::unix::fs::symlink(&proj, &alias).unwrap();
            assert!(ask(&[&inside], Some(&alias), "peer-id", None).is_ok());
            assert!(asked().is_empty());
        }
        // No project folder (an older client), or a useless one: everything is outside.
        for root in [None, Some(Path::new("/")), Some(&base.join("missing"))] {
            assert!(ask(&[&inside], root, "peer-id", None).is_err());
            assert_eq!(asked(), ["files:peer-id:none:1:a.txt:true"], "{root:?}");
        }
        if let Some(home) = dirs::home_dir() {
            assert!(project_root_arg(&json!({"project_root": home})).is_none());
        }

        // "Don't ask again" covers that folder for that device key only.
        *ui.answer.lock().unwrap() = Consent::YesUntilExit;
        assert!(ask(&[&key], Some(&proj), "peer-id", None).is_ok());
        assert_eq!(asked().len(), 1);
        *ui.answer.lock().unwrap() = Consent::No;
        assert!(ask(&[&key2, &inside], Some(&proj), "peer-id", None).is_ok());
        assert!(asked().is_empty(), "same folder, same device");
        assert!(ask(&[&deeper], Some(&proj), "peer-id", None).is_err());
        assert_eq!(asked().len(), 1, "a subfolder is another folder");
        assert!(ask(&[&key], Some(&proj), "other-id", None).is_err());
        assert_eq!(asked().len(), 1, "another device");
        // A device that is not known: asked, without "don't ask again".
        assert!(ask(&[&key], Some(&proj), "stranger", None).is_err());
        assert_eq!(asked(), ["files:stranger:none:1:id_ed25519:false"]);

        // Links: `auto` is silent only inside the project; `ask` always asks.
        let mut l = Link::new(
            "00112233445566778899aabbccddeeff",
            "other-id",
            "Other",
            [7; 32],
            LinkDir::Both,
            LinkAi::Auto,
            true,
        );
        assert!(ask(&[&inside], Some(&proj), "other-id", Some(&l)).is_ok());
        assert!(asked().is_empty());
        assert!(ask(&[&key], Some(&proj), "other-id", Some(&l)).is_err());
        assert_eq!(asked(), ["files:other-id:auto:1:id_ed25519:false"]);
        l.ai = LinkAi::Ask;
        assert!(ask(&[&inside], Some(&proj), "other-id", Some(&l)).is_err());
        assert_eq!(asked(), ["files:other-id:ask:1::false"]);
    }

    /// "Don't ask again until Hoppy closes": AI files on an `ask` link with that device's key
    /// are not asked again; another key, or a link opening, still is.
    #[test]
    fn until_exit_skips_the_question_for_the_same_key_only() {
        let ui = Arc::new(FakeUi {
            answer: Mutex::new(Consent::YesUntilExit),
            ..FakeUi::default()
        });
        let st = state_with(ui.clone());
        let _n = neighbour(&st, "peer-id", "Peer");
        wait_peers(&st, 1);
        let link = Link::new(
            "00112233445566778899aabbccddeeff",
            "peer-id",
            "Peer",
            [1; 32],
            LinkDir::Both,
            LinkAi::Ask,
            true,
        );
        st.links().table.insert(link.clone()).unwrap();
        // Remembered only while the device stays in the trust store with that key.
        st.local
            .trust
            .pin(&hoppy_core::trust::PeerKey::new(
                &device("peer-id", "Peer"),
                link.peer_fingerprint(),
            ))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        fs::write(&f, b"x").unwrap();
        let req = json!({"cmd": "send_files", "to": "Peer", "paths": [f], "requested_by": "ai"});
        // Allowed (the send itself fails: nobody listens there), then not asked again.
        for _ in 0..2 {
            let r = st.handle(&req);
            assert!(
                !r["error"].as_str().unwrap_or("").contains("said no"),
                "{r}"
            );
        }
        assert_eq!(ui.asked.lock().unwrap().len(), 1);
        // The same id with another key (a new link record): asked again.
        st.links()
            .table
            .insert(Link {
                peer_key: [2; 32],
                ..link
            })
            .unwrap();
        st.handle(&req);
        assert_eq!(ui.asked.lock().unwrap().len(), 2);
        // Empty ids / fingerprints never match.
        let a = Allowances::default();
        a.allow(Allow::Files, "x", "");
        assert!(!a.allows(&Allow::Files, "x", ""));
        let both = LinkTerms::DEFAULT;
        a.allow(Allow::Link(both), "x", "fp");
        assert!(a.allows(&Allow::Link(both), "x", "fp"));
        // Spec §8.6: files, messages and AI mode must all match.
        for other in [
            LinkTerms {
                ai: LinkAi::Auto,
                ..both
            },
            LinkTerms {
                files: LinkDir::SendOnly,
                ..both
            },
            LinkTerms {
                messages: LinkDir::None,
                ..both
            },
        ] {
            assert!(!a.allows(&Allow::Link(other), "x", "fp"), "{other:?}");
        }
        assert!(!a.allows(&Allow::Files, "x", "fp"));
        assert!(!a.allows(&Allow::Link(both), "x", "other"));
        // Texts and files are separate allowances.
        a.allow(Allow::Text, "x", "fp");
        assert!(a.allows(&Allow::Text, "x", "fp"));
        assert!(!a.allows(&Allow::Files, "x", "fp"));
        a.allow(Allow::Files, "y", "fp");
        assert!(!a.allows(&Allow::Text, "y", "fp"));
    }
}
