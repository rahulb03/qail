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
