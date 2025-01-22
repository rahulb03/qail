//! Lock/impact risk preflight for migration apply.

use crate::colors::*;
use crate::migrations::EnforcementMode;
use anyhow::{Result, anyhow};
use qail_core::ast::{Action, Expr, JoinKind, Qail};
use qail_pg::driver::PgDriver;
use std::collections::HashMap;

const MIB: i64 = 1024 * 1024;
const GIB: i64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockLevel {
    None,
    ShareUpdateExclusive,
    AccessExclusive,
}

impl std::fmt::Display for LockLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, "NONE"),
            Self::ShareUpdateExclusive => write!(f, "SHARE UPDATE EXCLUSIVE"),
            Self::AccessExclusive => write!(f, "ACCESS EXCLUSIVE"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct TableStats {
    est_rows: i64,
    total_bytes: i64,
}

#[derive(Debug, Clone)]
struct RiskEntry {
    step: usize,
    action: Action,
    table: String,
    lock_level: LockLevel,
    est_rows: i64,
    total_bytes: i64,
    score: u8,
    reason: String,
}

/// Fail risky migration plans unless explicitly allowed.
pub async fn preflight_lock_risk(
    driver: &mut PgDriver,
    cmds: &[Qail],
    allow_lock_risk: bool,
    policy_mode: EnforcementMode,
    policy_max_score: u8,
) -> Result<()> {
    let mut stats_cache: HashMap<String, TableStats> = HashMap::new();
    let mut risky = Vec::<RiskEntry>::new();

    for (idx, cmd) in cmds.iter().enumerate() {
        let lock_level = lock_level_for_action(cmd.action);
        if matches!(lock_level, LockLevel::None) {
            continue;
        }

        let stats = if let Some(existing) = stats_cache.get(&cmd.table) {
            *existing
        } else {
            let fetched = fetch_table_stats(driver, &cmd.table).await?;
            stats_cache.insert(cmd.table.clone(), fetched);
            fetched
        };

        let score = risk_score(lock_level, stats);
        let reason = risk_reason(lock_level, stats, score, policy_max_score);
        if let Some(reason) = reason {
            risky.push(RiskEntry {
                step: idx + 1,
                action: cmd.action,
                table: cmd.table.clone(),
                lock_level,
                est_rows: stats.est_rows,
                total_bytes: stats.total_bytes,
                score,
                reason,
            });
        }
    }

    if risky.is_empty() {
        println!("  {} Lock-risk preflight passed", "✓".green());
        return Ok(());
    }

    println!();
    println!("{}", "🚦 Lock Risk Preflight".yellow().bold());
    for entry in &risky {
        println!(
            "  {} [{}] {} {}.{} rows≈{} size≈{} score={} ({})",
            "⚠".yellow(),
            entry.step.to_string().cyan(),
            format!("{}", entry.action).yellow(),
            entry.table.cyan(),
            entry.lock_level.to_string().yellow(),
            format_compact_count(entry.est_rows).red().bold(),
            format_bytes(entry.total_bytes).red().bold(),
            entry.score.to_string().red().bold(),
            entry.reason.red()
        );
    }
    println!();

    match policy_mode {
        EnforcementMode::Allow => {
            println!(
                "{}",
                "⚠️  Proceeding despite lock-risk findings due to migrations.policy.lock_risk=allow"
                    .yellow()
            );
            Ok(())
        }
        EnforcementMode::Deny => Err(anyhow!(
            "Migration blocked by lock-risk policy (migrations.policy.lock_risk=deny, {} risky operation(s)).",
            risky.len()
        )),
        EnforcementMode::RequireFlag => {
            if allow_lock_risk {
                println!(
                    "{}",
                    "⚠️  Proceeding despite lock-risk findings due to --allow-lock-risk".yellow()
                );
                Ok(())
            } else {
                Err(anyhow!(
                    "Migration blocked by lock-risk guardrails ({} risky operation(s)). Re-run with --allow-lock-risk to override.",
