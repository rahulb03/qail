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
    pool_idle?: number;
}

/** Transaction session start response */
export interface TxnBeginResponse {
    txn_id: string;
}

/** Transaction session end response */
export interface TxnEndResponse {
    status: string;
}

/** Savepoint response */
export interface SavepointResponse {
    action: string;
    name: string;
}

export interface AggregateResponse {
    data: Record<string, unknown>[];
    count: number;
}

// ─── Errors ─────────────────────────────────────────────────────────

export class QailError extends Error {
    constructor(
        message: string,
        public status: number,
        public code: string,
        public details?: string,
        public hint?: string,
        public table?: string,
        public column?: string,
        public requestId?: string,
    ) {
        super(message);
        this.name = 'QailError';
    }
}

function encodePathSegment(value: string | number): string {
    return encodeURIComponent(String(value));
}

// ─── Client ─────────────────────────────────────────────────────────

export class QailClient {
    private baseUrl: string;
    private defaultHeaders: Record<string, string>;
    private timeout: number;
    private tokenSource?: string | (() => string | Promise<string>);
    private _fetch: typeof fetch;
    private wsAuthMode: WebSocketAuthMode;
    private wsTokenQueryParam: string;
    private webSocketFactory: WebSocketFactory;

    constructor(config: QailConfig) {
        this.baseUrl = config.url.replace(/\/+$/, '');
        this.defaultHeaders = config.headers ?? {};
        this.timeout = config.timeout ?? 30_000;
        this.tokenSource = config.token;
        this._fetch = config.fetch ?? globalThis.fetch;
        this.wsAuthMode = config.wsAuthMode ?? 'query';
        this.wsTokenQueryParam = config.wsTokenQueryParam ?? 'access_token';
        this.webSocketFactory = config.webSocketFactory ?? ((url) => {
            const WsCtor = globalThis.WebSocket;
            if (!WsCtor) {
                throw new Error('WebSocket is not available in this runtime. Provide webSocketFactory.');
            }
            return new WsCtor(url);
        });
    }

    // ── Query builder entry points ──────────────────────────────────

    /** Start a SELECT query on a table */
    from<T = Record<string, unknown>>(table: string): SelectBuilder<T> {
        return new SelectBuilder<T>(this, table);
    }

    /** Start an INSERT on a table */
    into<T = Record<string, unknown>>(table: string): InsertBuilder<T> {
        return new InsertBuilder<T>(this, table);
    }

    /** Start an UPDATE on a table */
    update<T = Record<string, unknown>>(table: string): UpdateBuilder<T> {
        return new UpdateBuilder<T>(this, table);
    }

    /** Start a DELETE on a table */
    delete(table: string): DeleteBuilder {
        return new DeleteBuilder(this, table);
    }

    // ── Raw QAIL text protocol ──────────────────────────────────────

    /** Execute raw Qail DSL text (e.g. "get users fields id, name limit 10") */
    async query<T = Record<string, unknown>>(dsl: string): Promise<QueryResponse<T>> {
        return this.request('POST', '/qail', dsl, 'text/plain');
    }
