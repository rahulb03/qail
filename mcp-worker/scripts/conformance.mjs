#!/usr/bin/env node
/**
 * Protocol + rate-limit conformance suite for the QAIL MCP Worker.
 *
 *   node scripts/conformance.mjs [--url https://dev.qail.io/mcp] [--skip-ratelimit]
 *                                [--ratelimit-probe] [--fresh] [--expect-version 3.1.0]
 *
 * Node builtins only (global `fetch`, `Promise.all`). No dependencies.
 *
 * Exit code is 0 only if every check passes.
 *
 * --------------------------------------------------------------------------
 * `--url` NORMALISATION — MATTERS WHEN MUTATION-TESTING THIS SUITE
 * --------------------------------------------------------------------------
 * `--url` names the BASE, and `/mcp` + `/mcp/health` are derived from it. Both
 * `https://host` and `https://host/mcp` therefore resolve to the same pair, by
 * design — and so does a bare `https://host/`, which is the sharp edge: pointing
 * this suite at a docs root to prove it can fail will instead silently re-test
 * the real endpoint and report PASS.
 *
 * A bare host root prints a loud stderr warning for exactly that reason. To
 * mutation-test the suite, give a base with a non-empty path (`https://host/docs`,
 * which resolves to `https://host/docs/mcp`) or a different host entirely. The
 * resolved endpoint is always echoed on stdout before the first check — read it.
 *
 * --------------------------------------------------------------------------
 * TIMING REQUIREMENT FOR THE RATE-LIMIT TEST — READ BEFORE RE-RUNNING
 * --------------------------------------------------------------------------
 * The limiter is a FIXED window: 120 requests per 60 s per client IP, counted
 * by a Durable Object keyed on the IP. It is *not* a sliding window and it is
 * *not* per-connection — every request this script makes from this machine
 * shares one budget with every other request from this machine.
 *
 * Two consequences:
 *
 *   1. The ~25 protocol checks above the burst consume budget from the very
 *      same window. Firing the 200-request burst immediately after them would
 *      see fewer than 120 allowed and the test would fail for the wrong
 *      reason. So by default this script SLEEPS just over one full window
 *      (WINDOW_WAIT_MS) before the burst, guaranteeing a clean window.
 *
 *   2. A naive back-to-back re-run of this script fails the same way: the
 *      previous run's 200 requests are still inside the window. Wait ~60 s
 *      between runs, or let the default sleep handle it.
 *
 * `--fresh` skips that sleep. Note this is a debugging escape hatch, not a
 * speed-up: the ~30 protocol checks that run first have already spent part of
 * the window, so a `--fresh` burst reports roughly 98 allowed rather than 120
 * and fails. It is only correct when the burst is genuinely the first traffic
 * in the window — e.g. when you have edited main() to run it alone.
 *
 * `--skip-ratelimit` drops the burst entirely — use it in fast/inner loops and
 * in any CI job that runs concurrently with another copy of itself, since two
 * runners behind one NAT egress IP share a budget and would both fail.
 *
 * `--ratelimit-probe` is the NAT-safe middle ground, and is what CI runs. It
 * fires PROBE_SIZE (> the 120 budget) requests and asserts only that AT LEAST
 * ONE came back 429 with a Retry-After. That is strictly weaker than the exact
 * 120/80 split, but it is the direction that survives a shared egress IP:
 * competing traffic only makes throttling MORE likely, never less. It catches
 * the failure that actually matters unattended — the limiter silently not
 * limiting at all (binding dropped, fail-open path taken, DO not attached).
 *
 * A preflight probe (`awaitCleanWindow`) refuses to start while this IP is
 * actively throttled, so a too-soon re-run exits 2 with an explanation rather
 * than reporting two dozen bogus protocol failures.
 */

const WINDOW_MS = 60_000;
const WINDOW_WAIT_MS = 63_000; // one window + slack for clock skew / flight time
const BURST_SIZE = 200;
const EXPECTED_ALLOWED = 120;
const EXPECTED_DENIED = BURST_SIZE - EXPECTED_ALLOWED;
// Comfortably above the 120 budget, so a working limiter must deny some even
// from a completely fresh window.
const PROBE_SIZE = 130;

const EXPECTED_PROTOCOL_VERSION = "2025-06-18";
const EXPECTED_TOOLS = 11;
const EXPECTED_RESOURCES = 7;
const EXPECTED_PROMPTS = 3;

// ---------------------------------------------------------------------------
// args
// ---------------------------------------------------------------------------

function parseArgs(argv) {
    const opts = {
        url: "http://localhost:8787",
        skipRateLimit: false,
        rateLimitProbe: false,
        fresh: false,
        expectVersion: null,
    };
    const takeValue = (arg, i) => {
        const next = argv[i + 1];
        if (!next) fatal(`${arg} requires a value`);
        return next;
    };
    for (let i = 0; i < argv.length; i += 1) {
        const arg = argv[i];
        if (arg === "--skip-ratelimit") opts.skipRateLimit = true;
        else if (arg === "--ratelimit-probe") opts.rateLimitProbe = true;
        else if (arg === "--fresh") opts.fresh = true;
        else if (arg === "--url") {
            opts.url = takeValue(arg, i);
            i += 1;
        } else if (arg.startsWith("--url=")) {
