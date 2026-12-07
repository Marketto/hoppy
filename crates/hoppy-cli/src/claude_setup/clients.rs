//! `hoppy mcp --install|--uninstall [CLIENT…]`: the `hoppy` MCP server in each AI client's
//! own configuration, for this user. Claude Code goes through its CLI (`claude mcp add
//! --scope user`, as before); the others are files:
//!
//! | Client | File (Linux / macOS / Windows) | Key |
//! | --- | --- | --- |
//! | Claude Desktop | `<config>/Claude/claude_desktop_config.json` | `mcpServers` |
//! | Cursor | `~/.cursor/mcp.json` | `mcpServers` |
//! | VS Code | `<config>/Code/User/mcp.json` | `servers` (`"type": "stdio"`) |
//! | Codex CLI | `$CODEX_HOME` or `~/.codex/config.toml` | `[mcp_servers.hoppy]` |
//! | Gemini CLI | `~/.gemini/settings.json` | `mcpServers` |
//! | Windsurf | `~/.codeium/windsurf/mcp_config.json` | `mcpServers` |
//!
//! `<config>` = `~/.config` (Linux), `~/Library/Application Support` (macOS), `%APPDATA%`
//! (Windows). Edits are safe: other servers and keys stay (and keep their order); a file
//! that is not plain JSON (comments) or where the key holds something else is refused with
//! the snippet to paste; an entry called `hoppy` that is not ours is never replaced or
//! removed; the original file is copied once to `<file>.bak-hoppy`; the new file is written
//! next to it and renamed over it (same permissions); nothing is written when nothing
//! changes.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::ojson::OJson;
use super::{SERVER_NAME, find_program, setup_claude_code};

/// An AI client Hoppy can register with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    VsCode,
    Codex,
    Gemini,
    Windsurf,
}

/// How a client stores its MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// Through the `claude` CLI.
    ClaudeCli,
    /// A JSON object under this key, entries `{command, args}`.
    Json(&'static str),
    /// VS Code: under `servers`, entries `{type: "stdio", command, args}`.
    VsCode,
    /// Codex: TOML table `[mcp_servers.hoppy]`.
    CodexToml,
}

impl Client {
    pub const ALL: [Client; 7] = [
        Client::ClaudeCode,
        Client::ClaudeDesktop,
        Client::Cursor,
        Client::VsCode,
        Client::Codex,
        Client::Gemini,
        Client::Windsurf,
    ];

    /// The name on the command line.
    pub fn id(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude-code",
            Client::ClaudeDesktop => "claude-desktop",
            Client::Cursor => "cursor",
            Client::VsCode => "vscode",
            Client::Codex => "codex",
            Client::Gemini => "gemini",
            Client::Windsurf => "windsurf",
        }
    }

    /// The product name (same in every language).
    pub fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::ClaudeDesktop => "Claude Desktop",
            Client::Cursor => "Cursor",
            Client::VsCode => "VS Code",
            Client::Codex => "Codex CLI",
            Client::Gemini => "Gemini CLI",
            Client::Windsurf => "Windsurf",
        }
    }

    pub fn parse(s: &str) -> Option<Client> {
        let s = s.trim().to_lowercase();
        Client::ALL
            .into_iter()
            .find(|c| c.id() == s)
            .or(match s.as_str() {
                "claude" => Some(Client::ClaudeCode),
                "code" | "vs-code" => Some(Client::VsCode),
                "gemini-cli" => Some(Client::Gemini),
                "codex-cli" => Some(Client::Codex),
                _ => None,
            })
    }

    fn format(self) -> Format {
        match self {
            Client::ClaudeCode => Format::ClaudeCli,
            Client::VsCode => Format::VsCode,
            Client::Codex => Format::CodexToml,
            _ => Format::Json("mcpServers"),
        }
    }

    /// Programs whose presence on `PATH` means the client is installed.
    fn programs(self) -> &'static [&'static str] {
        match self {
            Client::ClaudeCode => &["claude"],
            Client::ClaudeDesktop => &[],
            Client::Cursor => &["cursor"],
            Client::VsCode => &["code"],
            Client::Codex => &["codex"],
            Client::Gemini => &["gemini"],
            Client::Windsurf => &["windsurf"],
        }
    }

    /// The configuration file (`None` for Claude Code: its CLI owns it).
    pub fn config_file(self, at: &Places) -> Option<PathBuf> {
        Some(match self {
            Client::ClaudeCode => return None,
            Client::ClaudeDesktop => at.config.join("Claude").join("claude_desktop_config.json"),
            Client::Cursor => at.home.join(".cursor").join("mcp.json"),
            Client::VsCode => at.config.join("Code").join("User").join("mcp.json"),
            Client::Codex => at.codex_home.join("config.toml"),
            Client::Gemini => at.home.join(".gemini").join("settings.json"),
            Client::Windsurf => at
                .home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
        })
    }

    /// A folder the client creates for its settings: present = installed (used at least once).
    fn marker(self, at: &Places) -> PathBuf {
        match self {
            Client::ClaudeCode => at.home.join(".claude"),
            other => other
                .config_file(at)
                .and_then(|f| f.parent().map(Path::to_path_buf))
                .unwrap_or_default(),
        }
    }
}

/// Where the clients keep their settings (tests use a temp folder).
#[derive(Debug, Clone)]
pub struct Places {
    pub home: PathBuf,
    /// `~/.config`, `~/Library/Application Support` or `%APPDATA%`.
    pub config: PathBuf,
    /// `$CODEX_HOME`, else `~/.codex`.
    pub codex_home: PathBuf,
}

impl Places {
    pub fn current() -> Result<Self> {
        let home = dirs::home_dir().context("no home folder")?;
        let config = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".codex"));
        Ok(Self {
            home,
            config,
            codex_home,
        })
    }

    /// Everything under one folder (tests).
    pub fn under(root: &Path) -> Self {
        Self {
            home: root.to_path_buf(),
            config: root.join(".config"),
            codex_home: root.join(".codex"),
        }
    }
}

/// A client found on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub client: Client,
    /// Its configuration file (`None`: Claude Code).
    pub config: Option<PathBuf>,
    /// Hoppy is in it already (for Claude Code: unknown, `false`).
    pub has_hoppy: bool,
}

/// The installed AI clients (their settings folder exists, or their program is on `PATH`).
pub fn detect_clients() -> Vec<Detected> {
    match Places::current() {
        Ok(at) => detect_in(&at, &|names| find_program(names).is_some()),
        Err(_) => Vec::new(),
    }
}

/// [`detect_clients`] for `at`; `on_path(names)`: one of these programs is installed.
pub fn detect_in(at: &Places, on_path: &dyn Fn(&[&str]) -> bool) -> Vec<Detected> {
    Client::ALL
        .into_iter()
        .filter(|c| {
            c.marker(at).is_dir()
                || (!c.programs().is_empty() && on_path(c.programs()))
                || c.config_file(at).is_some_and(|f| f.is_file())
        })
        .map(|client| {
            let config = client.config_file(at);
            let has_hoppy = config
                .as_deref()
                .is_some_and(|f| has_ours(client, f).unwrap_or(false));
            Detected {
                client,
                config,
                has_hoppy,
            }
        })
        .collect()
}

/// What an install or uninstall did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added,
    /// Our entry pointed elsewhere (an older path): replaced.
    Updated,
    /// Already as wanted: nothing written.
    Unchanged,
    Removed,
    /// Nothing of ours to remove.
    Absent,
}

/// One client's result, for the CLI and the tray.
#[derive(Debug)]
pub struct Outcome {
    pub client: Client,
    /// `Err`: what went wrong, with what to do by hand.
    pub result: Result<Change, String>,
    /// The file changed (or the command run).
    pub place: String,
}

impl Outcome {
    /// One line: `✓ Cursor: added (/home/me/.cursor/mcp.json)`.
    pub fn line(&self) -> String {
        let name = self.client.label();
        match &self.result {
            Ok(c) => {
                let (mark, word) = match c {
                    Change::Added => ("✓", "added"),
                    Change::Updated => ("✓", "updated"),
                    Change::Unchanged => ("=", "already set up"),
                    Change::Removed => ("✓", "removed"),
                    Change::Absent => ("=", "nothing to remove"),
                };
                format!("{mark} {name}: {word} ({})", self.place)
            }
            Err(e) => format!("✗ {name}: {e}"),
        }
    }

    pub fn ok(&self) -> bool {
        self.result.is_ok()
    }
}

/// The entry for `hoppy` (absolute path of the CLI): the generic MCP stdio form.
pub fn server_entry(hoppy: &Path) -> serde_json::Value {
    json!({"command": hoppy.to_string_lossy(), "args": ["mcp"]})
}

/// `hoppy mcp --print-config`: the snippet most clients take (`mcpServers`).
pub fn generic_config(hoppy: &Path) -> String {
    let v = json!({"mcpServers": {SERVER_NAME: server_entry(hoppy)}});
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

fn entry_for(client: Client, hoppy: &Path) -> serde_json::Value {
    let mut e = server_entry(hoppy);
    if client.format() == Format::VsCode {
        e = json!({"type": "stdio", "command": hoppy.to_string_lossy(), "args": ["mcp"]});
    }
    e
}

/// A `command` that runs Hoppy's CLI (`…/hoppy` or `…\hoppy.exe`) with `args` `["mcp"]`.
fn is_ours_json(entry: &OJson) -> bool {
    let cmd = entry.get("command").and_then(OJson::as_str).unwrap_or("");
    let file = cmd.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
    let args_ok = matches!(entry.get("args"), Some(OJson::Arr(a)) if a.len() == 1 && a[0].as_str() == Some("mcp"));
    (file == "hoppy" || file == "hoppy.exe") && args_ok
}

fn json_key(client: Client) -> &'static str {
    match client.format() {
        Format::Json(k) => k,
        _ => "servers",
    }
}

/// The client's file has our entry.
fn has_ours(client: Client, file: &Path) -> Result<bool> {
    let Ok(text) = fs::read_to_string(file) else {
        return Ok(false);
    };
    Ok(match client.format() {
        Format::ClaudeCli => false,
        Format::CodexToml => toml_find(&text).is_some_and(|b| b.ours),
        _ => {
            let v = OJson::parse(&text)?;
            v.get(json_key(client))
                .and_then(|s| s.get(SERVER_NAME))
                .is_some_and(is_ours_json)
        }
    })
}

/// New text for a JSON settings file with our entry added (or `None`: already there).
pub fn json_install(
    text: &str,
    key: &str,
    entry: &serde_json::Value,
) -> Result<Option<(String, Change)>> {
    let mut root = if text.trim().is_empty() {
        OJson::Obj(Vec::new())
    } else {
        OJson::parse(text).context("it is not plain JSON (comments?)")?
    };
    if !matches!(root, OJson::Obj(_)) {
        bail!("it is not a JSON object");
    }
    let servers = root
        .object_at(key)
        .with_context(|| format!("\"{key}\" is not an object"))?;
    let want = OJson::from(entry);
    let change = match servers.get(SERVER_NAME) {
        None => Change::Added,
        Some(old) if *old == want => return Ok(None),
        Some(old) if is_ours_json(old) => Change::Updated,
        Some(_) => bail!(
            "it already has a different MCP server called \"{SERVER_NAME}\": rename or remove it first"
        ),
    };
    servers.set(SERVER_NAME, want);
    Ok(Some((root.pretty(), change)))
}

/// New text without our entry (or `None`: not there, or not ours).
pub fn json_uninstall(text: &str, key: &str) -> Result<Option<String>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut root = OJson::parse(text).context("it is not plain JSON (comments?)")?;
    let Some(servers) = root.object_at(key) else {
        return Ok(None);
    };
    if !servers.get(SERVER_NAME).is_some_and(is_ours_json) {
        return Ok(None);
    }
    servers.remove(SERVER_NAME);
    Ok(Some(root.pretty()))
}

/// A TOML string for a path: literal (`'…'`) when possible (Windows backslashes stay
/// readable), else basic with escapes.
fn toml_string(s: &str) -> String {
    if !s.contains('\'') && !s.chars().any(char::is_control) {
        format!("'{s}'")
    } else {
        let mut out = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }
}

fn toml_block(hoppy: &Path) -> String {
    format!(
        "[mcp_servers.{SERVER_NAME}]\ncommand = {}\nargs = [\"mcp\"]\n",
        toml_string(&hoppy.to_string_lossy())
    )
}

/// `[mcp_servers.hoppy]` (spaces and `"hoppy"` quoting allowed) or one of its sub-tables.
fn is_our_header(line: &str) -> bool {
    let t = line.trim();
    let Some(inner) = t.strip_prefix('[').and_then(|r| r.split(']').next()) else {
        return false;
    };
    if t.starts_with("[[") {
        return false;
    }
    let parts: Vec<String> = inner
        .split('.')
        .map(|p| p.trim().trim_matches('"').trim_matches('\'').to_owned())
        .collect();
    parts.len() >= 2 && parts[0] == "mcp_servers" && parts[1] == SERVER_NAME
}

/// Where our table is in a Codex `config.toml`.
struct TomlBlock {
    /// Line range (end exclusive) of `[mcp_servers.hoppy]` and its sub-tables.
    lines: Vec<(usize, usize)>,
    text: String,
    ours: bool,
}

fn toml_find(text: &str) -> Option<TomlBlock> {
    let lines: Vec<&str> = text.lines().collect();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if is_our_header(lines[i]) {
            let start = i;
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with('[') {
                i += 1;
            }
            ranges.push((start, i));
        } else {
            i += 1;
        }
    }
    if ranges.is_empty() {
        return None;
    }
    let body: Vec<&str> = ranges
        .iter()
        .flat_map(|&(a, b)| lines[a..b].iter().copied())
        .collect();
    let command = body
        .iter()
        .find_map(|l| l.trim().strip_prefix("command").map(str::trim))
        .and_then(|l| l.strip_prefix('='))
        .map(|v| v.trim().trim_matches(['"', '\'']).to_lowercase())
        .unwrap_or_default();
    let file = command.rsplit(['/', '\\']).next().unwrap_or("").to_owned();
    let ours = file == "hoppy" || file == "hoppy.exe";
    Some(TomlBlock {
        lines: ranges,
        text: body.join("\n"),
        ours,
    })
}

/// Our server set another way (`hoppy = {…}` under `[mcp_servers]`, or a dotted key): left to
/// the user.
fn toml_other_form(text: &str) -> bool {
    let mut table = String::new();
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            table = t.trim_matches(['[', ']']).trim().to_owned();
            continue;
        }
        let key = t.split('=').next().unwrap_or("").trim();
        if (table == "mcp_servers" && (key == SERVER_NAME || key.starts_with("hoppy.")))
            || (table.is_empty() && key.starts_with("mcp_servers.hoppy"))
        {
            return true;
        }
    }
    false
}

fn toml_without(text: &str, block: &TomlBlock) -> String {
    let mut out: Vec<&str> = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if !block.lines.iter().any(|&(a, b)| (a..b).contains(&i)) {
            out.push(l);
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// New `config.toml` text with our table (or `None`: already there).
pub fn toml_install(text: &str, hoppy: &Path) -> Result<Option<(String, Change)>> {
    if toml_other_form(text) {
        bail!("it sets \"{SERVER_NAME}\" in another form: edit it by hand");
    }
    let block = toml_block(hoppy);
    let (base, change) = match toml_find(text) {
        None => (text.to_owned(), Change::Added),
        Some(b) if !b.ours => bail!(
            "it already has a different MCP server called \"{SERVER_NAME}\": rename or remove it first"
        ),
        Some(b) if b.text.trim() == block.trim() => return Ok(None),
        Some(b) => (toml_without(text, &b), Change::Updated),
    };
    let mut out = base.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(&block);
    Ok(Some((out, change)))
}

/// New `config.toml` text without our table (or `None`).
pub fn toml_uninstall(text: &str) -> Option<String> {
    toml_find(text)
        .filter(|b| b.ours)
        .map(|b| toml_without(text, &b))
}

/// Replaces `file` with `text`: one backup of the original (`<file>.bak-hoppy`, never
/// overwritten), a temp file next to it with the same permissions, then a rename.
pub fn write_safely(file: &Path, text: &str) -> Result<()> {
    let dir = file.parent().context("no folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let old = fs::metadata(file).ok();
    if old.is_some() {
        let mut bak = file.as_os_str().to_owned();
        bak.push(".bak-hoppy");
        let bak = PathBuf::from(bak);
        if !bak.exists() {
            fs::copy(file, &bak).with_context(|| format!("backing up to {}", bak.display()))?;
        }
    }
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".{name}.hoppy-{}-{}.tmp",
        std::process::id(),
        &hoppy_core::protocol::new_token()[..8]
    ));
    let written = fs::write(&tmp, text)
        .and_then(|()| match &old {
            Some(m) => fs::set_permissions(&tmp, m.permissions()),
            None => Ok(()),
        })
        .and_then(|()| fs::rename(&tmp, file));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", file.display()));
    }
    Ok(())
}

fn read_or_empty(file: &Path) -> Result<String> {
    match fs::read_to_string(file) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Adds Hoppy (`hoppy`: the CLI's absolute path) to a file-configured client.
pub fn install_file(client: Client, file: &Path, hoppy: &Path) -> Result<Change> {
    let text = read_or_empty(file)?;
    let new = match client.format() {
        Format::ClaudeCli => bail!("Claude Code is set up through its CLI"),
        Format::CodexToml => toml_install(&text, hoppy)?,
        _ => json_install(&text, json_key(client), &entry_for(client, hoppy))?,
    };
    match new {
        None => Ok(Change::Unchanged),
        Some((text, change)) => {
            write_safely(file, &text)?;
            Ok(change)
        }
    }
}

/// Removes our entry (only ours) from a file-configured client.
pub fn uninstall_file(client: Client, file: &Path) -> Result<Change> {
    if !file.exists() {
        return Ok(Change::Absent);
    }
    let text = read_or_empty(file)?;
    let new = match client.format() {
        Format::ClaudeCli => bail!("Claude Code is set up through its CLI"),
        Format::CodexToml => toml_uninstall(&text),
        _ => json_uninstall(&text, json_key(client))?,
    };
    match new {
        None => Ok(Change::Absent),
        Some(text) => {
            write_safely(file, &text)?;
            Ok(Change::Removed)
        }
    }
}

/// What to paste by hand into `client`'s settings.
pub fn manual_snippet(client: Client, hoppy: &Path) -> String {
    match client.format() {
        Format::ClaudeCli => super::manual_command(hoppy),
        Format::CodexToml => toml_block(hoppy),
        _ => {
            let v = json!({json_key(client): {SERVER_NAME: entry_for(client, hoppy)}});
            serde_json::to_string_pretty(&v).unwrap_or_default()
        }
    }
}

/// Adds Hoppy to each client (the tray's "Connect an AI…" and `hoppy mcp --install`).
pub fn install(clients: &[Client]) -> Vec<Outcome> {
    run_each(clients, true)
}

/// Removes Hoppy from each client (`hoppy mcp --uninstall`).
pub fn uninstall(clients: &[Client]) -> Vec<Outcome> {
    run_each(clients, false)
}

fn run_each(clients: &[Client], add: bool) -> Vec<Outcome> {
    let hoppy = super::hoppy_cli_path();
    let at = Places::current();
    clients
        .iter()
        .map(|&client| {
            let fail = |e: String| Outcome {
                client,
                result: Err(e),
                place: String::new(),
            };
            let (hoppy, at) = match (&hoppy, &at) {
                (Ok(h), Ok(a)) => (h, a),
                (Err(e), _) | (_, Err(e)) => return fail(format!("{e:#}")),
            };
            if client == Client::ClaudeCode {
                return claude_code(add, hoppy);
            }
            let file = client.config_file(at).unwrap_or_default();
            let place = file.display().to_string();
            let result = if add {
                install_file(client, &file, hoppy)
            } else {
                uninstall_file(client, &file)
            };
            Outcome {
                client,
                result: result.map_err(|e| {
                    if add {
                        format!(
                            "{place}: {e:#}. Add this by hand:\n{}",
                            manual_snippet(client, hoppy)
                        )
                    } else {
                        format!("{place}: {e:#}")
                    }
                }),
                place,
            }
        })
        .collect()
}

fn claude_code(add: bool, hoppy: &Path) -> Outcome {
    use super::Setup;
    let client = Client::ClaudeCode;
    if add {
        let (result, place) = match setup_claude_code() {
            Ok(Setup::Added { cli }) => (
                Ok(Change::Added),
                format!("claude mcp add → {}", cli.display()),
            ),
            Ok(Setup::NoClaude { command }) => (
                Err(format!(
                    "the `claude` command was not found. After installing it, run:\n  {command}"
                )),
                String::new(),
            ),
            Ok(Setup::Failed { detail, command }) => (
                Err(format!(
                    "`claude mcp add` failed: {detail}\nRun it by hand:\n  {command}"
                )),
                String::new(),
            ),
            Err(e) => (Err(format!("{e:#}")), String::new()),
        };
        return Outcome {
            client,
            result,
            place,
        };
    }
    let command = format!("claude mcp remove --scope user {SERVER_NAME}");
    let result = match super::find_claude() {
        None => Err(format!(
            "the `claude` command was not found (run `{command}` where it is)"
        )),
        Some(claude) => {
            let args: Vec<std::ffi::OsString> = ["mcp", "remove", "--scope", "user", SERVER_NAME]
                .into_iter()
                .map(Into::into)
                .collect();
            match super::run_claude(&claude, &args) {
                Ok((true, _)) => Ok(Change::Removed),
                Ok((false, text)) if text.to_lowercase().contains("not found") => {
                    Ok(Change::Absent)
                }
                Ok((false, text)) => Err(format!("`{command}` failed: {text}")),
                Err(e) => Err(format!("{e:#}")),
            }
        }
    };
    let _ = hoppy;
    Outcome {
        client,
        result,
        place: command,
    }
}

/// Parses `--install` / `--uninstall` values: client ids, or none / `all-detected` = every
/// detected client (`only_with_hoppy`: those that have Hoppy, for `--uninstall`).
pub fn pick_clients(names: &[String], only_with_hoppy: bool) -> Result<Vec<Client>> {
    let mut out = Vec::new();
    let all = names.is_empty() || names.iter().any(|n| n.trim() == "all-detected");
    if all {
        for d in detect_clients() {
            if !only_with_hoppy || d.has_hoppy || d.client == Client::ClaudeCode {
                out.push(d.client);
            }
        }
        if out.is_empty() && !only_with_hoppy {
            // Nothing found: Claude Code, which says what to paste once it is installed.
            out.push(Client::ClaudeCode);
        }
    }
    for n in names.iter().filter(|n| n.trim() != "all-detected") {
        let c = Client::parse(n).with_context(|| {
            format!(
                "unknown AI client {n:?}: use {} or all-detected",
                Client::ALL.map(Client::id).join(", ")
            )
        })?;
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// `hoppy mcp --install|--uninstall [CLIENT…]`: the report to print; `Err` if every client
/// failed.
pub fn run_cli(names: &[String], add: bool) -> Result<String> {
    let clients = pick_clients(names, !add)?;
    if clients.is_empty() {
        return Ok("No AI client with Hoppy found.".into());
    }
    let outcomes = if add {
        install(&clients)
    } else {
        uninstall(&clients)
    };
    let mut text: Vec<String> = outcomes.iter().map(Outcome::line).collect();
    if add && outcomes.iter().any(Outcome::ok) {
        text.push(
            "Restart the AI app (or start a new session) to use Hoppy; Hoppy must be running \
             (tray icon or `hoppy receive`)."
                .into(),
        );
    }
    let report = text.join("\n");
    if outcomes.iter().all(|o| !o.ok()) {
        bail!("{report}");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hoppy() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            r"C:\Program Files\Hoppy\hoppy.exe"
        } else {
            "/usr/bin/hoppy"
        })
    }

    #[test]
    fn clients_parse_and_paths() {
        for c in Client::ALL {
            assert_eq!(Client::parse(c.id()), Some(c));
        }
        assert_eq!(Client::parse("VSCode"), Some(Client::VsCode));
        assert_eq!(Client::parse("emacs"), None);
        let at = Places::under(Path::new("/h"));
        assert_eq!(
            Client::Cursor.config_file(&at).unwrap(),
            Path::new("/h/.cursor/mcp.json")
        );
        assert_eq!(
            Client::VsCode.config_file(&at).unwrap(),
            Path::new("/h/.config/Code/User/mcp.json")
        );
        assert_eq!(
            Client::Codex.config_file(&at).unwrap(),
            Path::new("/h/.codex/config.toml")
        );
        assert!(Client::ClaudeCode.config_file(&at).is_none());
    }

    #[test]
    fn json_merge_keeps_other_servers_and_is_idempotent() {
        let entry = server_entry(&hoppy());
        let text = r#"{
  "theme": "dark",
  "mcpServers": {"github": {"command": "gh-mcp", "args": []}}
}"#;
        let (once, change) = json_install(text, "mcpServers", &entry).unwrap().unwrap();
        assert_eq!(change, Change::Added);
        let v: serde_json::Value = serde_json::from_str(&once).unwrap();
        assert_eq!(v["mcpServers"]["github"]["command"], "gh-mcp", "kept");
        assert_eq!(v["mcpServers"]["hoppy"], entry);
        assert_eq!(v["theme"], "dark");
        assert!(
            once.find("theme").unwrap() < once.find("mcpServers").unwrap(),
            "order kept"
        );
        assert!(
            json_install(&once, "mcpServers", &entry).unwrap().is_none(),
            "idempotent"
        );
        // A moved install: our entry is updated.
        let moved = server_entry(Path::new("/opt/hoppy/hoppy"));
        let (_, change) = json_install(&once, "mcpServers", &moved).unwrap().unwrap();
        assert_eq!(change, Change::Updated);
        // Uninstall removes only ours.
        let back = json_uninstall(&once, "mcpServers").unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&back).unwrap();
        assert!(v["mcpServers"]["hoppy"].is_null());
        assert_eq!(v["mcpServers"]["github"]["command"], "gh-mcp");
        assert!(json_uninstall(&back, "mcpServers").unwrap().is_none());
        // Empty / missing file.
        let (fresh, _) = json_install("", "mcpServers", &entry).unwrap().unwrap();
        assert!(fresh.contains("\"hoppy\""));
    }

    #[test]
    fn json_refuses_what_it_cannot_edit_safely() {
        let entry = server_entry(&hoppy());
        for bad in [
            "// my settings\n{\"mcpServers\": {}}",
            "[1, 2]",
            r#"{"mcpServers": "x"}"#,
            r#"{"mcpServers": {"hoppy": {"command": "/usr/bin/other", "args": ["serve"]}}}"#,
        ] {
            assert!(json_install(bad, "mcpServers", &entry).is_err(), "{bad}");
        }
        let foreign = r#"{"mcpServers": {"hoppy": {"command": "npx", "args": ["hoppy-mcp"]}}}"#;
        assert!(
            json_uninstall(foreign, "mcpServers").unwrap().is_none(),
            "not ours"
        );
    }

    #[test]
    fn vscode_uses_servers_with_type() {
        let tmp = tempfile::tempdir().unwrap();
        let at = Places::under(tmp.path());
        let file = Client::VsCode.config_file(&at).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            r#"{"servers": {"x": {"type": "http", "url": "http://x"}}, "inputs": []}"#,
        )
        .unwrap();
        assert_eq!(
            install_file(Client::VsCode, &file, &hoppy()).unwrap(),
            Change::Added
        );
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["servers"]["hoppy"]["type"], "stdio");
        assert_eq!(v["servers"]["hoppy"]["args"], json!(["mcp"]));
        assert_eq!(v["servers"]["x"]["url"], "http://x");
        assert!(v["inputs"].is_array());
        assert_eq!(
            install_file(Client::VsCode, &file, &hoppy()).unwrap(),
            Change::Unchanged
        );
        assert_eq!(
            uninstall_file(Client::VsCode, &file).unwrap(),
            Change::Removed
        );
        assert_eq!(
            uninstall_file(Client::VsCode, &file).unwrap(),
            Change::Absent
        );
    }

    #[test]
    fn files_are_backed_up_once_and_replaced_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let at = Places::under(tmp.path());
        let file = Client::Gemini.config_file(&at).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let original = r#"{"apiKey": "secret", "mcpServers": {}}"#;
        fs::write(&file, original).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        install_file(Client::Gemini, &file, &hoppy()).unwrap();
        install_file(Client::Gemini, &file, Path::new("/elsewhere/hoppy")).unwrap();
        let bak = file.with_file_name("settings.json.bak-hoppy");
        assert_eq!(
            fs::read_to_string(&bak).unwrap(),
            original,
            "the first version"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "permissions kept");
        }
        let names: Vec<String> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "no temp files: {names:?}");
        // A new file: created with its folder, no backup.
        let cursor = Client::Cursor.config_file(&at).unwrap();
        assert_eq!(
            install_file(Client::Cursor, &cursor, &hoppy()).unwrap(),
            Change::Added
        );
        assert!(!cursor.with_file_name("mcp.json.bak-hoppy").exists());
        assert_eq!(
            uninstall_file(
                Client::Windsurf,
                &Client::Windsurf.config_file(&at).unwrap()
            )
            .unwrap(),
            Change::Absent
        );
    }

    #[test]
    fn codex_toml_merge() {
        let h = Path::new(r"C:\Program Files\Hoppy\hoppy.exe");
        let text = "model = \"o4\"\n\n[mcp_servers.github]\ncommand = \"gh\"\nargs = []\n\n[profiles.x]\nmodel = \"y\"\n";
        let (once, change) = toml_install(text, h).unwrap().unwrap();
        assert_eq!(change, Change::Added);
        assert!(once.starts_with(text.trim_end()), "{once}");
        assert!(once.ends_with("[mcp_servers.hoppy]\ncommand = 'C:\\Program Files\\Hoppy\\hoppy.exe'\nargs = [\"mcp\"]\n"), "{once}");
        assert!(toml_install(&once, h).unwrap().is_none(), "idempotent");
        let (moved, change) = toml_install(&once, Path::new("/usr/bin/hoppy"))
            .unwrap()
            .unwrap();
        assert_eq!(change, Change::Updated);
        assert_eq!(moved.matches("[mcp_servers.hoppy]").count(), 1);
        assert!(moved.contains("command = '/usr/bin/hoppy'"));
        assert!(moved.contains("[mcp_servers.github]\ncommand = \"gh\""));
        let back = toml_uninstall(&moved).unwrap();
        assert_eq!(back.trim_end(), text.trim_end(), "only ours removed");
        assert!(toml_uninstall(&back).is_none());
        // Sub-tables (env) go with it; a foreign "hoppy" and other forms are left alone.
        let with_env = format!("{once}\n[mcp_servers.hoppy.env]\nA = \"1\"\n\n[other]\nx = 1\n");
        let back = toml_uninstall(&with_env).unwrap();
        assert!(
            !back.contains("hoppy") && back.contains("[other]\nx = 1"),
            "{back}"
        );
        let foreign = "[mcp_servers.hoppy]\ncommand = \"npx\"\nargs = [\"hoppy-mcp\"]\n";
        assert!(toml_install(foreign, h).is_err());
        assert!(toml_uninstall(foreign).is_none());
        assert!(toml_install("[mcp_servers]\nhoppy = { command = \"x\" }\n", h).is_err());
        assert_eq!(toml_string("/a'b\"c"), "\"/a'b\\\"c\"");
    }

    #[test]
    fn detection_by_folder_or_program() {
        let tmp = tempfile::tempdir().unwrap();
        let at = Places::under(tmp.path());
        let none = detect_in(&at, &|_| false);
        assert!(none.is_empty(), "{none:?}");
        fs::create_dir_all(tmp.path().join(".cursor")).unwrap();
        fs::create_dir_all(tmp.path().join(".codex")).unwrap();
        let found: Vec<Client> = detect_in(&at, &|names| names.contains(&"gemini"))
            .into_iter()
            .map(|d| d.client)
            .collect();
        assert_eq!(found, [Client::Cursor, Client::Codex, Client::Gemini]);
        install_file(
            Client::Cursor,
            &Client::Cursor.config_file(&at).unwrap(),
            &hoppy(),
        )
        .unwrap();
        let d = detect_in(&at, &|_| false);
        assert!(d.iter().any(|d| d.client == Client::Cursor && d.has_hoppy));
        assert!(d.iter().any(|d| d.client == Client::Codex && !d.has_hoppy));
    }

    #[test]
    fn snippets_and_lines() {
        let g = generic_config(Path::new("/usr/bin/hoppy"));
        let v: serde_json::Value = serde_json::from_str(&g).unwrap();
        assert_eq!(v["mcpServers"]["hoppy"]["command"], "/usr/bin/hoppy");
        assert!(
            manual_snippet(Client::Codex, Path::new("/usr/bin/hoppy"))
                .starts_with("[mcp_servers.hoppy]")
        );
        let o = Outcome {
            client: Client::Cursor,
            result: Ok(Change::Added),
            place: "/h/.cursor/mcp.json".into(),
        };
        assert_eq!(o.line(), "✓ Cursor: added (/h/.cursor/mcp.json)");
        assert!(pick_clients(&["emacs".into()], false).is_err());
        assert_eq!(
            pick_clients(&["cursor".into(), "vscode".into(), "cursor".into()], false).unwrap(),
            [Client::Cursor, Client::VsCode]
        );
    }
}
