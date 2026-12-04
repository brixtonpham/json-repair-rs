#![forbid(unsafe_code)]

pub mod parser;
pub mod repair;
pub mod serialize;
pub mod strict;
pub mod value;

pub use parser::{ParseError, ParserOptions, RepairLogEntry};
pub use repair::{repair_to_string, repair_to_value, RepairError, RepairOptions, RepairOutcome};
pub use serialize::{Indent, SerializeOptions};
pub use value::{JsonObject, JsonValue};

#[cfg(feature = "python")]
mod py_bindings {
    use pyo3::exceptions::PyValueError;
    use pyo3::prelude::*;
    use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyNone, PyString};

    use crate::repair::{repair_to_string, repair_to_value, RepairOptions};
    use crate::serialize::{Indent, SerializeOptions};
    use crate::value::JsonValue;

    const MAX_STRICT_PY_DEPTH: usize = 512;
    const GIL_DETACH_THRESHOLD: usize = 4096;

    #[inline]
    fn is_json_ws(b: u8) -> bool {
        matches!(b, b' ' | b'\t' | b'\n' | b'\r')
    }

    /// Direct zero-AST strict JSON parser that constructs Python objects straight
    /// from `&str` slices without intermediate Rust `String`/`Vec` allocations.
    struct DirectPyStrictParser<'a, 'py> {
        py: Python<'py>,
        src: &'a str,
        bytes: &'a [u8],
        pos: usize,
        depth: usize,
        int_max_str_digits: usize,
    }

    impl<'a, 'py> DirectPyStrictParser<'a, 'py> {
        fn parse_full(
            py: Python<'py>,
            src: &'a str,
            int_max_str_digits: usize,
        ) -> Option<PyResult<Py<PyAny>>> {
            let mut p = Self {
                py,
                src,
                bytes: src.as_bytes(),
                pos: 0,
                depth: 0,
                int_max_str_digits,
            };
            p.skip_ws();
            let val = match p.parse_value() {
                Some(Ok(v)) => v,
                Some(Err(e)) => return Some(Err(e)),
                None => return None,
            };
            p.skip_ws();
            if p.pos == p.bytes.len() {
                Some(Ok(val))
            } else {
                None
            }
        }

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

        fn parse_value(&mut self) -> Option<PyResult<Py<PyAny>>> {
            let b = self.peek()?;
            match b {
                b'{' => self.parse_object(),
                b'[' => self.parse_array(),
                b'"' => self.parse_string_py(),
                b't' => {
                    if self.bytes[self.pos..].starts_with(b"true") {
                        self.pos += 4;
                        Some(Ok(PyBool::new(self.py, true)
                            .to_owned()
                            .into_any()
                            .unbind()))
                    } else {
                        None
                    }
                }
                b'f' => {
                    if self.bytes[self.pos..].starts_with(b"false") {
                        self.pos += 5;
                        Some(Ok(PyBool::new(self.py, false)
                            .to_owned()
                            .into_any()
                            .unbind()))
                    } else {
                        None
                    }
                }
                b'n' => {
                    if self.bytes[self.pos..].starts_with(b"null") {
                        self.pos += 4;
                        Some(Ok(PyNone::get(self.py).to_owned().into_any().unbind()))
                    } else {
                        None
                    }
                }
                b'N' => {
                    if self.bytes[self.pos..].starts_with(b"NaN") {
                        self.pos += 3;
                        Some(Ok(PyFloat::new(self.py, f64::NAN).into_any().unbind()))
                    } else {
                        None
                    }
                }
                b'I' => {
                    if self.bytes[self.pos..].starts_with(b"Infinity") {
                        self.pos += 8;
                        Some(Ok(PyFloat::new(self.py, f64::INFINITY).into_any().unbind()))
                    } else {
                        None
                    }
                }
                b'-' => {
                    if self.bytes[self.pos..].starts_with(b"-Infinity") {
                        self.pos += 9;
                        Some(Ok(PyFloat::new(self.py, f64::NEG_INFINITY)
                            .into_any()
                            .unbind()))
                    } else {
                        self.parse_number_py()
                    }
                }
                b'0'..=b'9' => self.parse_number_py(),
                _ => None,
            }
        }

        fn parse_object(&mut self) -> Option<PyResult<Py<PyAny>>> {
            self.depth += 1;
            if self.depth > MAX_STRICT_PY_DEPTH {
                return None;
            }
            self.pos += 1;
            self.skip_ws();
            let dict = PyDict::new(self.py);
            if self.peek() == Some(b'}') {
                self.pos += 1;
                self.depth -= 1;
                return Some(Ok(dict.into_any().unbind()));
            }
            loop {
                if self.peek() != Some(b'"') {
                    return None;
                }
                let key = match self.parse_string_py()? {
                    Ok(k) => k,
                    Err(e) => return Some(Err(e)),
                };
                self.skip_ws();
                if self.peek() != Some(b':') {
                    return None;
                }
                self.pos += 1;
                self.skip_ws();
                let val = match self.parse_value()? {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                if let Err(e) = dict.set_item(key, val) {
                    return Some(Err(e));
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => {
                        self.pos += 1;
                        self.skip_ws();
                    }
                    Some(b'}') => {
                        self.pos += 1;
                        self.depth -= 1;
                        return Some(Ok(dict.into_any().unbind()));
                    }
                    _ => return None,
                }
            }
        }

        fn parse_array(&mut self) -> Option<PyResult<Py<PyAny>>> {
            self.depth += 1;
            if self.depth > MAX_STRICT_PY_DEPTH {
                return None;
            }
            self.pos += 1;
            self.skip_ws();
            let list = PyList::empty(self.py);
            if self.peek() == Some(b']') {
                self.pos += 1;
                self.depth -= 1;
                return Some(Ok(list.into_any().unbind()));
            }
            loop {
                let val = match self.parse_value()? {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                if let Err(e) = list.append(val) {
                    return Some(Err(e));
                }
                self.skip_ws();
                match self.peek() {
                    Some(b',') => {
                        self.pos += 1;
                        self.skip_ws();
                    }
                    Some(b']') => {
                        self.pos += 1;
                        self.depth -= 1;
                        return Some(Ok(list.into_any().unbind()));
                    }
                    _ => return None,
                }
            }
        }

        fn parse_string_py(&mut self) -> Option<PyResult<Py<PyAny>>> {
            self.pos += 1;
            let start = self.pos;
            while self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                if b == b'"' {
                    let s = &self.src[start..self.pos];
                    self.pos += 1;
                    return Some(Ok(PyString::new(self.py, s).into_any().unbind()));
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
                    return Some(Ok(PyString::new(self.py, &out).into_any().unbind()));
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
                self.pos += 1;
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

        fn parse_number_py(&mut self) -> Option<PyResult<Py<PyAny>>> {
            let start = self.pos;
            if self.peek() == Some(b'-') {
                self.pos += 1;
            }
            let digit_start = self.pos;
            match self.peek()? {
                b'0' => self.pos += 1,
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
                Some(Ok(PyFloat::new(self.py, f).into_any().unbind()))
            } else {
                if self.int_max_str_digits > 0 && int_digits > self.int_max_str_digits {
                    return None;
                }
                if let Ok(i) = token.parse::<i64>() {
                    Some(Ok(PyInt::new(self.py, i).into_any().unbind()))
                } else {
                    let res = self
                        .py
                        .import("builtins")
                        .and_then(|b| b.getattr("int"))
                        .and_then(|f| f.call1((token,)))
                        .map(Bound::unbind);
                    Some(res)
                }
            }
        }
    }

    fn json_value_to_py(py: Python<'_>, value: JsonValue) -> PyResult<Py<PyAny>> {
        match value {
            JsonValue::Null => Ok(PyNone::get(py).to_owned().into_any().unbind()),
            JsonValue::Bool(b) => Ok(PyBool::new(py, b).to_owned().into_any().unbind()),
            JsonValue::Int(i) => Ok(PyInt::new(py, i).into_any().unbind()),
            JsonValue::BigInt(s) => {
                let builtins = py.import("builtins")?;
                let int_obj = builtins.getattr("int")?.call1((s,))?;
                Ok(int_obj.unbind())
            }
            JsonValue::Float(f) => Ok(PyFloat::new(py, f).into_any().unbind()),
            JsonValue::String(s) => Ok(PyString::new(py, &s).into_any().unbind()),
            JsonValue::Array(arr) => {
                let mut py_items = Vec::with_capacity(arr.len());
                for item in arr {
                    py_items.push(json_value_to_py(py, item)?);
                }
                Ok(PyList::new(py, py_items)?.into_any().unbind())
            }
            JsonValue::Object(obj) => {
                let dict = PyDict::new(py);
                for (k, v) in obj.into_entries() {
                    let py_val = json_value_to_py(py, v)?;
                    dict.set_item(k, py_val)?;
                }
                Ok(dict.into_any().unbind())
            }
        }
    }

    #[pyfunction]
    #[pyo3(signature = (
        json_str,
        skip_json_loads=false,
        stream_stable=false,
        strict=false,
        try_valid_json_suffix=true,
        int_max_str_digits=4300,
        ensure_ascii=true,
        indent_spaces=None,
        indent_str=None,
        item_separator=None,
        key_separator=None,
        sort_keys=false,
        allow_nan=true,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn _repair_to_string(
        py: Python<'_>,
        json_str: &str,
        skip_json_loads: bool,
        stream_stable: bool,
        strict: bool,
        try_valid_json_suffix: bool,
        int_max_str_digits: usize,
        ensure_ascii: bool,
        indent_spaces: Option<usize>,
        indent_str: Option<String>,
        item_separator: Option<String>,
        key_separator: Option<String>,
        sort_keys: bool,
        allow_nan: bool,
    ) -> PyResult<String> {
        let opts = RepairOptions {
            skip_json_loads,
            logging: false,
            stream_stable,
            strict,
            try_valid_json_suffix,
            int_max_str_digits,
        };
        let indent = if let Some(s) = indent_str {
            Some(Indent::Str(s))
        } else {
            indent_spaces.map(Indent::Spaces)
        };
        let ser_opts = SerializeOptions {
            ensure_ascii,
            indent,
            item_separator,
            key_separator,
            sort_keys,
            allow_nan,
        };
        let result = if json_str.len() >= GIL_DETACH_THRESHOLD {
            py.detach(|| repair_to_string(json_str, opts, &ser_opts))
        } else {
            repair_to_string(json_str, opts, &ser_opts)
        };
        result.map_err(|e| PyValueError::new_err(e.to_string()))
    }

    #[pyfunction]
    #[pyo3(signature = (
        json_str,
        skip_json_loads=false,
        stream_stable=false,
        strict=false,
        try_valid_json_suffix=true,
        int_max_str_digits=4300,
    ))]
    fn _repair_to_object(
        py: Python<'_>,
        json_str: &str,
        skip_json_loads: bool,
        stream_stable: bool,
        strict: bool,
        try_valid_json_suffix: bool,
        int_max_str_digits: usize,
    ) -> PyResult<Py<PyAny>> {
        if !skip_json_loads {
            if let Some(direct) = DirectPyStrictParser::parse_full(py, json_str, int_max_str_digits)
            {
                return direct;
            }
        }
        let opts = RepairOptions {
            skip_json_loads: true,
            logging: false,
            stream_stable,
            strict,
            try_valid_json_suffix,
            int_max_str_digits,
        };
        let outcome = if json_str.len() >= GIL_DETACH_THRESHOLD {
            py.detach(|| repair_to_value(json_str, opts))
        } else {
            repair_to_value(json_str, opts)
        }
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
        json_value_to_py(py, outcome.value)
    }

    #[pyfunction]
    #[pyo3(signature = (
        json_str,
        skip_json_loads=false,
        stream_stable=false,
        strict=false,
        try_valid_json_suffix=true,
        int_max_str_digits=4300,
    ))]
    fn _repair_with_log(
        py: Python<'_>,
        json_str: &str,
        skip_json_loads: bool,
        stream_stable: bool,
        strict: bool,
        try_valid_json_suffix: bool,
        int_max_str_digits: usize,
    ) -> PyResult<(Py<PyAny>, Py<PyList>)> {
        if !skip_json_loads {
            if let Some(direct) = DirectPyStrictParser::parse_full(py, json_str, int_max_str_digits)
            {
                return Ok((direct?, PyList::empty(py).unbind()));
            }
        }
        let opts = RepairOptions {
            skip_json_loads: true,
            logging: true,
            stream_stable,
            strict,
            try_valid_json_suffix,
            int_max_str_digits,
        };
        let outcome = if json_str.len() >= GIL_DETACH_THRESHOLD {
            py.detach(|| repair_to_value(json_str, opts))
        } else {
            repair_to_value(json_str, opts)
        }
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let py_val = json_value_to_py(py, outcome.value)?;
        let log_list = PyList::empty(py);
        for entry in outcome.log {
            let d = PyDict::new(py);
            d.set_item("text", entry.text)?;
            d.set_item("context", entry.context)?;
            log_list.append(d)?;
        }
        Ok((py_val, log_list.unbind()))
    }

    #[pymodule]
    pub fn _core(m: &Bound<'_, PyModule>) -> PyResult<()> {
        m.add_function(wrap_pyfunction!(_repair_to_string, m)?)?;
        m.add_function(wrap_pyfunction!(_repair_to_object, m)?)?;
        m.add_function(wrap_pyfunction!(_repair_with_log, m)?)?;
        Ok(())
    }
}
