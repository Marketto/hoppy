//! Interop driver for spec §8 (links and messages) from the Rust side, used by
//! `tools/interop.sh`. Finds the receiver by discovery (it must advertise `links`), then in
//! one process: opens a link, sends a file on it, sends a prompt on it, closes it, and
//! uses the closed link once more (expects `link_unknown`). One JSON line per step. With
//! `--channels` it also sends, on the link, `to chan-a` on channel `chan-a`, `to chan-b` on
//! `chan-b` and FILE again on `chan-a` (spec §8.5).
//!
//! With `--dirs FILES,MESSAGES` (spec §8.6, e.g. `none,both` or `send,both`; directions from
//! this side, `ai` auto) it opens a link with those directions and checks them instead: what
//! the link allows is delivered; what it does not is refused locally first, then sent once
//! more from a copy of the link that claims `both` (the receiver must answer
//! `link_direction`); then it closes the link.
//!
//! cargo run -p hoppy-core --example link_peer -- SEED_HOST:UDP_PORT RECEIVER_NAME FILE [--channels | --dirs F,M]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use hoppy_core::links::Links;
use hoppy_core::protocol::{DeviceInfo, LinkAi, LinkDir, TextKind};
use hoppy_core::{
    Discovery, DiscoveryConfig, Link, LinkOpenOutcome, LinkSendOutcome, Local, Peer, close_link,
    open_link, open_link_split, send_files_on_link, send_message,
};

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let channels = args.last().is_some_and(|a| a == "--channels");
    if channels {
        args.pop();
    }
    let mut dirs = None;
    if args.len() == 5 && args[3] == "--dirs" {
        let parsed = args[4]
            .split_once(',')
            .and_then(|(f, m)| Some((LinkDir::parse(f)?, LinkDir::parse(m)?)));
        let Some(d) = parsed else {
            eprintln!("--dirs FILES,MESSAGES: each send, recv, both or none");
            return ExitCode::from(2);
        };
        dirs = Some(d);
        args.truncate(3);
    }
    let [seed, name, file] = args.as_slice() else {
        eprintln!(
            "usage: link_peer SEED_HOST:UDP_PORT RECEIVER_NAME FILE [--channels | --dirs F,M]"
        );
        return ExitCode::from(2);
    };
    let result = match dirs {
        Some((files, msg)) => run_dirs(seed, name, PathBuf::from(file), files, msg),
        None => run(seed, name, PathBuf::from(file), channels),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("{}", serde_json::json!({"step": "error", "error": e}));
            ExitCode::FAILURE
        }
    }
}

fn line(step: &str, outcome: impl std::fmt::Debug) {
    println!(
        "{}",
        serde_json::json!({"step": step, "outcome": format!("{outcome:?}")})
    );
}

/// This side's identity and the receiver, found by discovery (it must advertise links).
fn setup(seed: &str, name: &str) -> Result<(Local, Discovery, Peer), String> {
    let seed: SocketAddr = seed.parse().map_err(|e| format!("{seed}: {e}"))?;
    let me = DeviceInfo {
        id: format!("interop-rust-{}", std::process::id()),
        name: "InteropRustLink".into(),
        platform: DeviceInfo::current_platform().into(),
    };
    let local = Local::ephemeral(me.clone()).with_links(Links::new());
    let mut cfg = DiscoveryConfig::new(me, 0);
    cfg.bind_port = 0;
    cfg.use_multicast = false;
    cfg.seeds = vec![seed];
    let discovery = Discovery::start(cfg).map_err(|e| e.to_string())?;
    let peer = discovery
        .wait_for_peers(1, Duration::from_secs(5))
        .into_iter()
        .find(|p| p.device.name == name)
        .ok_or_else(|| format!("{name} not discovered"))?;
    if !peer.supports_links() {
        return Err(format!("{name} does not advertise links: {peer:?}"));
    }
    Ok((local, discovery, peer))
}

fn run(seed: &str, name: &str, file: PathBuf, channels: bool) -> Result<(), String> {
    let (local, discovery, peer) = setup(seed, name)?;
    let d = Some(&discovery);
    let quiet = &mut |_| {};
    let link: Link = match open_link(&peer, &local, d, LinkDir::Both, LinkAi::Auto, quiet) {
        Ok(LinkOpenOutcome::Opened(link)) => link,
        other => return Err(format!("open: {other:?}")),
    };
    println!(
        "{}",
        serde_json::json!({"step": "open", "outcome": "Opened", "id": link.id})
    );
    let r = send_files_on_link(
        &link.id,
        &peer,
        &local,
        d,
        None,
        std::slice::from_ref(&file),
        quiet,
    );
    line("files", r.map_err(|e| e.to_string())?);
    if channels {
        for channel in ["chan-a", "chan-b"] {
            let text = format!("to {channel}");
            let r = send_message(
                &peer,
                &local,
                d,
                Some(&link.id),
                Some(channel),
                TextKind::Prompt,
                &text,
                quiet,
            );
            line(channel, r.map_err(|e| e.to_string())?);
        }
        let r = send_files_on_link(&link.id, &peer, &local, d, Some("chan-a"), &[file], quiet);
        line("files chan-a", r.map_err(|e| e.to_string())?);
    }
    let r = send_message(
        &peer,
        &local,
        d,
        Some(&link.id),
        None,
        TextKind::Prompt,
        "hello from rust",
        quiet,
    );
    line("message", r.map_err(|e| e.to_string())?);
    let r = close_link(&link.id, &peer, &local, d, quiet);
    line("close", r.map_err(|e| e.to_string())?);
    // A stale copy of the closed link: the receiver must answer link_unknown.
    let table = &local.links().expect("links").table;
    table.insert(link.clone()).map_err(|_| "table full")?;
    let r = send_message(
        &peer,
        &local,
        d,
        Some(&link.id),
        None,
        TextKind::Text,
        "after close",
        quiet,
    );
    let r = r.map_err(|e| e.to_string())?;
    let dropped = table.get(&link.id).is_none();
    line("stale", &r);
    if r != LinkSendOutcome::LinkUnknown || !dropped {
        return Err(format!("stale link: {r:?}, dropped locally: {dropped}"));
    }
    Ok(())
}

/// Spec §8.6: a link with `files` / `msg` directions (from this side), `ai` auto.
fn run_dirs(
    seed: &str,
    name: &str,
    file: PathBuf,
    files: LinkDir,
    msg: LinkDir,
) -> Result<(), String> {
    let (local, discovery, peer) = setup(seed, name)?;
    let d = Some(&discovery);
    let quiet = &mut |_| {};
    let link = match open_link_split(&peer, &local, d, files, msg, LinkAi::Auto, quiet) {
        Ok(LinkOpenOutcome::Opened(link)) => link,
        other => return Err(format!("open: {other:?}")),
    };
    println!(
        "{}",
        serde_json::json!({"step": "open", "outcome": "Opened", "id": link.id,
                           "files": link.dir.as_str(), "messages": link.msg.as_str()})
    );
    let files_arg = std::slice::from_ref(&file);
    let send_file =
        |local: &Local| send_files_on_link(&link.id, &peer, local, d, None, files_arg, &mut |_| {});
    let send_text = |local: &Local, text: &str| {
        send_message(
            &peer,
            local,
            d,
            Some(&link.id),
            None,
            TextKind::Prompt,
            text,
            &mut |_| {},
        )
    };
    let table = &local.links().expect("links").table;
    // What the link allows arrives; what it does not is refused here first.
    let r = send_file(&local);
    line("files", &r);
    match (files.can_send(), &r) {
        (true, Ok(LinkSendOutcome::Delivered)) | (false, Err(_)) => {}
        _ => return Err(format!("files on a {} link: {r:?}", files.as_str())),
    }
    let r = send_text(&local, "split hello from rust");
    line("message", &r);
    match (msg.can_send(), &r) {
        (true, Ok(LinkSendOutcome::Delivered)) | (false, Err(_)) => {}
        _ => return Err(format!("message on a {} link: {r:?}", msg.as_str())),
    }
    // A copy that claims both: the receiver must refuse what the link does not allow.
    table
        .insert(Link {
            dir: LinkDir::Both,
            msg: LinkDir::Both,
            ..link.clone()
        })
        .map_err(|_| "table full")?;
    let refused = Some("link_direction".to_string());
    if !files.can_send() {
        let r = send_file(&local).map_err(|e| e.to_string())?;
        line("files claimed", &r);
        if r != LinkSendOutcome::Declined(refused.clone()) {
            return Err(format!("files against the direction: {r:?}"));
        }
    }
    if !msg.can_send() {
        let r = send_text(&local, "against the direction").map_err(|e| e.to_string())?;
        line("message claimed", &r);
        if r != LinkSendOutcome::Declined(refused.clone()) {
            return Err(format!("message against the direction: {r:?}"));
        }
    }
    let r = close_link(&link.id, &peer, &local, d, quiet);
    line("close", r.map_err(|e| e.to_string())?);
    Ok(())
}
