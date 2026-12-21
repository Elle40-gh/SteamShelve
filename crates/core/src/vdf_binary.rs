//! Reads and writes Steam's binary VDF format, keeping every key and its order so a
//! read followed by a write returns the same bytes.

const TYPE_OBJECT: u8 = 0x00;
const TYPE_STRING: u8 = 0x01;
const TYPE_INT32: u8 = 0x02;
const TYPE_FLOAT32: u8 = 0x03;
const TYPE_UINT64: u8 = 0x07;
const TYPE_END: u8 = 0x08;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Object(Object),
    String(String),
    Int32(i32),
    Float32(f32),
    UInt64(u64),
}

/// An ordered list of key/value pairs. Keys may repeat; order is kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Object(pub Vec<(String, Value)>);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("unexpected end of data at byte {0}")]
    UnexpectedEof(usize),
    #[error("unknown value type 0x{kind:02x} at byte {offset}")]
    UnknownType { kind: u8, offset: usize },
    #[error("string at byte {0} is not valid UTF-8")]
    InvalidUtf8(usize),
    #[error("{0} bytes after the end of the document")]
    TrailingData(usize),
}

impl Object {
    /// Returns the first value under `key`, matching the key case-insensitively.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// Returns the first value under `key` mutably, matching the key case-insensitively.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.0
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// Returns the string under `key`, matching the key case-insensitively.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the object under `key`, matching the key case-insensitively.
    pub fn get_obj(&self, key: &str) -> Option<&Object> {
        match self.get(key)? {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// Appends a key/value pair.
    pub fn push(&mut self, key: impl Into<String>, value: Value) {
        self.0.push((key.into(), value));
    }
}

/// Parses a whole binary VDF document. The document is the body of an object: entries
/// up to a final end byte, with nothing after it.
pub fn parse(bytes: &[u8]) -> Result<Object, ParseError> {
    let mut reader = Reader { bytes, pos: 0 };
    let root = reader.object_body()?;
    if reader.pos != bytes.len() {
        return Err(ParseError::TrailingData(bytes.len() - reader.pos));
    }
    Ok(root)
}

/// Serializes a document in the format [`parse`] reads.
pub fn write(root: &Object) -> Vec<u8> {
    let mut out = Vec::new();
    write_object_body(&mut out, root);
    out
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, ParseError> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or(ParseError::UnexpectedEof(self.pos))?;
        self.pos += 1;
        Ok(b)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ParseError> {
        let end = self.pos + N;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(ParseError::UnexpectedEof(self.bytes.len()))?;
        self.pos = end;
        Ok(slice.try_into().expect("slice has length N"))
    }

    fn cstring(&mut self) -> Result<String, ParseError> {
        let start = self.pos;
        let len = self.bytes[start..]
            .iter()
            .position(|&b| b == 0)
            .ok_or(ParseError::UnexpectedEof(self.bytes.len()))?;
        let s = std::str::from_utf8(&self.bytes[start..start + len])
            .map_err(|_| ParseError::InvalidUtf8(start))?;
        self.pos = start + len + 1;
        Ok(s.to_owned())
    }

    fn object_body(&mut self) -> Result<Object, ParseError> {
        let mut object = Object::default();
        loop {
            let offset = self.pos;
            let kind = self.byte()?;
            if kind == TYPE_END {
                return Ok(object);
            }
            let key = self.cstring()?;
            let value = match kind {
                TYPE_OBJECT => Value::Object(self.object_body()?),
                TYPE_STRING => Value::String(self.cstring()?),
                TYPE_INT32 => Value::Int32(i32::from_le_bytes(self.array()?)),
                TYPE_FLOAT32 => Value::Float32(f32::from_le_bytes(self.array()?)),
                TYPE_UINT64 => Value::UInt64(u64::from_le_bytes(self.array()?)),
                kind => return Err(ParseError::UnknownType { kind, offset }),
            };
            object.0.push((key, value));
        }
    }
}

fn write_cstring(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn write_object_body(out: &mut Vec<u8>, object: &Object) {
    for (key, value) in &object.0 {
        let kind = match value {
            Value::Object(_) => TYPE_OBJECT,
            Value::String(_) => TYPE_STRING,
            Value::Int32(_) => TYPE_INT32,
            Value::Float32(_) => TYPE_FLOAT32,
            Value::UInt64(_) => TYPE_UINT64,
        };
        out.push(kind);
        write_cstring(out, key);
        match value {
            Value::Object(o) => write_object_body(out, o),
            Value::String(s) => write_cstring(out, s),
            Value::Int32(n) => out.extend_from_slice(&n.to_le_bytes()),
            Value::Float32(n) => out.extend_from_slice(&n.to_le_bytes()),
            Value::UInt64(n) => out.extend_from_slice(&n.to_le_bytes()),
        }
    }
    out.push(TYPE_END);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Object {
        let mut entry = Object::default();
        entry.push("appid", Value::Int32(-1_234_567));
        entry.push("appname", Value::String("Gäme".into()));
        entry.push("ratio", Value::Float32(1.5));
        entry.push("big", Value::UInt64(u64::MAX - 1));
        entry.push("tags", Value::Object(Object::default()));
        let mut shortcuts = Object::default();
        shortcuts.push("0", Value::Object(entry));
        let mut root = Object::default();
        root.push("shortcuts", Value::Object(shortcuts));
        root
    }

    #[test]
    fn write_then_parse_returns_the_same_tree() {
        let root = sample();
        assert_eq!(parse(&write(&root)).unwrap(), root);
    }

    #[test]
    fn write_produces_the_documented_layout() {
        let mut root = Object::default();
        let mut inner = Object::default();
        inner.push("n", Value::Int32(1));
        root.push("s", Value::Object(inner));
        assert_eq!(
            write(&root),
            [0x00, b's', 0, 0x02, b'n', 0, 1, 0, 0, 0, 0x08, 0x08]
        );
    }

    #[test]
    fn parse_rejects_truncated_data() {
        let bytes = write(&sample());
        for len in 0..bytes.len() {
            assert!(parse(&bytes[..len]).is_err(), "accepted {len} bytes");
        }
    }

    #[test]
    fn parse_rejects_trailing_data() {
        let mut bytes = write(&sample());
        bytes.push(0);
        assert_eq!(parse(&bytes), Err(ParseError::TrailingData(1)));
    }

    #[test]
    fn parse_rejects_unknown_types() {
        assert_eq!(
            parse(&[0x05, b'k', 0, 0x08]),
            Err(ParseError::UnknownType {
                kind: 0x05,
                offset: 0
            })
        );
    }

    #[test]
    fn get_matches_keys_case_insensitively() {
        let mut o = Object::default();
        o.push("AppName", Value::String("x".into()));
        assert_eq!(o.get_str("appname"), Some("x"));
    }
}
