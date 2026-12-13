//! `hoppy` desktop CLI (PoC). On Windows, `hoppy install` adds "Send to → Hoppy", the
//! "Send with Hoppy" right-click verb and a login item, pointing at the `hoppyw` tray/GUI
//! binary when it sits next to this one (fallback: `hoppy send --pause` / `hoppy receive`,
//! no verb). On Linux it adds the right-click entries (Nautilus, Nemo, Dolphin), a
//! launcher and the tray at login for this user (needs `hoppyw` next to `hoppy`).
//! Shared code: `src/lib.rs`.

use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use hoppy::{
    DialogGuard, bind_receiver, config, control, default_receive_dir, diag, display_file_name,
    display_name, display_platform, firewall, human, parse_direct, parse_seeds, platform,
    receive_forever, start_discovery, start_discovery_links,
};
use hoppy_core::protocol::{DISCOVERY_PORT, TRANSFER_PORT};
use hoppy_core::sanitize::display_text;
use hoppy_core::{
    Discovery, Error, InboxEntry, Link, LinkAi, LinkDir, Links, Local, Message, MessageAnswer,
    Offer, Peer, PeerKey, Progress, ReceiveHandler, SendOutcome, SessionInfo, TrustState, Warning,
    send_to_peer, send_via_callback,
};

/// `--help` epilogue: the terms the desktop app asks to accept (docs/legal/README.md).
const AFTER_HELP: &str = "Using Hoppy means accepting its Terms of use and Privacy policy \
(provided \"as is\", without warranty): https://marketto.github.io/hoppy/legal/terms.en.html \
(Italiano: https://marketto.github.io/hoppy/legal/terms.it.html). `hoppy legal` prints them.";

#[derive(Parser)]
#[command(
    name = "hoppy",
    version,
    about = "Send files to nearby devices",
    after_help = AFTER_HELP
)]
struct Cli {
    /// Extra peer/discovery address (IP or IP:PORT) for networks without multicast.
    #[arg(long, global = true)]
    seed: Vec<String>,
    /// Never sweep the local subnet with unicast queries (also: HOPPY_NO_SWEEP=1). Without
    /// the sweep an iPhone/iPad is not found by `send`/`peers` (docs/protocol.md §2.1).
    #[arg(long, global = true)]
    no_sweep: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
enum TrustAction {
    /// This device's key fingerprint and the remembered devices (default).
    List,
    /// Forget a device (by name or id): the next contact asks again, as for a new device.
    /// Use it when a device was reinstalled and Hoppy warns that its key changed.
    Forget { device: String },
    /// Mark a remembered device as verified ("They match") after comparing the 4 emoji
    /// shown on both screens during a transfer. Only this device changes: the other one
    /// marks this device verified when its user confirms too.
    Verify {
        /// Name or id of a remembered device.
        device: String,
        /// Do not ask for confirmation (the emoji were compared already).
        #[arg(long)]
        yes: bool,
    },
}

/// One direction of a link (files or messages), from this device (spec §8.2, §8.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum DirArg {
    /// Both ways.
    Both,
    /// Only this device sends.
    Send,
    /// Only the other device sends.
    Recv,
    /// Neither (no files, or no messages, on this link).
    None,
}

impl DirArg {
    fn dir(self) -> LinkDir {
        match self {
            DirArg::Both => LinkDir::Both,
            DirArg::Send => LinkDir::SendOnly,
            DirArg::Recv => LinkDir::RecvOnly,
            DirArg::None => LinkDir::None,
        }
    }
}

/// Messages on a link (spec §8.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum AiArg {
    /// No messages (and no AI use of the link).
    Off,
    /// Each message confirmed by the receiving user.
    Ask,
    /// Messages delivered without asking.
    Auto,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
enum LinkAction {
    /// Ask a device to open a link (you are asked here, then the other device's user). By
    /// default files and messages go both ways and each message is confirmed.
    Open {
        /// Device name or id (`hoppy link devices`).
        device: String,
        /// Direction of files, from this device (`--dir` is an older name for it).
        #[arg(long, value_enum, default_value_t = DirArg::Both, alias = "dir")]
        files: DirArg,
        /// Direction of messages (prompts for an AI), from this device.
        #[arg(long, value_enum, default_value_t = DirArg::Both)]
        messages: DirArg,
        /// What happens to messages on the other device.
        #[arg(long, value_enum, default_value_t = AiArg::Ask)]
        ai: AiArg,
        #[arg(long)]
        json: bool,
    },
    /// Open links.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Close a link (link id or device).
    Close {
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Devices the running Hoppy sees, with their link support.
    Devices {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
enum MsgAction {
    /// Send a text message (on the link with that device, if any; else the other user is
    /// asked).
    Send {
        /// Link id or device name/id.
        target: String,
        /// The text; `-` reads it from standard input.
        text: String,
        /// Mark it as a prompt for an AI session on the other device.
        #[arg(long)]
        prompt: bool,
        /// Channel (spec §8.5): only the reader of this channel on the other device gets it
        /// (1–64 of A-Z a-z 0-9 . _ -; default: the default channel).
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Print received messages (kept in memory by the running Hoppy). With `--channel`:
    /// only that channel's messages not read yet, which are then taken (no other reader of
    /// the channel gets them); without it: every message, nothing is taken.
    Recv {
        /// Wait up to this many seconds for a message (max 300).
        #[arg(long, default_value_t = 0)]
        wait: u64,
        /// Only messages after this number (default: all those kept; not with --channel).
        #[arg(long, default_value_t = 0, conflicts_with = "channel")]
        after: u64,
        /// Read (and take) the unread messages of this channel; "" = the default channel.
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Send files (or a text, as a text file), picking the destination from nearby devices.
    Send {
        files: Vec<PathBuf>,
        /// Send this text as a text file instead of files ("-" = read it from stdin, as is).
        /// The other device asks and saves it like any file. At most 1 MiB of UTF-8.
        #[arg(long, conflicts_with = "files", allow_hyphen_values = true)]
        text: Option<String>,
        /// File name for --text (default: note-YYYY-MM-DD-HHMM.txt, "nota-…" in Italian;
        /// cleaned like the receiver does, ".txt" added when there is no extension).
        #[arg(long)]
        name: Option<String>,
        /// Destination: device name, id, or IP[:PORT]. Omit to pick interactively.
        #[arg(long)]
        to: Option<String>,
        /// Seconds to look for devices before showing the list.
        #[arg(long, default_value_t = 2)]
        wait: u64,
        /// Wait for Enter before exiting (used by the "Send to" shortcut).
        #[arg(long)]
        pause: bool,
        /// Debug: skip the direct connection and ask the receiver to connect back
        /// (callback, as used when its firewall blocks incoming connections).
        #[arg(long)]
        no_direct: bool,
        /// Send on an open link (link id or device), through the running Hoppy: no question
        /// on the other side when the link allows it (`hoppy link list`).
        #[arg(long, conflicts_with_all = ["to", "no_direct", "pause"])]
        link: Option<String>,
        /// Channel (spec §8.5), through the running Hoppy (needs --to DEVICE or --link): the
        /// other device notes the delivery for the reader of that channel.
        #[arg(long, conflicts_with_all = ["no_direct", "pause"])]
        channel: Option<String>,
    },
    /// Receive files and stay visible to nearby devices.
    Receive {
        /// Where to save files (default: Downloads/Hoppy).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Accept every transfer without asking (trusted networks only).
        #[arg(long)]
        yes: bool,
        #[arg(long, default_value_t = TRANSFER_PORT)]
        port: u16,
        /// Discovery UDP port (tests only; other devices look on 47470).
        #[arg(long, default_value_t = DISCOVERY_PORT, hide = true)]
        udp_port: u16,
        /// Tests only (needs HOPPY_TEST=1): accept every link opening (spec §8) without asking.
        #[arg(long, hide = true)]
        accept_links: bool,
        /// Tests only (needs HOPPY_TEST=1): accept every message that would ask (spec §8).
        #[arg(long, hide = true)]
        accept_messages: bool,
        /// Tests only (needs HOPPY_TEST=1): allow every link that `hoppy link open` / `hoppy mcp` asks to open
        /// from this device, without the local question (ADR 0012 point 3).
        #[arg(long, hide = true)]
        accept_control_links: bool,
    },
    /// Links with other devices (files without asking, messages), through the running Hoppy
    /// (tray or `hoppy receive`).
    Link {
        #[command(subcommand)]
        action: LinkAction,
    },
    /// Text messages to and from other devices, through the running Hoppy.
    Msg {
        #[command(subcommand)]
        action: MsgAction,
    },
    /// MCP server on stdin/stdout for AI clients (needs the running Hoppy). `--install`
    /// adds it to AI clients for this user, `--uninstall` removes it.
    Mcp {
        /// Add Hoppy to these AI clients and exit: claude-code, claude-desktop, cursor,
        /// vscode, codex, gemini, windsurf, or all-detected. Without names: shows the detected
        /// clients and asks first (a terminal is needed; scripts name them).
        #[arg(long, num_args = 0.., value_name = "CLIENT", conflicts_with_all = ["uninstall", "print_config"])]
        install: Option<Vec<String>>,
        /// Remove Hoppy from these AI clients (default: every detected one that has it).
        #[arg(long, num_args = 0.., value_name = "CLIENT", conflicts_with = "print_config")]
        uninstall: Option<Vec<String>>,
        /// Print the JSON snippet for any other MCP client and exit.
        #[arg(long)]
        print_config: bool,
    },
    /// Devices this one remembers (encryption keys): list, forget, verify.
    Trust {
        #[command(subcommand)]
        action: Option<TrustAction>,
    },
    /// List nearby devices.
    Peers {
        #[arg(long, default_value_t = 3)]
        wait: u64,
    },
    /// Show or change this device's name.
    Name { new_name: Option<String> },
    /// Show or change whether "Send with Hoppy" (the desktop app) plays a short sound when
    /// the files are delivered (`hoppy send` is always silent).
    Music { state: Option<OnOff> },
    /// Add the "Send with Hoppy" right-click entry and start the receiver at login
    /// (Windows: also "Send to → Hoppy"; Linux: Nautilus, Nemo and Dolphin, for this user;
    /// macOS: "Open at login" for Hoppy.app, whose Finder service is always there).
    Install,
    /// Remove what `install` added (Windows: also the classic menu, if Hoppy turned it on;
    /// Linux, macOS: the tray then stops adding it back).
    Uninstall,
    /// Windows 11: show or change whether right-click opens the classic menu, where
    /// "Send with Hoppy" is visible at once (per user; applies after Explorer restarts).
    ClassicMenu {
        state: Option<OnOff>,
        /// Restart Explorer now so the change is visible (closes File Explorer windows).
        #[arg(long)]
        restart_explorer: bool,
    },
    /// Print where the `hoppyw` diagnostic log is, and its last lines.
    Log {
        #[arg(long, default_value_t = 40)]
        lines: usize,
    },
    /// Terms of use, privacy policy and third-party licences: versions, links, and whether
    /// they were accepted in the desktop app.
    Legal,
    /// Windows: can other devices reach this PC through the firewall? `--fix` adds the
    /// Hoppy rules (asks for administrator permission).
    Firewall {
        /// Add the inbound rules for Hoppy (Private + Domain networks; UAC prompt).
        #[arg(long)]
        fix: bool,
        /// Add the rules in this process (it must already run as administrator).
        #[arg(long, hide = true, conflicts_with_all = ["fix", "remove"])]
        apply: bool,
        /// Remove the Hoppy rules (run from an administrator terminal).
        #[arg(long, conflicts_with = "fix")]
        remove: bool,
    },
}

/// `hoppy mcp --install` without names: every detected client, but only after showing which
/// files change and a "y" on a terminal (`None`: the user said no). Without a terminal the
/// clients must be named (or `all-detected`), so a script never edits them all by surprise.
fn confirm_mcp_install(names: Vec<String>) -> Result<Option<Vec<String>>> {
    use std::io::IsTerminal;
    if !names.is_empty() {
        return Ok(Some(names));
    }
    let ids = hoppy::claude_setup::Client::ALL.map(|c| c.id()).join(", ");
    if !io::stdin().is_terminal() {
        bail!(
            "say which AI clients to set up: hoppy mcp --install CLIENT… ({ids}) or \
             hoppy mcp --install all-detected"
        );
    }
    let clients = hoppy::claude_setup::pick_clients(&[], false)?;
    println!("Hoppy will be added to these AI clients (only the \"hoppy\" entry changes):");
    println!("{}", hoppy::claude_setup::install_plan(&clients));
    print!("Continue? [y/N] ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    if !line.trim().eq_ignore_ascii_case("y") {
        return Ok(None);
    }
    Ok(Some(clients.iter().map(|c| c.id().to_owned()).collect()))
}

fn main() {
    let cli = Cli::parse();
    let pause = matches!(cli.command, Command::Send { pause: true, .. });
    let result = run(cli);
    if let Err(e) = &result {
        eprintln!("✗ {e:#}");
    }
    if pause {
        print!("\nPress Enter to close…");
        let _ = io::stdout().flush();
        let _ = io::stdin().lock().read_line(&mut String::new());
    }
    std::process::exit(if result.is_ok() { 0 } else { 1 });
}

/// `send`/`receive`: one line on stderr, once per terms version, while the terms were not
/// accepted in the desktop app (the CLI never blocks: scripts keep working).
fn legal_notice(identity: &config::Identity) {
    let bundled = hoppy::legal::bundled();
    if hoppy::legal::needed(identity.legal.as_ref(), bundled).is_none()
        || identity.legal_notice == Some(bundled)
    {
        return;
    }
    eprintln!(
        "ℹ By using Hoppy you accept its Terms of use and Privacy policy: {} (`hoppy legal`)",
        hoppy::legal::Doc::Terms.portal_url(false)
    );
    let _ = config::set_legal_notice(bundled);
}

/// `hoppy legal`.
fn cmd_legal(identity: &config::Identity) {
    use hoppy::legal::{self, Doc};
    let v = legal::bundled();
    println!(
        "Hoppy {} · terms version {} · privacy version {}",
        env!("CARGO_PKG_VERSION"),
        v.terms,
        v.privacy
    );
    match (&identity.legal, legal::needed(identity.legal.as_ref(), v)) {
        (Some(a), None) => println!(
            "Accepted in the desktop app on {} (terms {}, privacy {}).",
            a.at, a.terms, a.privacy
        ),
        (Some(_), Some(_)) => {
            println!("Updated since you accepted them: the desktop app asks again.")
        }
        (None, _) => println!("Not accepted yet: the desktop app asks at its first start."),
    }
    for doc in Doc::ALL {
        let label = match doc {
            Doc::Terms => "Terms of use",
            Doc::Privacy => "Privacy policy",
            Doc::Licenses => "Third-party licences",
        };
        println!(
            "  {label:<22} {}  (IT: {})",
            doc.portal_url(false),
            doc.portal_url(true)
        );
    }
}

fn run(cli: Cli) -> Result<()> {
    // Before load_or_create: the elevated copy may run as another (admin) user, whose
    // profile must not get a device.json.
    if let Command::Firewall { fix, apply, remove } = cli.command {
        return cmd_firewall(fix, apply, remove);
    }
    // No device.json needed for these.
    match cli.command {
        Command::Log { lines } => return cmd_log(lines),
        Command::ClassicMenu {
            state,
            restart_explorer,
        } => return cmd_classic_menu(state, restart_explorer),
        Command::Link { action } => return cmd_link(action),
        Command::Msg { action } => return cmd_msg(action),
        Command::Mcp {
            install: Some(names),
            ..
        } => {
            let Some(names) = confirm_mcp_install(names)? else {
                println!("Nothing changed.");
                return Ok(());
            };
            println!("{}", hoppy::claude_setup::run_cli(&names, true)?);
            return Ok(());
        }
        Command::Mcp {
            uninstall: Some(names),
            ..
        } => {
            println!("{}", hoppy::claude_setup::run_cli(&names, false)?);
            return Ok(());
        }
        Command::Mcp {
            print_config: true, ..
        } => {
            let cli = hoppy::claude_setup::hoppy_cli_path()?;
            println!("{}", hoppy::claude_setup::generic_config(&cli));
            return Ok(());
        }
        Command::Mcp { .. } => return Ok(hoppy::mcp::serve_stdio()?),
        Command::Send {
            text: None,
            name: Some(_),
            ..
        } => bail!("--name is the file name of --text"),
        Command::Send {
            text: Some(text),
            name,
            to,
            link,
            channel,
            ..
        } if link.is_some() || channel.is_some() => {
            let to = link
                .or(to)
                .context("--channel needs --to DEVICE (or --link)")?;
            return cmd_send_text_on_link(&read_text(text)?, name.as_deref(), &to, channel);
        }
        Command::Send {
            files,
            link: Some(link),
            channel,
            ..
        } => return cmd_send_on_link(files, &link, channel.as_deref()),
        Command::Send {
            files,
            to,
            channel: Some(channel),
            ..
        } => {
            let to = to.context("--channel needs --to DEVICE (or --link)")?;
            return cmd_send_on_link(files, &to, Some(&channel));
        }
        _ => {}
    }
    let identity = config::load_or_create()?;
    if matches!(cli.command, Command::Send { .. } | Command::Receive { .. }) {
        legal_notice(&identity);
    }
    let me = config::device_info(&identity);
    let seeds = parse_seeds(&cli.seed)?;
    if cli.no_sweep {
        hoppy::disable_sweep();
    }
    match cli.command {
        Command::Send {
            files,
            text,
            name,
            to,
            wait,
            no_direct,
            ..
        } => {
            // `--text`: a private temporary file, deleted when this block ends (sent or not).
            let text_file = match text {
                Some(text) => Some(text_file(&read_text(text)?, name.as_deref())?),
                None => None,
            };
            let files = match &text_file {
                Some(f) => vec![f.path().to_path_buf()],
                None => files,
            };
            cmd_send(
                &loaded_local(&identity)?,
                &seeds,
                files,
                to,
                wait,
                no_direct,
            )
        }
        Command::Receive {
            dir,
            yes,
            port,
            udp_port,
            accept_links,
            accept_messages,
            accept_control_links,
        } => {
            test_only_flags(accept_links || accept_messages || accept_control_links)?;
            let auto = AutoAnswers {
                yes,
                links: accept_links,
                messages: accept_messages,
                control_links: accept_control_links,
            };
            cmd_receive(&loaded_local(&identity)?, &seeds, dir, auto, port, udp_port)
        }
        Command::Trust { action } => cmd_trust(&loaded_local(&identity)?, action),
        Command::Peers { wait } => {
            let discovery = start_discovery(&me, 0, &seeds)?;
            let peers = discovery.wait_for_peers(usize::MAX, Duration::from_secs(wait));
            if peers.is_empty() {
                println!("No devices found. Is Hoppy receiving on the other device?");
            }
            for p in peers {
                let crypto = if p.crypto.unwrap_or(0) >= 1 {
                    "🔒"
                } else {
                    "⚠ v0"
                };
                println!(
                    "{:<24} {:<8} {:<5} {}  {}",
                    p.device.name, p.device.platform, crypto, p.addr, p.device.id
                );
            }
            Ok(())
        }
        Command::Name { new_name } => {
            let mut identity = identity;
            if let Some(name) = new_name {
                identity.name = name.trim().chars().take(64).collect();
                config::save(&identity)?;
            }
            println!("{}", identity.name);
            Ok(())
        }
        Command::Music { state } => {
            let identity = match state {
                Some(state) => config::set_music(matches!(state, OnOff::On))?,
                None => identity,
            };
            println!("{}", if identity.music { "on" } else { "off" });
            Ok(())
        }
        Command::Install => platform::install(),
        Command::Uninstall => platform::uninstall(),
        Command::Legal => {
            cmd_legal(&identity);
            Ok(())
        }
        Command::Firewall { .. }
        | Command::Log { .. }
        | Command::ClassicMenu { .. }
        | Command::Link { .. }
        | Command::Msg { .. }
        | Command::Mcp { .. } => {
            unreachable!("handled above")
        }
    }
}

/// `HOPPY_TEST=1`: the hidden consent bypasses of `hoppy receive` are honoured.
fn test_mode() -> bool {
    std::env::var("HOPPY_TEST").is_ok_and(|v| v == "1")
}

/// The hidden `--accept-links`, `--accept-messages` and `--accept-control-links` skip the
/// user's consent (invariant 3): tests only, refused unless `HOPPY_TEST=1`.
fn test_only_flags(used: bool) -> Result<()> {
    if used && !test_mode() {
        bail!(
            "--accept-links, --accept-messages and --accept-control-links are for automated \
             tests only (they need HOPPY_TEST=1): without them Hoppy asks you, as it should"
        );
    }
    Ok(())
}

/// `config::local` plus a printed warning if the trust store had to be set aside.
fn loaded_local(identity: &config::Identity) -> Result<Local> {
    let local = config::local(identity)?;
    print_trust_warning(&local);
    Ok(local)
}

fn cmd_log(lines: usize) -> Result<()> {
    let path = diag::log_path().context("no local data folder on this system")?;
    println!("{}", path.display());
    match diag::tail(&path, lines) {
        Ok(text) => println!("{text}"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!("(empty: hoppyw has not written anything yet)");
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    }
    Ok(())
}

fn cmd_classic_menu(state: Option<OnOff>, restart_explorer: bool) -> Result<()> {
    if let Some(state) = state {
        let changed = platform::set_classic_menu(matches!(state, OnOff::On))?;
        if changed && !restart_explorer {
            println!("Takes effect after File Explorer restarts (or at the next sign-in).");
        }
    }
    match platform::classic_menu() {
        Some(on) => println!("{}", if on { "on" } else { "off" }),
        None => println!("not applicable (Windows 11 only)"),
    }
    if restart_explorer {
        platform::restart_explorer()?;
    }
    Ok(())
}

fn cmd_firewall(fix: bool, apply: bool, remove: bool) -> Result<()> {
    if cfg!(target_os = "macos") {
        bail!(
            "`hoppy firewall` is Windows-only. On a Mac the firewall is off by default; if it is \
             on, allow Hoppy in System Settings → Network → Firewall → Options (incoming \
             connections), or answer \"Allow\" when macOS asks"
        );
    }
    if !cfg!(windows) {
        bail!(
            "`hoppy firewall` is Windows-only; elsewhere allow TCP 47471 and UDP 47470 by hand \
             (Ubuntu's ufw is off by default: `sudo ufw allow 47471/tcp` and `47470/udp` if on)"
        );
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("no program folder")?.to_path_buf();
    if apply {
        firewall::apply(&dir)?;
        println!("✓ Firewall rules added for {}", dir.display());
        return Ok(());
    }
    if remove {
        firewall::remove(&dir)?;
        println!("✓ Firewall rules removed");
        return Ok(());
    }
    if fix {
        println!("Asking for administrator permission…");
        let child = platform::ui::run_elevated(None, &exe, "firewall --apply")?;
        match child.wait(120_000) {
            Some(0) => println!("✓ Firewall rules added"),
            Some(code) => bail!(
                "adding the rules failed (exit code {code}); try `hoppy firewall --apply` \
                 from an administrator terminal"
            ),
            None => bail!("adding the rules did not finish"),
        }
    }
    let programs = firewall::programs_in(&dir);
    let status = firewall::check(&programs)
        .context("could not read the firewall state (PowerShell NetSecurity cmdlets)")?;
    let networks: Vec<&str> = status
        .networks
        .iter()
        .map(|n| match n {
            firewall::Network::Domain => "Domain",
            firewall::Network::Private => "Private",
            firewall::Network::Public => "Public",
        })
        .collect();
    println!(
        "Connected networks: {}",
        if networks.is_empty() {
            "none".to_owned()
        } else {
            networks.join(", ")
        }
    );
    for (i, program) in programs.iter().enumerate() {
        let list = |allow: bool| {
            let mut p = firewall::Profiles::default();
            for r in status
                .rules
                .iter()
                .filter(|r| r.program == i && r.allow == allow)
            {
                p.domain |= r.profiles.domain;
                p.private |= r.profiles.private;
                p.public |= r.profiles.public;
            }
            let names: Vec<&str> = [
                (p.domain, "Domain"),
                (p.private, "Private"),
                (p.public, "Public"),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
            if names.is_empty() {
                "-".to_owned()
            } else {
                names.join(", ")
            }
        };
        let verdict = match status.verdict(i) {
            firewall::Verdict::Ok => "✓ reachable".to_owned(),
            firewall::Verdict::PublicNetwork => {
                "✗ the network is Public: set it to Private in Windows Settings".to_owned()
            }
            firewall::Verdict::NeedsRules => "✗ blocked: run `hoppy firewall --fix` (on \
                corporate PCs a policy may ignore local rules: ask IT)"
                .to_owned(),
        };
        println!(
            "{}\n  allowed on: {}\n  blocked on: {}\n  {verdict}",
            program.display(),
            list(true),
            list(false)
        );
    }
    Ok(())
}

fn cmd_send(
    local: &Local,
    seeds: &[SocketAddr],
    files: Vec<PathBuf>,
    to: Option<String>,
    wait: u64,
    no_direct: bool,
) -> Result<()> {
    if files.is_empty() {
        bail!("nothing to send: pass one or more files");
    }
    for f in &files {
        if !f.is_file() {
            bail!(
                "{} is not a file (folders arrive in a later version)",
                f.display()
            );
        }
    }
    let total: u64 = files
        .iter()
        .filter_map(|f| f.metadata().ok())
        .map(|m| m.len())
        .sum();
    println!("🐰 Hoppy — {} file(s), {}", files.len(), human(total));

    // Kept alive for the whole send: the callback fallback (spec §6) needs it.
    let mut discovery = None;
    let target = match to.as_deref().map(parse_direct) {
        Some(Some(addr)) => Peer::at(addr),
        other => {
            let d = discovery.insert(start_discovery(&local.device, 0, seeds)?);
            d.set_protected(local.known_peers());
            let wanted = match other {
                Some(None) => to.clone(),
                _ => None,
            };
            pick_peer(d, wanted.as_deref(), Duration::from_secs(wait))?
        }
    };
    // A bare IP has no device id, which a callback needs (`to`): direct only.
    let discovery = discovery.as_ref().filter(|_| !target.device.id.is_empty());
    if no_direct && discovery.is_none() {
        bail!("--no-direct needs a discovered device (name or list), not an IP address");
    }

    println!(
        "→ {} ({})  waiting for them to accept…",
        target.device.name, target.addr
    );
    let mut bar = ProgressLine::default();
    let mut progress = |p: Progress| {
        match &p {
            Progress::Fallback => println!(
                "  {} does not answer directly; asking it to connect back (up to 20 s)…",
                target.device.name
            ),
            Progress::Session(session) => println!("  {}", security_line(session)),
            Progress::Warning(w) => println!("  {}", warning_line(w)),
            _ => {}
        }
        bar.update(&p);
    };
    let result = match discovery {
        Some(d) if no_direct => send_via_callback(&target, local, d, &files, &mut progress),
        d => send_to_peer(&target, local, d, &files, &mut progress),
    };
    bar.finish();
    let outcome = match result {
        Err(Error::Unreachable(detail)) => bail!(
            "cannot reach {} ({detail}).\n  Check that Hoppy is open there, on the same \
             network. On a Windows PC, run `hoppy firewall --fix` there (or allow Hoppy in \
             its firewall); on a company PC ask IT to allow Hoppy.",
            target.device.name
        ),
        Err(Error::KeyChanged(name)) => bail!(
            "⚠ the security key of {name} has changed: nothing was sent.\n  If {name} was \
             reinstalled or reset, run `hoppy trust forget \"{name}\"` and send again (then \
             verify it). Otherwise someone on this network may be pretending to be {name}."
        ),
        other => other?,
    };
    match outcome {
        SendOutcome::Delivered => println!("✓ Delivered to {}", target.device.name),
        SendOutcome::Declined(reason) => {
            bail!(
                "{} declined ({})",
                target.device.name,
                reason.unwrap_or_else(|| "no reason".into())
            )
        }
    }
    Ok(())
}

/// One line about a session's protection, for the sender's and the receiver's terminal.
fn security_line(session: &SessionInfo) -> String {
    let (Some(trust), Some(sas)) = (session.trust, session.sas.as_ref()) else {
        return "⚠ NOT encrypted connection".into();
    };
    let state = match trust {
        TrustState::New => "new device: compare the code on both screens",
        TrustState::Known => "known device, not verified: compare the code",
        TrustState::Verified => "✓ verified device",
        TrustState::KeyChanged => "⚠ KEY CHANGED",
    };
    let mut line = format!(
        "🔒 encrypted · {state} · code {} · {}",
        sas.text,
        sas.words(false).join(" ")
    );
    if session.name_matches_known {
        line.push_str(
            "\n⚠ a device you already know uses this name: it may be pretending to be it",
        );
    }
    line
}

/// One line for a non-fatal security warning (spec §7.3, §7.5).
fn warning_line(w: &Warning) -> String {
    match w {
        Warning::HandshakeAborts { recent } => format!(
            "⚠ {recent} encrypted connections were broken off right after the handshake: \
             someone on this network may be trying to guess the verification code \
             (they are being slowed down)"
        ),
        Warning::TrustNotSaved(e) => format!("⚠ the list of known devices was not saved: {e}"),
        Warning::PartNotRemoved { path, error } => format!(
            "⚠ the file was saved, but its temporary copy {} could not be removed ({error}): \
             you can delete it",
            path.display()
        ),
    }
}

/// Prints (once) a problem with the trust store found at startup.
fn print_trust_warning(local: &Local) {
    if let Some(w) = local.trust.take_warning() {
        eprintln!("⚠ {w}");
    }
}

fn pick_peer(discovery: &Discovery, wanted: Option<&str>, wait: Duration) -> Result<Peer> {
    if let Some(wanted) = wanted {
        let w = wanted.to_lowercase();
        let found = discovery
            .wait_for_peers(usize::MAX, wait)
            .into_iter()
            .find(|p| p.device.id == wanted || p.device.name.to_lowercase() == w);
        return found.with_context(|| format!("no nearby device called {wanted:?}"));
    }
    print!("Looking for nearby devices…");
    let _ = io::stdout().flush();
    let mut peers = discovery.wait_for_peers(usize::MAX, wait);
    loop {
        println!();
        if peers.is_empty() {
            println!("No devices found. Open Hoppy on the other device (same Wi-Fi).");
        } else {
            for (i, p) in peers.iter().enumerate() {
                println!("  {}) {}  · {}", i + 1, p.device.name, p.device.platform);
            }
        }
        print!("Choose a number, Enter to search again, an IP address, or q to quit: ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line)? == 0 {
            bail!("cancelled");
        }
        let line = line.trim();
        if line.eq_ignore_ascii_case("q") {
            bail!("cancelled");
        }
        if let Ok(n) = line.parse::<usize>()
            && let Some(p) = peers.get(n.wrapping_sub(1))
        {
            return Ok(p.clone());
        }
        if let Some(addr) = parse_direct(line) {
            return Ok(Peer::at(addr));
        }
        discovery.refresh();
        peers = discovery.wait_for_peers(usize::MAX, Duration::from_millis(1500));
    }
}

/// Prints a control reply: as JSON (`--json`), or through `human`.
fn print_reply(reply: &serde_json::Value, json: bool, human: impl FnOnce(&serde_json::Value)) {
    if json {
        println!("{reply}");
    } else {
        human(reply);
    }
}

/// "ID  NAME  (files both ways, messages only to this device, ai ask)" (spec §8.6: both
/// directions, from this device).
fn link_human(l: &serde_json::Value) -> String {
    let way = |key: &str| {
        let wire = l[key].as_str().or(l["dir"].as_str()).unwrap_or("both");
        LinkDir::parse(wire).map_or("?", control::way_words)
    };
    format!(
        "{}  {}  (files {}, messages {}, ai {})",
        l["id"].as_str().unwrap_or(""),
        display_name(l["device_name"].as_str().unwrap_or("")),
        way("files"),
        way("messages"),
        l["ai"].as_str().unwrap_or("?")
    )
}

/// The control-channel request of a `hoppy link …` command (pure: tested).
fn link_request(action: &LinkAction) -> serde_json::Value {
    use serde_json::json;
    match action {
        LinkAction::Open {
            device,
            files,
            messages,
            ai,
            ..
        } => {
            let ai = match ai {
                AiArg::Off => LinkAi::Off,
                AiArg::Ask => LinkAi::Ask,
                AiArg::Auto => LinkAi::Auto,
            };
            json!({"cmd": "link_open", "device": device, "files": files.dir().as_str(),
                   "messages": messages.dir().as_str(), "ai": ai.as_str(),
                   "requested_by": "cli"})
        }
        LinkAction::List { .. } => json!({"cmd": "links"}),
        LinkAction::Close { target, .. } => json!({"cmd": "link_close", "id": target}),
        LinkAction::Devices { .. } => json!({"cmd": "devices"}),
    }
}

/// `hoppy link …`, through the running receiver.
fn cmd_link(action: LinkAction) -> Result<()> {
    let client = control::Client::connect()?;
    if let LinkAction::Open { device, .. } = &action {
        eprintln!("Asking to open a link with {device}: answer on this device, then on {device}…");
    }
    let reply = client.request(link_request(&action))?;
    match action {
        LinkAction::Open { json, .. } => print_reply(&reply, json, |r| {
            println!("🔗 Link open: {}", link_human(&r["link"]));
            if let Some(code) = r["code"].as_str() {
                println!("   code {code}");
            }
        }),
        LinkAction::List { json } => print_reply(&reply, json, |r| {
            let links = r["links"].as_array().cloned().unwrap_or_default();
            if links.is_empty() {
                println!("No open links.");
            }
            for l in &links {
                println!("{}", link_human(l));
            }
        }),
        LinkAction::Close { json, .. } => print_reply(&reply, json, |r| {
            println!(
                "Link with {} closed{}",
                display_name(r["device_name"].as_str().unwrap_or("")),
                if r["peer_told"].as_bool() == Some(true) {
                    "."
                } else {
                    " here (the other device could not be told: it ends it within 60 s)."
                }
            );
        }),
        LinkAction::Devices { json } => print_reply(&reply, json, |r| {
            let list = r["devices"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("No devices found. Is Hoppy open on the other device?");
            }
            for d in &list {
                println!(
                    "{:<24} {:<8} {:<9} {:<8} {}{}{}",
                    display_name(d["name"].as_str().unwrap_or("")),
                    display_platform(d["platform"].as_str().unwrap_or("")),
                    d["trust"].as_str().unwrap_or(""),
                    if d["links"].as_bool() == Some(true) {
                        "links"
                    } else {
                        "-"
                    },
                    d["id"].as_str().unwrap_or(""),
                    d["link_id"]
                        .as_str()
                        .map(|l| format!("  🔗 {l}"))
                        .unwrap_or_default(),
                    if d["messages_auto"].as_bool() == Some(true) {
                        "  ✉ messages without asking until Hoppy closes"
                    } else {
                        ""
                    }
                );
            }
        }),
    }
    Ok(())
}

/// `hoppy msg …`, through the running receiver.
fn cmd_msg(action: MsgAction) -> Result<()> {
    use serde_json::json;
    let client = control::Client::connect()?;
    match action {
        MsgAction::Send {
            target,
            text,
            prompt,
            channel,
            json,
        } => {
            let text = if text == "-" {
                let mut buf = String::new();
                io::Read::read_to_string(&mut io::stdin().lock(), &mut buf)?;
                buf.strip_suffix('\n').map(str::to_owned).unwrap_or(buf)
            } else {
                text
            };
            let kind = if prompt { "prompt" } else { "text" };
            let reply = client.request(json!({"cmd": "send_message", "to": target,
                "text": text, "kind": kind, "channel": channel, "requested_by": "cli"}))?;
            print_reply(&reply, json, |r| {
                println!(
                    "✓ Delivered to {}{}",
                    display_name(r["device_name"].as_str().unwrap_or("")),
                    if r["via"] == "link" {
                        " (on the link)"
                    } else {
                        ""
                    }
                );
            });
        }
        MsgAction::Recv {
            wait,
            after,
            channel,
            json,
        } => {
            let wait_ms = wait.min(control::MAX_WAIT_MS / 1000) * 1000;
            let reply = client.request(inbox_request(after, wait_ms, channel.as_deref()))?;
            print_reply(&reply, json, |r| {
                let list = r["messages"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    eprintln!("No messages.");
                }
                for m in &list {
                    let body = match m["paths"].as_array() {
                        Some(paths) => paths
                            .iter()
                            .map(|p| format!("  {}", display_text(p.as_str().unwrap_or(""), 400)))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        None => hoppy::mcp::clean_text(m["text"].as_str().unwrap_or("")),
                    };
                    println!(
                        "#{} {} from {}{}{}:\n{}",
                        m["seq"],
                        m["kind"].as_str().unwrap_or("text"),
                        display_name(m["from_name"].as_str().unwrap_or("")),
                        m["link_id"]
                            .as_str()
                            .map(|l| format!(" (link {l})"))
                            .unwrap_or_default(),
                        channel_note(m["channel"].as_str().unwrap_or("")),
                        body
                    );
                }
            });
        }
    }
    Ok(())
}

/// The control request of `hoppy msg recv` (pure: tested). With a channel the unread
/// messages of that channel are taken (spec §8.5).
fn inbox_request(after: u64, wait_ms: u64, channel: Option<&str>) -> serde_json::Value {
    match channel {
        Some(c) => serde_json::json!({"cmd": "inbox", "channel": c, "consume": true,
            "wait_ms": wait_ms, "requested_by": "cli"}),
        None => serde_json::json!({"cmd": "inbox", "after": after, "wait_ms": wait_ms,
            "requested_by": "cli"}),
    }
}

/// `hoppy send --link` / `--to DEVICE --channel`: files through the running receiver (on
/// the link with that device, if any). `to`: a link id or a device.
fn cmd_send_on_link(files: Vec<PathBuf>, link: &str, channel: Option<&str>) -> Result<()> {
    if files.is_empty() {
        bail!("nothing to send: pass one or more files");
    }
    let paths = files
        .iter()
        .map(|f| {
            std::path::absolute(f)
                .map(|p| p.to_string_lossy().into_owned())
                .with_context(|| format!("{}", f.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    let client = control::Client::connect()?;
    let reply = client.request(serde_json::json!({"cmd": "send_files", "to": link,
        "paths": paths, "channel": channel, "requested_by": "cli"}))?;
    println!(
        "✓ Delivered {} file(s) to {}{}",
        paths.len(),
        display_name(reply["device_name"].as_str().unwrap_or("")),
        if reply["via"] == "link" {
            " (on the link)"
        } else {
            ""
        }
    );
    Ok(())
}

/// `--text TEXT`, or stdin for `-` (exactly as given: line breaks and the last newline kept).
fn read_text(arg: String) -> Result<String> {
    if arg != "-" {
        return Ok(arg);
    }
    read_text_from(io::stdin().lock())
}

/// At most [`hoppy::textfile::MAX_TEXT_BYTES`] + 1 bytes are read, so an endless or huge
/// standard input is refused without filling memory.
fn read_text_from(input: impl io::Read) -> Result<String> {
    let max = hoppy::textfile::MAX_TEXT_BYTES;
    let mut buf = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(input, max as u64 + 1), &mut buf)
        .context("--text -: cannot read standard input")?;
    if buf.len() > max {
        bail!("--text -: standard input is more than 1 MiB: send it as a file");
    }
    String::from_utf8(buf).context("--text -: standard input is not UTF-8 text")
}

/// `hoppy send --text`: the text as a file in a private temporary folder (see
/// `hoppy::textfile`).
fn text_file(text: &str, name: Option<&str>) -> Result<hoppy::textfile::TextFile> {
    let default = hoppy::textfile::default_name_now();
    let file = hoppy::textfile::TextFile::create(name.unwrap_or(""), text, &default)?;
    println!("📝 {} ({})", file.name(), human(file.len()));
    Ok(file)
}

/// `hoppy send --text … --link L` / `--to DEVICE --channel C`: through the running receiver
/// (`send_text`), which makes the file and sends it on the link if there is one.
fn cmd_send_text_on_link(
    text: &str,
    name: Option<&str>,
    to: &str,
    channel: Option<String>,
) -> Result<()> {
    // Checked here too: a clear error before connecting (and before a 1 MiB request).
    hoppy::textfile::check_text(text)?;
    let client = control::Client::connect()?;
    let reply = client.request(serde_json::json!({"cmd": "send_text", "to": to,
        "text": text, "name": name, "channel": channel, "requested_by": "cli"}))?;
    println!(
        "✓ Delivered {} to {}{}",
        display_file_name(reply["name"].as_str().unwrap_or("")),
        display_name(reply["device_name"].as_str().unwrap_or("")),
        if reply["via"] == "link" {
            " (on the link)"
        } else {
            ""
        }
    );
    Ok(())
}

/// " (channel NAME)" for a message on a channel (spec §8.5), "" for the default one.
fn channel_note(channel: &str) -> String {
    if hoppy_core::protocol::is_valid_channel(channel) {
        format!(" (channel {channel})")
    } else {
        String::new()
    }
}

/// `hoppy receive` answers given on the command line instead of asking.
#[derive(Debug, Clone, Copy)]
struct AutoAnswers {
    /// `--yes`: every file offer.
    yes: bool,
    /// `--accept-links` (tests): every link opening.
    links: bool,
    /// `--accept-messages` (tests): every message that would ask.
    messages: bool,
    /// `--accept-control-links` (tests): links asked by `hoppy link open` / `hoppy mcp`.
    control_links: bool,
}

fn cmd_receive(
    local: &Local,
    seeds: &[SocketAddr],
    dir: Option<PathBuf>,
    auto: AutoAnswers,
    port: u16,
    udp_port: u16,
) -> Result<()> {
    let yes = auto.yes;
    // Links and messages (spec §8) live in this process only: they end when it exits.
    let local = &local.clone().with_links(Links::new());
    let dir = match dir {
        Some(d) => d,
        None => default_receive_dir()?,
    };
    let listener = bind_receiver(port)?;
    let port = listener.local_addr()?.port();
    let discovery = Arc::new(start_discovery_links(
        &local.device,
        port,
        seeds,
        udp_port,
        true,
    )?);
    // Known devices stay listed through an id flood (spec §2 rule 7).
    discovery.set_protected(local.known_peers());
    if let Some(links) = local.links() {
        links.table.watch(&discovery);
        links.table.on_end(Arc::new(|link: &Link, why| {
            println!(
                "🔗 Link with {} ended ({why:?})",
                display_name(&link.peer_name)
            );
        }));
    }
    println!(
        "🐰 Hoppy is receiving as \"{}\" on port {port}",
        local.device.name
    );
    println!("   Files go to {}", dir.display());
    println!("   This device's key: {}", local.fingerprint());
    if yes {
        println!("   ⚠ Auto-accept is ON: anyone on this network can send you files.");
    }
    // One question at a time, shared by incoming offers and the control channel.
    let asking = Arc::new(AtomicBool::new(false));
    // `hoppy link|msg` and `hoppy mcp` talk to this process (ADR 0012 §4). Never dropped:
    // receive_forever does not return (Ctrl+C leaves a stale file that clients detect).
    let ui = Arc::new(control::PromptUi {
        auto_yes: auto.control_links,
        asking: asking.clone(),
        receive_dir: Some(dir.clone()),
    });
    let _control = match control::start_for(discovery.clone(), local.clone(), ui) {
        Ok(guard) => Some(guard),
        Err(e) => {
            eprintln!("⚠ no local control channel (`hoppy link`, `hoppy mcp` will not work): {e}");
            None
        }
    };
    let handler = CliReceiver {
        auto_accept: yes,
        auto,
        asking,
    };
    receive_forever(listener, &discovery, dir, local.clone(), Arc::new(handler))
}

/// A remembered device by id, or by name (case-insensitive) when that is unambiguous.
fn find_trusted(local: &Local, wanted: &str) -> Result<PeerKey> {
    let store = local.trust.snapshot();
    let w = wanted.to_lowercase();
    let mut found: Vec<PeerKey> = store
        .peers
        .iter()
        .filter(|(id, e)| *id == wanted || e.name.to_lowercase() == w)
        .map(|(id, e)| PeerKey {
            id: id.clone(),
            name: e.name.clone(),
            platform: String::new(),
            fingerprint: e.fingerprint.clone(),
        })
        .collect();
    match found.len() {
        0 => bail!("no remembered device called {wanted:?} (see `hoppy trust list`)"),
        1 => Ok(found.remove(0)),
        _ => bail!("several devices are called {wanted:?}: use the id (see `hoppy trust list`)"),
    }
}

/// Groups a fingerprint in blocks of 4 for reading aloud / comparing by eye.
fn grouped(fp: &str) -> String {
    fp.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn cmd_trust(local: &Local, action: Option<TrustAction>) -> Result<()> {
    match action.unwrap_or(TrustAction::List) {
        TrustAction::List => {
            println!("This device: {}", local.device.name);
            println!("  key {}", grouped(&local.fingerprint()));
            let store = local.trust.snapshot();
            if store.peers.is_empty() {
                println!("No remembered devices yet.");
            }
            for (id, e) in &store.peers {
                println!(
                    "{} {:<24} {}  {}",
                    if e.verified { "✓" } else { "·" },
                    e.name,
                    id,
                    if e.verified {
                        "verified"
                    } else {
                        "not verified"
                    }
                );
                println!("  key {}", grouped(&e.fingerprint));
            }
            Ok(())
        }
        TrustAction::Forget { device } => {
            let peer = find_trusted(local, &device)?;
            local.trust.forget(&peer.id)?;
            println!("Forgot {} ({}).", peer.name, peer.id);
            Ok(())
        }
        TrustAction::Verify { device, yes } => {
            let peer = find_trusted(local, &device)?;
            if peer.fingerprint.is_empty() {
                bail!("no key remembered for {}", peer.name);
            }
            println!(
                "Compare the 4 emoji that Hoppy showed on both screens during your last \
                 transfer with {}.",
                peer.name
            );
            if !yes {
                print!("Did they match? [y/N] ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                io::stdin().lock().read_line(&mut line)?;
                if !line.trim().eq_ignore_ascii_case("y") {
                    bail!("not verified");
                }
            }
            local.trust.mark_verified(&peer)?;
            println!("✓ {} is verified.", peer.name);
            Ok(())
        }
    }
}

struct CliReceiver {
    auto_accept: bool,
    auto: AutoAnswers,
    /// One prompt at a time; offers arriving meanwhile are declined.
    asking: Arc<AtomicBool>,
}

impl ReceiveHandler for CliReceiver {
    fn decide(&self, offer: &Offer, from: SocketAddr, session: &SessionInfo) -> bool {
        let names: Vec<String> = offer
            .files
            .iter()
            .take(5)
            .map(|f| display_file_name(&f.name))
            .collect();
        let more = offer.files.len().saturating_sub(names.len());
        let mut body = format!(
            "{} ({}, {}) wants to send {} file(s), {}:\n• {}",
            display_name(&offer.sender.name),
            display_platform(&offer.sender.platform),
            from.ip(),
            offer.files.len(),
            human(offer.total_size()),
            names.join("\n• ")
        );
        if more > 0 {
            body.push_str(&format!("\n… and {more} more"));
        }
        body.push_str(&format!("\n{}", security_line(session)));
        if self.auto_accept {
            println!("\n{body}\n→ accepted automatically");
            return true;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ declined: another offer is waiting for an answer");
            return false;
        };
        platform::ask_accept("Hoppy — incoming files", &body)
    }

    fn blocked(&self, from: SocketAddr, offer: &Offer, _session: &SessionInfo, reason: &str) {
        let name = display_name(&offer.sender.name);
        if reason == "key_changed" {
            println!(
                "\n⚠ {name} ({}) tried to send files, but its security key has CHANGED: \
                 declined.\n  If {name} was reinstalled, run `hoppy trust forget \"{name}\"`; \
                 otherwise someone may be pretending to be it.",
                from.ip()
            );
        } else {
            println!(
                "\n⚠ {name} ({}) tried to send without encryption, but it is a device that \
                 encrypts: declined.",
                from.ip()
            );
        }
    }

    fn warning(&self, from: SocketAddr, warning: &Warning) {
        println!("\n{} ({})", warning_line(warning), from.ip());
    }

    fn auto_accepts(&self) -> bool {
        self.auto_accept // `--yes`: accepted without a person, so keys are not remembered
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
        let terms = control::LinkTerms {
            files: dir,
            messages: msg,
            ai,
        };
        let body = format!(
            "{} ({}, {}) wants to open a link: {}.\n{}",
            display_name(&offer.sender.name),
            display_platform(&offer.sender.platform),
            from.ip(),
            control::describe_link(terms),
            security_line(session)
        );
        if self.auto.links {
            println!("\n{body}\n→ accepted automatically (--accept-links)");
            return true;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ declined: another question is waiting for an answer");
            return false;
        };
        platform::ask_accept("Hoppy — link request", &body)
    }

    fn link_opened(&self, _from: SocketAddr, link: &Link) {
        println!(
            "🔗 Link {} opened with {} ({})",
            link.id,
            display_name(&link.peer_name),
            control::describe_link(control::LinkTerms::of(link))
        );
    }

    fn message_request(
        &self,
        from: SocketAddr,
        offer: &Offer,
        session: &SessionInfo,
        link: Option<&Link>,
        message: &Message,
    ) -> MessageAnswer {
        let body = format!(
            "{} ({}) sends a {}{}:\n{}\n{}",
            display_name(&offer.sender.name),
            from.ip(),
            message.kind.as_str(),
            channel_note(offer.channel.as_deref().unwrap_or("")),
            display_text(&message.text, 2000),
            security_line(session)
        );
        if self.auto.messages {
            println!("\n{body}\n→ accepted automatically (--accept-messages)");
            return MessageAnswer::Accept;
        }
        let Some(_asking) = DialogGuard::try_take(&self.asking) else {
            println!("\n{body}\n→ declined: another question is waiting for an answer");
            return MessageAnswer::Decline;
        };
        // Spec §8.3: the user may stop the questions until this process exits (memory only).
        let remember = if link.is_some() {
            "Don't ask again for messages on this link until Hoppy closes?"
        } else {
            "Don't ask again for messages from this device (without a link) until Hoppy closes?"
        };
        match platform::ask_accept_remember("Hoppy — message", &body, remember) {
            (false, _) => MessageAnswer::Decline,
            (true, false) => MessageAnswer::Accept,
            (true, true) => {
                println!("→ messages from it arrive without asking until Hoppy closes");
                MessageAnswer::AcceptUntilExit
            }
        }
    }

    fn message_received(&self, _from: SocketAddr, entry: &InboxEntry) {
        println!(
            "✉ {} #{} from {}{}: {}",
            entry.kind.as_str(),
            entry.seq,
            display_name(&entry.from_name),
            channel_note(&entry.channel),
            display_text(&entry.text, 2000)
        );
    }

    fn finished(&self, from: SocketAddr, result: &Result<Vec<PathBuf>, Error>) {
        match result {
            Ok(paths) => {
                println!("✓ Received {} file(s) from {}", paths.len(), from.ip());
                for p in paths {
                    println!("   {}", p.display());
                }
            }
            Err(e) => println!("✗ Transfer from {} failed: {e}", from.ip()),
        }
    }
}

#[derive(Default)]
struct ProgressLine {
    last_pct: Option<u64>,
}

impl ProgressLine {
    fn update(&mut self, p: &Progress) {
        if let Progress::Bytes { done, total } = p {
            let pct = if *total == 0 { 100 } else { done * 100 / total };
            if self.last_pct != Some(pct) {
                self.last_pct = Some(pct);
                let filled = (pct / 5) as usize;
                print!(
                    "\r[{}{}] {pct:>3}%  {}",
                    "█".repeat(filled),
                    "·".repeat(20 - filled),
                    human(*done)
                );
                let _ = io::stdout().flush();
            }
        }
    }
    fn finish(&self) {
        if self.last_pct.is_some() {
            println!();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Command {
        Cli::try_parse_from(std::iter::once("hoppy").chain(args.iter().copied()))
            .unwrap()
            .command
    }

    #[test]
    fn stdin_text_is_capped() {
        let max = hoppy::textfile::MAX_TEXT_BYTES;
        assert_eq!(read_text_from("ciao 👋".as_bytes()).unwrap(), "ciao 👋");
        assert_eq!(
            read_text_from(vec![b'a'; max].as_slice()).unwrap().len(),
            max
        );
        let err = read_text_from(std::io::repeat(b'a'))
            .unwrap_err()
            .to_string();
        assert!(err.contains("1 MiB"), "{err}");
        assert!(read_text_from(&[0xff, 0xfe][..]).is_err());
    }

    #[test]
    fn send_text_arguments() {
        let Command::Send {
            files, text, name, ..
        } = parse(&["send", "--text", "-", "--name", "a.md", "--to", "PC"])
        else {
            panic!()
        };
        assert!(files.is_empty());
        assert_eq!(
            (text.as_deref(), name.as_deref()),
            (Some("-"), Some("a.md"))
        );
        let Command::Send { text, .. } = parse(&["send", "--text", "-x fine", "--link", "L"])
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("-x fine"));
        let bad = |a: &[&str]| {
            Cli::try_parse_from(std::iter::once("hoppy").chain(a.iter().copied())).is_err()
        };
        assert!(bad(&["send", "--text", "x", "file.txt"]), "text or files");
        // --name without --text: refused before anything else runs.
        let cli = Cli::try_parse_from(["hoppy", "send", "--name", "a.txt", "file.txt"]).unwrap();
        let e = run(cli).unwrap_err();
        assert!(e.to_string().contains("--name"), "{e}");
    }

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn link_and_msg_arguments() {
        let Command::Link { action } = parse(&["link", "open", "PC-B"]) else {
            panic!()
        };
        assert_eq!(
            link_request(&action),
            serde_json::json!({"cmd": "link_open", "device": "PC-B", "files": "both",
                               "messages": "both", "ai": "ask", "requested_by": "cli"})
        );
        let Command::Link { action } = parse(&[
            "link", "open", "PC-B", "--dir", "recv", "--ai", "auto", "--json",
        ]) else {
            panic!()
        };
        assert_eq!(link_request(&action)["files"], "recv", "--dir = --files");
        assert_eq!(link_request(&action)["ai"], "auto");
        // Spec §8.6: separate directions for files and messages.
        let Command::Link { action } = parse(&[
            "link",
            "open",
            "PC-B",
            "--files",
            "none",
            "--messages",
            "send",
        ]) else {
            panic!()
        };
        let req = link_request(&action);
        assert_eq!(
            (&req["files"], &req["messages"]),
            (&"none".into(), &"send".into())
        );
        let shown = link_human(&serde_json::json!({"id": "i", "device_name": "PC",
            "files": "send", "messages": "both", "ai": "auto"}));
        assert_eq!(
            shown,
            "i  PC  (files only from this device, messages both ways, ai auto)"
        );
        let Command::Link { action } = parse(&["link", "close", "abc"]) else {
            panic!()
        };
        assert_eq!(link_request(&action)["id"], "abc");
        assert!(matches!(
            parse(&["link", "list", "--json"]),
            Command::Link {
                action: LinkAction::List { json: true }
            }
        ));
        let Command::Msg { action } = parse(&["msg", "send", "PC-B", "-", "--prompt"]) else {
            panic!()
        };
        assert_eq!(
            action,
            MsgAction::Send {
                target: "PC-B".into(),
                text: "-".into(),
                prompt: true,
                channel: None,
                json: false
            }
        );
        let Command::Msg { action } = parse(&["msg", "send", "PC-B", "hi", "--channel", "site"])
        else {
            panic!()
        };
        assert!(matches!(action, MsgAction::Send { channel: Some(c), .. } if c == "site"));
        let Command::Msg { action } = parse(&["msg", "recv", "--wait", "30", "--after", "4"])
        else {
            panic!()
        };
        assert_eq!(
            action,
            MsgAction::Recv {
                wait: 30,
                after: 4,
                channel: None,
                json: false
            }
        );
        let Command::Msg { action } = parse(&["msg", "recv", "--channel", "site"]) else {
            panic!()
        };
        let MsgAction::Recv { channel, .. } = action else {
            panic!()
        };
        assert_eq!(
            inbox_request(0, 0, channel.as_deref()),
            serde_json::json!({"cmd": "inbox", "channel": "site", "consume": true,
                               "wait_ms": 0, "requested_by": "cli"})
        );
        assert_eq!(inbox_request(4, 1000, None)["after"], 4);
        assert!(
            Cli::try_parse_from(["hoppy", "msg", "recv", "--channel", "a", "--after", "3"])
                .is_err(),
            "--after lists, --channel takes"
        );
        assert!(matches!(
            parse(&["send", "--to", "PC-B", "--channel", "site", "a.txt"]),
            Command::Send {
                channel: Some(_),
                ..
            }
        ));
        assert!(matches!(
            parse(&["mcp", "--install"]),
            Command::Mcp { install: Some(v), .. } if v.is_empty()
        ));
        assert!(matches!(
            parse(&["mcp", "--install", "cursor", "vscode"]),
            Command::Mcp { install: Some(v), .. } if v == ["cursor", "vscode"]
        ));
        assert!(matches!(
            parse(&["mcp", "--uninstall", "all-detected"]),
            Command::Mcp { uninstall: Some(v), .. } if v == ["all-detected"]
        ));
        assert!(matches!(
            parse(&["mcp", "--print-config"]),
            Command::Mcp {
                print_config: true,
                install: None,
                uninstall: None
            }
        ));
        assert!(matches!(
            parse(&["mcp"]),
            Command::Mcp {
                print_config: false,
                install: None,
                uninstall: None
            }
        ));
        assert!(matches!(
            parse(&["send", "--link", "PC-B", "a.txt"]),
            Command::Send { link: Some(_), .. }
        ));
        assert!(
            Cli::try_parse_from(["hoppy", "send", "--link", "x", "--to", "y", "a"]).is_err(),
            "--link and --to exclude each other"
        );
        assert!(Cli::try_parse_from(["hoppy", "link", "open", "x", "--dir", "up"]).is_err());
        assert!(test_only_flags(false).is_ok());
        if !test_mode() {
            assert!(test_only_flags(true).is_err(), "bypasses need HOPPY_TEST=1");
        }
        assert!(matches!(
            parse(&["receive", "--accept-control-links"]),
            Command::Receive {
                accept_control_links: true,
                ..
            }
        ));
    }
}
