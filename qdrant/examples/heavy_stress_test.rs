//! Heavy stress test for Qdrant driver
//!
//! Tests:
//! - 50 collections create/drop
//! - Concurrent point upserts
//! - Batch search operations

use qail_qdrant::point::PayloadValue;
use qail_qdrant::{Point, PointId, QdrantDriver};
use std::collections::HashMap;
use std::time::Instant;

const QDRANT_HOST: &str = "localhost";
const QDRANT_PORT: u16 = 6334;
const NUM_COLLECTIONS: usize = 50;
const POINTS_PER_COLLECTION: usize = 100;
const VECTOR_DIM: usize = 1536;

fn random_vector(dim: usize) -> Vec<f32> {
    (0..dim)
        .map(|i| ((i * 7 + 13) % 100) as f32 / 100.0)
        .collect()
}

fn random_points(count: usize, dim: usize) -> Vec<Point> {
    (0..count)
        .map(|i| {
            let mut payload = HashMap::new();
            payload.insert("index".to_string(), PayloadValue::Integer(i as i64));
            payload.insert(
                "category".to_string(),
                PayloadValue::String(format!("cat_{}", i % 10)),
            );

            Point {
                id: PointId::Uuid(uuid::Uuid::new_v4().to_string()),
                vector: random_vector(dim),
                payload,
            }
        })
        .collect()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("🔥🔥🔥 HEAVY Qdrant Stress Test 🔥🔥🔥");
    println!("=====================================");
    println!("Host: {}:{}", QDRANT_HOST, QDRANT_PORT);
    println!("Collections: {}", NUM_COLLECTIONS);
    println!("Points per collection: {}", POINTS_PER_COLLECTION);
    println!("Vector dimensions: {}", VECTOR_DIM);
    println!();

    let mut driver = match QdrantDriver::connect(QDRANT_HOST, QDRANT_PORT).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("❌ Failed to connect: {}", e);
            return Ok(());
        }
    };

    let total_start = Instant::now();

    // Phase 1: Create collections
    println!("📦 Phase 1: Creating {} collections...", NUM_COLLECTIONS);
    let create_start = Instant::now();
    let mut created = 0;

    for i in 0..NUM_COLLECTIONS {
        let name = format!("heavy_stress_{}", i);
        if driver
            .create_collection(
                &name,
                VECTOR_DIM as u64,
                qail_qdrant::Distance::Cosine,
                false,
            )
            .await
            .is_ok()
        {
            created += 1;
            if (i + 1) % 10 == 0 {
                println!("  Created {}/{}", i + 1, NUM_COLLECTIONS);
            }
        }
    }

    let create_elapsed = create_start.elapsed();
    println!(
        "✓ Created {}/{} in {:.2}s ({:.1}ms avg)\n",
        created,
        NUM_COLLECTIONS,
        create_elapsed.as_secs_f64(),
        create_elapsed.as_secs_f64() * 1000.0 / created as f64
    );

    // Phase 2: Upsert points
    println!(
        "📝 Phase 2: Upserting {} points each to {} collections...",
        POINTS_PER_COLLECTION, NUM_COLLECTIONS
    );
    let upsert_start = Instant::now();
    let mut upserted = 0;

