//! Battle Test: get_conversation (detail view)
//! Tests QAIL queries for the conversation detail endpoint against production database.
//!
//! Run: cargo run --example battle_conversation_detail --features chrono,uuid

use qail_core::ast::SortOrder;
use qail_core::prelude::*;
use qail_pg::PgDriver;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Connect via DATABASE_URL env var
    let url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must be set (e.g. postgresql://user:pass@localhost:5432/dbname)");
    let mut driver = PgDriver::connect_url(&url).await?;

    println!("✓ Connected to database (read-only test)\n");

    // Test phone number with known data
    let test_phone = "628881800500";

    // ============================================================
    // Query 1: Get latest session (simple QAIL)
    // ============================================================
    println!("=== Query 1: Latest Session ===");
    let session_query = Qail::get("whatsapp_sessions")
        .column("id")
        .column("status")
        .column("created_at")
        .eq("phone_number", test_phone)
        .order_by("created_at", SortOrder::Desc)
        .limit(1);

    println!("SQL: {}\n", session_query.to_sql());

    let session = driver.fetch_all(&session_query).await?.pop();
    match &session {
        Some(row) => {
            println!("Session ID: {}", row.get_uuid(0).unwrap_or_default());
            println!("Status: {}", row.get_string(1).unwrap_or_default());
            println!("Created: {}", row.get_timestamp(2).unwrap_or_default());
        }
        None => println!("No session found"),
    }
    println!();

    // ============================================================
    // Query 2: Get messages for session (uses session_id)
    // ============================================================
    println!("=== Query 2: Messages for Session ===");
    if let Some(row) = &session {
        let session_id = row.get_uuid(0).unwrap_or_default();

        // Test the query structure - not full mapping since WhatsAppMessage has 18 fields
        let messages_query = Qail::get("whatsapp_messages")
            .column("id")
            .column("direction")
            .column("content")
            .column("status")
            .column("created_at")
            .eq("phone_number", test_phone)
            .eq("session_id", session_id.clone())
            .order_by("created_at", SortOrder::Asc);

        println!("SQL: {}\n", messages_query.to_sql());

        let messages = driver.fetch_all(&messages_query).await?;
        println!("Found {} messages in session\n", messages.len());

        for (i, msg) in messages.iter().take(3).enumerate() {
            println!(
                "{}. [{}] {} - {}",
                i + 1,
                msg.get_string(1).unwrap_or_default(), // direction
                msg.get_string(3).unwrap_or_default(), // status
                msg.get_string(2)
                    .unwrap_or_default()
                    .chars()
                    .take(50)
                    .collect::<String>()  // content
            );
        }
        if messages.len() > 3 {
            println!("... and {} more messages", messages.len() - 3);
        }
        println!();
    }

    // ============================================================
    // Query 3: Customer info (simpler approach - 3 separate queries)
    // ============================================================
    println!("=== Query 3: Customer Info (Separate Queries) ===");

    // 3a: Try contact_name from whatsapp_contacts first
    let contact_query = Qail::get("whatsapp_contacts")
        .column_expr(coalesce([col("custom_name"), col("meta_profile_name")]).alias("name"))
        .eq("phone_number", test_phone)
        .limit(1);

    let contact_name = driver
        .fetch_all(&contact_query)
        .await?
        .pop()
        .and_then(|r| r.get_string(0));
    println!("Contact name: {:?}", contact_name);

    // 3b: Try inbound sender name
    let inbound_query = Qail::get("whatsapp_messages")
        .column("sender_name")
        .eq("phone_number", test_phone)
        .eq("direction", "inbound")
        .is_not_null("sender_name")
        .order_by("created_at", SortOrder::Desc)
        .limit(1);

