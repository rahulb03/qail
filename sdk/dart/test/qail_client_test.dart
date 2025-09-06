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
      'GET',
      '/second',
      decode: (json) => json as Map<String, dynamic>,
    );

    expect(seen[0]['X-Static'], 'static');
    expect(seen[0]['X-Dynamic'], 'first');
    expect(seen[0]['X-Precedence'], 'request');
    expect(seen[0]['Authorization'], 'Bearer test-jwt');
    expect(seen[1]['X-Dynamic'], 'second');
    expect(seen[1]['X-Precedence'], 'provider');
  });

  // ── Raw DSL ─────────────────────────────────────────────────────

  test('raw query', () async {
    final qail = mockClient((request) async {
      expect(request.url.path, '/qail');
      expect(request.method, 'POST');
      expect(request.headers['Content-Type'], startsWith('text/plain'));
      expect(request.body, 'get users fields id, name limit 10');
      return jsonResponse('{"rows":[{"id":1,"name":"Alice"}],"count":1,'
          '"metadata":{"request_id":"test-123"}}');
    });
    final res =
        await qail.query('get users fields id, name limit 10', User.fromJson);
    expect(res.rows, hasLength(1));
    expect(res.rows[0].name, 'Alice');
    expect(res.metadata?.requestId, 'test-123');
  });

  test('raw query without decoder returns maps', () async {
    final qail = mockClient((request) async {
      return jsonResponse('{"rows":[{"id":1,"name":"Alice"}],"count":1}');
    });
    final res = await qail.query('get users');
    expect(res.rows[0], {'id': 1, 'name': 'Alice'});
  });

  // ── Select Builder ──────────────────────────────────────────────

  test('select builder', () async {
    final qail = mockClient((request) async {
      final url = request.url.toString();
      expect(url, contains('/api/users?'));
      expect(url, contains('select=id%2Cname%2Cemail'));
      expect(url, contains('limit=10'));
      expect(url, contains('sort=created_at%3Adesc'));
      expect(url, contains('active.eq=true'));
      expect(request.method, 'GET');
      return jsonResponse(
          '{"data":[{"id":1,"name":"Alice"}],"count":1,"limit":10,"offset":0}');
    });
    final users = await qail
        .from('users', User.fromJson)
        .select(['id', 'name', 'email'])
        .where('active', FilterOp.eq, 'true')
        .desc('created_at')
        .limit(10)
        .all();
    expect(users, hasLength(1));
    expect(users[0].name, 'Alice');
  });

  test('get by id', () async {
    final qail = mockClient((request) async {
      expect(request.url.path, '/api/users/42');
      return jsonResponse('{"data":{"id":42,"name":"Bob"}}');
    });
    final user = await qail.from('users', User.fromJson).get(42);
    expect(user.id, 42);
    expect(user.name, 'Bob');
  });

  test('get by id encodes path separators', () async {
    final qail = mockClient((request) async {
      expect(request.url.toString(),
          'http://localhost:8080/api/users/tenant%2Fa%3Fb%23c');
      return jsonResponse('{"data":{"id":42,"name":"Bob"}}');
    });
    await qail.from('users', User.fromJson).get('tenant/a?b#c');
  });

  test('expand', () async {
    final qail = mockClient((request) async {
      expect(request.url.toString(), contains('expand=users%2Cproducts'));
      return jsonResponse('{"data":[],"count":0,"limit":50,"offset":0}');
    });
    await qail
        .from('orders', User.fromJson)
        .expand('users')
        .expand('products')
        .all();
  });

  test('filter encoding escapes reserved characters', () async {
    final qail = mockClient((request) async {
      final url = request.url.toString();
      expect(url, contains('name.eq=A%26B%3D1%20C'));
      expect(url, isNot(contains('name.eq=A&B=1 C')));
      return jsonResponse(
          '{"data":[{"id":1,"name":"Alice"}],"count":1,"limit":50,"offset":0}');
    });
    await qail
