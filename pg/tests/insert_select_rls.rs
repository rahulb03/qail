//! INSERT SELECT scope stamping, using synthetic TEMP tables for live checks.

use qail_core::ast::{CageKind, Expr, Qail, Value};
use qail_core::rls::RlsContext;
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult};
use std::sync::Once;

const TARGET: &str = "qail_scope_select_target";
const SOURCE: &str = "qail_scope_select_source";
const OWNED: &str = "qail_scope_select_owned";
const OWNER_SOURCE: &str = "qail_scope_select_owner_source";
const IDENTITY: &str = "qail_scope_select_identity";

fn setup() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        qail_core::rls::init_scope_registries_from_tables(
            &[
                (TARGET, "tenant_id"),
                (SOURCE, "tenant_id"),
                (OWNED, "tenant_id"),
                (OWNER_SOURCE, "tenant_id"),
                (IDENTITY, "tenant_id"),
                ("qail_scope_identity_input", "tenant_id"),
                ("qail_scope_org_source", "org_id"),
                ("qail_scope_ambiguous", "scope_id"),
            ],
            &[
                (OWNED, "owner_id"),
                (OWNER_SOURCE, "owner_id"),
                ("qail_scope_owner_only", "owner_id"),
                ("qail_scope_ambiguous", "scope_id"),
            ],
        )
        .unwrap();
    });
}

fn insert(target: &str, columns: &[&str], projection: &[&str]) -> Qail {
    let mut cmd = Qail::add(target).columns(columns.iter().copied());
    cmd.source_query = Some(Box::new(
        Qail::get(SOURCE)
            .columns(projection.iter().copied())
            .eq("enabled", true),
    ));
    cmd
}

#[test]
fn insert_select_scope_stamps_projection_without_payload() {
    setup();
    for explicit in [false, true] {
        let columns = if explicit {
            vec!["id", "tenant_id"]
        } else {
            vec!["id"]
        };
        let cmd = insert(TARGET, &columns, &columns)
            .returning(["id", "tenant_id"])
            .with_rls(&RlsContext::tenant("tenant'a"))
            .unwrap();
        println!(
            "baseline shape: native={:?} preview={}",
            AstEncoder::encode_cmd_sql(&cmd),
            cmd.to_sql()
        );
        assert!(
            !cmd.cages
                .iter()
                .any(|c| matches!(c.kind, CageKind::Payload))
        );
        assert_eq!(
            cmd.columns,
            vec![Expr::Named("id".into()), Expr::Named("tenant_id".into())]
        );
        assert_eq!(
            cmd.source_query.as_ref().unwrap().columns[1],
            Expr::Literal(Value::String("tenant'a".into()))
        );
        let (sql, params) = AstEncoder::encode_cmd_sql(&cmd).unwrap();
        assert_eq!(
            params,
            vec![Some(b"t".to_vec()), Some(b"tenant'a".to_vec())]
        );
        assert!(sql.contains("enabled = $1"));
        assert!(sql.contains("tenant_id = $2"));
        println!("native={sql} params={params:?} preview={}", cmd.to_sql());
        assert!(sql.contains("WHERE"));
        assert!(cmd.to_sql().contains("tenant''a"));
        let repeated = cmd
            .clone()
            .with_rls(&RlsContext::tenant("tenant'a"))
            .unwrap();
        assert_eq!(cmd, repeated);
    }
}

#[test]
fn insert_select_scope_handles_owner_and_global() {
    setup();
    let owned = insert(OWNED, &["id"], &["id"])
        .with_rls(&RlsContext::tenant("tenant-a").with_user("user-a"))
