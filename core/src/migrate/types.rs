//! Compile-time Column Types
//!
//! Native AST types for schema definitions - NO runtime string parsing!

use std::fmt;

/// This replaces runtime strings with a compile-time enum, enabling:
/// - Type safety (no typos like "uuud" instead of "uuid")
/// - Compile-time validation (e.g., can this be a primary key?)
/// - Zero runtime parsing overhead
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnType {
    /// UUID.
    Uuid,
    /// TEXT.
    Text,
    /// VARCHAR with optional length.
    Varchar(Option<u16>),
    /// INTEGER (32-bit).
    Int,
    /// BIGINT (64-bit)
    BigInt,
    /// SERIAL (auto-incrementing 32-bit).
    Serial,
    /// BIGSERIAL (auto-incrementing 64-bit)
    BigSerial,
    /// BOOLEAN.
    Bool,
    /// DOUBLE PRECISION.
    Float,
    /// DECIMAL with optional (precision, scale).
    Decimal(Option<(u8, u8)>),
    /// JSONB.
    Jsonb,
    /// TIMESTAMP without timezone.
    Timestamp,
    /// TIMESTAMP with timezone
    Timestamptz,
    /// DATE.
    Date,
    /// TIME.
    Time,
    /// BYTEA.
    Bytea,
    // ==================== Phase 6: ARRAY/ENUM ====================
    /// ARRAY of inner type.
    Array(Box<ColumnType>),
    /// Custom ENUM type
    Enum {
        /// Enum type name.
        name: String,
        /// Allowed values.
        values: Vec<String>,
    },
    /// Range type.
    Range(String),
    /// INTERVAL.
    Interval,
    /// CIDR.
    Cidr,
    /// INET.
    Inet,
    /// MACADDR
    MacAddr,
}

impl ColumnType {
    /// Convert to PostgreSQL type string.
    /// This is the ONLY place where we convert to SQL strings.
    /// All builder logic works with the enum.
    pub fn to_pg_type(&self) -> String {
        match self {
            Self::Uuid => "UUID".to_string(),
            Self::Text => "TEXT".to_string(),
            Self::Varchar(None) => "VARCHAR".to_string(),
            Self::Varchar(Some(len)) => format!("VARCHAR({})", len),
            Self::Int => "INT".to_string(),
            Self::BigInt => "BIGINT".to_string(),
            Self::Serial => "SERIAL".to_string(),
            Self::BigSerial => "BIGSERIAL".to_string(),
            Self::Bool => "BOOLEAN".to_string(),
            Self::Float => "DOUBLE PRECISION".to_string(),
            Self::Decimal(None) => "DECIMAL".to_string(),
            Self::Decimal(Some((p, s))) => format!("DECIMAL({},{})", p, s),
            Self::Jsonb => "JSONB".to_string(),
            Self::Timestamp => "TIMESTAMP".to_string(),
            Self::Timestamptz => "TIMESTAMPTZ".to_string(),
            Self::Date => "DATE".to_string(),
            Self::Time => "TIME".to_string(),
            Self::Bytea => "BYTEA".to_string(),
            // Phase 6: ARRAY/ENUM
            Self::Array(inner) => format!("{}[]", inner.to_pg_type()),
            Self::Enum { name, .. } => name.clone(),
            Self::Range(name) => name.clone(),
            Self::Interval => "INTERVAL".to_string(),
            Self::Cidr => "CIDR".to_string(),
            Self::Inet => "INET".to_string(),
            Self::MacAddr => "MACADDR".to_string(),
        }
    }

    /// Check if this type can be a primary key.
    /// Compile-time validation: PKs must be scalar/indexable types.
    /// Container/blob-like types (JSONB, BYTEA, ARRAY, RANGE, INTERVAL) are rejected.
    pub const fn can_be_primary_key(&self) -> bool {
        matches!(
