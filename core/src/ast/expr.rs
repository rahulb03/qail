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
