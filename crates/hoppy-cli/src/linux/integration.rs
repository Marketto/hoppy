//! Per-user desktop integration, written by `hoppy install` and by the tray on its first
//! run of each version (unless the user ran `hoppy uninstall`), removed by
//! `hoppy uninstall`:
//!
//! | What | File |
//! | --- | --- |
//! | Nautilus (Ubuntu Files): right-click → Scripts → "Send with Hoppy" (only without the .deb's nautilus-python extension, which adds a top-level entry) | `~/.local/share/nautilus/scripts/<label>` |
//! | Nemo (Linux Mint, Cinnamon): right-click → "Send with Hoppy" | `~/.local/share/nemo/actions/hoppy.nemo_action` |
//! | Dolphin (KDE Plasma 5 and 6): right-click → "Send with Hoppy" (top level) | `~/.local/share/kio/servicemenus/hoppy.desktop` |
//! | Thunar (XFCE): right-click → Send To → "Hoppy" | `~/.local/share/Thunar/sendto/hoppy.desktop` |
//! | Caja (MATE): right-click → Scripts → "Send with Hoppy" | `~/.config/caja/scripts/<label>` |
//! | PCManFM-Qt (LXQt), PCManFM and other file managers of the FreeDesktop file-manager actions spec: right-click → "Send with Hoppy" | `~/.local/share/file-manager/actions/hoppy.desktop` |
//! | App launcher, "Open with → Hoppy", drop on the dock icon (only without the .deb's) | `~/.local/share/applications/hoppy.desktop` |
//! | Tray at login | `~/.config/autostart/hoppy.desktop` |
//!
//! Autostart is created only by `hoppy install` and the tray's very first run; upgrades
//! refresh it only if it still exists, and never touch one the user disabled
//! (`Hidden=true`, `X-GNOME-Autostart-enabled=false`, `X-MATE-Autostart-enabled=false`).
//!
//! Every file carries `MARKER`; uninstall removes only files that have it, and install
//! never overwrites a file without it (the user's own). Paths go into the files quoted
//! for their format (`exec_arg`, `shell_quote`), never raw. Every entry runs
//! `hoppyw send -- FILES` (absolute paths from `%F`; the scripts get names relative to the
//! folder, hence the `--`), so any file name is a file, never an option.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config;
use crate::update::CURRENT_VERSION;

pub const MARKER: &str = "# Written by Hoppy (hoppy install); removed by hoppy uninstall.";
/// `desktop_integration` after `hoppy uninstall`.
pub const OFF: &str = "off";
/// The Nautilus script's file name is its menu label: one per UI language.
pub const SCRIPT_NAMES: [&str; 2] = ["Invia con Hoppy", "Send with Hoppy"];
/// Installed by the .deb (apps/linux/hoppy.desktop); a per-user copy would shadow it.
pub const SYSTEM_LAUNCHERS: [&str; 2] = [
    "/usr/share/applications/hoppy.desktop",
    "/usr/local/share/applications/hoppy.desktop",
];

/// Base folders (XDG data and config homes).
pub struct Places {
    pub data: PathBuf,
    pub config: PathBuf,
}

impl Places {
    pub fn user() -> Result<Places> {
        Ok(Places {
            data: dirs::data_dir().context("no data folder (XDG_DATA_HOME)")?,
            config: dirs::config_dir().context("no config folder (XDG_CONFIG_HOME)")?,
        })
    }

    fn script(&self, name: &str) -> PathBuf {
        self.data.join("nautilus/scripts").join(name)
    }
    fn caja(&self, name: &str) -> PathBuf {
        self.config.join("caja/scripts").join(name)
    }
    fn nemo(&self) -> PathBuf {
        self.data.join("nemo/actions/hoppy.nemo_action")
    }
    fn dolphin(&self) -> PathBuf {
        self.data.join("kio/servicemenus/hoppy.desktop")
    }
    fn thunar(&self) -> PathBuf {
        self.data.join("Thunar/sendto/hoppy.desktop")
    }
    fn fm_action(&self) -> PathBuf {
        self.data.join("file-manager/actions/hoppy.desktop")
    }
    fn launcher(&self) -> PathBuf {
        self.data.join("applications/hoppy.desktop")
    }
    fn autostart(&self) -> PathBuf {
        self.config.join("autostart/hoppy.desktop")
    }

    /// Every file Hoppy may have written.
    pub fn all(&self) -> Vec<PathBuf> {
        let mut all: Vec<PathBuf> = SCRIPT_NAMES.iter().map(|n| self.script(n)).collect();
        all.extend(SCRIPT_NAMES.iter().map(|n| self.caja(n)));
        all.extend([
            self.nemo(),
            self.dolphin(),
            self.thunar(),
            self.fm_action(),
            self.launcher(),
            self.autostart(),
        ]);
        all
    }
}

/// Where the .deb puts the Nautilus extension (`apps/linux/hoppy-nautilus.py`).
pub const NAUTILUS_EXTENSION: &str = "/usr/share/nautilus-python/extensions/hoppy.py";

/// The .deb's Nautilus extension is in place and nautilus-python (python3-nautilus) is
/// installed to load it: then Files shows "Send with Hoppy" at the top level and the
/// Scripts entry would be a duplicate. `root`: "/" (tests: a fake tree).
pub fn nautilus_extension_active(root: &Path) -> bool {
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    if !at(NAUTILUS_EXTENSION).is_file() {
        return false;
    }
    // libnautilus-python.so in Nautilus' extension folder (3.x: extensions-3.0, 43+:
    // extensions-4), multiarch or not.
    let mut libs = vec![at("/usr/lib/nautilus"), at("/usr/lib64/nautilus")];
    if let Ok(entries) = fs::read_dir(at("/usr/lib")) {
        libs.extend(entries.flatten().map(|e| e.path().join("nautilus")));
    }
    libs.iter().any(|dir| {
        ["extensions-4", "extensions-3.0"]
            .iter()
            .any(|ext| dir.join(ext).join("libnautilus-python.so").is_file())
    })
}

#[derive(Debug)]
pub struct File {
    pub path: PathBuf,
    pub content: String,
    pub executable: bool,
}

fn checked(s: &str) -> Result<&str> {
    if s.chars().any(char::is_control) {
        bail!("the program path contains control characters");
    }
    Ok(s)
}

/// One `Exec=` argument (desktop entry spec): quoted when needed (`"`, `` ` ``, `$`, `\`
/// escaped inside), `%` doubled, then the string-level backslash escape.
pub fn exec_arg(arg: &str) -> Result<String> {
    let arg = checked(arg)?;
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c));
    let mut out = String::new();
    if plain {
        out.push_str(arg);
    } else {
        out.push('"');
        for c in arg.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
    }
    Ok(out.replace('%', "%%").replace('\\', "\\\\"))
}

/// A desktop-entry string value (`TryExec=`): backslashes escaped.
pub fn string_value(s: &str) -> Result<String> {
    Ok(checked(s)?.replace('\\', "\\\\"))
}

/// POSIX shell single quotes.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The app launcher. `managed`: the per-user copy (with `MARKER`); the .deb ships the
/// unmanaged one with `hoppyw` from PATH (apps/linux/hoppy.desktop, kept equal by a test).
pub fn launcher_entry(hoppyw: &str, managed: bool) -> Result<String> {
    let exec = exec_arg(hoppyw)?;
    let try_exec = string_value(hoppyw)?;
    let marker = if managed {
        format!("{MARKER}\n")
    } else {
        String::new()
    };
    Ok(format!(
        "[Desktop Entry]
{marker}Type=Application
Name=Hoppy
GenericName=File sharing
GenericName[it]=Condivisione file
Comment=Send files to nearby devices
Comment[it]=Invia file ai dispositivi vicini
Exec={exec} open -- %F
TryExec={try_exec}
Icon=hoppy
Terminal=false
StartupNotify=false
StartupWMClass={WM_CLASS}
Categories=Network;FileTransfer;
Keywords=send;share;transfer;receive;files;phone;android;iphone;nearby;
Keywords[it]=invia;condividi;trasferisci;ricevi;file;telefono;android;iphone;vicino;
MimeType=application/octet-stream;
X-GNOME-UsesNotifications=true
Actions=send;

[Desktop Action send]
Name=Send files…
Name[it]=Invia file…
Exec={exec} send
"
    ))
}

/// The windows' X11 `WM_CLASS` instance and Wayland `app_id`: GTK takes them from the program
/// name (`hoppyw`), so docks and task managers (GNOME, Plasma, …) match the windows to the
/// launcher through `StartupWMClass` and show Hoppy's icon.
pub const WM_CLASS: &str = "hoppyw";

/// A Scripts-menu script (Nautilus, Caja): they run it in the folder with the selected
/// names as arguments.
fn script_text(raw: &str, manager: &str) -> Result<String> {
    Ok(format!(
        "#!/bin/sh\n{MARKER}\n# {manager} runs this with the selected files as arguments.\n\
         exec {} send -- \"$@\"\n",
        shell_quote(checked(raw)?)
    ))
}

/// Every file to write for `hoppyw` at `hoppyw`. `script_name`: the Scripts label (Nautilus,
/// Caja); `nautilus_script`: false when the Nautilus extension shows the entry instead;
/// `launcher`: also the per-user app launcher (when the .deb's is missing).
pub fn files(
    places: &Places,
    hoppyw: &Path,
    script_name: &str,
    nautilus_script: bool,
    launcher: bool,
) -> Result<Vec<File>> {
    let raw = hoppyw
        .to_str()
        .context("the program path is not valid UTF-8")?;
    let exec = exec_arg(raw)?;
    let try_exec = string_value(raw)?;
    let mut out = Vec::new();
    if nautilus_script {
        out.push(File {
            path: places.script(script_name),
            content: script_text(raw, "Nautilus")?,
            executable: true,
        });
    }
    out.extend([
        File {
            path: places.caja(script_name),
            content: script_text(raw, "Caja")?,
            executable: true,
        },
        File {
            path: places.nemo(),
            content: format!(
                "[Nemo Action]
{MARKER}
Name=Send with Hoppy
Name[it]=Invia con Hoppy
Comment=Send the selected files to a nearby device
Comment[it]=Invia i file selezionati a un dispositivo vicino
Exec={exec} send -- %F
Icon-Name=hoppy
Dependencies={try_exec};
Selection=notnone
Extensions=nodirs;
"
            ),
            executable: false,
        },
        File {
            path: places.dolphin(),
            // KF5 (5.85+) and KF6 read the same file; KF6 ignores X-KDE-ServiceTypes.
            content: format!(
                "[Desktop Entry]
{MARKER}
Type=Service
MimeType=all/allfiles;
X-KDE-ServiceTypes=KonqPopupMenu/Plugin
X-KDE-Priority=TopLevel
X-KDE-StartupNotify=false
TryExec={try_exec}
Actions=hoppySend;

[Desktop Action hoppySend]
Name=Send with Hoppy
Name[it]=Invia con Hoppy
Icon=hoppy
Exec={exec} send -- %F
"
            ),
            // Dolphin (KF 5.85+, KF6) ignores user service menus that are not executable.
            executable: true,
        },
        File {
            path: places.thunar(),
            // Thunar's "Send To" menu: every file type is a subtype of octet-stream (folders
            // are not).
            content: format!(
                "[Desktop Entry]
{MARKER}
Type=Application
Version=1.0
Name=Hoppy
GenericName=Send with Hoppy
GenericName[it]=Invia con Hoppy
Comment=Send the selected files to a nearby device
Comment[it]=Invia i file selezionati a un dispositivo vicino
Icon=hoppy
Exec={exec} send -- %F
TryExec={try_exec}
Terminal=false
NoDisplay=true
MimeType=application/octet-stream;
"
            ),
            executable: false,
        },
        File {
            path: places.fm_action(),
            // FreeDesktop file-manager actions (PCManFM-Qt, PCManFM, caja-actions…). Not on
            // MATE, where the Caja script is the entry (no duplicate with caja-actions).
            content: format!(
                "[Desktop Entry]
{MARKER}
Type=Action
Name=Send with Hoppy
Name[it]=Invia con Hoppy
Tooltip=Send the selected files to a nearby device
Tooltip[it]=Invia i file selezionati a un dispositivo vicino
Icon=hoppy
TryExec={try_exec}
NotShowIn=MATE;
Profiles=files;

[X-Action-Profile files]
Name=Files
MimeTypes=all/allfiles;
SelectionCount=>0
Exec={exec} send -- %F
"
            ),
            executable: false,
        },
        File {
            path: places.autostart(),
            content: format!(
                "[Desktop Entry]
{MARKER}
Type=Application
Name=Hoppy
Comment=Receive files from nearby devices
Comment[it]=Ricevi file dai dispositivi vicini
Exec={exec}
TryExec={try_exec}
Icon=hoppy
Terminal=false
X-GNOME-Autostart-enabled=true
X-GNOME-Autostart-Delay=5
X-KDE-autostart-after=panel
X-LXQt-Need-Tray=true
"
            ),
            executable: false,
        },
    ]);
    if launcher {
        out.push(File {
            path: places.launcher(),
            content: launcher_entry(raw, true)?,
            executable: false,
        });
    }
    Ok(out)
}

/// An autostart entry the user switched off.
pub fn autostart_disabled(text: &str) -> bool {
    text.lines().map(str::trim).any(|l| {
        l == "Hidden=true"
            || l == "X-GNOME-Autostart-enabled=false"
            || l == "X-MATE-Autostart-enabled=false"
    })
}

fn ours(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| t.lines().any(|l| l == MARKER))
}

/// Writes `file` unless a file of the user's (without `MARKER`) is in the way: `Ok(false)`.
fn write_file(file: &File) -> Result<bool> {
    if file.path.symlink_metadata().is_ok() && !ours(&file.path) {
        return Ok(false);
    }
    let dir = file.path.parent().context("no parent folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = file.path.file_name().context("no file name")?;
    let tmp = dir.join(format!(".{}.hoppy-tmp", name.to_string_lossy()));
    let _ = fs::remove_file(&tmp);
    let mode = if file.executable { 0o755 } else { 0o644 };
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    f.write_all(file.content.as_bytes())?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    drop(f);
    fs::rename(&tmp, &file.path).with_context(|| format!("writing {}", file.path.display()))?;
    Ok(true)
}

/// What [`install`] writes besides the fixed files.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    /// The Scripts label (Nautilus, Caja), in the UI language.
    pub script_name: &'a str,
    /// The Nautilus script (false: the .deb's extension shows the entry).
    pub nautilus_script: bool,
    /// The per-user launcher (false: the .deb's is there).
    pub launcher: bool,
    /// Create the autostart entry (false on upgrades: refresh an existing one only).
    pub create_autostart: bool,
}

/// Writes the files; returns (written, skipped: the user's own or a disabled autostart).
pub fn install(
    places: &Places,
    hoppyw: &Path,
    o: &Options<'_>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (script_name, launcher, create_autostart) = (o.script_name, o.launcher, o.create_autostart);
    let files = files(places, hoppyw, script_name, o.nautilus_script, launcher)?;
    // The other language's scripts, a Nautilus script the extension replaces, and a
    // launcher we no longer need (the .deb has one).
    for stale in SCRIPT_NAMES.iter().filter(|n| **n != script_name) {
        remove_ours(&places.script(stale));
        remove_ours(&places.caja(stale));
    }
    if !o.nautilus_script {
        remove_ours(&places.script(script_name));
    }
    if !launcher {
        remove_ours(&places.launcher());
    }
    let (mut written, mut skipped) = (Vec::new(), Vec::new());
    for file in &files {
        if file.path == places.autostart() {
            match fs::read_to_string(&file.path) {
                Ok(text) if autostart_disabled(&text) => {
                    skipped.push(file.path.clone());
                    continue;
                }
                Err(_) if !create_autostart => continue,
                _ => {}
            }
        }
        if write_file(file)? {
            written.push(file.path.clone());
        } else {
            skipped.push(file.path.clone());
        }
    }
    Ok((written, skipped))
}

fn remove_ours(path: &Path) -> bool {
    ours(path) && fs::remove_file(path).is_ok()
}

/// Removes every file Hoppy wrote; returns them.
pub fn uninstall(places: &Places) -> Vec<PathBuf> {
    places
        .all()
        .into_iter()
        .filter(|p| remove_ours(p))
        .collect()
}

/// `hoppyw` next to the running program (`hoppy` or `hoppyw` itself).
pub fn hoppyw_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find the running program")?;
    if exe.file_name().is_some_and(|n| n == "hoppyw") {
        return Ok(exe);
    }
    let gui = exe.with_file_name("hoppyw");
    if !gui.is_file() {
        bail!(
            "{} not found: Hoppy's desktop app (hoppyw) must sit next to hoppy",
            gui.display()
        );
    }
    Ok(gui)
}

fn system_launcher() -> bool {
    SYSTEM_LAUNCHERS.iter().any(|p| Path::new(p).is_file())
}

/// Installs for the current user (the label in the UI language); returns what was written
/// and what was left alone. `create_autostart`: see [`install`].
pub fn install_for_user(create_autostart: bool) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let places = Places::user()?;
    let script = if super::ui_is_italian() {
        SCRIPT_NAMES[0]
    } else {
        SCRIPT_NAMES[1]
    };
    let options = Options {
        script_name: script,
        nautilus_script: !nautilus_extension_active(Path::new("/")),
        launcher: !system_launcher(),
        create_autostart,
    };
    let result = install(&places, &hoppyw_path()?, &options)?;
    refresh_mime_cache(&places);
    Ok(result)
}

/// Removes the integration for the current user; returns the removed files.
pub fn uninstall_for_user() -> Result<Vec<PathBuf>> {
    let places = Places::user()?;
    let removed = uninstall(&places);
    refresh_mime_cache(&places);
    Ok(removed)
}

/// Re-reads the per-user launchers' MimeType ("Open with → Hoppy"); best effort.
fn refresh_mime_cache(places: &Places) {
    let apps = places.data.join("applications");
    if let (true, Some(update_db)) = (apps.is_dir(), super::which("update-desktop-database")) {
        let _ = std::process::Command::new(update_db)
            .arg("-q")
            .arg(apps)
            .status();
    }
}

/// Tray start: (re)writes the integration once per version unless the user turned it
/// off with `hoppy uninstall`. Returns the updated settings.
pub fn first_run() -> Result<config::Identity> {
    let identity = config::load_or_create()?;
    // python3-nautilus may have been installed since: drop the duplicate Scripts entry.
    if nautilus_extension_active(Path::new("/"))
        && let Ok(places) = Places::user()
    {
        for name in SCRIPT_NAMES {
            if remove_ours(&places.script(name)) {
                crate::diag::log("integration: Nautilus extension active, script removed");
            }
        }
    }
    if identity.desktop_integration == CURRENT_VERSION || identity.desktop_integration == OFF {
        return Ok(identity);
    }
    // Autostart only on the very first run; after that it is the user's to remove.
    let first = identity.desktop_integration.is_empty();
    let (written, skipped) = install_for_user(first)?;
    crate::diag::log(format!(
        "integration: {} file(s) written, {} left alone (not ours)",
        written.len(),
        skipped.len()
    ));
    config::set_desktop_integration(CURRENT_VERSION)
}

/// Shape check of a desktop-entry-style file (`.desktop`, `.nemo_action`, service menu,
/// file-manager action), in the spirit of `desktop-file-validate` (which tests also run when
/// it is installed): groups first, `Key=Value` lines with valid keys, no key twice in a
/// group, Exec field codes from the spec only. `Err` names the first problem.
pub fn check_entry(text: &str) -> Result<(), String> {
    let mut group: Option<&str> = None;
    let mut keys = std::collections::HashSet::new();
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if name.is_empty() || name.contains(['[', ']']) || name.chars().any(char::is_control) {
                return Err(format!("line {n}: bad group header"));
            }
            group = Some(name);
            keys.clear();
            continue;
        }
        if group.is_none() {
            return Err(format!("line {n}: before the first group"));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or(format!("line {n}: not Key=Value"))?;
        let (base, locale) = match key.split_once('[') {
            Some((b, l)) => (
                b,
                Some(l.strip_suffix(']').ok_or(format!("line {n}: bad locale"))?),
            ),
            None => (key, None),
        };
        if base.is_empty() || !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!("line {n}: bad key {key:?}"));
        }
        if locale.is_some_and(|l| {
            l.is_empty()
                || !l
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_@.".contains(c))
        }) {
            return Err(format!("line {n}: bad locale in {key:?}"));
        }
        if !keys.insert(key.to_owned()) {
            return Err(format!("line {n}: {key} twice"));
        }
        if base == "Exec" {
            let mut chars = value.chars();
            while let Some(c) = chars.next() {
                if c == '%'
                    && !matches!(
                        chars.next(),
                        Some('f' | 'F' | 'u' | 'U' | 'i' | 'c' | 'k' | '%')
                    )
                {
                    return Err(format!("line {n}: bad field code in Exec"));
                }
            }
        }
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(format!("line {n}: control character"));
        }
    }
    group.map(|_| ()).ok_or("no group".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(root: &Path) -> Places {
        Places {
            data: root.join("data"),
            config: root.join("config"),
        }
    }

    fn opts(script_name: &str, launcher: bool, create_autostart: bool) -> Options<'_> {
        Options {
            script_name,
            nautilus_script: true,
            launcher,
            create_autostart,
        }
    }

    #[test]
    fn exec_arguments_are_quoted() {
        assert_eq!(exec_arg("/usr/bin/hoppyw").unwrap(), "/usr/bin/hoppyw");
        assert_eq!(
            exec_arg("/home/a b/hoppyw").unwrap(),
            "\"/home/a b/hoppyw\""
        );
        assert_eq!(
            exec_arg(r#"/x/$HOME"`100%\y"#).unwrap(),
            r#""/x/\\$HOME\\"\\`100%%\\\\y""#
        );
        assert!(exec_arg("/x\ny").is_err());
        assert_eq!(shell_quote("/it's/hoppyw"), r"'/it'\''s/hoppyw'");
        assert_eq!(string_value(r"C:\x").unwrap(), r"C:\\x");
    }

    #[test]
    fn deb_launcher_matches_the_generator() {
        let shipped = include_str!("../../../../apps/linux/hoppy.desktop");
        assert_eq!(shipped, launcher_entry("hoppyw", false).unwrap());
    }

    #[test]
    fn autostart_is_created_once_and_respects_the_user() {
        let tmp = tempfile::tempdir().unwrap();
        let p = places(tmp.path());
        let exe = Path::new("/usr/bin/hoppyw");
        let auto = p.config.join("autostart/hoppy.desktop");
        // Upgrade with no autostart: not recreated.
        install(&p, exe, &opts("Send with Hoppy", false, false)).unwrap();
        assert!(!auto.exists());
        install(&p, exe, &opts("Send with Hoppy", false, true)).unwrap();
        assert!(auto.exists());
        let text = fs::read_to_string(&auto).unwrap();
        // Starts on every desktop (no OnlyShowIn/NotShowIn), after LXQt's tray.
        assert!(!text.contains("OnlyShowIn") && !text.contains("NotShowIn"));
        assert!(text.contains("\nX-LXQt-Need-Tray=true\n"));
        // The user turned it off (GNOME rewrites the file keeping our marker).
        let off = text.replace(
            "X-GNOME-Autostart-enabled=true",
            "X-GNOME-Autostart-enabled=false",
        );
        fs::write(&auto, &off).unwrap();
        let (_, skipped) = install(&p, exe, &opts("Send with Hoppy", false, true)).unwrap();
        assert_eq!(skipped, std::slice::from_ref(&auto));
        assert_eq!(fs::read_to_string(&auto).unwrap(), off);
        assert!(autostart_disabled("[Desktop Entry]\n Hidden=true\n"));
        assert!(autostart_disabled("X-MATE-Autostart-enabled=false\n"));
        let nemo = fs::read_to_string(p.data.join("nemo/actions/hoppy.nemo_action")).unwrap();
        assert!(nemo.contains("\nDependencies=/usr/bin/hoppyw;\n"));
    }

    #[test]
    fn install_and_uninstall_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let p = places(tmp.path());
        let exe = Path::new("/opt/My Apps/hoppyw");
        let (written, skipped) = install(&p, exe, &opts("Invia con Hoppy", true, true)).unwrap();
        assert_eq!(written.len(), 8);
        assert!(skipped.is_empty());
        let script = p.data.join("nautilus/scripts/Invia con Hoppy");
        let text = fs::read_to_string(&script).unwrap();
        assert!(text.ends_with("exec '/opt/My Apps/hoppyw' send -- \"$@\"\n"));
        let caja = p.config.join("caja/scripts/Invia con Hoppy");
        assert!(
            fs::read_to_string(&caja)
                .unwrap()
                .ends_with("send -- \"$@\"\n")
        );
        let mode = |f: &Path| fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&script), 0o755);
        assert_eq!(mode(&caja), 0o755);
        assert_eq!(mode(&p.data.join("kio/servicemenus/hoppy.desktop")), 0o755);
        assert_eq!(mode(&p.config.join("autostart/hoppy.desktop")), 0o644);
        let autostart = fs::read_to_string(p.config.join("autostart/hoppy.desktop")).unwrap();
        assert!(autostart.contains("\nExec=\"/opt/My Apps/hoppyw\"\n"));
        let dolphin = fs::read_to_string(p.data.join("kio/servicemenus/hoppy.desktop")).unwrap();
        assert!(dolphin.contains("\nExec=\"/opt/My Apps/hoppyw\" send -- %F\n"));
        assert!(dolphin.contains("X-KDE-Priority=TopLevel"));
        let thunar = fs::read_to_string(p.data.join("Thunar/sendto/hoppy.desktop")).unwrap();
        assert!(thunar.contains("\nExec=\"/opt/My Apps/hoppyw\" send -- %F\n"));
        let action = fs::read_to_string(p.data.join("file-manager/actions/hoppy.desktop")).unwrap();
        assert!(action.contains("\nNotShowIn=MATE;\n") && action.contains("send -- %F\n"));

        // Switching language replaces the scripts; the .deb's launcher replaces ours; the
        // Nautilus extension replaces the Nautilus script.
        let o = Options {
            nautilus_script: false,
            ..opts("Send with Hoppy", false, false)
        };
        let (written, _) = install(&p, exe, &o).unwrap();
        assert_eq!(written.len(), 6);
        assert!(!script.exists() && !caja.exists());
        assert!(!p.data.join("nautilus/scripts/Send with Hoppy").exists());
        assert!(p.config.join("caja/scripts/Send with Hoppy").exists());
        assert!(!p.data.join("applications/hoppy.desktop").exists());

        // A file of the user's is never touched.
        let mine = p.data.join("nemo/actions/hoppy.nemo_action");
        fs::write(&mine, "[Nemo Action]\nName=mine\n").unwrap();
        let (_, skipped) = install(&p, exe, &o).unwrap();
        assert_eq!(skipped, std::slice::from_ref(&mine));

        let removed = uninstall(&p);
        assert_eq!(removed.len(), 5);
        assert!(mine.exists());
        assert!(p.all().iter().filter(|f| **f != mine).all(|f| !f.exists()));
    }

    #[test]
    fn nautilus_extension_needs_the_file_and_nautilus_python() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(!nautilus_extension_active(root));
        let ext = root.join(NAUTILUS_EXTENSION.trim_start_matches('/'));
        fs::create_dir_all(ext.parent().unwrap()).unwrap();
        fs::write(&ext, "").unwrap();
        assert!(!nautilus_extension_active(root)); // python3-nautilus missing
        let lib = root.join("usr/lib/x86_64-linux-gnu/nautilus/extensions-4");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libnautilus-python.so"), "").unwrap();
        assert!(nautilus_extension_active(root));
    }

    /// Every generated entry is well formed (and passes `desktop-file-validate` where it
    /// applies, when installed).
    #[test]
    fn generated_entries_are_well_formed() {
        let tmp = tempfile::tempdir().unwrap();
        let p = places(tmp.path());
        let exe = Path::new("/opt/it's \"odd\" $dir 100%/hoppyw");
        let files = files(&p, exe, "Send with Hoppy", true, true).unwrap();
        let validator = super::super::which("desktop-file-validate");
        for f in files.iter().filter(|f| !f.content.starts_with("#!")) {
            check_entry(&f.content).unwrap_or_else(|e| panic!("{}: {e}", f.path.display()));
            let is_app = f.content.contains("\nType=Application\n");
            if let (true, Some(v)) = (is_app, &validator) {
                let copy = tmp.path().join("check.desktop");
                fs::write(&copy, &f.content).unwrap();
                let out = std::process::Command::new(v).arg(&copy).output().unwrap();
                let report = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success() && !report.contains("error:"),
                    "{}: {report}",
                    f.path.display()
                );
            }
        }
        check_entry(&launcher_entry("hoppyw", false).unwrap()).unwrap();
        let contract = include_str!("../../../../apps/linux/hoppy.contract");
        check_entry(contract).unwrap();
        assert!(check_entry("Name=x\n").is_err());
        assert!(check_entry("[A]\nName=x\nName=y\n").is_err());
        assert!(check_entry("[A]\nExec=x %z\n").is_err());
        assert!(check_entry("[A]\nbad key=1\n").is_err());
    }
}
