//! AST-Native Encoder
//!
//! Direct AST → Wire Protocol Bytes conversion.
//! NO INTERMEDIATE SQL STRING!
//!
//! This is the TRUE AST-native path:
//! Qail → BytesMut (no to_sql() call)
//!
//! ## Module Structure
//!
//! - `helpers` - Zero-allocation lookup tables and write functions
//! - `ddl` - CREATE, DROP, ALTER statements
//! - `dml` - SELECT, INSERT, UPDATE, DELETE, EXPORT
//! - `values` - Expression, operator, and value encoding
//! - `batch` - Batch and wire protocol encoding

mod batch;
mod ddl;
pub(crate) mod dml; // pub(crate) for internal use in driver
pub use crate::protocol::EncodeError;
mod helpers;
#[cfg(test)]
mod merge_shape_tests;
mod values;

use bytes::BytesMut;
use qail_core::ast::{Action, Qail};

/// Shorthand for the common return type of encode methods.
type EncodeResult = Result<(BytesMut, Vec<Option<Vec<u8>>>), EncodeError>;

/// Shorthand for encode methods that return SQL as a `String`.
type EncodeSqlResult = Result<(String, Vec<Option<Vec<u8>>>), EncodeError>;

/// AST-native encoder that skips SQL string generation.
pub struct AstEncoder;

/// `Action::JsonTable` stores its path in a filter cage and its columns as
/// `name=path` strings; there is no typed table source to bind, scope or
/// policy-check, so only the transpiler renders it.
fn reject_json_table() -> EncodeError {
    EncodeError::InvalidAst(
        "JSON_TABLE has no native encoding (to_sql preview only); \
         run it as raw SQL through execute_simple/simple_query"
            .to_string(),
    )
}

impl AstEncoder {
    #[inline]
    fn reject_sql_nul(sql_buf: &BytesMut) -> Result<(), EncodeError> {
        if sql_buf.as_ref().contains(&0) {
            return Err(EncodeError::NullByte);
        }
        Ok(())
    }

    /// DDL and session encoders never read `from_source`; refuse it up front
    /// instead of encoding the plain `table` silently.
    #[inline]
    fn reject_misplaced_from_source(cmd: &Qail) -> Result<(), EncodeError> {
        if let Some(source) = &cmd.from_source
            && let Some(error) = qail_core::transpiler::dml::select::from_source_error(cmd, source)
        {
            return Err(EncodeError::InvalidAst(error));
        }
        Ok(())
    }

    /// Encode a Qail directly to Extended Query protocol bytes.
    /// Returns (wire_bytes, extracted_params_as_bytes)
    pub fn encode_cmd(cmd: &Qail) -> EncodeResult {
        let mut sql_buf = BytesMut::with_capacity(256);
        let mut params: Vec<Option<Vec<u8>>> = Vec::new();

        Self::encode_cmd_sql_to(cmd, &mut sql_buf, &mut params)?;

        let sql_bytes = sql_buf.freeze();
        let wire = batch::build_extended_query(&sql_bytes, &params)?;

        Ok((wire, params))
    }

    /// Encode a Qail directly to Extended Query protocol bytes.
    /// `result_format`: 0 = text, 1 = binary.
    pub fn encode_cmd_with_result_format(cmd: &Qail, result_format: i16) -> EncodeResult {
        let mut sql_buf = BytesMut::with_capacity(256);
        let mut params: Vec<Option<Vec<u8>>> = Vec::new();

        Self::encode_cmd_sql_to(cmd, &mut sql_buf, &mut params)?;

        let sql_bytes = sql_buf.freeze();
        let wire =
            batch::build_extended_query_with_result_format(&sql_bytes, &params, result_format)?;

        Ok((wire, params))
    }

    /// Encode a Qail using CALLER'S BUFFERS (ZERO-ALLOC).
    /// Clears and reuses the provided buffers to avoid allocations.
    /// Returns wire protocol bytes ready to send.
    #[inline]
    pub fn encode_cmd_reuse(
        cmd: &Qail,
        sql_buf: &mut BytesMut,
        params: &mut Vec<Option<Vec<u8>>>,
    ) -> Result<BytesMut, EncodeError> {
        Self::encode_cmd_sql_to(cmd, sql_buf, params)?;

        // Build wire protocol (allocates a new BytesMut)
        batch::build_extended_query(sql_buf, params)
    }

    /// Encode a Qail using caller buffers with explicit result-column format.
    /// `result_format`: 0 = text, 1 = binary.
    #[inline]
    pub fn encode_cmd_reuse_with_result_format(
        cmd: &Qail,
        sql_buf: &mut BytesMut,
        params: &mut Vec<Option<Vec<u8>>>,
        result_format: i16,
    ) -> Result<BytesMut, EncodeError> {
        Self::encode_cmd_sql_to(cmd, sql_buf, params)?;

        // Build wire protocol (allocates a new BytesMut)
        batch::build_extended_query_with_result_format(sql_buf, params, result_format)
    }

    /// Encode a Qail using CALLER'S BUFFERS — writes wire bytes into `wire_buf` (ZERO-ALLOC).
    /// This is the fastest path: clears all 3 buffers but keeps capacity.
    /// Use with `connection.write_buf` for single-syscall send.
    #[inline]
    pub fn encode_cmd_reuse_into(
        cmd: &Qail,
        sql_buf: &mut BytesMut,
        params: &mut Vec<Option<Vec<u8>>>,
        wire_buf: &mut BytesMut,
    ) -> Result<(), EncodeError> {
        Self::encode_cmd_sql_to(cmd, sql_buf, params)?;

        // Build wire protocol into caller's buffer (zero-alloc)
        batch::build_extended_query_into(wire_buf, sql_buf, params)?;
        Ok(())
    }

    /// Encode a Qail into caller-provided wire buffer with explicit result format.
    /// `result_format`: 0 = text, 1 = binary.
    #[inline]
    pub fn encode_cmd_reuse_into_with_result_format(
        cmd: &Qail,
        sql_buf: &mut BytesMut,
        params: &mut Vec<Option<Vec<u8>>>,
        wire_buf: &mut BytesMut,
        result_format: i16,
    ) -> Result<(), EncodeError> {
        Self::encode_cmd_sql_to(cmd, sql_buf, params)?;

        // Build wire protocol into caller's buffer (zero-alloc)
        batch::build_extended_query_into_with_result_format(
            wire_buf,
            sql_buf,
            params,
            result_format,
        )?;
        Ok(())
    }

    /// Internal helper: encode AST to SQL bytes + params (shared by both reuse variants).
    #[inline]
    fn encode_cmd_sql_to(
        cmd: &Qail,
        sql_buf: &mut BytesMut,
        params: &mut Vec<Option<Vec<u8>>>,
    ) -> Result<(), EncodeError> {
        // Clear buffers (but keep capacity!)
        sql_buf.clear();
        params.clear();
        Self::reject_misplaced_from_source(cmd)?;

        match cmd.action {
            Action::Get | Action::With => {
                dml::encode_select_statement(cmd, sql_buf, params)?;
            }
            Action::Cnt => {
                dml::encode_count(cmd, sql_buf, params)?;
            }
            Action::Add => {
                dml::encode_insert(cmd, sql_buf, params)?;
            }
            Action::Set => {
                dml::encode_update(cmd, sql_buf, params)?;
            }
            Action::Del => {
                dml::encode_delete(cmd, sql_buf, params)?;
            }
            Action::Merge => {
                dml::encode_merge(cmd, sql_buf, params)?;
            }
            Action::Export => {
                dml::encode_export(cmd, sql_buf, params)?;
            }
            Action::Explain | Action::ExplainAnalyze => {
                dml::encode_explain(cmd, sql_buf, params)?;
            }
            Action::Truncate => dml::encode_truncate(cmd, sql_buf)?,
            Action::Lock => dml::encode_lock_table(cmd, sql_buf)?,
            Action::Put => return Err(dml::reject_put()),
            Action::Make => ddl::encode_make(cmd, sql_buf)?,
            Action::Index => ddl::encode_index(cmd, sql_buf)?,
            Action::Drop => ddl::encode_drop_table(cmd, sql_buf),
            Action::DropIndex => ddl::encode_drop_index(cmd, sql_buf),
            Action::Alter => ddl::encode_alter_add_column(cmd, sql_buf)?,
            Action::AlterAddConstraint => ddl::encode_alter_add_check_constraint(cmd, sql_buf)?,
            Action::AlterDropConstraint => ddl::encode_alter_drop_constraint(cmd, sql_buf)?,
            Action::AlterDrop => ddl::encode_alter_drop_column(cmd, sql_buf)?,
            Action::AlterType => ddl::encode_alter_column_type(cmd, sql_buf)?,
            Action::Mod => ddl::encode_rename_column(cmd, sql_buf)?,
            Action::CreateView => ddl::encode_create_view(cmd, sql_buf, params)?,
            Action::DropView => ddl::encode_drop_view(cmd, sql_buf),
            Action::CreateMaterializedView => {
                ddl::encode_create_materialized_view(cmd, sql_buf, params)?
            }
            Action::RefreshMaterializedView => ddl::encode_refresh_materialized_view(cmd, sql_buf),
            Action::DropMaterializedView => ddl::encode_drop_materialized_view(cmd, sql_buf),
            Action::CreateFunction => ddl::encode_create_function(cmd, sql_buf)?,
            Action::DropFunction => ddl::encode_drop_function(cmd, sql_buf),
            Action::CreateTrigger => ddl::encode_create_trigger(cmd, sql_buf)?,
            Action::DropTrigger => ddl::encode_drop_trigger(cmd, sql_buf)?,
            Action::CreateExtension => ddl::encode_create_extension(cmd, sql_buf)?,
            Action::DropExtension => ddl::encode_drop_extension(cmd, sql_buf),
            Action::CommentOn => ddl::encode_comment_on(cmd, sql_buf),
            Action::CreateSequence => ddl::encode_create_sequence(cmd, sql_buf)?,
            Action::DropSequence => ddl::encode_drop_sequence(cmd, sql_buf),
            Action::AlterSequence => ddl::encode_alter_sequence(cmd, sql_buf)?,
            Action::CreateEnum => ddl::encode_create_enum(cmd, sql_buf),
            Action::DropEnum => ddl::encode_drop_enum(cmd, sql_buf),
            Action::AlterEnumAddValue => ddl::encode_alter_enum_add_value(cmd, sql_buf),
            Action::AlterSetNotNull => ddl::encode_alter_set_not_null(cmd, sql_buf)?,
            Action::AlterDropNotNull => ddl::encode_alter_drop_not_null(cmd, sql_buf)?,
            Action::AlterSetDefault => ddl::encode_alter_set_default(cmd, sql_buf)?,
            Action::AlterDropDefault => ddl::encode_alter_drop_default(cmd, sql_buf)?,
            Action::AlterEnableRls => ddl::encode_alter_enable_rls(cmd, sql_buf),
            Action::AlterDisableRls => ddl::encode_alter_disable_rls(cmd, sql_buf),
            Action::AlterForceRls => ddl::encode_alter_force_rls(cmd, sql_buf),
            Action::AlterNoForceRls => ddl::encode_alter_no_force_rls(cmd, sql_buf),
            Action::Call => ddl::encode_call(cmd, sql_buf),
            Action::Do => ddl::encode_do(cmd, sql_buf),
            Action::SessionSet => ddl::encode_session_set(cmd, sql_buf),
            Action::SessionShow => ddl::encode_session_show(cmd, sql_buf),
            Action::SessionReset => ddl::encode_session_reset(cmd, sql_buf),
            Action::CreateDatabase => ddl::encode_create_database(cmd, sql_buf),
            Action::DropDatabase => ddl::encode_drop_database(cmd, sql_buf),
            Action::Grant => ddl::encode_grant(cmd, sql_buf)?,
            Action::Revoke => ddl::encode_revoke(cmd, sql_buf)?,
            Action::CreatePolicy => ddl::encode_create_policy(cmd, sql_buf)?,
            Action::DropPolicy => ddl::encode_drop_policy(cmd, sql_buf)?,
            Action::Listen => ddl::encode_listen(cmd, sql_buf),
            Action::Unlisten => ddl::encode_unlisten(cmd, sql_buf),
            Action::Notify => ddl::encode_notify(cmd, sql_buf),
            Action::Savepoint => ddl::encode_savepoint(cmd, sql_buf),
            Action::ReleaseSavepoint => ddl::encode_release_savepoint(cmd, sql_buf),
            Action::RollbackToSavepoint => ddl::encode_rollback_to_savepoint(cmd, sql_buf),
            Action::JsonTable => return Err(reject_json_table()),
            _ => return Err(EncodeError::UnsupportedAction(cmd.action)),
        }
        Self::reject_sql_nul(sql_buf)?;
        Ok(())
    }

    /// Encode a Qail to SQL string + params (for prepared statement caching).
    pub fn encode_cmd_sql(cmd: &Qail) -> EncodeSqlResult {
        let mut sql_buf = BytesMut::with_capacity(256);
        let mut params: Vec<Option<Vec<u8>>> = Vec::new();
        Self::reject_misplaced_from_source(cmd)?;

        match cmd.action {
            Action::Get | Action::With => {
                dml::encode_select_statement(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Cnt => {
                dml::encode_count(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Add => {
                dml::encode_insert(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Set => {
                dml::encode_update(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Del => {
                dml::encode_delete(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Merge => {
                dml::encode_merge(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Export => {
                dml::encode_export(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Explain | Action::ExplainAnalyze => {
                dml::encode_explain(cmd, &mut sql_buf, &mut params)?;
            }
            Action::Truncate => dml::encode_truncate(cmd, &mut sql_buf)?,
            Action::Lock => dml::encode_lock_table(cmd, &mut sql_buf)?,
            Action::Put => return Err(dml::reject_put()),
            Action::Make => ddl::encode_make(cmd, &mut sql_buf)?,
            Action::Index => ddl::encode_index(cmd, &mut sql_buf)?,
            Action::Drop => ddl::encode_drop_table(cmd, &mut sql_buf),
            Action::DropIndex => ddl::encode_drop_index(cmd, &mut sql_buf),
            Action::Alter => ddl::encode_alter_add_column(cmd, &mut sql_buf)?,
            Action::AlterAddConstraint => {
                ddl::encode_alter_add_check_constraint(cmd, &mut sql_buf)?
            }
            Action::AlterDropConstraint => ddl::encode_alter_drop_constraint(cmd, &mut sql_buf)?,
            Action::AlterDrop => ddl::encode_alter_drop_column(cmd, &mut sql_buf)?,
            Action::AlterType => ddl::encode_alter_column_type(cmd, &mut sql_buf)?,
            Action::Mod => ddl::encode_rename_column(cmd, &mut sql_buf)?,
            Action::CreateView => ddl::encode_create_view(cmd, &mut sql_buf, &mut params)?,
            Action::DropView => ddl::encode_drop_view(cmd, &mut sql_buf),
            Action::CreateMaterializedView => {
                ddl::encode_create_materialized_view(cmd, &mut sql_buf, &mut params)?
            }
            Action::RefreshMaterializedView => {
                ddl::encode_refresh_materialized_view(cmd, &mut sql_buf)
            }
            Action::DropMaterializedView => ddl::encode_drop_materialized_view(cmd, &mut sql_buf),
            Action::CreateFunction => ddl::encode_create_function(cmd, &mut sql_buf)?,
            Action::DropFunction => ddl::encode_drop_function(cmd, &mut sql_buf),
            Action::CreateTrigger => ddl::encode_create_trigger(cmd, &mut sql_buf)?,
            Action::DropTrigger => ddl::encode_drop_trigger(cmd, &mut sql_buf)?,
            Action::CreateExtension => ddl::encode_create_extension(cmd, &mut sql_buf)?,
            Action::DropExtension => ddl::encode_drop_extension(cmd, &mut sql_buf),
            Action::CommentOn => ddl::encode_comment_on(cmd, &mut sql_buf),
            Action::CreateSequence => ddl::encode_create_sequence(cmd, &mut sql_buf)?,
            Action::DropSequence => ddl::encode_drop_sequence(cmd, &mut sql_buf),
            Action::AlterSequence => ddl::encode_alter_sequence(cmd, &mut sql_buf)?,
            Action::CreateEnum => ddl::encode_create_enum(cmd, &mut sql_buf),
            Action::DropEnum => ddl::encode_drop_enum(cmd, &mut sql_buf),
            Action::AlterEnumAddValue => ddl::encode_alter_enum_add_value(cmd, &mut sql_buf),
            Action::AlterSetNotNull => ddl::encode_alter_set_not_null(cmd, &mut sql_buf)?,
            Action::AlterDropNotNull => ddl::encode_alter_drop_not_null(cmd, &mut sql_buf)?,
            Action::AlterSetDefault => ddl::encode_alter_set_default(cmd, &mut sql_buf)?,
            Action::AlterDropDefault => ddl::encode_alter_drop_default(cmd, &mut sql_buf)?,
            Action::AlterEnableRls => ddl::encode_alter_enable_rls(cmd, &mut sql_buf),
            Action::AlterDisableRls => ddl::encode_alter_disable_rls(cmd, &mut sql_buf),
            Action::AlterForceRls => ddl::encode_alter_force_rls(cmd, &mut sql_buf),
            Action::AlterNoForceRls => ddl::encode_alter_no_force_rls(cmd, &mut sql_buf),
            Action::Call => ddl::encode_call(cmd, &mut sql_buf),
            Action::Do => ddl::encode_do(cmd, &mut sql_buf),
            Action::SessionSet => ddl::encode_session_set(cmd, &mut sql_buf),
            Action::SessionShow => ddl::encode_session_show(cmd, &mut sql_buf),
            Action::SessionReset => ddl::encode_session_reset(cmd, &mut sql_buf),
            Action::CreateDatabase => ddl::encode_create_database(cmd, &mut sql_buf),
            Action::DropDatabase => ddl::encode_drop_database(cmd, &mut sql_buf),
            Action::Grant => ddl::encode_grant(cmd, &mut sql_buf)?,
            Action::Revoke => ddl::encode_revoke(cmd, &mut sql_buf)?,
            Action::CreatePolicy => ddl::encode_create_policy(cmd, &mut sql_buf)?,
            Action::DropPolicy => ddl::encode_drop_policy(cmd, &mut sql_buf)?,
            Action::Listen => ddl::encode_listen(cmd, &mut sql_buf),
            Action::Unlisten => ddl::encode_unlisten(cmd, &mut sql_buf),
            Action::Notify => ddl::encode_notify(cmd, &mut sql_buf),
            Action::Savepoint => ddl::encode_savepoint(cmd, &mut sql_buf),
            Action::ReleaseSavepoint => ddl::encode_release_savepoint(cmd, &mut sql_buf),
            Action::RollbackToSavepoint => ddl::encode_rollback_to_savepoint(cmd, &mut sql_buf),
            Action::JsonTable => return Err(reject_json_table()),
            _ => return Err(EncodeError::UnsupportedAction(cmd.action)),
        }

