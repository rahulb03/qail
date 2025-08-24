//! Native access-policy wrappers for qail-pg execution APIs.

use qail_core::access::{AccessContext, AccessError, AccessPolicy};
use qail_core::ast::Qail;

use super::{
    AstPipelineMode, AutoCountPlan, PgDriver, PgError, PgPool, PgResult, PgRow, PooledConnection,
    PreparedAstQuery, QueryResult, ResultFormat,
};

fn access_denied_error(err: AccessError) -> PgError {
    PgError::Query(format!("Access denied by policy: {}", err))
}

fn check_access(policy: &AccessPolicy, ctx: &AccessContext, cmd: &Qail) -> PgResult<()> {
    policy.check_command(ctx, cmd).map_err(access_denied_error)
}

fn check_all_access(policy: &AccessPolicy, ctx: &AccessContext, cmds: &[Qail]) -> PgResult<()> {
    for cmd in cmds {
        check_access(policy, ctx, cmd)?;
    }
    Ok(())
}

fn copy_export_table_command(table: &str, columns: &[String]) -> Qail {
    Qail::export(table).columns(columns.iter().map(String::as_str))
}

impl PgDriver {
    /// Check a command against an access policy without executing it.
    pub fn check_access(
        &self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<()> {
        check_access(access_policy, access_ctx, cmd)
    }

    /// Execute a checked QAIL command and fetch all rows using the default text format.
    pub async fn fetch_all_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all(cmd).await
    }

    /// Execute a checked QAIL command and fetch all rows using an explicit result format.
    pub async fn fetch_all_with_format_checked(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all_with_format(cmd, result_format).await
    }

    /// Execute a checked QAIL command using the uncached path.
    pub async fn fetch_all_uncached_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all_uncached(cmd).await
    }

    /// Execute a checked QAIL command using the uncached path and explicit result format.
    pub async fn fetch_all_uncached_with_format_checked(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all_uncached_with_format(cmd, result_format)
            .await
    }

    /// Execute a checked QAIL command using the fast path.
    pub async fn fetch_all_fast_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all_fast(cmd).await
    }

    /// Execute a checked QAIL command using the fast path and explicit result format.
    pub async fn fetch_all_fast_with_format_checked(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<PgRow>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_all_fast_with_format(cmd, result_format).await
    }

    /// Execute a checked QAIL command and fetch one row.
    pub async fn fetch_one_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<PgRow> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_one(cmd).await
    }

    /// Prepare a checked AST query once and return a reusable frozen handle.
    ///
    /// Policy is checked at prepare time. Callers that need per-request policy
    /// changes should prepare per request or execute through the non-prepared
    /// checked wrappers.
    pub async fn prepare_ast_query_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<PreparedAstQuery> {
        check_access(access_policy, access_ctx, cmd)?;
        self.prepare_ast_query(cmd).await
    }

    /// Execute a checked QAIL command and decode rows into typed structs.
    pub async fn fetch_typed_checked<T: super::row::QailRow>(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<T>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_typed(cmd).await
    }

    /// Execute a checked QAIL command and decode typed rows using an explicit result format.
    pub async fn fetch_typed_with_format_checked<T: super::row::QailRow>(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Vec<T>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_typed_with_format(cmd, result_format).await
    }

    /// Execute a checked QAIL command and decode one typed row.
    pub async fn fetch_one_typed_checked<T: super::row::QailRow>(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Option<T>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_one_typed(cmd).await
    }

    /// Execute a checked QAIL command and decode one typed row using an explicit format.
    pub async fn fetch_one_typed_with_format_checked<T: super::row::QailRow>(
        &mut self,
        cmd: &Qail,
        result_format: ResultFormat,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<Option<T>> {
        check_access(access_policy, access_ctx, cmd)?;
        self.fetch_one_typed_with_format(cmd, result_format).await
    }

    /// Execute a checked mutation command.
    pub async fn execute_checked(
        &mut self,
        cmd: &Qail,
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<u64> {
        check_access(access_policy, access_ctx, cmd)?;
        self.execute(cmd).await
    }

    /// Bulk insert checked AST rows using PostgreSQL COPY.
    pub async fn copy_bulk_checked(
        &mut self,
        cmd: &Qail,
        rows: &[Vec<qail_core::ast::Value>],
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<u64> {
        check_access(access_policy, access_ctx, cmd)?;
        self.copy_bulk(cmd, rows).await
    }

    /// Bulk insert checked pre-encoded COPY bytes.
    pub async fn copy_bulk_bytes_checked(
        &mut self,
        cmd: &Qail,
        data: &[u8],
        access_ctx: &AccessContext,
        access_policy: &AccessPolicy,
    ) -> PgResult<u64> {
        check_access(access_policy, access_ctx, cmd)?;
        self.copy_bulk_bytes(cmd, data).await
    }
