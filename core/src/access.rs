//! Native vertical access policy checks.
//!
//! Row-level security decides which rows a subject can see. This module covers
//! the vertical layer: which operations and columns a subject may use before a
//! driver sends the AST to a backend.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{
    CageKind, Condition, ConflictAction, Expr, FromSource, MergeAction, MergeSource, Qail, Value,
};

mod columns;
mod config;
mod error;
mod ident;
mod model;
mod operations;

use columns::{
    check_named_read_column, check_projection_rule, check_qualified_read_column, create_columns,
    expr_projects_all_columns, projection_restricted_action, update_columns,
};
use ident::{normalize_column_name, normalize_table_ref, target_refs_for_command};

pub use error::{AccessError, AccessErrorKind, AccessPolicyLoadError};
pub use model::{AccessContext, AccessDecision, AccessOperation, ColumnRule, TableAccessPolicy};
pub use operations::required_operations_for_command;

/// Complete access policy set.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccessPolicy {
    /// Default decision when no exact or wildcard table policy matches.
    pub default_decision: AccessDecision,
    /// Table policies by table name. `"*"` is a wildcard fallback.
    #[serde(default)]
    pub tables: BTreeMap<String, TableAccessPolicy>,
}

impl AccessPolicy {
    /// Check whether a command is allowed for the supplied context.
    pub fn check_command(&self, ctx: &AccessContext, cmd: &Qail) -> Result<(), AccessError> {
        self.check_command_inner(ctx, cmd)
    }

    fn check_command_inner(&self, ctx: &AccessContext, cmd: &Qail) -> Result<(), AccessError> {
        if ctx.bypasses_access() {
            return Ok(());
        }

        for cte in &cmd.ctes {
            self.check_command_inner(ctx, &cte.base_query)?;
            if let Some(recursive_query) = &cte.recursive_query {
                self.check_command_inner(ctx, recursive_query)?;
            }
        }
        for (_, set_query) in &cmd.set_ops {
            self.check_command_inner(ctx, set_query)?;
        }
        if let Some(source_query) = &cmd.source_query {
            self.check_command_inner(ctx, source_query)?;
        }
        // The derived relation's own reads are checked here; its alias is then
        // treated like a CTE name below.
        match &cmd.from_source {
            Some(FromSource::Subquery { query, .. }) => self.check_command_inner(ctx, query)?,
            Some(FromSource::Function { args, .. }) => {
                for arg in args {
                    self.check_expr(ctx, arg)?;
                }
            }
            None => {}
        }
        if let Some(merge) = &cmd.merge {
            match &merge.source {
                MergeSource::Query { query, .. } => self.check_command_inner(ctx, query)?,
                MergeSource::Table { name, .. } => self.check_merge_table_source(ctx, name)?,
            }
        }

        let table = normalize_table_ref(&cmd.table);
        if table.is_empty() {
            return Err(AccessError::new(
                String::new(),
                None,
                AccessErrorKind::EmptyTable,
            ));
        }

        self.check_embedded_queries(ctx, cmd)?;
        self.check_condition_read_columns(&table, cmd)?;

        let mut cte_names: BTreeSet<String> = cmd
            .ctes
            .iter()
            .map(|cte| normalize_table_ref(&cte.name))
            .collect();
        if let Some(source) = &cmd.from_source {
            cte_names.insert(normalize_table_ref(source.alias()));
        }
        self.check_join_read_access(ctx, cmd, &cte_names)?;
        self.check_auxiliary_read_access(ctx, cmd, &cte_names)?;

        let required_ops = required_operations_for_command(cmd).ok_or_else(|| {
            AccessError::new(
                table.clone(),
                None,
                AccessErrorKind::UnsupportedAction(cmd.action),
            )
        })?;
        if cte_names.contains(&table) {
            if required_ops.iter().all(|op| *op == AccessOperation::Read) {
                return Ok(());
            }
            return Err(AccessError::new(
                table,
                None,
                AccessErrorKind::CteMutationUnsupported,
            ));
        }

        for operation in &required_ops {
            self.check_table_operation(ctx, &table, *operation)?;
        }

        if required_ops.contains(&AccessOperation::Read) && projection_restricted_action(cmd.action)
        {
            self.check_read_columns(&table, AccessOperation::Read, &cmd.columns)?;
        }

        if required_ops.contains(&AccessOperation::Create) {
            let columns = create_columns(cmd)?;
            self.check_write_columns(&table, AccessOperation::Create, &columns)?;
        }

        if required_ops.contains(&AccessOperation::Update) {
            let columns = update_columns(cmd)?;
            self.check_write_columns(&table, AccessOperation::Update, &columns)?;
        }

        if let Some(returning) = &cmd.returning {
            self.check_returning_columns(&table, returning)?;
        }

        Ok(())
    }

    fn check_merge_table_source(
        &self,
        ctx: &AccessContext,
        source_table: &str,
    ) -> Result<(), AccessError> {
        let table = normalize_table_ref(source_table);
        if table.is_empty() {
            return Err(AccessError::new(
                String::new(),
                Some(AccessOperation::Read),
                AccessErrorKind::EmptyTable,
            ));
        }

        self.check_table_operation(ctx, &table, AccessOperation::Read)?;
        if self
            .table_policy(&table)
            .is_some_and(|policy| policy.read_columns.is_restrictive())
        {
            return Err(AccessError::new(
                table,
                Some(AccessOperation::Read),
                AccessErrorKind::SourceTableColumnPolicyUnsupported,
            ));
        }
        Ok(())
    }

    fn check_table_operation(
        &self,
        ctx: &AccessContext,
        table: &str,
        operation: AccessOperation,
    ) -> Result<(), AccessError> {
        let Some(policy) = self.table_policy(table) else {
            return match self.default_decision {
                AccessDecision::Allow => Ok(()),
                AccessDecision::Deny => Err(AccessError::new(
                    table.to_string(),
                    Some(operation),
                    AccessErrorKind::NoPolicy,
                )),
            };
        };

        if !ctx.has_any_role(&policy.require_any_role) {
            return Err(AccessError::new(
                table.to_string(),
                Some(operation),
                AccessErrorKind::MissingRole {
                    required: policy.require_any_role.clone(),
                },
            ));
        }

        if !ctx.has_all_scopes(&policy.require_scopes) {
            return Err(AccessError::new(
                table.to_string(),
                Some(operation),
                AccessErrorKind::MissingScope {
                    required: policy.require_scopes.clone(),
                },
            ));
        }

        if !policy.allows_operation(operation) {
            return Err(AccessError::new(
                table.to_string(),
                Some(operation),
                AccessErrorKind::OperationDenied,
            ));
        }

        Ok(())
    }

    fn check_join_read_access(
        &self,
        ctx: &AccessContext,
        cmd: &Qail,
        cte_names: &BTreeSet<String>,
    ) -> Result<(), AccessError> {
