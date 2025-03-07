package io.qail

import io.ktor.client.*
import io.ktor.client.engine.mock.*
import io.ktor.client.plugins.contentnegotiation.*
import io.ktor.http.*
import io.ktor.serialization.kotlinx.json.*
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlin.test.*

// ─── Test Model ─────────────────────────────────────────────────────

@Serializable
data class User(val id: Int, val name: String)

// ─── Helpers ────────────────────────────────────────────────────────

private fun mockClient(handler: MockRequestHandler): QailClient {
    val engine = MockEngine(handler)
    val httpClient = HttpClient(engine) {
        install(ContentNegotiation) {
            json(Json { ignoreUnknownKeys = true; isLenient = true })
        }
    }
    return QailClient(QailConfig(
        url = "http://localhost:8080",
        token = "test-jwt",
        httpClient = httpClient,
    ))
}

private fun MockRequestHandleScope.jsonResponse(
    json: String,
    status: HttpStatusCode = HttpStatusCode.OK,
) = respond(
    content = json,
    status = status,
    headers = headersOf(HttpHeaders.ContentType, ContentType.Application.Json.toString()),
)

// ─── Tests ──────────────────────────────────────────────────────────

class QailClientTest {

    // MARK: Health

    @Test
    fun testHealth() = runTest {
        val qail = mockClient { request ->
            assertEquals("/health", request.url.encodedPath)
            assertEquals(HttpMethod.Get, request.method)
            jsonResponse("""{"status":"ok","version":"0.20.1"}""")
        }
        val res = qail.health()
        assertEquals("ok", res.status)
        assertEquals("0.20.1", res.version)
    }

    // MARK: Auth

    @Test
    fun testBearerToken() = runTest {
        val qail = mockClient { request ->
            assertEquals("Bearer test-jwt", request.headers[HttpHeaders.Authorization])
            jsonResponse("""{"status":"ok","version":"0.20.1"}""")
        }
        qail.health()
    }

    @Test
    fun testTokenProvider() = runTest {
        val engine = MockEngine { request ->
            assertEquals("Bearer dynamic-token", request.headers[HttpHeaders.Authorization])
            respond(
                content = """{"status":"ok","version":"0.20.1"}""",
                status = HttpStatusCode.OK,
                headers = headersOf(HttpHeaders.ContentType, ContentType.Application.Json.toString()),
            )
        }
        val httpClient = HttpClient(engine) {
            install(ContentNegotiation) {
                json(Json { ignoreUnknownKeys = true })
            }
        }
        val qail = QailClient(QailConfig(
            url = "http://localhost:8080",
            tokenProvider = { "dynamic-token" },
            httpClient = httpClient,
        ))
        qail.health()
    }

    // MARK: Raw DSL

    @Test
    fun testRawQuery() = runTest {
        val qail = mockClient { request ->
            assertEquals("/qail", request.url.encodedPath)
            assertEquals(HttpMethod.Post, request.method)
            jsonResponse("""{ "rows":[{"id":1,"name":"Alice"}],"count":1,"metadata":{"request_id":"test-123"}}""")
        }
        val res = qail.query<User>("get users fields id, name limit 10")
        assertEquals(1, res.rows.size)
        assertEquals("Alice", res.rows[0].name)
        assertEquals("test-123", res.metadata?.requestId)
    }

    // MARK: Select Builder

    @Test
    fun testSelectBuilder() = runTest {
        val qail = mockClient { request ->
            val url = request.url.toString()
            assertTrue(url.contains("/api/users?"))
            assertTrue(url.contains("select=id%2Cname%2Cemail"))
            assertTrue(url.contains("limit=10"))
            assertTrue(url.contains("sort=created_at%3Adesc"))
            assertTrue(url.contains("active.eq=true"))
            assertEquals(HttpMethod.Get, request.method)
            jsonResponse("""{"data":[{"id":1,"name":"Alice"}],"count":1,"limit":10,"offset":0}""")
        }
        val users = qail.from<User>("users")
            .select("id", "name", "email")
            .where("active", FilterOp.EQ, "true")
            .desc("created_at")
            .limit(10)
            .all<User>()
        assertEquals(1, users.size)
        assertEquals("Alice", users[0].name)
    }

