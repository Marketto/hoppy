//! Registers `hoppy mcp` with Claude Code (ADR 0012 §5): `hoppy mcp --install`, and the tray
//! item that a later step adds. Runs `claude mcp add --scope user hoppy -- <hoppy> mcp`,
//! where `<hoppy>` is the console CLI next to the running binary (Windows: `hoppy.exe`
//! next to `hoppyw.exe`; macOS: `Hoppy.app/Contents/MacOS/hoppy`; Linux: `/usr/bin/hoppy`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Name of the MCP server entry in Claude Code.
pub const SERVER_NAME: &str = "hoppy";

/// The `hoppy` console CLI: this executable if it is the CLI, else its sibling.
pub fn hoppy_cli_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find this program's path")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    cli_next_to(&exe)
}

fn cli_name() -> &'static str {
    if cfg!(windows) { "hoppy.exe" } else { "hoppy" }
}

fn cli_next_to(exe: &Path) -> Result<PathBuf> {
    let is_cli = exe
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(cli_name()));
    if is_cli {
        return Ok(exe.to_path_buf());
    }
    let sibling = exe.parent().context("no program folder")?.join(cli_name());
    if sibling.is_file() {
        Ok(sibling)
    } else {
        bail!(
            "the hoppy command-line tool is not installed next to {} (reinstall Hoppy)",
            exe.display()
        )
    }
}

/// Arguments of `claude` that add the server for this user.
pub fn add_args(hoppy: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["mcp", "add", "--scope", "user", SERVER_NAME, "--"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.push(hoppy.as_os_str().to_owned());
    args.push("mcp".into());
    args
}

/// The command to paste in a terminal when `claude` is not found.
pub fn manual_command(hoppy: &Path) -> String {
    let p = hoppy.display().to_string();
    let quoted = if p.contains(' ') {
        format!("\"{p}\"")
    } else {
        p
    };
    format!("claude mcp add --scope user {SERVER_NAME} -- {quoted} mcp")
}

/// The `claude` CLI on `PATH` (Windows: `claude.cmd`, `claude.exe`, `claude.bat` too), or in
/// the places its installer uses (`~/.local/bin`, `~/.claude/local`).
pub fn find_claude() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd", "claude.bat", "claude"]
    } else {
        &["claude"]
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".claude").join("local"));
    }
    dirs.iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

fn run_claude(claude: &Path, args: &[OsString]) -> Result<(bool, String)> {
    let mut cmd = Command::new(claude);
    cmd.args(args);
    crate::platform::no_window(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("running {}", claude.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text.trim().to_string()))
}

/// Adds (or refreshes) the `hoppy` MCP server in Claude Code for this user. `Ok` carries a
/// message for the user, also when `claude` is not installed (then it says what to paste).
pub fn register_with_claude_code() -> Result<String> {
    let hoppy = hoppy_cli_path()?;
    let Some(claude) = find_claude() else {
        return Ok(format!(
            "Claude Code (the `claude` command) was not found. After installing it, run:\n  {}",
            manual_command(&hoppy)
        ));
    };
    let args = add_args(&hoppy);
    let (ok, text) = run_claude(&claude, &args)?;
    if !ok {
        if !text.to_lowercase().contains("already exists") {
            bail!(
                "`claude mcp add` failed: {text}\nRun it by hand:\n  {}",
                manual_command(&hoppy)
            );
        }
        // Replace the old entry: the path may have changed (update, reinstall).
        let remove: Vec<OsString> = ["mcp", "remove", "--scope", "user", SERVER_NAME]
            .into_iter()
            .map(OsString::from)
            .collect();
        let _ = run_claude(&claude, &remove)?;
        let (ok, text) = run_claude(&claude, &args)?;
        if !ok {
            bail!(
                "`claude mcp add` failed: {text}\nRun it by hand:\n  {}",
                manual_command(&hoppy)
            );
        }
    }
    Ok(format!(
        "Hoppy is now available in Claude Code (MCP server \"{SERVER_NAME}\": {} mcp). \
         Start a new Claude Code session to use it; Hoppy must be running (tray or \
         `hoppy receive`).",
        hoppy.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_command_and_paths() {
        let hoppy = Path::new("/usr/bin/hoppy");
        let args: Vec<String> = add_args(hoppy)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "mcp",
                "add",
                "--scope",
                "user",
                "hoppy",
                "--",
                "/usr/bin/hoppy",
                "mcp"
            ]
        );
        assert_eq!(
            manual_command(Path::new("/opt/My Apps/hoppy")),
            "claude mcp add --scope user hoppy -- \"/opt/My Apps/hoppy\" mcp"
        );
        let dir = tempfile::tempdir().unwrap();
        let gui = dir.path().join(if cfg!(windows) {
            "hoppyw.exe"
        } else {
            "hoppyw"
        });
        assert!(cli_next_to(&gui).is_err(), "no CLI next to it");
        std::fs::write(dir.path().join(cli_name()), b"").unwrap();
        assert_eq!(cli_next_to(&gui).unwrap(), dir.path().join(cli_name()));
        let cli = dir.path().join(cli_name());
        assert_eq!(cli_next_to(&cli).unwrap(), cli);
    }
}
