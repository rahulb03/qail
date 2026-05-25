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
  if (rel.startsWith("gateway/")) return "gateway";
  if (rel.startsWith("cli/")) return "cli";
  if (rel.startsWith("workflow")) return "workflow";
  if (rel.startsWith("qdrant/")) return "qdrant";
  if (rel.startsWith("lsp/")) return "lsp";
  if (rel.startsWith("mcp/")) return "mcp";
  if (rel.startsWith("examples/schema")) return "core";
  return "docs";
}

// ------------------------------------------------------- markdown chunking

/**
 * Split markdown into fence-aware blocks. A fenced code block is always
 * emitted as one indivisible block, so we can never split inside one.
 */
function markdownBlocks(lines) {
  const blocks = [];
  let cur = [];
  let fence = null;
  const flush = () => {
    if (cur.length) blocks.push({ text: cur.join("\n"), atomic: false });
    cur = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const m = line.match(/^(\s{0,3})(`{3,}|~{3,})(.*)$/);
    if (fence === null && m) {
      flush();
      fence = m[2][0].repeat(3);
      cur.push(line);
      continue;
    }
    if (fence !== null) {
      cur.push(line);
      if (m && m[2][0] === fence[0] && m[3].trim() === "") {
        blocks.push({ text: cur.join("\n"), atomic: true });
        cur = [];
        fence = null;
      }
      continue;
    }
    if (line.trim() === "") {
      flush();
      continue;
    }
    cur.push(line);
  }
  if (fence !== null) {
    // unterminated fence: keep it whole rather than risk splitting inside it
    blocks.push({ text: cur.join("\n"), atomic: true });
  } else {
    flush();
  }
  return blocks;
}

/** Parse a markdown doc into heading-delimited sections (H1/H2/H3 boundaries). */
function markdownSections(text, fallbackTitle) {
  const lines = text.split(/\r?\n/);
  const sections = [];
  let fence = null;
  const stack = []; // [{level, title}]
  let cur = { headingPath: [fallbackTitle], title: fallbackTitle, level: 0, lines: [] };

  for (const line of lines) {
    const fm = line.match(/^(\s{0,3})(`{3,}|~{3,})/);
    if (fm) {
      if (fence === null) fence = fm[2][0];
      else if (fm[2][0] === fence) fence = null;
      cur.lines.push(line);
      continue;
    }
    const hm = fence === null ? line.match(/^(#{1,3})\s+(.*\S)\s*$/) : null;
    if (hm) {
      const level = hm[1].length;
      const title = hm[2].replace(/[`*_]/g, "").trim();
      if (cur.lines.join("").trim() !== "" || sections.length === 0) sections.push(cur);
      while (stack.length && stack[stack.length - 1].level >= level) stack.pop();
      stack.push({ level, title });
      const headingPath = stack.map((s) => s.title);
      cur = { headingPath, title, level, lines: [] };
      continue;
    }
    cur.lines.push(line);
  }
  if (cur.lines.join("").trim() !== "") sections.push(cur);

  return sections
    .map((s) => ({ ...s, body: s.lines.join("\n").trim() }))
    .filter((s) => s.body !== "" || s.headingPath.length > 1);
}

/** Turn one markdown file into chunks. */
function chunkMarkdown({ rel, text, kind, weight, idPrefix, idBase }) {
  const fallbackTitle = (text.match(/^#\s+(.*\S)\s*$/m)?.[1] || basename(rel, ".md"))
    .replace(/[`*_]/g, "")
    .trim();
  const sections = markdownSections(text, fallbackTitle);

  // Merge runs of tiny sections so we land nearer the 400-800 token target.
  const merged = [];
  for (const s of sections) {
    const prev = merged[merged.length - 1];
    const sTok = estTokens(s.body);
    if (prev) {
      const prevTok = estTokens(prev.body);
      if (
        (prevTok < MIN_MERGE_TOKENS || sTok < MIN_MERGE_TOKENS) &&
        prevTok + sTok < TARGET_TOKENS
      ) {
        prev.body = `${prev.body}\n\n${s.headingPath.length ? "#".repeat(Math.max(s.level, 2)) + " " + s.title + "\n\n" : ""}${s.body}`.trim();
        continue;
      }
    }
    merged.push({ ...s });
  }

