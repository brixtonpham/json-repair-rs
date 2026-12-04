#![forbid(unsafe_code)]

use crate::strict::{strict_parse_full, strict_raw_decode};
use crate::value::{JsonObject, JsonValue};

const MAX_PARSE_DEPTH: usize = 500;

/// A single repair action logged when `logging=True`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairLogEntry {
    pub text: String,
    pub context: String,
}

/// Errors surfaced by the parser (all map to Python `ValueError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Strict(String),
    MaxDepth,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Strict(msg) => f.write_str(msg),
            Self::MaxDepth => {
                f.write_str("Input nesting exceeds the supported parser recursion depth.")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Parser configuration options.
#[derive(Debug, Clone, Copy)]
pub struct ParserOptions {
    pub logging: bool,
    pub stream_stable: bool,
    pub strict: bool,
    pub try_valid_json_suffix: bool,
    pub int_max_str_digits: usize,
}

impl Default for ParserOptions {
    fn default() -> Self {
        Self {
            logging: false,
            stream_stable: false,
            strict: false,
            try_valid_json_suffix: true,
            int_max_str_digits: 4300,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextValue {
    ObjectKey,
    ObjectValue,
    Array,
}

#[derive(Debug, Default)]
struct JsonContext {
    stack: Vec<ContextValue>,
}

impl JsonContext {
    #[inline]
    fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    #[inline]
    fn current(&self) -> Option<ContextValue> {
        self.stack.last().copied()
    }

    #[inline]
    fn push(&mut self, ctx: ContextValue) {
        self.stack.push(ctx);
    }

    #[inline]
    fn pop(&mut self) {
        self.stack.pop();
    }

    #[inline]
    fn clear(&mut self) {
        self.stack.clear();
    }

    #[inline]
    fn contains(&self, ctx: ContextValue) -> bool {
        self.stack.contains(&ctx)
    }
}

#[inline]
fn is_string_delimiter(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '\u{201C}' | '\u{201D}')
}

#[inline]
fn matching_string_delimiter(ch: char) -> char {
    if ch == '\u{201C}' {
        '\u{201D}'
    } else {
        ch
    }
}

#[inline]
fn is_py_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c') || ch.is_whitespace()
}

#[inline]
fn is_inline_opener(ch: char) -> bool {
    matches!(ch, '[' | '{' | '(')
}

#[inline]
fn inline_closing_for(ch: char) -> Option<char> {
    match ch {
        '[' => Some(']'),
        '{' => Some('}'),
        '(' => Some(')'),
        _ => None,
    }
}

#[inline]
fn is_plain_ascii_string_byte(b: u8) -> bool {
    b < 0x80
        && !matches!(
            b,
            b'"' | b'\'' | b'\\' | b'{' | b'}' | b'[' | b']' | b'(' | b')' | b',' | b':' | b'`'
        )
}

#[derive(Debug, Default)]
struct ArrayQuoteScan {
    delimiter: char,
    start: usize,
    end: usize,
    positions: Vec<usize>,
}

#[derive(Debug, Default)]
struct StringLookaheadCache {
    outer_delim: Option<(usize, Option<usize>)>,
    colon: Option<(usize, Option<usize>)>,
    delims_and_brace: Option<(usize, Option<usize>)>,
    delims_and_openers: Option<(usize, Option<usize>)>,
    single_delim: [Option<(usize, Option<usize>)>; 4],
}

impl StringLookaheadCache {
    fn delim_slot(ch: char) -> Option<usize> {
        match ch {
            '"' => Some(0),
            '\'' => Some(1),
            '\u{201C}' => Some(2),
            '\u{201D}' => Some(3),
            _ => None,
        }
    }
}

struct StringParseState {
    missing_quotes: bool,
    doubled_quotes: bool,
    lstring_delimiter: char,
    outer_rstring_delimiter: char,
    low_smart_quote_depth: usize,
    string_acc: String,
    unmatched_delimiter: bool,
    closed_inner_delimiter: bool,
    pending_inline_container: bool,
    inline_container_stack: Vec<char>,
    object_value_has_no_future_delimiter: bool,
    lookahead_cache: StringLookaheadCache,
    object_value_unmatched_opening_braces: usize,
    regex_character_class_start: Option<usize>,
}

impl StringParseState {
    fn new() -> Self {
        Self {
            missing_quotes: false,
            doubled_quotes: false,
            lstring_delimiter: '"',
            outer_rstring_delimiter: '"',
            low_smart_quote_depth: 0,
            string_acc: String::new(),
            unmatched_delimiter: false,
            closed_inner_delimiter: false,
            pending_inline_container: false,
            inline_container_stack: Vec::new(),
            object_value_has_no_future_delimiter: false,
            lookahead_cache: StringLookaheadCache::default(),
            object_value_unmatched_opening_braces: 0,
            regex_character_class_start: None,
        }
    }

    #[inline]
    fn in_low_smart_quote_span(&self) -> bool {
        self.low_smart_quote_depth > 0
    }

    #[inline]
    fn active_rstring_delimiter(&self) -> char {
        if self.low_smart_quote_depth > 0 {
            '\0'
        } else {
            self.outer_rstring_delimiter
        }
    }

    #[inline]
    fn append_char(&mut self, ch: char) {
        self.string_acc.push(ch);
        match ch {
            '{' => self.object_value_unmatched_opening_braces += 1,
            '}' => {
                self.object_value_unmatched_opening_braces =
                    self.object_value_unmatched_opening_braces.saturating_sub(1);
            }
            '[' => self.regex_character_class_start = Some(self.string_acc.len()),
            ']' => self.regex_character_class_start = None,
            _ => {}
        }
    }

    fn append_str(&mut self, content: &str) {
        let base = self.string_acc.len();
        self.string_acc.push_str(content);
        for (offset, ch) in content.char_indices() {
            match ch {
                '{' => self.object_value_unmatched_opening_braces += 1,
                '}' => {
                    self.object_value_unmatched_opening_braces =
                        self.object_value_unmatched_opening_braces.saturating_sub(1);
                }
                '[' => self.regex_character_class_start = Some(base + offset + 1),
                ']' => self.regex_character_class_start = None,
                _ => {}
            }
        }
    }

    fn replace_trailing_backslash_char(&mut self, ch: char) {
        self.string_acc.pop();
        self.append_char(ch);
    }

    #[inline]
    fn ends_with_char(&self, ch: char) -> bool {
        self.string_acc.ends_with(ch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommaClassification {
    Container,
    Member,
    String,
    StringNoFutureDelimiter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyObjectRepair {
    Keep,
    NormalizedObject,
    Array,
}

/// Core single-pass O(n) repair parser over a borrowed `&str`.
pub struct RepairParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    context: JsonContext,
    deferred_contexts: Vec<ContextValue>,
    opts: ParserOptions,
    logger: Vec<RepairLogEntry>,
    has_tried_valid_json_suffix: bool,
    depth: usize,
    virtual_open_brace_at: Option<usize>,
    array_quote_scan: Option<ArrayQuoteScan>,
}

impl<'a> RepairParser<'a> {
    pub fn new(src: &'a str, opts: ParserOptions) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            context: JsonContext::default(),
            deferred_contexts: Vec::new(),
            opts,
            logger: Vec::new(),
            has_tried_valid_json_suffix: false,
            depth: 0,
            virtual_open_brace_at: None,
            array_quote_scan: None,
        }
    }

    pub fn parse(mut self) -> Result<(JsonValue, Vec<RepairLogEntry>), ParseError> {
        let val = self.parse_top_level()?;
        Ok((val, self.logger))
    }

    // -----------------------------------------------------------------------
    // UTF-8 byte-cursor primitives (O(1) ASCII fast paths, zero copies)
    // -----------------------------------------------------------------------

    #[inline]
    fn peek_at(&self, byte_pos: usize) -> Option<char> {
        let &b = self.bytes.get(byte_pos)?;
        if b < 0x80 {
            Some(b as char)
        } else {
            self.src[byte_pos..].chars().next()
        }
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        self.peek_at(self.pos)
    }

    #[inline]
    fn next_pos(&self, byte_pos: usize) -> usize {
        if byte_pos >= self.bytes.len() {
            return self.bytes.len();
        }
        let b = self.bytes[byte_pos];
        if b < 0x80 {
            byte_pos + 1
        } else {
            byte_pos
                + self.src[byte_pos..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8)
        }
    }

    #[inline]
    fn prev_pos(&self, byte_pos: usize) -> Option<usize> {
        if byte_pos == 0 {
            return None;
        }
        let mut p = byte_pos - 1;
        while p > 0 && (self.bytes[p] & 0xC0) == 0x80 {
            p -= 1;
        }
        Some(p)
    }

    #[inline]
    fn peek_prev(&self) -> Option<char> {
        self.prev_pos(self.pos).and_then(|p| self.peek_at(p))
    }

    #[inline]
    fn peek_next(&self) -> Option<char> {
        self.peek_at(self.next_pos(self.pos))
    }

    #[inline]
    fn advance_one(&mut self) {
        self.pos = self.next_pos(self.pos);
    }

    #[inline]
    fn step_back_one(&mut self) {
        if let Some(p) = self.prev_pos(self.pos) {
            self.pos = p;
        }
    }

    #[inline]
    fn scroll_ws(&self, mut byte_pos: usize) -> usize {
        while byte_pos < self.bytes.len() {
            let b = self.bytes[byte_pos];
            if b < 0x80 {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                    byte_pos += 1;
                } else {
                    break;
                }
            } else if let Some(ch) = self.src[byte_pos..].chars().next() {
                if ch.is_whitespace() {
                    byte_pos += ch.len_utf8();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        byte_pos
    }

    fn scroll_ws_back(&self, byte_pos: usize) -> Option<usize> {
        let mut p = byte_pos;
        loop {
            let ch = self.peek_at(p)?;
            if !is_py_whitespace(ch) {
                return Some(p);
            }
            p = self.prev_pos(p)?;
        }
    }

    #[inline]
    fn skip_ws(&mut self) {
        self.pos = self.scroll_ws(self.pos);
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            self.skip_ws();
            match self.peek() {
                Some('#') => self.skip_comment(),
                Some('/') if matches!(self.peek_next(), Some('/' | '*')) => self.skip_comment(),
                _ => return,
            }
        }
    }

    /// Advance from `start` until an unescaped occurrence of `target` (or `bytes.len()`).
    fn skip_to_char(&self, target: char, mut start: usize) -> usize {
        let mut backslashes: usize = 0;
        let len = self.bytes.len();
        if target.is_ascii() {
            let tb = target as u8;
            while start < len {
                let b = self.bytes[start];
                if b == b'\\' {
                    backslashes += 1;
                    start += 1;
                    continue;
                }
                if b == tb && backslashes % 2 == 0 {
                    return start;
                }
                backslashes = 0;
                start += 1;
            }
            return len;
        }
        while start < len {
            let b = self.bytes[start];
            if b < 0x80 {
                if b == b'\\' {
                    backslashes += 1;
                } else {
                    backslashes = 0;
                }
                start += 1;
                continue;
            }
            let ch = self.src[start..].chars().next().unwrap();
            if ch == target && backslashes % 2 == 0 {
                return start;
            }
            backslashes = 0;
            start += ch.len_utf8();
        }
        len
    }

    /// Advance from `start` until an unescaped occurrence of any char matching `pred`.
    fn skip_to_pred<F: Fn(char) -> bool>(&self, pred: F, mut start: usize) -> usize {
        let mut backslashes: usize = 0;
        let len = self.bytes.len();
        while start < len {
            let b = self.bytes[start];
            if b == b'\\' {
                backslashes += 1;
                start += 1;
                continue;
            }
            let (ch, step) = if b < 0x80 {
                (b as char, 1)
            } else {
                let c = self.src[start..].chars().next().unwrap();
                (c, c.len_utf8())
            };
            if pred(ch) && backslashes % 2 == 0 {
                return start;
            }
            backslashes = 0;
            start += step;
        }
        len
    }

    fn log(&mut self, text: impl Into<String>) {
        if !self.opts.logging {
            return;
        }
        // Build 10-char window before and after `self.pos`.
        let mut start = self.pos;
        for _ in 0..10 {
            if let Some(p) = self.prev_pos(start) {
                start = p;
            } else {
                break;
            }
        }
        let mut end = self.pos;
        for _ in 0..10 {
            if end < self.bytes.len() {
                end = self.next_pos(end);
            } else {
                break;
            }
        }
        self.logger.push(RepairLogEntry {
            text: text.into(),
            context: self.src[start..end].to_owned(),
        });
    }

    fn log_entries_append(&mut self, mut entries: Vec<RepairLogEntry>) {
        if self.opts.logging {
            self.logger.append(&mut entries);
        }
    }

    // -----------------------------------------------------------------------
    // Top-level parsing
    // -----------------------------------------------------------------------

    fn parse_top_level(&mut self) -> Result<JsonValue, ParseError> {
        let first = self.parse_json()?;
        if self.pos < self.bytes.len() {
            self.log("The parser returned early, checking if there's more json elements");
            let mut items = vec![first];
            while self.pos < self.bytes.len() {
                self.context.clear();
                self.deferred_contexts.clear();
                let is_comma_separated = self.next_top_level_value_is_comma_separated();
                let element_start = self.pos;
                let j = self.parse_json()?;
                if self.opts.strict && self.pos > element_start {
                    self.log(
                        "Multiple top-level JSON elements found in strict mode, raising an error",
                    );
                    return Err(ParseError::Strict(
                        "Multiple top-level JSON elements found in strict mode.".to_owned(),
                    ));
                }
                if j.is_truthy() {
                    if let Some(last) = items.last() {
                        if (!is_comma_separated && last.is_same_object(&j)) || !last.is_truthy() {
                            items.pop();
                        }
                    }
                    items.push(j);
                } else {
                    self.advance_one();
                }
            }
            if items.len() == 1 {
                self.log("There were no more elements, returning the element without the array");
                return Ok(items.pop().unwrap());
            }
            return Ok(JsonValue::Array(items));
        }
        Ok(first)
    }

    fn next_top_level_value_is_comma_separated(&self) -> bool {
        let idx = self.scroll_ws(self.pos);
        if self.peek_at(idx) == Some(',') {
            return true;
        }
        if let Some(prev) = self.prev_pos(self.pos) {
            if let Some(non_ws) = self.scroll_ws_back(prev) {
                return self.peek_at(non_ws) == Some(',');
            }
        }
        false
    }

    fn initial_container_has_non_comma_trailing_content(&self) -> bool {
        if self.pos != 0 {
            return true;
        }
        let mut containers: Vec<u8> = Vec::new();
        let mut in_string = false;
        let mut escaped = false;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            let b = bytes[i];
            if in_string {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' => in_string = true,
                b'{' => containers.push(b'}'),
                b'[' => containers.push(b']'),
                b'}' | b']' => {
                    if containers.pop() != Some(b) {
                        return false;
                    }
                    if containers.is_empty() {
                        let trailing = self.scroll_ws(i + 1);
                        return trailing < len && bytes[trailing] != b',';
                    }
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn try_parse_valid_json_value(&mut self) -> Option<JsonValue> {
        if !self.opts.try_valid_json_suffix
            || self.has_tried_valid_json_suffix
            || !self.context.is_empty()
        {
            return None;
        }
        self.has_tried_valid_json_suffix = true;
        let (val, end) = strict_raw_decode(self.src, self.pos, self.opts.int_max_str_digits)?;
        self.pos = end;
        Some(val)
    }

    fn try_parse_missing_opening_object(
        &mut self,
        delimiter: char,
    ) -> Result<Option<JsonValue>, ParseError> {
        // Check only whitespace precedes self.pos
        if self.scroll_ws(0) != self.pos {
            return Ok(None);
        }
        let after_open = self.next_pos(self.pos);
        let key_end = self.skip_to_char(delimiter, after_open);
        if self.peek_at(key_end).is_none() {
            return Ok(None);
        }
        let after_key = self.scroll_ws(self.next_pos(key_end));
        if self.peek_at(after_key) != Some(':') {
            return Ok(None);
        }
        let Some(last_byte) = self.prev_pos(self.bytes.len()) else {
            return Ok(None);
        };
        let Some(end_non_ws) = self.scroll_ws_back(last_byte) else {
            return Ok(None);
        };
        if self.peek_at(end_non_ws) != Some('}') {
            return Ok(None);
        }

        let mut candidate = String::with_capacity(self.src.len() + 1);
        candidate.push('{');
        candidate.push_str(self.src);
        let Some(value) = strict_parse_full(&candidate, self.opts.int_max_str_digits) else {
            return Ok(None);
        };

        if self.opts.strict {
            return Err(ParseError::Strict(
                "Missing opening object brace in strict mode.".to_owned(),
            ));
        }
        self.log("Inserted missing opening object brace");
        self.pos = self.bytes.len();
        Ok(Some(value))
    }

    fn parse_json(&mut self) -> Result<JsonValue, ParseError> {
        if !self.deferred_contexts.is_empty() {
            let deferred = std::mem::take(&mut self.deferred_contexts);
            let count = deferred.len();
            for ctx in deferred {
                self.context.push(ctx);
            }
            let res = self.parse_json();
            for _ in 0..count {
                self.context.pop();
            }
            return res;
        }

        let mut check_initial_quote = self.pos == 0 && self.context.is_empty();

        loop {
            if self.virtual_open_brace_at == Some(self.pos) {
                self.virtual_open_brace_at = None;
                return self.parse_object();
            }

            let Some(ch) = self.peek() else {
                return Ok(JsonValue::String(String::new()));
            };

            if self.opts.try_valid_json_suffix
                && matches!(ch, '{' | '[')
                && self.initial_container_has_non_comma_trailing_content()
            {
                if let Some(val) = self.try_parse_valid_json_value() {
                    return Ok(val);
                }
            }

            if ch == '{' {
                self.advance_one();
                return self.parse_object();
            }
            if ch == '[' {
                self.advance_one();
                return self.parse_array(']');
            }
            if ch == '(' {
                if !self.context.is_empty() || self.top_level_parenthesized_can_start_value() {
                    return self.parse_parenthesized();
                }
                self.advance_one();
                continue;
            }
            if !self.context.is_empty() && (is_string_delimiter(ch) || ch.is_alphabetic()) {
                return self.parse_string();
            }
            if !self.context.is_empty() && (ch.is_numeric() || matches!(ch, '-' | '.')) {
                return self.parse_number();
            }
            if matches!(ch, '#' | '/') {
                return self.parse_comment();
            }
            if is_string_delimiter(ch) && check_initial_quote {
                check_initial_quote = false;
                if let Some(val) = self.try_parse_missing_opening_object(ch)? {
                    return Ok(val);
                }
            }

            // Skip prose characters quickly at top level
            self.advance_one();
            if self.context.is_empty() {
                self.pos = self.find_next_top_level_start(self.pos, check_initial_quote);
            }
        }
    }

    fn find_next_top_level_start(&self, mut pos: usize, include_quotes: bool) -> usize {
        let len = self.bytes.len();
        while pos < len {
            let b = self.bytes[pos];
            if matches!(b, b'{' | b'[' | b'(' | b'#' | b'/') {
                return pos;
            }
            if include_quotes {
                if matches!(b, b'"' | b'\'') {
                    return pos;
                }
                if b >= 0x80 {
                    if let Some(ch) = self.src[pos..].chars().next() {
                        if matches!(ch, '\u{201C}' | '\u{201D}') {
                            return pos;
                        }
                        pos += ch.len_utf8();
                        continue;
                    }
                }
            }
            pos += 1;
        }
        len
    }

    // -----------------------------------------------------------------------
    // Parenthesized / Python tuple parsing
    // -----------------------------------------------------------------------

    fn parenthesized_is_explicit_tuple(&self) -> bool {
        let mut i = self.next_pos(self.pos);
        let len = self.bytes.len();
        let mut nested_parens: usize = 0;
        let mut square: usize = 0;
        let mut braces: usize = 0;
        let mut in_quote: Option<char> = None;
        let mut backslashes: usize = 0;
        let mut saw_top_level_content = false;

        while i < len {
            let ch = self.peek_at(i).unwrap();
            let step = ch.len_utf8();

            if ch == '\\' {
                backslashes += 1;
                i += step;
                continue;
            }
            if let Some(q) = in_quote {
                if ch == q && backslashes % 2 == 0 {
                    in_quote = None;
                }
                backslashes = 0;
                i += step;
                continue;
            }
            if is_string_delimiter(ch) && backslashes % 2 == 0 {
                in_quote = Some(ch);
                backslashes = 0;
                if nested_parens == 0 && square == 0 && braces == 0 {
                    saw_top_level_content = true;
                }
                i += step;
                continue;
            }
            backslashes = 0;

            let is_top = nested_parens == 0 && square == 0 && braces == 0;
            if is_top {
                if ch == ',' {
                    return true;
                }
                if ch == ')' {
                    return !saw_top_level_content;
                }
                if !is_py_whitespace(ch) {
                    saw_top_level_content = true;
                }
            }

            match ch {
                '(' => nested_parens += 1,
                ')' => nested_parens = nested_parens.saturating_sub(1),
                '[' => square += 1,
                ']' => square = square.saturating_sub(1),
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                _ => {}
            }
            i += step;
        }
        !saw_top_level_content
    }

    fn top_level_parenthesized_can_start_value(&self) -> bool {
        // Must have only whitespace before '(' on the current line.
        let mut p = self.prev_pos(self.pos);
        while let Some(idx) = p {
            let ch = self.peek_at(idx).unwrap();
            if matches!(ch, '\n' | '\r') {
                break;
            }
            if !is_py_whitespace(ch) {
                return false;
            }
            p = self.prev_pos(idx);
        }

        let inner_pos = self.scroll_ws(self.next_pos(self.pos));
        let Some(first_inner) = self.peek_at(inner_pos) else {
            return false;
        };

        let inner_slice = &self.src[inner_pos..];
        let starts_literal = |lit: &str| {
            inner_slice
                .get(..lit.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(lit))
        };
        if !matches!(first_inner, ')' | '{' | '[' | '(' | '-' | '.')
            && !is_string_delimiter(first_inner)
            && !first_inner.is_numeric()
            && !starts_literal("true")
            && !starts_literal("null")
            && !starts_literal("none")
            && !starts_literal("false")
        {
            return false;
        }

        // Scan to matching ')' and verify nothing non-whitespace follows on the same line.
        let mut i = self.next_pos(self.pos);
        let len = self.bytes.len();
        let mut nested_parens: isize = 0;
        let mut square: usize = 0;
        let mut braces: usize = 0;
        let mut in_quote: Option<char> = None;
        let mut backslashes: usize = 0;

        while i < len {
            let ch = self.peek_at(i).unwrap();
            let step = ch.len_utf8();

            if ch == '\\' {
                backslashes += 1;
                i += step;
                continue;
            }
            if let Some(q) = in_quote {
                if ch == q && backslashes % 2 == 0 {
                    in_quote = None;
                }
                backslashes = 0;
                i += step;
                continue;
            }
            if is_string_delimiter(ch) && backslashes % 2 == 0 {
                in_quote = Some(ch);
                backslashes = 0;
                i += step;
                continue;
            }
            backslashes = 0;

            let is_top = nested_parens == 0 && square == 0 && braces == 0;
            if ch == ')' && is_top {
                let mut trailer = i + step;
                while trailer < len {
                    let tch = self.peek_at(trailer).unwrap();
                    if matches!(tch, '\n' | '\r') {
                        return true;
                    }
                    if !is_py_whitespace(tch) {
                        return false;
                    }
                    trailer += tch.len_utf8();
                }
                return true;
            }

            match ch {
                '(' => nested_parens += 1,
                ')' => nested_parens -= 1,
                '[' => square += 1,
                ']' => square = square.saturating_sub(1),
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                _ => {}
            }
            i += step;
        }
        true
    }

    fn parse_parenthesized(&mut self) -> Result<JsonValue, ParseError> {
        let explicit_tuple = self.parenthesized_is_explicit_tuple();
        self.advance_one(); // '('
        let val = self.parse_array(')')?;
        if let JsonValue::Array(mut values) = val {
            if explicit_tuple || values.len() != 1 {
                Ok(JsonValue::Array(values))
            } else {
                Ok(values.pop().unwrap())
            }
        } else {
            Ok(val)
        }
    }

    // -----------------------------------------------------------------------
    // Comment parsing
    // -----------------------------------------------------------------------

    fn skip_comment(&mut self) {
        let Some(ch) = self.peek() else { return };
        if ch == '#' || (ch == '/' && self.peek_next() == Some('/')) {
            let start = self.pos;
            let stop_bracket = ch == '#' && self.context.contains(ContextValue::Array);
            let stop_brace = ch == '#' && self.context.contains(ContextValue::ObjectValue);
            let stop_colon = ch == '#' && self.context.contains(ContextValue::ObjectKey);
            while let Some(c) = self.peek() {
                if matches!(c, '\n' | '\r')
                    || (stop_bracket && c == ']')
                    || (stop_brace && c == '}')
                    || (stop_colon && c == ':')
                {
                    break;
                }
                self.advance_one();
            }
            if self.opts.logging {
                let comment = &self.src[start..self.pos];
                self.log(format!("Found line comment: {comment}, ignoring"));
            }
        } else if ch == '/' && self.peek_next() == Some('*') {
            let start = self.pos;
            self.advance_one();
            self.advance_one();
            let mut closed = false;
            while let Some(c) = self.peek() {
                if c == '*' && self.peek_next() == Some('/') {
                    self.advance_one();
                    self.advance_one();
                    closed = true;
                    break;
                }
                self.advance_one();
            }
            if !closed {
                self.log(
                    "Reached end-of-string while parsing block comment; unclosed block comment.",
                );
            }
            if self.opts.logging {
                let comment = &self.src[start..self.pos];
                self.log(format!("Found block comment: {comment}, ignoring"));
            }
        } else if ch == '/' {
            self.advance_one();
        }
    }

    fn parse_comment(&mut self) -> Result<JsonValue, ParseError> {
        loop {
            self.skip_comment();
            if !self.context.is_empty() {
                return Ok(JsonValue::String(String::new()));
            }
            self.skip_ws();
            if !matches!(self.peek(), Some('#' | '/')) {
                return self.parse_json();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Array parsing
    // -----------------------------------------------------------------------

    fn parse_array(&mut self, closing_delimiter: char) -> Result<JsonValue, ParseError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(ParseError::MaxDepth);
        }

        let array_is_object_value = self.context.current() == Some(ContextValue::ObjectValue);
        let mut closed_before_parent_member = false;
        let mut arr: Vec<JsonValue> = Vec::new();

        self.context.push(ContextValue::Array);
        let result = (|| -> Result<JsonValue, ParseError> {
            let mut last_char: Option<char>;
            loop {
                self.skip_whitespace_and_comments();
                if self.virtual_open_brace_at == Some(self.pos) {
                    self.virtual_open_brace_at = None;
                    let value = self.parse_object()?;
                    if !(value.is_strictly_empty()
                        && !matches!(self.peek(), Some(c) if c == closing_delimiter || c == ','))
                    {
                        arr.push(value);
                    }
                    continue;
                }

                let ch = self.peek();
                last_char = ch;
                match ch {
                    None => break,
                    Some(c) if c == closing_delimiter || c == '}' => break,
                    Some(',') => {
                        self.advance_one();
                        continue;
                    }
                    _ => {}
                }

                let ch = ch.unwrap();
                let value = if is_string_delimiter(ch) {
                    let quote_end = self.skip_to_char(ch, self.next_pos(self.pos));
                    let after_quote = self.scroll_ws(self.next_pos(quote_end));
                    if self.peek_at(after_quote) == Some(':') {
                        if array_is_object_value
                            && !arr.is_empty()
                            && arr.iter().all(|item| {
                                !matches!(item, JsonValue::Object(_) | JsonValue::Array(_))
                            })
                        {
                            self.log(
                                "Closed unclosed array before object member after scalar items",
                            );
                            closed_before_parent_member = true;
                            break;
                        }
                        self.parse_object()?
                    } else {
                        self.parse_string()?
                    }
                } else {
                    self.parse_json()?
                };

                if value.is_strictly_empty()
                    && !matches!(self.peek(), Some(c) if c == closing_delimiter || c == ',')
                {
                    self.advance_one();
                } else if matches!(&value, JsonValue::String(s) if s == "...")
                    && self.peek_prev() == Some('.')
                {
                    self.log("While parsing an array, found a stray '...'; ignoring it");
                } else {
                    arr.push(value);
                }
            }

            if last_char != Some(closing_delimiter) {
                self.log(format!(
                    "While parsing an array we missed the closing {closing_delimiter}, ignoring it"
                ));
            }
            if !closed_before_parent_member {
                self.advance_one();
            }
            Ok(JsonValue::Array(arr))
        })();

        self.context.pop();
        self.depth -= 1;
        result
    }

    // -----------------------------------------------------------------------
    // Object parsing
    // -----------------------------------------------------------------------

    fn merge_object_array_continuation(
        &mut self,
        obj: &mut JsonObject,
        row_scan: &mut (usize, Option<usize>, bool),
    ) -> Result<bool, ParseError> {
        if self.opts.strict {
            return Ok(false);
        }
        let has_prev_list = matches!(obj.last_value_mut(), Some(JsonValue::Array(_)));
        if !has_prev_list {
            return Ok(false);
        }

        self.advance_one(); // '['
        let new_val = self.parse_array(']')?;
        if let JsonValue::Array(new_array) = new_val {
            if let Some(JsonValue::Array(prev_value)) = obj.last_value_mut() {
                // Incremental row length scan
                let (checked, row_length, same_length) = row_scan;
                if *checked > prev_value.len() {
                    *checked = 0;
                    *row_length = None;
                    *same_length = true;
                }
                if *same_length {
                    for item in &prev_value[*checked..] {
                        if let JsonValue::Array(row) = item {
                            match *row_length {
                                None => *row_length = Some(row.len()),
                                Some(rl) if rl != row.len() => {
                                    *same_length = false;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                *checked = prev_value.len();
                let expected_len = if *same_length { *row_length } else { None };

                if let Some(exp) = expected_len.filter(|&e| e > 0) {
                    let mut tail = Vec::new();
                    while let Some(last) = prev_value.last() {
                        if matches!(last, JsonValue::Array(_)) {
                            break;
                        }
                        tail.push(prev_value.pop().unwrap());
                    }
                    if !tail.is_empty() {
                        *checked = 0;
                        *row_length = None;
                        *same_length = true;
                        tail.reverse();
                        if tail.len() % exp == 0 {
                            self.log("While parsing an object we found row values without an inner array, grouping them into rows");
                            let mut iter = tail.into_iter();
                            loop {
                                let chunk: Vec<JsonValue> = iter.by_ref().take(exp).collect();
                                if chunk.is_empty() {
                                    break;
                                }
                                prev_value.push(JsonValue::Array(chunk));
                            }
                        } else {
                            prev_value.extend(tail);
                        }
                    }
                    if !new_array.is_empty() {
                        if new_array
                            .iter()
                            .all(|item| matches!(item, JsonValue::Array(_)))
                        {
                            self.log("While parsing an object we found additional rows, appending them without flattening");
                            prev_value.extend(new_array);
                        } else {
                            prev_value.push(JsonValue::Array(new_array));
                        }
                    }
                } else if new_array.len() == 1 && matches!(new_array[0], JsonValue::Array(_)) {
                    if let Some(JsonValue::Array(inner)) = new_array.into_iter().next() {
                        prev_value.extend(inner);
                    }
                } else {
                    prev_value.extend(new_array);
                }
            }
        }

        self.skip_whitespace_and_comments();
        if self.peek() == Some(',') {
            self.advance_one();
        }
        self.skip_whitespace_and_comments();
        Ok(true)
    }

    fn parse_object_key(
        &mut self,
        obj: &mut JsonObject,
        row_scan: &mut (usize, Option<usize>, bool),
    ) -> Result<(String, usize), ParseError> {
        let mut key = String::new();
        let mut rollback_index = self.pos;
        self.context.push(ContextValue::ObjectKey);
        let res = (|| -> Result<(String, usize), ParseError> {
            while self.peek().is_some() {
                rollback_index = self.pos;
                if self.peek() == Some('[')
                    && key.is_empty()
                    && self.merge_object_array_continuation(obj, row_scan)?
                {
                    continue;
                }
                let raw_key = self.parse_string()?;
                key = match raw_key {
                    JsonValue::String(s) => s,
                    _ => String::new(),
                };
                if key.is_empty() {
                    self.skip_whitespace_and_comments();
                }
                if !key.is_empty() || matches!(self.peek(), Some(':' | '}')) {
                    if key.is_empty() && self.opts.strict {
                        self.log(
                            "Empty key found in strict mode while parsing object, raising an error",
                        );
                        return Err(ParseError::Strict(
                            "Empty key found in strict mode while parsing object.".to_owned(),
                        ));
                    }
                    break;
                }
            }
            Ok((key, rollback_index))
        })();
        self.context.pop();
        res
    }

    fn should_split_duplicate_object(&self, rollback_index: usize) -> bool {
        let prev_non_ws = self
            .prev_pos(rollback_index)
            .and_then(|p| self.scroll_ws_back(p))
            .and_then(|p| self.peek_at(p));
        let key_start = self.peek_at(rollback_index);
        let next_non_ws = self.peek_at(self.scroll_ws(self.pos));
        !(key_start.is_some_and(is_string_delimiter)
            && prev_non_ws == Some(',')
            && next_non_ws == Some(':'))
    }

    fn parse_object_value(&mut self) -> Result<JsonValue, ParseError> {
        self.context.push(ContextValue::ObjectValue);
        let res = (|| -> Result<JsonValue, ParseError> {
            self.skip_whitespace_and_comments();
            if let Some(c @ (',' | '}')) = self.peek() {
                self.log(format!(
                    "While parsing an object value we found a stray {c}, ignoring it"
                ));
                return Ok(JsonValue::String(String::new()));
            }
            self.parse_json()
        })();
        self.context.pop();
        res
    }

    fn strip_comments_for_empty_object_classification(body: &str) -> String {
        let mut stripped = String::with_capacity(body.len());
        let mut in_quote: Option<char> = None;
        let mut backslashes: usize = 0;
        let bytes = body.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        while i < len {
            let ch = if bytes[i] < 0x80 {
                bytes[i] as char
            } else {
                body[i..].chars().next().unwrap()
            };
            let step = ch.len_utf8();
            let next_ch = body.get(i + step..).and_then(|s| s.chars().next());

            if ch == '\\' {
                backslashes += 1;
                stripped.push(ch);
                i += step;
                continue;
            }
            if let Some(q) = in_quote {
                stripped.push(ch);
                if ch == q && backslashes % 2 == 0 {
                    in_quote = None;
                }
                backslashes = 0;
                i += step;
                continue;
            }
            if is_string_delimiter(ch) && backslashes % 2 == 0 {
                in_quote = Some(ch);
                stripped.push(ch);
                backslashes = 0;
                i += step;
                continue;
            }
            backslashes = 0;

            if ch == '#' || (ch == '/' && next_ch == Some('/')) {
                i += if ch == '/' { 2 } else { 1 };
                while i < len && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
                continue;
            }
            if ch == '/' && next_ch == Some('*') {
                i += 2;
                while i + 1 < len && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }

            stripped.push(ch);
            i += step;
        }
        stripped
    }

    fn classify_empty_object_repair(
        &mut self,
        start_index: usize,
    ) -> (EmptyObjectRepair, Option<String>) {
        let open_pos = start_index.saturating_sub(1);
        let end_pos = self.pos.min(self.bytes.len());
        let attempted_object = &self.src[open_pos..end_pos];
        let body_raw = attempted_object
            .get(1..)
            .unwrap_or("")
            .strip_suffix('}')
            .unwrap_or(attempted_object.get(1..).unwrap_or(""))
            .trim_start();
        if body_raw.is_empty() {
            return (EmptyObjectRepair::Keep, None);
        }
        if (body_raw.starts_with("\\\"") && body_raw.contains("\\\":"))
            || (body_raw.starts_with("\\'") && body_raw.contains("\\':"))
        {
            let normalized = attempted_object.replace("\\\"", "\"").replace("\\'", "'");
            self.log("Parsed object is empty but the input starts like an escaped object key, normalizing and reparsing it as an object");
            return (EmptyObjectRepair::NormalizedObject, Some(normalized));
        }

        let stripped = Self::strip_comments_for_empty_object_classification(body_raw);
        let body = stripped.trim_start();
        if body.is_empty() {
            return (EmptyObjectRepair::Keep, None);
        }

        let mut in_quote: Option<char> = None;
        let mut backslashes: usize = 0;
        for ch in body.chars() {
            if ch == '\\' {
                backslashes += 1;
                continue;
            }
            if let Some(q) = in_quote {
                if ch == q && backslashes % 2 == 0 {
                    in_quote = None;
                }
            } else if is_string_delimiter(ch) && backslashes % 2 == 0 {
                in_quote = Some(ch);
            } else if ch == ':' && backslashes % 2 == 0 {
                self.log("Parsed object is empty but the input still contains an object-style separator, keeping object repair");
                return (EmptyObjectRepair::Keep, None);
            }
            backslashes = 0;
        }
        (EmptyObjectRepair::Array, None)
    }

    fn repair_empty_object_result(
        &mut self,
        obj: &JsonObject,
        start_index: usize,
        ended_with_closing_brace: bool,
        post_eof_step: bool,
    ) -> Result<Option<JsonValue>, ParseError> {
        if !obj.is_empty() || self.pos < start_index {
            return Ok(None);
        }
        let char_span = self.src[start_index..self.pos.min(self.bytes.len())]
            .chars()
            .take(3)
            .count()
            + usize::from(post_eof_step);
        if char_span <= 2 {
            return Ok(None);
        }

        if ended_with_closing_brace {
            if let Some(prev) = self.prev_pos(self.pos) {
                if self.peek_at(prev) == Some('}') && prev >= start_index {
                    let body = &self.src[start_index..prev];
                    if Self::strip_comments_for_empty_object_classification(body)
                        .trim()
                        .is_empty()
                    {
                        return Ok(None);
                    }
                }
            }
        }

        if self.opts.strict {
            self.log(
                "Parsed object is empty but contains extra characters in strict mode, raising an error",
            );
            return Err(ParseError::Strict(
                "Parsed object is empty but contains extra characters in strict mode.".to_owned(),
            ));
        }

        let (repair_kind, normalized_opt) = self.classify_empty_object_repair(start_index);
        match repair_kind {
            EmptyObjectRepair::Keep => Ok(None),
            EmptyObjectRepair::NormalizedObject => {
                let normalized = normalized_opt.unwrap();
                let mut child = RepairParser::new(&normalized, self.opts);
                child.pos = 1; // skip leading '{'
                child.depth = self.depth;
                child.context.push(ContextValue::ObjectKey);
                let repaired = child.parse_object()?;
                self.log_entries_append(child.logger);
                self.deferred_contexts.push(ContextValue::ObjectKey);
                Ok(Some(repaired))
            }
            EmptyObjectRepair::Array => {
                self.log("Parsed object is empty, we will try to parse this as an array instead");
                self.pos = start_index;
                self.context.push(ContextValue::ObjectKey);
                let repaired = self.parse_array(']')?;
                self.context.pop();
                self.deferred_contexts.push(ContextValue::ObjectKey);
                Ok(Some(repaired))
            }
        }
    }

    fn complete_object_parse(&mut self, mut obj: JsonObject) -> Result<JsonValue, ParseError> {
        if !self.context.is_empty() {
            if self.peek() == Some('}')
                && !matches!(
                    self.context.current(),
                    Some(ContextValue::ObjectKey | ContextValue::ObjectValue)
                )
            {
                self.log("Found an extra closing brace that shouldn't be there, skipping it");
                self.advance_one();
            }
            return Ok(JsonValue::Object(obj));
        }

        self.skip_ws();
        if self.peek() == Some(',') {
            self.advance_one();
            self.skip_ws();
            if self.peek().is_some_and(is_string_delimiter) && !self.opts.strict {
                self.log("Found a comma and string delimiter after object closing brace, checking for additional key-value pairs");
                if let JsonValue::Object(additional) = self.parse_object()? {
                    obj.extend_from(additional);
                }
            }
        }

        Ok(JsonValue::Object(obj))
    }

    fn parse_object(&mut self) -> Result<JsonValue, ParseError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(ParseError::MaxDepth);
        }

        let mut obj = JsonObject::new();
        let start_index = self.pos;
        let parsing_object_value = self.context.current() == Some(ContextValue::ObjectValue);
        let mut row_scan: (usize, Option<usize>, bool) = (0, None, true);
        let mut split_duplicate = false;
        let mut ended_with_closing_brace = false;

        let res = (|| -> Result<JsonValue, ParseError> {
            loop {
                self.skip_whitespace_and_comments();
                let ch = self.peek();
                if ch.is_none() {
                    break;
                }
                if ch == Some('}') {
                    ended_with_closing_brace = true;
                    break;
                }
                if ch == Some(',') {
                    self.advance_one();
                    continue;
                }
                if ch == Some(':') {
                    self.log("While parsing an object we found a : before a key, ignoring");
                    self.advance_one();
                }

                let (key, rollback_index) = self.parse_object_key(&mut obj, &mut row_scan)?;
                if self.context.contains(ContextValue::Array) && obj.contains_key(&key) {
                    if self.opts.strict {
                        self.log(
                            "Duplicate key found in strict mode while parsing object, raising an error",
                        );
                        return Err(ParseError::Strict(
                            "Duplicate key found in strict mode while parsing object.".to_owned(),
                        ));
                    }
                    if !parsing_object_value {
                        if self.should_split_duplicate_object(rollback_index) {
                            self.log("While parsing an object we found a duplicate key, closing the object here and rolling back the index");
                            self.pos = rollback_index;
                            self.virtual_open_brace_at = Some(rollback_index);
                            split_duplicate = true;
                            break;
                        }
                        self.log("While parsing an object we found a duplicate key with a normal comma separator, keeping duplicate-key overwrite behavior");
                    }
                }

                self.skip_whitespace_and_comments();
                let ch = self.peek();
                if ch.is_none() || ch == Some('}') {
                    continue;
                }

                if ch != Some(':') {
                    if self.opts.strict {
                        self.log(
                            "Missing ':' after key in strict mode while parsing object, raising an error",
                        );
                        return Err(ParseError::Strict(
                            "Missing ':' after key in strict mode while parsing object.".to_owned(),
                        ));
                    }
                    self.log("While parsing an object we missed a : after a key");
                }

                self.advance_one();
                let value = self.parse_object_value()?;

                if value.is_empty_string()
                    && self.opts.strict
                    && !self.peek_prev().is_some_and(is_string_delimiter)
                {
                    self.log(
                        "Parsed value is empty in strict mode while parsing object, raising an error",
                    );
                    return Err(ParseError::Strict(
                        "Parsed value is empty in strict mode while parsing object.".to_owned(),
                    ));
                }

                obj.insert(key, value);

                if matches!(self.peek(), Some(',' | '\'' | '"')) {
                    self.advance_one();
                }
                if self.peek() == Some(']') && self.context.contains(ContextValue::Array) {
                    self.log("While parsing an object we found a closing array bracket, closing the object here and rolling back the index");
                    self.step_back_one();
                    break;
                }
            }

            let mut post_eof_step = false;
            if !split_duplicate {
                if self.pos >= self.bytes.len() {
                    post_eof_step = true;
                } else {
                    self.advance_one();
                }
            }

            if let Some(repaired) = self.repair_empty_object_result(
                &obj,
                start_index,
                ended_with_closing_brace,
                post_eof_step,
            )? {
                return Ok(repaired);
            }

            self.complete_object_parse(obj)
        })();

        self.depth -= 1;
        res
    }

    // -----------------------------------------------------------------------
    // Number parsing
    // -----------------------------------------------------------------------

    fn skip_stray_number_after_commas(&mut self) {
        let mut p = self.next_pos(self.next_pos(self.pos));
        p = self.scroll_ws(p);
        let digit_start = p;
        while let Some(c) = self.peek_at(p) {
            if c.is_ascii_digit() {
                p += 1;
            } else {
                break;
            }
        }
        if p == digit_start {
            return;
        }
        p = self.scroll_ws(p);
        if self.peek_at(p) != Some(',') {
            return;
        }
        let next_p = self.scroll_ws(p + 1);
        if matches!(self.peek_at(next_p), Some('"' | '\'')) {
            self.log("Discarded stray number between object fields");
            self.pos = p;
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, ParseError> {
        let number_start = self.pos;
        let mut number_str = String::new();
        let is_array = self.context.current() == Some(ContextValue::Array);

        while let Some(ch) = self.peek() {
            let valid_num_char = matches!(ch, '0'..='9' | '-' | '.' | 'e' | 'E' | '/' | ',' | '_')
                || (ch == '+' && number_str.ends_with(['e', 'E']));
            if !valid_num_char || (is_array && ch == ',') {
                break;
            }
            if self.context.current() == Some(ContextValue::ObjectValue)
                && ch == ','
                && self.peek_next() == Some(',')
            {
                self.log("Found consecutive commas after an object number");
                if self.opts.strict {
                    return Err(ParseError::Strict(
                        "Consecutive commas after an object number in strict mode.".to_owned(),
                    ));
                }
                self.skip_stray_number_after_commas();
                break;
            }
            if ch != '_' {
                number_str.push(ch);
            }
            self.advance_one();
        }

        if self.peek().is_some_and(char::is_alphabetic) {
            self.pos = number_start;
            return self.parse_string();
        }

        let trailing_comma = number_str.ends_with(',');
        if trailing_comma {
            number_str.pop();
            self.step_back_one();
        }

        let mut repaired_exponent = false;
        if !number_str.is_empty() {
            let bytes = number_str.as_bytes();
            let mut exp_idx = bytes.len() - 1;
            if matches!(bytes[exp_idx], b'+' | b'-') && exp_idx > 0 {
                exp_idx -= 1;
            }
            if exp_idx > 0 && matches!(bytes[exp_idx], b'e' | b'E') {
                let prefix = &number_str[..exp_idx];
                if prefix.parse::<f64>().is_ok() {
                    self.log("Discarded dangling exponent from number");
                    if self.opts.strict {
                        return Err(ParseError::Strict(
                            "Dangling exponent in strict mode.".to_owned(),
                        ));
                    }
                    number_str.truncate(exp_idx);
                    repaired_exponent = true;
                }
            }
        }

        if !repaired_exponent && !trailing_comma && number_str.ends_with(['+', '-', 'e', 'E', '/'])
        {
            number_str.pop();
            self.step_back_one();
        }

        if number_str.contains(',') {
            return Ok(JsonValue::String(number_str));
        }
        if number_str.contains(['.', 'e', 'E']) {
            return match number_str.parse::<f64>() {
                Ok(f) => Ok(JsonValue::Float(f)),
                Err(_) => Ok(JsonValue::String(number_str)),
            };
        }
        if let Ok(i) = number_str.parse::<i64>() {
            return Ok(JsonValue::Int(i));
        }
        // Check if valid arbitrary-precision integer (optional leading '-' followed by digits)
        let digits_part = number_str.strip_prefix('-').unwrap_or(&number_str);
        if !digits_part.is_empty() && digits_part.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(JsonValue::BigInt(number_str));
        }
        Ok(JsonValue::String(number_str))
    }

    // -----------------------------------------------------------------------
    // String parsing (O(n) with cached lookaheads & ASCII bulk-slice fast path)
    // -----------------------------------------------------------------------

    fn try_parse_simple_quoted_string(&mut self) -> Option<String> {
        if self.peek() != Some('"') {
            return None;
        }
        let start = self.pos + 1;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut end = start;
        while end < len {
            let b = bytes[end];
            if b == b'"' {
                break;
            }
            if matches!(b, b'\\' | b'\n' | b'\r') {
                return None;
            }
            end += 1;
        }
        if end >= len {
            return None;
        }

        let next_pos = self.scroll_ws(end + 1);
        let next_ch = self.peek_at(next_pos);
        match self.context.current() {
            Some(ContextValue::ObjectKey) => {
                if next_ch != Some(':') {
                    return None;
                }
            }
            Some(ContextValue::ObjectValue) => {
                if !matches!(next_ch, Some(',' | '}') | None) {
                    return None;
                }
            }
            Some(ContextValue::Array) => {
                if !matches!(next_ch, Some(',' | ']') | None) {
                    return None;
                }
            }
            None => {
                if next_ch.is_some() {
                    return None;
                }
            }
        }

        let value = self.src[start..end].to_owned();
        self.pos = end + 1;
        Some(value)
    }

    fn parse_boolean_or_null(&mut self) -> Option<JsonValue> {
        let rest = &self.src[self.pos..];
        let first = rest.chars().next()?.to_ascii_lowercase();
        let candidates: [(&str, Option<bool>); 4] = [
            ("true", Some(true)),
            ("false", Some(false)),
            ("null", None),
            ("none", None),
        ];
        for (lit, bool_val) in candidates {
            if first != lit.as_bytes()[0] as char {
                continue;
            }
            if rest.len() >= lit.len()
                && rest.is_char_boundary(lit.len())
                && rest[..lit.len()].eq_ignore_ascii_case(lit)
            {
                let after_pos = self.pos + lit.len();
                let next_ch = self.peek_at(after_pos);
                if next_ch.is_none()
                    || next_ch.is_some_and(is_py_whitespace)
                    || matches!(next_ch, Some(',' | ')' | ']' | '}'))
                {
                    self.pos = after_pos;
                    if lit == "none" {
                        self.log("Converted unquoted Python None literal to JSON null");
                    }
                    return Some(match bool_val {
                        Some(b) => JsonValue::Bool(b),
                        None => JsonValue::Null,
                    });
                }
            }
        }
        None
    }

    fn parse_json_llm_block(&mut self) -> Result<Option<JsonValue>, ParseError> {
        if self.src[self.pos..].starts_with("```json") {
            let tick_pos = self.skip_to_char('`', self.pos + 7);
            if self.src[tick_pos..].starts_with("```") {
                self.pos += 7;
                return self.parse_json().map(Some);
            }
        }
        Ok(None)
    }

    fn only_whitespace_between(&self, start: usize, end: usize) -> bool {
        let mut p = start;
        while p < end {
            let ch = self.peek_at(p).unwrap();
            if !is_py_whitespace(ch) {
                return false;
            }
            p += ch.len_utf8();
        }
        true
    }

    fn handle_doubled_quote_entry(
        &mut self,
        state: &mut StringParseState,
    ) -> Result<Option<JsonValue>, ParseError> {
        let next1 = self.peek_next();
        if (self.context.current() == Some(ContextValue::ObjectKey) && next1 == Some(':'))
            || (self.context.current() == Some(ContextValue::ObjectValue)
                && matches!(next1, Some(',' | '}')))
            || (self.context.current() == Some(ContextValue::Array)
                && matches!(next1, Some(',' | ']')))
        {
            self.advance_one();
            return Ok(Some(JsonValue::String(String::new())));
        }
        if next1 == Some(state.lstring_delimiter) {
            self.log(
                "While parsing a string, we found a doubled quote and then a quote again, ignoring it",
            );
            if self.opts.strict {
                return Err(ParseError::Strict(
                    "Found doubled quotes followed by another quote.".to_owned(),
                ));
            }
            return Ok(Some(JsonValue::String(String::new())));
        }

        let rdelim = state.outer_rstring_delimiter;
        let i_pos = self.skip_to_char(rdelim, self.next_pos(self.pos));
        if self.peek_at(self.next_pos(i_pos)) == Some(rdelim) {
            self.log("While parsing a string, we found a valid starting doubled quote");
            state.doubled_quotes = true;
            self.advance_one();
        } else {
            if self.peek_at(i_pos) == Some(rdelim) {
                let outer_q = self.skip_to_char(rdelim, self.next_pos(i_pos));
                let after_outer_pos = self.scroll_ws(self.next_pos(outer_q));
                let after_outer = self.peek_at(after_outer_pos);
                if self.context.current() == Some(ContextValue::ObjectValue)
                    && !self.only_whitespace_between(self.next_pos(self.pos), i_pos)
                    && self.peek_at(outer_q) == Some(rdelim)
                    && matches!(after_outer, Some(',' | '}') | None)
                {
                    self.log("While parsing a string, we found a leading quote that starts a quoted span, keeping it");
                    state.append_char(state.lstring_delimiter);
                    state.unmatched_delimiter = true;
                    self.advance_one();
                    return Ok(None);
                }
            }
            let ws_pos = self.scroll_ws(self.next_pos(self.pos));
            let next_c = self.peek_at(ws_pos);
            if next_c.is_some_and(|c| is_string_delimiter(c) || matches!(c, '{' | '[')) {
                self.log("While parsing a string, we found a doubled quote but also another quote afterwards, ignoring it");
                if self.opts.strict {
                    return Err(ParseError::Strict(
                        "Found doubled quotes followed by another quote while parsing a string."
                            .to_owned(),
                    ));
                }
                self.advance_one();
                return Ok(Some(JsonValue::String(String::new())));
            }
            if !matches!(next_c, Some(',' | ']' | '}')) {
                self.log("While parsing a string, we found a doubled quote but it was a mistake, removing one quote");
                self.advance_one();
            }
        }
        Ok(None)
    }

    fn cached_skip_single(
        &self,
        slot: &mut Option<(usize, Option<usize>)>,
        target: char,
        start: usize,
    ) -> usize {
        if let Some((cached_start, cached_match)) = *slot {
            match cached_match {
                None if start >= cached_start => return self.bytes.len(),
                Some(m) if cached_start <= start && start <= m => return m,
                _ => {}
            }
        }
        let match_pos = self.skip_to_char(target, start);
        if match_pos >= self.bytes.len() {
            *slot = Some((start, None));
            return self.bytes.len();
        }
        if match_pos == 0 || self.bytes[match_pos - 1] != b'\\' {
            *slot = Some((start, Some(match_pos)));
        }
        match_pos
    }

    fn cached_skip_pred<F: Fn(char) -> bool>(
        &self,
        slot: &mut Option<(usize, Option<usize>)>,
        pred: F,
        start: usize,
    ) -> usize {
        if let Some((cached_start, cached_match)) = *slot {
            match cached_match {
                None if start >= cached_start => return self.bytes.len(),
                Some(m) if cached_start <= start && start <= m => return m,
                _ => {}
            }
        }
        let match_pos = self.skip_to_pred(pred, start);
        if match_pos >= self.bytes.len() {
            *slot = Some((start, None));
            return self.bytes.len();
        }
        if match_pos == 0 || self.bytes[match_pos - 1] != b'\\' {
            *slot = Some((start, Some(match_pos)));
        }
        match_pos
    }

    fn cached_skip_delim(
        &self,
        cache: &mut StringLookaheadCache,
        delim: char,
        start: usize,
    ) -> usize {
        if let Some(idx) = StringLookaheadCache::delim_slot(delim) {
            self.cached_skip_single(&mut cache.single_delim[idx], delim, start)
        } else {
            self.skip_to_char(delim, start)
        }
    }

    fn bare_key_is_followed_by_colon(&self, mut key_pos: usize) -> bool {
        let Some(first) = self.peek_at(key_pos) else {
            return false;
        };
        if !(first.is_alphanumeric() || first == '_') {
            return false;
        }
        while let Some(c) = self.peek_at(key_pos) {
            if !(c.is_alphanumeric() || matches!(c, '_' | '-')) {
                break;
            }
            key_pos += c.len_utf8();
        }
        let colon_pos = self.scroll_ws(key_pos);
        self.peek_at(colon_pos) == Some(':')
    }

    fn scroll_comment_prefixed_member_start(&self, mut p: usize) -> usize {
        p = self.scroll_ws(p);
        loop {
            match self.peek_at(p) {
                Some('#') => {
                    while let Some(c) = self.peek_at(p) {
                        if matches!(c, '\n' | '\r') {
                            break;
                        }
                        p += c.len_utf8();
                    }
                    p = self.scroll_ws(p);
                }
                Some('/') => {
                    let next = self.peek_at(p + 1);
                    if next == Some('/') {
                        p += 2;
                        while let Some(c) = self.peek_at(p) {
                            if matches!(c, '\n' | '\r') {
                                break;
                            }
                            p += c.len_utf8();
                        }
                        p = self.scroll_ws(p);
                    } else if next == Some('*') {
                        p += 2;
                        while p < self.bytes.len() {
                            if self.bytes[p] == b'*' && self.bytes.get(p + 1) == Some(&b'/') {
                                p += 2;
                                break;
                            }
                            p += 1;
                        }
                        p = self.scroll_ws(p);
                    } else {
                        return p;
                    }
                }
                _ => return p,
            }
        }
    }

    fn object_member_starts_at(&self, member_pos: usize) -> bool {
        let Some(ch) = self.peek_at(member_pos) else {
            return false;
        };
        if ch == '}' {
            return false;
        }
        if is_string_delimiter(ch) {
            let end_delim = matching_string_delimiter(ch);
            let key_end = self.skip_to_char(end_delim, self.next_pos(member_pos));
            if self.peek_at(key_end) != Some(end_delim) {
                return false;
            }
            let after_key = self.scroll_ws(self.next_pos(key_end));
            return self.peek_at(after_key) == Some(':');
        }
        if ch.is_alphanumeric() || ch == '_' {
            return self.bare_key_is_followed_by_colon(member_pos);
        }
        false
    }

    fn quoted_object_member_follows(&self, quote_pos: usize) -> bool {
        let comma_pos = self.scroll_ws(self.next_pos(quote_pos));
        if self.peek_at(comma_pos) != Some(',') {
            return false;
        }
        let next_member = self.scroll_comment_prefixed_member_start(comma_pos + 1);
        self.object_member_starts_at(next_member)
    }

    fn starts_nested_inline_container(&self, opener_pos: usize) -> bool {
        let Some(opening) = self.peek_at(opener_pos) else {
            return false;
        };
        let mut p = self.prev_pos(opener_pos);
        while let Some(idx) = p {
            if idx < self.pos {
                break;
            }
            let prev_ch = self.peek_at(idx).unwrap();
            if !is_py_whitespace(prev_ch) {
                if is_inline_opener(prev_ch) {
                    return true;
                }
                if !matches!(prev_ch, ',' | ':') {
                    return false;
                }
                let next_idx = self.scroll_ws(self.next_pos(opener_pos));
                let next_ch = self.peek_at(next_idx);
                if matches!(opening, '[' | '(') {
                    return next_ch.is_some_and(|c| {
                        matches!(c, ']' | ')' | '-' | 't' | 'f' | 'n')
                            || is_string_delimiter(c)
                            || is_inline_opener(c)
                            || c.is_numeric()
                    });
                }
                if opening != '{' {
                    return false;
                }
                if next_ch.is_some_and(|c| c == '}' || is_string_delimiter(c)) {
                    return true;
                }
                return prev_ch == ':' && self.bare_key_is_followed_by_colon(next_idx);
            }
            p = self.prev_pos(idx);
        }
        true
    }

    fn skip_inline_container(&self, start_pos: usize) -> Option<usize> {
        let opening = self.peek_at(start_pos)?;
        let Some(closing) = inline_closing_for(opening) else {
            return Some(start_pos);
        };
        let mut stack = vec![closing];
        let mut i = self.next_pos(start_pos);
        while !stack.is_empty() {
            let ch = self.peek_at(i)?;
            if is_string_delimiter(ch) {
                let end_delim = matching_string_delimiter(ch);
                i = self.skip_to_char(end_delim, self.next_pos(i));
                if self.peek_at(i) != Some(end_delim) {
                    return None;
                }
            } else if let Some(inner_close) = inline_closing_for(ch) {
                if self.starts_nested_inline_container(i) {
                    stack.push(inner_close);
                }
            } else if Some(ch) == stack.last().copied() {
                stack.pop();
                if stack.is_empty() {
                    return Some(self.next_pos(i));
                }
            }
            i = self.next_pos(i);
        }
        None
    }

    fn post_fence_container_starts_next_member(&self, container_end: usize) -> bool {
        let after = self.scroll_ws(container_end);
        match self.peek_at(after) {
            Some('}') | None => true,
            Some(',') => {
                let next_member = self.scroll_comment_prefixed_member_start(after + 1);
                matches!(self.peek_at(next_member), Some('}') | None)
                    || self.object_member_starts_at(next_member)
            }
            _ => false,
        }
    }

    fn brace_before_code_fence_belongs_to_string(
        &self,
        state: &mut StringParseState,
        fence_pos: usize,
    ) -> bool {
        let mut quote_search = fence_pos + 3;
        let next_content = self.scroll_comment_prefixed_member_start(quote_search);
        let mut keep_post_fence = false;
        if self.peek_at(next_content).is_some_and(is_inline_opener) {
            if let Some(container_end) = self.skip_inline_container(next_content) {
                if self.post_fence_container_starts_next_member(container_end) {
                    return false;
                }
                keep_post_fence = true;
                quote_search = container_end;
            }
        }

        let outer = state.outer_rstring_delimiter;
        let mut q = self.skip_to_char(outer, quote_search);
        while self.peek_at(q) == Some(outer) {
            let after_q = self.scroll_ws(self.next_pos(q));
            if matches!(self.peek_at(after_q), Some(',' | '}' | ']') | None) {
                if keep_post_fence {
                    state.pending_inline_container = true;
                }
                return true;
            }
            q = self.skip_to_char(outer, self.next_pos(q));
        }
        false
    }

    fn bare_member_has_recoverable_value(
        &self,
        cache: &mut StringLookaheadCache,
        value_pos: usize,
    ) -> bool {
        let vstart = self.scroll_ws(value_pos);
        let Some(vch) = self.peek_at(vstart) else {
            return false;
        };
        if is_string_delimiter(vch) || matches!(vch, '{' | '[' | '-') || vch.is_numeric() {
            return true;
        }
        let rest = &self.src[vstart..];
        for lit in ["true", "false", "null"] {
            if rest.starts_with(lit) {
                let end_ch = self.peek_at(vstart + lit.len());
                if end_ch.is_none()
                    || end_ch.is_some_and(is_py_whitespace)
                    || matches!(end_ch, Some(',' | '}' | ']'))
                {
                    return true;
                }
            }
        }
        let end_pos = self.cached_skip_pred(
            &mut cache.delims_and_brace,
            |c| is_string_delimiter(c) || c == '}',
            vstart,
        );
        self.peek_at(end_pos) == Some('}')
    }

    fn classify_object_value_comma(&self, cache: &mut StringLookaheadCache) -> CommaClassification {
        let next_pos = self.scroll_ws(self.next_pos(self.pos));
        let Some(next_c) = self.peek_at(next_pos) else {
            return CommaClassification::Member;
        };
        if next_c == '}' {
            return CommaClassification::Member;
        }

        if is_string_delimiter(next_c) {
            let key_end = self.cached_skip_delim(cache, next_c, self.next_pos(next_pos));
            if self.peek_at(key_end).is_none() {
                return CommaClassification::String;
            }
            let after = self.scroll_ws(self.next_pos(key_end));
            return if self.peek_at(after) == Some(':') {
                CommaClassification::Member
            } else {
                CommaClassification::String
            };
        }

        if next_c == '`' {
            let mut p = next_pos + 1;
            while let Some(c) = self.peek_at(p) {
                if !(c.is_alphanumeric() || matches!(c, '_' | '-')) {
                    break;
                }
                p += c.len_utf8();
            }
            p = self.scroll_ws(p);
            return if self.peek_at(p) == Some(':') {
                CommaClassification::Member
            } else {
                CommaClassification::String
            };
        }

        if next_c.is_alphanumeric() || next_c == '_' {
            let mut p = next_pos;
            while let Some(c) = self.peek_at(p) {
                if !(c.is_alphanumeric() || matches!(c, '_' | '-')) {
                    break;
                }
                p += c.len_utf8();
            }
            p = self.scroll_ws(p);
            if self.peek_at(p) == Some(':') && self.bare_member_has_recoverable_value(cache, p + 1)
            {
                return CommaClassification::Member;
            }
        }

        if matches!(next_c, '{' | '[') {
            return CommaClassification::Container;
        }

        let next_special_pos = self.cached_skip_pred(
            &mut cache.delims_and_openers,
            |c| is_string_delimiter(c) || matches!(c, '{' | '['),
            next_pos,
        );
        let Some(next_special) = self.peek_at(next_special_pos) else {
            return CommaClassification::StringNoFutureDelimiter;
        };
        if matches!(next_special, '{' | '[') {
            return CommaClassification::String;
        }
        let key_end = self.cached_skip_delim(cache, next_special, self.next_pos(next_special_pos));
        if self.peek_at(key_end).is_none() {
            return CommaClassification::String;
        }
        let after = self.scroll_ws(self.next_pos(key_end));
        if self.peek_at(after) == Some(':') {
            CommaClassification::Member
        } else {
            CommaClassification::String
        }
    }

    fn update_inline_container_stack(
        ch: char,
        pending: bool,
        stack: &mut Vec<char>,
    ) -> (bool, bool) {
        let mut pending_out = pending;
        if matches!(ch, '{' | '[') {
            if pending_out {
                stack.push(ch);
                return (false, false);
            }
            if !stack.is_empty() {
                stack.push(ch);
            }
        }
        if let Some(&top) = stack.last() {
            if (ch == '}' && top == '{') || (ch == ']' && top == '[') {
                stack.pop();
                return (pending_out, true);
            }
        }
        pending_out = pending;
        (pending_out, false)
    }

    fn object_value_brace_ends_string(&mut self, state: &mut StringParseState) -> bool {
        let mut rstring_delimiter_missing = true;
        self.skip_ws();
        if self.peek_next() == Some('\\') {
            rstring_delimiter_missing = false;
        }
        let outer = state.outer_rstring_delimiter;
        let i_pos = self.cached_skip_single(
            &mut state.lookahead_cache.outer_delim,
            outer,
            self.next_pos(self.pos),
        );
        if self.peek_at(i_pos).is_some() {
            let after_i = self.scroll_ws(self.next_pos(i_pos));
            let next_c = self.peek_at(after_i);
            if matches!(next_c, None | Some(',' | '}')) {
                rstring_delimiter_missing = false;
            } else {
                let l_pos = self.skip_to_char(state.lstring_delimiter, after_i);
                if self.peek_at(l_pos).is_none() {
                    rstring_delimiter_missing = false;
                } else {
                    let after_l = self.scroll_ws(self.next_pos(l_pos));
                    if let Some(c) = self.peek_at(after_l) {
                        if c != ':' {
                            rstring_delimiter_missing = false;
                        }
                    }
                }
            }
        } else {
            let colon_pos = self.cached_skip_single(
                &mut state.lookahead_cache.colon,
                ':',
                self.next_pos(self.pos),
            );
            if self.peek_at(colon_pos).is_some() {
                return true;
            }
            let ws_after = self.scroll_ws(self.next_pos(self.pos));
            let brace_pos = self.skip_to_char('}', ws_after);
            if brace_pos > ws_after && self.src[ws_after..brace_pos].chars().take(2).count() > 1 {
                rstring_delimiter_missing = false;
            }
        }
        if rstring_delimiter_missing {
            self.log("While parsing a string missing the left delimiter in object value context, we found a , or } and we couldn't determine that a right delimiter was present. Stopping here");
        }
        rstring_delimiter_missing
    }

    fn normalize_escape_sequence(
        &mut self,
        state: &mut StringParseState,
        ch: char,
    ) -> (bool, Option<char>) {
        self.log("Found a stray escape sequence, normalizing it");
        let active_delim = state.active_rstring_delimiter();
        if state.in_low_smart_quote_span() && ch == '"' {
            state.replace_trailing_backslash_char(ch);
            state.low_smart_quote_depth -= 1;
            self.advance_one();
            return (true, self.peek());
        }
        if ch == '\\' {
            let run_start = self.pos - 1;
            let mut run_end = self.pos + 1;
            while run_end < self.bytes.len() && self.bytes[run_end] == b'\\' {
                run_end += 1;
            }
            let run_length = run_end - run_start;
            let next_ch = self.peek_at(run_end);
            let after_quote = self.peek_at(self.scroll_ws(self.next_pos(run_end)));
            if run_length % 2 == 0
                && (next_ch != Some(active_delim)
                    || matches!(after_quote, Some(',' | ':' | '}' | ']') | None))
            {
                let half = run_length / 2;
                state.string_acc.pop();
                for _ in 0..half {
                    state.string_acc.push('\\');
                }
                self.pos = run_end;
                return (true, self.peek());
            }
        }
        if ch == active_delim || matches!(ch, 't' | 'n' | 'r' | 'b' | '\\') {
            let replacement = match ch {
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                'b' => '\x08',
                other => other,
            };
            state.replace_trailing_backslash_char(replacement);
            self.advance_one();
            let mut next_ch = self.peek();
            while let Some(nc) = next_ch {
                if state.ends_with_char('\\') && (nc == active_delim || nc == '\\') {
                    state.replace_trailing_backslash_char(nc);
                    self.advance_one();
                    next_ch = self.peek();
                } else {
                    break;
                }
            }
            return (true, next_ch);
        }
        if matches!(ch, 'u' | 'x') {
            let num_chars = if ch == 'u' { 4 } else { 2 };
            let hex_start = self.pos + 1;
            let hex_end = hex_start + num_chars;
            if hex_end <= self.bytes.len()
                && self.bytes[hex_start..hex_end]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
            {
                let hex_str = &self.src[hex_start..hex_end];
                if let Ok(code) = u32::from_str_radix(hex_str, 16) {
                    // Handle UTF-16 surrogate pairs for \uXXXX\uYYYY
                    if ch == 'u'
                        && (0xD800..=0xDBFF).contains(&code)
                        && hex_end + 6 <= self.bytes.len()
                        && self.bytes[hex_end] == b'\\'
                        && self.bytes[hex_end + 1] == b'u'
                        && self.bytes[hex_end + 2..hex_end + 6]
                            .iter()
                            .all(u8::is_ascii_hexdigit)
                    {
                        if let Ok(low) =
                            u32::from_str_radix(&self.src[hex_end + 2..hex_end + 6], 16)
                        {
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x1_0000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                if let Some(decoded) = char::from_u32(cp) {
                                    self.log("Found a unicode escape sequence, normalizing it");
                                    state.replace_trailing_backslash_char(decoded);
                                    self.pos = hex_end + 6;
                                    return (true, self.peek());
                                }
                            }
                        }
                    }
                    if let Some(decoded) = char::from_u32(code) {
                        self.log("Found a unicode escape sequence, normalizing it");
                        state.replace_trailing_backslash_char(decoded);
                        self.pos = hex_end;
                        return (true, self.peek());
                    }
                }
            }
        } else if ch == '\u{201E}' || (is_string_delimiter(ch) && ch != active_delim) {
            self.log(
                "Found a delimiter that was escaped but shouldn't be escaped, removing the escape",
            );
            state.replace_trailing_backslash_char(ch);
            self.advance_one();
            return (true, self.peek());
        }
        (false, Some(ch))
    }

    fn quote_belongs_to_regex_character_class(&self, state: &StringParseState) -> bool {
        let Some(start) = state.regex_character_class_start else {
            return false;
        };
        if state.string_acc[start..].chars().any(is_py_whitespace) {
            return false;
        }
        let close_pos = self.skip_to_char(']', self.next_pos(self.pos));
        self.peek_at(close_pos) == Some(']')
    }

    fn array_quotes_pair_up(&mut self, delimiter: char, quote_pos: usize) -> bool {
        let needs_rescan = match self.array_quote_scan {
            Some(ref scan) => {
                !(scan.delimiter == delimiter && scan.start <= quote_pos && quote_pos < scan.end)
            }
            None => true,
        };
        if needs_rescan {
            let mut positions = Vec::new();
            let mut i = quote_pos;
            loop {
                i = self.skip_to_pred(|c| c == delimiter || c == ']', self.next_pos(i));
                if self.peek_at(i) != Some(delimiter) {
                    break;
                }
                positions.push(i);
            }
            self.array_quote_scan = Some(ArrayQuoteScan {
                delimiter,
                start: quote_pos,
                end: i,
                positions,
            });
        }
        let scan = self.array_quote_scan.as_ref().unwrap();
        let idx = scan.positions.partition_point(|&p| p <= quote_pos);
        let following_quotes = scan.positions.len() - idx;
        following_quotes % 2 == 1
    }

    fn handle_right_delimiter_candidate(
        &mut self,
        state: &mut StringParseState,
        ch: char,
    ) -> (bool, Option<char>, bool) {
        let outer = state.outer_rstring_delimiter;

        if state.doubled_quotes && self.peek_next() == Some(outer) {
            self.log("While parsing a string, we found a doubled quote, ignoring it");
            self.advance_one();
            return (true, Some(ch), false);
        }

        if state.missing_quotes && self.context.current() == Some(ContextValue::ObjectValue) {
            let mut p = self.next_pos(self.pos);
            while let Some(nc) = self.peek_at(p) {
                if nc == outer || nc == state.lstring_delimiter {
                    break;
                }
                p += nc.len_utf8();
            }
            if self.peek_at(p).is_some() {
                p = self.scroll_ws(self.next_pos(p));
                if self.peek_at(p) == Some(':') {
                    self.step_back_one();
                    self.log("In a string with missing quotes and object value context, I found a delimeter but it turns out it was the beginning on the next key. Stopping here.");
                    return (false, self.peek(), true);
                }
            }
            return (false, Some(ch), false);
        }

        if state.unmatched_delimiter {
            state.unmatched_delimiter = false;
            state.closed_inner_delimiter = true;
            state.append_char(ch);
            self.advance_one();
            return (true, self.peek(), false);
        }

        let mut p = self.next_pos(self.pos);
        let mut check_comma_in_obj_val = true;
        let in_obj_key = self.context.contains(ContextValue::ObjectKey);
        let in_obj_val = self.context.contains(ContextValue::ObjectValue);
        let in_arr = self.context.contains(ContextValue::Array);
        let cur_is_obj_val = self.context.current() == Some(ContextValue::ObjectValue);

        while let Some(nc) = self.peek_at(p) {
            if nc == outer || nc == state.lstring_delimiter {
                break;
            }
            if check_comma_in_obj_val && nc.is_alphabetic() {
                check_comma_in_obj_val = false;
            }
            if (in_obj_key && matches!(nc, ':' | '}'))
                || (in_obj_val && nc == '}')
                || (in_arr && matches!(nc, ']' | ','))
                || (check_comma_in_obj_val && cur_is_obj_val && nc == ',')
            {
                break;
            }
            p += nc.len_utf8();
        }

        let next_c = self.peek_at(p);
        if next_c == Some(',') && cur_is_obj_val {
            let q = self.skip_to_char(outer, p + 1);
            let after = self.scroll_ws(self.next_pos(q));
            if matches!(self.peek_at(after), Some('}' | ',')) {
                self.log("While parsing a string, we found a misplaced quote that would have closed the string but has a different meaning here, ignoring it");
                state.append_char(ch);
                self.advance_one();
                return (true, self.peek(), false);
            }
        } else if next_c == Some(outer)
            && self.prev_pos(p).and_then(|pr| self.peek_at(pr)) != Some('\\')
        {
            if self.only_whitespace_between(self.next_pos(self.pos), p)
                && !(cur_is_obj_val && self.quoted_object_member_follows(p))
            {
                return (false, Some(ch), true);
            }
            match self.context.current() {
                Some(ContextValue::ObjectValue) => {
                    if self.quoted_object_member_follows(p) {
                        self.log("While parsing a string, we found a misplaced quote that would have closed the string but has a different meaning here, ignoring it");
                        state.append_char(ch);
                        self.advance_one();
                        return (true, self.peek(), false);
                    }
                    let q = self.skip_to_char(outer, self.next_pos(p));
                    let mut scan = self.next_pos(q);
                    while let Some(sc) = self.peek_at(scan) {
                        if sc == ':' {
                            break;
                        }
                        if matches!(sc, ',' | ']' | '}')
                            || (sc == outer
                                && self.prev_pos(scan).and_then(|pr| self.peek_at(pr))
                                    != Some('\\'))
                        {
                            break;
                        }
                        scan += sc.len_utf8();
                    }
                    if self.peek_at(scan) != Some(':') {
                        self.log("While parsing a string, we found a misplaced quote that would have closed the string but has a different meaning here, ignoring it");
                        state.unmatched_delimiter = !state.unmatched_delimiter;
                        state.append_char(ch);
                        self.advance_one();
                        return (true, self.peek(), false);
                    }
                }
                Some(ContextValue::Array) => {
                    if self.array_quotes_pair_up(outer, p) {
                        self.log("While parsing a string in Array context, we detected a quoted section that would have closed the string but has a different meaning here, ignoring it");
                        state.unmatched_delimiter = !state.unmatched_delimiter;
                        state.append_char(ch);
                        self.advance_one();
                        return (true, self.peek(), false);
                    }
                    return (false, Some(ch), true);
                }
                Some(ContextValue::ObjectKey) => {
                    self.log("While parsing a string in Object Key context, we detected a quoted section that would have closed the string but has a different meaning here, ignoring it");
                    state.append_char(ch);
                    self.advance_one();
                    return (true, self.peek(), false);
                }
                None => {}
            }
        }

        (false, Some(ch), false)
    }

    fn scan_string_body(&mut self, state: &mut StringParseState) -> Option<char> {
        let outer = state.outer_rstring_delimiter;
        let mut ch = self.peek();

        while let Some(c) = ch {
            if c == outer && !state.in_low_smart_quote_span() {
                break;
            }

            if state.missing_quotes {
                if self.context.current() == Some(ContextValue::ObjectKey)
                    && (c == ':' || is_py_whitespace(c))
                {
                    self.log("While parsing a string missing the left delimiter in object key context, we found a :, stopping here");
                    break;
                }
                if self.context.current() == Some(ContextValue::Array) && matches!(c, ']' | ',') {
                    self.log("While parsing a string missing the left delimiter in array context, we found a ] or ,, stopping here");
                    break;
                }
            }

            if c == '\u{201E}' && !state.ends_with_char('\\') {
                state.low_smart_quote_depth += 1;
                state.append_char(c);
                self.advance_one();
                ch = self.peek();
                continue;
            }
            if state.in_low_smart_quote_span() && c == '\u{201D}' {
                state.low_smart_quote_depth -= 1;
                state.append_char(c);
                self.advance_one();
                ch = self.peek();
                continue;
            }

            if (state.pending_inline_container
                || (self.context.current() == Some(ContextValue::ObjectValue)
                    && c == '{'
                    && self.peek_prev() != Some('\\')
                    && self.bare_key_is_followed_by_colon(self.scroll_ws(self.next_pos(self.pos)))))
                && is_inline_opener(c)
                && !state.ends_with_char('\\')
            {
                if let Some(end_pos) = self.skip_inline_container(self.pos) {
                    self.log("While parsing a string in object value context, we found a balanced inline container that belongs to the string, keeping it");
                    state.pending_inline_container = false;
                    state.inline_container_stack.clear();
                    state.append_str(&self.src[self.pos..end_pos]);
                    self.pos = end_pos;
                    ch = self.peek();
                    continue;
                }
            }

            if !self.opts.stream_stable
                && self.context.current() == Some(ContextValue::ObjectValue)
                && c == ','
                && !state.pending_inline_container
                && state.inline_container_stack.is_empty()
            {
                let classification = if state.object_value_has_no_future_delimiter {
                    CommaClassification::String
                } else {
                    self.classify_object_value_comma(&mut state.lookahead_cache)
                };
                if classification == CommaClassification::Member {
                    self.log("While parsing a string missing the right delimiter in object value context, we found a comma that starts the next object member. Stopping here");
                    break;
                }
                if classification == CommaClassification::StringNoFutureDelimiter {
                    state.object_value_has_no_future_delimiter = true;
                }
                state.pending_inline_container = classification == CommaClassification::Container;
                self.log("While parsing a string in object value context, we found a comma that belongs to the string, keeping it");
                state.append_char(c);
                self.advance_one();
                ch = self.peek();
                continue;
            }

            let (new_pending, keep_inline) = Self::update_inline_container_stack(
                c,
                state.pending_inline_container,
                &mut state.inline_container_stack,
            );
            state.pending_inline_container = new_pending;
            if keep_inline {
                state.append_char(c);
                self.advance_one();
                ch = self.peek();
                continue;
            }

            if !self.opts.stream_stable
                && self.context.current() == Some(ContextValue::ObjectValue)
                && c == '}'
                && state.closed_inner_delimiter
                && state.object_value_unmatched_opening_braces == 0
                && state.ends_with_char(outer)
                && self.context.contains(ContextValue::Array)
            {
                let arr_end = self.scroll_ws(self.next_pos(self.pos));
                if self.peek_at(arr_end) == Some(']')
                    && self.peek_at(self.scroll_ws(arr_end + 1)).is_none()
                {
                    self.log(
                        "While parsing a string, inferred a missing closing quote before the object end",
                    );
                    break;
                }
            }

            if !self.opts.stream_stable
                && self.context.current() == Some(ContextValue::ObjectValue)
                && c == '}'
                && !state.ends_with_char(outer)
            {
                if state.object_value_unmatched_opening_braces > 0 {
                    state.append_char(c);
                    self.advance_one();
                    ch = self.peek();
                    continue;
                }
                if self.object_value_brace_ends_string(state) {
                    break;
                }
            }

            if !self.opts.stream_stable
                && c == ']'
                && self.context.contains(ContextValue::Array)
                && !state.ends_with_char(outer)
            {
                let next_q = self.cached_skip_single(
                    &mut state.lookahead_cache.outer_delim,
                    outer,
                    self.pos,
                );
                if self.peek_at(next_q).is_none() {
                    break;
                }
            }

            if self.context.current() == Some(ContextValue::ObjectValue) && c == '}' {
                let ws_after = self.scroll_ws(self.next_pos(self.pos));
                if self.src[ws_after..].starts_with("```") {
                    if self.brace_before_code_fence_belongs_to_string(state, ws_after) {
                        self.log("While parsing a string in object value context, we found a literal fenced snippet after }, keeping it in the string");
                        state.append_char(c);
                        self.advance_one();
                        ch = self.peek();
                        continue;
                    }
                    self.log("While parsing a string in object value context, we found a } that closes the object before code fences, stopping here");
                    break;
                }
                if self.peek_at(ws_after).is_none() {
                    self.log("While parsing a string in object value context, we found a } that closes the object, stopping here");
                    break;
                }
            }

            state.append_char(c);
            self.advance_one();

            // Plain ASCII bulk-slice fast scan (equivalent to upstream PLAIN_STRING_RUN, zero regex!)
            if c != '\\'
                && !(state.missing_quotes
                    && self.context.current() == Some(ContextValue::ObjectKey))
            {
                let run_start = self.pos;
                let bytes = self.bytes;
                let len = bytes.len();
                let mut p = run_start;
                while p < len && is_plain_ascii_string_byte(bytes[p]) {
                    p += 1;
                }
                if p > run_start {
                    state.string_acc.push_str(&self.src[run_start..p]);
                    self.pos = p;
                }
            }

            ch = self.peek();
            let Some(next_c) = ch else {
                if self.opts.stream_stable && state.ends_with_char('\\') {
                    state.string_acc.pop();
                }
                break;
            };

            if state.ends_with_char('\\') {
                let (handled, updated_ch) = self.normalize_escape_sequence(state, next_c);
                ch = updated_ch;
                if handled {
                    continue;
                }
            }

            let Some(next_c) = ch else {
                break;
            };

            if next_c == ':'
                && !state.missing_quotes
                && self.context.current() == Some(ContextValue::ObjectKey)
            {
                let i1 = self.skip_to_char(state.lstring_delimiter, self.next_pos(self.pos));
                if self.peek_at(i1).is_some() {
                    let i2 = self.skip_to_char(outer, self.next_pos(i1));
                    if self.peek_at(i2).is_some() {
                        let i3 = self.scroll_ws(self.next_pos(i2));
                        if let Some(end_ch @ (',' | '}')) = self.peek_at(i3) {
                            self.log(format!(
                                "While parsing a string missing the right delimiter in object key context, we found a {end_ch} stopping here"
                            ));
                            break;
                        }
                    }
                } else {
                    self.log("While parsing a string missing the right delimiter in object key context, we found a :, stopping here");
                    break;
                }
            }

            if state.in_low_smart_quote_span() && next_c == '"' {
                state.low_smart_quote_depth -= 1;
                state.append_char(next_c);
                self.advance_one();
                ch = self.peek();
                continue;
            }

            if next_c == outer
                && self.context.current() == Some(ContextValue::ObjectValue)
                && self.quote_belongs_to_regex_character_class(state)
            {
                self.log("While parsing a string, we found a bare quote inside a regex character class, keeping it");
                state.append_char(next_c);
                self.advance_one();
                ch = self.peek();
                continue;
            }

            if next_c == outer && !state.string_acc.is_empty() && !state.ends_with_char('\\') {
                let (handled, updated_ch, should_break) =
                    self.handle_right_delimiter_candidate(state, next_c);
                ch = updated_ch;
                if should_break {
                    break;
                }
                if handled {
                    continue;
                }
            }
        }

        ch
    }

    fn parse_string(&mut self) -> Result<JsonValue, ParseError> {
        let mut ch = self.peek();
        if matches!(ch, Some('#' | '/')) {
            return self.parse_comment();
        }
        while let Some(c) = ch {
            if is_string_delimiter(c) || c.is_alphanumeric() {
                break;
            }
            self.advance_one();
            ch = self.peek();
        }
        let Some(c) = ch else {
            return Ok(JsonValue::String(String::new()));
        };

        if let Some(fast) = self.try_parse_simple_quoted_string() {
            return Ok(JsonValue::String(fast));
        }

        let mut state = StringParseState::new();
        if c == '\'' {
            state.lstring_delimiter = '\'';
            state.outer_rstring_delimiter = '\'';
        } else if c == '\u{201C}' {
            state.lstring_delimiter = '\u{201C}';
            state.outer_rstring_delimiter = '\u{201D}';
        } else if c.is_alphanumeric() {
            if matches!(c.to_ascii_lowercase(), 't' | 'f' | 'n')
                && self.context.current() != Some(ContextValue::ObjectKey)
            {
                if let Some(lit) = self.parse_boolean_or_null() {
                    return Ok(lit);
                }
            }
            self.log("While parsing a string, we found a literal instead of a quote");
            state.missing_quotes = true;
        }

        if !state.missing_quotes {
            self.advance_one();
        }
        if self.peek() == Some('`') {
            if let Some(block_val) = self.parse_json_llm_block()? {
                return Ok(block_val);
            }
            self.log("While parsing a string, we found code fences but they did not enclose valid JSON, continuing parsing the string");
        }
        if self.peek() == Some(state.lstring_delimiter) {
            if let Some(direct) = self.handle_doubled_quote_entry(&mut state)? {
                return Ok(direct);
            }
        }

        let end_ch = self.scan_string_body(&mut state);

        // Finalize string result
        let outer = state.outer_rstring_delimiter;
        if let Some(ec) = end_ch {
            if state.missing_quotes
                && self.context.current() == Some(ContextValue::ObjectKey)
                && is_py_whitespace(ec)
            {
                self.log("While parsing a string, handling an extreme corner case in which the LLM added a comment instead of valid string, invalidate the string and return an empty value");
                self.skip_ws();
                if !matches!(self.peek(), Some(':' | ',')) {
                    return Ok(JsonValue::String(String::new()));
                }
            }
        }

        let mut acc = state.string_acc;
        if end_ch != Some(outer) {
            if !self.opts.stream_stable {
                self.log("While parsing a string, we missed the closing quote, ignoring");
                let trimmed_len = acc.trim_end_matches(is_py_whitespace).len();
                acc.truncate(trimmed_len);
            }
        } else {
            self.advance_one();
        }

        if !self.opts.stream_stable && (state.missing_quotes || acc.ends_with('\n')) {
            let trimmed_len = acc.trim_end_matches(is_py_whitespace).len();
            acc.truncate(trimmed_len);
        }

        Ok(JsonValue::String(acc))
    }
}
