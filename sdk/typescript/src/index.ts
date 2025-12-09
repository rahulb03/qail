// ─── Types ──────────────────────────────────────────────────────────

/** Filter operators matching PostgREST-style query params */
export type FilterOp =
    | 'eq' | 'ne' | 'gt' | 'gte' | 'lt' | 'lte'
    | 'like' | 'ilike' | 'in' | 'not_in'
    | 'is_null' | 'is_not_null' | 'contains';

export type SortDirection = 'asc' | 'desc';

export interface QailConfig {
    /** Gateway URL, e.g. "http://localhost:8080" */
    url: string;
    /** JWT token or function that returns one (for refresh) */
    token?: string | (() => string | Promise<string>);
    /** Default headers to include on every request */
    headers?: Record<string, string>;
    /** Request timeout in ms (default: 30000) */
    timeout?: number;
    /** Custom fetch implementation (default: globalThis.fetch) */
    fetch?: typeof fetch;
    /** WebSocket auth mode for subscribe() (default: 'query') */
    wsAuthMode?: WebSocketAuthMode;
    /** Query param key for wsAuthMode='query' (default: 'access_token') */
    wsTokenQueryParam?: string;
    /** Custom WebSocket factory for non-browser runtimes */
    webSocketFactory?: WebSocketFactory;
}

export type WebSocketAuthMode = 'none' | 'query';

export interface WebSocketFactoryOptions {
    token?: string;
    headers: Record<string, string>;
}

export type WebSocketFactory = (
    url: string,
    options: WebSocketFactoryOptions,
) => WebSocket;

export interface ListResponse<T = Record<string, unknown>> {
    data: T[];
    count: number;
    total?: number;
    limit: number;
    offset: number;
}

export interface SingleResponse<T = Record<string, unknown>> {
    data: T;
}

/** Metadata included in successful API responses */
export interface ResponseMetadata {
    /** Request ID for tracing */
    request_id: string;
    /** Execution time in milliseconds (server-side) */
    duration_ms?: number;
    /** Continuation token for paginated backends with opaque offsets */
    next_page_offset?: unknown;
}

export interface MutationResponse<T = Record<string, unknown>> {
    data: T;
    count?: number;
    metadata?: ResponseMetadata;
}

export interface BatchResult<T = Record<string, unknown>> {
    index: number;
    success: boolean;
    rows?: T[];
    count?: number;
    error?: string;
}

/** Batch query response from `POST /qail/batch` */
export interface BatchResponse<T = Record<string, unknown>> {
    results: BatchResult<T>[];
    total: number;
    success: number;
    metadata?: ResponseMetadata;
}

/** Raw DSL query response from `POST /qail` */
export interface QueryResponse<T = Record<string, unknown>> {
    rows: T[];
    count: number;
    metadata?: ResponseMetadata;
}

/** Fast query response (array-of-arrays) from `POST /qail/fast` */
export interface FastQueryResponse {
    rows: unknown[][];
    count: number;
    metadata?: ResponseMetadata;
}

export interface HealthResponse {
    status: string;
    version: string;
    pool_active?: number;
