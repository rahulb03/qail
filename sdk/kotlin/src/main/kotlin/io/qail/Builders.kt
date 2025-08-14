package io.qail

import io.ktor.client.call.*
import io.ktor.client.request.*
import io.ktor.client.statement.*
import io.ktor.http.*
import java.net.URLEncoder
import java.nio.charset.StandardCharsets

@PublishedApi
internal fun encodeQueryComponent(value: String): String =
    URLEncoder.encode(value, StandardCharsets.UTF_8).replace("+", "%20")

@PublishedApi
internal fun encodePathSegment(value: Any): String =
    encodeQueryComponent(value.toString())

@PublishedApi
internal fun buildEncodedQuery(params: List<Pair<String, String>>): String {
    if (params.isEmpty()) return ""
    val qs = params.joinToString("&") { (key, value) ->
        "${encodeQueryComponent(key)}=${encodeQueryComponent(value)}"
    }
    return "?$qs"
}

// ─── Select Builder ─────────────────────────────────────────────────

/**
 * Fluent builder for `GET /api/{table}` queries.
 *
 * ```kotlin
 * val users = qail.from<User>("users")
 *     .select("id", "name", "email")
 *     .where("active", FilterOp.EQ, "true")
 *     .desc("created_at")
 *     .limit(10)
 *     .all()
 * ```
 */
class SelectBuilder<T>(
    @PublishedApi internal val client: QailClient,
    @PublishedApi internal val table: String,
    @PublishedApi internal val type: Class<T>,
) {
    private data class FilterClause(
        val column: String,
        val op: FilterOp,
        val value: String,
    )

    private var columns: String? = null
    private val filters = mutableListOf<FilterClause>()
    private val sorts = mutableListOf<String>()
    private var _limit: Int? = null
    private var _offset: Int? = null
    private val expands = mutableListOf<String>()
    private var _distinct: String? = null
    private var _search: String? = null
    private var _searchColumns: String? = null
    private var _stream: Boolean = false

    /** Select specific columns. */
    fun select(vararg cols: String) = apply {
        columns = cols.joinToString(",")
    }

    /** Add a filter condition. */
    fun where(column: String, op: FilterOp, value: String) = apply {
        filters += FilterClause(column = column, op = op, value = value)
    }

    /** Shorthand: where(column, EQ, value). */
    fun eq(column: String, value: String) = where(column, FilterOp.EQ, value)

    /** Sort ascending. */
    fun asc(column: String) = apply { sorts += "$column:asc" }

    /** Sort descending. */
    fun desc(column: String) = apply { sorts += "$column:desc" }

    /** Limit results. */
    fun limit(n: Int) = apply { _limit = n }

    /** Offset results. */
    fun offset(n: Int) = apply { _offset = n }

    /** Expand a FK relation via LEFT JOIN. */
    fun expand(relation: String) = apply { expands += relation }

    /** Expand as nested JSON objects. */
    fun nested(relation: String) = apply { expands += "nested:$relation" }

    /** Distinct on columns. */
    fun distinct(vararg cols: String) = apply {
        _distinct = cols.joinToString(",")
    }

    /** Full-text search. */
    fun search(term: String, columns: List<String>? = null) = apply {
        _search = term
        columns?.let { _searchColumns = it.joinToString(",") }
    }

    /** Execute and return the full paginated response. */
    suspend inline fun <reified R : T> exec(): ListResponse<R> {
        val path = "/api/${encodePathSegment(table)}${buildQueryString()}"
        return client.request(HttpMethod.Get, path)
    }

    /** Execute and return just the data list. */
    suspend inline fun <reified R : T> all(): List<R> {
        val res: ListResponse<R> = exec()
        return res.data
    }

    /** Get a single row by primary key. */
    suspend inline fun <reified R : T> get(id: Any): R {
        val res: SingleResponse<R> = client.request(
            HttpMethod.Get,
            "/api/${encodePathSegment(table)}/${encodePathSegment(id)}",
        )
        return res.data
    }

    /** Enable NDJSON streaming. */
    fun stream() = apply { _stream = true }

    /** Aggregate query (count, sum, avg, min, max). */
    suspend fun aggregate(
        func: AggregateFunc,
        column: String? = null,
        groupBy: List<String>? = null,
    ): AggregateResponse {
        val params = mutableListOf<Pair<String, String>>("func" to func.value)
        column?.let { params += "column" to it }
        groupBy?.let { params += "group_by" to it.joinToString(",") }
        filters.forEach { filter ->
            params += "${filter.column}.${filter.op.value}" to filter.value
        }
