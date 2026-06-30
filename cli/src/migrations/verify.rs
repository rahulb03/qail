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

        let mut columns = table.columns.clone();
        columns.sort_by(|a, b| a.name.cmp(&b.name));
        for col in columns {
            let fk = col
                .foreign_key
                .as_ref()
                .map(|fk| {
                    format!(
                        "{}:{}:{:?}:{:?}",
                        fk.table, fk.column, fk.on_delete, fk.on_update
                    )
                })
                .unwrap_or_else(|| "-".to_string());
            let generated = match &col.generated {
                Some(Generated::AlwaysStored(_)) => "stored".to_string(),
                Some(Generated::AlwaysVirtual(_)) => "virtual".to_string(),
                Some(Generated::AlwaysIdentity) => {
                    format!("identity{}", col.identity_options.to_sql())
                }
                Some(Generated::ByDefaultIdentity) => {
                    format!("identity_by_default{}", col.identity_options.to_sql())
                }
                None => "-".to_string(),
            };
            lines.push(format!(
                "C|{}|{}|{}|nullable={}|pk={}|unique={}|fk={}|gen={}|collate={}",
                table.name,
                col.name,
                col.data_type.to_pg_type(),
                effective_nullable(&col),
                col.primary_key,
                col.unique,
                fk,
                generated,
                col.collation.as_deref().unwrap_or("-")
            ));
        }

        // Temporal keys carry no column flags; without these lines a missing
        // WITHOUT OVERLAPS key or PERIOD would fingerprint the same. Names are
        // left out: an unnamed key gets a server-chosen name.
        let mut temporal_lines: Vec<String> = table
            .temporal_keys
            .iter()
            .map(|key| {
                format!(
                    "K|{}|pk={}|cols={}|period={}",
                    table.name,
                    key.primary,
                    key.columns.join(","),
                    key.period
                )
            })
            .chain(
                table
                    .multi_column_fks
                    .iter()
                    .filter(|fk| fk.period)
                    .map(|fk| {
                        format!(
                            "P|{}|cols={}|ref={}({})",
                            table.name,
                            fk.columns.join(","),
                            fk.ref_table,
                            fk.ref_columns.join(",")
                        )
                    }),
            )
            .collect();
        temporal_lines.sort();
        lines.extend(temporal_lines);
    }

    let mut indexes = schema.indexes.clone();
    indexes.sort_by(|a, b| a.table.cmp(&b.table).then(a.name.cmp(&b.name)));
    for idx in indexes {
        // Fingerprint only simple indexes currently represented by introspection.
        if !is_simple_index(&idx) {
            continue;
        }
        lines.push(format!(
            "I|{}|{}|unique={}|cols={}|with={}",
            idx.table,
            idx.name,
            idx.unique,
            idx.columns
                .iter()
                .map(|c| normalize_ident(c))
                .collect::<Vec<_>>()
                .join(","),
            normalized_storage_params(&idx.storage_params)
        ));
    }

    lines
}

fn verify_foreign_keys(expected: &Schema, live: &Schema) -> Result<()> {
    let mut errors = Vec::<String>::new();
    for (table_name, expected_table) in &expected.tables {
        let Some(live_table) = live.tables.get(table_name) else {
            errors.push(format!("table '{}' missing in live schema", table_name));
            continue;
        };

        for expected_col in &expected_table.columns {
            let Some(expected_fk) = &expected_col.foreign_key else {
                continue;
            };
            let live_col = live_table
                .columns
                .iter()
                .find(|c| c.name == expected_col.name);
            let Some(live_col) = live_col else {
                errors.push(format!(
                    "column '{}.{}' missing in live schema",
                    table_name, expected_col.name
                ));
                continue;
            };

            match &live_col.foreign_key {
                Some(live_fk)
                    if live_fk.table == expected_fk.table
                        && live_fk.column == expected_fk.column
                        && live_fk.on_delete == expected_fk.on_delete
                        && live_fk.on_update == expected_fk.on_update => {}
                Some(live_fk) => {
                    errors.push(format!(
                        "FK mismatch for '{}.{}': expected {}.{} ({:?}/{:?}), got {}.{} ({:?}/{:?})",
                        table_name,
                        expected_col.name,
                        expected_fk.table,
                        expected_fk.column,
                        expected_fk.on_delete,
                        expected_fk.on_update,
                        live_fk.table,
                        live_fk.column,
                        live_fk.on_delete,
                        live_fk.on_update
                    ));
                }
                None => errors.push(format!(
                    "FK missing for '{}.{}' (expected {}.{})",
                    table_name, expected_col.name, expected_fk.table, expected_fk.column
                )),
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "Foreign key verification failed:\n{}",
            errors.join("\n")
        ))
    }
}

fn verify_indexes(expected: &Schema, live: &Schema) -> Result<()> {
    let mut live_index_keys = HashSet::<String>::new();
    for idx in &live.indexes {
        if !is_simple_index(idx) {
            continue;
        }
        let key = index_key(
            idx.table.as_str(),
            idx.name.as_str(),
            idx.unique,
            &idx.columns,
            &idx.storage_params,
        );
        live_index_keys.insert(key);
    }

    let mut missing = Vec::<String>::new();
    let mut skipped = 0usize;
    for idx in &expected.indexes {
        if !is_simple_index(idx) {
            skipped += 1;
            continue;
        }
        let key = index_key(
            idx.table.as_str(),
            idx.name.as_str(),
            idx.unique,
            &idx.columns,
            &idx.storage_params,
        );
        if !live_index_keys.contains(&key) {
            missing.push(format!(
                "{} on {} ({})",
                idx.name,
                idx.table,
                idx.columns.join(", ")
            ));
        }
    }
