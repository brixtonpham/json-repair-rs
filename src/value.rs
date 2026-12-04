#![forbid(unsafe_code)]

use std::collections::HashMap;

/// Insertion-ordered JSON object matching Python `dict` semantics.
///
/// Uses a compact `Vec` directly for small objects and lazily promotes a
/// `HashMap` index once the object reaches 16 entries, giving O(1) lookups
/// without external crate dependencies.
#[derive(Debug, Clone, Default)]
pub struct JsonObject {
    entries: Vec<(String, JsonValue)>,
    index: Option<HashMap<String, usize>>,
}

const INDEX_THRESHOLD: usize = 16;

impl JsonObject {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            index: if cap >= INDEX_THRESHOLD {
                Some(HashMap::with_capacity(cap))
            } else {
                None
            },
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn contains_key(&self, key: &str) -> bool {
        if let Some(ref map) = self.index {
            map.contains_key(key)
        } else {
            self.entries.iter().any(|(k, _)| k == key)
        }
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        if let Some(ref map) = self.index {
            map.get(key).map(|&idx| &self.entries[idx].1)
        } else {
            self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        }
    }

    pub fn insert(&mut self, key: String, value: JsonValue) {
        if let Some(ref mut map) = self.index {
            if let Some(&idx) = map.get(&key) {
                self.entries[idx].1 = value;
                return;
            }
            let idx = self.entries.len();
            map.insert(key.clone(), idx);
            self.entries.push((key, value));
            return;
        }

        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
            return;
        }
        self.entries.push((key, value));
        if self.entries.len() >= INDEX_THRESHOLD {
            let mut map = HashMap::with_capacity(self.entries.len() * 2);
            for (idx, (k, _)) in self.entries.iter().enumerate() {
                map.insert(k.clone(), idx);
            }
            self.index = Some(map);
        }
    }

    pub fn extend_from(&mut self, other: JsonObject) {
        for (k, v) in other.entries {
            self.insert(k, v);
        }
    }

    #[inline]
    pub fn last_value_mut(&mut self) -> Option<&mut JsonValue> {
        self.entries.last_mut().map(|(_, v)| v)
    }

    #[inline]
    pub fn entries(&self) -> &[(String, JsonValue)] {
        &self.entries
    }

    #[inline]
    pub fn into_entries(self) -> Vec<(String, JsonValue)> {
        self.entries
    }
}

impl PartialEq for JsonObject {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.entries
            .iter()
            .all(|(k, v)| other.get(k).is_some_and(|ov| ov == v))
    }
}

/// Owned JSON AST value supporting arbitrary-precision integers and NaN/Inf floats.
#[derive(Debug, Clone)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    BigInt(String),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(JsonObject),
}

impl PartialEq for JsonValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::BigInt(a), Self::BigInt(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => (a.is_nan() && b.is_nan()) || a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            _ => false,
        }
    }
}

impl JsonValue {
    #[inline]
    pub fn is_empty_string(&self) -> bool {
        matches!(self, Self::String(s) if s.is_empty())
    }

    /// Matches upstream `ObjectComparer.is_strictly_empty`: empty string, list, or dict.
    #[inline]
    pub fn is_strictly_empty(&self) -> bool {
        match self {
            Self::String(s) => s.is_empty(),
            Self::Array(a) => a.is_empty(),
            Self::Object(o) => o.is_empty(),
            _ => false,
        }
    }

    /// Matches Python truthiness (`bool(value)`).
    #[inline]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(i) => *i != 0,
            Self::BigInt(s) => !s.bytes().all(|b| b == b'0' || b == b'-'),
            Self::Float(f) => *f != 0.0,
            Self::String(s) => !s.is_empty(),
            Self::Array(a) => !a.is_empty(),
            Self::Object(o) => !o.is_empty(),
        }
    }

    /// Matches upstream `ObjectComparer.is_same_object`: structural + type match.
    pub fn is_same_object(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(_), Self::Bool(_)) => true,
            (Self::Int(_) | Self::BigInt(_), Self::Int(_) | Self::BigInt(_)) => true,
            (Self::Float(_), Self::Float(_)) => true,
            (Self::String(_), Self::String(_)) => true,
            (Self::Array(a), Self::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.is_same_object(y))
            }
            (Self::Object(a), Self::Object(b)) => {
                if a.len() != b.len() {
                    return false;
                }
                a.entries()
                    .iter()
                    .all(|(k, v)| b.get(k).is_some_and(|ov| v.is_same_object(ov)))
            }
            _ => false,
        }
    }
}
