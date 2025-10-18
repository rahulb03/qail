//! Pool unit tests.

use crate::driver::pool::churn::*;
use crate::driver::pool::config::*;
use crate::driver::pool::connection::PoolSlot;
use crate::driver::pool::gss::*;
use crate::driver::pool::levels::LevelClaim;
use crate::driver::pool::lifecycle::*;
use crate::driver::pool::{PgPool, PoolConfig, PooledConnection};
use crate::driver::{AuthSettings, GssEncMode, PgConnection, PgError, TlsMode};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[test]
fn test_pool_config() {
    let config = PoolConfig::new("localhost", 5432, "user", "testdb")
        .password("secret123")
        .max_connections(20)
        .min_connections(5);

    assert_eq!(config.host, "localhost");
    assert_eq!(config.port, 5432);
    assert_eq!(config.user, "user");
    assert_eq!(config.database, "testdb");
    assert_eq!(config.password, Some("secret123".to_string()));
    assert_eq!(config.max_connections, 20);
    assert_eq!(config.min_connections, 5);
}

#[test]
fn test_pool_config_defaults() {
    let config = PoolConfig::new("localhost", 5432, "user", "testdb");
    assert_eq!(config.max_connections, 10);
    assert_eq!(config.min_connections, 1);
    assert_eq!(config.idle_timeout, Duration::from_secs(600));
    assert_eq!(config.acquire_timeout, Duration::from_secs(30));
    assert_eq!(config.connect_timeout, Duration::from_secs(10));
    assert_eq!(config.leaked_cleanup_queue, 64);
    assert!(config.password.is_none());
    assert_eq!(config.tls_mode, TlsMode::Prefer);
    assert!(config.tls_ca_cert_pem.is_none());
    assert!(config.mtls.is_none());
    assert!(config.auth_settings.allow_scram_sha_256);
    assert!(!config.auth_settings.allow_md5_password);
    assert!(!config.auth_settings.allow_cleartext_password);
    assert_eq!(config.gss_connect_retries, 2);
    assert_eq!(config.gss_retry_base_delay, Duration::from_millis(150));
    assert_eq!(config.gss_circuit_breaker_threshold, 8);
    assert_eq!(config.gss_circuit_breaker_window, Duration::from_secs(30));
    assert_eq!(config.gss_circuit_breaker_cooldown, Duration::from_secs(15));
    assert_eq!(config.gss_enc_mode, GssEncMode::Disable);
    assert!(!config.io_uring);
}

#[test]
fn test_gss_enc_mode_parse() {
    assert_eq!(
        GssEncMode::parse_gssencmode("disable"),
        Some(GssEncMode::Disable)
    );
    assert_eq!(
        GssEncMode::parse_gssencmode("prefer"),
        Some(GssEncMode::Prefer)
    );
    assert_eq!(
        GssEncMode::parse_gssencmode("require"),
        Some(GssEncMode::Require)
    );
    assert_eq!(
        GssEncMode::parse_gssencmode("PREFER"),
        Some(GssEncMode::Prefer)
    );
    assert_eq!(
        GssEncMode::parse_gssencmode("  Require  "),
        Some(GssEncMode::Require)
    );
    assert_eq!(GssEncMode::parse_gssencmode(""), None);
    assert_eq!(GssEncMode::parse_gssencmode("invalid"), None);
    assert_eq!(GssEncMode::parse_gssencmode("allow"), None);
}

#[test]
fn test_gss_enc_mode_default() {
    assert_eq!(GssEncMode::default(), GssEncMode::Disable);
}

#[test]
fn test_url_gssencmode_disable() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    apply_url_query_params(&mut config, "gssencmode=disable", "localhost").unwrap();
    assert_eq!(config.gss_enc_mode, GssEncMode::Disable);
}

#[test]
fn test_url_gssencmode_prefer() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    apply_url_query_params(&mut config, "gssencmode=prefer", "localhost").unwrap();
    assert_eq!(config.gss_enc_mode, GssEncMode::Prefer);
}

#[test]
fn test_url_gssencmode_require() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    apply_url_query_params(&mut config, "gssencmode=require", "localhost").unwrap();
    assert_eq!(config.gss_enc_mode, GssEncMode::Require);
}

#[test]
fn test_url_gssencmode_invalid() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    let err = apply_url_query_params(&mut config, "gssencmode=bogus", "localhost");
    assert!(err.is_err());
}

#[test]
fn test_url_io_uring_opt_in() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");

    apply_url_query_params(&mut config, "io_uring=true", "localhost").unwrap();

    assert!(config.io_uring);
}

#[test]
fn test_url_io_uring_rejects_invalid_bool() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    let err = apply_url_query_params(&mut config, "io_uring=auto", "localhost");

    assert!(err.is_err());
}

#[test]
fn test_url_gssencmode_with_sslmode() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    apply_url_query_params(
        &mut config,
        "gssencmode=prefer&sslmode=require",
        "localhost",
    )
    .unwrap();
    assert_eq!(config.gss_enc_mode, GssEncMode::Prefer);
    assert_eq!(config.tls_mode, TlsMode::Require);
}

#[test]
fn test_url_query_params_are_percent_decoded() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");

    apply_url_query_params(&mut config, "%73slmode=re%71uire", "localhost").unwrap();

    assert_eq!(config.tls_mode, TlsMode::Require);
}

#[test]
fn test_url_query_params_reject_invalid_percent_encoded_utf8() {
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");

    let err = apply_url_query_params(&mut config, "sslmode=%FF", "localhost")
        .expect_err("invalid percent-decoded UTF-8 must fail");

    assert!(err.to_string().contains("percent-encoding"));
}

#[test]
fn test_url_gssencmode_require_sslmode_require_is_valid() {
    // libpq allows this — negotiation resolves precedence, not config parsing.
    let mut config = PoolConfig::new("localhost", 5432, "u", "db");
    apply_url_query_params(
        &mut config,
        "gssencmode=require&sslmode=require",
        "localhost",
    )
    .unwrap();
    assert_eq!(config.gss_enc_mode, GssEncMode::Require);
    assert_eq!(config.tls_mode, TlsMode::Require);
}

#[test]
fn test_pool_config_builder_chaining() {
    let config = PoolConfig::new("db.example.com", 5433, "admin", "prod")
        .password("p@ss")
        .max_connections(50)
        .min_connections(10)
        .idle_timeout(Duration::from_secs(300))
        .acquire_timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .max_lifetime(Duration::from_secs(3600))
        .leaked_cleanup_queue(32)
        .gss_connect_retries(4)
        .gss_retry_base_delay(Duration::from_millis(250))
        .gss_circuit_breaker_threshold(12)
        .gss_circuit_breaker_window(Duration::from_secs(45))
        .gss_circuit_breaker_cooldown(Duration::from_secs(20))
        .test_on_acquire(false)
        .io_uring(true);

    assert_eq!(config.host, "db.example.com");
    assert_eq!(config.port, 5433);
    assert_eq!(config.max_connections, 50);
    assert_eq!(config.min_connections, 10);
    assert_eq!(config.idle_timeout, Duration::from_secs(300));
    assert_eq!(config.acquire_timeout, Duration::from_secs(5));
    assert_eq!(config.connect_timeout, Duration::from_secs(3));
    assert_eq!(config.max_lifetime, Some(Duration::from_secs(3600)));
    assert_eq!(config.leaked_cleanup_queue, 32);
    assert_eq!(config.gss_connect_retries, 4);
    assert_eq!(config.gss_retry_base_delay, Duration::from_millis(250));
    assert_eq!(config.gss_circuit_breaker_threshold, 12);
    assert!(config.io_uring);
    assert_eq!(config.gss_circuit_breaker_window, Duration::from_secs(45));
    assert_eq!(config.gss_circuit_breaker_cooldown, Duration::from_secs(20));
    assert!(!config.test_on_acquire);
}

#[test]
fn test_validate_pool_config_rejects_zero_max_connections() {
    let config = PoolConfig::new("localhost", 5432, "user", "db")
        .max_connections(0)
        .min_connections(0);
    let err = validate_pool_config(&config).expect_err("expected invalid max_connections");
    assert!(err.to_string().contains("max_connections must be >= 1"));
}

#[test]
fn test_validate_pool_config_rejects_min_greater_than_max() {
    let config = PoolConfig::new("localhost", 5432, "user", "db")
        .max_connections(2)
        .min_connections(3);
    let err = validate_pool_config(&config).expect_err("expected invalid min/max");
    assert!(
        err.to_string()
            .contains("min_connections (3) must be <= max_connections (2)")
    );
}

#[test]
fn test_validate_pool_config_rejects_zero_acquire_timeout() {
    let config = PoolConfig::new("localhost", 5432, "user", "db").acquire_timeout(Duration::ZERO);
    let err = validate_pool_config(&config).expect_err("expected invalid acquire_timeout");
    assert!(err.to_string().contains("acquire_timeout must be > 0"));
}

#[test]
fn test_validate_pool_config_rejects_zero_connect_timeout() {
    let config = PoolConfig::new("localhost", 5432, "user", "db").connect_timeout(Duration::ZERO);
    let err = validate_pool_config(&config).expect_err("expected invalid connect_timeout");
    assert!(err.to_string().contains("connect_timeout must be > 0"));
}

#[test]
fn test_validate_pool_config_rejects_zero_leaked_cleanup_queue() {
    let config = PoolConfig::new("localhost", 5432, "user", "db").leaked_cleanup_queue(0);
    let err = validate_pool_config(&config).expect_err("expected invalid leaked_cleanup_queue");
    assert!(
        err.to_string()
            .contains("leaked_cleanup_queue must be >= 1")
    );
}

#[tokio::test]
async fn test_close_graceful_waits_for_active_connections_to_drain() {
    let pool = PgPool::connect(
        PoolConfig::new_dev("localhost", 5432, "user", "db")
            .min_connections(0)
            .max_connections(1),
    )
    .await
    .expect("pool should initialize without dialing with min_connections=0");

    pool.inner.active_count.store(1, Ordering::Relaxed);
    let pool_clone = pool.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        pool_clone.inner.active_count.store(0, Ordering::Relaxed);
    });

    let started = Instant::now();
    pool.close_graceful(Duration::from_millis(200)).await;
    assert!(
        started.elapsed() >= Duration::from_millis(50),
        "close_graceful should wait for active connections to drain"
    );
    assert!(pool.is_closed());
}

#[tokio::test]
async fn test_close_graceful_unblocks_waiting_acquire() {
    let pool = PgPool::connect(
        PoolConfig::new_dev("localhost", 5432, "user", "db")
            .min_connections(0)
            .max_connections(1),
    )
    .await
    .expect("pool should initialize without dialing with min_connections=0");

    let permit = pool
        .inner
        .semaphore
        .acquire()
        .await
        .expect("semaphore permit");
    permit.forget();

    let pool_clone = pool.clone();
    let waiter = tokio::spawn(async move { pool_clone.acquire_raw().await });
    tokio::time::sleep(Duration::from_millis(30)).await;

    pool.close_graceful(Duration::from_millis(200)).await;

    let res = tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("waiting acquire should unblock quickly after close")
