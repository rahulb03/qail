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
