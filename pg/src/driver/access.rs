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
