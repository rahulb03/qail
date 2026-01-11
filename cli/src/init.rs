//! qail init - Project initialization
//!
//! Interactive setup for QAIL projects with support for:
//! - PostgreSQL only
//! - Qdrant only
//! - Hybrid (PostgreSQL + Qdrant with sync)

use crate::colors::*;
use anyhow::Result;
use std::fs;
use std::io::{self, Write};

use std::process::Command;

/// A detected database instance.
#[derive(Debug, Clone)]
struct DetectedDb {
    source: String, // "host", "docker", "podman"
    name: String,   // container name or "local"
    host: String,   // hostname
    port: u16,      // mapped port
}

impl std::fmt::Display for DetectedDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{} ({})", self.host, self.port, self.source)?;
        if self.name != "local" {
            write!(f, " — {}", self.name)?;
        }
        Ok(())
    }
}

/// Detect running PostgreSQL instances across host, Docker, and Podman.
fn detect_databases() -> Vec<DetectedDb> {
    let mut found: Vec<DetectedDb> = Vec::new();

    // 1. Host: scan for postgres processes listening on any port via lsof
    if let Ok(output) = Command::new("lsof")
        .args(["-iTCP", "-sTCP:LISTEN", "-nP"])
        .output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let lower = line.to_lowercase();
            if lower.contains("postgres") || lower.contains("postmaster") {
                // Parse port from lsof output: "... *:5432 (LISTEN)" or "... 127.0.0.1:5433 (LISTEN)"
                if let Some(port) = parse_lsof_port(line)
                    && !found.iter().any(|d| d.port == port && d.source == "host")
                {
                    found.push(DetectedDb {
                        source: "host".into(),
                        name: "local".into(),
                        host: "localhost".into(),
                        port,
                    });
                }
            }
        }
    }

    // 2. Docker: scan for containers with postgres image or exposed 5432
    detect_container_dbs("docker", &mut found);

    // 3. Podman: same approach
    detect_container_dbs("podman", &mut found);

    found
}

/// Parse port number from an lsof output line like:
/// `postgres  1234 user   5u  IPv4 ...  TCP *:5432 (LISTEN)`
/// `postgres  1234 user   5u  IPv6 ...  TCP [::1]:5433 (LISTEN)`
fn parse_lsof_port(line: &str) -> Option<u16> {
    // Find the TCP address:port part — typically the 9th field or contains ":"
    for token in line.split_whitespace() {
        if token.contains("(LISTEN)") {
            continue;
        }
        // Look for patterns like *:5432, localhost:5432, [::1]:5432, 127.0.0.1:5432
        if let Some(colon_pos) = token.rfind(':') {
            let port_str = &token[colon_pos + 1..];
            if let Ok(port) = port_str.parse::<u16>() {
                // Sanity check: valid port range
                if port > 0 {
                    return Some(port);
                }
            }
        }
    }
    None
}

/// Detect PostgreSQL in Docker or Podman containers.
fn detect_container_dbs(runtime: &str, found: &mut Vec<DetectedDb>) {
    // Use --format to get structured output: name, image, ports
    let output = Command::new(runtime)
        .args(["ps", "--format", "{{.Names}}\t{{.Image}}\t{{.Ports}}"])
        .output();

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return, // runtime not installed or not running
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
