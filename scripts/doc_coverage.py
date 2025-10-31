#!/usr/bin/env python3
"""
Qail Documentation Coverage Tracker
====================================
Detects missing and incomplete doc comments across all Rust crates
by running `cargo doc` with the `missing_docs` lint enabled.

Usage:
    python3 scripts/doc_coverage.py              # Full report
    python3 scripts/doc_coverage.py --crate pg   # Single crate (pg, core, gateway)
    python3 scripts/doc_coverage.py --json        # Machine-readable JSON output
    python3 scripts/doc_coverage.py --brief       # Summary only
    python3 scripts/doc_coverage.py --diff        # Compare with last saved baseline
    python3 scripts/doc_coverage.py --save        # Save current state as baseline
"""

import argparse
import json
import os
import re
import subprocess
import sys
from collections import Counter, defaultdict
from datetime import datetime
from pathlib import Path

# ── Configuration ──────────────────────────────────────────────────────────

WORKSPACE_ROOT = Path(__file__).resolve().parent.parent
BASELINE_PATH = WORKSPACE_ROOT / "scripts" / ".doc_baseline.json"

CRATES = {
    "pg": "qail-pg",
    "core": "qail-core",
    "gateway": "qail-gateway",
    "qdrant": "qail-qdrant",
    "workflow": "qail-workflow",
    "cli": "qail-cli",
}

# Items that are intentionally undocumented (internal, generated, etc.)
# Add paths here to suppress from the report.
SUPPRESSED: set[str] = set()

# ANSI colors
BOLD = "\033[1m"
RED = "\033[91m"
YELLOW = "\033[93m"
GREEN = "\033[92m"
CYAN = "\033[96m"
DIM = "\033[2m"
RESET = "\033[0m"


# ── Core logic ─────────────────────────────────────────────────────────────

def scan_crate(package_name: str) -> list[dict]:
    """Run cargo doc with missing_docs lint and parse the output."""
    env = os.environ.copy()
    env["RUSTDOCFLAGS"] = "-W missing_docs"

    result = subprocess.run(
        ["cargo", "doc", "-p", package_name, "--no-deps"],
        capture_output=True,
        text=True,
        cwd=WORKSPACE_ROOT,
        env=env,
    )

    output = result.stderr + result.stdout
    items = []
    current_item = None

    for line in output.splitlines():
        # Match: error: missing documentation for a struct field
        m_type = re.search(
            r"(?:error|warning): missing documentation for (?:a |an )?(.+?)$", line
        )
        if m_type:
            current_item = {"type": m_type.group(1).strip(), "file": "", "line": 0, "name": ""}
            items.append(current_item)
            continue

        # Match: --> pg/src/driver/mod.rs:85:1
        m_loc = re.search(r"-->\s*(.+?):(\d+):\d+", line)
        if m_loc and current_item and not current_item["file"]:
            current_item["file"] = m_loc.group(1)
            current_item["line"] = int(m_loc.group(2))
            continue

        # Match: 85 | pub host: String,
        # Try to extract the name of the undocumented item
        m_name = re.search(r"^\d+\s*\|\s*(?:pub(?:\(crate\))?\s+)?(.+?)$", line)
