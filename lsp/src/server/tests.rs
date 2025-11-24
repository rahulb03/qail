use super::*;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tower_lsp::LspService;

fn create_temp_dir(prefix: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after epoch")
        .as_nanos();
    dir.push(format!(
        "qail_lsp_{prefix}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn rust_query_span_detection_covers_chain_lines() {
    let src = r#"async fn run(pool: &Pool) {
    let rows = query("SELECT * FROM users")
        .fetch_all(pool)
        .await;
}"#;

    let query = extract_rust_query_at_line(src, 2).expect("query should match span");
    assert_eq!(query.kind, EmbeddedQueryKind::Sql);
    assert_eq!(query.text, "SELECT * FROM users");
}

#[test]
fn rust_query_kind_marks_qail_text() {
    let src = r#"async fn run(pool: &Pool) {
    let rows = query("get users fields id")
        .fetch_all(pool)
        .await;
}"#;

    let query = extract_rust_query_at_line(src, 1).expect("query expected");
    assert_eq!(query.kind, EmbeddedQueryKind::Qail);
}

#[test]
fn rust_query_kind_marks_sql_cte_text() {
    let src = r#"async fn run(pool: &Pool) {
    let rows = query("WITH x AS (SELECT id FROM users) SELECT id FROM x")
        .fetch_all(pool)
        .await;
}"#;

    let query = extract_rust_query_at_line(src, 1).expect("query expected");
    assert_eq!(query.kind, EmbeddedQueryKind::Sql);

    let diags = collect_rust_qail_diagnostics(src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn rust_qail_diagnostics_ignore_query_calls_inside_comments_and_literals() {
    let src = r##"async fn run(pool: &Pool) {
    // query("get users fields where").fetch_all(pool).await;
    /*
    query("get orders fields where")
        .fetch_all(pool)
        .await;
    */
    let doc = "query(\"get teams fields where\").fetch_all(pool).await";
    let raw = r#"query("get logs fields where").fetch_all(pool).await"#;
    let rows = query("get users fields id")
        .fetch_all(pool)
        .await;
}"##;

    let diags = collect_rust_qail_diagnostics(src);

    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn qail_classifier_rejects_sql_prefix() {
    assert!(!looks_like_qail_query("SELECT id FROM users"));
    assert!(looks_like_qail_query("get users fields id"));
}

#[test]
fn text_query_extraction_supports_multiline_literals() {
    let src = r#"const q = `
get users
fields id, email
where active = true
`;"#;

    let query = extract_text_query_at_line(src, 2).expect("query expected");
    assert_eq!(query.kind, EmbeddedQueryKind::Qail);
    assert_eq!(
        query.text,
        "get users\nfields id, email\nwhere active = true"
    );
}

#[test]
fn text_query_extraction_marks_sql_literals() {
    let src = r#"const sql = "
SELECT id, email
