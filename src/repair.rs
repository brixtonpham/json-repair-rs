#![forbid(unsafe_code)]

use crate::parser::{ParseError, ParserOptions, RepairLogEntry, RepairParser};
use crate::serialize::{serialize_json, SerializeOptions};
use crate::strict::strict_parse_full;
use crate::value::JsonValue;

/// Options controlling repair behavior.
#[derive(Debug, Clone, Copy)]
pub struct RepairOptions {
    pub skip_json_loads: bool,
    pub logging: bool,
    pub stream_stable: bool,
    pub strict: bool,
    pub try_valid_json_suffix: bool,
    pub int_max_str_digits: usize,
}

impl Default for RepairOptions {
    fn default() -> Self {
        Self {
            skip_json_loads: false,
            logging: false,
            stream_stable: false,
            strict: false,
            try_valid_json_suffix: true,
            int_max_str_digits: 4300,
        }
    }
}

/// Output of parsing/repairing an input JSON string.
#[derive(Debug, Clone)]
pub struct RepairOutcome {
    pub value: JsonValue,
    pub log: Vec<RepairLogEntry>,
    pub is_valid_json: bool,
}

/// Error returned by `repair_to_string`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairError {
    Parse(ParseError),
    Serialize(String),
}

impl std::fmt::Display for RepairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(e) => e.fmt(f),
            Self::Serialize(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RepairError {}

impl From<ParseError> for RepairError {
    fn from(value: ParseError) -> Self {
        Self::Parse(value)
    }
}

/// Repair a JSON string and return the parsed `JsonValue` AST + optional repair log.
pub fn repair_to_value(input: &str, opts: RepairOptions) -> Result<RepairOutcome, ParseError> {
    if !opts.skip_json_loads {
        if let Some(val) = strict_parse_full(input, opts.int_max_str_digits) {
            return Ok(RepairOutcome {
                value: val,
                log: Vec::new(),
                is_valid_json: true,
            });
        }
    }

    let parser_opts = ParserOptions {
        logging: opts.logging,
        stream_stable: opts.stream_stable,
        strict: opts.strict,
        try_valid_json_suffix: opts.try_valid_json_suffix,
        int_max_str_digits: opts.int_max_str_digits,
    };
    let (value, log) = RepairParser::new(input, parser_opts).parse()?;
    Ok(RepairOutcome {
        value,
        log,
        is_valid_json: false,
    })
}

/// Repair a JSON string and serialize directly to a valid JSON string without intermediate objects.
pub fn repair_to_string(
    input: &str,
    opts: RepairOptions,
    ser_opts: &SerializeOptions,
) -> Result<String, RepairError> {
    let outcome = repair_to_value(input, opts)?;
    if outcome.value.is_empty_string() && !outcome.is_valid_json {
        return Ok(String::new());
    }
    serialize_json(&outcome.value, ser_opts).map_err(RepairError::Serialize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repair(input: &str) -> String {
        repair_to_string(
            input,
            RepairOptions::default(),
            &SerializeOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn repairs_common_llm_broken_json() {
        assert_eq!(
            repair("{'a': True, 'b': None,}"),
            r#"{"a": true, "b": null}"#
        );
        assert_eq!(
            repair("Here is JSON:\n```json\n{\"k\": \"v\",}\n```"),
            r#"{"k": "v"}"#
        );
        assert_eq!(repair(r#"{"a": 1, "b": [2, 3"#), r#"{"a": 1, "b": [2, 3]}"#);
        assert_eq!(repair(r#""a": 1}"#), r#"{"a": 1}"#);
        assert_eq!(repair(r#""""#), r#""""#);
        assert_eq!(repair(r#""unterminated"#), "");
    }

    #[test]
    fn issue_245_linear_time_truncated_llm_tool_call() {
        let mut payload = String::from(r#"{"tool": "write_file", "content": ""#);
        for i in 0..1000 {
            payload.push_str(&format!(
                "line_{i}: def fn(x, y): return \"val_{i}\", {{a, b}}\\n"
            ));
        }
        let outcome = repair_to_value(&payload, RepairOptions::default()).unwrap();
        match outcome.value {
            JsonValue::Object(obj) => {
                assert_eq!(obj.len(), 2);
                assert_eq!(
                    obj.get("tool"),
                    Some(&JsonValue::String("write_file".to_owned()))
                );
            }
            other => panic!("expected object, got {other:?}"),
        }
    }

    #[test]
    fn depth_limit_returns_error() {
        let deep = "[".repeat(2000);
        let err = repair_to_value(&deep, RepairOptions::default()).unwrap_err();
        assert_eq!(err, ParseError::MaxDepth);
    }
}
