//! JSON that keeps the order of object keys (serde_json's `Value` sorts them) and the exact
//! text of numbers (`12345678901234567890123`, `1.10`, `1e400` stay as written: serde_json
//! would round them through `u64`/`f64`), so editing an AI client's settings file changes
//! only the `hoppy` entry and leaves the rest as the user wrote it. Comments are not JSON:
//! such files are refused, never rewritten.
//!
//! A small parser of its own (strict RFC 8259, nesting at most [`MAX_DEPTH`]) instead of
//! serde_json's `arbitrary_precision` feature: that feature is unified across the whole
//! build and changes how numbers deserialize in internally tagged enums (the send window's
//! IPC `Action`), so it is not an option for one settings editor.

use anyhow::{Result, bail};
use serde_json::Value;

/// Deepest nesting accepted (serde_json's own limit).
pub const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub enum OJson {
    Null,
    Bool(bool),
    /// The number exactly as written (validated JSON number syntax).
    Num(String),
    Str(String),
    Arr(Vec<OJson>),
    /// Keys in file order (duplicates kept as they are).
    Obj(Vec<(String, OJson)>),
}

impl OJson {
    pub fn parse(text: &str) -> Result<Self> {
        let mut p = Parser {
            s: text,
            i: 0,
            depth: 0,
        };
        let v = p.value()?;
        p.ws();
        if p.i != text.len() {
            bail!("unexpected text after the JSON value at byte {}", p.i);
        }
        Ok(v)
    }

    /// The text as serde_json's pretty printer writes it (2 spaces), plus a final newline.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0);
        out.push('\n');
        out
    }

    fn write_pretty(&self, out: &mut String, level: usize) {
        let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n("  ", n));
        match self {
            OJson::Null => out.push_str("null"),
            OJson::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            OJson::Num(n) => out.push_str(n),
            OJson::Str(s) => write_str(out, s),
            OJson::Arr(a) if a.is_empty() => out.push_str("[]"),
            OJson::Obj(m) if m.is_empty() => out.push_str("{}"),
            OJson::Arr(a) => {
                out.push_str("[\n");
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(",\n");
                    }
                    pad(out, level + 1);
                    v.write_pretty(out, level + 1);
                }
                out.push('\n');
                pad(out, level);
                out.push(']');
            }
            OJson::Obj(m) => {
                out.push_str("{\n");
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push_str(",\n");
                    }
                    pad(out, level + 1);
                    write_str(out, k);
                    out.push_str(": ");
                    v.write_pretty(out, level + 1);
                }
                out.push('\n');
                pad(out, level);
                out.push('}');
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&OJson> {
        match self {
            OJson::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The object at `key`, created (empty, last) when missing; `None` if `self` is not an
    /// object or `key` holds something else.
    pub fn object_at(&mut self, key: &str) -> Option<&mut OJson> {
        let OJson::Obj(m) = self else { return None };
        let i = match m.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                m.push((key.to_owned(), OJson::Obj(Vec::new())));
                m.len() - 1
            }
        };
        let v = &mut m[i].1;
        matches!(v, OJson::Obj(_)).then_some(v)
    }

    /// Replaces `key` in place, or adds it last.
    pub fn set(&mut self, key: &str, value: OJson) {
        if let OJson::Obj(m) = self {
            match m.iter_mut().find(|(k, _)| k == key) {
                Some((_, v)) => *v = value,
                None => m.push((key.to_owned(), value)),
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<OJson> {
        let OJson::Obj(m) = self else { return None };
        let i = m.iter().position(|(k, _)| k == key)?;
        Some(m.remove(i).1)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            OJson::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// A JSON string literal (serde_json's escaping).
fn write_str(out: &mut String, s: &str) {
    // Serializing a `&str` cannot fail.
    out.push_str(&serde_json::to_string(s).unwrap_or_default());
}

impl From<&Value> for OJson {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => OJson::Null,
            Value::Bool(b) => OJson::Bool(*b),
            Value::Number(n) => OJson::Num(n.to_string()),
            Value::String(s) => OJson::Str(s.clone()),
            Value::Array(a) => OJson::Arr(a.iter().map(OJson::from).collect()),
            Value::Object(m) => OJson::Obj(m.iter().map(|(k, v)| (k.clone(), v.into())).collect()),
        }
    }
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn fail<T>(&self, what: &str) -> Result<T> {
        bail!("not plain JSON: {what} at byte {}", self.i)
    }

    fn value(&mut self) -> Result<OJson> {
        self.ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(OJson::Str(self.string()?)),
            Some(b't') => self.literal("true", OJson::Bool(true)),
            Some(b'f') => self.literal("false", OJson::Bool(false)),
            Some(b'n') => self.literal("null", OJson::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => self.fail("unexpected character"),
            None => self.fail("unexpected end"),
        }
    }

    fn literal(&mut self, word: &str, v: OJson) -> Result<OJson> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            self.fail("unknown word")
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        self.i - start
    }

    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`, kept as text.
    fn number(&mut self) -> Result<OJson> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return self.fail("bad number"),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return self.fail("bad number");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return self.fail("bad number");
            }
        }
        Ok(OJson::Num(self.s[start..self.i].to_owned()))
    }

    /// A string literal, decoded by serde_json (escapes, surrogates).
    fn string(&mut self) -> Result<String> {
        let start = self.i;
        self.i += 1;
        loop {
            match self.peek() {
                None => return self.fail("unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    break;
                }
                Some(b'\\') => self.i += 2,
                Some(c) if c < 0x20 => return self.fail("control character in a string"),
                Some(_) => self.i += 1,
            }
        }
        match serde_json::from_str::<String>(&self.s[start..self.i]) {
            Ok(s) => Ok(s),
            Err(e) => bail!("not plain JSON: bad string at byte {start}: {e}"),
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.fail("nested too deeply");
        }
        self.i += 1;
        Ok(())
    }

    fn array(&mut self) -> Result<OJson> {
        self.enter()?;
        let mut out = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(OJson::Arr(out));
        }
        loop {
            out.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(OJson::Arr(out));
                }
                _ => return self.fail("expected , or ]"),
            }
        }
    }

    fn object(&mut self) -> Result<OJson> {
        self.enter()?;
        let mut out = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(OJson::Obj(out));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return self.fail("expected a key");
            }
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return self.fail("expected :");
            }
            self.i += 1;
            // Duplicate keys: JSON.parse keeps the last, our editor would act on the first;
            // refuse rather than edit something the client never reads.
            if out.iter().any(|(k, _)| *k == key) {
                bail!("duplicate key {key:?}");
            }
            out.push((key, self.value()?));
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(OJson::Obj(out));
                }
                _ => return self.fail("expected , or }"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_key_order_and_values() {
        let text = r#"{"zeta": 1, "alpha": {"y": [1, 2.5, "x", null, true], "b": {}}, "mcpServers": {"other": {"command": "x"}}}"#;
        let mut v = OJson::parse(text).unwrap();
        let servers = v.object_at("mcpServers").unwrap();
        servers.set("hoppy", OJson::Str("h".into()));
        let out = v.pretty();
        let zeta = out.find("zeta").unwrap();
        let alpha = out.find("alpha").unwrap();
        let other = out.find("other").unwrap();
        let hoppy = out.find("hoppy").unwrap();
        assert!(zeta < alpha && alpha < other && other < hoppy, "{out}");
        assert!(out.contains("2.5"));
        let mut back = OJson::parse(&out).unwrap();
        assert_eq!(
            back.object_at("mcpServers").unwrap().remove("hoppy"),
            Some(OJson::Str("h".into()))
        );
        assert_eq!(back, OJson::parse(text).unwrap());
        // A non-object where an object is needed: refused, not replaced.
        let mut v = OJson::parse(r#"{"mcpServers": 3}"#).unwrap();
        assert!(v.object_at("mcpServers").is_none());
        assert!(OJson::parse("// comment\n{}").is_err());
    }

    #[test]
    fn numbers_keep_their_text() {
        let text =
            r#"{"big": 12345678901234567890123, "f": 1.10, "e": 1E400, "n": -0, "x": 0.1e-7}"#;
        let out = OJson::parse(text).unwrap().pretty();
        for n in ["12345678901234567890123", "1.10", "1E400", "-0", "0.1e-7"] {
            assert!(out.contains(&format!(": {n}")), "{n} in {out}");
        }
        assert_eq!(OJson::parse(&out).unwrap().pretty(), out, "stable");
    }

    #[test]
    fn same_text_as_serde_json_pretty() {
        let text = r#"{"a": [1, {"b": "é\n\"q\"\u0001"}, [], {}], "c": {"d": null, "e": false}}"#;
        let ours = OJson::parse(text).unwrap().pretty();
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        // serde_json's map is sorted; this input is already in key order.
        assert_eq!(ours, serde_json::to_string_pretty(&v).unwrap() + "\n");
    }

    #[test]
    fn strict_json_only() {
        for bad in [
            "",
            "{",
            "{\"a\": 1,}",
            "[1, 2,]",
            "{'a': 1}",
            "{\"a\": 01}",
            "{\"a\": 1, \"a\": 2}",
            "{\"a\": 1.}",
            "{\"a\": .5}",
            "{\"a\": +1}",
            "{\"a\": NaN}",
            "{\"a\": \"x\ty\"}",
            "{\"a\": \"\\x\"}",
            "{} {}",
            "/* c */ {}",
            "{\"a\": tru}",
        ] {
            assert!(OJson::parse(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert!(OJson::parse(&deep).is_err(), "too deep");
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(OJson::parse(&ok).is_ok());
        assert_eq!(
            OJson::parse(" \"\\ud83d\\ude00\" ").unwrap(),
            OJson::Str("😀".into())
        );
    }
}
