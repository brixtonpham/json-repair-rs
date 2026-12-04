#![forbid(unsafe_code)]

use crate::value::{JsonObject, JsonValue};

const MAX_STRICT_DEPTH: usize = 512;

#[inline]
fn is_json_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Strictly parse an entire string as valid JSON (matching Python's `json.loads`).
pub fn strict_parse_full(src: &str, int_max_str_digits: usize) -> Option<JsonValue> {
    let bytes = src.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && is_json_ws(bytes[pos]) {
        pos += 1;
    }
    let (val, mut end) = strict_raw_decode(src, pos, int_max_str_digits)?;
    while end < bytes.len() && is_json_ws(bytes[end]) {
        end += 1;
    }
    if end == bytes.len() {
        Some(val)
    } else {
        None
    }
}

/// Strictly decode one JSON value starting at byte offset `start`, returning
/// `(value, end_byte_offset)` (matching Python's `json.JSONDecoder().raw_decode`).
pub fn strict_raw_decode(
    src: &str,
    start: usize,
    int_max_str_digits: usize,
) -> Option<(JsonValue, usize)> {
    let mut parser = StrictParser {
        src,
        bytes: src.as_bytes(),
        pos: start,
        depth: 0,
        int_max_str_digits,
    };
    let val = parser.parse_value()?;
    Some((val, parser.pos))
}

struct StrictParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    int_max_str_digits: usize,
}

impl<'a> StrictParser<'a> {
    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && is_json_ws(self.bytes[self.pos]) {
            self.pos += 1;
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonValue> {
        let b = self.peek()?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_bytes(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_bytes(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_bytes(b"null", JsonValue::Null),
            b'N' => self.expect_bytes(b"NaN", JsonValue::Float(f64::NAN)),
            b'I' => self.expect_bytes(b"Infinity", JsonValue::Float(f64::INFINITY)),
            b'-' => {
                if self.bytes[self.pos..].starts_with(b"-Infinity") {
                    self.pos += 9;
                    Some(JsonValue::Float(f64::NEG_INFINITY))
                } else {
                    self.parse_number()
                }
            }
            b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    #[inline]
    fn expect_bytes(&mut self, expected: &[u8], val: JsonValue) -> Option<JsonValue> {
        if self.bytes[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Some(val)
        } else {
            None
        }
    }

    fn parse_object(&mut self) -> Option<JsonValue> {
        self.depth += 1;
        if self.depth > MAX_STRICT_DEPTH {
            return None;
        }
        self.pos += 1; // '{'
        self.skip_ws();
        let mut obj = JsonObject::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonValue::Object(obj));
        }
        loop {
            if self.peek() != Some(b'"') {
                return None;
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            self.skip_ws();
            let val = self.parse_value()?;
            obj.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonValue::Object(obj));
                }
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self) -> Option<JsonValue> {
        self.depth += 1;
        if self.depth > MAX_STRICT_DEPTH {
            return None;
        }
        self.pos += 1; // '['
        self.skip_ws();
        let mut arr = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Some(JsonValue::Array(arr));
        }
        loop {
            let val = self.parse_value()?;
            arr.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Some(JsonValue::Array(arr));
                }
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.pos += 1; // opening '"'
        let start = self.pos;
        // Fast scan: check if string has no escapes or control chars.
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                let s = self.src[start..self.pos].to_owned();
                self.pos += 1;
                return Some(s);
            }
            if b == b'\\' {
                break;
            }
            if b < 0x20 {
                return None;
            }
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return None;
        }

        // Slow path: string contains escape sequences.
        let mut out = String::with_capacity(self.pos - start + 16);
        out.push_str(&self.src[start..self.pos]);
        let mut chunk_start = self.pos;

        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                if self.pos > chunk_start {
                    out.push_str(&self.src[chunk_start..self.pos]);
                }
                self.pos += 1;
                return Some(out);
            }
            if b < 0x20 {
                return None;
            }
            if b != b'\\' {
                self.pos += 1;
                continue;
            }
            if self.pos > chunk_start {
                out.push_str(&self.src[chunk_start..self.pos]);
            }
            self.pos += 1; // consume '\'
            let esc = self.peek()?;
            self.pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0c'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let code = self.parse_hex4()?;
                    if (0xD800..=0xDBFF).contains(&code) {
                        // High surrogate: must be followed by \uXXXX low surrogate
                        if self.pos + 6 <= self.bytes.len()
                            && self.bytes[self.pos] == b'\\'
                            && self.bytes[self.pos + 1] == b'u'
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x1_0000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                out.push(char::from_u32(cp)?);
                            } else {
                                return None;
                            }
                        } else {
                            return None;
                        }
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        return None;
                    } else {
                        out.push(char::from_u32(code as u32)?);
                    }
                }
                _ => return None,
            }
            chunk_start = self.pos;
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let hex_str = &self.src[self.pos..self.pos + 4];
        if !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u16::from_str_radix(hex_str, 16).ok()?;
        self.pos += 4;
        Some(v)
    }

    fn parse_number(&mut self) -> Option<JsonValue> {
        let start = self.pos;
        let mut negative = false;
        if self.peek() == Some(b'-') {
            negative = true;
            self.pos += 1;
        }
        let digit_start = self.pos;
        match self.peek()? {
            b'0' => {
                self.pos += 1;
            }
            b'1'..=b'9' => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        let int_digits = self.pos - digit_start;
        let mut is_float = false;

        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return None;
            }
        }

        let token = &self.src[start..self.pos];
        if is_float {
            let f: f64 = token.parse().ok()?;
            Some(JsonValue::Float(f))
        } else {
            if self.int_max_str_digits > 0 && int_digits > self.int_max_str_digits {
                return None;
            }
            if let Ok(i) = token.parse::<i64>() {
                Some(JsonValue::Int(i))
            } else {
                let _ = negative;
                Some(JsonValue::BigInt(token.to_owned()))
            }
        }
    }
}
