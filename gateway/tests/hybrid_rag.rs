#![cfg(all(feature = "qdrant", feature = "manual-tests"))]
//! Hybrid PG + Qdrant integration test: simulates a RAG / semantic search workflow.
//!
//! **Scenario: Maritime Knowledge Base**
//! 1. Postgres stores route documents (id, title, content, origin, destination)
//! 2. Qdrant stores embedding vectors keyed by the same integer IDs
//! 3. A user searches by meaning → Qdrant returns ranked IDs → PG fetches full records
//!
//! Run with:
//!   podman run -d --name qdrant-test -m 256m -p 6333:6333 -p 6334:6334 qdrant/qdrant
//!   DATABASE_URL="postgresql://..." cargo test -p qail-gateway --test hybrid_rag -- --nocapture
//!
//! Requires:
//!   - Qdrant on localhost:6334 (gRPC)
//!   - Postgres accessible via DATABASE_URL env var

use qail_pg::PgConnection;
use qail_qdrant::Distance as QdrantDistance;
use qail_qdrant::prelude::*;
use url::Url;

const COLLECTION: &str = "hybrid_kb_embeddings";
const TABLE: &str = "hybrid_test_kb";
const VECTOR_DIM: u64 = 8;

async fn connect_pg() -> PgConnection {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let parsed = Url::parse(&database_url).expect("valid DATABASE_URL");
    let host = parsed.host_str().expect("database host");
    let port = parsed.port().unwrap_or(5432);
    let user = if parsed.username().is_empty() {
        "postgres"
    } else {
        parsed.username()
    };
    let database = parsed.path().trim_start_matches('/');
    let password = parsed.password();

    PgConnection::connect_with_password(host, port, user, database, password)
        .await
        .expect("Failed to connect to Postgres")
}

/// Fake "embedding" function — deterministic based on keywords.
/// In production this would be an OpenAI/Cohere API call.
fn fake_embed(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; VECTOR_DIM as usize];
    let lower = text.to_lowercase();
    // Weight dimensions by keyword presence (simulates semantic meaning)
    if lower.contains("bali") {
        v[0] += 1.0;
    }
    if lower.contains("lombok") {
        v[1] += 1.0;
    }
    if lower.contains("java") {
        v[2] += 1.0;
    }
    if lower.contains("fast") {
        v[3] += 1.0;
    }
    if lower.contains("ferry") {
        v[4] += 1.0;
    }
    if lower.contains("luxury") {
        v[5] += 1.0;
    }
    if lower.contains("budget") {
        v[6] += 1.0;
    }
    if lower.contains("scenic") {
        v[7] += 1.0;
    }
    // Normalize
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

// ═══════════════════════════════════════════════════════════════════
// Main hybrid test
// ═══════════════════════════════════════════════════════════════════
#[tokio::test]
#[ignore = "Requires live DATABASE_URL + Qdrant server"]
async fn hybrid_rag_search_flow() {
    println!("\n╔══════════════════════════════════════════════════════════╗");
    println!("║  HYBRID PG + QDRANT INTEGRATION TEST                   ║");
    println!("║  Scenario: Maritime Knowledge Base / Semantic Search    ║");
    println!("╚══════════════════════════════════════════════════════════╝\n");

    // ── 1. Connect to both backends ─────────────────────────────────
    println!("▸ Phase 1: Connecting to Postgres + Qdrant...");
    let mut pg = connect_pg().await;
    let mut qd = QdrantDriver::connect("localhost", 6334)
        .await
        .expect("Failed to connect to Qdrant — is it running?");
    println!("  ✓ Postgres connected");
    println!("  ✓ Qdrant connected");

    // ── 2. Setup: Create PG table + Qdrant collection ───────────────
    println!("\n▸ Phase 2: Setting up schema...");

    // Cleanup from previous runs
    pg.execute_simple(&format!("DROP TABLE IF EXISTS {} CASCADE", TABLE))
        .await
        .ok();
    let _ = qd.delete_collection(COLLECTION).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Create PG table
    pg.execute_simple(&format!(
        "CREATE TABLE {} (
            id SERIAL PRIMARY KEY,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            origin TEXT,
            destination TEXT,
            price_idr BIGINT,
            created_at TIMESTAMP DEFAULT NOW()
        )",
