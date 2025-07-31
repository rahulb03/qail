//! PgDriver fetch methods: fetch_all (cached/uncached/fast), fetch_typed,
//! fetch_one, execute, and query_ast.

use super::core::PgDriver;
use super::prepared::{PreparedAstQuery, PreparedStatement};
use super::types::*;
use qail_core::ast::Qail;
use std::borrow::Cow;
use std::sync::Arc;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

#[inline]
fn return_with_desync<T>(driver: &mut PgDriver, err: PgError) -> PgResult<T> {
    if matches!(
        err,
        PgError::Protocol(_) | PgError::Connection(_) | PgError::Timeout(_)
    ) {
        driver.connection.mark_io_desynced();
    }
    Err(err)
}

#[inline]
fn encoded_sql_str(sql_buf: &[u8]) -> PgResult<&str> {
    std::str::from_utf8(sql_buf)
        .map_err(|e| PgError::Encode(format!("encoded SQL is not UTF-8: {}", e)))
}

async fn prepare_ast_statement(
    conn: &mut super::PgConnection,
    prepared: &PreparedAstQuery,
) -> PgResult<PreparedStatement> {
    let stmt = conn.prepare(&prepared.sql).await?;
    conn.stmt_cache
        .put(prepared.sql_hash, stmt.name().to_string());
    // No Describe ran; metadata under this key may describe other SQL.
    conn.column_info_cache.remove(&prepared.sql_hash);
    conn.prepared_statements
        .insert(stmt.name().to_string(), prepared.sql.clone());
    Ok(stmt)
}

impl PgDriver {
    /// Execute a QAIL command and fetch all rows (CACHED + ZERO-ALLOC).
    /// **Default method** - uses prepared statement caching for best performance.
    /// On first call: sends Parse + Bind + Execute + Sync
    /// On subsequent calls with same SQL: sends only Bind + Execute (SKIPS Parse!)
    /// Uses per-connection LRU cache with max 100 statements (auto-evicts oldest),
    /// with a hard prepared-statement cap of 128 per connection.
    pub async fn fetch_all(&mut self, cmd: &Qail) -> PgResult<Vec<PgRow>> {
        self.fetch_all_with_format(cmd, ResultFormat::Text).await
    }

    /// Execute a QAIL command and fetch all rows using a specific result format.
    ///
    /// `result_format` controls server result-column encoding:
    /// - [`ResultFormat::Text`] for standard text decoding.
    /// - [`ResultFormat::Binary`] for binary wire values.
    pub async fn fetch_all_with_format(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
    ) -> PgResult<Vec<PgRow>> {
        // Delegate to cached-by-default behavior.
        self.fetch_all_cached_with_format(cmd, result_format).await
    }

    /// Prepare an AST query once and return a reusable frozen handle.
    ///
    /// This is the lowest-overhead path for repeating the **exact same** AST
    /// command (same SQL text and same bind values). It avoids per-call AST
    /// encoding and SQL hashing. Execution checks the connection's SQL record
    /// before binding and reparses when the handle no longer matches.
    pub async fn prepare_ast_query(&mut self, cmd: &Qail) -> PgResult<PreparedAstQuery> {
        use crate::protocol::AstEncoder;

        let (sql, params) =
            AstEncoder::encode_cmd_sql(cmd).map_err(|e| PgError::Encode(e.to_string()))?;
        let stmt = self.connection.prepare(&sql).await?;

        let mut hasher = DefaultHasher::new();
        sql.hash(&mut hasher);
        let sql_hash = hasher.finish();

        self.connection
            .stmt_cache
            .put(sql_hash, stmt.name().to_string());
        // No Describe ran; metadata under this key may describe other SQL.
        self.connection.column_info_cache.remove(&sql_hash);
        self.connection
            .prepared_statements
            .insert(stmt.name().to_string(), sql.clone());

        Ok(PreparedAstQuery {
            stmt,
            params,
            sql,
            sql_hash,
        })
    }

    /// Execute a precompiled AST query handle and return rows.
    ///
    /// Rows are returned without `ColumnInfo` metadata (`column_info = None`),
    /// so prefer positional access (`row.text(0)`, `row.get_i64(1)`, ...).
    pub async fn fetch_all_prepared_ast(
        &mut self,
        prepared: &PreparedAstQuery,
    ) -> PgResult<Vec<PgRow>> {
        self.fetch_all_prepared_ast_with_format(prepared, ResultFormat::Text)
            .await
    }

    /// Execute a precompiled AST query handle with explicit result format.
