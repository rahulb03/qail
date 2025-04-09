//! Post-apply verification gates for migration safety.

use crate::colors::*;
use anyhow::{Result, anyhow, bail};
use qail_core::ast::{Operator, Qail};
use qail_core::migrate::{Column, Generated, Index, Schema, policy::PolicyPermissiveness};
use qail_pg::driver::PgDriver;
use std::collections::{BTreeSet, HashSet};

/// Run post-apply verification before migration record/commit.
pub async fn post_apply_verify(
    driver: &mut PgDriver,
    expected_schema: &Schema,
    cmds: &[Qail],
) -> Result<()> {
    println!();
    println!("{}", "🧪 Post-Apply Verification".cyan().bold());

    let live_schema = crate::shadow::introspect_schema(driver).await?;

    verify_schema_fingerprint(expected_schema, &live_schema)?;
    println!("  {} Schema fingerprint match", "✓".green());

    verify_foreign_keys(expected_schema, &live_schema)?;
    println!("  {} Foreign key validation passed", "✓".green());

    verify_indexes(expected_schema, &live_schema)?;
    println!("  {} Index validation passed", "✓".green());

    verify_policies(driver, expected_schema).await?;
    println!("  {} Policy validation passed", "✓".green());

    smoke_read_checks(driver, expected_schema, cmds).await?;
    println!("  {} Smoke query checks passed", "✓".green());

    Ok(())
}

fn verify_schema_fingerprint(expected: &Schema, live: &Schema) -> Result<()> {
    let expected_lines = schema_fingerprint_lines(expected);
    let live_lines = schema_fingerprint_lines(live);

    let expected_fp = crate::time::md5_hex(&expected_lines.join("\n"));
    let live_fp = crate::time::md5_hex(&live_lines.join("\n"));

    if expected_fp == live_fp {
        return Ok(());
    }

    let expected_set: BTreeSet<String> = expected_lines.into_iter().collect();
    let live_set: BTreeSet<String> = live_lines.into_iter().collect();

    let missing: Vec<String> = expected_set
        .difference(&live_set)
        .take(8)
        .cloned()
        .collect();
    let unexpected: Vec<String> = live_set
        .difference(&expected_set)
        .take(8)
        .cloned()
        .collect();

    let mut details = String::new();
    if !missing.is_empty() {
        details.push_str(&format!("\n  Missing ({}) sample:", missing.len()));
        for line in &missing {
            details.push_str(&format!("\n    - {}", line));
        }
    }
    if !unexpected.is_empty() {
        details.push_str(&format!("\n  Unexpected ({}) sample:", unexpected.len()));
        for line in &unexpected {
            details.push_str(&format!("\n    - {}", line));
        }
    }

    bail!(
        "Schema fingerprint mismatch after apply (expected={}, live={}).{}",
        expected_fp,
        live_fp,
        details
    );
}

fn schema_fingerprint_lines(schema: &Schema) -> Vec<String> {
    let mut lines = Vec::new();

    let mut table_names: Vec<String> = schema.tables.keys().cloned().collect();
    table_names.sort();
    for table_name in table_names {
        let Some(table) = schema.tables.get(&table_name) else {
            continue;
        };
        lines.push(format!(
            "T|{}|rls={}|force={}",
            table.name, table.enable_rls, table.force_rls
        ));

