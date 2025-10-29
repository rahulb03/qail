import Foundation

// MARK: - Filter Operators

/// Filter operators matching PostgREST-style query params.
public enum FilterOp: String, Sendable {
    case eq, ne, gt, gte, lt, lte
    case like, ilike
    case `in`
    case notIn = "not_in"
    case isNull = "is_null"
    case isNotNull = "is_not_null"
    case contains
}

// MARK: - Sort Direction

public enum SortDirection: String, Sendable {
    case asc, desc
}

// MARK: - Responses

/// Paginated list response from `GET /api/{table}`.
public struct ListResponse<T: Decodable>: Decodable, @unchecked Sendable {
    public let data: [T]
    public let count: Int
    public let total: Int?
    public let limit: Int
    public let offset: Int
}

/// Single-row response from `GET /api/{table}/{id}`.
public struct SingleResponse<T: Decodable>: Decodable, @unchecked Sendable {
    public let data: T
}

/// Metadata included in successful API responses.
public struct ResponseMetadata: Decodable, Sendable {
    public let requestId: String
    public let durationMs: Double?

    enum CodingKeys: String, CodingKey {
        case requestId
        case durationMs
    }
}

/// Mutation response from POST/PATCH operations.
public struct MutationResponse<T: Decodable>: Decodable, @unchecked Sendable {
    public let data: T
    public let count: Int?
    public let metadata: ResponseMetadata?
}

/// Raw DSL query response from `POST /qail`.
public struct QueryResponse<T: Decodable>: Decodable, @unchecked Sendable {
    public let rows: [T]
    public let count: Int
    public let metadata: ResponseMetadata?
}

/// Fast query response (array-of-arrays) from `POST /qail/fast`.
public struct FastQueryResponse: Decodable, @unchecked Sendable {
    public let rows: [[AnyCodable]]
    public let count: Int
    public let metadata: ResponseMetadata?
}

/// Health check response.
public struct HealthResponse: Decodable, Sendable {
    public let status: String
    public let version: String
    public let poolActive: Int?
    public let poolIdle: Int?

    enum CodingKeys: String, CodingKey {
        case status, version
        case poolActive
        case poolIdle
    }
}

/// Batch query response.
public struct BatchResponse<T: Decodable>: Decodable, @unchecked Sendable {
    public let results: [BatchResult<T>]
    public let total: Int
    public let success: Int
    public let metadata: ResponseMetadata?
}

/// Batch result for multi-query execution.
public struct BatchResult<T: Decodable>: Decodable, @unchecked Sendable {
    public let index: Int
    public let success: Bool
    public let rows: [T]?
    public let count: Int?
    public let error: String?
}

/// Delete confirmation.
public struct DeleteResponse: Decodable, Sendable {
    public let deleted: Bool
}

/// Aggregate query response.
public struct AggregateResponse: Decodable, Sendable {
    public let data: [[String: AnyCodable]]
    public let count: Int
    public let metadata: ResponseMetadata?
}

/// Type-erased Codable wrapper for aggregate values.
public struct AnyCodable: Decodable, @unchecked Sendable {
    public let value: Any

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let v = try? container.decode(Int.self) { value = v }
        else if let v = try? container.decode(Double.self) { value = v }
        else if let v = try? container.decode(String.self) { value = v }
        else if let v = try? container.decode(Bool.self) { value = v }
        else if container.decodeNil() { value = NSNull() }
        else { value = "<unknown>" }
    }
}

/// Aggregate function type.
public enum AggregateFunc: String, Sendable {
    case count, sum, avg, min, max
}

/// Subscription handle for WebSocket LISTEN/NOTIFY.
public protocol QailSubscription {
    func unsubscribe()
    var active: Bool { get }
}

/// Concrete WebSocket subscription using URLSessionWebSocketTask.
public final class WebSocketSubscription: QailSubscription, @unchecked Sendable {
    private let channel: String
    private let onMessage: @Sendable (String) -> Void
    private let lock = NSLock()
    private var task: URLSessionWebSocketTask?
    private var isSubscribed = true

    init(channel: String, onMessage: @escaping @Sendable (String) -> Void) {
        self.channel = channel
        self.onMessage = onMessage
    }

    public var active: Bool {
        lock.lock()
        defer { lock.unlock() }
        return isSubscribed && (task?.state == .running)
    }

    func attach(task: URLSessionWebSocketTask) {
        lock.lock()
        guard isSubscribed else {
            lock.unlock()
            task.cancel(with: .goingAway, reason: nil)
            return
        }
        self.task = task
        lock.unlock()

        task.resume()
        send(type: "subscribe", on: task)
        startReceiving(task: task)
    }

    func markFailed() {
        lock.lock()
        isSubscribed = false
        lock.unlock()
    }

    public func unsubscribe() {
        let currentTask: URLSessionWebSocketTask? = {
            lock.lock()
            defer { lock.unlock() }
            isSubscribed = false
            return task
        }()

        guard let currentTask else { return }
        if currentTask.state == .running {
            send(type: "unsubscribe", on: currentTask)
        }
        currentTask.cancel(with: .goingAway, reason: nil)
    }

    private func send(type: String, on task: URLSessionWebSocketTask) {
        let msgObj = ["type": type, "channel": channel]
        if let data = try? JSONSerialization.data(withJSONObject: msgObj),
           let msg = String(data: data, encoding: .utf8) {
            task.send(.string(msg)) { _ in }
        }
    }

    private func shouldContinue(with task: URLSessionWebSocketTask) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return isSubscribed && self.task === task
    }

    private func parseAndDispatch(_ data: Data) {
        if let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let ch = json["channel"] as? String, ch == channel,
           let payload = json["payload"] as? String {
            onMessage(payload)
        }
    }

    func startReceiving(task: URLSessionWebSocketTask) {
        task.receive { [weak self] result in
            guard let self else { return }
            guard shouldContinue(with: task) else { return }
            switch result {
            case .success(.string(let text)):
                if let data = text.data(using: .utf8) {
                    parseAndDispatch(data)
                }
                startReceiving(task: task) // Continue listening
            case .success(.data(let data)):
                parseAndDispatch(data)
                startReceiving(task: task)
            case .failure:
                markFailed()
            @unknown default:
                markFailed()
            }
        }
    }
}
