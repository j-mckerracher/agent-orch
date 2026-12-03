//! Strict JSON decoding and CanonicalJSON encoding for AEC signed batches (`signed-batch-v2`).
//!
//! The encoder matches the released reference byte for byte: object keys sorted by byte order
//! at every level, no insignificant whitespace, Go `encoding/json` string escaping with HTML
//! escaping off, U+2028 and U+2029 escaped, and every number written as the literal token it was
//! decoded from. This is not RFC 8785. Numbers never pass through a floating-point type.

use std::collections::BTreeMap;

use thiserror::Error;

/// The v2 strict boundary accepts at most this many body bytes.
pub(crate) const MAX_BODY_BYTES: usize = 4 << 20;
/// Deepest container nesting the v2 boundary accepts. The root object is the first container.
const MAX_DEPTH: usize = 64;

/// A decoded JSON value. Numbers keep their source spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

/// Why a body failed the strict v2 boundary. Messages name structure, never member values.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CanonicalError {
    #[error("body exceeds 4 MiB")]
    TooLarge,
    #[error("body is not valid UTF-8")]
    InvalidUtf8,
    #[error("body must contain exactly one JSON object")]
    NotSingleObject,
    #[error("malformed JSON at byte {0}")]
    Malformed(usize),
    #[error("duplicate member name {0:?}")]
    DuplicateMember(String),
    #[error("JSON nesting exceeds 64 containers")]
    TooDeep,
}

/// Strictly decodes one JSON object. Rejects duplicate names at every depth, invalid UTF-8,
/// unpaired surrogate escapes, invalid number tokens, trailing values, and nesting over 64.
pub(crate) fn decode_object(raw: &[u8]) -> Result<BTreeMap<String, Json>, CanonicalError> {
    if raw.len() > MAX_BODY_BYTES {
        return Err(CanonicalError::TooLarge);
    }
    let text = std::str::from_utf8(raw).map_err(|_| CanonicalError::InvalidUtf8)?;
    let mut parser = Parser {
        text,
        pos: 0,
        depth: 0,
    };
    parser.skip_whitespace();
    if parser.peek() != Some(b'{') {
        return Err(CanonicalError::NotSingleObject);
    }
    let object = parser.object()?;
    parser.skip_whitespace();
    if parser.pos != text.len() {
        return Err(CanonicalError::NotSingleObject);
    }
    Ok(object)
}

/// Encodes an object's members as CanonicalJSON without cloning them.
pub(crate) fn canonical_members(members: &BTreeMap<String, Json>) -> Vec<u8> {
    let mut out = Vec::new();
    write_object(members, &mut out);
    out
}

fn write_value(value: &Json, out: &mut Vec<u8>) {
    match value {
        Json::Null => out.extend_from_slice(b"null"),
        Json::Bool(true) => out.extend_from_slice(b"true"),
        Json::Bool(false) => out.extend_from_slice(b"false"),
        Json::Number(literal) => out.extend_from_slice(literal.as_bytes()),
        Json::String(text) => write_string(text, out),
        Json::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_value(item, out);
            }
            out.push(b']');
        }
        Json::Object(members) => write_object(members, out),
    }
}

fn write_object(members: &BTreeMap<String, Json>, out: &mut Vec<u8>) {
    out.push(b'{');
    for (index, (name, value)) in members.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        write_string(name, out);
        out.push(b':');
        write_value(value, out);
    }
    out.push(b'}');
}

fn write_string(text: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in text.chars() {
        match ch {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br"\\"),
            '\u{8}' => out.extend_from_slice(br"\b"),
            '\u{c}' => out.extend_from_slice(br"\f"),
            '\n' => out.extend_from_slice(br"\n"),
            '\r' => out.extend_from_slice(br"\r"),
            '\t' => out.extend_from_slice(br"\t"),
            '\u{2028}' => out.extend_from_slice(br"\u2028"),
            '\u{2029}' => out.extend_from_slice(br"\u2029"),
            control if u32::from(control) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", u32::from(control)).as_bytes());
            }
            other => {
                let mut utf8 = [0_u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut utf8).as_bytes());
            }
        }
    }
    out.push(b'"');
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), CanonicalError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(CanonicalError::Malformed(self.pos))
        }
    }

    fn enter(&mut self) -> Result<(), CanonicalError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(CanonicalError::TooDeep);
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Json, CanonicalError> {
        match self.peek() {
            Some(b'{') => Ok(Json::Object(self.object()?)),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b't') => self.keyword("true", Json::Bool(true)),
            Some(b'f') => self.keyword("false", Json::Bool(false)),
            Some(b'n') => self.keyword("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(CanonicalError::Malformed(self.pos)),
        }
    }

    fn object(&mut self) -> Result<BTreeMap<String, Json>, CanonicalError> {
        self.enter()?;
        self.expect(b'{')?;
        let mut members = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
        } else {
            loop {
                self.skip_whitespace();
                if self.peek() != Some(b'"') {
                    return Err(CanonicalError::Malformed(self.pos));
                }
                let name = self.string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                self.skip_whitespace();
                let value = self.value()?;
                if members.contains_key(&name) {
                    return Err(CanonicalError::DuplicateMember(name));
                }
                members.insert(name, value);
                self.skip_whitespace();
                let at = self.pos;
                match self.bump() {
                    Some(b',') => {}
                    Some(b'}') => break,
                    _ => return Err(CanonicalError::Malformed(at)),
                }
            }
        }
        self.depth -= 1;
        Ok(members)
    }

    fn array(&mut self) -> Result<Json, CanonicalError> {
        self.enter()?;
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
        } else {
            loop {
                self.skip_whitespace();
                items.push(self.value()?);
                self.skip_whitespace();
                let at = self.pos;
                match self.bump() {
                    Some(b',') => {}
                    Some(b']') => break,
                    _ => return Err(CanonicalError::Malformed(at)),
                }
            }
        }
        self.depth -= 1;
        Ok(Json::Array(items))
    }

    fn keyword(&mut self, word: &str, value: Json) -> Result<Json, CanonicalError> {
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(CanonicalError::Malformed(self.pos))
        }
    }

    /// Scans the JSON number grammar and keeps the token text.
    fn number(&mut self) -> Result<Json, CanonicalError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => self.skip_digits(),
            _ => return Err(CanonicalError::Malformed(self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.require_digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.require_digits()?;
        }
        Ok(Json::Number(self.text[start..self.pos].to_owned()))
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn require_digits(&mut self) -> Result<(), CanonicalError> {
        let start = self.pos;
        self.skip_digits();
        if self.pos == start {
            return Err(CanonicalError::Malformed(self.pos));
        }
        Ok(())
    }

    fn string(&mut self) -> Result<String, CanonicalError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(CanonicalError::Malformed(self.pos)),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    out.push(self.escape()?);
                }
                Some(0x00..=0x1f) => return Err(CanonicalError::Malformed(self.pos)),
                Some(_) => {
                    let ch = self.text[self.pos..]
                        .chars()
                        .next()
                        .ok_or(CanonicalError::Malformed(self.pos))?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn escape(&mut self) -> Result<char, CanonicalError> {
        let at = self.pos;
        let byte = self.bump().ok_or(CanonicalError::Malformed(at))?;
        let ch = match byte {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => return self.unicode_escape(at),
            _ => return Err(CanonicalError::Malformed(at)),
        };
        Ok(ch)
    }

    /// Decodes `\uXXXX`, joining a high surrogate with the low surrogate that must follow it.
    fn unicode_escape(&mut self, at: usize) -> Result<char, CanonicalError> {
        let unit = self.hex4(at)?;
        let code = match unit {
            0xD800..=0xDBFF => {
                if self.bump() != Some(b'\\') || self.bump() != Some(b'u') {
                    return Err(CanonicalError::Malformed(at));
                }
                let low = self.hex4(at)?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err(CanonicalError::Malformed(at));
                }
                0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00)
            }
            0xDC00..=0xDFFF => return Err(CanonicalError::Malformed(at)),
            _ => u32::from(unit),
        };
        char::from_u32(code).ok_or(CanonicalError::Malformed(at))
    }

    fn hex4(&mut self, at: usize) -> Result<u16, CanonicalError> {
        let digits = self
            .text
            .get(self.pos..self.pos + 4)
            .ok_or(CanonicalError::Malformed(at))?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(CanonicalError::Malformed(at));
        }
        self.pos += 4;
        u16::from_str_radix(digits, 16).map_err(|_| CanonicalError::Malformed(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_one_object_and_rejects_the_v2_boundary_violations() {
        assert_eq!(
            decode_object(b"[]").unwrap_err(),
            CanonicalError::NotSingleObject
        );
        assert_eq!(
            decode_object(b"{} {}").unwrap_err(),
            CanonicalError::NotSingleObject
        );
        assert_eq!(
            decode_object(br#"{"a":{"b":1,"b":2}}"#).unwrap_err(),
            CanonicalError::DuplicateMember("b".into())
        );
        assert!(matches!(
            decode_object(br#"{"a":01}"#),
            Err(CanonicalError::Malformed(_))
        ));
        assert!(matches!(
            decode_object(br#"{"a":"\ud800"}"#),
            Err(CanonicalError::Malformed(_))
        ));
        assert_eq!(
            decode_object(&[b'{', 0xff, b'}']).unwrap_err(),
            CanonicalError::InvalidUtf8
        );
    }

    #[test]
    fn nesting_limit_counts_the_root_object() {
        let nest = |depth: usize| {
            let mut text = "{\"k\":".to_owned();
            text.push_str(&"[".repeat(depth - 1));
            text.push_str(&"]".repeat(depth - 1));
            text.push('}');
            text
        };
        assert!(decode_object(nest(64).as_bytes()).is_ok());
        assert_eq!(
            decode_object(nest(65).as_bytes()).unwrap_err(),
            CanonicalError::TooDeep
        );
    }

    #[test]
    fn matches_the_released_canonical_fixtures() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/audit-envelope/fixtures/aec-v2.0.0/fixtures/canonical/cases.json"
        ))
        .expect("parse canonical cases");
        let numbers: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/audit-envelope/fixtures/aec-v2.0.0/fixtures/batches/v2/canonical-numbers.json"
        ))
        .expect("parse canonical numbers");
        let released = cases["cases"]
            .as_array()
            .expect("cases array")
            .iter()
            .chain(std::iter::once(&numbers));
        for case in released {
            let input = case["input"].as_str().expect("input text");
            let expected = case["canonical"].as_str().expect("canonical text");
            let members = decode_object(input.as_bytes()).expect("released input decodes");
            assert_eq!(
                canonical_members(&members),
                expected.as_bytes(),
                "input {input}"
            );
        }
    }

    #[test]
    fn short_escapes_for_backspace_and_form_feed_round_trip() {
        let canonical = br#"{"text":"\b\f"}"#;
        let members = decode_object(canonical).expect("short escapes decode");
        assert_eq!(canonical_members(&members), canonical.to_vec());
        let spelled = br#"{"text":"\u0008\u000c"}"#;
        let members = decode_object(spelled).expect("unicode escapes decode");
        assert_eq!(canonical_members(&members), canonical.to_vec());
    }
}
