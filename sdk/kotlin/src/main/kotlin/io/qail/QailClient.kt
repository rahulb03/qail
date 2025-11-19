package io.qail

import io.ktor.client.*
import io.ktor.client.call.*
import io.ktor.client.plugins.*
import io.ktor.client.plugins.contentnegotiation.*
import io.ktor.client.plugins.websocket.*
import io.ktor.client.request.*
import io.ktor.client.statement.*
import io.ktor.http.*
import io.ktor.serialization.kotlinx.json.*
import io.ktor.websocket.*
import kotlinx.coroutines.*
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNamingStrategy
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import java.net.URLEncoder
import java.nio.charset.StandardCharsets

// ─── Configuration ──────────────────────────────────────────────────

enum class WebSocketAuthMode {
    NONE,
    HEADER,
    QUERY,
}

/**
 * Configuration for the Qail client.
 *
 * @param url Gateway base URL (e.g. `https://engine.example.com`)
 * @param token Static JWT token
 * @param tokenProvider Async token provider for refreshable auth
 * @param headers Additional default headers
 * @param timeoutMs Request timeout in milliseconds (default: 30000)
 * @param snakeCaseKeys Convert camelCase model fields to/from snake_case JSON keys (default: true, mirrors the Swift SDK).
 *        NOTE: this only governs body (de)serialization when the SDK builds its own client. If [httpClient] is
 *        injected, that client's own ContentNegotiation owns body (de)serialization and `snakeCaseKeys` then only
 *        affects error-body parsing and WebSocket frames — configure the injected client's Json to match.
 * @param httpClient Custom Ktor HttpClient (optional). When supplied, install ContentNegotiation on it yourself;
 *        the SDK's internal Json is not applied to request/response bodies on an injected client.
 */
data class QailConfig(
    val url: String,
    val token: String? = null,
    val tokenProvider: (suspend () -> String)? = null,
    val headers: Map<String, String> = emptyMap(),
    val timeoutMs: Long = 30_000,
    val wsAuthMode: WebSocketAuthMode = WebSocketAuthMode.HEADER,
    val wsTokenQueryParam: String = "access_token",
    val httpClient: HttpClient? = null,
    val snakeCaseKeys: Boolean = true,
)

// ─── Client ─────────────────────────────────────────────────────────

/**
 * Qail Gateway client for Kotlin / Android.
 *
 * Provides fluent query builders, raw DSL execution, and utility
 * endpoints — mirroring the TypeScript and Swift SDK surface area.
 *
 * ```kotlin
 * val qail = QailClient(QailConfig(
 *     url = "https://engine.example.com",
 *     token = "my-jwt"
 * ))
 *
 * // Fluent query
 * val users = qail.from<User>("users")
 *     .where("active", FilterOp.EQ, "true")
 *     .limit(10)
 *     .all()
 *
 * // Raw DSL
 * val res = qail.query<User>("get users fields id, name limit 10")
 * ```
 */
class QailClient(@PublishedApi internal val config: QailConfig) {

    @PublishedApi
    internal val baseUrl: String = config.url.trimEnd('/')

    @OptIn(ExperimentalSerializationApi::class)
    @PublishedApi
    internal val json: Json = Json {
        ignoreUnknownKeys = true
        isLenient = true
        explicitNulls = false
        if (config.snakeCaseKeys) {
            namingStrategy = JsonNamingStrategy.SnakeCase
        }
    }

    @PublishedApi
    internal val client: HttpClient = config.httpClient ?: HttpClient {
        install(ContentNegotiation) {
            json(this@QailClient.json)
        }
        install(HttpTimeout) {
            requestTimeoutMillis = config.timeoutMs
        }
    }

    // ── Query builder entry points ──────────────────────────────────

    /** Start a SELECT query on a table. */
    inline fun <reified T> from(table: String): SelectBuilder<T> =
        SelectBuilder(this, table, T::class.java)

    /** Start an INSERT on a table. */
    inline fun <reified T> into(table: String): InsertBuilder<T> =
        InsertBuilder(this, table, T::class.java)

    /** Start an UPDATE on a table. */
    inline fun <reified T> update(table: String): UpdateBuilder<T> =
        UpdateBuilder(this, table, T::class.java)

    /** Start a DELETE on a table. */
    fun delete(table: String): DeleteBuilder =
        DeleteBuilder(this, table)

    // ── Raw QAIL text protocol ──────────────────────────────────────

    /** Execute raw Qail DSL text. */
    suspend inline fun <reified T> query(dsl: String): QueryResponse<T> =
        request(HttpMethod.Post, "/qail") {
            setBody(dsl)
            contentType(ContentType.Text.Plain)
