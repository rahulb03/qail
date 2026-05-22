import 'dart:convert';

import 'package:http/http.dart' as http;
import 'package:web_socket_channel/web_socket_channel.dart';

import 'builders.dart';
import 'models.dart';
import 'ws_connect_default.dart' if (dart.library.io) 'ws_connect_io.dart'
    as ws;

// ─── Configuration ──────────────────────────────────────────────────

/// Creates the WebSocket connection for [QailClient.subscribe].
/// Override in [QailConfig] for custom runtimes or testing.
typedef WebSocketConnector = WebSocketChannel Function(
  Uri uri,
  Map<String, String> headers,
);

/// Supplies headers at request time.
///
/// Use this for values that can change after [QailClient] is constructed,
/// such as an active tenant or locale.
typedef HeadersProvider = Map<String, String> Function();

/// Configuration for the Qail client.
class QailConfig {
  const QailConfig({
    required this.url,
    this.token,
    this.tokenProvider,
    this.headers = const {},
    this.headersProvider,
    this.timeout = const Duration(seconds: 30),
    this.wsAuthMode,
    this.wsTokenQueryParam = 'access_token',
    this.httpClient,
    this.webSocketConnector,
  });

  /// Gateway base URL (e.g. `https://engine.example.com`).
  final String url;

  /// Static JWT token.
  final String? token;

  /// Async token provider for refreshable auth (used when [token] is null).
  final Future<String> Function()? tokenProvider;

  /// Additional default headers sent with every request.
  final Map<String, String> headers;

  /// Dynamic headers evaluated for every HTTP request and WebSocket connect.
  ///
  /// These override [headers]. Request-specific headers override both.
  final HeadersProvider? headersProvider;

  /// Request timeout (default: 30 seconds).
  final Duration timeout;

  /// WebSocket auth mode for [QailClient.subscribe]. When null (the
  /// default), resolves per platform: `header` on mobile/desktop/server,
  /// `query` on web (browsers cannot set handshake headers).
  final WebSocketAuthMode? wsAuthMode;

  /// Query param key for [WebSocketAuthMode.query] (default: `access_token`).
  final String wsTokenQueryParam;

  /// Custom HTTP client (optional; useful for testing).
  final http.Client? httpClient;

  /// Custom WebSocket connector (optional; useful for testing).
  final WebSocketConnector? webSocketConnector;
}

// ─── Client ─────────────────────────────────────────────────────────

/// Qail Gateway client for Dart / Flutter.
///
/// Provides fluent query builders, raw DSL execution, and utility
/// endpoints — mirroring the Swift and Kotlin SDK surface area.
///
/// ```dart
/// final qail = QailClient(QailConfig(
///   url: 'https://engine.example.com',
///   token: 'my-jwt',
/// ));
///
/// // Fluent query (decoder is a fromJson tear-off)
/// final users = await qail.from('users', User.fromJson)
///     .where('active', FilterOp.eq, 'true')
///     .limit(10)
///     .all();
///
/// // Raw DSL
/// final res = await qail.query('get users fields id, name limit 10');
/// ```
class QailClient {
  QailClient(this.config)
      : _baseUrl = config.url.replaceAll(RegExp(r'/+$'), ''),
        _http = config.httpClient ?? http.Client();

  final QailConfig config;
  final String _baseUrl;
  final http.Client _http;

  /// Closes the underlying HTTP client. Call when the client is no
  /// longer needed (skip if you injected your own [QailConfig.httpClient]).
  void close() => _http.close();

  /// The effective WebSocket auth mode: [QailConfig.wsAuthMode] when set,
  /// otherwise the platform default (`header` on `dart:io` platforms,
  /// `query` on web).
  WebSocketAuthMode get wsAuthMode =>
      config.wsAuthMode ?? ws.defaultWebSocketAuthMode;

  // ── Query builder entry points ──────────────────────────────────

  /// Start a SELECT query on a table. Without [fromJson], rows are
  /// returned as `Map<String, dynamic>`.
  SelectBuilder<T> from<T>(String table, [RowDecoder<T>? fromJson]) =>
      SelectBuilder(this, table, fromJson ?? defaultRowDecoder<T>);

  /// Start an INSERT on a table.
  InsertBuilder<T> into<T>(String table, [RowDecoder<T>? fromJson]) =>
      InsertBuilder(this, table, fromJson ?? defaultRowDecoder<T>);

  /// Start an UPDATE on a table.
  UpdateBuilder<T> update<T>(String table, [RowDecoder<T>? fromJson]) =>
      UpdateBuilder(this, table, fromJson ?? defaultRowDecoder<T>);

  /// Start a DELETE on a table.
  DeleteBuilder delete(String table) => DeleteBuilder(this, table);

  // ── Raw QAIL text protocol ──────────────────────────────────────

  /// Execute raw Qail DSL text.
  Future<QueryResponse<T>> query<T>(String dsl, [RowDecoder<T>? fromJson]) =>
      requestJson(
        'POST',
        '/qail',
        body: dsl,
        contentType: 'text/plain',
        decode: (json) => QueryResponse.fromJson(
          json as Map<String, dynamic>,
          fromJson ?? defaultRowDecoder<T>,
        ),
      );

  /// Execute raw Qail DSL via fast protocol (array-of-arrays).
  Future<FastQueryResponse> queryFast(String dsl) => requestJson(
        'POST',
        '/qail/fast',
        body: dsl,
        contentType: 'text/plain',
        decode: (json) =>
            FastQueryResponse.fromJson(json as Map<String, dynamic>),
      );

  /// Execute a batch of Qail DSL queries.
  Future<BatchResponse<T>> batch<T>(
    List<String> queries, [
    RowDecoder<T>? fromJson,
  ]) =>
      requestJson(
        'POST',
        '/qail/batch',
        body: {'queries': queries},
        decode: (json) => BatchResponse.fromJson(
          json as Map<String, dynamic>,
          fromJson ?? defaultRowDecoder<T>,
        ),
      );

  // ── Utilities ───────────────────────────────────────────────────

  /// Health check.
  Future<HealthResponse> health() => requestJson(
        'GET',
        '/health',
        decode: (json) => HealthResponse.fromJson(json as Map<String, dynamic>),
      );

  /// Get OpenAPI spec.
  Future<Map<String, dynamic>> openapi() => requestJson(
        'GET',
        '/api/_openapi',
        decode: (json) => json as Map<String, dynamic>,
      );

  /// Get schema introspection.
  Future<Map<String, dynamic>> schema() => requestJson(
        'GET',
        '/api/_schema',
        decode: (json) => json as Map<String, dynamic>,
      );

  /// Generate TypeScript interfaces from the gateway schema.
