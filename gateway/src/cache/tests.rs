use super::*;

#[test]
fn test_cache_hit_miss() {
    let cache = QueryCache::new(CacheConfig::default());

    assert!(cache.get("get users").is_none());

    cache.set("get users", "users", r#"{"rows":[]}"#.to_string());
    assert!(cache.get("get users").is_some());

    let stats = cache.stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 1);
}

#[test]
fn test_cache_invalidation() {
    let cache = QueryCache::new(CacheConfig::default());

    cache.set("get users", "users", r#"{"rows":[]}"#.to_string());
    assert!(cache.get("get users").is_some());

    cache.invalidate_table("users");
    assert!(cache.get("get users").is_none());
}

#[test]
fn test_cache_disabled() {
    let cache = QueryCache::new(CacheConfig {
        enabled: false,
        ..Default::default()
    });

    cache.set("get users", "users", r#"{"rows":[]}"#.to_string());
    assert!(cache.get("get users").is_none());
}

#[test]
fn test_write_then_read_consistency() {
    let cache = QueryCache::new(CacheConfig::default());

    cache.set(
        "SELECT * FROM users",
        "users",
        r#"{"version":"v1"}"#.to_string(),
    );
    assert_eq!(
        cache.get("SELECT * FROM users").unwrap(),
        r#"{"version":"v1"}"#
    );

    cache.invalidate_table("users");
    assert!(
        cache.get("SELECT * FROM users").is_none(),
        "Must not return stale data after invalidation"
    );

    cache.set(
        "SELECT * FROM users",
        "users",
        r#"{"version":"v2"}"#.to_string(),
    );
    assert_eq!(
        cache.get("SELECT * FROM users").unwrap(),
        r#"{"version":"v2"}"#
    );
}

#[test]
fn test_cross_table_isolation() {
    let cache = QueryCache::new(CacheConfig::default());

    cache.set("SELECT * FROM users", "users", "users_data".to_string());
    cache.set("SELECT * FROM orders", "orders", "orders_data".to_string());

    cache.invalidate_table("users");

    assert!(
        cache.get("SELECT * FROM users").is_none(),
        "users should be invalidated"
    );
    assert!(
        cache.get("SELECT * FROM orders").is_some(),
        "orders should NOT be invalidated"
    );
}

#[test]
fn test_multi_table_entry_invalidates_from_any_table() {
    let cache = QueryCache::new(CacheConfig::default());

    cache.set_for_tables(
        "SELECT * FROM orders JOIN users",
        &["orders", "users"],
        "joined_data".to_string(),
    );
    assert!(cache.get("SELECT * FROM orders JOIN users").is_some());

    cache.invalidate_table("users");

    assert!(
        cache.get("SELECT * FROM orders JOIN users").is_none(),
        "joined cache entry should be invalidated when a related table changes"
    );
}

#[test]
fn test_invalidate_all_clears_entries_and_table_index() {
    let cache = QueryCache::new(CacheConfig::default());

    cache.set("SELECT * FROM users", "users", "users_data".to_string());
    cache.set("SELECT * FROM orders", "orders", "orders_data".to_string());

    cache.invalidate_all();

    assert!(cache.get("SELECT * FROM users").is_none());
    assert!(cache.get("SELECT * FROM orders").is_none());
    assert!(
        cache
            .table_keys
            .read()
            .expect("table index lock")
            .is_empty()
    );
}

#[test]
fn test_ttl_expiry() {
    let cache = QueryCache::new(CacheConfig {
        ttl: Duration::from_millis(50),
        ..Default::default()
    });

    cache.set("query", "table", "data".to_string());
    assert!(cache.get("query").is_some(), "Should hit immediately");

    std::thread::sleep(Duration::from_millis(60));
    assert!(cache.get("query").is_none(), "Should miss after TTL expiry");
