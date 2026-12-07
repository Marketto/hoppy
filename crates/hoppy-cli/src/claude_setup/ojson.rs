//! JSON that keeps the order of object keys (serde_json's `Value` sorts them), so editing an
//! AI client's settings file changes only the `hoppy` entry and leaves the rest as the user
//! wrote it (comments are not JSON: such files are refused, never rewritten).

use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Number, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum OJson {
    Null,
    Bool(bool),
    Num(Number),
    Str(String),
    Arr(Vec<OJson>),
    /// Keys in file order (duplicates kept as they are).
    Obj(Vec<(String, OJson)>),
}

impl OJson {
    pub fn parse(text: &str) -> serde_json::Result<Self> {
        serde_json::from_str(text)
    }

    pub fn pretty(&self) -> String {
        // Serializing this type cannot fail.
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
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

impl From<&Value> for OJson {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => OJson::Null,
            Value::Bool(b) => OJson::Bool(*b),
            Value::Number(n) => OJson::Num(n.clone()),
            Value::String(s) => OJson::Str(s.clone()),
            Value::Array(a) => OJson::Arr(a.iter().map(OJson::from).collect()),
            Value::Object(m) => OJson::Obj(m.iter().map(|(k, v)| (k.clone(), v.into())).collect()),
        }
    }
}

impl Serialize for OJson {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            OJson::Null => s.serialize_unit(),
            OJson::Bool(b) => s.serialize_bool(*b),
            OJson::Num(n) => n.serialize(s),
            OJson::Str(v) => s.serialize_str(v),
            OJson::Arr(a) => {
                let mut seq = s.serialize_seq(Some(a.len()))?;
                for v in a {
                    seq.serialize_element(v)?;
                }
                seq.end()
            }
            OJson::Obj(m) => {
                let mut map = s.serialize_map(Some(m.len()))?;
                for (k, v) in m {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

struct OVisitor;

impl<'de> Visitor<'de> for OVisitor {
    type Value = OJson;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<OJson, E> {
        Ok(OJson::Null)
    }
    fn visit_none<E>(self) -> Result<OJson, E> {
        Ok(OJson::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<OJson, E> {
        Ok(OJson::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<OJson, E> {
        Ok(OJson::Num(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<OJson, E> {
        Ok(OJson::Num(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<OJson, E> {
        Ok(Number::from_f64(v).map_or(OJson::Null, OJson::Num))
    }
    fn visit_str<E>(self, v: &str) -> Result<OJson, E> {
        Ok(OJson::Str(v.to_owned()))
    }
    fn visit_string<E>(self, v: String) -> Result<OJson, E> {
        Ok(OJson::Str(v))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<OJson, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element()? {
            out.push(v);
        }
        Ok(OJson::Arr(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OJson, A::Error> {
        let mut out = Vec::new();
        while let Some((k, v)) = map.next_entry::<String, OJson>()? {
            out.push((k, v));
        }
        Ok(OJson::Obj(out))
    }
}

impl<'de> Deserialize<'de> for OJson {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(OVisitor)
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
}
