//! Timestamp type conversions for PostgreSQL.
//!
//! PostgreSQL timestamps are stored as microseconds since 2000-01-01 00:00:00 UTC.
//!
//! Text results decode from DateStyle ISO (the default) and German output,
//! including `BC` years, `infinity`, and offsets with seconds. SQL and
//! Postgres DateStyles print day/month order and zone abbreviations that the
//! value alone cannot resolve; those return an error naming DateStyle. Binary
//! results do not depend on DateStyle.

use super::{FromPg, ToPg, TypeError};
use crate::protocol::types::oid;

/// PostgreSQL epoch: 2000-01-01 00:00:00 UTC
/// Difference from Unix epoch (1970-01-01) in microseconds
const PG_EPOCH_OFFSET_USEC: i64 = 946_684_800_000_000;
const USEC_PER_DAY: i64 = 86_400_000_000;

const DATESTYLE_HINT: &str = "use DateStyle ISO or binary results";

/// Timestamp without timezone (microseconds since 2000-01-01).
///
/// `infinity` / `-infinity` are [`Timestamp::INFINITY`] /
/// [`Timestamp::NEG_INFINITY`], the same sentinels PostgreSQL sends in binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    /// Microseconds since PostgreSQL epoch (2000-01-01 00:00:00)
    pub usec: i64,
}

impl Timestamp {
    /// PostgreSQL `infinity` (`DT_NOEND`).
    pub const INFINITY: Timestamp = Timestamp { usec: i64::MAX };
    /// PostgreSQL `-infinity` (`DT_NOBEGIN`).
    pub const NEG_INFINITY: Timestamp = Timestamp { usec: i64::MIN };

    /// Whether this is neither `infinity` nor `-infinity`.
    pub fn is_finite(&self) -> bool {
        !self.is_infinity() && !self.is_neg_infinity()
    }

    /// Whether this is PostgreSQL `infinity`.
    pub fn is_infinity(&self) -> bool {
        *self == Self::INFINITY
    }

    /// Whether this is PostgreSQL `-infinity`.
    pub fn is_neg_infinity(&self) -> bool {
        *self == Self::NEG_INFINITY
    }

    /// Unix microseconds, or an error for `infinity` / `-infinity`.
    ///
    /// [`Timestamp::to_unix_usec`] saturates instead and cannot tell
    /// infinity from a finite instant.
    pub fn try_to_unix_usec(&self) -> Result<i64, TypeError> {
        if !self.is_finite() {
            return Err(TypeError::InvalidData(format!(
                "timestamp {} has no Unix time",
                if self.is_infinity() {
                    "infinity"
                } else {
                    "-infinity"
                }
            )));
        }
        self.usec
            .checked_add(PG_EPOCH_OFFSET_USEC)
            .ok_or_else(|| TypeError::InvalidData("Timestamp out of range".to_string()))
    }

    /// Create from microseconds since PostgreSQL epoch
    pub fn from_pg_usec(usec: i64) -> Self {
        Self { usec }
    }

    /// Create from Unix timestamp (seconds since 1970-01-01)
    pub fn from_unix_secs(secs: i64) -> Self {
        Self {
            usec: secs
                .saturating_mul(1_000_000)
                .saturating_sub(PG_EPOCH_OFFSET_USEC),
        }
    }

    /// Convert to Unix timestamp (seconds since 1970-01-01)
    pub fn to_unix_secs(&self) -> i64 {
        self.to_unix_usec() / 1_000_000
    }

    /// Convert to Unix timestamp with microseconds
    pub fn to_unix_usec(&self) -> i64 {
        self.usec.saturating_add(PG_EPOCH_OFFSET_USEC)
    }
}

impl FromPg for Timestamp {
    fn from_pg(bytes: &[u8], oid_val: u32, format: i16) -> Result<Self, TypeError> {
        if oid_val != oid::TIMESTAMP && oid_val != oid::TIMESTAMPTZ {
            return Err(TypeError::UnexpectedOid {
                expected: "timestamp",
                got: oid_val,
            });
        }

        if format == 1 {
            // Binary: 8 bytes, microseconds since 2000-01-01
            if bytes.len() != 8 {
                return Err(TypeError::InvalidData(
                    "Expected 8 bytes for timestamp".to_string(),
                ));
            }
            let usec = i64::from_be_bytes([
