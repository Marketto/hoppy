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
//! (Windows). Edits are safe: other servers and keys stay (and keep their order, numbers
//! their text); a file that is not plain JSON (comments) or where the key holds something
//! else is refused with the snippet to paste; Codex's TOML goes through `toml_edit`
//! (comments and layout kept, odd forms refused, the result parsed again); an entry called
//! `hoppy` that is not ours (command `hoppy`/`hoppy.exe`, args `["mcp"]`; Claude Code: `claude
//! mcp get`) is never replaced or removed; the original file is copied once to
//! `<file>.bak-hoppy`; a symlink is followed (the real file replaced, the link kept); the new
//! file is created private next to the real one, given its permissions and renamed over it;
//! nothing is written when nothing changes.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;
use toml_edit::{DocumentMut, Item, Table};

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
    /// An entry called `hoppy` that is not Hoppy's: left alone.
    NotOurs,
}

/// The words of [`Outcome::line_with`]: [`OUTCOME_WORDS_EN`] for the CLI (English, like all
/// its output); the tray's are in `gui::strings` (Italian + English).
#[derive(Debug)]
pub struct OutcomeWords {
    pub added: &'static str,
    pub updated: &'static str,
    pub unchanged: &'static str,
    pub removed: &'static str,
    pub absent: &'static str,
    pub not_ours: &'static str,
}

pub const OUTCOME_WORDS_EN: OutcomeWords = OutcomeWords {
    added: "added",
    updated: "updated",
    unchanged: "already set up",
    removed: "removed",
    absent: "nothing to remove",
    not_ours: "its \"hoppy\" entry is not Hoppy's: left alone",
};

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
    /// One line in English (the CLI): `✓ Cursor: added (/home/me/.cursor/mcp.json)`.
    pub fn line(&self) -> String {
        self.line_with(&OUTCOME_WORDS_EN)
    }

    /// One line with `w`'s words (the tray: its language). Error details stay as they are.
    pub fn line_with(&self, w: &OutcomeWords) -> String {
        let name = self.client.label();
        match &self.result {
            Ok(c) => {
                let (mark, word) = match c {
                    Change::Added => ("✓", w.added),
                    Change::Updated => ("✓", w.updated),
                    Change::Unchanged => ("=", w.unchanged),
                    Change::Removed => ("✓", w.removed),
                    Change::Absent => ("=", w.absent),
                    Change::NotOurs => ("!", w.not_ours),
                };
                if self.place.is_empty() {
                    format!("{mark} {name}: {word}")
                } else {
                    format!("{mark} {name}: {word} ({})", self.place)
                }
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
    let args_ok = matches!(entry.get("args"), Some(OJson::Arr(a)) if a.len() == 1 && a[0].as_str() == Some("mcp"));
    command_is_hoppy(cmd) && args_ok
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
        Format::CodexToml => matches!(toml_state(&toml_doc(&text)?).0, TomlEntry::Ours { .. }),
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

/// `command` runs Hoppy's CLI: its file name is `hoppy` or `hoppy.exe` (any folder, any case).
fn command_is_hoppy(cmd: &str) -> bool {
    let file = cmd.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
    file == "hoppy" || file == "hoppy.exe"
}

/// A Codex server entry (table or inline table) that is ours: Hoppy's CLI with `args =
/// ["mcp"]` (the same rule as [`is_ours_json`]).
fn toml_is_ours(t: &dyn toml_edit::TableLike) -> bool {
    let cmd = t.get("command").and_then(Item::as_str).unwrap_or("");
    let args_ok = t.get("args").and_then(Item::as_array).is_some_and(|a| {
        a.len() == 1 && a.get(0).and_then(toml_edit::Value::as_str) == Some("mcp")
    });
    command_is_hoppy(cmd) && args_ok
}

/// What `mcp_servers.hoppy` is in a Codex `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TomlEntry {
    Missing,
    /// Ours; `table`: written as a `[mcp_servers.hoppy]` table (else inline or dotted keys).
    Ours {
        table: bool,
    },
    /// Another server called `hoppy`: never changed.
    Foreign,
}

/// Where Hoppy stands in a parsed Codex config; `editable`: `mcp_servers` is missing or a
/// `[mcp_servers…]` table (not `mcp_servers = {…}` or root dotted keys), so a
/// `[mcp_servers.hoppy]` table can be added or removed without rewriting the user's form.
fn toml_state(doc: &DocumentMut) -> (TomlEntry, bool) {
    let Some(servers) = doc.get("mcp_servers") else {
        return (TomlEntry::Missing, true);
    };
    let editable = matches!(servers, Item::Table(t) if !t.is_dotted());
    let entry = match servers.as_table_like().and_then(|s| s.get(SERVER_NAME)) {
        None => TomlEntry::Missing,
        Some(item) => match item.as_table_like() {
            Some(t) if toml_is_ours(t) => TomlEntry::Ours {
                table: matches!(item, Item::Table(t) if !t.is_dotted()),
            },
            _ => TomlEntry::Foreign,
        },
    };
    (entry, editable)
}

fn toml_doc(text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|e| anyhow::anyhow!("it is not valid TOML: {}", e.to_string().trim()))
}

/// The command of our `[mcp_servers.hoppy]` (`None`: not there or not ours).
fn toml_command(doc: &DocumentMut) -> Option<String> {
    doc.get("mcp_servers")?
        .as_table_like()?
        .get(SERVER_NAME)?
        .as_table_like()
        .filter(|t| toml_is_ours(*t))?
        .get("command")?
        .as_str()
        .map(str::to_owned)
}

/// The highest header position in `t` (new tables go after it).
fn toml_last_position(t: &Table) -> isize {
    let mut max = t.position().unwrap_or(0);
    for (_, item) in t.iter() {
        match item {
            Item::Table(sub) => max = max.max(toml_last_position(sub)),
            Item::ArrayOfTables(a) => {
                for sub in a.iter() {
                    max = max.max(toml_last_position(sub));
                }
            }
            _ => {}
        }
    }
    max
}

const TOML_BY_HAND: &str =
    "\"mcp_servers\" is not written as [mcp_servers.NAME] tables: edit it by hand";

/// New `config.toml` text with our table (or `None`: already there). Edited with
/// `toml_edit`: comments, order and formatting of everything else stay; anything unexpected
/// (invalid TOML, `mcp_servers` inline or dotted, our entry inline, a foreign `hoppy`) is
/// refused; the result is parsed again and refused unless it has exactly our entry.
pub fn toml_install(text: &str, hoppy: &Path) -> Result<Option<(String, Change)>> {
    let mut doc = toml_doc(text)?;
    let want = hoppy.to_string_lossy().into_owned();
    // Our table as written by the snippet (a literal string keeps Windows paths readable).
    let block = toml_doc(&toml_block(hoppy))?;
    let ours = block
        .get("mcp_servers")
        .and_then(|s| s.get(SERVER_NAME))
        .and_then(Item::as_table)
        .context("internal: the snippet has no table")?;
    let (entry, editable) = toml_state(&doc);
    if !editable {
        bail!("{TOML_BY_HAND}");
    }
    let change = match entry {
        TomlEntry::Foreign => bail!(
            "it already has a different MCP server called \"{SERVER_NAME}\": rename or remove it first"
        ),
        TomlEntry::Ours { table: false } => {
            bail!("it sets \"{SERVER_NAME}\" in another form: edit it by hand")
        }
        TomlEntry::Ours { table: true } => {
            if toml_command(&doc).as_deref() == Some(want.as_str()) {
                return Ok(None);
            }
            let command = ours
                .get("command")
                .cloned()
                .context("internal: no command")?;
            let t = doc["mcp_servers"][SERVER_NAME]
                .as_table_mut()
                .context("internal: not a table")?;
            // Same key, same place: other keys and sub-tables (env…) stay.
            t.insert("command", command);
            Change::Updated
        }
        TomlEntry::Missing => {
            let position = toml_last_position(doc.as_table()) + 1;
            let mut table = ours.clone();
            table.set_position(Some(position));
            if !text.trim().is_empty() {
                table.decor_mut().set_prefix("\n");
            }
            let servers = doc
                .entry("mcp_servers")
                .or_insert_with(|| {
                    let mut t = Table::new();
                    t.set_implicit(true);
                    Item::Table(t)
                })
                .as_table_mut()
                .context("internal: not a table")?;
            servers.insert(SERVER_NAME, Item::Table(table));
            Change::Added
        }
    };
    let out = doc.to_string();
    let check = toml_doc(&out).context("the edited file would not be valid TOML")?;
    if toml_command(&check).as_deref() != Some(want.as_str()) {
        bail!("the edited file would not have Hoppy's entry: edit it by hand");
    }
    Ok(Some((out, change)))
}

/// New `config.toml` text without our entry (or `None`: not there, or not ours, which is
/// never touched). Refused (`Err`) when ours sits in a form it cannot remove cleanly.
pub fn toml_uninstall(text: &str) -> Result<Option<String>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut doc = toml_doc(text)?;
    match toml_state(&doc) {
        (TomlEntry::Ours { .. }, true) => {}
        (TomlEntry::Ours { .. }, false) => bail!("{TOML_BY_HAND}"),
        _ => return Ok(None),
    }
    doc["mcp_servers"]
        .as_table_mut()
        .context("internal: not a table")?
        .remove(SERVER_NAME);
    let out = doc.to_string();
    let check = toml_doc(&out).context("the edited file would not be valid TOML")?;
    if toml_state(&check).0 != TomlEntry::Missing {
        bail!("Hoppy's entry could not be removed: edit it by hand");
    }
    Ok(Some(out))
}

/// The file `file` stands for: a symlink (dotfile managers such as stow or chezmoi) is
/// followed, so the real file is replaced and the link stays.
fn resolve_target(file: &Path) -> Result<PathBuf> {
    match fs::canonicalize(file) {
        Ok(real) => Ok(real),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if fs::symlink_metadata(file).is_ok() {
                bail!(
                    "{} is a link to a file that does not exist: fix the link first",
                    file.display()
                );
            }
            Ok(file.to_path_buf())
        }
        Err(e) => Err(e).with_context(|| format!("resolving {}", file.display())),
    }
}

/// A new file only this user can read until its final permissions are set (unix: created
/// with `mode`, never with the umask's default; the caller then sets the exact mode).
fn create_private(path: &Path, mode: u32) -> std::io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    o.open(path)
}

/// Replaces `file` with `text`: one backup of the original (`<file>.bak-hoppy`, never
/// overwritten); a symlinked `file` is followed (the real file is replaced, the link kept);
/// a temp file next to the real file, created private (unix: the original's mode, else
/// 0600) and given the original's permissions, then renamed over it.
pub fn write_safely(file: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let target = resolve_target(file)?;
    let dir = target.parent().context("no folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let old = fs::metadata(&target).ok();
    if old.is_some() {
        let mut bak = file.as_os_str().to_owned();
        bak.push(".bak-hoppy");
        let bak = PathBuf::from(bak);
        if fs::symlink_metadata(&bak).is_err() {
            fs::copy(&target, &bak).with_context(|| format!("backing up to {}", bak.display()))?;
        }
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        old.as_ref()
            .map_or(0o600, |m| m.permissions().mode() & 0o7777)
    };
    #[cfg(not(unix))]
    let mode = 0;
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".{name}.hoppy-{}-{}.tmp",
        std::process::id(),
        &hoppy_core::protocol::new_token()[..8]
    ));
    let written = create_private(&tmp, mode)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| match &old {
            // The exact mode (the umask may have taken bits off at creation).
            Some(m) => fs::set_permissions(&tmp, m.permissions()),
            None => Ok(()),
        })
        .and_then(|()| fs::rename(&tmp, &target));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", target.display()));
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
        Format::CodexToml => toml_uninstall(&text)?,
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
        Some(claude) => claude_code_remove(&claude, &command),
    };
    let _ = hoppy;
    let place = match result {
        Ok(Change::NotOurs) => format!("claude mcp get {SERVER_NAME}"),
        _ => command,
    };
    Outcome {
        client,
        result,
        place,
    }
}

/// `claude mcp get hoppy` first: removes the entry only when it is Hoppy's.
fn claude_code_remove(claude: &Path, command: &str) -> Result<Change, String> {
    match super::claude_entry(claude) {
        Ok(None) => return Ok(Change::Absent),
        Ok(Some(ClaudeEntry::Ours)) => {}
        Ok(Some(ClaudeEntry::NotOurs(_))) => return Ok(Change::NotOurs),
        Ok(Some(ClaudeEntry::Unknown)) => {
            return Err(format!(
                "could not tell whether Claude Code's \"{SERVER_NAME}\" entry is Hoppy's \
                 (`claude mcp get {SERVER_NAME}`): if it is, run `{command}`"
            ));
        }
        Err(e) => return Err(format!("{e:#}")),
    }
    let args: Vec<std::ffi::OsString> = ["mcp", "remove", "--scope", "user", SERVER_NAME]
        .into_iter()
        .map(Into::into)
        .collect();
    match super::run_claude(claude, &args) {
        Ok((true, _)) => Ok(Change::Removed),
        Ok((false, text)) if text.to_lowercase().contains("not found") => Ok(Change::Absent),
        Ok((false, text)) => Err(format!("`{command}` failed: {text}")),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// What `claude mcp get hoppy` says about the entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeEntry {
    /// User scope, stdio, Hoppy's CLI with the single argument `mcp`.
    Ours,
    /// Something else (the reason, for logs): never removed or replaced.
    NotOurs(String),
    /// The output could not be read (a newer `claude`?): nothing is changed.
    Unknown,
}

/// Reads the text of a successful `claude mcp get hoppy` (`Scope:`, `Type:`, `Command:`,
/// `Args:` lines).
pub fn parse_claude_get(text: &str) -> ClaudeEntry {
    let field = |name: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.trim().split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_owned())
        })
    };
    if let Some(scope) = field("Scope")
        && !scope.to_lowercase().contains("user")
    {
        return ClaudeEntry::NotOurs(format!("scope {scope}"));
    }
    if let Some(kind) = field("Type")
        && !kind.eq_ignore_ascii_case("stdio")
    {
        return ClaudeEntry::NotOurs(format!("type {kind}"));
    }
    let Some(cmd) = field("Command") else {
        return ClaudeEntry::Unknown;
    };
    let args = field("Args").unwrap_or_default();
    if command_is_hoppy(&cmd) && args == "mcp" {
        ClaudeEntry::Ours
    } else {
        ClaudeEntry::NotOurs(format!("command {cmd} {args}"))
    }
}

/// The plan of a bare `hoppy mcp --install` (shown before asking): one line per client with
/// the file it changes.
pub fn install_plan(clients: &[Client]) -> String {
    let at = Places::current().ok();
    clients
        .iter()
        .map(|&c| {
            let place = match (c, at.as_ref().and_then(|a| c.config_file(a))) {
                (Client::ClaudeCode, _) => format!("claude mcp add --scope user {SERVER_NAME}"),
                (_, Some(f)) => f.display().to_string(),
                (_, None) => "?".to_owned(),
            };
            format!("  {} ({}): {place}", c.label(), c.id())
        })
        .collect::<Vec<_>>()
        .join("\n")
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
        assert!(once.starts_with(text), "{once}");
        assert!(once.ends_with("\n[mcp_servers.hoppy]\ncommand = 'C:\\Program Files\\Hoppy\\hoppy.exe'\nargs = [\"mcp\"]\n"), "{once}");
        assert!(toml_install(&once, h).unwrap().is_none(), "idempotent");
        let (moved, change) = toml_install(&once, Path::new("/usr/bin/hoppy"))
            .unwrap()
            .unwrap();
        assert_eq!(change, Change::Updated);
        assert_eq!(moved.matches("[mcp_servers.hoppy]").count(), 1);
        assert!(moved.contains("command = '/usr/bin/hoppy'"), "{moved}");
        assert!(moved.contains("[mcp_servers.github]\ncommand = \"gh\""));
        let back = toml_uninstall(&moved).unwrap().unwrap();
        assert_eq!(back.trim_end(), text.trim_end(), "only ours removed");
        assert!(toml_uninstall(&back).unwrap().is_none());
        // Our sub-tables (env) go with it; what follows stays.
        let with_env =
            format!("{once}\n[mcp_servers.hoppy.env]\nA = \"1\"\n\n# keep me\n[other]\nx = 1\n");
        let back = toml_uninstall(&with_env).unwrap().unwrap();
        assert!(
            !back.contains("hoppy") && back.contains("# keep me\n[other]\nx = 1"),
            "{back}"
        );
        // An update keeps our other keys and sub-tables.
        let (moved, _) = toml_install(&with_env, Path::new("/usr/bin/hoppy"))
            .unwrap()
            .unwrap();
        assert!(
            moved.contains("[mcp_servers.hoppy.env]\nA = \"1\"") && moved.contains("# keep me"),
            "{moved}"
        );
        assert_eq!(toml_string("/a'b\"c"), "\"/a'b\\\"c\"");
    }

    #[test]
    fn codex_toml_forms() {
        let h = Path::new("/usr/bin/hoppy");
        // `[mcp_servers]` with a comment, quoted keys: found as the same table.
        for text in [
            "[mcp_servers] # my servers\n\n[mcp_servers.github]\ncommand = \"gh\"\n",
            "[\"mcp_servers\"]\n[\"mcp_servers\".github]\ncommand = \"gh\"\n",
            "[mcp_servers]\ngithub = { command = \"gh\" }\n",
        ] {
            let (out, _) = toml_install(text, h).unwrap().unwrap();
            assert!(out.starts_with(text), "{out}");
            let doc: DocumentMut = out.parse().unwrap();
            assert_eq!(
                doc["mcp_servers"]["hoppy"]["command"].as_str(),
                Some("/usr/bin/hoppy")
            );
            assert!(doc["mcp_servers"]["github"].is_table_like());
            assert!(toml_install(&out, h).unwrap().is_none(), "{out}");
            assert_eq!(toml_uninstall(&out).unwrap().unwrap(), text);
        }
        // Ours, quoted header: recognised (no duplicate table), updated in place.
        let quoted =
            "[\"mcp_servers\".'hoppy'] # Hoppy\ncommand = \"/old/hoppy\"\nargs = [\"mcp\"]\n";
        let (out, change) = toml_install(quoted, h).unwrap().unwrap();
        assert_eq!(change, Change::Updated);
        assert!(
            out.starts_with("[\"mcp_servers\".'hoppy'] # Hoppy\n"),
            "{out}"
        );
        assert!(toml_uninstall(&out).unwrap().unwrap().trim().is_empty());
        // Ours inline: install refuses (no second table), uninstall removes the key only.
        let inline = "[mcp_servers]\n# servers\ngithub = { command = \"gh\" }\nhoppy = { command = \"/usr/bin/hoppy\", args = [\"mcp\"] }\n";
        assert!(toml_install(inline, h).is_err());
        let back = toml_uninstall(inline).unwrap().unwrap();
        assert_eq!(
            back,
            "[mcp_servers]\n# servers\ngithub = { command = \"gh\" }\n"
        );
        // `mcp_servers` inline or as root dotted keys: refused, never rewritten.
        for odd in [
            "mcp_servers = { hoppy = { command = \"/usr/bin/hoppy\", args = [\"mcp\"] } }\n",
            "mcp_servers = { github = { command = \"gh\" } }\n",
            "mcp_servers.hoppy.command = \"/usr/bin/hoppy\"\nmcp_servers.hoppy.args = [\"mcp\"]\n",
        ] {
            assert!(toml_install(odd, h).is_err(), "{odd}");
        }
        assert!(
            toml_uninstall(
                "mcp_servers = { hoppy = { command = \"/usr/bin/hoppy\", args = [\"mcp\"] } }\n"
            )
            .is_err()
        );
        assert!(
            toml_uninstall("mcp_servers = { github = { command = \"gh\" } }\n")
                .unwrap()
                .is_none(),
            "nothing of ours"
        );
        // Invalid TOML: refused.
        assert!(toml_install("[mcp_servers\n", h).is_err());
        assert!(toml_uninstall("x = = 1\n").is_err());
    }

    #[test]
    fn codex_toml_foreign_hoppy_is_never_touched() {
        let h = Path::new("/usr/bin/hoppy");
        for foreign in [
            // Another program.
            "[mcp_servers.hoppy]\ncommand = \"npx\"\nargs = [\"hoppy-mcp\"]\n\n[mcp_servers.hoppy.env]\nTOKEN = \"x\"\n",
            // A program called hoppy, other arguments (rule of is_ours_json).
            "[mcp_servers.hoppy]\ncommand = \"/usr/bin/hoppy\"\nargs = [\"serve\"]\n[mcp_servers.hoppy.env]\nA = \"1\"\n",
            "[mcp_servers.hoppy]\ncommand = \"/usr/bin/hoppy\"\nargs = [\"mcp\", \"--x\"]\n",
            "[mcp_servers.hoppy]\ncommand = \"/usr/bin/hoppy\"\n",
            "[mcp_servers]\nhoppy = { command = \"x\" }\n",
        ] {
            assert!(toml_install(foreign, h).is_err(), "{foreign}");
            assert!(toml_uninstall(foreign).unwrap().is_none(), "{foreign}");
            let doc: DocumentMut = foreign.parse().unwrap();
            assert_eq!(toml_state(&doc).0, TomlEntry::Foreign, "{foreign}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_is_followed_not_replaced() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let dotfiles = tmp.path().join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        let real = dotfiles.join("mcp.json");
        fs::write(&real, r#"{"apiKey": "k", "mcpServers": {}}"#).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let at = Places::under(&tmp.path().join("home"));
        let file = Client::Cursor.config_file(&at).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        // A relative link, as stow makes them.
        symlink("../../dotfiles/mcp.json", &file).unwrap();
        assert_eq!(
            install_file(Client::Cursor, &file, &hoppy()).unwrap(),
            Change::Added
        );
        assert!(
            fs::symlink_metadata(&file)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link stays"
        );
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(
            v["mcpServers"]["hoppy"]["args"],
            json!(["mcp"]),
            "real file edited"
        );
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let names: Vec<String> = fs::read_dir(&dotfiles)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["mcp.json"], "no temp files next to the real one");
        assert!(
            file.with_file_name("mcp.json.bak-hoppy").is_file(),
            "backup by the link"
        );
        assert_eq!(
            uninstall_file(Client::Cursor, &file).unwrap(),
            Change::Removed
        );
        assert!(
            fs::symlink_metadata(&file)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // A dangling link: refused, nothing created.
        let gemini = Client::Gemini.config_file(&at).unwrap();
        fs::create_dir_all(gemini.parent().unwrap()).unwrap();
        symlink(tmp.path().join("missing.json"), &gemini).unwrap();
        assert!(install_file(Client::Gemini, &gemini, &hoppy()).is_err());
        assert!(!tmp.path().join("missing.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn temp_files_are_never_readable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        // Created private whatever the umask: the mode given, never wider.
        let p = tmp.path().join("t");
        create_private(&p, 0o600).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o077, 0);
        assert!(create_private(&p, 0o600).is_err(), "never reuses a file");
        // A new settings file is 0600; an existing one keeps its mode.
        let new = tmp.path().join("new.json");
        write_safely(&new, "{}\n").unwrap();
        assert_eq!(
            fs::metadata(&new).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let shared = tmp.path().join("shared.json");
        fs::write(&shared, "{}").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o644)).unwrap();
        write_safely(&shared, "{\"a\": 1}\n").unwrap();
        assert_eq!(
            fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn claude_code_entry_ownership() {
        let ours = "hoppy:\n  Scope: User config (available in all your projects)\n  Status: ✓ Connected\n  Type: stdio\n  Command: /usr/bin/hoppy\n  Args: mcp\n  Environment:\n\nTo remove this server, run: claude mcp remove \"hoppy\" -s user\n";
        assert_eq!(parse_claude_get(ours), ClaudeEntry::Ours);
        let win = "hoppy:\n  Scope: User config\n  Type: stdio\n  Command: C:\\Program Files\\Hoppy\\hoppy.exe\n  Args: mcp\n";
        assert_eq!(parse_claude_get(win), ClaudeEntry::Ours);
        for other in [
            ours.replace("/usr/bin/hoppy", "npx"),
            ours.replace("Args: mcp", "Args: hoppy-mcp serve"),
            ours.replace("Args: mcp", "Args: mcp --other"),
            ours.replace(
                "User config",
                "Local config (private to you in this project)",
            ),
            "hoppy:\n  Scope: User config\n  Type: http\n  URL: https://example.invalid/mcp\n"
                .to_owned(),
        ] {
            assert!(
                matches!(parse_claude_get(&other), ClaudeEntry::NotOurs(_)),
                "{other}"
            );
        }
        assert_eq!(parse_claude_get("something new"), ClaudeEntry::Unknown);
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
        let it = &crate::gui::IT.ai_words;
        assert_eq!(
            o.line_with(it),
            format!("✓ Cursor: {} (/h/.cursor/mcp.json)", it.added)
        );
        let not_ours = Outcome {
            client: Client::ClaudeCode,
            result: Ok(Change::NotOurs),
            place: String::new(),
        };
        assert!(
            not_ours
                .line()
                .starts_with("! Claude Code: its \"hoppy\" entry is not Hoppy's")
        );
        assert!(pick_clients(&["emacs".into()], false).is_err());
        let plan = install_plan(&[Client::ClaudeCode, Client::Cursor]);
        assert!(
            plan.contains("Claude Code (claude-code): claude mcp add"),
            "{plan}"
        );
        assert!(
            plan.contains("Cursor (cursor): ") && plan.contains("mcp.json"),
            "{plan}"
        );
        assert_eq!(
            pick_clients(&["cursor".into(), "vscode".into(), "cursor".into()], false).unwrap(),
            [Client::Cursor, Client::VsCode]
        );
    }
}
