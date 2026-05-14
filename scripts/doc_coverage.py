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
        if m_name and current_item and not current_item["name"]:
            raw = m_name.group(1).strip().rstrip(",").rstrip("{")
            # Clean up: extract just the identifier
            # "fn connect(" -> "connect"
            # "host: String" -> "host"
            # "Timeout(String)" -> "Timeout"
            for pattern in [
                r"(?:async\s+)?fn\s+(\w+)",      # functions/methods
                r"(\w+)\s*:",                      # struct fields
                r"(\w+)\s*\(",                     # enum variants with data
                r"(\w+)\s*\{",                     # enum variants with named fields
                r"(\w+)\s*$",                      # simple variants, consts, etc.
                r"mod\s+(\w+)",                    # modules
                r"struct\s+(\w+)",                 # structs
                r"enum\s+(\w+)",                   # enums
                r"trait\s+(\w+)",                  # traits
                r"type\s+(\w+)",                   # type aliases
                r"const\s+(\w+)",                  # constants
            ]:
                nm = re.search(pattern, raw)
                if nm:
                    current_item["name"] = nm.group(1)
                    break
            if not current_item["name"]:
                current_item["name"] = raw[:40]

    # Filter suppressed items
    return [i for i in items if i["file"] not in SUPPRESSED]


def scan_incomplete_docs(crate_dir: str) -> list[dict]:
    """Find doc comments that exist but are likely too short or are stubs."""
    incomplete = []
    src_dir = WORKSPACE_ROOT / crate_dir / "src"

    if not src_dir.exists():
        return incomplete

    for rs_file in src_dir.rglob("*.rs"):
        try:
            lines = rs_file.read_text().splitlines()
        except Exception:
            continue

        rel_path = str(rs_file.relative_to(WORKSPACE_ROOT))
        i = 0
        while i < len(lines):
            line = lines[i].strip()

            # Check for doc comments
            if line.startswith("///"):
                doc_start = i
                doc_lines = []
                while i < len(lines) and lines[i].strip().startswith("///"):
                    content = lines[i].strip().removeprefix("///").strip()
                    if content:
                        doc_lines.append(content)
                    i += 1

                # Look at the next non-empty line to see if it's a public item
                while i < len(lines) and not lines[i].strip():
                    i += 1

                if i < len(lines):
                    next_line = lines[i].strip()

                    # Only care about public items
                    is_pub = next_line.startswith("pub ")
                    is_pub_fn = "pub fn " in next_line or "pub async fn " in next_line

                    if is_pub or is_pub_fn:
                        doc_text = " ".join(doc_lines)

                        # Detect stub/incomplete docs
                        issues = []
                        if len(doc_lines) == 0:
                            issues.append("empty doc comment")
                        elif len(doc_text) < 10:
                            issues.append(f"very short ({len(doc_text)} chars)")
                        if doc_text.lower().startswith("todo"):
                            issues.append("TODO stub")
                        if doc_text.lower().startswith("fixme"):
                            issues.append("FIXME stub")
                        if "..." in doc_text and len(doc_lines) == 1:
                            issues.append("placeholder (contains ...)")

                        # Functions without parameter docs (only flag if >2 params)
                        if is_pub_fn and not any("# " in d for d in doc_lines):
                            param_count = next_line.count(",") + (1 if "(" in next_line and ")" not in next_line else 0)
                            if param_count >= 3 and "# Arguments" not in doc_text and "# Parameters" not in doc_text:
                                issues.append(f"complex fn ({param_count}+ params) without # Arguments")

                        if issues:
