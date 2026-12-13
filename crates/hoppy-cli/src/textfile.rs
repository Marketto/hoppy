//! "Send text": text typed by the user (send window, `hoppy send --text`, the control
//! channel's `send_text`, MCP `send_text`) becomes an ordinary one-file transfer. No wire
//! change: the receiver asks, decrypts, sanitizes and checks the hash exactly as for any file.
//!
//! [`TextFile::create`] validates the text (not empty, at most [`MAX_TEXT_BYTES`] of UTF-8),
//! picks the name the receiver will keep (§4 sanitizer, `.txt` added when there is no
//! extension, a dated default when none is given) and writes the bytes as given (no BOM, line
//! breaks untouched, on Windows too) into a new private folder in the temp directory. The
//! folder goes away when the [`TextFile`] is dropped, so callers keep it alive for the whole
//! send and lose it on success, error or cancel alike.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hoppy_core::sanitize::{is_hidden_char, sanitize_file_name};

/// Largest text accepted, in UTF-8 bytes (1 MiB).
pub const MAX_TEXT_BYTES: usize = 1 << 20;
/// Longest file name accepted from the user before sanitizing (bytes); the sanitizer then
/// cuts to its own limit (spec §4).
pub const MAX_NAME_INPUT: usize = 1024;
/// Prefix of the private folders in the temp directory.
const DIR_PREFIX: &str = "hoppy-text-";
/// Folders of ours older than this (left by a crash or a kill) are removed at the next use.
const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);

/// Why a text cannot be sent.
#[derive(Debug)]
pub enum TextError {
    /// Nothing to send (empty, or only an empty string).
    Empty,
    /// Over [`MAX_TEXT_BYTES`]; the size in bytes.
    TooLarge(usize),
    /// The file name has nothing usable left after the §4 sanitizer ("..", "///"), or is
    /// over [`MAX_NAME_INPUT`].
    BadName,
    /// Writing the temporary copy failed.
    Io(io::Error),
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextError::Empty => f.write_str("the text is empty: nothing to send"),
            TextError::TooLarge(n) => write!(
                f,
                "the text is {} bytes, more than the {} allowed (1 MiB): send it as a file",
                n, MAX_TEXT_BYTES
            ),
            TextError::BadName => {
                f.write_str("that file name cannot be used: choose another (e.g. note.txt)")
            }
            TextError::Io(e) => write!(f, "cannot prepare the text file: {e}"),
        }
    }
}

impl std::error::Error for TextError {}

/// The default name: `nota-YYYY-MM-DD-HHMM.txt` (Italian) / `note-…` (English).
pub fn default_name(italian: bool, stamp: &str) -> String {
    format!("{}-{stamp}.txt", if italian { "nota" } else { "note" })
}

/// [`default_name`] for now, in this computer's language and local time.
pub fn default_name_now() -> String {
    default_name(crate::platform::ui_is_italian(), &stamp_now())
}

/// `YYYY-MM-DD-HHMM` in local time ([`crate::platform::local_stamp`]), else UTC.
pub fn stamp_now() -> String {
    crate::platform::local_stamp().unwrap_or_else(|| utc_stamp(SystemTime::now()))
}

/// `YYYY-MM-DD-HHMM` in UTC (from `diag::utc_stamp`).
fn utc_stamp(t: SystemTime) -> String {
    let full = crate::diag::utc_stamp(t); // "YYYY-MM-DD hh:mm:ss.mmmZ"
    format!("{}-{}{}", &full[..10], &full[11..13], &full[14..16])
}

/// Whether `stamp` is `YYYY-MM-DD-HHMM` (what [`crate::platform::local_stamp`] must give).
pub fn valid_stamp(stamp: &str) -> bool {
    let b = stamp.as_bytes();
    b.len() == 15
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 | 10 => *c == b'-',
            _ => c.is_ascii_digit(),
        })
}

/// The name the receiver will keep for a text called `raw` (`default` when `raw` is blank):
/// hidden characters (bidi overrides…) removed, the §4 sanitizer, `.txt` when there is no
/// extension.
pub fn file_name(raw: &str, default: &str) -> Result<String, TextError> {
    if raw.len() > MAX_NAME_INPUT {
        return Err(TextError::BadName);
    }
    let visible: String = raw.chars().filter(|&c| !is_hidden_char(c)).collect();
    let trimmed = visible.trim();
    let wanted = if trimmed.is_empty() { default } else { trimmed };
    let name = sanitize_file_name(wanted).ok_or(TextError::BadName)?;
    if has_extension(&name) {
        return Ok(name);
    }
    // Sanitize again: the longer name may need cutting (the cut keeps the extension).
    sanitize_file_name(&format!("{name}.txt")).ok_or(TextError::BadName)
}

/// `a.b` has one; `a`, `a.` and `.a` do not (sanitized names never start or end with a dot).
fn has_extension(name: &str) -> bool {
    name.rfind('.')
        .is_some_and(|dot| dot > 0 && dot + 1 < name.len())
}

/// Checks the text: not empty, at most [`MAX_TEXT_BYTES`].
pub fn check_text(text: &str) -> Result<(), TextError> {
    if text.is_empty() {
        Err(TextError::Empty)
    } else if text.len() > MAX_TEXT_BYTES {
        Err(TextError::TooLarge(text.len()))
    } else {
        Ok(())
    }
}

/// A text written to a private temporary folder, ready to send as one file. Dropping it
/// deletes the folder (best effort: on Windows a file still open by a send that is being
/// torn down stays, and is removed by a later [`TextFile::create`] once stale).
#[derive(Debug)]
pub struct TextFile {
    dir: PathBuf,
    path: PathBuf,
    name: String,
    len: u64,
}

impl TextFile {
    /// Validates `text` and `name` ([`check_text`], [`file_name`]) and writes the file into
    /// a new folder of the system temp directory.
    pub fn create(name: &str, text: &str, default: &str) -> Result<TextFile, TextError> {
        Self::create_in(&std::env::temp_dir(), name, text, default)
    }

    /// [`Self::create`] under `base` (tests).
    pub fn create_in(
        base: &Path,
        name: &str,
        text: &str,
        default: &str,
    ) -> Result<TextFile, TextError> {
        check_text(text)?;
        let name = file_name(name, default)?;
        let dir = private_dir(base).map_err(TextError::Io)?;
        remove_stale(base, &dir);
        // From here on `file` owns the folder: an error below removes it.
        let mut file = TextFile {
            path: dir.join(&name),
            dir,
            name,
            len: text.len() as u64,
        };
        write_new(&file.path, text.as_bytes()).map_err(TextError::Io)?;
        file.len = fs::metadata(&file.path).map_err(TextError::Io)?.len();
        Ok(file)
    }

    /// The file to send.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Its name (already sanitized: the receiver keeps it unless it clashes).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Size in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Never true (an empty text is refused); for clippy's `len_without_is_empty`.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for TextFile {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.dir) {
            crate::diag::log(format!(
                "send text: temporary folder not removed ({:?})",
                e.kind()
            ));
        }
    }
}

/// A new folder `hoppy-text-<random>` in `base`, readable only by this user (0700 on Unix;
/// on Windows the per-user `%TEMP%` already is). Never an existing one.
fn private_dir(base: &Path) -> io::Result<PathBuf> {
    let dir = base.join(format!("{DIR_PREFIX}{}", uuid::Uuid::new_v4().simple()));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

/// Writes `bytes` to a file that must not exist yet (0600 on Unix).
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Removes our folders in `base` older than [`STALE_AFTER`] (a crash, or a Windows send torn
/// down with the file still open). Real folders only (a symlink is never followed). On Unix
/// only folders owned by the same user as `mine` (the folder this process just created, so
/// no `libc` call is needed): in a shared `/tmp` another user's `hoppy-text-*` is left alone
/// even when the sticky bit is missing. On Windows `%TEMP%` is per user.
fn remove_stale(base: &Path, mine: &Path) {
    #[cfg(unix)]
    let Ok(my_uid) = fs::symlink_metadata(mine).map(|m| std::os::unix::fs::MetadataExt::uid(&m))
    else {
        return;
    };
    #[cfg(not(unix))]
    let _ = mine;
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(DIR_PREFIX) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::uid(&meta) != my_uid {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if meta.is_dir() && old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEF: &str = "note-2026-12-13-1530.txt";

    #[test]
    fn names_are_what_the_receiver_keeps() {
        let name = |raw: &str| file_name(raw, DEF).unwrap();
        // Blank: the default.
        assert_eq!(name(""), DEF);
        assert_eq!(name("   \t "), DEF);
        // Trimmed; the extension kept; .txt added when missing.
        assert_eq!(name("  lista spesa.md "), "lista spesa.md");
        assert_eq!(name("appunti"), "appunti.txt");
        assert_eq!(name("v1.2"), "v1.2");
        assert_eq!(name("fine."), "fine.txt");
        assert_eq!(name(".bashrc"), "bashrc.txt");
        // Slashes: only the last part, like the receiver.
        assert_eq!(name("../../etc/passwd"), "passwd.txt");
        assert_eq!(name(r"C:\Users\x\nota.txt"), "nota.txt");
        // Reserved Windows names and forbidden characters.
        assert_eq!(name("CON"), "_CON.txt");
        assert_eq!(name("nul.txt"), "_nul.txt");
        assert_eq!(name("a:b?.txt"), "a_b_.txt");
        // Emoji and accents stay; bidi tricks go.
        assert_eq!(name("🐰 Città"), "🐰 Città.txt");
        assert_eq!(name("evil\u{202E}txt.exe"), "eviltxt.exe");
        // Nothing usable left / absurdly long input.
        assert!(matches!(file_name("..", DEF), Err(TextError::BadName)));
        assert!(matches!(file_name("///", DEF), Err(TextError::BadName)));
        assert!(matches!(
            file_name(&"a".repeat(MAX_NAME_INPUT + 1), DEF),
            Err(TextError::BadName)
        ));
        // Too long: cut to the §4 limit, the extension (added or given) kept.
        let long = name(&"x".repeat(300));
        assert!(long.len() <= hoppy_core::sanitize::MAX_NAME_BYTES, "{long}");
        assert!(long.ends_with(".txt"), "{long}");
        let long = name(&format!("{}.md", "é".repeat(150)));
        assert!(long.ends_with(".md") && long.len() <= 200, "{long}");
        // Every name is a fixed point of the receiver's sanitizer.
        for raw in ["a", "CON", "🐰", "x/y/z.txt", &"n".repeat(500)] {
            let n = name(raw);
            assert_eq!(sanitize_file_name(&n).as_deref(), Some(n.as_str()));
        }
    }

    #[test]
    fn text_limits() {
        assert!(matches!(check_text(""), Err(TextError::Empty)));
        assert!(check_text(" ").is_ok(), "spaces are content");
        assert!(check_text(&"a".repeat(MAX_TEXT_BYTES)).is_ok());
        // The limit is in UTF-8 bytes, not characters.
        let big = "è".repeat(MAX_TEXT_BYTES / 2 + 1);
        assert!(matches!(check_text(&big), Err(TextError::TooLarge(n)) if n == big.len()));
    }

    #[test]
    fn default_names_and_stamps() {
        assert_eq!(
            default_name(true, "2026-12-13-0905"),
            "nota-2026-12-13-0905.txt"
        );
        assert_eq!(
            default_name(false, "2026-12-13-0905"),
            "note-2026-12-13-0905.txt"
        );
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_781_337_900); // 2026-06-13 08:05
        assert_eq!(utc_stamp(t), "2026-06-13-0805");
        assert!(valid_stamp(&utc_stamp(t)));
        assert!(valid_stamp(&stamp_now()));
        assert!(!valid_stamp("2026-06-13 0805"));
        assert!(!valid_stamp("2026-6-13-0805"));
    }

    #[test]
    fn writes_exact_bytes_privately_and_cleans_up() {
        let base = tempfile::tempdir().unwrap();
        let text = "riga 1\r\nriga 2\nfine senza a capo 🐰";
        let f = TextFile::create_in(base.path(), "a/b", text, DEF).unwrap();
        assert_eq!(f.name(), "b.txt");
        assert_eq!(f.path().file_name().unwrap(), "b.txt");
        assert_eq!(f.len(), text.len() as u64);
        // No BOM, line breaks as typed.
        assert_eq!(fs::read(f.path()).unwrap(), text.as_bytes());
        let dir = f.path().parent().unwrap().to_path_buf();
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(DIR_PREFIX)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(f.path()), 0o600);
        }
        // A second text gets its own folder.
        let g = TextFile::create_in(base.path(), "", "x", DEF).unwrap();
        assert_ne!(g.path().parent(), Some(dir.as_path()));
        assert_eq!(g.name(), DEF);
        drop(f);
        assert!(!dir.exists(), "dropped = folder gone");
        drop(g);
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
        // Refused texts leave nothing behind.
        assert!(TextFile::create_in(base.path(), "x", "", DEF).is_err());
        assert!(TextFile::create_in(base.path(), "..", "x", DEF).is_err());
        assert_eq!(fs::read_dir(base.path()).unwrap().count(), 0);
    }

    /// Unix only: opening a folder to set its time needs other flags on Windows.
    #[cfg(unix)]
    #[test]
    fn stale_folders_go_fresh_ones_and_others_stay() {
        let base = tempfile::tempdir().unwrap();
        let old = base.path().join(format!("{DIR_PREFIX}old"));
        let fresh = base.path().join(format!("{DIR_PREFIX}fresh"));
        let other = base.path().join("someone-else");
        for d in [&old, &fresh, &other] {
            fs::create_dir(d).unwrap();
            fs::write(d.join("n.txt"), "x").unwrap();
        }
        let past = SystemTime::now() - STALE_AFTER - Duration::from_secs(60);
        for d in [&old, &other] {
            fs::File::open(d).unwrap().set_modified(past).unwrap();
        }
        // Another user's folder (only testable as root: chown needs it) stays.
        let foreign = base.path().join(format!("{DIR_PREFIX}foreign"));
        fs::create_dir(&foreign).unwrap();
        fs::File::open(&foreign)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let can_chown = std::os::unix::fs::chown(&foreign, Some(54321), None).is_ok();
        remove_stale(base.path(), &fresh);
        assert!(!old.exists());
        assert!(fresh.exists() && other.exists());
        assert_eq!(
            foreign.exists(),
            can_chown,
            "a folder of another user stays"
        );
    }
}
