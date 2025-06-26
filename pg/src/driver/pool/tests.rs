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
