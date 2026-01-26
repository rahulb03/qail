//! DDL properties read by `qail pull` encode identically in the native encoder
//! and the SQL preview, and the server keeps them (gaps.md A5, D12, D13, D14,
//! E12, F12).
//!
//! Live check (temp objects only):
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test ddl_pull_identity -- --ignored --nocapture

use qail_core::ast::{
    Action, ColumnGeneration, Constraint, Expr, FunctionDef, FunctionOptions, IdentityOptions,
    IndexDef, Qail, TriggerDef, TriggerEvent, TriggerTiming,
};
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult};

fn native(cmd: &Qail) -> Result<String, String> {
    AstEncoder::encode_cmd_sql(cmd)
        .map(|(sql, params)| {
            assert!(params.is_empty(), "DDL carries no bind params");
            sql
        })
        .map_err(|e| e.to_string())
}

fn table_cmd(table: &str) -> Qail {
    Qail {
        action: Action::Make,
        table: table.to_string(),
        columns: vec![
            Expr::Def {
                name: "id".into(),
                data_type: "BIGINT".into(),
                constraints: vec![
                    Constraint::PrimaryKey,
                    Constraint::Generated(ColumnGeneration::Identity {
                        by_default: true,
                        options: IdentityOptions {
                            start: Some(100),
                            increment: Some(5),
                            min_value: Some(50),
                            max_value: Some(100_000),
                            cache: Some(10),
                            cycle: true,
                        },
                    }),
                ],
            },
            Expr::Def {
                name: "name".into(),
                data_type: "TEXT".into(),
                constraints: vec![Constraint::Nullable, Constraint::Collate("C".into())],
            },
            Expr::Def {
                name: "doc".into(),
                data_type: "JSON".into(),
                constraints: vec![Constraint::Nullable],
            },
            Expr::Def {
                name: "label".into(),
                data_type: "VARCHAR".into(),
                constraints: vec![Constraint::Nullable],
            },
            Expr::Def {
                name: "seq_val".into(),
                data_type: "INT".into(),
                constraints: vec![Constraint::Nullable],
            },
        ],
        ..Default::default()
    }
}

fn index_cmd(table: &str) -> Qail {
    Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "qail_probe_name_idx".into(),
            table: table.to_string(),
            columns: vec!["name".into()],
            storage_params: vec!["fillfactor=70".into()],
            ..Default::default()
        })),
        ..Default::default()
    }
}

fn function_cmd(name: &str) -> Qail {
    Qail {
        action: Action::CreateFunction,
        function_def: Some(Box::new(FunctionDef {
            name: name.to_string(),
            args: vec!["x int".into()],
            returns: "int".into(),
            body: "SELECT x + 1".into(),
            language: Some("sql".into()),
            volatility: Some("immutable".into()),
            options: FunctionOptions {
                strict: true,
                security_definer: true,
                leakproof: false,
                parallel: Some("safe".into()),
                cost: Some("50".into()),
                rows: None,
                config: vec!["search_path TO 'pg_catalog', 'pg_temp'".into()],
            },
        })),
        ..Default::default()
    }
