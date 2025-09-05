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
