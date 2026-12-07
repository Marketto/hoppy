//! `hoppy mcp --install` from a script (no terminal): nothing is written unless the AI
//! clients are named; named clients are set up (docs/platforms/desktop-links-mcp.md).

use std::path::Path;
use std::process::{Command, Stdio};

fn hoppy(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hoppy"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("CODEX_HOME", home.join(".codex"))
        // No `claude` or other client programs.
        .env("PATH", home.join("no-bin"))
        .stdin(Stdio::null())
        .output()
        .expect("runs hoppy")
}

#[test]
fn bare_install_without_a_terminal_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".cursor")).unwrap();
    let out = hoppy(home.path(), &["mcp", "--install"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("all-detected") && err.contains("cursor"),
        "{err}"
    );
    assert!(!home.path().join(".cursor").join("mcp.json").exists());
}

#[cfg(unix)]
#[test]
fn named_clients_are_set_up_without_asking() {
    let home = tempfile::tempdir().unwrap();
    let out = hoppy(home.path(), &["mcp", "--install", "cursor"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("✓ Cursor: added"), "{text}");
    let file = home.path().join(".cursor").join("mcp.json");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(v["mcpServers"]["hoppy"]["args"], serde_json::json!(["mcp"]));
    // all-detected: every detected client (here Cursor, already set up), no question.
    let out = hoppy(home.path(), &["mcp", "--install", "all-detected"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("= Cursor: already set up"), "{text}");
}
