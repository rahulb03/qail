//! Chunked backfill system and contract safety enforcement.

use super::discovery::{is_valid_ident, parse_drop_targets};
use super::types::{BackfillRun, BackfillSpec, BackfillTransform, BackfillTransformOp};
use crate::colors::*;
use crate::migrations::maybe_failpoint;
use anyhow::{Context, Result, anyhow, bail};
use qail_core::analyzer::{CodebaseScanner, QueryType};
use qail_core::ast::{Action, Constraint, Expr, Qail};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn parse_backfill_spec(
    content: &str,
    default_chunk_size: usize,
) -> Result<Option<BackfillSpec>> {
    let mut entries = BTreeMap::<String, String>::new();

    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("-- @backfill.") else {
            continue;
        };
        let Some((raw_key, raw_val)) = rest.split_once(':') else {
            bail!(
                "Invalid backfill directive '{}'. Expected '-- @backfill.<key>: <value>'",
                trimmed
            );
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim().to_string();
        if !val.is_empty() {
            entries.insert(key, val);
        }
    }

    if entries.is_empty() {
        return Ok(None);
    }

    // Enforce directive-only: reject files that mix directives with SQL/QAIL body.
    // Non-directive, non-comment, non-blank lines indicate a body that would be silently skipped.
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") || trimmed.starts_with('#') {
            continue;
        }
        bail!(
            "Backfill directive file must only contain `-- @backfill.*` directives and comments, \
             but found non-directive body: '{}'. Move schema/data SQL to a separate expand or \
             contract migration.",
            if trimmed.len() > 80 {
                &trimmed[..80]
            } else {
                trimmed
            }
        );
    }

    let table = entries
        .remove("table")
        .ok_or_else(|| anyhow!("Missing backfill directive: -- @backfill.table: <table>"))?;
    let pk_column = entries
        .remove("pk")
        .ok_or_else(|| anyhow!("Missing backfill directive: -- @backfill.pk: <pk_column>"))?;
    let (set_column, source_column, transform) = if entries.contains_key("set") {
        if entries.contains_key("set_column")
            || entries.contains_key("set_source")
            || entries.contains_key("set_transform")
        {
            bail!(
                "Use either legacy -- @backfill.set or structured set directives (-- @backfill.set_column / set_source / set_transform), not both"
            );
        }
        let set_clause = entries
            .remove("set")
            .ok_or_else(|| anyhow!("Missing backfill directive: -- @backfill.set: <col = expr>"))?;
        parse_set_clause(&set_clause)?
    } else {
        let set_column = entries.remove("set_column").ok_or_else(|| {
            anyhow!("Missing backfill directive: -- @backfill.set_column: <column>")
        })?;
        let source_column = entries.remove("set_source").ok_or_else(|| {
            anyhow!("Missing backfill directive: -- @backfill.set_source: <column>")
        })?;
        let transform = parse_transform(
            entries
                .remove("set_transform")
                .as_deref()
                .unwrap_or("identity"),
        )?;
        (set_column, source_column, transform)
    };

    let where_null_column = if let Some(raw_where_null) = entries.remove("where_null") {
        parse_where_null(&raw_where_null)?
    } else if let Some(raw_where) = entries.remove("where") {
        parse_where_is_null(&raw_where)?
    } else {
        None
    };

    let chunk_size = if let Some(raw_chunk) = entries.remove("chunk_size") {
        raw_chunk
            .parse::<usize>()
            .map_err(|_| anyhow!("Invalid -- @backfill.chunk_size: '{}'", raw_chunk))?
    } else if let Some(raw_chunk) = entries.remove("chunk") {
        raw_chunk
            .parse::<usize>()
            .map_err(|_| anyhow!("Invalid -- @backfill.chunk: '{}'", raw_chunk))?
    } else {
        default_chunk_size.max(1)
    };

