#![forbid(unsafe_code)]

use crate::value::{JsonObject, JsonValue};

/// Indentation style for JSON serialization.
#[derive(Debug, Clone)]
pub enum Indent {
    Spaces(usize),
    Str(String),
}

/// Options matching Python's `json.dumps` formatting parameters.
#[derive(Debug, Clone)]
pub struct SerializeOptions {
    pub ensure_ascii: bool,
    pub indent: Option<Indent>,
    pub item_separator: Option<String>,
    pub key_separator: Option<String>,
    pub sort_keys: bool,
    pub allow_nan: bool,
}

impl Default for SerializeOptions {
    fn default() -> Self {
        Self {
            ensure_ascii: true,
            indent: None,
            item_separator: None,
            key_separator: None,
            sort_keys: false,
            allow_nan: true,
        }
    }
}

/// Serialize a `JsonValue` to a JSON string matching Python `json.dumps`.
pub fn serialize_json(value: &JsonValue, opts: &SerializeOptions) -> Result<String, String> {
    let mut out = String::with_capacity(128);
    let item_sep = opts
        .item_separator
        .as_deref()
        .unwrap_or(if opts.indent.is_some() { "," } else { ", " });
    let key_sep = opts.key_separator.as_deref().unwrap_or(": ");
    write_value(value, &mut out, opts, item_sep, key_sep, 0)?;
    Ok(out)
}

fn write_indent(out: &mut String, indent: &Indent, level: usize) {
    out.push('\n');
    match indent {
        Indent::Spaces(n) => {
            let total = n * level;
            for _ in 0..total {
                out.push(' ');
            }
        }
        Indent::Str(s) => {
            for _ in 0..level {
                out.push_str(s);
            }
        }
    }
}

fn write_value(
    value: &JsonValue,
    out: &mut String,
    opts: &SerializeOptions,
    item_sep: &str,
    key_sep: &str,
    level: usize,
) -> Result<(), String> {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Int(i) => {
            use std::fmt::Write;
            let _ = write!(out, "{i}");
        }
        JsonValue::BigInt(s) => out.push_str(s),
        JsonValue::Float(f) => format_python_float(*f, opts.allow_nan, out)?,
        JsonValue::String(s) => write_json_string(s, opts.ensure_ascii, out),
        JsonValue::Array(arr) => write_array(arr, out, opts, item_sep, key_sep, level)?,
        JsonValue::Object(obj) => write_object(obj, out, opts, item_sep, key_sep, level)?,
    }
    Ok(())
}

fn write_array(
    arr: &[JsonValue],
    out: &mut String,
    opts: &SerializeOptions,
    item_sep: &str,
    key_sep: &str,
    level: usize,
) -> Result<(), String> {
    if arr.is_empty() {
        out.push_str("[]");
        return Ok(());
    }
    out.push('[');
    let next_level = level + 1;
    for (idx, item) in arr.iter().enumerate() {
        if idx > 0 {
            out.push_str(item_sep);
        }
        if let Some(ref indent) = opts.indent {
            write_indent(out, indent, next_level);
        }
        write_value(item, out, opts, item_sep, key_sep, next_level)?;
    }
    if let Some(ref indent) = opts.indent {
        write_indent(out, indent, level);
    }
    out.push(']');
    Ok(())
}

fn write_object(
    obj: &JsonObject,
    out: &mut String,
    opts: &SerializeOptions,
    item_sep: &str,
    key_sep: &str,
    level: usize,
) -> Result<(), String> {
    if obj.is_empty() {
        out.push_str("{}");
        return Ok(());
    }
    out.push('{');
    let next_level = level + 1;
    if opts.sort_keys {
        let mut pairs: Vec<&(String, JsonValue)> = obj.entries().iter().collect();
        pairs.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (idx, (k, v)) in pairs.into_iter().enumerate() {
            if idx > 0 {
                out.push_str(item_sep);
            }
            if let Some(ref indent) = opts.indent {
                write_indent(out, indent, next_level);
            }
            write_json_string(k, opts.ensure_ascii, out);
            out.push_str(key_sep);
            write_value(v, out, opts, item_sep, key_sep, next_level)?;
        }
    } else {
        for (idx, (k, v)) in obj.entries().iter().enumerate() {
            if idx > 0 {
                out.push_str(item_sep);
            }
            if let Some(ref indent) = opts.indent {
                write_indent(out, indent, next_level);
            }
            write_json_string(k, opts.ensure_ascii, out);
            out.push_str(key_sep);
            write_value(v, out, opts, item_sep, key_sep, next_level)?;
        }
    }
    if let Some(ref indent) = opts.indent {
        write_indent(out, indent, level);
    }
    out.push('}');
    Ok(())
}

/// Escape a JSON string with fast-path bulk slicing for printable ASCII runs.
pub fn write_json_string(s: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        let b = bytes[i];
        if b >= 0x20 && b != b'"' && b != b'\\' && (!ensure_ascii || b < 0x80) {
            i += 1;
            continue;
        }

        if i > start {
            out.push_str(&s[start..i]);
        }

        match b {
            b'"' => {
                out.push_str("\\\"");
                i += 1;
            }
            b'\\' => {
                out.push_str("\\\\");
                i += 1;
            }
            0x08 => {
                out.push_str("\\b");
                i += 1;
            }
            0x0c => {
                out.push_str("\\f");
                i += 1;
            }
            b'\n' => {
                out.push_str("\\n");
                i += 1;
            }
            b'\r' => {
                out.push_str("\\r");
                i += 1;
            }
            b'\t' => {
                out.push_str("\\t");
                i += 1;
            }
            0x00..=0x1f => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{b:04x}");
                i += 1;
            }
            _ => {
                // Non-ASCII UTF-8 character with ensure_ascii=true
                let ch = s[i..].chars().next().unwrap();
                let cp = ch as u32;
                use std::fmt::Write;
                if cp <= 0xFFFF {
                    let _ = write!(out, "\\u{cp:04x}");
                } else {
                    let adjusted = cp - 0x1_0000;
                    let high = 0xD800 + (adjusted >> 10);
                    let low = 0xDC00 + (adjusted & 0x3FF);
                    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
                }
                i += ch.len_utf8();
            }
        }
        start = i;
    }

    if start < len {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

/// Format an `f64` matching Python's `json.dumps` / `repr(float)` rules.
pub fn format_python_float(v: f64, allow_nan: bool, out: &mut String) -> Result<(), String> {
    if v.is_nan() {
        if !allow_nan {
            return Err("Out of range float values are not JSON compliant: nan".to_owned());
        }
        out.push_str("NaN");
        return Ok(());
    }
    if v.is_infinite() {
        if !allow_nan {
            return Err("Out of range float values are not JSON compliant: inf".to_owned());
        }
        if v.is_sign_negative() {
            out.push_str("-Infinity");
        } else {
            out.push_str("Infinity");
        }
        return Ok(());
    }
    if v == 0.0 {
        if v.is_sign_negative() {
            out.push_str("-0.0");
        } else {
            out.push_str("0.0");
        }
        return Ok(());
    }

    let abs = v.abs();
    if !(1e-4..1e16).contains(&abs) {
        // Scientific notation: Rust `{:e}` omits `+` and leading zero on exponent;
        // Python emits `e+05` / `e-05` (minimum 2 digits, explicit sign).
        let raw = format!("{v:e}");
        if let Some((mantissa, exp_str)) = raw.split_once('e') {
            out.push_str(mantissa);
            out.push('e');
            let exp: i32 = exp_str.parse().unwrap_or(0);
            use std::fmt::Write;
            if exp >= 0 {
                let _ = write!(out, "+{exp:02}");
            } else {
                let _ = write!(out, "-{:02}", -exp);
            }
        } else {
            out.push_str(&raw);
        }
    } else {
        let raw = format!("{v}");
        out.push_str(&raw);
        if !raw.contains('.') && !raw.contains('e') && !raw.contains('E') {
            out.push_str(".0");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_formatting_matches_python() {
        let fmt = |v: f64| {
            let mut s = String::new();
            format_python_float(v, true, &mut s).unwrap();
            s
        };
        assert_eq!(fmt(0.0), "0.0");
        assert_eq!(fmt(-0.0), "-0.0");
        assert_eq!(fmt(1.0), "1.0");
        assert_eq!(fmt(1.2), "1.2");
        assert_eq!(fmt(0.25), "0.25");
        assert_eq!(fmt(1e10), "10000000000.0");
        assert_eq!(fmt(-2.5e3), "-2500.0");
        assert_eq!(fmt(6.02e23), "6.02e+23");
        assert_eq!(fmt(1e-5), "1e-05");
        assert_eq!(fmt(1e-4), "0.0001");
        assert_eq!(fmt(f64::NAN), "NaN");
        assert_eq!(fmt(f64::INFINITY), "Infinity");
        assert_eq!(fmt(f64::NEG_INFINITY), "-Infinity");
    }

    #[test]
    fn ascii_surrogate_pair_escaping() {
        let mut s = String::new();
        write_json_string("hi 😀", true, &mut s);
        assert_eq!(s, "\"hi \\ud83d\\ude00\"");
        s.clear();
        write_json_string("hi 😀", false, &mut s);
        assert_eq!(s, "\"hi 😀\"");
    }
}
