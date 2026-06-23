//! Apply module tests.

#[cfg(test)]
mod suite {
    use super::super::backfill::{
        enforce_contract_safety, parse_backfill_spec, split_schema_table,
    };
    use super::super::codegen::{
        commands_to_sql, parse_qail_to_commands_strict, parse_qail_to_sql,
    };
    use super::super::discovery::{
        detect_phase, discover_migrations, normalize_group_key, parse_drop_targets,
    };
    use super::super::types::{
        BackfillTransform, BackfillTransformOp, MigrateDirection, MigrationPhase,
    };
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_parse_booking_to_sql() {
        let input = r#"
table booking_orders {
  id                    uuid primary_key default gen_random_uuid()
  hold_id               uuid nullable
  connection_id         uuid nullable
  voyage_id             uuid nullable
  operator_id           uuid not_null
  status                text not_null default 'Draft'
  total_fare            bigint not_null
  currency              text not_null default 'IDR'
  nationality           text not_null default 'indo'
  pax_breakdown         jsonb not_null default '{}'
  contact_info          jsonb not_null default '{}'
  pricing_breakdown     jsonb nullable
  passenger_details     jsonb nullable default '[]'
  connection_snapshot   jsonb nullable
  invoice_number        text nullable unique
  booking_number        text nullable
  metadata              jsonb nullable
  user_id               uuid nullable
  agent_id              uuid nullable
  created_at            timestamptz not_null default now()
  updated_at            timestamptz not_null default now()

  enable_rls
  force_rls
}

index idx_booking_orders_operator on booking_orders (operator_id)
index idx_booking_orders_status on booking_orders (status)
index idx_booking_orders_user on booking_orders (user_id)
"#;
        let sql = parse_qail_to_sql(input).expect("parse_qail_to_sql should succeed");
        assert!(
            sql.contains("CREATE TABLE IF NOT EXISTS booking_orders"),
            "SQL should contain CREATE TABLE"
        );
        assert!(
            sql.contains("ALTER TABLE booking_orders ENABLE ROW LEVEL SECURITY"),
            "SQL should enable RLS"
        );
        assert!(
            sql.contains("ALTER TABLE booking_orders FORCE ROW LEVEL SECURITY"),
            "SQL should force RLS"
        );
        assert!(
            sql.contains("CREATE INDEX IF NOT EXISTS idx_booking_orders_operator"),
            "SQL should create indexes"
        );
        assert!(
            sql.contains("CREATE INDEX IF NOT EXISTS idx_booking_orders_status"),
            "SQL should create status index"
        );
        assert!(
            sql.contains("CREATE INDEX IF NOT EXISTS idx_booking_orders_user"),
            "SQL should create user index"
        );
    }

    #[test]
    fn test_parse_paren_based_booking() {
        let input = r#"
table orders (
    id                    uuid primary_key default gen_random_uuid(),
    operator_id           uuid,
    status                varchar not_null default 'Draft',
    total_fare            bigint not_null,
    currency              varchar not_null default 'IDR',
    pax_breakdown         jsonb not_null default '{}',
    contact_info          jsonb not_null default '{}',
    created_at            timestamptz not_null default now(),
    updated_at            timestamptz not_null default now()
) enable_rls

index idx_orders_operator on orders (operator_id)
index idx_orders_status on orders (status)
"#;
        let sql = parse_qail_to_sql(input).expect("paren-based parse should succeed");
        assert!(!sql.contains("( ("), "SQL should not have double parens");
        assert!(
            sql.contains("CREATE TABLE IF NOT EXISTS orders"),
            "SQL should contain CREATE TABLE"
        );
        assert!(
            sql.contains("ALTER TABLE orders ENABLE ROW LEVEL SECURITY"),
            "SQL should enable RLS"
        );
        assert!(
            sql.contains("CREATE INDEX IF NOT EXISTS idx_orders_operator"),
            "SQL should create indexes"
        );
    }

    #[test]
    fn test_parse_qail_to_commands_strict_basic() {
        let input = r#"
table users (
    id uuid primary_key,
    name text not null
) enable_rls

index idx_users_name on users (name)
"#;
        let cmds = parse_qail_to_commands_strict(input).expect("strict compile should succeed");
        assert!(
            cmds.iter()
                .any(|c| matches!(c.action, qail_core::ast::Action::Make)),
            "should include CREATE TABLE"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c.action, qail_core::ast::Action::Index)),
            "should include CREATE INDEX"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c.action, qail_core::ast::Action::AlterEnableRls)),
            "should include ENABLE RLS"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c.action, qail_core::ast::Action::AlterForceRls)),
            "should include FORCE RLS"
        );
    }

    #[test]
    fn test_parse_qail_to_commands_strict_preserves_migrate_schema_rls_once() {
        let input = r#"
table docs {
    id uuid primary_key
    tenant_id uuid not_null

    enable_rls
    force_rls
}
"#;

        let cmds = parse_qail_to_commands_strict(input).expect("strict compile should succeed");
        let enable_count = cmds
            .iter()
            .filter(|c| matches!(c.action, qail_core::ast::Action::AlterEnableRls))
            .count();
        let force_count = cmds
            .iter()
            .filter(|c| matches!(c.action, qail_core::ast::Action::AlterForceRls))
            .count();

        assert_eq!(enable_count, 1, "ENABLE RLS should be emitted once");
        assert_eq!(force_count, 1, "FORCE RLS should be emitted once");
    }

    #[test]
    fn test_parse_qail_to_commands_strict_supports_explicit_alter_add_column_lines() {
        let input = r#"
alter whatsapp_phone_configs add automation_reply_enabled:boolean:default=true
alter whatsapp_phone_configs add ai_reply_enabled:boolean:default=true
ALTER whatsapp_phone_configs ADD fallback_reply_enabled:boolean:default=false
"#;

        let cmds =
            parse_qail_to_commands_strict(input).expect("explicit alter lines should compile");
        assert_eq!(cmds.len(), 3);
        assert!(
            cmds.iter()
                .all(|cmd| matches!(cmd.action, qail_core::ast::Action::Alter)),
            "all commands should compile to ALTER ADD COLUMN"
        );
        assert!(
            cmds.iter().all(|cmd| cmd.table == "whatsapp_phone_configs"),
            "all alter commands should target whatsapp_phone_configs"
        );

        let first_constraints = match &cmds[0].columns[0] {
            qail_core::ast::Expr::Def {
                name, constraints, ..
            } => {
                assert_eq!(name, "automation_reply_enabled");
                constraints
            }
            other => panic!("expected column definition, got {:?}", other),
        };
        assert!(
            first_constraints
                .iter()
                .any(|constraint| matches!(constraint, qail_core::ast::Constraint::Default(val) if val == "true")),
            "first alter command should preserve DEFAULT true"
        );
    }

    #[test]
    fn test_parse_qail_to_commands_strict_supports_mixed_explicit_alter_and_table_blocks() {
        let input = r#"
-- mixed production-style migration
alter tenants add public_booking_enabled:BOOLEAN:default=true
alter tenants add vendor_confirmation_office_hours:JSONB:default='{}'::jsonb

table booking_operator_offers {
  id UUID primary_key default gen_random_uuid()
  order_id UUID not_null
  expires_at TIMESTAMPTZ not_null
}

index idx_booking_operator_offers_due on booking_operator_offers (expires_at)
"#;

        let cmds = parse_qail_to_commands_strict(input)
            .expect("mixed explicit alter and table block should compile");

        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd.action, qail_core::ast::Action::Alter)),
            "explicit ALTER ADD COLUMN should compile"
        );
        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd.action, qail_core::ast::Action::Make)),
            "table block should compile"
        );
        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd.action, qail_core::ast::Action::Index)),
            "index block should compile"
        );
    }

    #[test]
    fn test_parse_qail_to_commands_strict_supports_explicit_check_constraint_replacement() {
        let input = r#"
alter transfer_bookings drop constraint chk_booking_status
alter transfer_bookings add constraint chk_booking_status check(status IN ('requested', 'confirmed', 'acknowledged'))
"#;

        let cmds =
            parse_qail_to_commands_strict(input).expect("explicit constraint lines should compile");
        assert_eq!(cmds.len(), 2);
        assert!(matches!(
            cmds[0].action,
            qail_core::ast::Action::AlterDropConstraint
        ));
        assert_eq!(cmds[0].channel.as_deref(), Some("chk_booking_status"));
        assert!(matches!(
            cmds[1].action,
            qail_core::ast::Action::AlterAddConstraint
        ));
        assert_eq!(cmds[1].channel.as_deref(), Some("chk_booking_status"));
        assert_eq!(
            cmds[1].payload.as_deref(),
            Some("status IN ('requested', 'confirmed', 'acknowledged')")
        );

