//! Interop driver for spec §8 (links and messages) from the Rust side, used by
//! `tools/interop.sh`. Finds the receiver by discovery (it must advertise `links`), then in
//! one process: opens a link, sends a file on it, sends a prompt on it, closes it, and
//! uses the closed link once more (expects `link_unknown`). One JSON line per step.
//!
//! cargo run -p hoppy-core --example link_peer -- SEED_HOST:UDP_PORT RECEIVER_NAME FILE

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use hoppy_core::links::Links;
use hoppy_core::protocol::{DeviceInfo, LinkAi, LinkDir, TextKind};
use hoppy_core::{
    Discovery, DiscoveryConfig, Link, LinkOpenOutcome, LinkSendOutcome, Local, close_link,
    open_link, send_files_on_link, send_message,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [seed, name, file] = args.as_slice() else {
        eprintln!("usage: link_peer SEED_HOST:UDP_PORT RECEIVER_NAME FILE");
        return ExitCode::from(2);
    };
    match run(seed, name, PathBuf::from(file)) {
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

fn run(seed: &str, name: &str, file: PathBuf) -> Result<(), String> {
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
    let r = send_files_on_link(&link.id, &peer, &local, d, &[file], quiet);
    line("files", r.map_err(|e| e.to_string())?);
    let r = send_message(
        &peer,
        &local,
        d,
        Some(&link.id),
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
