use super::*;
use axum::http::StatusCode;
use axum::response::IntoResponse;

#[tokio::test]
async fn test_rate_limiter() {
    let limiter = RateLimiter::new(10.0, 5); // 10/s, burst 5

    // First 5 requests should pass (burst)
    for i in 0..5 {
        assert!(
            limiter.check("test").await.is_ok(),
            "Request {} should pass",
            i
        );
    }

    // 6th request should fail (bucket empty)
    assert!(
        limiter.check("test").await.is_err(),
        "Request 6 should fail"
    );

    // Different key should have its own bucket
    assert!(
        limiter.check("other").await.is_ok(),
        "Other key should pass"
    );
}

#[tokio::test]
async fn rate_limiter_rejects_invalid_refill_rates() {
    for rate in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
        let limiter = RateLimiter::new(rate, 1);
        assert!(limiter.check("test").await.is_ok());
        assert!(limiter.check("test").await.is_err());

        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        assert!(
            limiter.check("test").await.is_err(),
            "invalid rate {rate:?} must not refill tokens"
        );
    }
}

#[test]
fn test_allow_list() {
    let mut allow_list = QueryAllowList::new();
    allow_list.allow("SELECT users");
    assert!(allow_list.is_allowed("SELECT users"));
    assert!(!allow_list.is_allowed("DROP TABLE users"));
}

#[test]
fn allow_list_empty_file_enables_fail_closed_mode() {
    let tmp_path = std::env::temp_dir().join(format!(
        "qail_allowlist_empty_{}.txt",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos()
    ));
    std::fs::write(&tmp_path, "\n# comments only\n\n").expect("should write allow-list file");

    let mut allow_list = QueryAllowList::new();
    allow_list
        .load_from_file(tmp_path.to_str().expect("utf8 path"))
        .expect("load should succeed");

    assert!(
        allow_list.is_enabled(),
        "allow-list should be enabled after load"
    );
    assert_eq!(allow_list.len(), 0);
    assert!(!allow_list.is_allowed("SELECT users"), "must fail closed");

    let _ = std::fs::remove_file(tmp_path);
}

#[test]
fn allow_list_file_matches_commands_by_ast_and_ignores_sql_lines() {
    let tmp_path = std::env::temp_dir().join(format!(
        "qail_allowlist_ast_{}.txt",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos()
    ));
    std::fs::write(
        &tmp_path,
        "get users fields id where active = true\nSELECT id FROM orders\n",
    )
    .expect("should write allow-list file");

    let mut allow_list = QueryAllowList::new();
    allow_list
        .load_from_file(tmp_path.to_str().expect("utf8 path"))
        .expect("load should succeed");
    let _ = std::fs::remove_file(tmp_path);

    let listed = qail_core::ast::Qail::get("users")
