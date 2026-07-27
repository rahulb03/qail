use crate::ast::aggregate::sort_keys_text;
use crate::ast::{AggregateFunc, Cage, Condition, ModKind, Value};

/// Binary operators for expressions
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BinaryOp {
    // Arithmetic
    /// String concatenation `||`.
    Concat,
    /// Addition `+`.
    Add,
    /// Subtraction `-`.
    Sub,
    /// Multiplication `*`.
    Mul,
    /// Division `/`.
    Div,
    /// Modulo (%)
    Rem,
    // Bitwise (integer and bit-string operands)
    /// Bitwise AND `&`.
    BitAnd,
    /// Bitwise OR `|`.
    BitOr,
    /// Bitwise XOR `#`.
    BitXor,
    /// Bitwise shift left `<<`.
    ShiftLeft,
    /// Bitwise shift right `>>`.
    ShiftRight,
    // JSONPath (right side is cast to jsonpath)
    /// JSONPath `@?`.
    JsonPathExists,
    /// JSONPath `@@` (not full-text search).
    JsonPathMatch,
    // Logical
    /// Logical AND.
    And,
    /// Logical OR.
    Or,
    // Comparison
    /// Equals `=`.
    Eq,
    /// Not equals `<>`.
    Ne,
    /// Greater than `>`.
    Gt,
    /// Greater than or equal `>=`.
    Gte,
    /// Less than `<`.
    Lt,
    /// Less than or equal `<=`.
    Lte,
    // Null checks (unary but represented as binary with null right)
    /// IS NULL.
    IsNull,
    /// IS NOT NULL.
    IsNotNull,
    /// Null-safe inequality `IS DISTINCT FROM`.
    IsDistinctFrom,
    /// Null-safe equality `IS NOT DISTINCT FROM`.
    IsNotDistinctFrom,
    // Boolean tests (unary, like the null checks)
    /// IS TRUE.
    IsTrue,
    /// IS NOT TRUE.
    IsNotTrue,
    /// IS FALSE.
    IsFalse,
    /// IS NOT FALSE.
    IsNotFalse,
    /// IS UNKNOWN.
    IsUnknown,
    /// IS NOT UNKNOWN.
    IsNotUnknown,
}

impl BinaryOp {
    /// Unary postfix tests (`IS NULL`, `IS TRUE`, ...): `right` is a
    /// placeholder that must not be rendered.
    pub fn is_postfix(&self) -> bool {
        matches!(
            self,
            BinaryOp::IsNull
                | BinaryOp::IsNotNull
                | BinaryOp::IsTrue
                | BinaryOp::IsNotTrue
                | BinaryOp::IsFalse
                | BinaryOp::IsNotFalse
                | BinaryOp::IsUnknown
                | BinaryOp::IsNotUnknown
        )
    }
}

impl BinaryOp {
    /// JSONPath operators: the right operand is wrapped in `CAST(.. AS jsonpath)`
    /// so an untyped literal or parameter cannot resolve to text search `@@`.
    pub fn is_jsonpath(&self) -> bool {
        matches!(self, BinaryOp::JsonPathExists | BinaryOp::JsonPathMatch)
    }

    /// `(left op right)` for an infix operator whose operands are already rendered.
    pub fn infix_sql(&self, left: &str, right: &str) -> String {
        if self.is_jsonpath() {
            format!("({left} {self} CAST({right} AS jsonpath))")
        } else {
            format!("({left} {self} {right})")
        }
    }
}

impl std::fmt::Display for BinaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BinaryOp::Concat => write!(f, "||"),
            BinaryOp::Add => write!(f, "+"),
            BinaryOp::Sub => write!(f, "-"),
            BinaryOp::Mul => write!(f, "*"),
            BinaryOp::Div => write!(f, "/"),
            BinaryOp::Rem => write!(f, "%"),
            BinaryOp::BitAnd => write!(f, "&"),
            BinaryOp::BitOr => write!(f, "|"),
            BinaryOp::BitXor => write!(f, "#"),
            BinaryOp::ShiftLeft => write!(f, "<<"),
            BinaryOp::ShiftRight => write!(f, ">>"),
            BinaryOp::JsonPathExists => write!(f, "@?"),
            BinaryOp::JsonPathMatch => write!(f, "@@"),
            BinaryOp::And => write!(f, "AND"),
            BinaryOp::Or => write!(f, "OR"),
            BinaryOp::Eq => write!(f, "="),
            BinaryOp::Ne => write!(f, "<>"),
            BinaryOp::Gt => write!(f, ">"),
            BinaryOp::Gte => write!(f, ">="),
            BinaryOp::Lt => write!(f, "<"),
            BinaryOp::Lte => write!(f, "<="),
            BinaryOp::IsNull => write!(f, "IS NULL"),
            BinaryOp::IsNotNull => write!(f, "IS NOT NULL"),
            BinaryOp::IsDistinctFrom => write!(f, "IS DISTINCT FROM"),
            BinaryOp::IsNotDistinctFrom => write!(f, "IS NOT DISTINCT FROM"),
            BinaryOp::IsTrue => write!(f, "IS TRUE"),
            BinaryOp::IsNotTrue => write!(f, "IS NOT TRUE"),
            BinaryOp::IsFalse => write!(f, "IS FALSE"),
            BinaryOp::IsNotFalse => write!(f, "IS NOT FALSE"),
            BinaryOp::IsUnknown => write!(f, "IS UNKNOWN"),
            BinaryOp::IsNotUnknown => write!(f, "IS NOT UNKNOWN"),
        }
    }
}

/// Operand of one JSON `->` / `->>` step.
///
/// PostgreSQL overloads these operators: a text operand selects an object
/// key and an integer operand selects an array position (negative counts
/// from the end), so `doc->'0'` and `doc->0` read different values.
///
/// Serde form: an index is the decimal string (`"0"`), a key whose text is
/// not an `i64` literal is the plain string (`"name"`), and a key whose text
/// is an `i64` literal is `{"key": "0"}`. A plain string therefore keeps the
/// meaning it had when segments were bare strings, and a bare JSON integer
/// also decodes as an index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonPathSegment {
    /// Object key, rendered as a quoted text operand (`->'0'`).
    Key(String),
    /// Array position, rendered as an integer operand (`->0`).
    Index(i64),
}

impl JsonPathSegment {
    /// Classify a segment written as plain path text: an `i64` literal is an
    /// array position, anything else an object key.
    ///
    /// String-path builders (`json_path`, `.path("items.0.name")`) and
    /// plain-string serde segments use this rule.
    pub fn from_path_text(text: &str) -> Self {
        match text.parse::<i64>() {
            Ok(index) => Self::Index(index),
            Err(_) => Self::Key(text.to_string()),
        }
    }

    /// Object key text, if this segment is a key.
    pub fn as_key(&self) -> Option<&str> {
        match self {
            Self::Key(key) => Some(key),
            Self::Index(_) => None,
        }
    }
}

impl From<&str> for JsonPathSegment {
    fn from(key: &str) -> Self {
        Self::Key(key.to_string())
    }
}

impl From<String> for JsonPathSegment {
    fn from(key: String) -> Self {
        Self::Key(key)
    }
}

impl From<i64> for JsonPathSegment {
    fn from(index: i64) -> Self {
        Self::Index(index)
    }
}

/// Renders the SQL operand: `'key'` with quotes doubled, or the bare integer.
impl std::fmt::Display for JsonPathSegment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(key) => write!(f, "'{}'", key.replace('\'', "''")),
            Self::Index(index) => write!(f, "{index}"),
        }
    }
}

impl serde::Serialize for JsonPathSegment {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::Index(index) => serializer.serialize_str(&index.to_string()),
            Self::Key(key) if key.parse::<i64>().is_ok() => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("key", key)?;
                map.end()
            }
            Self::Key(key) => serializer.serialize_str(key),
        }
    }
}

impl<'de> serde::Deserialize<'de> for JsonPathSegment {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SegmentVisitor;

        impl<'de> serde::de::Visitor<'de> for SegmentVisitor {
            type Value = JsonPathSegment;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON path string, integer index, or {\"key\": text}")
            }

            fn visit_i64<E: serde::de::Error>(self, index: i64) -> Result<Self::Value, E> {
                Ok(JsonPathSegment::Index(index))
            }

            fn visit_u64<E: serde::de::Error>(self, index: u64) -> Result<Self::Value, E> {
                i64::try_from(index)
                    .map(JsonPathSegment::Index)
                    .map_err(|_| E::custom("JSON path index out of i64 range"))
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                Ok(JsonPathSegment::from_path_text(text))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                use serde::de::Error;
                let Some(tag) = map.next_key::<String>()? else {
                    return Err(A::Error::custom("empty JSON path segment object"));
