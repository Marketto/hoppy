//! The tray's firewall check, menu item and fix (UAC).

use super::*;

/// Windows Settings page with the Public/Private switch of the current network.
pub(super) const NETWORK_SETTINGS: &str = "ms-settings:network-status";
/// Re-check (in the background) when the menu opens at most this often, so the menu item
/// goes away after the user fixed things elsewhere.
pub(super) const FIREWALL_RECHECK: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct FirewallState {
    /// Latest result; `None` until the first check ends, or when it failed (no hint then).
    pub(super) verdict: Option<Verdict>,
    /// A check ended and the UI thread has not looked at it yet.
    fresh: bool,
    checking: bool,
    checked_at: Option<Instant>,
    /// The UAC prompt / elevated `hoppyw firewall --apply` is running.
    fixing: bool,
    /// Its result (exit code 0), for the UI thread to report.
    fixed: Option<bool>,
}

/// Blocking (PowerShell, seconds): workers only. The lock is never held around it.
pub(super) fn check_now() -> Option<Verdict> {
    let exe = std::env::current_exe().ok()?;
    let started = Instant::now();
    let verdict = firewall::check(&[exe]).map(|s| s.verdict(0));
    diag::log(format!(
        "firewall: check {verdict:?} in {} ms",
        started.elapsed().as_millis()
    ));
    verdict
}

pub(super) fn spawn_firewall_check(fw: &Arc<Mutex<FirewallState>>, waker: Waker) {
    {
        let mut f = lock(fw);
        if f.checking || f.fixing {
            return;
        }
        f.checking = true;
    }
    let fw = Arc::clone(fw);
    thread::spawn(move || {
        let verdict = check_now();
        let mut f = lock(&fw);
        f.verdict = verdict;
        f.fresh = true;
        f.checking = false;
        f.checked_at = Some(Instant::now());
        drop(f);
        waker.wake();
    });
}

/// Menu item text while there is something to fix; starts a background re-check when the
/// last one is old.
pub(super) fn firewall_menu_text(
    s: &'static Strings,
    fw: &Arc<Mutex<FirewallState>>,
    tray: &Tray,
) -> Option<&'static str> {
    let (verdict, stale) = {
        let f = lock(fw);
        let stale = f
            .checked_at
            .is_some_and(|t| t.elapsed() >= FIREWALL_RECHECK);
        (if f.fixing { None } else { f.verdict }, stale)
    };
    if stale {
        spawn_firewall_check(fw, tray.waker());
    }
    match verdict? {
        Verdict::NeedsRules => Some(s.menu_firewall),
        Verdict::PublicNetwork => Some(s.menu_network),
        Verdict::Ok => None,
    }
}

/// UAC prompt for `hoppyw firewall --apply` on a worker (the prompt blocks until answered);
/// the result is reported by `firewall_wake`. Declining the prompt is silent.
pub(super) fn start_firewall_fix(ctx: &Ctx, fw: &Arc<Mutex<FirewallState>>) {
    {
        let mut f = lock(fw);
        if f.fixing {
            return;
        }
        f.fixing = true;
    }
    let (ctx, fw) = (ctx.clone(), Arc::clone(fw));
    thread::spawn(move || {
        let child = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|exe| ui::run_elevated(Some(&ctx.waker), &exe, "firewall --apply"));
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                lock(&fw).fixing = false;
                if e.is::<ElevationDeclined>() {
                    diag::log("firewall: UAC declined");
                } else {
                    ctx.notify_error(ctx.s.fw_failed, &format!("{e:#}"));
                }
                return;
            }
        };
        let ok = child.wait(120_000) == Some(0);
        diag::log(format!("firewall: apply ok={ok}"));
        let verdict = check_now();
        let mut f = lock(&fw);
        f.fixing = false;
        f.fixed = Some(ok);
        f.verdict = verdict;
        f.checked_at = Some(Instant::now());
        drop(f);
        ctx.waker.wake();
    });
}

/// UI-thread side of `Wake` for the firewall: the hint (once per version) or the result of
/// a fix. Returns the new balloon action when a balloon was shown.
pub(super) fn firewall_wake(
    tray: &Tray,
    ctx: &Ctx,
    fw: &Mutex<FirewallState>,
) -> Option<BalloonAction> {
    let s = ctx.s;
    let (fresh, fixed, verdict) = {
        let mut f = lock(fw);
        (std::mem::take(&mut f.fresh), f.fixed.take(), f.verdict)
    };
    if let Some(ok) = fixed {
        let action = match (ok, verdict) {
            (false, _) => {
                tray.balloon(s.fw_failed, "", true, true);
                BalloonAction::Nothing
            }
            (true, Some(Verdict::NeedsRules)) => {
                tray.balloon(s.fw_failed, s.fw_policy, true, true);
                BalloonAction::Nothing
            }
            (true, Some(Verdict::PublicNetwork)) => {
                tray.balloon(s.public_title, s.public_text, false, true);
                BalloonAction::Network
            }
            (true, _) => {
                tray.balloon(s.fw_done, "", false, true);
                BalloonAction::Nothing
            }
        };
        return Some(action);
    }
    if !fresh {
        return None;
    }
    let (title, text, action) = match verdict? {
        Verdict::NeedsRules => (s.fw_title, s.fw_text, BalloonAction::Firewall),
        Verdict::PublicNetwork => (s.public_title, s.public_text, BalloonAction::Network),
        Verdict::Ok => return None,
    };
    {
        let mut p = lock(&ctx.prefs);
        if p.identity.firewall_hint == update::CURRENT_VERSION {
            return None;
        }
        p.identity.firewall_hint = update::CURRENT_VERSION.to_owned();
    }
    ctx.config_job("firewall hint", || {
        config::set_firewall_hint(update::CURRENT_VERSION)
    });
    tray.balloon(title, text, false, true);
    Some(action)
}
