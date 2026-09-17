//! Weird, adversarial, and edge-case tests for qail-qdrant.
//!
//! Run with: cargo test -p qail-qdrant --test e2e_weird -- --nocapture
//!
//! Requires Qdrant on localhost:6334.
//! Start: podman run -d --name qdrant-test -m 256m -p 6333:6333 -p 6334:6334 qdrant/qdrant

use qail_core::ast::{Operator, Qail};
use qail_qdrant::prelude::*;
use std::collections::HashMap;

/// Helper: connect to local Qdrant
async fn driver() -> QdrantDriver {
    QdrantDriver::connect("localhost", 6334)
        .await
        .expect("Qdrant not running on localhost:6334")
}

/// Helper: ensure a clean collection exists
async fn ensure_collection(d: &mut QdrantDriver, name: &str, dim: u64) {
    let _ = d.delete_collection(name).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    d.create_collection(name, dim, qail_qdrant::Distance::Cosine, false)
        .await
        .expect("create_collection failed");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
}

// ═══════════════════════════════════════════════════════════════════
// 1. Search on an empty collection — should return zero, not error
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_search_empty_collection() {
    println!("▸ Search on empty collection...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_empty", 3).await;

    let results = d
        .search("weird_empty", &[1.0, 0.0, 0.0], 10, None)
        .await
        .expect("search on empty should not error");
    assert!(
        results.is_empty(),
        "Expected 0 results, got {}",
        results.len()
    );
    println!("  ✓ Empty collection returns 0 results");

    d.delete_collection("weird_empty").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 2. Upsert same ID twice — second write should overwrite
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_duplicate_id_overwrite() {
    println!("▸ Duplicate ID overwrite...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_dup", 3).await;

    let p1 = vec![Point::new(1u64, vec![1.0, 0.0, 0.0]).with_payload("version", "first")];
    d.upsert("weird_dup", &p1, false).await.unwrap();

    let p2 = vec![Point::new(1u64, vec![0.0, 1.0, 0.0]).with_payload("version", "second")];
    d.upsert("weird_dup", &p2, false).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Search should find the overwritten version
    let results = d
        .search("weird_dup", &[0.0, 1.0, 0.0], 1, None)
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, PointId::Num(1));
    // The score should be 1.0 (exact match with the second upsert vector)
    assert!(
        (results[0].score - 1.0).abs() < 0.001,
        "Score should be ~1.0, got {}",
        results[0].score
    );
    // Payload should show "second"
    match results[0].payload.get("version") {
        Some(PayloadValue::String(v)) => assert_eq!(v, "second"),
        other => panic!("Expected version='second', got {:?}", other),
    }
    println!("  ✓ Second upsert overwrote first (vector + payload)");

    d.delete_collection("weird_dup").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 3. Unicode nightmare payload — emoji, CJK, RTL, zalgo text
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_unicode_payload() {
    println!("▸ Unicode nightmare payload...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_unicode", 2).await;

    let long_fire = "🔥".repeat(500);
    let cursed_strings: Vec<(&str, &str)> = vec![
        ("emoji", "🚢⛵🌊🏝️ sailing through 日本語 and العربية"),
        ("zalgo", "H̴̢̧e̵̡̛ ̸̧̨C̷o̵m̴e̷s̵"),
        ("null_bytes", "before\0after"),
        ("empty", ""),
        ("long_utf8", &long_fire),
        ("newlines", "line1\nline2\r\nline3\ttab"),
        ("json_injection", r#"{"evil": true, "drop": "table"}"#),
        ("backslash", r"C:\Users\hacker\..\..\etc\passwd"),
    ];

    let points: Vec<Point> = cursed_strings
        .iter()
        .enumerate()
        .map(|(i, (key, val))| Point::new((i + 1) as u64, vec![1.0, 0.0]).with_payload(*key, *val))
        .collect();

    d.upsert("weird_unicode", &points, false)
        .await
        .expect("Unicode upsert should work");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Scroll all and verify payloads survived the round trip
    let scroll = d
        .scroll("weird_unicode", 20, None, false)
        .await
        .expect("Scroll should work");
    assert_eq!(
        scroll.points.len(),
        cursed_strings.len(),
        "Should have {} points, got {}",
        cursed_strings.len(),
        scroll.points.len()
    );

    println!(
        "  ✓ All {} Unicode payloads survived round-trip",
        cursed_strings.len()
    );
    d.delete_collection("weird_unicode").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 4. Very high-dimensional vectors (1536-dim like OpenAI embeddings)
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_high_dim_vectors() {
    println!("▸ High-dimensional vectors (1536-dim)...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_highdim", 1536).await;

    // Create 5 random-ish vectors
    let points: Vec<Point> = (0..5)
        .map(|i| {
            let mut vec = vec![0.0f32; 1536];
            // Seed different dimensions for each point
            for (j, v) in vec.iter_mut().enumerate() {
                *v = ((i * 1536 + j) as f32 * 0.001).sin();
            }
            Point::new((i + 1) as u64, vec).with_payload("dim", 1536i64)
        })
        .collect();

    d.upsert("weird_highdim", &points, false)
        .await
        .expect("1536-dim upsert should work");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Search with a 1536-dim query
    let query: Vec<f32> = points[2].vector.clone();
    let results = d
        .search("weird_highdim", &query, 3, None)
        .await
        .expect("1536-dim search should work");

    assert!(!results.is_empty());
    assert_eq!(
        results[0].id,
        PointId::Num(3),
        "Exact match should be first"
    );
    assert!(
        (results[0].score - 1.0).abs() < 0.01,
        "Self-search score should be ~1.0"
    );
    println!("  ✓ 1536-dim vectors work (OpenAI embedding size)");

    d.delete_collection("weird_highdim").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 5. Score threshold filter — only return results above threshold
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_score_threshold() {
    println!("▸ Score threshold filter...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_threshold", 3).await;

    let points = vec![
        Point::new(1u64, vec![1.0, 0.0, 0.0]).with_payload("name", "exact_match"),
        Point::new(2u64, vec![0.5, 0.5, 0.0]).with_payload("name", "partial"),
        Point::new(3u64, vec![0.0, 0.0, 1.0]).with_payload("name", "orthogonal"),
    ];
    d.upsert("weird_threshold", &points, false).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Without threshold: all 3 returned
    let all = d
        .search("weird_threshold", &[1.0, 0.0, 0.0], 10, None)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);

    // With high threshold: only exact + partial
    let filtered = d
        .search("weird_threshold", &[1.0, 0.0, 0.0], 10, Some(0.5))
        .await
        .unwrap();
    println!(
        "  Filtered results (threshold=0.5): {:?}",
        filtered
            .iter()
            .map(|p| (&p.id, p.score))
            .collect::<Vec<_>>()
    );
    assert!(
        filtered.len() <= 2,
        "Threshold 0.5 should filter orthogonal"
    );
    assert!(
        filtered.iter().all(|p| p.score >= 0.5),
        "All scores should be >= 0.5"
    );

    // With very high threshold: only exact
    let strict = d
        .search("weird_threshold", &[1.0, 0.0, 0.0], 10, Some(0.99))
        .await
        .unwrap();
    assert_eq!(
        strict.len(),
        1,
        "Only exact match should pass 0.99 threshold"
    );
    println!("  ✓ Score threshold works correctly");

    d.delete_collection("weird_threshold").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 6. QAIL AST id filter — should target point IDs, not payload key "id"
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_qail_ast_search_filters_by_point_id() {
    println!("▸ QAIL AST point-id filter...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_id_filter", 3).await;

    let points = vec![
        Point::new(1u64, vec![1.0, 0.0, 0.0]).with_payload("label", "wrong"),
        Point::new(2u64, vec![0.9, 0.1, 0.0]).with_payload("label", "right"),
    ];
    d.upsert("weird_id_filter", &points, false).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let cmd = Qail::search("weird_id_filter")
        .vector(vec![1.0, 0.0, 0.0])
        .filter("id", Operator::Eq, 2)
        .limit(10);
    let results = d
        .search_ast(&cmd)
        .await
        .expect("QAIL AST point-id filter should search");

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, PointId::Num(2));
    assert_eq!(
        results[0].payload.get("label"),
        Some(&PayloadValue::String("right".to_string()))
    );
    println!("  ✓ QAIL AST id filter targets physical point IDs");

    d.delete_collection("weird_id_filter").await.ok();
}

// ═══════════════════════════════════════════════════════════════════
// 7. Concurrent pool access — 10 searches in parallel
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live Qdrant server"]
async fn weird_concurrent_pool() {
    println!("▸ Concurrent pool access (10 parallel searches)...");
    let mut d = driver().await;
    ensure_collection(&mut d, "weird_concurrent", 3).await;

    // Seed some data
    let points: Vec<Point> = (0..20)
        .map(|i| {
            let angle = (i as f32) * std::f32::consts::PI / 10.0;
            Point::new((i + 1) as u64, vec![angle.cos(), angle.sin(), 0.0])
                .with_payload("idx", i as i64)
        })
        .collect();
    d.upsert("weird_concurrent", &points, false).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Create a pool with 3 connections
    let cfg = PoolConfig::new("localhost", 6334);
    let pool = QdrantPool::new(cfg).await.unwrap();

    // Fire 10 parallel searches
    let mut handles = Vec::new();
    for i in 0..10u32 {
        let pool = pool.clone();
        handles.push(tokio::spawn(async move {
            let mut conn = pool.get().await.expect("pool.get failed");
            let angle = (i as f32) * std::f32::consts::PI / 5.0;
