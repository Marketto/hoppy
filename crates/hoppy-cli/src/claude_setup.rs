//! Registers `hoppy mcp` with AI clients (ADR 0012 §5; the tray's *Connect an AI…* and
//! `hoppy mcp --install`). Claude Code: `claude mcp add --scope user hoppy -- <hoppy> mcp`
//! ([`setup_claude_code`], a [`Setup`] the tray words in IT/EN);
//! Claude Desktop, Cursor, VS Code, Codex CLI, Gemini CLI and Windsurf: their own settings
//! files, merged safely (`clients.rs`: [`detect_clients`], [`install`], [`uninstall`],
//! [`run_cli`] for `hoppy mcp --install|--uninstall [CLIENT…]`, [`generic_config`] for
//! `--print-config`). `<hoppy>` is the console CLI next to the running binary (Windows:
//! `hoppy.exe` next to `hoppyw.exe`; macOS: `Hoppy.app/Contents/MacOS/hoppy`; Linux:
//! `/usr/bin/hoppy`), always as an absolute path.

mod clients;
mod ojson;

pub use clients::*;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Name of the MCP server entry in Claude Code.
pub const SERVER_NAME: &str = "hoppy";

/// The `hoppy` console CLI: this executable if it is the CLI, else its sibling.
pub fn hoppy_cli_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find this program's path")?;
    let exe = exe.canonicalize().map(plain_path).unwrap_or(exe);
    cli_next_to(&exe)
}

/// Windows `canonicalize` returns verbatim paths (`\\?\C:\…`) that `claude` would store
/// as such and some tools cannot run: back to `C:\…` when it is a plain drive path
/// (`\\?\UNC\…` and other verbatim forms are left as they are).
pub fn plain_path(p: PathBuf) -> PathBuf {
    match strip_verbatim(&p.to_string_lossy()) {
        Some(plain) => PathBuf::from(plain),
        None => p,
    }
}

/// `\\?\X:\rest` → `X:\rest`; anything else → `None`.
fn strip_verbatim(s: &str) -> Option<String> {
    let rest = s.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\')
        .then(|| rest.to_owned())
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
    let quoted = if cfg!(windows) {
        quote_windows(&p)
    } else {
        quote_unix(&p)
    };
    format!("claude mcp add --scope user {SERVER_NAME} -- {quoted} mcp")
}

/// A POSIX shell word: as is when only safe characters, else in single quotes (`'` →
/// `'\''`).
fn quote_unix(s: &str) -> String {
    let safe = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-+:,@%".contains(&b));
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// A cmd/PowerShell argument: in double quotes when it has spaces or shell characters
/// (Windows paths cannot contain `"`).
fn quote_windows(s: &str) -> String {
    let plain = !s.is_empty()
        && !s
            .chars()
            .any(|c| c.is_whitespace() || "&|<>^()%!'`;,=$@{}[]".contains(c));
    if plain {
        s.to_owned()
    } else {
        format!("\"{}\"", s.replace('"', ""))
    }
}

/// The `claude` CLI on `PATH` (Windows: `claude.cmd`, `claude.exe`, `claude.bat` too), or in
/// the places its installer uses (`~/.local/bin`, `~/.claude/local`), or, on macOS, where
/// Homebrew/npm put it (a menu-bar app gets a minimal `PATH` from launchd).
pub fn find_claude() -> Option<PathBuf> {
    find_program(&["claude"])
}

/// One of `names` (Windows: also with `.exe`, `.cmd`, `.bat`) on `PATH`, in `~/.local/bin`,
/// `~/.claude/local` or, on macOS, Homebrew's folders.
pub fn find_program(names: &[&str]) -> Option<PathBuf> {
    let names: Vec<String> = names
        .iter()
        .flat_map(|n| {
            if cfg!(windows) {
                ["exe", "cmd", "bat", ""]
                    .iter()
                    .map(|ext| {
                        if ext.is_empty() {
                            (*n).to_owned()
                        } else {
                            format!("{n}.{ext}")
                        }
                    })
                    .collect::<Vec<_>>()
            } else {
                vec![(*n).to_owned()]
            }
        })
        .collect();
    // Empty or relative `PATH` entries would resolve against the current folder: skipped.
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .filter(|d| d.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".claude").join("local"));
    }
    if cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs.iter()
        .flat_map(|d| names.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
}

fn run_claude(claude: &Path, args: &[OsString]) -> Result<(bool, String)> {
    let mut cmd = Command::new(claude);
    cmd.args(args);
    // An npm-installed `claude` is a script that runs `node` from `PATH`: started from the
    // tray (launchd's minimal `PATH` on macOS) it needs its own folder there too.
    if cfg!(unix)
        && let Some(dir) = claude.parent()
    {
        let mut path = vec![dir.to_path_buf()];
        if let Some(old) = std::env::var_os("PATH") {
            path.extend(std::env::split_paths(&old));
        }
        if let Ok(joined) = std::env::join_paths(path) {
            cmd.env("PATH", joined);
        }
    }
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

/// Claude Code's user `hoppy` entry (`claude mcp get hoppy`): `None` when there is none.
fn claude_entry(claude: &Path) -> Result<Option<ClaudeEntry>> {
    let args: Vec<OsString> = ["mcp", "get", SERVER_NAME]
        .into_iter()
        .map(OsString::from)
        .collect();
    let (ok, text) = run_claude(claude, &args)?;
    if ok {
        return Ok(Some(parse_claude_get(&text)));
    }
    let lower = text.to_lowercase();
    if lower.contains("no mcp server found") {
        Ok(None)
    } else {
        bail!("`claude mcp get {SERVER_NAME}` failed: {text}")
    }
}

/// What [`setup_claude_code`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    /// `claude mcp add` succeeded: `cli` is the registered `hoppy`.
    Added { cli: PathBuf },
    /// `claude` was not found: the command to paste after installing it.
    NoClaude { command: String },
    /// `claude mcp add` failed: its output, and the command to run by hand.
    Failed { detail: String, command: String },
}

/// Adds (or refreshes) the `hoppy` MCP server in Claude Code for this user. `Err` only when
/// the `hoppy` CLI or `claude` cannot be run at all.
pub fn setup_claude_code() -> Result<Setup> {
    let hoppy = hoppy_cli_path()?;
    let command = manual_command(&hoppy);
    let Some(claude) = find_claude() else {
        return Ok(Setup::NoClaude { command });
    };
    let args = add_args(&hoppy);
    let (ok, text) = run_claude(&claude, &args)?;
    if ok {
        return Ok(Setup::Added { cli: hoppy });
    }
    if !text.to_lowercase().contains("already exists") {
        return Ok(Setup::Failed {
            detail: text,
            command,
        });
    }
    // Replace the old entry (the path may have changed: update, reinstall), only if it is
    // Hoppy's: another server called "hoppy" is never removed.
    match claude_entry(&claude)? {
        Some(ClaudeEntry::Ours) => {}
        Some(ClaudeEntry::NotOurs(_)) => {
            return Ok(Setup::Failed {
                detail: format!(
                    "Claude Code already has a different MCP server called \"{SERVER_NAME}\": \
                     rename or remove it first"
                ),
                command,
            });
        }
        // "already exists" but no entry found: something is off, never remove blindly.
        Some(ClaudeEntry::Unknown) | None => {
            return Ok(Setup::Failed {
                detail: format!(
                    "Claude Code already has an MCP server called \"{SERVER_NAME}\" and \
                     `claude mcp get {SERVER_NAME}` could not tell whether it is Hoppy's"
                ),
                command,
            });
        }
    }
    let remove: Vec<OsString> = ["mcp", "remove", "--scope", "user", SERVER_NAME]
        .into_iter()
        .map(OsString::from)
        .collect();
    let _ = run_claude(&claude, &remove)?;
    let (ok, text) = run_claude(&claude, &args)?;
    Ok(if ok {
        Setup::Added { cli: hoppy }
    } else {
        Setup::Failed {
            detail: text,
            command,
        }
    })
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
        #[cfg(unix)]
        assert_eq!(
            manual_command(Path::new("/opt/My Apps/hoppy")),
            "claude mcp add --scope user hoppy -- '/opt/My Apps/hoppy' mcp"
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

    #[test]
    fn shell_quoting() {
        assert_eq!(quote_unix("/usr/bin/hoppy"), "/usr/bin/hoppy");
        assert_eq!(quote_unix("/opt/My Apps/hoppy"), "'/opt/My Apps/hoppy'");
        assert_eq!(quote_unix("/tmp/it's/$(x)"), r"'/tmp/it'\''s/$(x)'");
        assert_eq!(quote_unix(""), "''");
        assert_eq!(
            quote_windows(r"C:\Program Files\Hoppy\hoppy.exe"),
            r#""C:\Program Files\Hoppy\hoppy.exe""#
        );
        assert_eq!(quote_windows(r"C:\Hoppy\hoppy.exe"), r"C:\Hoppy\hoppy.exe");
        assert_eq!(quote_windows(r"C:\A&B\hoppy.exe"), r#""C:\A&B\hoppy.exe""#);
    }

    #[test]
    fn verbatim_prefix_is_stripped_for_drive_paths() {
        assert_eq!(
            strip_verbatim(r"\\?\C:\Program Files\Hoppy\hoppy.exe").as_deref(),
            Some(r"C:\Program Files\Hoppy\hoppy.exe")
        );
        assert_eq!(strip_verbatim(r"\\?\UNC\server\share\hoppy.exe"), None);
        assert_eq!(strip_verbatim(r"C:\Hoppy\hoppy.exe"), None);
        assert_eq!(strip_verbatim("/usr/bin/hoppy"), None);
        assert_eq!(
            plain_path(PathBuf::from("/usr/bin/hoppy")),
            PathBuf::from("/usr/bin/hoppy")
        );
    }
}
