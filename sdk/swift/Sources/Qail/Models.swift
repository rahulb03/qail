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
