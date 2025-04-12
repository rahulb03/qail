#!/usr/bin/env node
/**
 * build-knowledge.mjs
 *
 * Builds the retrieval knowledge base shipped inside the qail MCP Worker.
 *
 * Reads the qail.rs repo (default: ../.. from mcp-worker/, override with QAIL_RS_PATH)
 * and writes into mcp-worker/src/knowledge/:
 *
 *   corpus.json  - array of retrievable chunks
 *   index.json   - BM25 postings over those chunks
 *   VERSION.json - provenance stamp
 *
 * No dependencies beyond node builtins. Any failure throws and exits non-zero.
 */

import { readFileSync, writeFileSync, mkdirSync, statSync, readdirSync, existsSync } from "node:fs";
import { join, relative, dirname, basename, extname, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const __dirname = dirname(fileURLToPath(import.meta.url));

const REPO = process.env.QAIL_RS_PATH
  ? process.env.QAIL_RS_PATH
  : join(__dirname, "..", "..");
const OUT_DIR = join(__dirname, "..", "src", "knowledge");

const MAX_FILE_BYTES = 256 * 1024;
const TARGET_TOKENS = 800;
const MIN_MERGE_TOKENS = 150;
const HARD_MAX_TOKENS = 1200;

const skipped = [];
const log = (...a) => console.log(...a);

// Build from the repository snapshot, not from ignored or untracked files in a
// developer's working tree. Otherwise a local schema.qail (which is commonly
// ignored) can silently enter the corpus and make the Linux drift gate disagree
// with a locally generated artifact.
const TRACKED_PATHS = new Set(
  execFileSync("git", ["-C", REPO, "ls-files", "-z"], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: 10 * 1024 * 1024,
  })
    .split("\0")
    .filter(Boolean)
);

// ---------------------------------------------------------------- utilities

function estTokens(s) {
  return Math.ceil(s.length / 4);
}

function readTextFile(absPath, relPath) {
  const st = statSync(absPath);
  if (st.size > MAX_FILE_BYTES) {
    skipped.push(`${relPath} (${st.size} B > ${MAX_FILE_BYTES} B)`);
    return null;
  }
  const buf = readFileSync(absPath);
  // binary guard: a NUL byte in the first 8KB means this is not text
  if (buf.subarray(0, 8192).includes(0)) {
    skipped.push(`${relPath} (binary: NUL byte)`);
    return null;
  }
  return buf.toString("utf8");
}

function walk(absDir, filterFn, out = []) {
  if (!existsSync(absDir)) return out;
  for (const entry of readdirSync(absDir, { withFileTypes: true })) {
    const abs = join(absDir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "node_modules" || entry.name === "target" || entry.name.startsWith(".")) continue;
      walk(abs, filterFn, out);
    } else if (entry.isFile()) {
      const rel = relative(REPO, abs).split(sep).join("/");
      if (TRACKED_PATHS.has(rel) && filterFn(rel)) out.push({ abs, rel });
    }
  }
  return out;
}

function slugify(s) {
  return String(s)
    .toLowerCase()
    .replace(/[`*_~]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60) || "section";
}

/**
 * Detect which schema dialect a chunk teaches, if any.
 *
 * Line-anchored on purpose. A QAIL schema declaration always begins a line
 * (`table users {`). Matching anywhere in the line produced false positives on
 * English prose ("typed table reference (no strings!)") and on raw SQL DDL
 * ("create table tasks ("), which is not the legacy paren schema dialect at all.
 */
function detectDialect(text) {
  if (/^[ \t]*table\s+[A-Za-z_]\w*\s*\{/m.test(text)) return "brace";
  if (/^[ \t]*table\s+[A-Za-z_]\w*\s*\(/m.test(text)) return "paren";
  return "n/a";
}

/** Map a repo-relative path to a subject area. */
function areaFor(rel) {
  if (rel.startsWith("sdk/")) return "sdk";
  if (rel.startsWith("docs/src/core/")) return "core";
  if (rel.startsWith("docs/src/gateway")) return "gateway";
  if (rel.startsWith("docs/src/features/")) return "core";
  if (rel.startsWith("docs/src/reference/cli")) return "cli";
  if (rel.startsWith("core/")) return "core";
  if (rel.startsWith("pg/")) return "pg";
