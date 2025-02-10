import 'dart:convert';

import 'package:http/http.dart' as http;
import 'package:http/testing.dart';
import 'package:qail/qail.dart';
import 'package:test/test.dart';

// ─── Test Model ─────────────────────────────────────────────────────

class User {
  const User({required this.id, required this.name});

  factory User.fromJson(Map<String, dynamic> json) => User(
        id: (json['id'] as num).toInt(),
        name: json['name'] as String,
      );

  final int id;
  final String name;
}

// ─── Helpers ────────────────────────────────────────────────────────

QailClient mockClient(
  Future<http.Response> Function(http.Request request) handler, {
  String? token = 'test-jwt',
  Future<String> Function()? tokenProvider,
}) {
  return QailClient(QailConfig(
    url: 'http://localhost:8080',
    token: token,
    tokenProvider: tokenProvider,
    httpClient: MockClient(handler),
  ));
}

http.Response jsonResponse(String json, {int status = 200}) =>
    http.Response(json, status, headers: {'content-type': 'application/json'});

void main() {
  // ── Health ──────────────────────────────────────────────────────

  test('health', () async {
    final qail = mockClient((request) async {
      expect(request.url.path, '/health');
      expect(request.method, 'GET');
      return jsonResponse('{"status":"ok","version":"0.20.1"}');
    });
    final res = await qail.health();
    expect(res.status, 'ok');
    expect(res.version, '0.20.1');
  });

  // ── Auth ────────────────────────────────────────────────────────

  test('bearer token', () async {
    final qail = mockClient((request) async {
      expect(request.headers['Authorization'], 'Bearer test-jwt');
      return jsonResponse('{"status":"ok","version":"0.20.1"}');
    });
    await qail.health();
  });

  test('token provider', () async {
    final qail = mockClient(
      (request) async {
        expect(request.headers['Authorization'], 'Bearer dynamic-token');
        return jsonResponse('{"status":"ok","version":"0.20.1"}');
      },
      token: null,
      tokenProvider: () async => 'dynamic-token',
    );
    await qail.health();
  });

  test('headers provider is evaluated per request with explicit precedence',
      () async {
    var dynamicValue = 'first';
    final seen = <Map<String, String>>[];
    final qail = QailClient(QailConfig(
      url: 'http://localhost:8080',
      token: 'test-jwt',
      headers: const {
        'X-Static': 'static',
        'X-Precedence': 'static',
      },
      headersProvider: () => {
        'X-Dynamic': dynamicValue,
        'X-Precedence': 'provider',
      },
      httpClient: MockClient((request) async {
        seen.add(Map.of(request.headers));
        return jsonResponse('{}');
      }),
    ));

    await qail.requestJson<Map<String, dynamic>>(
      'GET',
      '/first',
      extraHeaders: const {'X-Precedence': 'request'},
      decode: (json) => json as Map<String, dynamic>,
    );
    dynamicValue = 'second';
    await qail.requestJson<Map<String, dynamic>>(
