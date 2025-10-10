import Foundation

// MARK: - Configuration

/// Configuration for the Qail client.
public struct QailConfig: Sendable {
    /// Gateway base URL (e.g. `https://engine.example.com`).
    public let url: String
    /// JWT token or async token provider for refreshable auth.
    public let token: TokenSource?
    /// Additional default headers sent with every request.
    public let headers: [String: String]
    /// Request timeout in seconds (default: 30).
    public let timeout: TimeInterval
    /// Custom URLSession (defaults to `.shared`).
    public let session: URLSession
    /// Use snake_case ↔ camelCase key conversion (default: true).
    public let snakeCaseKeys: Bool
    /// WebSocket auth mode for `subscribe` (default: `.header`).
    public let webSocketAuthMode: WebSocketAuthMode

    public init(
        url: String,
        token: TokenSource? = nil,
        headers: [String: String] = [:],
        timeout: TimeInterval = 30,
        session: URLSession = .shared,
        snakeCaseKeys: Bool = true,
        webSocketAuthMode: WebSocketAuthMode = .header
    ) {
        self.url = url
        self.token = token
        self.headers = headers
        self.timeout = timeout
        self.session = session
        self.snakeCaseKeys = snakeCaseKeys
        self.webSocketAuthMode = webSocketAuthMode
    }
}

/// Authentication mode for WebSocket connections.
public enum WebSocketAuthMode: Sendable {
    /// Do not include token during WS handshake.
    case none
    /// Send `Authorization: Bearer <token>` header during WS handshake.
    case header
    /// Append token as query parameter (default key: `access_token`).
    case query(parameter: String = "access_token")
}

/// Token source — either a static string or an async closure.
public enum TokenSource: Sendable {
    case string(String)
    case provider(@Sendable () async throws -> String)

    func resolve() async throws -> String {
        switch self {
        case .string(let t): return t
        case .provider(let fn): return try await fn()
        }
    }
}

// MARK: - Client

/// Qail Gateway client for iOS / macOS.
///
/// Provides fluent query builders, raw DSL execution, and utility
/// endpoints — mirroring the TypeScript SDK surface area.
///
/// ```swift
/// let qail = QailClient(config: .init(
///     url: "https://engine.example.com",
///     token: .string("my-jwt")
/// ))
///
/// // Fluent query
/// let users: [User] = try await qail.from("users")
///     .where("active", .eq, "true")
///     .limit(10)
///     .all()
///
/// // Raw DSL
/// let res = try await qail.query("get users fields id, name limit 10")
/// ```
public final class QailClient: Sendable {
    private let baseUrl: String
    private let defaultHeaders: [String: String]
    private let timeout: TimeInterval
    private let tokenSource: TokenSource?
    private let session: URLSession
    private let webSocketAuthMode: WebSocketAuthMode
    internal let decoder: JSONDecoder
    internal let encoder: JSONEncoder

    public init(config: QailConfig) {
        // Strip trailing slashes
        var url = config.url
        while url.hasSuffix("/") { url.removeLast() }
        self.baseUrl = url
        self.defaultHeaders = config.headers
        self.timeout = config.timeout
        self.tokenSource = config.token
        self.session = config.session
        self.webSocketAuthMode = config.webSocketAuthMode

        let dec = JSONDecoder()
        let enc = JSONEncoder()
        if config.snakeCaseKeys {
            dec.keyDecodingStrategy = .convertFromSnakeCase
            enc.keyEncodingStrategy = .convertToSnakeCase
        }
        dec.dateDecodingStrategy = .iso8601
        enc.dateEncodingStrategy = .iso8601
        self.decoder = dec
        self.encoder = enc
    }

    // MARK: - Query builder entry points

    /// Start a SELECT query on a table.
    public func from<T: Decodable>(_ table: String) -> SelectBuilder<T> {
        SelectBuilder<T>(client: self, table: table)
    }

    /// Start an INSERT on a table.
    public func into<T: Decodable>(_ table: String) -> InsertBuilder<T> {
        InsertBuilder<T>(client: self, table: table)
    }

    /// Start an UPDATE on a table.
    public func update<T: Decodable>(_ table: String) -> UpdateBuilder<T> {
        UpdateBuilder<T>(client: self, table: table)
    }

    /// Start a DELETE on a table.
    public func delete(_ table: String) -> DeleteBuilder {
        DeleteBuilder(client: self, table: table)
    }

    // MARK: - Raw QAIL text protocol

    /// Execute raw Qail DSL text.
    public func query<T: Decodable>(_ dsl: String) async throws -> QueryResponse<T> {
        try await request(method: "POST", path: "/qail", body: dsl.data(using: .utf8), contentType: "text/plain")
    }

    /// Execute raw Qail DSL via fast protocol (array-of-arrays).
    public func queryFast(_ dsl: String) async throws -> FastQueryResponse {
        try await request(method: "POST", path: "/qail/fast", body: dsl.data(using: .utf8), contentType: "text/plain")
    }

    /// Execute a batch of Qail DSL queries.
    public func batch<T: Decodable>(_ queries: [String]) async throws -> BatchResponse<T> {
        let body = try JSONSerialization.data(withJSONObject: ["queries": queries])
        return try await request(method: "POST", path: "/qail/batch", body: body)
    }

    // MARK: - Utilities

    /// Health check.
    public func health() async throws -> HealthResponse {
        try await request(method: "GET", path: "/health")
    }

    /// Get OpenAPI spec.
    public func openapi() async throws -> [String: Any] {
        try await requestRaw(method: "GET", path: "/api/_openapi")
    }

    /// Get schema introspection.
    public func schema() async throws -> [String: Any] {
        try await requestRaw(method: "GET", path: "/api/_schema")
    }

    /// Generate TypeScript interfaces from the gateway schema.
    public func generateTypes() async throws -> String {
        try await requestText(method: "GET", path: "/api/_schema/typescript")
    }

    // MARK: - Transactions

    /// Start a new transaction session.
    public func beginTxn() async throws -> QailTxnSession {
        let res: TxnBeginResponse = try await request(method: "POST", path: "/txn/begin")
        return QailTxnSession(client: self, txnId: res.txnId)
    }

    // MARK: - Realtime (WebSocket)

    /// Subscribe to a Postgres LISTEN channel via WebSocket.
    ///
    /// ```swift
    /// let sub = qail.subscribe("orders") { payload in
    ///     print("Got: \(payload)")
