import Foundation

private let qailPathSegmentAllowed: CharacterSet = {
    var allowed = CharacterSet.urlPathAllowed
    allowed.remove(charactersIn: "/?#%")
    return allowed
}()

internal func qailEncodePathSegment(_ value: CustomStringConvertible) -> String {
    let raw = String(describing: value)
    return raw.addingPercentEncoding(withAllowedCharacters: qailPathSegmentAllowed) ?? raw
}

// MARK: - Select Builder

/// Fluent builder for `GET /api/{table}` queries.
///
/// ```swift
/// let users: [User] = try await qail.from("users")
///     .select(["id", "name", "email"])
///     .where("active", .eq, "true")
///     .desc("created_at")
///     .limit(10)
///     .all()
/// ```
public final class SelectBuilder<T: Decodable> {
    private let client: QailClient
    private let table: String
    private struct FilterClause {
        let column: String
        let op: FilterOp
        let value: String
    }
    private var columns: String?
    private var filters: [FilterClause] = []
    private var sorts: [String] = []
    private var _limit: Int?
    private var _offset: Int?
    private var expands: [String] = []
    private var _distinct: String?
    private var _search: String?
    private var _searchColumns: String?
    private var _stream: Bool = false

    internal init(client: QailClient, table: String) {
        self.client = client
        self.table = table
    }

    /// Select specific columns.
    @discardableResult
    public func select(_ columns: [String]) -> Self {
        self.columns = columns.joined(separator: ",")
        return self
    }

    /// Add a filter condition.
    @discardableResult
    public func `where`(_ column: String, _ op: FilterOp, _ value: String) -> Self {
        filters.append(FilterClause(column: column, op: op, value: value))
        return self
    }

    /// Shorthand: where(column, .eq, value).
    @discardableResult
    public func eq(_ column: String, _ value: String) -> Self {
        self.where(column, .eq, value)
    }

    /// Sort ascending.
    @discardableResult
    public func asc(_ column: String) -> Self {
        sorts.append("\(column):asc")
        return self
    }

    /// Sort descending.
    @discardableResult
    public func desc(_ column: String) -> Self {
        sorts.append("\(column):desc")
        return self
    }

    /// Limit results.
    @discardableResult
    public func limit(_ n: Int) -> Self {
        _limit = n
        return self
    }

    /// Offset results.
    @discardableResult
    public func offset(_ n: Int) -> Self {
        _offset = n
        return self
    }

    /// Expand a FK relation via LEFT JOIN.
    @discardableResult
    public func expand(_ relation: String) -> Self {
        expands.append(relation)
        return self
    }

    /// Expand as nested JSON objects.
    @discardableResult
    public func nested(_ relation: String) -> Self {
        expands.append("nested:\(relation)")
        return self
    }

    /// Distinct on columns.
    @discardableResult
    public func distinct(_ columns: [String]) -> Self {
        _distinct = columns.joined(separator: ",")
        return self
    }

    /// Full-text search.
    @discardableResult
    public func search(_ term: String, columns: [String]? = nil) -> Self {
