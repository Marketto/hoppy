//! `hoppyw`: the desktop tray receiver and the "Send with Hoppy" / "Send to → Hoppy" GUI,
//! for Windows (`platform::win`), Linux (`crate::linux::ui`) and macOS (`crate::macos::ui`),
//! through `platform::ui`.
//!
//! - `hoppyw` (no args): single instance, notification-area icon, receives into
//!   Downloads\Hoppy asking Yes/No for each offer, balloon when done. Linux: panel icon
//!   (StatusNotifierItem) with a persistent menu (`Tray::set_menu`, picks arrive as
//!   `TrayEvent::Menu`), notifications as balloons, Accept/Decline buttons on the offer
//!   notification, and the per-user right-click entries + autostart written on the first
//!   run of each version (`platform::first_run_integration`). macOS: menu-bar icon whose
//!   menu pops at each click (like Windows), an "Open at login" switch
//!   (`platform::login_item`), files from the Finder service / app icon handed to
//!   `hoppyw send` by the backend.
//! - `hoppyw open [FILE…]` (Linux launcher): files → `send`, none → the receiver.
//! - `hoppyw send FILE…`: the themed send window (`sendui`, ADR 0011: device cards, progress,
//!   inline verification, results; theme from the tray's "Theme" submenu, `crate::theme`).
//!   If the webview cannot start, the native flow (`send_native`): a popup menu at the
//!   cursor, progress in the tray tooltip, final balloon, then exit. Silent while searching
//!   and sending; on delivery plays the done jingle unless muted (`music` in device.json,
//!   "Sound when delivered"). The receiver never plays it (its balloon has the system sound). Explorer's "Send with Hoppy" verb starts one instance
//!   per selected file: the first collects the others' files (`platform::gather_send_files`).
//!   Without files (desktop shortcut double-clicked) it opens the file picker first.
//! - `hoppyw send-text` ("Send text…" in the tray menu / home window): the same window opens
//!   on a text page (file name + text, `sendui::Screen::Compose`); "Next" writes the text to a
//!   private temporary file (`textfile`) that is sent like any file, then deleted. No webview:
//!   zenity/kdialog on Linux, a message elsewhere.
//! - Updates: the tray checks GitHub Releases 30 s after start, every 3 h, after a wake-up
//!   from sleep and when its menu opens (those two at most every 10 min; `update.rs`), and
//!   at once from "Check for updates" (always answered with a balloon);
//!   "Update to X…" downloads this platform's package, verifies SHA256SUMS.txt and installs
//!   it (`platform::fetch_update`): Windows runs the installer silently and exits (the
//!   installer restarts the tray); macOS replaces /Applications/Hoppy.app and Linux installs
//!   the .deb through pkexec, then a helper restarts the tray (`unix::selfupdate`). Copies
//!   that cannot update themselves only link to the portal.
//! - Device verification (protocol v1, spec §7): the accept question shows the 4-emoji code
//!   with the emoji names and "They match, accept"; the sender shows the same code while the
//!   receiver decides ("They match" / "Later"); people compare the emoji by eye; a changed key is a blocking
//!   warning with "Forget device"; "Trusted devices…" lists remembered devices. The dialogs
//!   are `verify::DialogView`s built here and drawn as themed pages by `sendui::host` (a
//!   `hoppyw dialog` child per dialog, ADR 0011 amendment), else by `ui::show_dialog` /
//!   `ui::ask_offer`.
//! - `hoppyw dialog`: one themed dialog for another hoppyw process (`sendui::host`).
//! - Links and messages (spec §8, ADR 0012), in memory only (they end when the tray quits;
//!   on Quit each peer gets a best-effort `close`): the tray announces `"links":2`, asks
//!   about link requests and messages with the themed pages (`GuiReceiver`), runs the local
//!   control channel for `hoppy link|msg` and `hoppy mcp` (`control/`, `GuiControlUi`:
//!   every link asked by an AI or a command is confirmed here first, so are forgetting a
//!   device and the 4-emoji comparison an AI asks for; theme/sound changes apply at once),
//!   and offers "Link to a device…", "Active links (N)…", "Messages (N)…" and "Connect an
//!   AI…" (`claude_setup.rs`: the AI apps found, ticked, then a summary) in its menu; the
//!   tooltip counts the open links.
//! - Firewall (`firewall.rs`): the tray checks at start whether other devices can reach it;
//!   if not, a balloon (once per version) and a menu item offer to add the rules (UAC →
//!   `hoppyw firewall --apply`) or to set a Public network to Private.
//! - `hoppyw firewall --apply|--remove`: no UI, exit code only (started elevated by the tray
//!   and the installer).
//!
//! Safe Rust only: every OS call goes through `platform::ui` (Win32 on Windows, D-Bus +
//! zenity on Linux), so this module is compiled, linted and tested on Linux. Worker threads
//! never touch the UI; they update shared state and call `Waker::wake`, which the UI thread
//! sees as `TrayEvent::Wake`. `ui::NATIVE_POPUPS` (false on Linux) switches the two places
//! where the UIs differ: popup menus vs a persistent tray menu, and menus vs dialogs that
//! have their own Cancel button.
//!
//! The UI thread never does file, registry or network I/O and never waits on a lock that
//! is held across I/O: device.json is cached in `Prefs` (re-read by a worker on each menu
//! open), and opening folders, starting processes, UAC prompts and config writes all run on
//! workers. Handlers are timed (`diag::UiWatch`); see `diag.rs` for the log.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Result, bail};
use hoppy_core::protocol::{DISCOVERY_PORT, TRANSFER_PORT};
use hoppy_core::transfer::serve;
use hoppy_core::{
    Discovery, Error, InboxEntry, Link, LinkAi, LinkDir, LinkEnd, LinkOpenOutcome, Links, Local,
    Message, MessageAnswer, Offer, Peer, PeerKey, Progress, ReceiveHandler, Sas, SendOutcome,
    SessionInfo, TextKind, Trust, TrustEntry, TrustState, TrustStore, Warning, accept_callbacks,
    close_link, open_link_split, send_to_peer,
};

use crate::claude_setup::{self, Setup};
use crate::control::{self, AiFiles, Consent, ControlUi, LinkTerms, UpdateStatus, shown_path};
use crate::firewall::{self, Verdict};
use crate::legal::{self, Need};
use crate::platform::ui::{self, Tray, Waker};
use crate::platform::{
    self, ElevationDeclined, HttpSink, MenuItem, TextPrompt, TooManyFiles, TrayEvent,
};
use crate::sendui::dialog::{
    self as pages, ActiveLink, AiMode, DeviceRow, DialogPage, LinkOpen, LinkRequest, LinkWay,
    MessageKind, MessagePage,
};
use crate::sendui::host::{self, LinkAnswer};
use crate::sendui::{self, DeviceCard};
use crate::textfile::{self, TextError, TextFile};
use crate::theme::{self, SystemLook, Theme};
use crate::verify::{CodeView, DialogKind, DialogLive, DialogView};
use crate::{
    DialogGuard, SHOW_TEXT_MAX, bind_receiver, config, default_receive_dir, diag,
    display_file_name, display_name, display_platform, display_text, human, start_discovery,
    start_discovery_links, update,
};

/// Window titles double as identities: `signal_existing` looks for the tray one.
pub(crate) const TRAY_WINDOW: &str = "Hoppy tray";
const SEND_WINDOW: &str = "Hoppy send";
const INSTANCE_MUTEX: &str = r"Local\HoppyTray";

/// Peer search: give up after `SEARCH_MAX`, or `SEARCH_SETTLE` after the first answer.
pub const SEARCH_MAX: Duration = Duration::from_millis(2500);
pub const SEARCH_SETTLE: Duration = Duration::from_millis(800);
/// Keep the icon (and its balloon) alive this long after a send finishes.
const EXIT_AFTER_MS: u32 = 7000;
const EXIT_TIMER: usize = 1;

// One file per area; each starts with `use super::*`, and the glob imports below keep every
// item reachable as `crate::gui::NAME`.
mod dialogs;
mod firewall_ui;
mod legal_ui;
mod links_ui;
mod receiver;
mod send;
mod strings;
mod tray;
mod update_ui;

pub use dialogs::*;
use firewall_ui::*;
pub use legal_ui::*;
pub use links_ui::*;
use receiver::*;
use send::*;
pub use strings::*;
use tray::*;
use update_ui::*;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Entry point of `hoppyw`; returns the process exit code.
pub fn run(args: Vec<OsString>) -> i32 {
    let s = strings();
    let args = strip_separator(args);
    let mode = args.first().map(|a| a.to_str());
    // The Linux launcher (`hoppyw open`): a person opened Hoppy from the app grid / dock.
    let opened_by_user = mode == Some(Some("open"));
    // Not for `firewall`: the elevated copy may run as another (admin) user.
    // `open` (Linux launcher): with files it sends them, without it is the receiver.
    let mode = match mode {
        Some(Some("open")) if args.len() > 1 => Some(Some("send")),
        Some(Some("open")) => None,
        other => other,
    };
    match mode {
        None => diag::init("tray"),
        Some(Some("send" | "send-text")) => diag::init("send"),
        Some(Some("legal")) => diag::init("legal"),
        Some(Some("dialog")) => diag::init("dialog"),
        _ => {}
    }
    diag::log(format!(
        "hoppyw {} started, {} argument(s)",
        update::CURRENT_VERSION,
        args.len()
    ));
    let result = match mode {
        None => tray_mode(s, opened_by_user),
        Some(Some("send")) => send_mode(s, args[1..].iter().map(PathBuf::from).collect()),
        Some(Some("send-text")) => send_text_mode(s),
        Some(Some("firewall")) => return firewall_mode(&args[1..]),
        Some(Some("legal")) => {
            let code = legal_mode(s);
            diag::flush(Duration::from_millis(500));
            return code;
        }
        // A themed dialog for another hoppyw process (`sendui::host`).
        Some(Some("dialog")) => {
            let code = host::child_main(s);
            diag::flush(Duration::from_millis(500));
            return code;
        }
        Some(_) => Err(anyhow::anyhow!("{}", s.usage)),
    };
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            diag::log(format!("exit with error: {}", diag::error_chain(&e)));
            host::show_error("Hoppy", &display_text(&format!("{e:#}"), 2000));
            1
        }
    };
    diag::log("exit");
    diag::flush(Duration::from_millis(500));
    code
}

/// `hoppyw send -- FILE…` / `hoppyw open -- FILE…`: one `--` right after the mode is dropped,
/// so file-manager entries can end the options explicitly (nothing after the mode is ever
/// read as an option anyway: every argument is a file).
pub fn strip_separator(mut args: Vec<OsString>) -> Vec<OsString> {
    let file_mode = matches!(args.first().and_then(|a| a.to_str()), Some("send" | "open"));
    if file_mode && args.get(1).is_some_and(|a| a == "--") {
        args.remove(1);
    }
    args
}

/// `hoppyw firewall --apply|--remove` (run elevated by the tray and the installer) and
/// `--check` (installer, see `firewall::check_code`). No UI, since the installer may be
/// silent: the exit code is the result.
fn firewall_mode(args: &[OsString]) -> i32 {
    let exe = std::env::current_exe().ok();
    let Some(dir) = exe.as_deref().and_then(|e| e.parent()) else {
        return 3;
    };
    let result = match args.first().and_then(|a| a.to_str()) {
        Some("--apply") => firewall::apply(dir),
        Some("--remove") => firewall::remove(dir),
        Some("--check") => {
            let status = firewall::check(&firewall::programs_in(dir));
            return firewall::check_code(status.as_ref());
        }
        _ => return 3,
    };
    i32::from(result.is_err())
}

/// The theme of a window opened now (dialogs): device.json's choice, else the system's.
pub(crate) fn current_theme() -> Theme {
    match config::load_or_create() {
        Ok(identity) => window_theme(&identity),
        Err(_) => theme::effective("", platform::system_look()),
    }
}

/// The theme of the windows (send window, legal screen): the tray's choice, else the
/// system's look.
fn window_theme(identity: &config::Identity) -> Theme {
    // The OS look only matters when no theme was chosen (it runs gsettings/defaults).
    let look = if Theme::from_id(&identity.theme).is_some() {
        SystemLook::default()
    } else {
        platform::system_look()
    };
    theme::effective(&identity.theme, look)
}

struct Notice {
    title: String,
    text: String,
    error: bool,
    /// What clicking this balloon does.
    action: BalloonAction,
}
