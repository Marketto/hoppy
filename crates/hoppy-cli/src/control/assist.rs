//! Commands for AI assistants (the MCP tools `status`, `list_received`,
//! `list_trusted_devices`, `forget_device`, `get_verification_code`, `check_for_updates`,
//! `get_settings` / `set_settings`). None of them accepts an offer, marks a device verified or
//! skips a question: forgetting asks the local user (default no); a verification code is only
//! **shown**, and the human alone says whether it matches the other screen
//! ([`ControlUi::confirm_code`], default no); an update is only reported, never installed;
//! settings are limited to the theme and the delivery sound.

use super::commands::{requested_by, str_arg, unix};
use super::*;
use hoppy_core::{SAS_EMOJI, SessionInfo};

/// A code older than this is not given out: the other screen no longer shows it.
pub const CODE_MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// `update` reuses its own check this long (the tray's answer is always reused).
pub const UPDATE_CACHE: Duration = Duration::from_secs(60 * 60);
/// Two network checks of `update` are at least this far apart, whether the last one worked
/// or failed (`refresh: true` only shortens [`UPDATE_CACHE`] to this; no hammering of the
/// server).
pub const UPDATE_MIN_GAP: Duration = Duration::from_secs(10 * 60);
/// `received` lists at most this many files.
pub const MAX_RECEIVED: u64 = 100;
/// `received` looks at most at this many folder entries.
const SCAN_LIMIT: usize = 10_000;
/// The settings an AI may change: `theme` ([`crate::theme::Theme`] ids, or `system`) and
/// `sound` (the delivery jingle).
pub const SETTINGS: [&str; 2] = ["theme", "sound"];
/// How the user installs an update (an AI never does).
pub const INSTALL_HOW: &str = "Only the user can install it: Hoppy's menu (tray icon) → \
\"Update to …\", or download it from https://marketto.github.io/hoppy/";

/// The 4 emoji of a session (spec §7.6), kept for [`CODE_MAX_AGE`] for `verify_code`.
#[derive(Debug, Clone)]
pub struct SeenCode {
    pub key: PeerKey,
    pub sas: Sas,
    pub at: Instant,
}

/// JSON view of an [`UpdateStatus`].
pub fn update_json(u: &UpdateStatus) -> Value {
    json!({
        "current": crate::update::CURRENT_VERSION,
        "available": u.latest.is_some(),
        "latest": u.latest,
        "checked_unix": u.checked_unix,
        "how_to_install": u.latest.as_ref().map(|_| INSTALL_HOW),
    })
}

/// The answer for a check result; a failure says when the next attempt may run (`wait`).
fn update_answer(current: &str, r: &Result<UpdateStatus, String>, wait: Option<Duration>) -> Value {
    match r {
        Ok(u) => update_json(u),
        Err(e) => json!({"current": current, "available": Value::Null, "error": e,
            "retry_after_seconds": wait.map(|w| w.as_secs())}),
    }
}

/// Holds an [`AtomicBool`] flag while alive (released on drop, panics included).
struct Busy<'a>(&'a AtomicBool);

impl<'a> Busy<'a> {
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Busy(flag))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// HTTPS through the platform backend (WinHTTP, curl/wget, NSURLSession).
struct PlatformHttp;

impl crate::update::Http for PlatformHttp {
    fn get(&self, url: &str, sink: &mut crate::update::HttpSink<'_>) -> Result<()> {
        crate::platform::ui::http_get(url, crate::update::USER_AGENT, sink)
    }
}

/// A theme argument: a [`crate::theme::Theme`] id, or `system` / `""` (follow the system,
/// stored as `""`).
pub fn theme_arg(raw: &str) -> Result<String> {
    let t = raw.trim().to_lowercase();
    if t.is_empty() || t == "system" {
        return Ok(String::new());
    }
    match crate::theme::Theme::from_id(&t) {
        Some(theme) => Ok(theme.id().to_owned()),
        None => bail!("\"theme\" is one of {}", theme_names().join(", ")),
    }
}

/// Every accepted theme value, `system` last.
pub fn theme_names() -> Vec<&'static str> {
    let mut v: Vec<&str> = crate::theme::Theme::ALL.iter().map(|t| t.id()).collect();
    v.push("system");
    v
}

impl ControlState {
    pub(super) fn note_progress(&self, p: Progress) {
        if let Progress::Session(s) = p {
            self.note_session(&s);
        }
    }

    /// Keeps the code of an encrypted session for `verify_code`.
    pub(super) fn note_session(&self, s: &SessionInfo) {
        if let (Some(key), Some(sas)) = (&s.peer, &s.sas) {
            self.codes.lock().unwrap_or_else(|e| e.into_inner()).insert(
                key.id.clone(),
                SeenCode {
                    key: key.clone(),
                    sas: sas.clone(),
                    at: Instant::now(),
                },
            );
        }
    }

    /// The UI's receive folder, else `Downloads/Hoppy`.
    pub(super) fn receive_dir(&self) -> Option<PathBuf> {
        self.ui
            .receive_dir()
            .or_else(|| crate::default_receive_dir().ok())
    }

    /// An update answer without the network: the UI's, else a recent own check.
    pub(super) fn update_known(&self) -> Option<UpdateStatus> {
        self.ui.update_status().or_else(|| {
            self.update_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|(at, _)| at.elapsed() < UPDATE_CACHE)
                .and_then(|(_, u)| u.as_ref().ok().cloned())
        })
    }

    /// `received {limit}`: the newest regular files of the receive folder (not hidden, not
    /// `.hoppy-part`, symlinks skipped), newest first; read-only. `from` is known for files
    /// that arrived on a channel while this Hoppy runs (its inbox notes).
    pub(super) fn received(&self, req: &Value) -> Result<Value> {
        let limit = req["limit"].as_u64().unwrap_or(20).clamp(1, MAX_RECEIVED) as usize;
        let dir = self.receive_dir().context("no receive folder")?;
        let shown = shown_path(&dir);
        let entries = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"dir": shown, "files": []}));
            }
            Err(e) => return Err(e).with_context(|| format!("reading {shown}")),
        };
        let mut files = Vec::new();
        for e in entries.take(SCAN_LIMIT).flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.ends_with(".hoppy-part") {
                continue;
            }
            // `DirEntry::metadata` does not follow symlinks.
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            files.push((meta.modified().ok(), name, meta.len()));
        }
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        files.truncate(limit);
        let notes = self.links().inbox.since(0);
        let list: Vec<Value> = files
            .iter()
            .map(|(modified, name, size)| {
                let path = dir.join(name);
                let from = notes.iter().rev().find(|n| match &n.kind {
                    InboxKind::Files { names, dir: d } => names.iter().any(|x| d.join(x) == path),
                    _ => false,
                });
                json!({
                    "name": crate::display_file_name(name),
                    "size": size,
                    "modified_unix": modified.map(unix),
                    "path": shown_path(&path),
                    "from_name": from.map(|n| n.from_name.clone()),
                    "from_id": from.map(|n| n.from_id.clone()),
                    "channel": from.map(|n| n.channel.clone()),
                })
            })
            .collect();
        Ok(json!({"dir": shown, "files": list}))
    }

    /// `trusted`: the devices this one remembers (trust store).
    pub(super) fn trusted(&self) -> Value {
        let store = self.local.trust.snapshot();
        let online: Vec<String> = self
            .discovery
            .peers()
            .into_iter()
            .map(|p| p.device.id)
            .collect();
        let list: Vec<Value> = store
            .peers
            .iter()
            .map(|(id, e)| {
                json!({
                    "id": id,
                    "name": e.name,
                    "verified": e.verified,
                    "first_seen_unix": e.first_seen,
                    "key": e.fingerprint.chars().take(16).collect::<String>(),
                    "online": online.contains(id),
                    "link_id": self.links().table.for_peer(id).map(|l| l.id),
                })
            })
            .collect();
        json!({"devices": list})
    }

    /// A remembered device by exact id, else by (case-insensitive) name when only one has it.
    fn find_remembered(&self, wanted: &str) -> Result<(String, TrustEntry)> {
        let store = self.local.trust.snapshot();
        if let Some(e) = store.peers.get(wanted) {
            return Ok((wanted.to_owned(), e.clone()));
        }
        let w = wanted.to_lowercase();
        let named: Vec<_> = store
            .peers
            .iter()
            .filter(|(_, e)| e.name.to_lowercase() == w)
            .collect();
        match named.as_slice() {
            [(id, e)] => Ok(((*id).clone(), (*e).clone())),
            [] => bail!(
                "no remembered device {:?} (see list_trusted_devices / `hoppy trust`)",
                display_name(wanted)
            ),
            _ => bail!(
                "several remembered devices are called {:?}: use the id",
                display_name(wanted)
            ),
        }
    }

    /// `forget {device}`: the local user confirms (default no); then the device is new again:
    /// its key, its "don't ask again" message allowance and its links (here) are gone.
    pub(super) fn forget(&self, req: &Value) -> Result<Value> {
        let (id, entry) = self.find_remembered(str_arg(req, "device")?)?;
        if !self
            .ui
            .confirm_forget(&id, &entry, requested_by(req))
            .allowed()
        {
            bail!("not forgotten: the user of this computer said no (or did not answer)");
        }
        self.local.trust.forget(&id).map_err(|e| anyhow!(e))?;
        self.links().message_trust.revoke(&id);
        let ended = self.links().table.end_peer(&id, LinkEnd::Closed);
        for l in &ended {
            self.ui.link_closed(l);
        }
        self.codes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        Ok(json!({"forgotten": id, "device_name": entry.name, "links_closed": ended.len()}))
    }

    /// `verify_code {device}`: the 4 emoji of the last session this channel ran with the
    /// device (a link opening or an asked offer: the other screen showed them), for the human
    /// to compare. When the UI can, it asks the local user ("They match" → verified); this
    /// command itself never marks anything.
    pub(super) fn verify_code(&self, req: &Value) -> Result<Value> {
        let wanted = str_arg(req, "device")?;
        let id = match self.find_remembered(wanted) {
            Ok((id, _)) => id,
            // A device never remembered: only by exact id.
            Err(e) => {
                let codes = self.codes.lock().unwrap_or_else(|e| e.into_inner());
                if codes.contains_key(wanted) {
                    wanted.to_owned()
                } else {
                    return Err(e);
                }
            }
        };
        let (trust, fingerprint) = self.trust_of(&id);
        let seen = self
            .codes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .filter(|c| c.at.elapsed() < CODE_MAX_AGE)
            .cloned();
        if trust == Some(TrustState::Verified) && seen.is_none() {
            return Ok(json!({"device_id": id, "verified": true,
                "instructions": "Already verified on this computer: nothing to compare."}));
        }
        let Some(seen) = seen else {
            bail!(
                "no verification code for this device yet: the 4 emoji belong to one connection. \
                 Open a link with it (open_link) or send it something it must accept; both \
                 screens then show the same 4 emoji, and this tool returns them for 30 minutes"
            );
        };
        if !fingerprint.is_empty() && fingerprint != seen.key.fingerprint {
            bail!("the device's key changed since that connection: do not trust it");
        }
        let name = display_name(&seen.key.name);
        let shown = self.ui.can_confirm_code() && self.ask_code(&seen);
        let instructions = format!(
            "Show these 4 emoji to your user and ask them to compare them with the ones {name} \
             showed for the same connection. Only the user decides: {} Never say they match \
             yourself. If they differ, someone may be pretending to be {name}: the user should \
             not trust it.",
            if shown {
                "Hoppy is asking them on this computer now (\"They match\" / \"Not now\")."
            } else {
                "they confirm in Hoppy's window, or in a terminal with `hoppy trust verify`."
            }
        );
        let item = |i: &u8| &SAS_EMOJI[usize::from(*i)];
        Ok(json!({
            "device_id": id,
            "device_name": seen.key.name,
            "emoji": seen.sas.text,
            "names_en": seen.sas.emoji.iter().map(|i| item(i).en).collect::<Vec<_>>(),
            "names_it": seen.sas.emoji.iter().map(|i| item(i).it).collect::<Vec<_>>(),
            "age_seconds": seen.at.elapsed().as_secs(),
            "verified": trust == Some(TrustState::Verified),
            "confirm_shown": shown,
            "instructions": instructions,
        }))
    }

    /// Asks the local user about `seen` on a thread (one question at a time); "They match"
    /// marks the device verified (spec §7.6, local only). `false` if a question is open.
    fn ask_code(&self, seen: &SeenCode) -> bool {
        if self.code_asking.swap(true, Ordering::SeqCst) {
            return true;
        }
        let (ui, trust, flag, seen) = (
            self.ui.clone(),
            self.local.trust.clone(),
            self.code_asking.clone(),
            seen.clone(),
        );
        let spawned = thread::Builder::new()
            .name("hoppy-verify".into())
            .spawn(move || {
                if ui.confirm_code(&seen.key, &seen.sas).allowed() {
                    let name = display_name(&seen.key.name);
                    let saved = trust.mark_verified(&seen.key).map_err(|e| e.to_string());
                    ui.code_verified(&name, saved);
                }
                flag.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.code_asking.store(false, Ordering::SeqCst);
        }
        spawned.is_ok()
    }

    /// `update {refresh?}`: availability only. The UI's last check, else this channel's own
    /// (cached [`UPDATE_CACHE`]; `refresh` checks again after [`UPDATE_MIN_GAP`]).
    pub(super) fn update(&self, req: &Value) -> Value {
        let current = crate::update::CURRENT_VERSION;
        self.update_with(req, current, &|| {
            crate::update::check(&PlatformHttp, current).map(|r| r.map(|r| r.version.to_string()))
        })
    }

    /// [`Self::update`] with `check` (`Ok(Some(version))`: newer available) instead of the
    /// network (tests). Every attempt, failed ones too, is remembered: the next network
    /// check comes [`UPDATE_MIN_GAP`] later at the earliest, and only one runs at a time.
    pub(super) fn update_with(
        &self,
        req: &Value,
        current: &str,
        check: &dyn Fn() -> Result<Option<String>>,
    ) -> Value {
        let refresh = req["refresh"].as_bool() == Some(true);
        if let Some(u) = self.ui.update_status() {
            return update_json(&u);
        }
        let last = self
            .update_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((at, r)) = &last {
            let gap = match r {
                Ok(_) if !refresh => UPDATE_CACHE,
                _ => UPDATE_MIN_GAP,
            };
            if at.elapsed() < gap {
                return update_answer(current, r, Some(gap.saturating_sub(at.elapsed())));
            }
        }
        if crate::update::is_dev_version(current) {
            return json!({"current": current, "available": false,
                          "note": "development build: it does not look for updates"});
        }
        let Some(_busy) = Busy::take(&self.update_busy) else {
            return match &last {
                Some((_, r)) => update_answer(current, r, None),
                None => json!({"current": current, "available": Value::Null,
                    "error": "a check is already running: ask again in a minute"}),
            };
        };
        let result = check()
            .map(|latest| UpdateStatus {
                latest,
                checked_unix: unix(std::time::SystemTime::now()),
            })
            .map_err(|e| crate::display_text(&format!("cannot check now: {e:#}"), 300));
        *self.update_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), result.clone()));
        update_answer(current, &result, Some(UPDATE_MIN_GAP))
    }

    fn device_file(&self) -> Result<PathBuf> {
        let dir = match &self.state_dir {
            Some(d) => d.clone(),
            None => config::state_dir()?,
        };
        Ok(dir.join("device.json"))
    }

    fn read_identity(&self) -> Result<(PathBuf, config::Identity)> {
        let path = self.device_file()?;
        let raw =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let identity = serde_json::from_str(&raw).context("device.json is not valid")?;
        Ok((path, identity))
    }

    /// `settings`: the preferences an AI may see and change ([`SETTINGS`]).
    pub(super) fn settings(&self) -> Result<Value> {
        let (_, id) = self.read_identity()?;
        Ok(settings_json(&id))
    }

    /// `settings_set {theme?, sound?}`: only these; `device.json` is re-read and replaced
    /// atomically (unique temp file + rename), every other field kept.
    pub(super) fn settings_set(&self, req: &Value) -> Result<Value> {
        let theme = match &req["theme"] {
            Value::Null => None,
            Value::String(t) => Some(theme_arg(t)?),
            _ => bail!("\"theme\" is a string"),
        };
        let sound = match &req["sound"] {
            Value::Null => None,
            Value::Bool(b) => Some(*b),
            _ => bail!("\"sound\" is true or false"),
        };
        if theme.is_none() && sound.is_none() {
            bail!("nothing to change: give \"theme\" and/or \"sound\"");
        }
        let (path, mut id) = self.read_identity()?;
        if let Some(t) = theme {
            id.theme = t;
        }
        if let Some(s) = sound {
            id.music = s;
        }
        let dir = path.parent().context("no settings folder")?;
        let tmp = dir.join(format!(
            ".device.json.{}.{}.tmp",
            std::process::id(),
            &new_token()[..8]
        ));
        fs::write(&tmp, serde_json::to_vec_pretty(&id)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("replacing {}", path.display()));
        }
        self.ui.settings_changed();
        Ok(settings_json(&id))
    }
}

fn settings_json(id: &config::Identity) -> Value {
    json!({
        "theme": if id.theme.is_empty() { "system" } else { id.theme.as_str() },
        "themes": theme_names(),
        "sound": id.music,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::test_util::*;
    use hoppy_core::PeerKey;

    fn with_dir(ui: Arc<FakeUi>, dir: &Path) -> ControlState {
        let st = Arc::try_unwrap(state_with(ui)).ok().unwrap();
        st.with_state_dir(dir.to_path_buf())
    }

    #[test]
    fn received_lists_newest_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox = tmp.path().join("in");
        fs::create_dir(&inbox).unwrap();
        let ui = Arc::new(FakeUi::default());
        *ui.dir.lock().unwrap() = Some(inbox.clone());
        let st = with_dir(ui, tmp.path());
        let r = st.handle(&json!({"cmd": "received"}));
        assert_eq!(r["files"], json!([]), "{r}");
        for (i, n) in ["old.txt", "new.txt", ".hidden", "x.hoppy-part"]
            .iter()
            .enumerate()
        {
            fs::write(inbox.join(n), vec![b'a'; i + 1]).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        fs::create_dir(inbox.join("folder")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", inbox.join("link")).unwrap();
        let r = st.handle(&json!({"cmd": "received", "limit": 1}));
        assert_eq!(r["files"].as_array().unwrap().len(), 1);
        assert_eq!(r["files"][0]["name"], "new.txt");
        assert_eq!(r["files"][0]["size"], 2);
        let r = st.handle(&json!({"cmd": "received", "limit": 1000}));
        let names: Vec<&str> = r["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["new.txt", "old.txt"]);
        assert!(r["files"][0]["from_name"].is_null());
    }

    #[test]
    fn forget_asks_the_user_and_defaults_to_no() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        pin(&st, "dev-1", "PC-B", "ff00");
        let r = st.handle(&json!({"cmd": "trusted"}));
        assert_eq!(r["devices"][0]["id"], "dev-1");
        assert_eq!(r["devices"][0]["verified"], false);
        let r = st.handle(&json!({"cmd": "forget", "device": "pc-b", "requested_by": "ai"}));
        assert_eq!(r["ok"], false);
        assert!(r["error"].as_str().unwrap().contains("said no"));
        assert!(st.local.trust.get("dev-1").is_some(), "still remembered");
        assert_eq!(*ui.asked.lock().unwrap(), ["forget:dev-1:ai"]);
        *ui.answer.lock().unwrap() = Consent::Yes;
        let r = st.handle(&json!({"cmd": "forget", "device": "dev-1", "requested_by": "ai"}));
        assert_eq!(r["forgotten"], "dev-1", "{r}");
        assert!(st.local.trust.get("dev-1").is_none());
        let r = st.handle(&json!({"cmd": "forget", "device": "dev-1"}));
        assert!(
            r["error"]
                .as_str()
                .unwrap()
                .contains("no remembered device")
        );
    }

    #[test]
    fn verification_code_is_shown_never_marked() {
        let ui = Arc::new(FakeUi::default());
        let st = state_with(ui.clone());
        let r = st.handle(&json!({"cmd": "verify_code", "device": "dev-1"}));
        assert_eq!(r["ok"], false, "never seen");
        pin(&st, "dev-1", "PC-B", "ff00");
        let r = st.handle(&json!({"cmd": "verify_code", "device": "PC-B"}));
        assert!(r["error"].as_str().unwrap().contains("open_link"), "{r}");
        let key = PeerKey::new(&device("dev-1", "PC-B"), "ff00".into());
        st.note_session(&SessionInfo {
            encrypted: true,
            peer: Some(key),
            trust: Some(TrustState::Known),
            sas: Some(Sas::from_value(0)),
            name_matches_known: false,
        });
        // The UI cannot ask: the code and how the human confirms; nothing changes.
        let r = st.handle(&json!({"cmd": "verify_code", "device": "PC-B", "requested_by": "ai"}));
        assert_eq!(r["emoji"], "🐘🐘🐘🐘", "{r}");
        assert_eq!(r["names_it"][0], "elefante");
        assert_eq!(r["confirm_shown"], false);
        assert!(
            r["instructions"]
                .as_str()
                .unwrap()
                .contains("Only the user decides")
        );
        assert!(!st.local.trust.get("dev-1").unwrap().verified);
        // The UI asks; the human says no (default): still not verified.
        ui.codes.store(true, Ordering::SeqCst);
        let r = st.handle(&json!({"cmd": "verify_code", "device": "dev-1"}));
        assert_eq!(r["confirm_shown"], true);
        wait_until(|| !st.code_asking.load(Ordering::SeqCst));
        assert!(!st.local.trust.get("dev-1").unwrap().verified);
        assert!(
            ui.asked
                .lock()
                .unwrap()
                .contains(&"code:dev-1:🐘🐘🐘🐘".to_string())
        );
        // Only the human's "They match" verifies.
        *ui.answer.lock().unwrap() = Consent::Yes;
        st.handle(&json!({"cmd": "verify_code", "device": "dev-1"}));
        wait_until(|| st.local.trust.get("dev-1").unwrap().verified);
    }

    fn wait_until(f: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn settings_only_theme_and_sound() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("device.json");
        fs::write(
            &file,
            r#"{"id":"me","name":"Me","music":true,"theme":"","firewall_hint":"1.0"}"#,
        )
        .unwrap();
        let ui = Arc::new(FakeUi::default());
        let st = with_dir(ui.clone(), tmp.path());
        let r = st.handle(&json!({"cmd": "settings"}));
        assert_eq!((&r["theme"], &r["sound"]), (&json!("system"), &json!(true)));
        let r = st.handle(&json!({"cmd": "settings_set", "theme": "Night", "sound": false}));
        assert_eq!(
            (&r["theme"], &r["sound"]),
            (&json!("night"), &json!(false)),
            "{r}"
        );
        let saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            (
                &saved["theme"],
                &saved["music"],
                &saved["id"],
                &saved["firewall_hint"]
            ),
            (&json!("night"), &json!(false), &json!("me"), &json!("1.0"))
        );
        assert_eq!(ui.settings.load(Ordering::SeqCst), 1, "the UI reloads");
        for bad in [
            json!({"cmd": "settings_set"}),
            json!({"cmd": "settings_set", "theme": "neon"}),
            json!({"cmd": "settings_set", "sound": "loud"}),
            json!({"cmd": "settings_set", "name": "Evil"}),
        ] {
            assert_eq!(st.handle(&bad)["ok"], false, "{bad}");
        }
        let r = st.handle(&json!({"cmd": "settings_set", "theme": "system"}));
        assert_eq!(r["theme"], "system");
        let leftovers = fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp files left");
    }

    #[test]
    fn failed_update_checks_are_rate_limited_too() {
        let st = state_with(Arc::new(FakeUi::default()));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let failing = || -> Result<Option<String>> {
            calls.fetch_add(1, Ordering::SeqCst);
            bail!("offline")
        };
        let req = json!({"refresh": true});
        let r = st.update_with(&req, "1.0.0", &failing);
        assert!(r["error"].as_str().unwrap().contains("offline"), "{r}");
        assert_eq!(r["retry_after_seconds"], UPDATE_MIN_GAP.as_secs());
        for _ in 0..5 {
            let again = st.update_with(&req, "1.0.0", &failing);
            assert!(again["error"].as_str().unwrap().contains("offline"));
            let again = st.update_with(&json!({}), "1.0.0", &failing);
            assert!(again["error"].is_string());
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one network attempt per gap"
        );
        assert!(st.update_known().is_none(), "an error is no answer");
        // Makes the last attempt `by` older (`false`: the clock is too young to say so).
        let age = |by: Duration| {
            let mut cache = st.update_cache.lock().unwrap();
            let Some((at, _)) = cache.as_mut() else {
                return false;
            };
            match at.checked_sub(by) {
                Some(older) => *at = older,
                None => return false,
            }
            true
        };
        // Gap over: one more attempt.
        if !age(UPDATE_MIN_GAP) {
            return;
        }
        let ok = || -> Result<Option<String>> {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some("9.0.0".into()))
        };
        assert_eq!(st.update_with(&req, "1.0.0", &ok)["latest"], "9.0.0");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(st.update_known().unwrap().latest.as_deref(), Some("9.0.0"));
        // A check already on the network: no second one, the last answer instead.
        if !age(UPDATE_CACHE) {
            return;
        }
        st.update_busy.store(true, Ordering::SeqCst);
        assert_eq!(st.update_with(&req, "1.0.0", &ok)["latest"], "9.0.0");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "in flight: not checked again"
        );
        st.update_busy.store(false, Ordering::SeqCst);
    }

    #[test]
    fn update_uses_the_ui_answer_and_says_how_to_install() {
        let ui = Arc::new(FakeUi::default());
        *ui.update.lock().unwrap() = Some(UpdateStatus {
            latest: Some("9.9.9".into()),
            checked_unix: 5,
        });
        let st = state_with(ui);
        let r = st.handle(&json!({"cmd": "update", "refresh": true}));
        assert_eq!(
            (&r["available"], &r["latest"]),
            (&json!(true), &json!("9.9.9"))
        );
        assert!(
            r["how_to_install"]
                .as_str()
                .unwrap()
                .contains("Only the user")
        );
        let s = st.handle(&json!({"cmd": "status"}));
        assert_eq!(s["update"]["latest"], "9.9.9");
        assert!(s["receive_dir"].is_string() || s["receive_dir"].is_null());
        assert_eq!(s["encryption"]["protocol"], "v1 Noise XX");
    }
}
