#!/usr/bin/env python3
"""
Comment Cleanup Script for Rust Files

Removes redundant inline comments that match known patterns.
Run with --dry-run to preview changes without modifying files.

Usage:
    python cleanup_comments.py [--dry-run] [paths...]
    
Examples:
    python cleanup_comments.py pg/src/driver/          # Clean all .rs in directory
    python cleanup_comments.py pg/src/driver/mod.rs   # Clean specific file
    python cleanup_comments.py --dry-run .            # Preview all changes
"""

import os
import re
import sys
from pathlib import Path

# Patterns to remove (regex patterns for inline comments ONLY)
# These must only match trailing comments, not code
REMOVE_PATTERNS = [
    # Redundant trailing inline comments (must be preceded by code or whitespace)
    r'(\s+)// ZERO[-_]ALLOC[^"]*$',
    r'(\s+)// ZERO[-_]COPY[^"]*$',
    r'(\s+)// FAST[^"]*$',
    r'(\s+)// ULTRA[-_]FAST[^"]*$',
    r'(\s+)// Collect results$',
    r'(\s+)// Write and flush$',
    r'(\s+)// Cleanup$',
    r'(\s+)// Validate.*$',
    r'(\s+)// Return.*connection.*$',
    r'(\s+)// Decrement.*$',
    r'(\s+)// Increment.*$',
    r'(\s+)// Don\'t return.*$',
    r'(\s+)// Connection.*dropped.*$',
    r'(\s+)// Clear idle.*$',
]

# Full-line comment patterns to remove
REMOVE_LINE_PATTERNS = [
    r'^\s*// ZERO[-_]ALLOC.*$',
    r'^\s*// ZERO[-_]COPY.*$', 
    r'^\s*// FAST path.*$',
    r'^\s*// ULTRA[-_]FAST.*$',
    r'^\s*// Send.*bytes.*$',
    r'^\s*// Collect results$',
    r'^\s*// Hash.*cache.*$',
    r'^\s*// Check.*cache.*$',
    r'^\s*// Generate.*name.*$',
    r'^\s*// Send Parse.*$',
    r'^\s*// Cache.*statement.*$',
    r'^\s*// Write and flush$',
    r'^\s*// Cleanup$',
    r'^\s*// Need more data.*$',
    r'^\s*// Reserve space.*$',
    r'^\s*// Skip.*message.*$',
    r'^\s*// Return.*connection.*$',
]

# Verbose doc comment continuation lines to remove
# These match common "filler" doc lines that can be merged/removed
VERBOSE_DOC_PATTERNS = [
    # Obvious struct field comments (field name says it all)
    r'^\s*/// Host address.*$',
    r'^\s*/// Port number.*$',
    r'^\s*/// Username.*$',
    r'^\s*/// Database name.*$',
    r'^\s*/// Password.*$',
    r'^\s*/// Maximum number of.*$',
    r'^\s*/// Minimum number of.*$',
    r'^\s*/// Maximum time.*$',
    r'^\s*/// Maximum lifetime.*$',
    r'^\s*/// Number of.*$',
    r'^\s*/// Total.*created.*$',
    r'^\s*/// Current.*$',
    # Lines that just repeat the function name or are obvious
    r'^\s*/// Prevents new.*$',
    r'^\s*/// Existing.*will be.*$', 
    r'^\s*/// Waits if all.*$',
    r'^\s*/// Stale connections.*$',
    r'^\s*/// Connection is automatically.*$',
    r'^\s*/// When enabled,.*$',
    r'^\s*/// After this duration,.*$',
    r'^\s*/// This sends all queries.*$',
    r'^\s*/// Reduces N queries.*$',
    r'^\s*/// This achieves.*q/s.*$',
    r'^\s*/// Uses.*reusable buffers.*$',
    r'^\s*/// Queries that exceed.*$',
    r'^\s*/// This is a production.*$',
    r'^\s*/// This is the high-performance.*$',
    r'^\s*/// Unlike.*which only.*$',
    r'^\s*/// collects and returns.*$',
    r'^\s*/// This is the fastest.*$',
    r'^\s*/// Matches native.*$',
    r'^\s*/// Uses pre-computed.*$',
    r'^\s*/// This registers.*$',
    r'^\s*/// Uses reference-counted.*$',
    r'^\s*/// This matches C.*$',
    r'^\s*/// Optimized for the common.*$',
]

def should_skip_line(line: str) -> bool:
    """Check if a line should be entirely removed (full-line comments only)."""
    stripped = line.strip()
    # Empty comment lines in doc blocks
    if stripped == '///':
