use serde_json::Value;
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JcsError {
    InvalidJson,
    NonIntegerNumber,
    NumberOutOfRange,
}

impl std::fmt::Display for JcsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson => write!(f, "input is not JSON"),
            Self::NonIntegerNumber => {
                write!(
                    f,
                    "JCS input has a non-integer number; money JSON uses integer cents"
                )
            }
            Self::NumberOutOfRange => write!(f, "JSON number does not fit in i64"),
        }
    }
}

impl std::error::Error for JcsError {}

/// RFC 8785 canonical JSON for the subset this harness signs.
///
/// Object keys sort by UTF-16 code unit. Strings follow `JSON.stringify` escaping
/// (solidus is not escaped). Numbers must be integers in `i64` range.
pub fn canonicalize(value: &Value) -> Result<Vec<u8>, JcsError> {
    let mut out = Vec::new();
    write_value(&mut out, value)?;
    Ok(out)
}

pub fn object(fields: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let mut fields = fields;
    fields.sort_by(|a, b| cmp_utf16(a.0, b.0));
    let mut out = Vec::new();
    out.push(b'{');
    for (i, (key, value)) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        push_string(&mut out, key);
        out.push(b':');
        out.extend(value);
    }
    out.push(b'}');
    out
}

pub fn array(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend(item);
    }
    out.push(b']');
    out
}

pub fn string(value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    push_string(&mut out, value);
    out
}

pub fn integer(value: i64) -> Vec<u8> {
    value.to_string().into_bytes()
}

fn write_value(out: &mut Vec<u8>, value: &Value) -> Result<(), JcsError> {
    match value {
        Value::Null => out.extend(b"null"),
        Value::Bool(true) => out.extend(b"true"),
        Value::Bool(false) => out.extend(b"false"),
        Value::String(s) => push_string(out, s),
        Value::Number(n) => out.extend(integer_number(n)?),
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_value(out, item)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| cmp_utf16(a, b));
            out.push(b'{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                push_string(out, key);
                out.push(b':');
                write_value(out, &map[*key])?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn integer_number(n: &serde_json::Number) -> Result<Vec<u8>, JcsError> {
    if let Some(i) = n.as_i64() {
        return Ok(integer(i));
    }
    if let Some(u) = n.as_u64() {
        if u > i64::MAX as u64 {
            return Err(JcsError::NumberOutOfRange);
        }
        return Ok(integer(u as i64));
    }
    if let Some(f) = n.as_f64() {
        const SAFE: f64 = 9007199254740992.0;
        if f.is_finite() && f.fract() == 0.0 && (-SAFE..=SAFE).contains(&f) {
            return Ok(integer(f as i64));
        }
    }
    Err(JcsError::NonIntegerNumber)
}

fn push_string(out: &mut Vec<u8>, value: &str) {
    out.push(b'"');
    for ch in value.chars() {
        match ch {
            '"' => out.extend(br#"\""#),
            '\\' => out.extend(br#"\\"#),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                let _ = std::io::Write::write_fmt(out, format_args!("\\u{code:04x}"));
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

fn cmp_utf16(a: &str, b: &str) -> Ordering {
    let mut a = a.encode_utf16();
    let mut b = b.encode_utf16();
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x != y => return x.cmp(&y),
            _ => {}
        }
    }
}
