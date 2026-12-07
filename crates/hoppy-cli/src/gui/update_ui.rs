//! The tray's update checks, menu item, balloons and installs (`update.rs` is the pure part).

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdateMode {
    /// Dev build: never check.
    Off,
    /// This copy installs updates itself (`platform::can_self_update`): Windows setup
    /// install, /Applications/Hoppy.app, the .deb. Download, verify, install.
    Setup,
    /// Portable or hand-built copy: only point to the download portal.
    Portal,
}

pub(super) fn update_mode() -> UpdateMode {
    if cfg!(debug_assertions) || update::is_dev_version(update::CURRENT_VERSION) {
        return UpdateMode::Off;
    }
    if platform::can_self_update() {
        UpdateMode::Setup
    } else {
        UpdateMode::Portal
    }
}

/// Shared between the update threads and the UI thread.
#[derive(Default)]
pub(super) struct Updates {
    available: Option<update::Release>,
    /// `available` changed and has not been announced with a balloon yet.
    fresh: bool,
    /// Some(percent) while the package is downloading.
    pub(super) downloading: Option<u64>,
    /// macOS/Linux: the verified package is being installed (`Some(announced)`).
    pub(super) installing: Option<bool>,
    /// The worker's result, or a message to show.
    finished: Option<Result<update::UpdateReady, String>>,
    /// A check is running.
    checking: bool,
    /// When the last check started (wall clock; failed checks count too).
    last_check: Option<SystemTime>,
    /// When the last check that got an answer started (for `ControlUi::update_status`).
    answered: Option<SystemTime>,
    /// "Check for updates" was picked: the running/next check answers with a balloon.
    manual: bool,
    /// That answer, waiting for the UI thread.
    answer: Option<CheckAnswer>,
}

/// The answer to "Check for updates".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CheckAnswer {
    UpToDate,
    /// This version can be installed with the menu entry.
    Available(String),
    /// The error, cleaned for display.
    Failed(String),
}

impl Updates {
    /// Takes the right to check now for `trigger`: false when one is running or it is too
    /// soon (`update::check_due`). A manual request waiting on a running check is answered
    /// by that check.
    fn claim_check(&mut self, trigger: update::Trigger, now: SystemTime) -> bool {
        if trigger == update::Trigger::Manual {
            self.manual = true;
        }
        if self.checking || !update::check_due(trigger, self.last_check, now) {
            return false;
        }
        self.checking = true;
        self.last_check = Some(now);
        true
    }

    /// Records the result of a check; true when the UI thread has something to show.
    fn finish_check(&mut self, result: Result<Option<update::Release>, String>) -> bool {
        self.checking = false;
        if result.is_ok() {
            self.answered = self.last_check;
        }
        let mut news = false;
        if let Ok(Some(release)) = &result
            && self.available.as_ref() != Some(release)
            && self.downloading.is_none()
            && self.installing.is_none()
        {
            self.available = Some(release.clone());
            self.fresh = true;
            news = true;
        }
        if std::mem::take(&mut self.manual) {
            self.answer = Some(match result {
                Err(e) => CheckAnswer::Failed(e),
                Ok(_) => match &self.available {
                    // The answer says it; no second "is available" balloon.
                    Some(release) => {
                        self.fresh = false;
                        CheckAnswer::Available(release.version.to_string())
                    }
                    None => CheckAnswer::UpToDate,
                },
            });
            news = true;
        }
        news
    }
}

impl Updates {
    /// The last answered check, for the control channel (`update` / MCP
    /// `check_for_updates`); `None` = never (it then checks itself).
    pub(super) fn status(&self) -> Option<UpdateStatus> {
        let at = self.answered?;
        Some(UpdateStatus {
            latest: self.available.as_ref().map(|r| r.version.to_string()),
            checked_unix: at
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        })
    }
}

/// WinHTTP on Windows, curl/wget on Linux.
pub(super) struct NativeHttp;

impl update::Http for NativeHttp {
    fn get(&self, url: &str, sink: &mut HttpSink<'_>) -> Result<()> {
        ui::http_get(url, update::USER_AGENT, sink)
    }
}

/// Checks after `FIRST_CHECK`, then every `CHECK_EVERY` of wall-clock time and once after
/// a wake-up from sleep (`update::Cadence`: one-minute ticks, so a laptop that sleeps a
/// lot still checks on time). Menu opens and "Check for updates" add their own checks
/// (`request_update_check`). Network errors are only logged.
pub(super) fn spawn_update_checker(updates: &Arc<Mutex<Updates>>, waker: Waker) {
    let updates = Arc::clone(updates);
    thread::spawn(move || {
        thread::sleep(update::FIRST_CHECK);
        let mut cadence = update::Cadence::default();
        loop {
            let last = lock(&updates).last_check;
            if let Some(trigger) = cadence.tick(SystemTime::now(), last) {
                run_update_check(&updates, &waker, trigger);
            }
            thread::sleep(update::CHECK_TICK);
        }
    });
}

/// A check for `trigger` on a worker, if it is due (UI thread: never blocks).
pub(super) fn request_update_check(
    updates: &Arc<Mutex<Updates>>,
    waker: &Waker,
    trigger: update::Trigger,
) {
    if !lock(updates).claim_check(trigger, SystemTime::now()) {
        return;
    }
    let (updates, waker) = (Arc::clone(updates), waker.clone());
    thread::spawn(move || check_claimed(&updates, &waker, trigger));
}

/// Claims and runs a check on this (worker) thread.
pub(super) fn run_update_check(updates: &Mutex<Updates>, waker: &Waker, trigger: update::Trigger) {
    if lock(updates).claim_check(trigger, SystemTime::now()) {
        check_claimed(updates, waker, trigger);
    }
}

pub(super) fn check_claimed(updates: &Mutex<Updates>, waker: &Waker, trigger: update::Trigger) {
    let result = update::check(&NativeHttp, update::CURRENT_VERSION);
    match &result {
        Ok(Some(release)) => diag::log(format!(
            "update: {} is available ({trigger:?})",
            release.version
        )),
        Ok(None) => diag::log(format!("update: up to date ({trigger:?})")),
        // Offline, proxy…: silent unless the user asked, but kept for diagnosis.
        Err(e) => diag::log(format!("update: check failed ({trigger:?}): {e:#}")),
    }
    let result = result.map_err(|e| display_text(&format!("{e:#}"), SHOW_TEXT_MAX));
    if lock(updates).finish_check(result) {
        waker.wake();
    }
}

/// The balloon answering "Check for updates": (title, text, error, click action).
pub(super) fn check_answer_balloon(
    s: &Strings,
    answer: &CheckAnswer,
    mode: UpdateMode,
) -> (String, String, bool, BalloonAction) {
    match answer {
        CheckAnswer::UpToDate => (
            fill(s.update_current, &[("version", update::CURRENT_VERSION)]),
            String::new(),
            false,
            BalloonAction::Nothing,
        ),
        CheckAnswer::Available(version) => {
            let (item, action) = match mode {
                UpdateMode::Setup => (s.menu_update, BalloonAction::Update),
                _ => (s.menu_download, BalloonAction::Portal),
            };
            let item = fill(item, &[("version", version)]);
            (
                fill(s.update_found, &[("version", version), ("item", &item)]),
                String::new(),
                false,
                action,
            )
        }
        CheckAnswer::Failed(error) => (
            s.update_check_failed.to_owned(),
            error.clone(),
            true,
            BalloonAction::Nothing,
        ),
    }
}

/// Top menu entry: (clickable, text). Bold "Update to X…", or the progress while
/// downloading.
pub(super) fn update_menu_text(
    s: &Strings,
    u: &Updates,
    mode: UpdateMode,
) -> Option<(bool, String)> {
    if u.installing.is_some() {
        let version = u.available.as_ref().map(|r| r.version.to_string());
        let version = version.unwrap_or_default();
        return Some((false, fill(s.update_installing, &[("version", &version)])));
    }
    if let Some(pct) = u.downloading {
        return Some((false, fill(s.update_progress, &[("pct", &pct.to_string())])));
    }
    let version = u.available.as_ref()?.version.to_string();
    let template = match mode {
        UpdateMode::Setup => s.menu_update,
        UpdateMode::Portal => s.menu_download,
        UpdateMode::Off => return None,
    };
    Some((true, fill(template, &[("version", &version)])))
}

/// Starts the download and install (Setup) or opens the portal (portable). One at a time.
pub(super) fn start_update(
    s: &'static Strings,
    updates: &Arc<Mutex<Updates>>,
    mode: UpdateMode,
    waker: Waker,
) {
    if mode == UpdateMode::Portal {
        open_url(update::PORTAL_URL);
        return;
    }
    let release = {
        let mut u = lock(updates);
        if mode != UpdateMode::Setup || u.downloading.is_some() || u.installing.is_some() {
            return;
        }
        let Some(release) = u.available.clone() else {
            return;
        };
        u.downloading = Some(0);
        release
    };
    waker.wake(); // show 0% now
    let updates = Arc::clone(updates);
    thread::spawn(move || {
        let progress = &mut |pct| {
            let mut u = lock(&updates);
            if u.downloading != Some(pct) {
                u.downloading = Some(pct);
                drop(u);
                waker.wake(); // at most ~100 wake-ups
            }
        };
        let installing = &mut || {
            diag::log("update: verified, installing");
            let mut u = lock(&updates);
            u.downloading = None;
            u.installing = Some(false);
            drop(u);
            waker.wake();
        };
        let result = platform::fetch_update(&NativeHttp, &release, progress, installing);
        if let Ok(ready) = &result {
            diag::log(format!("update: {ready:?}"));
        }
        let result = result.map_err(|e| {
            diag::log(format!("update: failed: {e:#}"));
            if e.is::<update::HashMismatch>() {
                s.update_mismatch.to_owned()
            } else {
                display_text(&format!("{e:#}"), SHOW_TEXT_MAX)
            }
        });
        lock(&updates).finished = Some(result);
        waker.wake();
    });
}

#[derive(Default)]
pub(super) struct UpdateWake {
    /// New action for clicks on the balloon just shown.
    pub(super) balloon: Option<BalloonAction>,
    /// Verified installer to run now (Windows).
    pub(super) launch: Option<PathBuf>,
    /// The new version is installed: start it and exit (macOS, Linux).
    pub(super) restart: bool,
}

/// UI-thread side of `Wake` for updates: announce, show progress, report the result.
pub(super) fn update_wake(
    tray: &Tray,
    s: &Strings,
    updates: &Mutex<Updates>,
    mode: UpdateMode,
    ready_tip: &str,
) -> UpdateWake {
    let (announce, pct, installing, finished, answer) = {
        let mut u = lock(updates);
        let answer = u.answer.take();
        let version = u.available.as_ref().map(|r| r.version.to_string());
        let announce = std::mem::take(&mut u.fresh)
            .then(|| version.clone())
            .flatten();
        // Announce the install step once.
        let installing = (u.installing == Some(false)).then(|| version.unwrap_or_default());
        if installing.is_some() {
            u.installing = Some(true);
        }
        let finished = u.finished.take();
        if finished.is_some() {
            u.downloading = None;
            u.installing = None;
        }
        (announce, u.downloading, installing, finished, answer)
    };
    let mut out = UpdateWake::default();
    if let Some(answer) = answer {
        let (title, text, error, action) = check_answer_balloon(s, &answer, mode);
        tray.balloon(&title, &text, error, true);
        out.balloon = Some(action);
    }
    if let Some(version) = announce {
        let (template, action) = match mode {
            UpdateMode::Setup => (s.update_ready, BalloonAction::Update),
            _ => (s.update_portal, BalloonAction::Portal),
        };
        tray.balloon(&fill(template, &[("version", &version)]), "", false, true);
        out.balloon = Some(action);
    }
    if let Some(version) = installing {
        let text = fill(s.update_installing, &[("version", &version)]);
        tray.set_tip(&text);
        tray.balloon(&text, "", false, false);
        out.balloon = Some(BalloonAction::Nothing);
    }
    match finished {
        Some(Ok(update::UpdateReady::RunInstaller(path))) => out.launch = Some(path),
        Some(Ok(update::UpdateReady::Restart)) => out.restart = true,
        Some(Ok(update::UpdateReady::Cancelled)) => {
            tray.set_tip(ready_tip);
            tray.balloon(s.update_cancelled, "", false, false);
            out.balloon = Some(BalloonAction::Nothing);
        }
        Some(Ok(update::UpdateReady::OpenedInstaller)) => {
            tray.set_tip(ready_tip);
            tray.balloon(s.update_opened, "", false, true);
            out.balloon = Some(BalloonAction::Nothing);
        }
        Some(Err(text)) => {
            tray.set_tip(ready_tip);
            tray.balloon(s.update_failed, &text, true, true);
            // Clicking it opens the portal: the manual way still works.
            out.balloon = Some(BalloonAction::Portal);
        }
        None => {
            if let Some(pct) = pct {
                tray.set_tip(&fill(s.update_progress, &[("pct", &pct.to_string())]));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> update::Release {
        let json = serde_json::json!({
            "tag_name": tag,
            "assets": [{ "name": update::PLATFORM_ASSET }, { "name": update::SUMS_ASSET }],
        });
        update::parse_latest_for(json.to_string().as_bytes(), update::PLATFORM_ASSET).unwrap()
    }

    #[test]
    fn update_checks_are_throttled_and_answered() {
        use update::Trigger::{Manual, MenuOpened, Resumed, Scheduled};
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let min = |m: u64| t0 + Duration::from_secs(m * 60);
        let mut u = Updates::default();
        assert_eq!(u.status(), None, "never checked");
        assert!(u.claim_check(Scheduled, t0));
        // One at a time.
        assert!(!u.claim_check(MenuOpened, t0));
        assert!(!u.manual);
        assert_eq!(u.status(), None, "still checking");
        assert!(!u.finish_check(Ok(None))); // up to date, nobody asked: nothing to show
        assert_eq!(u.last_check, Some(t0));
        assert_eq!(
            u.status(),
            Some(UpdateStatus {
                latest: None,
                checked_unix: 1_800_000_000
            })
        );
        // Menu opens and wake-ups: at most every 10 minutes.
        assert!(!u.claim_check(MenuOpened, min(5)));
        assert!(!u.claim_check(Resumed, min(9)));
        assert!(u.claim_check(MenuOpened, min(10)));
        // A new release: announced once (fresh), not again by the next check.
        assert!(u.finish_check(Ok(Some(release("v9.0.0")))));
        assert!(u.fresh && u.answer.is_none());
        u.fresh = false;
        assert!(u.claim_check(MenuOpened, min(20)));
        assert!(!u.finish_check(Ok(Some(release("v9.0.0")))));
        assert!(!u.fresh);

        // "Check for updates" always checks and always answers.
        let mut u = Updates::default();
        assert!(u.claim_check(Manual, t0));
        assert!(u.finish_check(Ok(None)));
        assert_eq!(u.answer.take(), Some(CheckAnswer::UpToDate));
        assert!(u.claim_check(Manual, t0));
        assert!(u.finish_check(Err("offline".into())));
        assert_eq!(u.answer.take(), Some(CheckAnswer::Failed("offline".into())));
        // Found by a manual check: one balloon (the answer), not the "available" one too.
        assert!(u.claim_check(Manual, t0));
        assert!(u.finish_check(Ok(Some(release("v9.1.0")))));
        assert!(!u.fresh);
        assert_eq!(
            u.answer.take(),
            Some(CheckAnswer::Available("9.1.0".into()))
        );
        // Asked while an automatic check runs: that check answers.
        assert!(u.claim_check(Scheduled, min(500)));
        assert!(!u.claim_check(Manual, min(500)));
        assert!(u.finish_check(Ok(None)));
        // Still offering the release found before.
        assert_eq!(
            u.answer.take(),
            Some(CheckAnswer::Available("9.1.0".into()))
        );
        assert!(!u.manual);
    }

    #[test]
    fn check_answer_balloons() {
        let (title, text, error, action) =
            check_answer_balloon(&IT, &CheckAnswer::UpToDate, UpdateMode::Setup);
        assert_eq!(
            title,
            format!("Hoppy è aggiornato ({})", update::CURRENT_VERSION)
        );
        assert!(text.is_empty() && !error && action == BalloonAction::Nothing);
        let found = CheckAnswer::Available("0.8.0".into());
        let (title, _, error, action) = check_answer_balloon(&IT, &found, UpdateMode::Setup);
        assert_eq!(
            title,
            "Hoppy 0.8.0 è disponibile — clic su «Aggiorna a 0.8.0…»"
        );
        assert!(!error && action == BalloonAction::Update);
        let (title, _, _, action) = check_answer_balloon(&EN, &found, UpdateMode::Portal);
        assert_eq!(
            title,
            "Hoppy 0.8.0 is available — click “Download Hoppy 0.8.0…”"
        );
        assert!(action == BalloonAction::Portal);
        let failed = CheckAnswer::Failed("timeout".into());
        let (title, text, error, _) = check_answer_balloon(&IT, &failed, UpdateMode::Setup);
        assert_eq!(
            (title.as_str(), text.as_str(), error),
            (
                "Non riesco a controllare gli aggiornamenti",
                "timeout",
                true
            )
        );
    }
}
