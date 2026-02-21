import XCTest
@testable import Qail

// MARK: - Mock URLProtocol

/// A custom URLProtocol that intercepts all requests for testing.
final class MockURLProtocol: URLProtocol {
    /// Handler to provide mock responses. Set before each test.
    nonisolated(unsafe) static var handler: ((URLRequest) throws -> (Data, HTTPURLResponse))?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let handler = Self.handler else {
            XCTFail("MockURLProtocol.handler not set")
            return
        }
        do {
            let (data, response) = try handler(request)
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        } catch {
            client?.urlProtocol(self, didFailWithError: error)
        }
    }

    override func stopLoading() {}
}

// MARK: - Helpers

private func mockSession() -> URLSession {
    let config = URLSessionConfiguration.ephemeral
    config.protocolClasses = [MockURLProtocol.self]
    return URLSession(configuration: config)
}

private func jsonResponse(_ json: [String: Any], status: Int = 200) -> (Data, HTTPURLResponse) {
    let data = try! JSONSerialization.data(withJSONObject: json)
    let response = HTTPURLResponse(
        url: URL(string: "http://test")!,
        statusCode: status,
        httpVersion: nil,
        headerFields: nil
    )!
    return (data, response)
}

private func createClient(session: URLSession = mockSession()) -> QailClient {
    QailClient(config: .init(
        url: "http://localhost:8080",
        token: .string("test-jwt"),
        session: session
    ))
}

// MARK: - Test Models (Decodable)

private struct User: Decodable, Equatable {
    let id: Int
    let name: String
}

// MARK: - Tests

final class QailTests: XCTestCase {

    override func setUp() {
        MockURLProtocol.handler = nil
    }

    /// Helper to read request body from either httpBody or httpBodyStream.
    static func readBody(from request: URLRequest) -> Data? {
        if let httpBody = request.httpBody { return httpBody }
        guard let stream = request.httpBodyStream else { return nil }
        stream.open()
        var data = Data()
        let buffer = UnsafeMutablePointer<UInt8>.allocate(capacity: 1024)
        defer { buffer.deallocate() }
        while stream.hasBytesAvailable {
            let read = stream.read(buffer, maxLength: 1024)
            if read > 0 { data.append(buffer, count: read) }
            else { break }
        }
        stream.close()
        return data
    }

    // MARK: Health

    func testHealth() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(request.url?.path, "/health")
            XCTAssertEqual(request.httpMethod, "GET")
            return jsonResponse(["status": "ok", "version": "0.20.1"])
        }

        let client = createClient()
        let res = try await client.health()
        XCTAssertEqual(res.status, "ok")
        XCTAssertEqual(res.version, "0.20.1")
    }

    // MARK: Auth

    func testBearerToken() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer test-jwt")
            return jsonResponse(["status": "ok", "version": "0.20.1"])
        }

        let client = createClient()
        _ = try await client.health()
    }

    func testTokenProvider() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer dynamic-token")
            return jsonResponse(["status": "ok", "version": "0.20.1"])
        }

        let client = QailClient(config: .init(
            url: "http://localhost:8080",
            token: .provider { "dynamic-token" },
            session: mockSession()
        ))
        _ = try await client.health()
    }

    // MARK: Raw DSL

    func testRawQuery() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(request.url?.path, "/qail")
            XCTAssertEqual(request.httpMethod, "POST")

            return jsonResponse([
                "rows": [["id": 1, "name": "Alice"]],
                "count": 1,
                "metadata": ["request_id": "test-123"]
            ])
        }

        let client = createClient()
        let res: QueryResponse<User> = try await client.query("get users")
        XCTAssertEqual(res.rows.count, 1)
        XCTAssertEqual(res.rows[0].name, "Alice")
        XCTAssertEqual(res.metadata?.requestId, "test-123")
    }

    // MARK: Select Builder

    func testSelectBuilder() async throws {
        MockURLProtocol.handler = { request in
            let url = request.url!.absoluteString
            XCTAssert(url.contains("/api/users?"))
            XCTAssert(url.contains("select=id,name,email"))
            XCTAssert(url.contains("limit=10"))
            XCTAssert(url.contains("sort=created_at:desc"))
            XCTAssert(url.contains("active.eq=true"))
            XCTAssertEqual(request.httpMethod, "GET")
            return jsonResponse([
                "data": [["id": 1, "name": "Alice"]],
                "count": 1,
                "limit": 10,
                "offset": 0,
            ])
        }

        let client = createClient()
        let users: [User] = try await client.from("users")
            .select(["id", "name", "email"])
            .where("active", .eq, "true")
            .desc("created_at")
            .limit(10)
            .all()

        XCTAssertEqual(users.count, 1)
        XCTAssertEqual(users[0].name, "Alice")
    }

    func testGetById() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(request.url?.path, "/api/users/42")
            return jsonResponse(["data": ["id": 42, "name": "Bob"]])
        }

        let client = createClient()
        let user: User = try await client.from("users").get(id: 42)
        XCTAssertEqual(user.id, 42)
        XCTAssertEqual(user.name, "Bob")
    }

    func testGetByIdEncodesPathSeparators() async throws {
        MockURLProtocol.handler = { request in
            XCTAssertEqual(
                URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?.percentEncodedPath,
                "/api/users/tenant%2Fa%3Fb%23c"
            )
            return jsonResponse(["data": ["id": 42, "name": "Bob"]])
        }

