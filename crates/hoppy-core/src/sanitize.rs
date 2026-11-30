//! Receiver-side file name sanitizing (spec §4). Test cases are shared with the
//! other implementations through `docs/test-vectors.json`.

use std::path::{Path, PathBuf};

/// Windows device names (spec §4 step 7), compared ASCII case-insensitively with the stem.
const RESERVED: [&str; 30] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{B9}",
    "COM\u{B2}",
    "COM\u{B3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{B9}",
    "LPT\u{B2}",
    "LPT\u{B3}",
];
/// Longest sanitized name in UTF-8 bytes (spec §4). With `.hoppy-part` and a clash counter
/// ` (n)` it stays far below the 255-byte (ext4, APFS) and 255-UTF-16-unit (NTFS) limits.
pub const MAX_NAME_BYTES: usize = 200;
/// Longest extension (after the last `.`) in UTF-8 bytes that truncation keeps.
pub const MAX_EXT_BYTES: usize = 20;

/// Returns a safe file name, or `None` if nothing usable is left (offer is invalid).
pub fn sanitize_file_name(raw: &str) -> Option<String> {
    let unified = raw.replace('\\', "/");
    let last = unified.rsplit('/').next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !(('\u{0}'..='\u{1f}').contains(c) || *c == '\u{7f}'))
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if trim(&cleaned).is_empty() {
        return None;
    }
    let name = fit(&cleaned);
    if is_reserved(&name) {
        // The prefix may push the name one byte over: fit again (the stem keeps its `_`).
        return Some(fit(&format!("_{name}")));
    }
    Some(name)
}

fn trim(name: &str) -> &str {
    name.trim_matches(|c| c == ' ' || c == '.')
}

/// Spec §4 steps 4 and 6: trim, truncate to [`MAX_NAME_BYTES`], trim again (a cut can leave
/// a trailing space or dot).
fn fit(name: &str) -> String {
    trim(&truncate(trim(name))).to_string()
}

/// Stem = text before the first `.`, trailing spaces ignored (`CON .txt` opens the device).
fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem))
}

/// Longest prefix of `s` of at most `max` UTF-8 bytes that does not split a code point.
fn prefix_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn truncate(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_string();
    }
    if let Some(dot) = name.rfind('.') {
        let ext = &name[dot..]; // includes the dot
        if dot > 0 && ext.len() - 1 <= MAX_EXT_BYTES {
            let stem = prefix_bytes(&name[..dot], MAX_NAME_BYTES - ext.len());
            return format!("{stem}{ext}");
        }
    }
    prefix_bytes(name, MAX_NAME_BYTES).to_string()
}

/// First path in `dir` named `name`, `name (1).ext`, `name (2).ext`, … that does not exist.
/// Only a hint: another thread may take it before it is used. Code that creates or publishes
/// a file walks [`candidate_paths`] with an exclusive operation instead.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    candidate_paths(dir, name)
        .find(|p| !p.exists())
        .expect("an unused name always exists")
}

/// `dir/name`, `dir/name (1).ext`, `dir/name (2).ext`, … (spec §4 clash rule), endless.
pub fn candidate_paths<'a>(dir: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    std::iter::once(dir.join(name))
        .chain((1u32..).map(move |n| dir.join(format!("{stem} ({n}){ext}"))))
}

/// Characters that must never reach a dialog: controls (Cc), line/paragraph separators,
/// and format characters (Cf) — bidi overrides/isolates/marks can make "gpj.exe" look
/// like "exe.jpg". ZWJ/ZWNJ (U+200C/D) are kept: they only join glyphs (emoji, Indic,
/// Persian) and cannot reorder text.
pub fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Network text (device names, file names) made safe to show: hidden characters removed, trimmed, and cut to
/// `max` characters (ending in "…" when cut). May be empty.
pub fn display_text(raw: &str, max: usize) -> String {
    let clean: String = raw.chars().filter(|&c| !is_hidden_char(c)).collect();
    let clean = clean.trim();
    if clean.chars().count() <= max {
        return clean.to_owned();
    }
    let mut out: String = clean.chars().take(max.saturating_sub(1)).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Vectors {
        sanitize: Vec<Case>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        input: String,
        output: Option<String>,
    }

    #[test]
    fn shared_test_vectors() {
        let raw = include_str!("../../../docs/test-vectors.json");
        let v: Vectors = serde_json::from_str(raw).unwrap();
        assert!(!v.sanitize.is_empty());
        for case in v.sanitize {
            assert_eq!(
                sanitize_file_name(&case.input),
                case.output,
                "input {:?}",
                case.input
            );
        }
    }

    #[test]
    fn long_names_keep_extension() {
        let long = format!("{}.jpeg", "a".repeat(300));
        let out = sanitize_file_name(&long).unwrap();
        assert_eq!(out.len(), 200);
        assert!(out.ends_with(".jpeg"));
    }

    /// Spec §4: the name, its `.hoppy-part` and any clash candidate fit 255 bytes and 255
    /// UTF-16 units, whatever the script.
    #[test]
    fn names_fit_every_filesystem() {
        for unit in ["a", "è", "日", "🐰", "👩\u{200d}💻", "a\u{301}"] {
            for ext in ["", ".txt", ".日本語", ".🐰🐰🐰🐰🐰"] {
                let out = sanitize_file_name(&format!("{}{ext}", unit.repeat(400))).unwrap();
                assert!(out.len() <= MAX_NAME_BYTES, "{out}");
                let worst = format!("{out} (4294967295).hoppy-part");
                assert!(worst.len() <= 255, "{worst}");
                assert!(worst.encode_utf16().count() <= 255, "{worst}");
            }
        }
    }

    #[test]
    fn reserved_after_truncation() {
        // A cut that leaves "CON" + spaces is trimmed to "CON", which is then prefixed.
        let raw = format!("CON{}x", " ".repeat(300));
        assert_eq!(sanitize_file_name(&raw).as_deref(), Some("_CON"));
        // A 200-byte reserved name: the prefix makes it 201 bytes, fit again.
        let raw = format!("CON.{}", "a".repeat(196));
        let out = sanitize_file_name(&raw).unwrap();
        assert_eq!(out.len(), 200);
        assert!(out.starts_with("_CON.a"));
        // Dotless i must not become I (only ASCII letters are folded).
        assert_eq!(
            sanitize_file_name("con\u{131}n$").as_deref(),
            Some("con\u{131}n$")
        );
    }

    #[test]
    fn unique_path_adds_counter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::write(dir.path().join("a (1).txt"), b"x").unwrap();
        assert_eq!(
            unique_path(dir.path(), "a.txt"),
            dir.path().join("a (2).txt")
        );
        assert_eq!(unique_path(dir.path(), "b"), dir.path().join("b"));
    }
}
