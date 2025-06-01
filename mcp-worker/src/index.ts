/**
 * Remote MCP server for QAIL, served at https://dev.qail.io/mcp
 *
 * This Worker is HTTP framing and nothing else. Every JSON-RPC message is
 * handed to `handle_rpc`, the WebAssembly build of the `qail-mcp` crate, so the
 * remote server and the local stdio server run identical dispatch logic.
 *
 * Transport: MCP Streamable HTTP, protocol revision 2025-06-18, stateless.
 * The server holds no per-session state and advertises no server-initiated
 * streams, so it answers with plain JSON and never issues an Mcp-Session-Id.
 * That is a conformant choice, not a shortcut: the spec lets the server pick
 * between `application/json` and `text/event-stream`.
 */

// Workers resolves a `.wasm` import to a WebAssembly.Module, not to
// instantiated exports, so the module is instantiated explicitly here.
// Instantiation is synchronous and happens once per isolate at startup rather
// than per request; Workers forbids async I/O in global scope, but
// `new WebAssembly.Instance` on an already-loaded module is allowed.
import wasmModule from "./wasm/qail_wasm_bg.wasm";
import { initSync, handle_rpc, version } from "./wasm/qail_wasm.js";
import { RateLimiter, checkRateLimit } from "./ratelimit.js";
import {
    KNOWLEDGE_TOOLS,
    KNOWLEDGE_RESOURCES,
    isKnowledgeTool,
    callKnowledgeTool,
    readKnowledgeResource,
    teachingForError,
} from "./knowledge.js";

initSync({ module: wasmModule });

/** Protocol revision implemented by the qail-mcp crate. */
const PROTOCOL_VERSION = "2025-06-18";

/**
 * Only 2025-06-18 is implemented, so only 2025-06-18 is accepted.
 *
 * An earlier version of this file also accepted 2025-03-26 on the theory that
 * the spec treats it as the default when the header is absent. That was wrong
 * to advertise: 2025-03-26 permits JSON-RPC batching, which the dispatcher does
 * not implement, so a client relying on the older revision would send a batch
 * and get a single-message response. Rejecting the header is honest; silently
 * accepting it is not.
 *
 * An absent header is still allowed — many clients omit it — and is treated as
 * this revision.
 */
const SUPPORTED_PROTOCOL_VERSIONS = new Set(["2025-06-18"]);

/**
 * Origins permitted to drive this server from a browser.
 *
 * The transport spec requires Origin validation to prevent DNS-rebinding
 * attacks, where a page on an attacker's domain resolves a hostname to a local
 * or internal address and then drives the MCP server with the victim's network
 * position. Non-browser clients (Claude Desktop, Code, curl) send no Origin at
 * all and are unaffected by this check.
 */
const ALLOWED_ORIGINS = new Set([
    "https://dev.qail.io",
    "https://qail.io",
    "https://www.qail.io",
    "https://qail-mcp.derylabergin.workers.dev",
]);

/** Localhost origins are allowed so the MCP Inspector can be run locally. */
function isAllowedOrigin(origin: string): boolean {
    if (ALLOWED_ORIGINS.has(origin)) return true;
    try {
        const { hostname, protocol } = new URL(origin);
        return (
            (protocol === "http:" || protocol === "https:") &&
            (hostname === "localhost" || hostname === "127.0.0.1" || hostname === "[::1]")
        );
    } catch {
        return false;
    }
}

/**
 * Reject oversized bodies before touching WASM. The parser caps input at 64 KB
 * (MAX_INPUT_LENGTH); this leaves room for JSON-RPC envelope overhead while
 * keeping a hostile payload away from the parser entirely.
 */
const MAX_BODY_BYTES = 128 * 1024;

/**
 * CORS headers, echoing the caller's origin rather than `*`.
 *
 * `*` would contradict the Origin check below — it tells every browser page on
 * every domain that cross-origin reads are permitted. Only origins that pass
 * validation are echoed; requests with no Origin get no CORS headers, which is
 * correct because they are not browser requests.
 */
function corsHeaders(origin: string | null): Record<string, string> {
    if (!origin || !isAllowedOrigin(origin)) return {};
    return {
        "Access-Control-Allow-Origin": origin,
        // The response varies by request Origin, so caches must key on it.
        Vary: "Origin",
        "Access-Control-Allow-Methods": "POST, OPTIONS",
        "Access-Control-Allow-Headers":
            "Content-Type, Accept, Mcp-Session-Id, MCP-Protocol-Version, Authorization",
        // Exposed even though this server never sets Mcp-Session-Id: some
        // clients probe for it, and a missing expose-header reads as a CORS
