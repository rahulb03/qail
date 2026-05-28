//! BLOCKING I/O MILLION QUERY BENCHMARK
//!
//! Uses std::net::TcpStream instead of tokio to eliminate ALL async overhead.
//! This tests the absolute maximum performance of our wire protocol.
//!
//! Run: cargo run --release --example million_blocking

use qail_core::ast::Qail;
use qail_pg::protocol::AstEncoder;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Instant;

const TOTAL_QUERIES: usize = 1_000_000;
const QUERIES_PER_BATCH: usize = 1_000;
const BATCHES: usize = TOTAL_QUERIES / QUERIES_PER_BATCH;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Connect using blocking I/O
    let mut stream = TcpStream::connect("127.0.0.1:5432")?;
    stream.set_nodelay(true)?;

    // Manual startup (simplified - assumes trust auth)
    let startup = build_startup_message("orion", "example_staging");
    stream.write_all(&startup)?;
    stream.flush()?;

    // Read until ReadyForQuery
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err("Connection closed".into());
        }
        // Look for 'Z' (ReadyForQuery)
        if buf[..n].contains(&b'Z') {
            break;
        }
    }

    println!("🚀 BLOCKING I/O MILLION QUERY BENCHMARK");
    println!("========================================");
    println!("Total queries:    {:>12}", format_number(TOTAL_QUERIES));
    println!("Batch size:       {:>12}", QUERIES_PER_BATCH);
    println!("Batches:          {:>12}", BATCHES);
    println!("\n⚠️  PURE BLOCKING I/O - NO ASYNC OVERHEAD!\n");

    // Build commands once
    let cmds: Vec<Qail> = (1..=QUERIES_PER_BATCH)
        .map(|i| {
            let limit = (i % 10) + 1;
            Qail::get("harbors")
                .columns(["id", "name"])
                .limit(limit as i64)
        })
        .collect();

    // Pre-encode once
    let wire_bytes = AstEncoder::encode_batch(&cmds).unwrap();

    println!("📊 Pipelining 1,000,000 queries via blocking I/O...");

    let start = Instant::now();
    let mut successful_queries = 0;
    let mut read_buf = vec![0u8; 1024 * 1024]; // 1MB buffer

    for batch in 0..BATCHES {
        if batch % 100 == 0 {
            println!("   Batch {}/{}", batch, BATCHES);
        }

        // Send all queries
        stream.write_all(&wire_bytes)?;
        stream.flush()?;

        // Read responses
        let mut queries_completed = 0;
        let mut offset = 0;

        while queries_completed < QUERIES_PER_BATCH {
            let n = stream.read(&mut read_buf[offset..])?;
            if n == 0 {
                return Err("Connection closed during read".into());
            }
            offset += n;

            // Count 'C' (CommandComplete) and 'n' (NoData) messages
            let mut i = 0;
            while i < offset {
                if i + 5 > offset {
                    break; // Need more data
                }
                let msg_type = read_buf[i];
                let msg_len = i32::from_be_bytes([
                    read_buf[i + 1],
                    read_buf[i + 2],
                    read_buf[i + 3],
                    read_buf[i + 4],
                ]) as usize;
