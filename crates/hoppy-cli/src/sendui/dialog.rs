//! The themed dialogs: every window of `hoppyw` besides the send window drawn by the same
//! page (ADR 0011), in the current theme, with the mascot on top, one primary action and big
//! buttons. Pure and tested on Linux; `host.rs` runs them (a `hoppyw dialog` child process)
//! and falls back to the native dialogs when the webview cannot start.
//!
//! A [`Page`] is the data of one dialog (sent to the child as JSON, so it carries no paths
//! and no addresses: only cleaned names, sizes and our own strings). [`DialogFlow`] is its
//! state machine: the page's [`Action`]s in, a [`View`] and [`Step`]s out; the final
//! [`Reply`] is the user's answer (`None` = closed, Esc, timed out: the safe default).
//!
//! Pages: [`OfferPage`] (incoming files: Decline is focused, Accept and "They match,
//! accept" are disabled for [`ARM_DELAY`] after the window appears), [`DialogPage`] (any
//! `verify::DialogView`: key changed, forget, restart Explorer, errors), [`AboutPage`],
//! the trusted-devices list, and the link pages of spec §8 / ADR 0012: [`LinkRequest`],
//! [`LinkOpen`], [`MessagePage`], the active-links list, and the device list of "Link to a
//! device…" ([`DeviceRow`]), and "Connect an AI…" (`Page::AiClients`: one checkbox per AI app
//! found, [`AiClientRow`]). A [`DialogPage`] may carry a `copy` text (shown in a box with a
//! Copy button: the manual `claude mcp add` command, a settings snippet to paste).

use std::time::Duration;

use hoppy_core::{DeviceInfo, Offer, SessionInfo, TrustState};
use serde::{Deserialize, Serialize};

use super::{
    Action, Badge, Button, CodePanelView, EmojiView, FactView, GroupView, Mascot, MessageView,
    OptionView, PanelState, PicksView, RememberView, RowView, Screen, Tone, View,
};
use crate::gui::{
    self, BTN_ACCEPT, BTN_CHECK_UPDATES, BTN_CLOSE, BTN_DECLINE, BTN_DIAGNOSTICS, BTN_GITHUB,
    BTN_LEGAL, BTN_MATCH, Strings, code_view, fill, security_note,
};
use crate::platform::PanelHint;
use crate::theme::Theme;
use crate::verify::{CodeView, DialogKind, DialogView, Remember};
use crate::{display_file_name, display_name, display_platform, display_text, human};

/// Accept-type buttons stay disabled this long after the window appears, so a click or a
/// key meant for another window cannot accept files or a link.
pub const ARM_DELAY: Duration = Duration::from_millis(1200);
/// Largest request the child reads from its stdin.
pub const REQUEST_MAX: usize = 512 * 1024;
/// Most rows of a list page, buttons of a dialog, files listed in the accept question.
pub const MAX_ROWS: usize = 64;
pub const MAX_BUTTONS: usize = 6;
pub const OFFER_FILES_SHOWN: usize = 5;
/// Longest message text shown (characters; the protocol allows 64 KiB of UTF-8).
pub const MESSAGE_SHOWN_MAX: usize = 65_536;

/// One emoji of the verification code with its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Emoji {
    pub emoji: String,
    pub name: String,
}

fn emoji_of(code: &CodeView) -> Vec<Emoji> {
    code.emoji
        .iter()
        .zip(code.names)
        .map(|(e, n)| Emoji {
            emoji: (*e).to_owned(),
            name: n.to_owned(),
        })
        .collect()
}

/// How a session is protected, as a badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    Verified,
    Encrypted,
    Plain,
}

impl Security {
    fn of(session: &SessionInfo) -> Self {
        match (session.encrypted, session.trust) {
            (true, Some(TrustState::Verified)) => Security::Verified,
            (true, _) => Security::Encrypted,
            (false, _) => Security::Plain,
        }
    }
}

// ---------------------------------------------------------------- link vocabulary

/// One direction of a link (files, or messages: spec §8.6) **as seen from this device**
/// (spec §8.2 sends them as seen from the opener: use [`LinkWay::from_peer_open`] for a
/// request, [`LinkWay::wire`] when we open one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkWay {
    #[default]
    Both,
    /// This device only sends.
    SendOnly,
    /// This device only receives.
    RecvOnly,
    /// Neither way (no files, or no messages, on this link).
    None,
}

impl LinkWay {
    /// The options of the "open a link" page, in order: both, send only, receive only, none.
    pub const ALL: [LinkWay; 4] = [
        LinkWay::Both,
        LinkWay::SendOnly,
        LinkWay::RecvOnly,
        LinkWay::None,
    ];

    /// `link.dir` of a peer's `open` (seen from the peer) → seen from here.
    pub fn from_peer_open(wire: &str) -> Option<Self> {
        Some(match wire {
            "both" => LinkWay::Both,
            "send" => LinkWay::RecvOnly,
            "recv" => LinkWay::SendOnly,
            "none" => LinkWay::None,
            _ => return None,
        })
    }

    /// `link.dir` when this device opens the link (seen from here = from the opener).
    pub fn wire(self) -> &'static str {
        match self {
            LinkWay::Both => "both",
            LinkWay::SendOnly => "send",
            LinkWay::RecvOnly => "recv",
            LinkWay::None => "none",
        }
    }
}

/// `link.ai` (spec §8.2): AI messages on the link.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiMode {
    /// Files only.
    Off,
    /// Each message is confirmed by the receiving user.
    #[default]
    Ask,
    /// Delivered without asking.
    Auto,
}

impl AiMode {
    pub const ALL: [AiMode; 3] = [AiMode::Off, AiMode::Ask, AiMode::Auto];
    /// The "AI mode" options of the "open a link" page (no messages = messages "none").
    pub const CHOICES: [AiMode; 2] = [AiMode::Ask, AiMode::Auto];

    pub fn from_wire(wire: &str) -> Option<Self> {
        Some(match wire {
            "off" => AiMode::Off,
            "ask" => AiMode::Ask,
            "auto" => AiMode::Auto,
            _ => return None,
        })
    }

    pub fn wire(self) -> &'static str {
        match self {
            AiMode::Off => "off",
            AiMode::Ask => "ask",
            AiMode::Auto => "auto",
        }
    }
}

/// The trust state of the other device (spec §7.5), for the link pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTrust {
    Verified,
    Known,
    New,
}

impl LinkTrust {
    pub fn of(trust: Option<TrustState>) -> Self {
        match trust {
            Some(TrustState::Verified) => LinkTrust::Verified,
            Some(TrustState::Known) => LinkTrust::Known,
            _ => LinkTrust::New,
        }
    }
}

// ---------------------------------------------------------------- pages

/// Incoming files: the accept question (invariant 3: Decline is the default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferPage {
    pub name: String,
    pub platform: String,
    pub count: usize,
    pub size: String,
    /// The first [`OFFER_FILES_SHOWN`] names as they will be saved (§4), cleaned.
    pub files: Vec<String>,
    pub security: Security,
    /// The security line (`gui::security_note`): encrypted/verified/not encrypted, name clash.
    pub note: String,
    pub code: Option<Vec<Emoji>>,
    /// No answer within this = declined.
    pub timeout_secs: u64,
}

impl OfferPage {
    pub fn new(s: &Strings, offer: &Offer, session: &SessionInfo, timeout: Duration) -> Self {
        let name = display_name(&offer.sender.name);
        OfferPage {
            platform: platform_label(&offer.sender.platform),
            count: offer.files.len(),
            size: human(offer.total_size()),
            files: offer
                .files
                .iter()
                .take(OFFER_FILES_SHOWN)
                .map(|f| display_file_name(&f.name))
                .collect(),
            security: Security::of(session),
            note: security_note(s, session, &name),
            code: code_view(s, session).map(|c| emoji_of(&c)),
            timeout_secs: timeout.as_secs(),
            name,
        }
    }
}

/// "Android", "Windows"… (network text cleaned).
pub fn platform_label(raw: &str) -> String {
    match raw {
        "android" => "Android".to_owned(),
        "windows" => "Windows".to_owned(),
        "linux" => "Linux".to_owned(),
        "macos" => "macOS".to_owned(),
        "ios" => "iOS".to_owned(),
        other => display_platform(other),
    }
}

/// Any `verify::DialogView` (texts already filled and cleaned by `gui/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogPage {
    pub kind: DialogKind,
    pub title: String,
    pub text: String,
    pub note: String,
    pub code: Option<Vec<Emoji>>,
    /// `(id, label)`; the first is the safe default (also the answer on close/timeout).
    pub buttons: Vec<(u32, String)>,
    pub timeout_secs: Option<u64>,
    /// Text shown in a selectable box with a Copy button (our own text, e.g. a command to
    /// paste in a terminal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    /// "Don't ask again until Hoppy closes" under the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<Remember>,
}

impl From<&DialogView> for DialogPage {
    fn from(v: &DialogView) -> Self {
        DialogPage {
            kind: v.kind,
            title: v.title.clone(),
            text: v.text.clone(),
            note: v.note.clone(),
            code: v.code.as_ref().map(emoji_of),
            buttons: v.buttons.iter().take(MAX_BUTTONS).cloned().collect(),
            timeout_secs: v.timeout.map(|t| t.as_secs().max(1)),
            copy: None,
            remember: v.remember.clone(),
        }
    }
}

/// About: version, author, project; Check for updates (not in development builds), GitHub
/// page, Legal…, Diagnostics, Close (same ids as `gui::about_dialog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AboutPage {
    pub version: String,
    pub dev: bool,
}

/// Another device asks to open a link (spec §8.3 `open`; always asked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRequest {
    pub name: String,
    pub platform: String,
    /// Files, seen from this device.
    pub way: LinkWay,
    /// Messages, seen from this device (spec §8.6).
    pub msg: LinkWay,
    pub ai: AiMode,
    pub trust: LinkTrust,
    /// A known device already uses this name (`SessionInfo::name_matches_known`).
    pub name_clash: bool,
    /// The 4 emoji to compare when the device is not Verified.
    pub code: Option<Vec<Emoji>>,
    pub timeout_secs: u64,
}

impl LinkRequest {
    /// From the opener's device info, the link's options as seen from here (files `way`,
    /// messages `msg`: [`LinkWay::from_peer_open`]; [`AiMode::from_wire`]) and the session.
    pub fn new(
        sender: &DeviceInfo,
        way: LinkWay,
        msg: LinkWay,
        ai: AiMode,
        session: &SessionInfo,
    ) -> Self {
        let s = gui::strings();
        LinkRequest {
            name: display_name(&sender.name),
            platform: platform_label(&sender.platform),
            way,
            msg,
            ai,
            trust: LinkTrust::of(session.trust),
            name_clash: session.name_matches_known,
            code: code_view(s, session).map(|c| emoji_of(&c)),
            timeout_secs: gui::ASK_TIMEOUT.as_secs(),
        }
    }
}

/// Opening a link with a device: the user picks the files direction, the AI messages
/// direction (spec §8.6) and the AI mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkOpen {
    pub name: String,
    pub platform: String,
    pub trust: LinkTrust,
    /// Preselected (default: files both ways, messages both ways, AI asks).
    pub way: LinkWay,
    pub msg: LinkWay,
    pub ai: AiMode,
}

impl LinkOpen {
    pub fn new(peer: &DeviceInfo, trust: Option<TrustState>) -> Self {
        LinkOpen {
            name: display_name(&peer.name),
            platform: platform_label(&peer.platform),
            trust: LinkTrust::of(trust),
            way: LinkWay::Both,
            msg: LinkWay::Both,
            ai: AiMode::Ask,
        }
    }
}

/// `message.kind` (spec §8.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    #[default]
    Text,
    Prompt,
}

/// A received message (or one asking to be received: `ask`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub name: String,
    pub kind: MessageKind,
    pub text: String,
    /// Ask before delivering it (link `ai: ask`, or a message without a link).
    pub ask: bool,
    pub timeout_secs: Option<u64>,
    /// "Don't ask again until Hoppy closes" (only while asking): [`MSG_ACCEPT`] with the box
    /// ticked answers [`MSG_ACCEPT_ALWAYS`]. Build it with [`MessagePage::remembering`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<Remember>,
    /// Spec §8.5: the channel it came on, shown in the title when it is not the default
    /// (valid label: `[A-Za-z0-9._-]{1,64}`). Build it with [`MessagePage::on_channel`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

impl MessagePage {
    /// `text` is network data: bidi/control characters are removed (line breaks and tabs
    /// kept), and it is cut at [`MESSAGE_SHOWN_MAX`] characters.
    pub fn new(sender_name: &str, kind: MessageKind, text: &str, ask: bool) -> Self {
        MessagePage {
            name: display_name(sender_name),
            kind,
            text: clean_message(text),
            ask,
            timeout_secs: ask.then(|| gui::ASK_TIMEOUT.as_secs()),
            remember: None,
            channel: None,
        }
    }

    /// The channel of the message (spec §8.5); `""` (default) or an invalid label shows none.
    pub fn on_channel(mut self, channel: &str) -> Self {
        self.channel = hoppy_core::protocol::is_valid_channel(channel).then(|| channel.to_owned());
        self
    }

    /// `title` plus " · channel NAME" when the message came on a channel.
    pub fn titled(&self, title: String, italian: bool) -> String {
        match &self.channel {
            Some(c) => format!(
                "{title} · {}",
                fill(texts(italian).msg_channel, &[("channel", c)])
            ),
            None => title,
        }
    }

    /// Adds the "don't ask again until Hoppy closes" checkbox to a question: `on_link` = the
    /// message came on a link (the tick applies to that link), else to the device.
    pub fn remembering(mut self, s: &Strings, on_link: bool) -> Self {
        let t = texts(s.italian);
        let hint = if on_link {
            fill(t.remember_msg_link, &[("name", &self.name)])
        } else {
            fill(t.remember_msg_device, &[("name", &self.name)])
        };
        self.remember = Some(Remember {
            label: t.remember.to_owned(),
            hint,
            button: t.remember_msg_button.to_owned(),
            accept: MSG_ACCEPT,
            always: MSG_ACCEPT_ALWAYS,
        });
        self
    }
}

/// "Don't ask again until Hoppy closes" for an accepting `accept` button of a generic dialog
/// (`gui::ai_link_dialog`, `gui::ai_files_dialog`), answered as `always`.
pub fn remember(s: &Strings, hint: String, button: &str, accept: u32, always: u32) -> Remember {
    Remember {
        label: texts(s.italian).remember.to_owned(),
        hint,
        button: button.to_owned(),
        accept,
        always,
    }
}

/// Network text for the message box: every line through `display_text` (so the same
/// characters are removed as everywhere else), line breaks kept.
pub fn clean_message(raw: &str) -> String {
    let mut out = String::new();
    for (i, line) in raw.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let line = line.replace('\t', "    ");
        // Keep indentation: display_text trims, so measure what it trimmed at the start.
        let lead = line.len() - line.trim_start().len();
        out.push_str(&" ".repeat(lead.min(64)));
        out.push_str(&display_text(&line, MESSAGE_SHOWN_MAX));
        if out.chars().count() >= MESSAGE_SHOWN_MAX {
            break;
        }
    }
    out.trim_end().to_owned()
}

/// An open link in the active-links list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveLink {
    pub name: String,
    /// Files, seen from this device.
    pub way: LinkWay,
    /// Messages, seen from this device (spec §8.6).
    pub msg: LinkWay,
    pub ai: AiMode,
    /// AI messages arrive without asking because the user ticked "don't ask again until
    /// Hoppy closes" (shown as "automatic until Hoppy closes").
    #[serde(default)]
    pub auto_until_exit: bool,
    /// Not a link: a device whose messages without a link arrive without asking until Hoppy
    /// closes; its button is "Ask again".
    #[serde(default)]
    pub device_only: bool,
}

impl ActiveLink {
    pub fn new(peer_name: &str, way: LinkWay, msg: LinkWay, ai: AiMode) -> Self {
        ActiveLink {
            name: display_name(peer_name),
            way,
            msg,
            ai,
            auto_until_exit: false,
            device_only: false,
        }
    }

    /// A device whose messages without a link the user stopped asking about.
    pub fn trusted_device(peer_name: &str) -> Self {
        ActiveLink {
            name: display_name(peer_name),
            way: LinkWay::Both,
            msg: LinkWay::Both,
            ai: AiMode::Auto,
            auto_until_exit: true,
            device_only: true,
        }
    }

    /// Marks the messages as automatic until Hoppy closes (the user's tick).
    pub fn until_exit(mut self, on: bool) -> Self {
        self.auto_until_exit = on;
        self
    }

    /// "Files: … · AI messages: …" for the list (both directions, spec §8.6).
    fn detail(&self, t: &Texts) -> String {
        let messages = if self.auto_until_exit && messages_on(self.msg, self.ai) {
            format!(
                "{} · {}",
                way_text(t, self.msg, &self.name),
                t.links_auto_until_exit
            )
        } else {
            messages_text(t, self.msg, self.ai, &self.name)
        };
        format!(
            "{}: {} · {}: {messages}",
            t.files_label,
            way_text(t, self.way, &self.name),
            t.ai_label
        )
    }
}

/// A nearby device that can link, in the "Link to a device…" list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub name: String,
    pub platform: String,
    pub verified: bool,
    /// A link with it is open already (opening again replaces it).
    pub linked: bool,
}

impl DeviceRow {
    pub fn new(peer: &DeviceInfo, verified: bool, linked: bool) -> Self {
        DeviceRow {
            name: display_name(&peer.name),
            platform: platform_label(&peer.platform),
            verified,
            linked,
        }
    }
}

/// A remembered device in the trusted-devices list (`gui::trusted_devices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedRow {
    pub name: String,
    /// Start of the key fingerprint ("ABCD EFGH").
    pub fp: String,
    pub verified: bool,
}

/// One dialog. Sent to `hoppyw dialog` on its stdin as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "page", rename_all = "snake_case")]
pub enum Page {
    Offer(OfferPage),
    Dialog(DialogPage),
    About(AboutPage),
    Trusted {
        rows: Vec<TrustedRow>,
    },
    LinkRequest(LinkRequest),
    LinkOpen(LinkOpen),
    Message(MessagePage),
    Links {
        rows: Vec<ActiveLink>,
    },
    /// "Link to a device…": pick one (the row's button), or Cancel.
    Devices {
        rows: Vec<DeviceRow>,
    },
    /// The home window (Linux: Hoppy opened while it runs, or no panel icon).
    Home(HomePage),
    /// "Connect an AI…": the AI apps found, each a checkbox (all ticked), then Connect.
    AiClients {
        rows: Vec<AiClientRow>,
    },
}

/// An AI app of "Connect an AI…" (`claude_setup::Detected`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiClientRow {
    /// The product name ("Claude Code", "Cursor"…).
    pub label: String,
    /// Hoppy is in its settings already ("already connected" under the name).
    pub linked: bool,
}

/// Most AI apps listed (the answer is a bit mask).
pub const MAX_AI_CLIENTS: usize = 32;
/// Buttons of "Connect an AI…".
pub const AI_CANCEL: u32 = 161;
pub const AI_CONNECT: u32 = 162;

/// The home window: what the tray menu offers, as big buttons. Its buttons report at once
/// ([`Step::Emit`]: the window stays open) except Quit; the theme radio group re-themes the
/// window itself too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomePage {
    /// This device's (cleaned) name.
    pub name: String,
    /// `Theme::id` in use.
    pub theme: String,
    pub links: u32,
    pub messages: u32,
    pub unread: u32,
    /// No panel icon: the hint to show.
    pub panel: Option<PanelHint>,
}

/// Button ids of the home window (the tray maps them to its menu ids).
pub const HOME_SEND: u32 = 131;
pub const HOME_LINK: u32 = 132;
pub const HOME_LINKS: u32 = 133;
pub const HOME_MESSAGES: u32 = 134;
pub const HOME_OPEN: u32 = 135;
pub const HOME_ABOUT: u32 = 136;
pub const HOME_QUIT: u32 = 137;
pub const HOME_SEND_TEXT: u32 = 138;
/// Theme picked: `HOME_THEME_FIRST + index` in `Theme::ALL`.
pub const HOME_THEME_FIRST: u32 = 140;

impl Page {
    /// No answer within this = the default (the window closes itself).
    pub fn timeout(&self) -> Option<Duration> {
        let secs = match self {
            Page::Offer(p) => Some(p.timeout_secs),
            Page::Dialog(p) => p.timeout_secs,
            Page::LinkRequest(p) => Some(p.timeout_secs),
            Page::Message(p) => p.timeout_secs,
            _ => None,
        };
        secs.map(|s| Duration::from_secs(s.max(1)))
    }

    /// Pages that arrive while the user works: on top, but without taking the keyboard, and
    /// with the accepting buttons armed only after [`ARM_DELAY`]. The others answer a click
    /// of the user (menu item, a failed action) and come to the front.
    pub fn unrequested(&self) -> bool {
        match self {
            Page::Offer(_) | Page::LinkRequest(_) | Page::Message(_) => true,
            Page::Dialog(p) => matches!(p.kind, DialogKind::Warning),
            _ => false,
        }
    }

    /// Logical window size.
    pub fn size(&self) -> (f64, f64) {
        match self {
            Page::Dialog(p)
                if p.code.is_none() && p.remember.is_none() && p.text.chars().count() < 260 =>
            {
                (420.0, 470.0)
            }
            Page::About(_) => (420.0, 560.0),
            Page::Home(_) => (420.0, 680.0),
            // Three groups of options (spec §8.6): a little taller; it still scrolls on small
            // screens.
            Page::LinkOpen(_) => (420.0, 680.0),
            _ => (420.0, 600.0),
        }
    }

    /// Basic shape checks of a request read from stdin (it comes from our own process, but
    /// the child must not trust a malformed one): sizes and counts bounded, ids non-zero.
    pub fn valid(&self) -> bool {
        match self {
            Page::Dialog(p) => {
                !p.buttons.is_empty()
                    && p.buttons.len() <= MAX_BUTTONS
                    && p.buttons.iter().all(|(id, _)| *id != 0)
                    && p.copy
                        .as_ref()
                        .is_none_or(|c| c.chars().count() <= MESSAGE_SHOWN_MAX)
                    && p.remember.as_ref().is_none_or(|r| r.fits(&p.buttons))
            }
            Page::Offer(p) => p.files.len() <= OFFER_FILES_SHOWN,
            Page::Trusted { rows } => rows.len() <= MAX_ROWS,
            Page::Links { rows } => rows.len() <= MAX_ROWS,
            Page::Devices { rows } => rows.len() <= MAX_ROWS,
            Page::Home(p) => Theme::from_id(&p.theme).is_some(),
            Page::AiClients { rows } => !rows.is_empty() && rows.len() <= MAX_AI_CLIENTS,
            Page::Message(p) => {
                p.text.chars().count() <= MESSAGE_SHOWN_MAX
                    && p.remember.as_ref().is_none_or(|r| {
                        p.ask && (r.accept, r.always) == (MSG_ACCEPT, MSG_ACCEPT_ALWAYS)
                    })
            }
            _ => true,
        }
    }

    /// The window may write to the clipboard (a message, or a dialog with a Copy box).
    pub fn copies(&self) -> bool {
        match self {
            Page::Message(_) => true,
            Page::Dialog(p) => p.copy.is_some(),
            _ => false,
        }
    }
}

/// What the child tells the parent (one JSON line each on stdout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Reply {
    /// The window is visible (before this, a failure means "use the native dialog").
    Shown,
    /// A button id (`BTN_*`, or [`LINK_DECLINE`]…).
    Choice { id: u32 },
    /// "Open link" with these options: files `way`, messages `msg` (spec §8.6), `ai`.
    Link {
        way: LinkWay,
        msg: LinkWay,
        ai: AiMode,
    },
    /// The button of row `i` (unlink: the window stays open; trusted: closes).
    Row { i: u32 },
    /// "Connect" on `Page::AiClients`: bit `i` set = row `i` ticked (never 0).
    Picks { mask: u32 },
}

/// What the window must do after an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Tell the parent now, keep the window open (unlink a row).
    Emit(Reply),
    /// Close the window; `Some` is the answer, `None` the default.
    Finish(Option<Reply>),
    /// Redraw the window in this theme (the home window's theme group).
    Retheme(Theme),
}

/// Button ids of the link pages (the generic dialogs use `gui::BTN_*`).
pub const LINK_DECLINE: u32 = 101;
pub const LINK_ACCEPT: u32 = 102;
/// "They match, link": accept and mark the device verified.
pub const LINK_MATCH: u32 = 103;
pub const LINK_CANCEL: u32 = 104;
pub const LINK_OPEN: u32 = 105;
pub const MSG_DECLINE: u32 = 111;
pub const MSG_ACCEPT: u32 = 112;
pub const MSG_CLOSE: u32 = 113;
/// "Receive" with "don't ask again until Hoppy closes" ticked (native: its own button).
pub const MSG_ACCEPT_ALWAYS: u32 = 114;
pub const LIST_DONE: u32 = 121;

/// A dialog on screen: the page plus what the user did so far.
#[derive(Debug, Clone)]
pub struct DialogFlow {
    page: Page,
    armed: bool,
    way: LinkWay,
    msg: LinkWay,
    ai: AiMode,
    copied: bool,
    /// The "don't ask again" box is ticked.
    remember: bool,
    /// Rows already acted on (unlinked).
    done: Vec<bool>,
    /// The home window's theme (index in `Theme::ALL`).
    theme: usize,
    /// The ticked boxes of `Page::AiClients` (all at first).
    picked: Vec<bool>,
}

impl DialogFlow {
    pub fn new(page: Page) -> Self {
        let (way, msg, ai) = match &page {
            Page::LinkOpen(p) => (p.way, p.msg, p.ai),
            _ => (LinkWay::Both, LinkWay::Both, AiMode::Ask),
        };
        let rows = match &page {
            Page::Trusted { rows } => rows.len(),
            Page::Links { rows } => rows.len(),
            _ => 0,
        };
        let theme = match &page {
            Page::Home(p) => Theme::ALL.iter().position(|t| t.id() == p.theme),
            _ => None,
        };
        let picked = match &page {
            Page::AiClients { rows } => vec![true; rows.len().min(MAX_AI_CLIENTS)],
            _ => Vec::new(),
        };
        DialogFlow {
            picked,
            theme: theme.unwrap_or(0),
            armed: !page.unrequested(),
            page,
            way,
            msg,
            ai,
            copied: false,
            remember: false,
            done: vec![false; rows],
        }
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Whether the accepting buttons are still disabled (call [`Self::arm`] after
    /// [`ARM_DELAY`] from the moment the window appeared).
    pub fn needs_arming(&self) -> bool {
        !self.armed
    }

    pub fn arm(&mut self) {
        self.armed = true;
    }

    /// "Open a link" with files and messages both `none` (or messages off): not allowed
    /// (spec §8.6), the Link button stays disabled.
    fn allows_nothing(&self) -> bool {
        matches!(self.page, Page::LinkOpen(_))
            && self.way == LinkWay::None
            && !messages_on(self.msg, self.ai)
    }

    /// The page's "don't ask again" checkbox, if it has one.
    fn remember_box(&self) -> Option<&Remember> {
        match &self.page {
            Page::Dialog(p) => p.remember.as_ref(),
            Page::Message(p) if p.ask => p.remember.as_ref(),
            _ => None,
        }
    }

    /// The window's title.
    pub fn title(&self, s: &Strings) -> String {
        let t = texts(s.italian);
        match &self.page {
            Page::Offer(_) => s.incoming_title.to_owned(),
            Page::Dialog(p) if p.title.starts_with("Hoppy") => p.title.clone(),
            Page::Dialog(p) => format!("Hoppy — {}", p.title),
            Page::About(_) => format!("Hoppy — {}", s.menu_about.trim_end_matches('…')),
            Page::Trusted { .. } => format!("Hoppy — {}", t.trusted_title),
            Page::LinkRequest(_) | Page::LinkOpen(_) => format!("Hoppy — {}", t.link_window),
            Page::Message(_) => format!("Hoppy — {}", t.msg_window),
            Page::Links { .. } => format!("Hoppy — {}", t.links_title),
            Page::Devices { .. } => format!("Hoppy — {}", t.pick_title),
            Page::Home(_) => "Hoppy".to_owned(),
            Page::AiClients { .. } => format!("Hoppy — {}", t.ai_title),
        }
    }

    /// The buttons shown now (id, guarded = needs arming).
    fn buttons(&self, s: &Strings) -> Vec<(Button, bool)> {
        let t = texts(s.italian);
        let choose = |id, label: &str, primary| Button::choose(id, label, primary);
        match &self.page {
            Page::Offer(p) => {
                let mut b = vec![
                    (choose(BTN_DECLINE, s.decline, false), false),
                    (choose(BTN_ACCEPT, s.accept, p.code.is_none()), true),
                ];
                if p.code.is_some() {
                    b.push((choose(BTN_MATCH, s.match_accept, true), true));
                }
                b
            }
            Page::Dialog(p) => {
                let primary_first = matches!(p.kind, DialogKind::Info | DialogKind::Error);
                p.buttons
                    .iter()
                    .enumerate()
                    .map(|(i, (id, label))| (choose(*id, label, primary_first && i == 0), false))
                    .collect()
            }
            Page::About(p) => {
                let mut b = Vec::new();
                if !p.dev {
                    b.push(choose(BTN_CHECK_UPDATES, s.menu_check_updates, true));
                }
                b.extend([
                    choose(BTN_GITHUB, s.about_github, false),
                    choose(BTN_LEGAL, s.about_legal, false),
                    choose(BTN_DIAGNOSTICS, s.about_diagnostics, false),
                    choose(BTN_CLOSE, s.close, p.dev),
                ]);
                b.into_iter().map(|b| (b, false)).collect()
            }
            Page::Trusted { .. } | Page::Links { .. } => {
                vec![(choose(LIST_DONE, t.done, true), false)]
            }
            Page::LinkRequest(p) => {
                let mut b = vec![
                    (choose(LINK_DECLINE, s.decline, false), false),
                    (choose(LINK_ACCEPT, t.link_accept, p.code.is_none()), true),
                ];
                if p.code.is_some() {
                    b.push((choose(LINK_MATCH, t.link_match, true), true));
                }
                b
            }
            Page::LinkOpen(_) => vec![
                (choose(LINK_CANCEL, s.cancel, false), false),
                (choose(LINK_OPEN, t.link_open, true), false),
            ],
            Page::Message(p) if p.ask => vec![
                (choose(MSG_DECLINE, s.decline, false), false),
                (choose(MSG_ACCEPT, t.msg_accept, true), true),
            ],
            Page::Message(_) => vec![(choose(MSG_CLOSE, s.close, false), false)],
            Page::Devices { .. } => vec![(choose(LINK_CANCEL, s.cancel, false), false)],
            Page::Home(p) => {
                let mut b = vec![
                    choose(HOME_SEND, s.menu_send, true),
                    choose(HOME_SEND_TEXT, s.menu_send_text, false),
                    choose(HOME_LINK, s.menu_link, false),
                ];
                // The tray's own texts ("Active links (2)…", "New messages (1)…").
                let links = p.links.to_string();
                if p.links > 0 {
                    b.push(choose(
                        HOME_LINKS,
                        &fill(s.menu_links, &[("n", &links)]),
                        false,
                    ));
                }
                if p.messages > 0 {
                    let text = if p.unread > 0 {
                        fill(s.menu_messages_new, &[("n", &p.unread.to_string())])
                    } else {
                        fill(s.menu_messages, &[("n", &p.messages.to_string())])
                    };
                    b.push(choose(HOME_MESSAGES, &text, false));
                }
                b.extend([
                    choose(HOME_OPEN, s.menu_open, false),
                    choose(HOME_ABOUT, s.menu_about, false),
                    choose(HOME_QUIT, t.home_quit, false),
                ]);
                b.into_iter().map(|b| (b, false)).collect()
            }
            Page::AiClients { .. } => vec![
                (choose(AI_CANCEL, s.cancel, false), false),
                (choose(AI_CONNECT, t.ai_connect, true), false),
            ],
        }
    }

    /// The ticked boxes of `Page::AiClients` as a bit mask (0 = none).
    fn picked_mask(&self) -> u32 {
        self.picked
            .iter()
            .enumerate()
            .filter(|(_, on)| **on)
            .fold(0, |m, (i, _)| m | 1 << i)
    }

    /// A message from the page (already validated by `parse_action`).
    pub fn action(&mut self, action: Action, s: &Strings) -> Vec<Step> {
        match action {
            Action::Cancel | Action::Close | Action::Escape => vec![Step::Finish(None)],
            Action::Choose { i } => {
                let Some((_, guarded)) = self.buttons(s).into_iter().find(|(b, _)| b.i == Some(i))
                else {
                    return Vec::new();
                };
                if guarded && !self.armed || i == LINK_OPEN && self.allows_nothing() {
                    return Vec::new();
                }
                if i == AI_CONNECT && self.picked_mask() == 0 {
                    return Vec::new();
                }
                if matches!(self.page, Page::Home(_)) && i != HOME_QUIT {
                    return vec![Step::Emit(Reply::Choice { id: i })];
                }
                vec![Step::Finish(self.answer(i))]
            }
            Action::Opt { g: 0, v } if matches!(self.page, Page::Home(_)) => {
                let v = v as usize;
                match Theme::ALL.get(v) {
                    Some(&theme) if v != self.theme => {
                        self.theme = v;
                        vec![
                            Step::Emit(Reply::Choice {
                                id: HOME_THEME_FIRST + v as u32,
                            }),
                            Step::Retheme(theme),
                        ]
                    }
                    _ => Vec::new(),
                }
            }
            Action::Opt { g, v } => {
                if let Page::LinkOpen(_) = self.page {
                    let v = v as usize;
                    match g {
                        0 if v < LinkWay::ALL.len() => self.way = LinkWay::ALL[v],
                        1 if v < LinkWay::ALL.len() => self.msg = LinkWay::ALL[v],
                        2 if v < AiMode::CHOICES.len() => self.ai = AiMode::CHOICES[v],
                        _ => {}
                    }
                }
                Vec::new()
            }
            Action::Row { i } => {
                let i = i as usize;
                match &self.page {
                    Page::Links { .. } if self.done.get(i) == Some(&false) => {
                        self.done[i] = true;
                        vec![Step::Emit(Reply::Row { i: i as u32 })]
                    }
                    Page::Trusted { rows } if i < rows.len() => {
                        vec![Step::Finish(Some(Reply::Row { i: i as u32 }))]
                    }
                    Page::Devices { rows } if i < rows.len() => {
                        vec![Step::Finish(Some(Reply::Row { i: i as u32 }))]
                    }
                    _ => Vec::new(),
                }
            }
            Action::Copy => {
                if self.page.copies() {
                    self.copied = true;
                }
                Vec::new()
            }
            Action::Remember { on } => {
                if self.remember_box().is_some() {
                    self.remember = on;
                }
                Vec::new()
            }
            Action::Toggle { i, on } => {
                if let Some(box_on) = self.picked.get_mut(i as usize) {
                    *box_on = on;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn answer(&self, id: u32) -> Option<Reply> {
        match (&self.page, id) {
            (Page::LinkOpen(_), LINK_OPEN) => Some(Reply::Link {
                way: self.way,
                msg: self.msg,
                ai: self.ai,
            }),
            (Page::AiClients { .. }, AI_CONNECT) => Some(Reply::Picks {
                mask: self.picked_mask(),
            }),
            (Page::LinkOpen(_) | Page::Devices { .. } | Page::AiClients { .. }, _)
            | (_, LIST_DONE) => None,
            _ => match self.remember_box() {
                Some(r) if self.remember && id == r.accept => Some(Reply::Choice { id: r.always }),
                _ => Some(Reply::Choice { id }),
            },
        }
    }

    /// What the page shows now.
    pub fn view(&self, s: &Strings) -> View {
        let t = texts(s.italian);
        let mut v = View::default();
        let buttons = self.buttons(s);
        v.buttons = buttons
            .into_iter()
            .map(|(mut b, guarded)| {
                b.disabled = guarded && !self.armed
                    || b.i == Some(LINK_OPEN) && self.allows_nothing()
                    || b.i == Some(AI_CONNECT) && self.picked_mask() == 0;
                b
            })
            .collect();
        v.remember = self.remember_box().map(|r| RememberView {
            label: r.label.clone(),
            hint: r.hint.clone(),
            on: self.remember,
        });
        match &self.page {
            Page::Offer(p) => {
                v.screen = Screen::Offer;
                v.decor = "おとどけ！";
                v.mascot = Mascot::Wow;
                v.title = fill(
                    t.offer_title,
                    &[("name", &p.name), ("n", &p.count.to_string())],
                );
                v.header = format!("{} · {}", p.platform, p.size);
                v.items = p.files.clone();
                let more = p.count.saturating_sub(p.files.len());
                if more > 0 {
                    v.items
                        .push(fill(s.incoming_more, &[("n", &more.to_string())]));
                }
                v.items_label = t.files.to_owned();
                v.note = p.note.clone();
                v.tone = if p.security == Security::Plain || p.note.contains('\n') {
                    Tone::Warn
                } else {
                    Tone::Normal
                };
                // The note already says to compare the pictures: no second intro.
                v.code = p.code.as_ref().map(|c| code_panel(s, c, ""));
                v.footnote = fill(
                    t.offer_timeout,
                    &[("min", &p.timeout_secs.div_ceil(60).to_string())],
                );
                v.focus = Button::choose(BTN_DECLINE, "", false).key();
            }
            Page::Dialog(p) => {
                v.screen = Screen::Dialog;
                (v.decor, v.mascot, v.tone) = match p.kind {
                    DialogKind::Info => ("おしらせ", Mascot::Idle, Tone::Normal),
                    DialogKind::Error => ("あれれ？", Mascot::Oops, Tone::Error),
                    DialogKind::Warning => ("ちゅうい！", Mascot::Think, Tone::Error),
                    DialogKind::Confirm => ("どうする？", Mascot::Idle, Tone::Normal),
                };
                v.title = p
                    .title
                    .strip_prefix("Hoppy — ")
                    .unwrap_or(&p.title)
                    .to_owned();
                v.text = p.text.clone();
                v.note = p.note.clone();
                v.code = p.code.as_ref().map(|c| code_panel(s, c, ""));
                v.message = p.copy.as_ref().map(|c| MessageView {
                    label: v.title.clone(),
                    text: c.clone(),
                    copy_label: t.copy.to_owned(),
                    copied_label: t.copied.to_owned(),
                    copy_hint: t.copy_hint.to_owned(),
                    copied: self.copied,
                });
                // The safe first button has the focus (Enter = it), as in the native dialog.
                if let Some(first) = v.buttons.first() {
                    v.focus = first.key();
                }
            }
            Page::About(p) => {
                v.screen = Screen::About;
                v.decor = "ホッピー";
                v.title = "Hoppy".to_owned();
                v.text = t.about_text.to_owned();
                let mut version = p.version.clone();
                if p.dev {
                    version.push_str(s.about_dev);
                }
                let ls = crate::legal::strings(s.italian);
                v.facts = vec![
                    fact(t.version, &version),
                    fact(t.author, gui::AUTHOR),
                    fact(t.project, gui::REPO_URL.trim_start_matches("https://")),
                    fact(
                        &ls.legal,
                        &format!("{} · {} · {}", ls.terms, ls.privacy, ls.licenses),
                    ),
                ];
            }
            Page::Trusted { rows } => {
                v.screen = Screen::List;
                v.decor = "なかよし";
                v.title = t.trusted_title.to_owned();
                v.text = t.trusted_text.to_owned();
                v.rows_label = t.trusted_title.to_owned();
                v.rows = rows
                    .iter()
                    .map(|r| RowView {
                        name: r.name.clone(),
                        detail: fill(t.trusted_detail, &[("fp", &r.fp)]),
                        badge: Some(if r.verified {
                            Badge::Verified
                        } else {
                            Badge::Encrypted
                        }),
                        badge_label: if r.verified {
                            s.ui_badge_verified
                        } else {
                            t.not_verified
                        }
                        .to_owned(),
                        button: s.forget.to_owned() + "…",
                        aria: fill(t.forget_aria, &[("name", &r.name)]),
                        done: false,
                        done_label: String::new(),
                    })
                    .collect();
                if !v.rows.is_empty() {
                    v.focus = "row:0".to_owned();
                }
            }
            Page::LinkRequest(p) => {
                v.screen = Screen::LinkRequest;
                v.decor = "つながる？";
                v.mascot = Mascot::Wow;
                v.title = fill(t.req_title, &[("name", &p.name)]);
                v.header = p.platform.clone();
                v.text = t.req_text.to_owned();
                v.facts = vec![
                    fact(t.files_label, &way_text(t, p.way, &p.name)),
                    fact(t.ai_label, &messages_text(t, p.msg, p.ai, &p.name)),
                    fact(t.security, trust_text(t, p.trust)),
                ];
                let auto = p.ai == AiMode::Auto && messages_on(p.msg, p.ai);
                let mut notes = Vec::new();
                if auto {
                    notes.push(t.ai_auto_warn.to_owned());
                }
                if p.name_clash {
                    notes.push(s.sec_name_clash.to_owned());
                }
                if p.trust != LinkTrust::Verified {
                    notes.push(fill(t.verify_first, &[("name", &p.name)]));
                }
                v.note = notes.join("\n");
                if auto || p.name_clash {
                    v.tone = Tone::Warn;
                }
                v.code = p.code.as_ref().map(|c| code_panel(s, c, ""));
                v.footnote = fill(
                    t.req_timeout,
                    &[("min", &p.timeout_secs.div_ceil(60).to_string())],
                );
                v.focus = Button::choose(LINK_DECLINE, "", false).key();
            }
            Page::LinkOpen(p) => {
                v.screen = Screen::LinkOpen;
                v.decor = "つなごう！";
                v.title = fill(t.open_title, &[("name", &p.name)]);
                v.header = p.platform.clone();
                v.text = t.open_text.to_owned();
                let name = [("name", p.name.as_str())];
                let ways = |hints: [&str; 4], on: LinkWay| GroupView {
                    label: String::new(),
                    options: LinkWay::ALL
                        .iter()
                        .zip(hints)
                        .map(|(&w, hint)| OptionView {
                            label: option_text(t, w).to_owned(),
                            hint: fill(hint, &name),
                            on: w == on,
                        })
                        .collect(),
                };
                let files = [
                    t.way_both_hint,
                    t.way_send_hint,
                    t.way_recv_hint,
                    t.files_none_hint,
                ];
                let messages = [
                    t.msg_both_hint,
                    t.msg_send_hint,
                    t.msg_recv_hint,
                    t.msg_none_hint,
                ];
                v.groups = vec![
                    GroupView {
                        label: t.files_label.to_owned(),
                        ..ways(files, self.way)
                    },
                    GroupView {
                        label: t.ai_label.to_owned(),
                        ..ways(messages, self.msg)
                    },
                    GroupView {
                        label: t.ai_mode_label.to_owned(),
                        options: AiMode::CHOICES
                            .iter()
                            .map(|&a| OptionView {
                                label: match a {
                                    AiMode::Auto => t.ai_auto,
                                    _ => t.mode_ask,
                                }
                                .to_owned(),
                                hint: match a {
                                    AiMode::Auto => t.ai_auto_hint.to_owned(),
                                    _ => fill(t.ai_ask_hint, &name),
                                },
                                on: a == self.ai,
                            })
                            .collect(),
                    },
                ];
                let mut notes = Vec::new();
                if self.allows_nothing() {
                    notes.push(t.nothing_allowed.to_owned());
                }
                if p.trust != LinkTrust::Verified {
                    notes.push(fill(t.verify_first, &name));
                }
                if self.ai == AiMode::Auto && messages_on(self.msg, self.ai) {
                    notes.push(t.ai_auto_warn.to_owned());
                }
                if self.allows_nothing()
                    || self.ai == AiMode::Auto && messages_on(self.msg, self.ai)
                {
                    v.tone = Tone::Warn;
                }
                v.note = notes.join("\n");
            }
            Page::Message(p) => {
                v.screen = Screen::Message;
                v.decor = "メッセージ";
                v.mascot = Mascot::Wow;
                let title = match (p.ask, p.kind) {
                    (true, MessageKind::Prompt) => t.msg_ask_prompt,
                    (true, MessageKind::Text) => t.msg_ask_title,
                    (false, MessageKind::Prompt) => t.msg_prompt_title,
                    (false, MessageKind::Text) => t.msg_title,
                };
                v.title = p.titled(fill(title, &[("name", &p.name)]), s.italian);
                v.note = t.msg_untrusted.to_owned();
                v.tone = Tone::Warn;
                v.message = Some(MessageView {
                    label: fill(t.msg_title, &[("name", &p.name)]),
                    text: p.text.clone(),
                    copy_label: t.copy.to_owned(),
                    copied_label: t.copied.to_owned(),
                    copy_hint: t.copy_hint.to_owned(),
                    copied: self.copied,
                });
                v.focus = if p.ask {
                    Button::choose(MSG_DECLINE, "", false).key()
                } else {
                    "msg:copy".to_owned()
                };
            }
            Page::Links { rows } => {
                v.screen = Screen::List;
                v.decor = "つながり";
                v.title = t.links_title.to_owned();
                v.text = if rows.is_empty() {
                    t.links_none.to_owned()
                } else {
                    t.links_text.to_owned()
                };
                v.rows_label = t.links_title.to_owned();
                v.rows = rows
                    .iter()
                    .zip(&self.done)
                    .map(|(r, &done)| RowView {
                        name: r.name.clone(),
                        detail: if r.device_only {
                            t.device_auto_detail.to_owned()
                        } else {
                            r.detail(t)
                        },
                        badge: None,
                        badge_label: String::new(),
                        button: if r.device_only { t.ask_again } else { t.unlink }.to_owned(),
                        aria: fill(
                            if r.device_only {
                                t.ask_again_aria
                            } else {
                                t.unlink_aria
                            },
                            &[("name", &r.name)],
                        ),
                        done,
                        done_label: if r.device_only {
                            t.asks_again
                        } else {
                            t.unlinked
                        }
                        .to_owned(),
                    })
                    .collect();
                if let Some(i) = self.done.iter().position(|d| !d) {
                    v.focus = format!("row:{i}");
                }
            }
            Page::Devices { rows } => {
                v.screen = Screen::List;
                v.decor = "どれにする？";
                v.title = t.pick_title.to_owned();
                v.text = t.pick_text.to_owned();
                v.rows_label = t.pick_title.to_owned();
                v.rows = rows
                    .iter()
                    .map(|r| RowView {
                        name: r.name.clone(),
                        detail: if r.linked {
                            format!("{} · {}", r.platform, t.linked_already)
                        } else {
                            r.platform.clone()
                        },
                        badge: Some(if r.verified {
                            Badge::Verified
                        } else {
                            Badge::Encrypted
                        }),
                        badge_label: if r.verified {
                            s.ui_badge_verified
                        } else {
                            s.ui_badge_encrypted
                        }
                        .to_owned(),
                        button: t.link_open.to_owned(),
                        aria: fill(t.pick_aria, &[("name", &r.name)]),
                        done: false,
                        done_label: String::new(),
                    })
                    .collect();
                if !v.rows.is_empty() {
                    v.focus = "row:0".to_owned();
                }
            }
            Page::Home(p) => {
                v.screen = Screen::Home;
                v.decor = "おかえり！";
                v.title = t.home_title.to_owned();
                v.header = fill(s.menu_header, &[("name", &p.name)]);
                v.text = t.home_text.to_owned();
                v.footnote = t.home_footnote.to_owned();
                v.note = match p.panel {
                    Some(PanelHint::Gnome) => t.home_hint_gnome.to_owned(),
                    Some(PanelHint::Other) => t.home_hint_other.to_owned(),
                    None => String::new(),
                };
                v.groups = vec![GroupView {
                    label: s.menu_theme.to_owned(),
                    options: Theme::ALL
                        .iter()
                        .enumerate()
                        .map(|(i, th)| OptionView {
                            label: th.label().to_owned(),
                            hint: String::new(),
                            on: i == self.theme,
                        })
                        .collect(),
                }];
                v.focus = Button::choose(HOME_SEND, "", true).key();
            }
            Page::AiClients { rows } => {
                v.screen = Screen::Dialog;
                v.decor = "つなごう！";
                v.title = t.ai_title.to_owned();
                v.text = t.ai_text.to_owned();
                v.picks = Some(PicksView {
                    label: t.ai_list_label.to_owned(),
                    items: rows
                        .iter()
                        .zip(&self.picked)
                        .map(|(r, &on)| OptionView {
                            label: r.label.clone(),
                            hint: if r.linked {
                                t.ai_linked.to_owned()
                            } else {
                                String::new()
                            },
                            on,
                        })
                        .collect(),
                });
                v.footnote = t.ai_footnote.to_owned();
                if self.picked_mask() == 0 {
                    v.note = t.ai_none_picked.to_owned();
                    v.focus = Button::choose(AI_CANCEL, "", false).key();
                } else {
                    v.focus = Button::choose(AI_CONNECT, "", true).key();
                }
            }
        }
        v
    }
}

fn fact(label: &str, value: &str) -> FactView {
    FactView {
        label: label.to_owned(),
        value: value.to_owned(),
    }
}

fn code_panel(s: &Strings, code: &[Emoji], name: &str) -> CodePanelView {
    CodePanelView {
        label: s.ui_code.to_owned(),
        intro: if name.is_empty() {
            String::new()
        } else {
            fill(texts(s.italian).compare, &[("name", name)])
        },
        emoji: code
            .iter()
            .take(4)
            .map(|e| EmojiView {
                emoji: e.emoji.clone(),
                name: e.name.clone(),
            })
            .collect(),
        match_label: String::new(),
        later_label: String::new(),
        state: PanelState::Show,
        result: String::new(),
    }
}

pub fn way_text(t: &Texts, way: LinkWay, name: &str) -> String {
    match way {
        LinkWay::Both => t.way_both.to_owned(),
        LinkWay::SendOnly => fill(t.way_send, &[("name", name)]),
        LinkWay::RecvOnly => fill(t.way_recv, &[("name", name)]),
        LinkWay::None => t.way_none.to_owned(),
    }
}

/// The short label of a direction option ("Both ways", "Send only", …).
pub fn option_text(t: &Texts, way: LinkWay) -> &'static str {
    match way {
        LinkWay::Both => t.opt_both,
        LinkWay::SendOnly => t.opt_send,
        LinkWay::RecvOnly => t.opt_recv,
        LinkWay::None => t.opt_none,
    }
}

/// Messages can travel on the link at all (a direction, and AI not off).
pub fn messages_on(msg: LinkWay, ai: AiMode) -> bool {
    msg != LinkWay::None && ai != AiMode::Off
}

/// The AI messages of a link: "None", or "Both ways · Ask each time" (spec §8.6).
pub fn messages_text(t: &Texts, msg: LinkWay, ai: AiMode, name: &str) -> String {
    if messages_on(msg, ai) {
        format!("{} · {}", way_text(t, msg, name), ai_text(t, ai))
    } else {
        t.msg_none.to_owned()
    }
}

pub fn ai_text(t: &Texts, ai: AiMode) -> &'static str {
    match ai {
        AiMode::Off => t.ai_off,
        AiMode::Ask => t.ai_ask,
        AiMode::Auto => t.ai_auto,
    }
}

fn trust_text(t: &Texts, trust: LinkTrust) -> &'static str {
    match trust {
        LinkTrust::Verified => t.trust_verified,
        LinkTrust::Known => t.trust_known,
        LinkTrust::New => t.trust_new,
    }
}

// ---------------------------------------------------------------- native fallbacks

/// The native dialog for a link request: Decline (default) / Accept / "They match, link".
pub fn link_request_fallback(s: &Strings, p: &LinkRequest) -> DialogView {
    let t = texts(s.italian);
    let mut buttons = vec![
        (LINK_DECLINE, s.decline.to_owned()),
        (LINK_ACCEPT, t.link_accept.to_owned()),
    ];
    let code = p.code.as_ref().map(|c| CodeView {
        emoji: std::array::from_fn(|i| static_emoji(c.get(i).map_or("", |e| e.emoji.as_str()))),
        names: std::array::from_fn(|i| static_emoji(c.get(i).map_or("", |e| e.name.as_str()))),
    });
    if code.is_some() {
        buttons.push((LINK_MATCH, t.link_match.to_owned()));
    }
    DialogView {
        title: format!("Hoppy — {}", fill(t.req_title, &[("name", &p.name)])),
        text: format!(
            "{}\n\n{}: {}\n{}: {}\n{}: {}",
            t.req_text,
            t.files_label,
            way_text(t, p.way, &p.name),
            t.ai_label,
            messages_text(t, p.msg, p.ai, &p.name),
            t.security,
            trust_text(t, p.trust)
        ),
        note: if p.trust == LinkTrust::Verified {
            String::new()
        } else {
            fill(t.verify_first, &[("name", &p.name)])
        },
        details: code.is_some().then(|| s.verify_details.to_owned()),
        code,
        buttons,
        timeout: Some(Duration::from_secs(p.timeout_secs.max(1))),
        kind: DialogKind::Confirm,
        remember: None,
    }
}

/// `CodeView` holds `&'static str`s (the SAS tables): find the same string there.
fn static_emoji(text: &str) -> &'static str {
    hoppy_core::SAS_EMOJI
        .iter()
        .find_map(|e| {
            if e.emoji == text {
                Some(e.emoji)
            } else if e.en == text {
                Some(e.en)
            } else if e.it == text {
                Some(e.it)
            } else {
                None
            }
        })
        .unwrap_or("?")
}

/// The native "open a link" question: only the defaults (files and messages both ways, AI
/// asks) or Cancel.
pub fn link_open_fallback(s: &Strings, p: &LinkOpen) -> DialogView {
    let t = texts(s.italian);
    DialogView {
        title: format!("Hoppy — {}", fill(t.open_title, &[("name", &p.name)])),
        text: format!(
            "{}\n\n{}: {}\n{}: {}",
            t.open_text,
            t.files_label,
            way_text(t, p.way, &p.name),
            t.ai_label,
            messages_text(t, p.msg, p.ai, &p.name)
        ),
        buttons: vec![
            (LINK_CANCEL, s.cancel.to_owned()),
            (LINK_OPEN, t.link_open.to_owned()),
        ],
        kind: DialogKind::Confirm,
        ..Default::default()
    }
}

/// The native message box: the text (cut), Close, or Decline / Accept when asking.
pub fn message_fallback(s: &Strings, p: &MessagePage) -> DialogView {
    let t = texts(s.italian);
    let title = if p.ask { t.msg_ask_title } else { t.msg_title };
    DialogView {
        title: format!(
            "Hoppy — {}",
            p.titled(fill(title, &[("name", &p.name)]), s.italian)
        ),
        text: display_text(&p.text.replace('\n', " ⏎ "), 1200),
        note: t.msg_untrusted.to_owned(),
        buttons: if p.ask {
            let mut b = vec![
                (MSG_DECLINE, s.decline.to_owned()),
                (MSG_ACCEPT, t.msg_accept.to_owned()),
            ];
            if let Some(r) = &p.remember {
                b.push((MSG_ACCEPT_ALWAYS, r.button.clone()));
            }
            b
        } else {
            vec![(MSG_CLOSE, s.close.to_owned())]
        },
        timeout: p.timeout_secs.map(Duration::from_secs),
        kind: DialogKind::Info,
        ..Default::default()
    }
}

/// The native active-links box: Done (default) and "Unlink X" for the first three open
/// links; ids `1000 + row`.
pub fn links_fallback(s: &Strings, rows: &[ActiveLink], done: &[bool]) -> DialogView {
    let t = texts(s.italian);
    let mut buttons = vec![(LIST_DONE, t.done.to_owned())];
    let mut lines = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let closed = done.get(i).copied().unwrap_or(false);
        let (detail, done_label, aria) = if r.device_only {
            (
                t.device_auto_detail.to_owned(),
                t.asks_again,
                t.ask_again_aria,
            )
        } else {
            (r.detail(t), t.unlinked, t.unlink_aria)
        };
        lines.push(format!(
            "• {} — {detail}{}",
            r.name,
            if closed {
                format!(" ({done_label})")
            } else {
                String::new()
            }
        ));
        if !closed && buttons.len() < 4 {
            buttons.push((
                FALLBACK_ROW_FIRST + i as u32,
                fill(aria, &[("name", &r.name)]),
            ));
        }
    }
    DialogView {
        title: format!("Hoppy — {}", t.links_title),
        text: if rows.is_empty() {
            t.links_none.to_owned()
        } else {
            format!("{}\n\n{}", t.links_text, lines.join("\n"))
        },
        buttons,
        kind: DialogKind::Info,
        ..Default::default()
    }
}

/// The native device list: Cancel (default) and the first five devices; ids `1000 + row`.
pub fn devices_fallback(s: &Strings, rows: &[DeviceRow]) -> DialogView {
    let t = texts(s.italian);
    let mut buttons = vec![(LINK_CANCEL, s.cancel.to_owned())];
    buttons.extend(rows.iter().take(MAX_BUTTONS - 1).enumerate().map(|(i, r)| {
        (
            FALLBACK_ROW_FIRST + i as u32,
            format!("{} · {}", r.name, r.platform),
        )
    }));
    DialogView {
        title: format!("Hoppy — {}", t.pick_title),
        text: t.pick_text.to_owned(),
        buttons,
        kind: DialogKind::Confirm,
        ..Default::default()
    }
}

/// "Connect an AI…" without the webview: the apps listed, Cancel (the default) or Connect
/// (all of them).
pub fn ai_clients_fallback(s: &Strings, rows: &[AiClientRow]) -> DialogView {
    let t = texts(s.italian);
    let mut text = t.ai_text.to_owned();
    for r in rows.iter().take(MAX_AI_CLIENTS) {
        text.push_str("\n• ");
        text.push_str(&r.label);
        if r.linked {
            text.push_str(&format!(" ({})", t.ai_linked));
        }
    }
    DialogView {
        title: format!("Hoppy — {}", t.ai_title),
        text,
        note: t.ai_footnote.to_owned(),
        buttons: vec![
            (AI_CANCEL, s.cancel.to_owned()),
            (AI_CONNECT, t.ai_connect.to_owned()),
        ],
        kind: DialogKind::Confirm,
        ..Default::default()
    }
}

/// The rows ticked in a [`Reply::Picks`] mask (indices below `len`).
pub fn picked_rows(mask: u32, len: usize) -> Vec<usize> {
    (0..len.min(MAX_AI_CLIENTS))
        .filter(|i| mask & (1 << i) != 0)
        .collect()
}

/// Native fallback button ids of list rows: `FALLBACK_ROW_FIRST + index`.
pub const FALLBACK_ROW_FIRST: u32 = 1000;

// ---------------------------------------------------------------- strings

/// The dialogs' own strings (IT/EN like `gui::Strings`; the rest comes from there).
pub struct Texts {
    pub files: &'static str,
    pub offer_title: &'static str,
    pub offer_timeout: &'static str,
    pub req_timeout: &'static str,
    pub compare: &'static str,
    pub about_text: &'static str,
    pub version: &'static str,
    pub author: &'static str,
    pub project: &'static str,
    pub done: &'static str,
    pub trusted_title: &'static str,
    pub trusted_text: &'static str,
    pub trusted_detail: &'static str,
    pub not_verified: &'static str,
    pub forget_aria: &'static str,
    pub link_window: &'static str,
    pub req_title: &'static str,
    pub req_text: &'static str,
    pub direction: &'static str,
    pub way_both: &'static str,
    pub way_send: &'static str,
    pub way_recv: &'static str,
    pub way_both_hint: &'static str,
    pub way_send_hint: &'static str,
    pub way_recv_hint: &'static str,
    pub ai_label: &'static str,
    /// Spec §8.6: the files direction ("Files"), its "none" texts, the short option labels,
    /// the messages directions' hints, the AI mode group.
    pub files_label: &'static str,
    pub way_none: &'static str,
    pub opt_both: &'static str,
    pub opt_send: &'static str,
    pub opt_recv: &'static str,
    pub opt_none: &'static str,
    pub files_none_hint: &'static str,
    pub msg_both_hint: &'static str,
    pub msg_send_hint: &'static str,
    pub msg_recv_hint: &'static str,
    pub msg_none_hint: &'static str,
    pub msg_none: &'static str,
    pub ai_mode_label: &'static str,
    pub mode_ask: &'static str,
    pub nothing_allowed: &'static str,
    pub ai_off: &'static str,
    pub ai_ask: &'static str,
    pub ai_auto: &'static str,
    pub ai_off_hint: &'static str,
    pub ai_ask_hint: &'static str,
    pub ai_auto_hint: &'static str,
    pub ai_auto_warn: &'static str,
    pub security: &'static str,
    pub trust_verified: &'static str,
    pub trust_known: &'static str,
    pub trust_new: &'static str,
    pub verify_first: &'static str,
    pub link_accept: &'static str,
    pub link_match: &'static str,
    pub open_title: &'static str,
    pub open_text: &'static str,
    pub link_open: &'static str,
    pub msg_window: &'static str,
    pub msg_title: &'static str,
    pub msg_prompt_title: &'static str,
    pub msg_ask_title: &'static str,
    pub msg_ask_prompt: &'static str,
    pub msg_untrusted: &'static str,
    /// Spec §8.5, after the title: "canale {channel}".
    pub msg_channel: &'static str,
    pub msg_accept: &'static str,
    pub copy: &'static str,
    pub copied: &'static str,
    pub copy_hint: &'static str,
    pub links_title: &'static str,
    pub links_text: &'static str,
    pub links_none: &'static str,
    pub unlink: &'static str,
    pub unlink_aria: &'static str,
    pub unlinked: &'static str,
    pub restart_now: &'static str,
    pub not_now: &'static str,
    pub ok: &'static str,
    pub pick_title: &'static str,
    pub pick_text: &'static str,
    pub pick_aria: &'static str,
    pub linked_already: &'static str,
    pub remember: &'static str,
    pub remember_msg_link: &'static str,
    pub remember_msg_device: &'static str,
    pub remember_msg_button: &'static str,
    pub remember_files: &'static str,
    pub remember_folders: &'static str,
    pub remember_link: &'static str,
    pub remember_yes_button: &'static str,
    pub links_auto_until_exit: &'static str,
    pub device_auto_detail: &'static str,
    pub ask_again: &'static str,
    pub ask_again_aria: &'static str,
    pub asks_again: &'static str,
    pub home_title: &'static str,
    pub home_text: &'static str,
    pub home_footnote: &'static str,
    pub home_hint_gnome: &'static str,
    pub home_hint_other: &'static str,
    pub home_quit: &'static str,
    pub panel_note_title: &'static str,
    /// "Connect an AI…" (`Page::AiClients`).
    pub ai_title: &'static str,
    pub ai_text: &'static str,
    pub ai_list_label: &'static str,
    pub ai_linked: &'static str,
    pub ai_connect: &'static str,
    pub ai_none_picked: &'static str,
    pub ai_footnote: &'static str,
}

pub const IT: Texts = Texts {
    files: "File",
    offer_title: "{name} vuole inviarti {n} file",
    offer_timeout: "Se non rispondi entro {min} minuti, l'invio viene rifiutato.",
    req_timeout: "Se non rispondi entro {min} minuti, il collegamento viene rifiutato.",
    compare: "Confronta con lo schermo di {name}: devono esserci le stesse 4 immagini.",
    about_text: "Invia file ai dispositivi vicini, con un saltello.",
    version: "Versione",
    author: "Autore",
    project: "Progetto",
    done: "Fatto",
    trusted_title: "Dispositivi fidati",
    trusted_text: "Hoppy ricorda questi dispositivi. Se ne dimentichi uno, al prossimo contatto sarà nuovo e potrai verificarlo di nuovo.",
    trusted_detail: "Chiave {fp}",
    not_verified: "Non verificato",
    forget_aria: "Dimentica {name}",
    link_window: "collegamento",
    req_title: "{name} vuole collegarsi",
    req_text: "Finché il collegamento è aperto, i file nelle direzioni indicate arrivano senza chiedere e i messaggi IA seguono la modalità indicata. Si chiude quando vuoi, o quando uno dei due si spegne o si riavvia.",
    direction: "Direzione",
    way_both: "In entrambe le direzioni",
    way_send: "Solo da te a {name}",
    way_recv: "Solo da {name} a te",
    way_both_hint: "Tu e {name} potete inviarvi file senza conferma",
    way_send_hint: "{name} riceve i tuoi file senza conferma",
    way_recv_hint: "Ricevi i file di {name} senza conferma",
    ai_label: "Messaggi IA",
    files_label: "File",
    way_none: "Nessun file",
    opt_both: "Entrambe",
    opt_send: "Solo invio",
    opt_recv: "Solo ricezione",
    opt_none: "Nessuno",
    files_none_hint: "Il collegamento non porta file (solo messaggi IA)",
    msg_both_hint: "Tu e {name} potete scambiarvi messaggi e prompt dell'IA",
    msg_send_hint: "Solo i tuoi messaggi IA arrivano a {name}",
    msg_recv_hint: "Ricevi solo i messaggi IA di {name}",
    msg_none_hint: "Il collegamento non porta messaggi IA (solo file)",
    msg_none: "Nessuno",
    ai_mode_label: "Modalità IA",
    mode_ask: "Chiedi",
    nothing_allowed: "Scegli almeno i file o i messaggi IA: un collegamento senza nessuno dei due non serve.",
    ai_off: "No (solo file)",
    ai_ask: "Chiedi ogni volta",
    ai_auto: "Automatici (nessuna conferma)",
    ai_off_hint: "Il collegamento porta solo file",
    ai_ask_hint: "Predefinito: chi riceve conferma ogni messaggio o prompt dell'IA",
    ai_auto_hint: "Nessuna conferma: messaggi e prompt dell'IA arrivano subito",
    ai_auto_warn: "⚠ I messaggi IA arriveranno senza chiedere conferma: scegli «Automatici» solo con un tuo dispositivo.",
    security: "Sicurezza",
    trust_verified: "✓ Verificato",
    trust_known: "🔒 Cifrato · già visto, non verificato",
    trust_new: "🔒 Cifrato · dispositivo nuovo",
    verify_first: "Consiglio: prima di collegarti verifica {name} confrontando le 4 immagini.",
    link_accept: "Collega",
    link_match: "Coincide, collega",
    open_title: "Collegati a {name}",
    open_text: "Scegli cosa può passare. Puoi chiudere il collegamento quando vuoi dal menu di Hoppy.",
    link_open: "Collega",
    msg_window: "messaggio",
    msg_title: "Messaggio da {name}",
    msg_prompt_title: "Prompt da {name}",
    msg_ask_title: "{name} vuole inviarti un messaggio",
    msg_ask_prompt: "{name} vuole inviarti un prompt",
    msg_untrusted: "⚠ Testo arrivato da un altro dispositivo: trattalo come non fidato. Hoppy non lo esegue mai.",
    msg_channel: "canale {channel}",
    msg_accept: "Ricevi",
    copy: "Copia",
    copied: "Copiato ✓",
    copy_hint: "Testo selezionato: premi Ctrl+C (⌘C su Mac) per copiarlo.",
    links_title: "Collegamenti attivi",
    links_text: "Finché sono aperti, i file nelle direzioni indicate arrivano senza chiedere; i messaggi IA seguono la modalità indicata.",
    links_none: "Nessun collegamento attivo.",
    unlink: "Scollega",
    unlink_aria: "Scollega {name}",
    unlinked: "Scollegato",
    restart_now: "Riavvia ora",
    not_now: "Non ora",
    ok: "OK",
    pick_title: "Collega a un dispositivo",
    pick_text: "Scegli il dispositivo: poi decidi cosa può passare. Anche sull'altro dispositivo verrà chiesto il permesso.",
    pick_aria: "Collega a {name}",
    linked_already: "già collegato",
    remember: "Non chiedermelo più finché Hoppy resta aperto",
    remember_msg_link: "Vale per i messaggi di questo collegamento con {name}. Alla chiusura di Hoppy torna a chiedere.",
    remember_msg_device: "Vale per i messaggi di {name} (solo con la sua chiave attuale). Alla chiusura di Hoppy torna a chiedere.",
    remember_msg_button: "Ricevi e non chiedere più",
    remember_files: "Vale per i file che l'IA invia a {name} sui collegamenti. Alla chiusura di Hoppy torna a chiedere.",
    remember_folders: "Vale per i file che l'IA invia a {name} da queste stesse cartelle (non dalle sottocartelle). Alla chiusura di Hoppy torna a chiedere.",
    remember_link: "Vale per i collegamenti con {name} con queste stesse opzioni. Alla chiusura di Hoppy torna a chiedere.",
    remember_yes_button: "Sì, e non chiedere più",
    links_auto_until_exit: "automatici finché Hoppy resta aperto",
    device_auto_detail: "Messaggi IA senza collegamento: automatici finché Hoppy resta aperto",
    ask_again: "Chiedi di nuovo",
    ask_again_aria: "Chiedi di nuovo per i messaggi di {name}",
    asks_again: "Chiede di nuovo",
    home_title: "Pronto a ricevere",
    home_text: "Chi usa Hoppy sulla tua stessa rete Wi-Fi può inviarti file: prima di salvarli te lo chiedo sempre.",
    home_footnote: "Puoi chiudere questa finestra: Hoppy resta attivo.",
    home_hint_gnome: "Nessuna icona nella barra in alto: installa l'estensione «AppIndicator and KStatusNotifierItem Support» (app Gestore estensioni), poi esci e rientra. Fino ad allora apri Hoppy dalle applicazioni per ritrovare questa finestra.",
    home_hint_other: "Il pannello non mostra l'icona di Hoppy: aggiungi al pannello l'area di notifica (vassoio di sistema / Status Notifier). Fino ad allora apri Hoppy dalle applicazioni per ritrovare questa finestra.",
    home_quit: "Esci da Hoppy",
    panel_note_title: "Hoppy è attivo, ma senza icona nel pannello",
    ai_title: "Collega un'AI",
    ai_text: "Queste app di IA sono su questo computer. Quelle spuntate potranno usare Hoppy: inviare file e messaggi ai tuoi dispositivi, sempre con la tua conferma qui.",
    ai_list_label: "App di IA trovate",
    ai_linked: "già collegato",
    ai_connect: "Collega",
    ai_none_picked: "Spunta almeno un'app da collegare.",
    ai_footnote: "Hoppy aggiunge solo la propria voce alle impostazioni di ogni app (e ne tiene una copia di sicurezza).",
};

pub const EN: Texts = Texts {
    files: "Files",
    offer_title: "{name} wants to send you {n} file(s)",
    offer_timeout: "If you don't answer within {min} minutes, the transfer is declined.",
    req_timeout: "If you don't answer within {min} minutes, the link is declined.",
    compare: "Compare with {name}'s screen: it must show the same 4 pictures.",
    about_text: "Send files to nearby devices, with a hop.",
    version: "Version",
    author: "Author",
    project: "Project",
    done: "Done",
    trusted_title: "Trusted devices",
    trusted_text: "Hoppy remembers these devices. Forget one and it will be new next time, so you can verify it again.",
    trusted_detail: "Key {fp}",
    not_verified: "Not verified",
    forget_aria: "Forget {name}",
    link_window: "link",
    req_title: "{name} wants to link",
    req_text: "While the link is open, files in the directions below arrive without asking and AI messages follow the mode shown. It ends when you close it, or when either device shuts down or restarts.",
    direction: "Direction",
    way_both: "Both ways",
    way_send: "Only from you to {name}",
    way_recv: "Only from {name} to you",
    way_both_hint: "You and {name} can send each other files without asking",
    way_send_hint: "{name} receives your files without asking",
    way_recv_hint: "You receive {name}'s files without asking",
    ai_label: "AI messages",
    files_label: "Files",
    way_none: "No files",
    opt_both: "Both ways",
    opt_send: "Send only",
    opt_recv: "Receive only",
    opt_none: "None",
    files_none_hint: "The link carries no files (AI messages only)",
    msg_both_hint: "You and {name} can exchange AI messages and prompts",
    msg_send_hint: "Only your AI messages go to {name}",
    msg_recv_hint: "You only receive {name}'s AI messages",
    msg_none_hint: "The link carries no AI messages (files only)",
    msg_none: "None",
    ai_mode_label: "AI mode",
    mode_ask: "Ask",
    nothing_allowed: "Choose files or AI messages, or both: a link with neither is no use.",
    ai_off: "Off (files only)",
    ai_ask: "Ask each time",
    ai_auto: "Automatic (no confirmation)",
    ai_off_hint: "The link carries files only",
    ai_ask_hint: "Default: the receiver confirms each AI message or prompt",
    ai_auto_hint: "No confirmation: AI messages and prompts arrive at once",
    ai_auto_warn: "⚠ AI messages will arrive without asking: choose “Automatic” only with a device of yours.",
    security: "Security",
    trust_verified: "✓ Verified",
    trust_known: "🔒 Encrypted · seen before, not verified",
    trust_new: "🔒 Encrypted · new device",
    verify_first: "Tip: before linking, verify {name} by comparing the 4 pictures.",
    link_accept: "Link",
    link_match: "They match, link",
    open_title: "Link with {name}",
    open_text: "Choose what may pass. You can close the link at any time from Hoppy's menu.",
    link_open: "Link",
    msg_window: "message",
    msg_title: "Message from {name}",
    msg_prompt_title: "Prompt from {name}",
    msg_ask_title: "{name} wants to send you a message",
    msg_ask_prompt: "{name} wants to send you a prompt",
    msg_untrusted: "⚠ Text from another device: treat it as untrusted. Hoppy never runs it.",
    msg_channel: "channel {channel}",
    msg_accept: "Receive",
    copy: "Copy",
    copied: "Copied ✓",
    copy_hint: "Text selected: press Ctrl+C (⌘C on a Mac) to copy it.",
    links_title: "Active links",
    links_text: "While they are open, files in the directions shown arrive without asking; AI messages follow the mode shown.",
    links_none: "No active links.",
    unlink: "Unlink",
    unlink_aria: "Unlink {name}",
    unlinked: "Unlinked",
    restart_now: "Restart now",
    not_now: "Not now",
    ok: "OK",
    pick_title: "Link to a device",
    pick_text: "Choose the device, then what may pass. The other device will be asked too.",
    pick_aria: "Link to {name}",
    linked_already: "already linked",
    remember: "Don't ask again until Hoppy closes",
    remember_msg_link: "For the messages of this link with {name}. Hoppy asks again after it closes.",
    remember_msg_device: "For the messages from {name} (only with its current key). Hoppy asks again after it closes.",
    remember_msg_button: "Receive, don't ask again",
    remember_files: "For the files the AI sends to {name} on links. Hoppy asks again after it closes.",
    remember_folders: "For the files the AI sends to {name} from these same folders (not their subfolders). Hoppy asks again after it closes.",
    remember_link: "For links with {name} with these same options. Hoppy asks again after it closes.",
    remember_yes_button: "Yes, don't ask again",
    links_auto_until_exit: "automatic until Hoppy closes",
    device_auto_detail: "AI messages without a link: automatic until Hoppy closes",
    ask_again: "Ask again",
    ask_again_aria: "Ask again for messages from {name}",
    asks_again: "Asks again",
    home_title: "Ready to receive",
    home_text: "Devices with Hoppy on your Wi-Fi can send you files: you are always asked before anything is saved.",
    home_footnote: "You can close this window: Hoppy keeps running.",
    home_hint_gnome: "No icon in the top bar: install the \"AppIndicator and KStatusNotifierItem Support\" extension (Extension Manager app), then log out and back in. Until then, open Hoppy from the apps to get back to this window.",
    home_hint_other: "Your panel does not show Hoppy's icon: add the notification area (system tray / Status Notifier) to the panel. Until then, open Hoppy from the apps to get back to this window.",
    home_quit: "Quit Hoppy",
    panel_note_title: "Hoppy is running, without a panel icon",
    ai_title: "Connect an AI",
    ai_text: "These AI apps are on this computer. The ticked ones will be able to use Hoppy: send files and messages to your devices, always with your confirmation here.",
    ai_list_label: "AI apps found",
    ai_linked: "already connected",
    ai_connect: "Connect",
    ai_none_picked: "Tick at least one app to connect.",
    ai_footnote: "Hoppy only adds its own entry to each app's settings (and keeps a backup copy).",
};

pub fn texts(italian: bool) -> &'static Texts {
    if italian { &IT } else { &EN }
}

// ---------------------------------------------------------------- samples

/// Every dialog with made-up data, for the smoke test and `tools/sendui_audit.py`.
pub fn sample_pages(s: &Strings) -> Vec<(&'static str, Page)> {
    let code = |italian| {
        let c = CodeView::new(&hoppy_core::Sas::from_value(0x05_1234), italian);
        Some(emoji_of(&c))
    };
    let t = texts(s.italian);
    let sec = |trust| fill(s.sec_code, &[("state", trust), ("name", "Pixel di Marco")]);
    let files: Vec<String> = ["foto-mare.jpg", "video-compleanno.mp4", "note.txt"]
        .iter()
        .map(|f| (*f).to_owned())
        .collect();
    vec![
        (
            "offer",
            Page::Offer(OfferPage {
                name: "Pixel di Marco".into(),
                platform: "Android".into(),
                count: 8,
                size: "24.1 MB".into(),
                files: files.clone(),
                security: Security::Encrypted,
                note: sec(s.sec_new),
                code: code(s.italian),
                timeout_secs: gui::ASK_TIMEOUT.as_secs(),
            }),
        ),
        (
            "offer_plain",
            Page::Offer(OfferPage {
                name: "PC-Ufficio".into(),
                platform: "Windows".into(),
                count: 1,
                size: "1.2 MB".into(),
                files: vec!["relazione.pdf".into()],
                security: Security::Plain,
                note: fill(s.sec_plain, &[("name", "PC-Ufficio")]),
                code: None,
                timeout_secs: gui::ASK_TIMEOUT.as_secs(),
            }),
        ),
        (
            "key_warning",
            Page::Dialog((&gui::key_changed_dialog(s, "MacBook Air")).into()),
        ),
        (
            "forget",
            Page::Dialog((&gui::forget_dialog(s, "MacBook Air")).into()),
        ),
        (
            "error",
            Page::Dialog(DialogPage {
                kind: DialogKind::Error,
                title: "Hoppy".into(),
                text: s.too_many_files.into(),
                note: String::new(),
                code: None,
                buttons: vec![(BTN_CLOSE, t.ok.into())],
                timeout_secs: None,
                copy: None,
                remember: None,
            }),
        ),
        (
            "about",
            Page::About(AboutPage {
                version: "0.9.0".into(),
                dev: false,
            }),
        ),
        (
            "trusted",
            Page::Trusted {
                rows: vec![
                    TrustedRow {
                        name: "Pixel di Marco".into(),
                        fp: "ABCD EFGH".into(),
                        verified: true,
                    },
                    TrustedRow {
                        name: "MacBook Air".into(),
                        fp: "K3M9 QX2P".into(),
                        verified: false,
                    },
                ],
            },
        ),
        (
            "link_request",
            Page::LinkRequest(LinkRequest {
                name: "PC-Studio".into(),
                platform: "Windows".into(),
                way: LinkWay::Both,
                msg: LinkWay::Both,
                ai: AiMode::Ask,
                trust: LinkTrust::Known,
                name_clash: false,
                code: code(s.italian),
                timeout_secs: gui::ASK_TIMEOUT.as_secs(),
            }),
        ),
        (
            "link_open",
            Page::LinkOpen(LinkOpen {
                name: "PC-Studio".into(),
                platform: "Windows".into(),
                trust: LinkTrust::New,
                way: LinkWay::Both,
                msg: LinkWay::Both,
                ai: AiMode::Ask,
            }),
        ),
        (
            // Spec §8.6: messages only, both ways, automatic (warning shown).
            "link_open_messages",
            Page::LinkOpen(LinkOpen {
                name: "PC-Studio".into(),
                platform: "Windows".into(),
                trust: LinkTrust::Verified,
                way: LinkWay::None,
                msg: LinkWay::Both,
                ai: AiMode::Auto,
            }),
        ),
        (
            // Spec §8.6: files only to the opener's peer, AI messages both ways.
            "link_request_split",
            Page::LinkRequest(LinkRequest {
                name: "PC-Studio".into(),
                platform: "Windows".into(),
                way: LinkWay::RecvOnly,
                msg: LinkWay::Both,
                ai: AiMode::Ask,
                trust: LinkTrust::Verified,
                name_clash: false,
                code: None,
                timeout_secs: gui::ASK_TIMEOUT.as_secs(),
            }),
        ),
        (
            "message",
            Page::Message(MessagePage::new(
                "PC-Studio",
                MessageKind::Prompt,
                "Continua dal punto 3 del piano:\n  - aggiorna i test\n  - poi esegui `python3 tools/dev.py check`",
                false,
            )),
        ),
        (
            "message_ask",
            Page::Message(
                MessagePage::new(
                    "PC-Studio",
                    MessageKind::Prompt,
                    "Riprendi dal punto 3 e dimmi quando hai finito.",
                    true,
                )
                .remembering(s, true),
            ),
        ),
        (
            "ai_files",
            Page::Dialog(
                (&gui::ai_files_dialog(
                    s,
                    &sample_peer(),
                    &crate::control::AiFiles {
                        paths: &[std::path::PathBuf::from("/home/marco/progetto/relazione.pdf")],
                        outside: &[],
                        project: Some(std::path::Path::new("/home/marco/progetto")),
                        link_ai: Some(hoppy_core::LinkAi::Ask),
                        can_remember: true,
                    },
                ))
                    .into(),
            ),
        ),
        (
            "ai_files_outside",
            Page::Dialog(
                (&gui::ai_files_dialog(
                    s,
                    &sample_peer(),
                    &crate::control::AiFiles {
                        paths: &[
                            std::path::PathBuf::from("/home/marco/progetto/relazione.pdf"),
                            std::path::PathBuf::from("/home/marco/.ssh/id_ed25519"),
                        ],
                        outside: &[std::path::PathBuf::from("/home/marco/.ssh/id_ed25519")],
                        project: Some(std::path::Path::new("/home/marco/progetto")),
                        link_ai: None,
                        can_remember: true,
                    },
                ))
                    .into(),
            ),
        ),
        (
            "ai_link",
            Page::Dialog(
                (&gui::ai_link_dialog(
                    s,
                    &sample_peer(),
                    crate::control::LinkTerms::DEFAULT,
                    "ai",
                    Some(TrustState::Known),
                    "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567",
                ))
                    .into(),
            ),
        ),
        (
            "links",
            Page::Links {
                rows: vec![
                    ActiveLink::new("PC-Studio", LinkWay::Both, LinkWay::Both, AiMode::Auto)
                        .until_exit(true),
                    ActiveLink::new(
                        "Pixel di Marco",
                        LinkWay::RecvOnly,
                        LinkWay::Both,
                        AiMode::Ask,
                    ),
                    ActiveLink::new("MacBook Pro", LinkWay::None, LinkWay::SendOnly, AiMode::Auto),
                    ActiveLink::trusted_device("MacBook Air"),
                ],
            },
        ),
        (
            "pick_device",
            Page::Devices {
                rows: vec![
                    DeviceRow {
                        name: "PC-Studio".into(),
                        platform: "Windows".into(),
                        verified: true,
                        linked: true,
                    },
                    DeviceRow {
                        name: "MacBook Air".into(),
                        platform: "macOS".into(),
                        verified: false,
                        linked: false,
                    },
                ],
            },
        ),
        (
            "claude_manual",
            Page::Dialog(gui::claude_setup_page(
                s,
                &crate::claude_setup::Setup::NoClaude {
                    command: "claude mcp add --scope user hoppy -- \"C:\\Program Files\\Hoppy\\hoppy.exe\" mcp".into(),
                },
            )),
        ),
        (
            "ai_clients",
            Page::AiClients {
                rows: vec![
                    AiClientRow {
                        label: "Claude Code".into(),
                        linked: false,
                    },
                    AiClientRow {
                        label: "Cursor".into(),
                        linked: true,
                    },
                    AiClientRow {
                        label: "VS Code".into(),
                        linked: false,
                    },
                ],
            },
        ),
        (
            "ai_summary",
            Page::Dialog(gui::ai_setup_page(
                s,
                &[
                    gui::AiResult {
                        line: "✓ Claude Code: added (claude mcp add → /usr/bin/hoppy)".into(),
                        ok: true,
                        snippet: None,
                    },
                    gui::AiResult {
                        line: "✗ Cursor: /home/marco/.cursor/mcp.json: not plain JSON. Add this by hand:\n{…}".into(),
                        ok: false,
                        snippet: Some("{\n  \"mcpServers\": {\n    \"hoppy\": {\n      \"command\": \"/usr/bin/hoppy\",\n      \"args\": [\"mcp\"]\n    }\n  }\n}".into()),
                    },
                ],
            )),
        ),
        (
            "forget_ai",
            Page::Dialog((&gui::forget_ask_dialog(s, "MacBook Air", "ai")).into()),
        ),
        (
            "verify_ai",
            Page::Dialog(
                (&gui::code_ask_dialog(
                    s,
                    "PC-Studio",
                    false,
                    &hoppy_core::Sas::from_value(0x05_1234),
                ))
                    .into(),
            ),
        ),
        (
            "home",
            Page::Home(HomePage {
                name: "PC-Marco".into(),
                theme: "purikura".into(),
                links: 1,
                messages: 2,
                unread: 1,
                panel: None,
            }),
        ),
        (
            "home_no_panel",
            Page::Home(HomePage {
                name: "PC-Marco".into(),
                theme: "night".into(),
                links: 0,
                messages: 0,
                unread: 0,
                panel: Some(PanelHint::Gnome),
            }),
        ),
    ]
}

/// A made-up nearby device for the samples.
fn sample_peer() -> hoppy_core::Peer {
    hoppy_core::Peer {
        device: DeviceInfo {
            id: "a1b2c3d4".into(),
            name: "PC-Studio".into(),
            platform: "windows".into(),
        },
        addr: std::net::SocketAddr::from(([192, 0, 2, 10], 47471)),
        crypto: Some(1),
        links: Some(1),
    }
}

/// [`sample_pages`] as they look (armed: the audit checks the enabled buttons).
pub fn sample_views(s: &Strings) -> Vec<(&'static str, View)> {
    sample_pages(s)
        .into_iter()
        .map(|(name, page)| {
            let mut f = DialogFlow::new(page);
            f.arm();
            (name, f.view(s))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn home_window_reports_and_stays_open() {
        use super::*;
        let s = &gui::EN;
        let page = HomePage {
            name: "PC".into(),
            theme: "showa".into(),
            links: 0,
            messages: 3,
            unread: 0,
            panel: Some(PanelHint::Other),
        };
        let mut flow = DialogFlow::new(Page::Home(page.clone()));
        assert!(!flow.needs_arming(), "asked for: no arming delay");
        let v = flow.view(s);
        assert_eq!(v.screen, Screen::Home);
        assert_eq!(v.note, texts(false).home_hint_other);
        let ids: Vec<Option<u32>> = v.buttons.iter().map(|b| b.i).collect();
        assert_eq!(
            ids,
            [
                HOME_SEND,
                HOME_SEND_TEXT,
                HOME_LINK,
                HOME_MESSAGES,
                HOME_OPEN,
                HOME_ABOUT,
                HOME_QUIT
            ]
            .map(Some)
        );
        assert_eq!(v.groups[0].options.iter().position(|o| o.on), Some(1));
        // A button reports and keeps the window; Quit closes it.
        assert_eq!(
            flow.action(Action::Choose { i: HOME_SEND }, s),
            [Step::Emit(Reply::Choice { id: HOME_SEND })]
        );
        assert_eq!(
            flow.action(Action::Choose { i: HOME_LINKS }, s),
            [],
            "not shown: no links"
        );
        // A theme: reported and the window re-themed; the same one again: nothing.
        assert_eq!(
            flow.action(Action::Opt { g: 0, v: 4 }, s),
            [
                Step::Emit(Reply::Choice {
                    id: HOME_THEME_FIRST + 4
                }),
                Step::Retheme(Theme::ALL[4])
            ]
        );
        assert!(flow.action(Action::Opt { g: 0, v: 4 }, s).is_empty());
        assert!(flow.action(Action::Opt { g: 0, v: 99 }, s).is_empty());
        assert_eq!(
            flow.view(s).groups[0].options.iter().position(|o| o.on),
            Some(4)
        );
        assert_eq!(
            flow.action(Action::Choose { i: HOME_QUIT }, s),
            [Step::Finish(Some(Reply::Choice { id: HOME_QUIT }))]
        );
        assert_eq!(flow.action(Action::Escape, s), [Step::Finish(None)]);
        assert!(
            !Page::Home(HomePage {
                theme: "nope".into(),
                ..page
            })
            .valid()
        );
    }

    use super::*;
    use crate::gui::{EN, IT};
    use crate::sendui::parse_action;
    use hoppy_core::protocol::FileEntry;
    use hoppy_core::{PeerKey, Sas};

    fn session(trust: Option<TrustState>, encrypted: bool) -> SessionInfo {
        SessionInfo {
            encrypted,
            trust,
            sas: encrypted.then(|| Sas::from_value(0x05_1234)),
            peer: Some(PeerKey {
                id: "id-1".into(),
                name: "Pixel".into(),
                platform: "android".into(),
                fingerprint: "ABCDEFGHIJKL".into(),
            }),
            name_matches_known: false,
        }
    }

    fn offer(n: usize) -> Offer {
        let mut files = Vec::new();
        for i in 0..n {
            files.push(FileEntry {
                name: format!("f{i}\u{202E}gpj.exe"),
                size: 1000,
            });
        }
        serde_json::from_value(serde_json::json!({
            "sender": {"id": "x", "name": "Pixel\u{202E}8", "platform": "android"},
            "files": files,
        }))
        .unwrap()
    }

    fn choose(i: u32) -> Action {
        Action::Choose { i }
    }

    #[test]
    fn offer_declines_by_default_and_arms_accept() {
        let page = OfferPage::new(
            &EN,
            &offer(8),
            &session(Some(TrustState::New), true),
            gui::ASK_TIMEOUT,
        );
        assert_eq!(page.name, "Pixel8", "bidi controls removed");
        assert_eq!(page.files.len(), OFFER_FILES_SHOWN);
        assert!(page.files.iter().all(|f| !f.contains('\u{202E}')));
        let mut f = DialogFlow::new(Page::Offer(page));
        assert!(f.needs_arming());
        let v = f.view(&EN);
        assert_eq!(v.screen, Screen::Offer);
        assert_eq!(v.focus, "btn:choose:1", "Decline has the focus");
        assert_eq!(v.items.len(), OFFER_FILES_SHOWN + 1, "… and 3 more");
        assert_eq!(v.code.as_ref().unwrap().state, PanelState::Show);
        let ids: Vec<_> = v
            .buttons
            .iter()
            .map(|b| (b.i, b.disabled, b.primary))
            .collect();
        assert_eq!(
            ids,
            [
                (Some(BTN_DECLINE), false, false),
                (Some(BTN_ACCEPT), true, false),
                (Some(BTN_MATCH), true, true)
            ]
        );
        // Not armed: accepting is ignored; declining works at once.
        assert!(f.action(choose(BTN_ACCEPT), &EN).is_empty());
        assert!(f.action(choose(BTN_MATCH), &EN).is_empty());
        assert!(f.action(choose(99), &EN).is_empty(), "not a shown button");
        f.arm();
        assert!(f.view(&EN).buttons.iter().all(|b| !b.disabled));
        assert_eq!(
            f.action(choose(BTN_MATCH), &EN),
            [Step::Finish(Some(Reply::Choice { id: BTN_MATCH }))]
        );
        let mut g = DialogFlow::new(Page::Offer(OfferPage::new(
            &IT,
            &offer(1),
            &session(None, false),
            gui::ASK_TIMEOUT,
        )));
        assert_eq!(
            g.action(choose(BTN_DECLINE), &IT),
            [Step::Finish(Some(Reply::Choice { id: BTN_DECLINE }))]
        );
        for a in [Action::Escape, Action::Cancel, Action::Close] {
            assert_eq!(g.action(a, &IT), [Step::Finish(None)], "= declined");
        }
        let v = g.view(&IT);
        assert_eq!(v.tone, Tone::Warn, "not encrypted");
        assert!(v.code.is_none());
        assert_eq!(v.buttons.len(), 2);
        assert!(v.buttons[1].primary);
        assert_eq!(g.page().timeout(), Some(gui::ASK_TIMEOUT));
        assert!(g.page().unrequested());
    }

    #[test]
    fn page_json_carries_no_address() {
        let page = Page::Offer(OfferPage::new(
            &EN,
            &offer(2),
            &session(Some(TrustState::Known), true),
            gui::ASK_TIMEOUT,
        ));
        let json = serde_json::to_string(&page).unwrap();
        assert!(!json.contains("192.") && !json.contains("47471"), "{json}");
        let back: Page = serde_json::from_str(&json).unwrap();
        assert_eq!(back, page);
        let view = serde_json::to_string(&DialogFlow::new(page).view(&EN)).unwrap();
        assert!(!view.contains("192."), "{view}");
    }

    #[test]
    fn dialog_views_keep_ids_and_safe_focus() {
        let kc = gui::key_changed_dialog(&EN, "Pixel");
        let mut f = DialogFlow::new(Page::Dialog((&kc).into()));
        let v = f.view(&EN);
        assert_eq!((v.screen, v.tone), (Screen::Dialog, Tone::Error));
        assert!(
            !v.buttons.iter().any(|b| b.primary),
            "forget is never suggested"
        );
        assert_eq!(v.focus, "btn:choose:4", "Close first");
        assert!(!v.title.starts_with("Hoppy — "));
        assert_eq!(
            f.action(choose(gui::BTN_FORGET), &EN),
            [Step::Finish(Some(Reply::Choice {
                id: gui::BTN_FORGET
            }))]
        );
        assert!(f.page().unrequested(), "the warning arrives by itself");
        let about = DialogFlow::new(Page::About(AboutPage {
            version: "1.0.0".into(),
            dev: true,
        }));
        let v = about.view(&IT);
        assert!(!v.buttons.iter().any(|b| b.i == Some(BTN_CHECK_UPDATES)));
        assert!(v.facts.iter().any(|f| f.value == gui::AUTHOR));
        assert_eq!(v.buttons.iter().filter(|b| b.primary).count(), 1);
        assert!(!about.page().unrequested());
    }

    #[test]
    fn link_request_and_open() {
        let mut f = DialogFlow::new(Page::LinkRequest(LinkRequest::new(
            &DeviceInfo {
                id: "x".into(),
                name: "PC".into(),
                platform: "windows".into(),
            },
            LinkWay::from_peer_open("send").unwrap(),
            LinkWay::from_peer_open("both").unwrap(),
            AiMode::from_wire("auto").unwrap(),
            &session(Some(TrustState::New), true),
        )));
        let v = f.view(&EN);
        assert_eq!(v.facts[0].value, "Only from PC to you", "seen from here");
        assert_eq!(v.facts[1].value, "Both ways · Automatic (no confirmation)");
        assert_eq!(v.tone, Tone::Warn, "automatic AI messages");
        assert!(v.note.contains("verify PC"));
        assert!(v.code.is_some());
        assert_eq!(v.focus, "btn:choose:101");
        assert!(f.action(choose(LINK_ACCEPT), &EN).is_empty(), "not armed");
        f.arm();
        assert_eq!(
            f.action(choose(LINK_MATCH), &EN),
            [Step::Finish(Some(Reply::Choice { id: LINK_MATCH }))]
        );

        let mut o = DialogFlow::new(Page::LinkOpen(LinkOpen::new(
            &DeviceInfo {
                id: "x".into(),
                name: "Pixel".into(),
                platform: "android".into(),
            },
            Some(TrustState::Verified),
        )));
        let v = o.view(&IT);
        assert_eq!(v.groups.len(), 3, "files, AI messages, AI mode");
        let labels: Vec<&str> = v.groups[0]
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(
            labels,
            ["Entrambe", "Solo invio", "Solo ricezione", "Nessuno"]
        );
        assert_eq!(v.groups[1].options.len(), 4);
        assert_eq!(v.groups[2].options[0].label, "Chiedi");
        assert!(
            v.groups[0].options[0].on && v.groups[1].options[0].on && v.groups[2].options[0].on,
            "defaults: both, both, ask"
        );
        assert!(v.note.is_empty(), "verified: no tip");
        assert!(o.action(Action::Opt { g: 0, v: 9 }, &IT).is_empty());
        assert!(o.action(Action::Opt { g: 7, v: 0 }, &IT).is_empty());
        assert!(o.action(Action::Opt { g: 2, v: 2 }, &IT).is_empty());
        // Files none + messages none: the Link button is disabled (spec §8.6).
        o.action(Action::Opt { g: 0, v: 3 }, &IT);
        o.action(Action::Opt { g: 1, v: 3 }, &IT);
        let v = o.view(&IT);
        let open = v.buttons.iter().find(|b| b.i == Some(LINK_OPEN)).unwrap();
        assert!(open.disabled && v.note.contains("Scegli almeno"));
        assert!(o.action(choose(LINK_OPEN), &IT).is_empty());
        o.action(Action::Opt { g: 0, v: 2 }, &IT);
        o.action(Action::Opt { g: 1, v: 1 }, &IT);
        o.action(Action::Opt { g: 2, v: 1 }, &IT);
        assert_eq!(o.view(&IT).tone, Tone::Warn);
        assert_eq!(
            o.action(choose(LINK_OPEN), &IT),
            [Step::Finish(Some(Reply::Link {
                way: LinkWay::RecvOnly,
                msg: LinkWay::SendOnly,
                ai: AiMode::Auto
            }))]
        );
        assert_eq!(LinkWay::RecvOnly.wire(), "recv");
        assert_eq!(LinkWay::from_peer_open("none"), Some(LinkWay::None));
        let mut c = DialogFlow::new(o.page().clone());
        assert_eq!(c.action(choose(LINK_CANCEL), &IT), [Step::Finish(None)]);
    }

    /// "Don't ask again until Hoppy closes": unticked by default; the ticked box turns only
    /// the accepting button into its "always" answer; native dialogs get a last button.
    #[test]
    fn remember_box_maps_to_the_always_answer() {
        for (on_link, hint) in [(true, "this link"), (false, "from PC")] {
            let page =
                MessagePage::new("PC", MessageKind::Prompt, "x", true).remembering(&EN, on_link);
            assert!(Page::Message(page.clone()).valid());
            let r = page.remember.as_ref().unwrap();
            assert!(r.hint.contains(hint), "{}", r.hint);
            let mut f = DialogFlow::new(Page::Message(page.clone()));
            f.arm();
            let v = f.view(&EN);
            let rv = v.remember.unwrap();
            assert!(!rv.on && rv.label == super::EN.remember);
            assert_eq!(v.focus, "btn:choose:111", "Decline keeps the focus");
            // Unticked: a plain accept.
            assert_eq!(
                f.clone().action(choose(MSG_ACCEPT), &EN),
                [Step::Finish(Some(Reply::Choice { id: MSG_ACCEPT }))]
            );
            f.action(Action::Remember { on: true }, &EN);
            assert!(f.view(&EN).remember.unwrap().on);
            // Ticked: Decline is still Decline, Accept becomes "always".
            assert_eq!(
                f.clone().action(choose(MSG_DECLINE), &EN),
                [Step::Finish(Some(Reply::Choice { id: MSG_DECLINE }))]
            );
            assert_eq!(
                f.clone().action(choose(MSG_ACCEPT), &EN),
                [Step::Finish(Some(Reply::Choice {
                    id: MSG_ACCEPT_ALWAYS
                }))]
            );
            // Closed / Esc: the default, whatever the box says.
            assert_eq!(f.action(Action::Escape, &EN), [Step::Finish(None)]);
            // Native: Decline first, then Receive, then "Receive, don't ask again".
            let native = message_fallback(&EN, &page);
            let ids: Vec<u32> = native.buttons.iter().map(|b| b.0).collect();
            assert_eq!(ids, [MSG_DECLINE, MSG_ACCEPT, MSG_ACCEPT_ALWAYS]);
        }
        // Without `remembering`, or on a page that only shows a message: no box, and the
        // action changes nothing.
        let mut plain = DialogFlow::new(Page::Message(MessagePage::new(
            "PC",
            MessageKind::Text,
            "x",
            true,
        )));
        plain.arm();
        plain.action(Action::Remember { on: true }, &EN);
        assert!(plain.view(&EN).remember.is_none());
        assert_eq!(
            plain.action(choose(MSG_ACCEPT), &EN),
            [Step::Finish(Some(Reply::Choice { id: MSG_ACCEPT }))]
        );
        let mut shown = MessagePage::new("PC", MessageKind::Text, "x", false);
        shown.remember = MessagePage::new("PC", MessageKind::Text, "x", true)
            .remembering(&EN, false)
            .remember;
        assert!(!Page::Message(shown).valid(), "a box needs a question");
        // A generic dialog: the box goes with its accept id; native gets the extra button.
        let view = DialogView {
            buttons: vec![(BTN_DECLINE, "No".into()), (BTN_ACCEPT, "Yes".into())],
            remember: Some(remember(&EN, "h".into(), "Yes, always", BTN_ACCEPT, 13)),
            kind: DialogKind::Warning,
            ..Default::default()
        };
        let page = DialogPage::from(&view);
        assert!(Page::Dialog(page.clone()).valid());
        let mut f = DialogFlow::new(Page::Dialog(page.clone()));
        f.arm();
        f.action(Action::Remember { on: true }, &EN);
        assert_eq!(
            f.action(choose(BTN_ACCEPT), &EN),
            [Step::Finish(Some(Reply::Choice { id: 13 }))]
        );
        let native = view.native();
        assert_eq!(
            native.buttons.last().unwrap(),
            &(13, "Yes, always".to_owned())
        );
        assert_eq!(native.default_id(), BTN_DECLINE);
        assert!(native.remember.is_none());
        // Bad shapes are refused by the child.
        let mut bad = page.clone();
        bad.remember.as_mut().unwrap().always = BTN_DECLINE;
        assert!(!Page::Dialog(bad.clone()).valid());
        bad.remember.as_mut().unwrap().always = 0;
        assert!(!Page::Dialog(bad).valid());
        // The IPC message is validated like the others.
        assert_eq!(
            parse_action(r#"{"t":"remember","on":true}"#),
            Some(Action::Remember { on: true })
        );
        assert_eq!(parse_action(r#"{"t":"remember","on":true,"x":1}"#), None);
        assert_eq!(parse_action(r#"{"t":"remember"}"#), None);
    }

    #[test]
    fn messages_are_cleaned_and_copyable() {
        let p = MessagePage::new(
            "PC",
            MessageKind::Text,
            "riga 1\u{202E}\n\tindentata\u{0007}\n",
            false,
        );
        assert_eq!(p.text, "riga 1\n    indentata");
        let mut f = DialogFlow::new(Page::Message(p));
        assert!(f.page().unrequested());
        let v = f.view(&EN);
        assert_eq!(v.focus, "msg:copy");
        assert!(!v.message.as_ref().unwrap().copied);
        f.action(Action::Copy, &EN);
        assert!(f.view(&EN).message.unwrap().copied);
        assert_eq!(
            f.action(choose(MSG_CLOSE), &EN),
            [Step::Finish(Some(Reply::Choice { id: MSG_CLOSE }))]
        );
        let mut ask = DialogFlow::new(Page::Message(MessagePage::new(
            "PC",
            MessageKind::Prompt,
            "x",
            true,
        )));
        assert!(ask.action(choose(MSG_ACCEPT), &EN).is_empty(), "not armed");
        assert_eq!(ask.view(&EN).focus, "btn:choose:111");
        assert_eq!(ask.page().timeout(), Some(gui::ASK_TIMEOUT));
    }

    #[test]
    fn lists_emit_rows() {
        let mut f = DialogFlow::new(Page::Links {
            rows: vec![
                ActiveLink::new("A", LinkWay::Both, LinkWay::Both, AiMode::Off),
                ActiveLink::new("B", LinkWay::SendOnly, LinkWay::None, AiMode::Ask),
                ActiveLink::new("C", LinkWay::None, LinkWay::RecvOnly, AiMode::Auto),
            ],
        });
        assert_eq!(f.view(&EN).focus, "row:0");
        let details: Vec<String> = f.view(&EN).rows.into_iter().map(|r| r.detail).collect();
        assert_eq!(
            details,
            [
                "Files: Both ways · AI messages: None",
                "Files: Only from you to B · AI messages: None",
                "Files: No files · AI messages: Only from C to you · Automatic (no confirmation)",
            ]
        );
        assert_eq!(
            f.action(Action::Row { i: 0 }, &EN),
            [Step::Emit(Reply::Row { i: 0 })]
        );
        assert!(f.action(Action::Row { i: 0 }, &EN).is_empty(), "once");
        assert!(f.action(Action::Row { i: 5 }, &EN).is_empty());
        let v = f.view(&EN);
        assert!(v.rows[0].done && !v.rows[1].done);
        assert_eq!(v.focus, "row:1");
        assert_eq!(f.action(choose(LIST_DONE), &EN), [Step::Finish(None)]);
        let mut t = DialogFlow::new(Page::Trusted {
            rows: vec![TrustedRow {
                name: "A".into(),
                fp: "ABCD".into(),
                verified: false,
            }],
        });
        assert_eq!(
            t.action(Action::Row { i: 0 }, &EN),
            [Step::Finish(Some(Reply::Row { i: 0 }))]
        );
        let none = DialogFlow::new(Page::Links { rows: vec![] }).view(&EN);
        assert_eq!(none.text, texts(false).links_none);
    }

    #[test]
    fn new_ipc_messages_are_validated() {
        assert_eq!(parse_action(r#"{"t":"choose","i":2}"#), Some(choose(2)));
        assert_eq!(
            parse_action(r#"{"t":"opt","g":1,"v":0}"#),
            Some(Action::Opt { g: 1, v: 0 })
        );
        assert_eq!(
            parse_action(r#"{"t":"row","i":0}"#),
            Some(Action::Row { i: 0 })
        );
        assert_eq!(parse_action(r#"{"t":"copy"}"#), Some(Action::Copy));
        for bad in [
            r#"{"t":"choose"}"#,
            r#"{"t":"choose","i":-1}"#,
            r#"{"t":"opt","g":1}"#,
            r#"{"t":"opt","g":1,"v":0,"x":1}"#,
            r#"{"t":"row","i":"1"}"#,
            r#"{"t":"copy","text":"x"}"#,
        ] {
            assert_eq!(parse_action(bad), None, "{bad}");
        }
    }

    #[test]
    fn requests_are_checked() {
        let mut p = DialogPage::from(&gui::forget_dialog(&EN, "x"));
        assert!(Page::Dialog(p.clone()).valid());
        p.buttons.clear();
        assert!(!Page::Dialog(p.clone()).valid());
        p.buttons = vec![(0, "x".into())];
        assert!(!Page::Dialog(p).valid());
        let rows =
            vec![ActiveLink::new("A", LinkWay::Both, LinkWay::Both, AiMode::Off); MAX_ROWS + 1];
        assert!(!Page::Links { rows }.valid());
        assert_eq!(
            serde_json::from_str::<Page>(r#"{"page":"nope"}"#).ok(),
            None
        );
    }

    /// Spec §8.5: a message on a channel names it in the title; the default channel does not.
    #[test]
    fn message_titles_show_the_channel() {
        let page = MessagePage::new("PC-B", MessageKind::Prompt, "x", false);
        let flow = DialogFlow::new(Page::Message(page.clone().on_channel("hoppy-website")));
        assert_eq!(
            flow.view(&IT).title,
            "Prompt da PC-B · canale hoppy-website"
        );
        assert_eq!(
            message_fallback(&EN, &page.clone().on_channel("site")).title,
            "Hoppy — Message from PC-B · channel site"
        );
        for none in ["", "a b"] {
            let flow = DialogFlow::new(Page::Message(page.clone().on_channel(none)));
            assert_eq!(flow.view(&EN).title, "Prompt from PC-B");
        }
    }

    #[test]
    fn fallbacks_keep_the_safe_default_first() {
        for s in [&IT, &EN] {
            for (name, page) in sample_pages(s) {
                let view = match &page {
                    Page::LinkRequest(p) => link_request_fallback(s, p),
                    Page::LinkOpen(p) => link_open_fallback(s, p),
                    Page::Message(p) => message_fallback(s, p),
                    Page::Links { rows } => links_fallback(s, rows, &[]),
                    Page::Devices { rows } => devices_fallback(s, rows),
                    Page::AiClients { rows } => ai_clients_fallback(s, rows),
                    _ => continue,
                };
                assert!(
                    matches!(
                        view.default_id(),
                        LINK_DECLINE
                            | LINK_CANCEL
                            | MSG_CLOSE
                            | MSG_DECLINE
                            | LIST_DONE
                            | AI_CANCEL
                    ),
                    "{name}"
                );
                if name == "link_request" {
                    let code = view.code.unwrap();
                    assert!(code.emoji.iter().all(|e| *e != "?"), "{name}");
                    assert!(code.names.iter().all(|e| *e != "?"), "{name}");
                }
            }
        }
    }

    #[test]
    fn device_list_picks_a_row_or_cancels() {
        let s = &IT;
        let rows = vec![
            DeviceRow {
                name: "PC".into(),
                platform: "Windows".into(),
                verified: false,
                linked: false,
            };
            2
        ];
        let page = Page::Devices { rows: rows.clone() };
        assert!(!page.unrequested() && page.timeout().is_none() && page.valid());
        let mut f = DialogFlow::new(page.clone());
        let v = f.view(s);
        assert_eq!(v.rows.len(), 2);
        assert_eq!(v.focus, "row:0");
        assert_eq!(v.buttons.len(), 1, "Cancel only");
        assert!(f.action(Action::Row { i: 5 }, s).is_empty());
        assert_eq!(
            f.action(Action::Row { i: 1 }, s),
            [Step::Finish(Some(Reply::Row { i: 1 }))]
        );
        let mut f = DialogFlow::new(page);
        let cancel = f.view(s).buttons[0].i.unwrap();
        assert_eq!(
            f.action(Action::Choose { i: cancel }, s),
            [Step::Finish(None)]
        );
        let native = devices_fallback(s, &rows);
        assert_eq!(native.default_id(), LINK_CANCEL);
        assert_eq!(native.buttons[2].0, FALLBACK_ROW_FIRST + 1);
    }

    #[test]
    fn ai_clients_are_checkboxes_all_ticked() {
        let s = &EN;
        let rows = vec![
            AiClientRow {
                label: "Claude Code".into(),
                linked: false,
            },
            AiClientRow {
                label: "Cursor".into(),
                linked: true,
            },
        ];
        let page = Page::AiClients { rows: rows.clone() };
        assert!(page.valid() && !page.unrequested() && page.timeout().is_none());
        assert!(!Page::AiClients { rows: Vec::new() }.valid());
        let mut f = DialogFlow::new(page.clone());
        let v = f.view(s);
        assert_eq!(f.title(s), "Hoppy — Connect an AI");
        let picks = v.picks.unwrap();
        assert!(picks.items.iter().all(|o| o.on), "all ticked by default");
        assert_eq!(picks.items[1].hint, "already connected");
        assert_eq!(picks.items[0].hint, "");
        assert_eq!(v.focus, "btn:choose:162");
        // Untick Cursor: only Claude Code is connected.
        assert!(f.action(Action::Toggle { i: 1, on: false }, s).is_empty());
        assert!(f.action(Action::Toggle { i: 9, on: false }, s).is_empty());
        assert_eq!(
            f.action(choose(AI_CONNECT), s),
            [Step::Finish(Some(Reply::Picks { mask: 0b01 }))]
        );
        assert_eq!(picked_rows(0b01, rows.len()), [0]);
        assert_eq!(picked_rows(u32::MAX, 2), [0, 1]);
        // Nothing ticked: Connect is disabled and does nothing.
        let mut f = DialogFlow::new(page.clone());
        f.action(Action::Toggle { i: 0, on: false }, s);
        f.action(Action::Toggle { i: 1, on: false }, s);
        let v = f.view(s);
        let connect = v.buttons.iter().find(|b| b.i == Some(AI_CONNECT)).unwrap();
        assert!(connect.disabled && !v.note.is_empty());
        assert!(f.action(choose(AI_CONNECT), s).is_empty());
        // Cancel and Esc: no answer.
        assert_eq!(f.action(choose(AI_CANCEL), s), [Step::Finish(None)]);
        let mut f = DialogFlow::new(page);
        assert_eq!(f.action(Action::Escape, s), [Step::Finish(None)]);
        let native = ai_clients_fallback(&IT, &rows);
        assert_eq!(native.default_id(), AI_CANCEL);
        assert!(native.text.contains("• Cursor (già collegato)"));
    }

    #[test]
    fn dialog_copy_box() {
        let s = &EN;
        let page = Page::Dialog(DialogPage {
            kind: DialogKind::Info,
            title: "Hoppy".into(),
            text: "Paste this".into(),
            note: String::new(),
            code: None,
            buttons: vec![(BTN_CLOSE, "OK".into())],
            timeout_secs: None,
            copy: Some("claude mcp add".into()),
            remember: None,
        });
        assert!(page.copies() && page.valid());
        let mut f = DialogFlow::new(page);
        assert_eq!(f.view(s).message.unwrap().text, "claude mcp add");
        f.action(Action::Copy, s);
        assert!(f.view(s).message.unwrap().copied);
        // Old requests without the field still parse.
        let old = r#"{"page":"dialog","kind":"info","title":"t","text":"x","note":"","code":null,"buttons":[[4,"OK"]],"timeout_secs":null}"#;
        assert!(!serde_json::from_str::<Page>(old).unwrap().copies());
    }
}
