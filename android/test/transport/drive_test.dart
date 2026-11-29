// Drive transport (port of desktop-v5/tests/drive-transport.test.ts and drive-conformance.test.ts).
// The conformance suite and the request-level cases run against the real fake Drive server
// (desktop-v5/tests/fixtures/fake-drive-server.mjs, standalone). Failure injection (401 expiry, 429/5xx bursts,
// stalls, quota) needs the server's in-process controls, so those cases use a stub http.Client (MockClient) instead.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/sync/drive.dart';
import 'package:cognotez/sync/transport.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart';

import '../support/transport_conformance.dart';

const _serverScript = '../desktop-v5/tests/fixtures/fake-drive-server.mjs';
const _stalledMsg = 'Google Drive stopped responding. Sync will try again shortly.';

Uint8List enc(String s) => Uint8List.fromList(utf8.encode(s));
String? dec(Uint8List? b) => b == null ? null : utf8.decode(b);
Future<void> _noSleep(Duration _) async {}

/// Counts the "METHOD path" of every request that goes through it, like the desktop test's state.requests.
class _Counting extends http.BaseClient {
  final inner = http.Client();
  final log = <String>[];

  @override
  Future<http.StreamedResponse> send(http.BaseRequest request) {
    log.add('${request.method} ${request.url.path}');
    return inner.send(request);
  }

  @override
  void close() => inner.close();
}

/// The standalone fake Drive server, plus direct REST calls for seeding (the desktop test seeds in-process).
class _Server {
  final Process _proc;
  final String base;
  final http.Client raw = http.Client();
  String? _tok;
  int _seq = 0;

  _Server(this._proc, this.base);

  static Future<_Server> start() async {
    final proc = await Process.start('node', [_serverScript, '0']);
    unawaited(proc.stderr.drain<void>());
    final port = Completer<int>();
    proc.stdout.transform(utf8.decoder).transform(const LineSplitter()).listen((line) {
      final m = RegExp(r'^listening (\d+)$').firstMatch(line);
      if (m != null && !port.isCompleted) port.complete(int.parse(m.group(1)!));
    });
    final p = await port.future.timeout(const Duration(seconds: 20));
    return _Server(proc, 'http://127.0.0.1:$p');
  }

  /// A valid access token. The standalone server has no expiry, so a refresh_token grant is enough.
  Future<String> token({bool force = false}) async {
    if (force || _tok == null) {
      final r = await raw.post(Uri.parse('$base/oauth/token'), body: {'grant_type': 'refresh_token', 'refresh_token': 'rt-fake'});
      _tok = (jsonDecode(r.body) as Map)['access_token'] as String;
    }
    return _tok!;
  }

  Future<Map<String, dynamic>> call(
    String method,
    String path, {
    Map<String, String>? query,
    Map<String, String>? headers,
    List<int>? bytes,
    Object? json,
  }) async {
    final req = http.Request(method, Uri.parse('$base$path').replace(queryParameters: query));
    req.headers['authorization'] = 'Bearer ${await token()}';
    req.headers.addAll(headers ?? {});
    if (json != null) {
      req.headers['content-type'] = 'application/json';
      req.bodyBytes = utf8.encode(jsonEncode(json));
    } else if (bytes != null) {
      req.bodyBytes = bytes;
    }
    final res = await http.Response.fromStream(await raw.send(req));
    if (res.statusCode >= 300) throw StateError('fake drive ${res.statusCode}: ${res.body}');
    return res.body.isEmpty ? {} : jsonDecode(res.body) as Map<String, dynamic>;
  }

  Future<List<Map<String, dynamic>>> findAll(String q) async {
    final out = <Map<String, dynamic>>[];
    String? pageToken;
    do {
      final r = await call('GET', '/drive/v3/files', query: {'q': q, 'pageSize': '1000', if (pageToken != null) 'pageToken': pageToken});
      out.addAll(((r['files'] as List?) ?? const []).cast<Map<String, dynamic>>());
      pageToken = r['nextPageToken'] as String?;
    } while (pageToken != null);
    return out;
  }

  Future<String> rootId() async =>
      (await findAll("name = 'CogNotez Sync' and 'root' in parents and trashed = false")).single['id'] as String;

  Future<String> folderId(String name) async =>
      (await findAll("name = '$name' and '${await rootId()}' in parents and trashed = false")).single['id'] as String;

  /// Gives the next test an empty tree: the app's root is renamed away (the fake has no per-user isolation).
  Future<void> resetTree() async {
    for (final f in await findAll("name = 'CogNotez Sync'")) {
      await call('PATCH', '/drive/v3/files/${f['id']}', json: {'name': 'old-${_seq++}'});
    }
  }

  /// A tagged file with bytes, as another device would write it.
  Future<String> seedFile(String name, String parent, List<int> bytes, {Map<String, String> props = const {'cognotez': 'sync-v2'}}) async {
    final boundary = 'seed-${_seq++}';
    final meta = jsonEncode({'name': name, 'parents': [parent], 'appProperties': props});
    final body = [
      ...utf8.encode('--$boundary\r\ncontent-type: application/json; charset=UTF-8\r\n\r\n$meta\r\n'
          '--$boundary\r\ncontent-type: application/octet-stream\r\n\r\n'),
      ...bytes,
      ...utf8.encode('\r\n--$boundary--'),
    ];
    final r = await call(
      'POST',
      '/upload/drive/v3/files',
      query: {'uploadType': 'multipart', 'fields': 'id'},
      headers: {'content-type': 'multipart/related; boundary=$boundary'},
      bytes: body,
    );
    return r['id'] as String;
  }

  /// A tagged, empty file (metadata only): enough for listings.
  Future<String> seedMeta(String name, String parent) async {
    final r = await call('POST', '/drive/v3/files', json: {
      'name': name,
      'parents': [parent],
      'appProperties': {'cognotez': 'sync-v2'},
    });
    return r['id'] as String;
  }

  Future<void> deleteFile(String id) => call('DELETE', '/drive/v3/files/$id');

  Future<void> close() async {
    raw.close();
    _proc.kill();
  }
}

class _Fault {
  final int status;
  final String body;
  int left;
  final bool Function(http.Request) on;
  _Fault(this.status, this.body, this.left, this.on);
}

class _Stall {
  int left;
  final bool Function(http.Request) on;
  _Stall(this.left, this.on);
}

/// A stateless Drive stub: empty listings, echoed ids, and injectable faults, stalls and a token check.
class _Stub {
  final requests = <String>[];
  String validToken = 'v1';
  Duration uploadDelay = Duration.zero;
  final _faults = <_Fault>[];
  final _stalls = <_Stall>[];
  int _ids = 0;

  late final client = MockClient(_handle);

  void fail(int status, int count, bool Function(http.Request) on, {String body = ''}) => _faults.add(_Fault(status, body, count, on));

  void stall(int count, bool Function(http.Request) on) => _stalls.add(_Stall(count, on));

  Future<http.Response> _handle(http.Request req) async {
    requests.add('${req.method} ${req.url.path}');
    if (req.headers['authorization'] != 'Bearer $validToken') {
      return http.Response('{"error":{"message":"Invalid Credentials","errors":[{"reason":"authError"}]}}', 401);
    }
    for (final f in _faults) {
      if (f.left > 0 && f.on(req)) {
        f.left--;
        return http.Response(f.body, f.status);
      }
    }
    for (final s in _stalls) {
      if (s.left > 0 && s.on(req)) {
        s.left--;
        return Completer<http.Response>().future; // never answers; the client's deadline has to end it
      }
    }
    if (req.method == 'POST' && req.url.path == '/upload/drive/v3/files') await Future<void>.delayed(uploadDelay);
    return _ok(req);
  }

  http.Response _ok(http.Request req) {
    http.Response json(Object o) => http.Response(jsonEncode(o), 200, headers: {'content-type': 'application/json'});
    final path = req.url.path;
    if (req.method == 'DELETE') return http.Response('', 204);
    if (path == '/drive/v3/changes/startPageToken') return json({'startPageToken': '1'});
    if (path == '/drive/v3/files' && req.method == 'GET') return json({'files': <Object>[]});
    if (path == '/upload/drive/v3/files') return json({'id': 'u${++_ids}'});
    if (path == '/drive/v3/files' && req.method == 'POST') return json({'id': 'f${++_ids}'});
    return http.Response('no route ${req.method} $path', 404);
  }
}

bool _isGetFiles(http.Request r) => r.method == 'GET' && r.url.path == '/drive/v3/files';
bool _isUpload(http.Request r) => r.method == 'POST' && r.url.path == '/upload/drive/v3/files';

final _counter = _Counting();

void main() {
  late _Server server;

  setUpAll(() async {
    server = await _Server.start();
  });

  tearDownAll(() async {
    _counter.close();
    await server.close();
  });

  setUp(() async {
    _counter.log.clear();
    await server.resetTree();
  });

  DriveTransport real({Duration timeout = const Duration(seconds: 30)}) => DriveTransport(
        getAccessToken: server.token,
        client: _counter,
        apiBase: server.base,
        email: 'me@example.test',
        sleep: _noSleep,
        timeout: timeout,
      );

  runConformance('gdrive + fake server', () async => real(), incremental: true);

  group('query escaping', () {
    test('escapes quotes and backslashes', () {
      expect(driveQuote("it's"), r"it\'s");
      expect(driveQuote(r'a\b'), r'a\\b');
      expect(driveQuote(r"\'"), r"\\\'");
    });
  });

  group('drive transport', () {
    test('creates the folder tree once and reuses it', () async {
      final t = real();
      await t.ensureRoot();
      await t.ensureRoot();
      await real().ensureRoot(); // a second device finds the same folders
      final rootId = await server.rootId();
      final children = await server.findAll("'$rootId' in parents and trashed = false");
      expect(children.map((f) => f['name']).toList()..sort(), ['media', 'objects']);
      expect(children.every((f) => (f['appProperties'] as Map)['cognotez'] == 'sync-v2'), isTrue);
      expect(t.kind, 'gdrive');
      expect(t.describe(), 'me@example.test');
    });

    test('creates once, reads back bytes exactly, reports exists', () async {
      final t = real();
      await t.ensureRoot();
      final bytes = Uint8List.fromList([0, 255, 10, 13, 45, 45, 1, 2, 3]);
      expect(await t.create('objects/n.a.1.json', bytes), CreateResult.created);
      expect(await t.create('objects/n.a.1.json', enc('different')), CreateResult.exists);
      expect(await t.read('objects/n.a.1.json'), bytes);
      expect(await t.read('objects/missing.json'), isNull);
      expect(await t.create('meta.json', enc('{}')), CreateResult.created);
      expect(dec(await t.read('meta.json')), '{}');
    });

    test('pages through large listings, then returns a change cursor', () async {
      final t = real();
      await t.ensureRoot();
      final objects = await server.folderId('objects');
      final media = await server.folderId('media');
      for (var i = 0; i < 2300; i++) {
        await server.seedMeta('n.$i.json', objects);
      }
      await server.seedFile('m.abc', media, enc('media'));
      _counter.log.clear();
      final r = await t.list(null);
      expect(r.full, isTrue);
      expect(r.added, hasLength(2301));
      expectEntry(r.added, 'media/m.abc', 5);
      expect(_counter.log.where((x) => x == 'GET /drive/v3/files').length, greaterThanOrEqualTo(4)); // 3 pages of objects + media
      expect(_counter.log, contains('GET /drive/v3/changes/startPageToken'));
      expect((await t.list(r.cursor)).added, isEmpty);
    }, timeout: const Timeout(Duration(minutes: 3)));

    test('lists incrementally: additions, removals, paging, and no repeats', () async {
      final a = real();
      final b = real();
      await a.ensureRoot();
      final first = await a.list(null);
      await b.create('objects/n.x.1.json', enc('one'));
      await b.create('media/m.1', enc('two'));
      final inc = await a.list(first.cursor);
      expect(inc.full, isFalse);
      expect(inc.added.map((e) => e.name).toList()..sort(), ['media/m.1', 'objects/n.x.1.json']);
      expect(inc.removed, isEmpty);
      expect((await a.list(inc.cursor)).added, isEmpty);

      await b.create('meta.json', enc('{}')); // root files are not part of the listing
      await b.remove('objects/n.x.1.json');
      final gone = await a.list(inc.cursor);
      expect(gone.added, isEmpty);
      expect(gone.removed, ['objects/n.x.1.json']);
      expect(gone.full, isFalse);
    });

    test('uses several change pages when there are many changes', () async {
      final t = real();
      await t.ensureRoot();
      final cursor = (await t.list(null)).cursor;
      final objects = await server.folderId('objects');
      for (var i = 0; i < 1500; i++) {
        await server.seedMeta('n.p$i.json', objects);
      }
      _counter.log.clear();
      final r = await t.list(cursor);
      expect(r.added, hasLength(1500));
      expect(_counter.log.where((x) => x == 'GET /drive/v3/changes'), hasLength(2));
    }, timeout: const Timeout(Duration(minutes: 3)));

    test('falls back to a full listing when a removed file is unknown (e.g. after a restart)', () async {
      final a = real();
      await a.ensureRoot();
      final id = await server.seedFile('n.old.json', await server.folderId('objects'), enc('x'));
      final cursor = (await a.list(null)).cursor;
      await server.deleteFile(id);
      final restarted = real(); // no id -> name memory
      final r = await restarted.list(cursor);
      expect(r.full, isTrue);
      expect(r.added, isEmpty);
    });

    test('treats duplicate names as one file: oldest wins, remove deletes all', () async {
      final t = real();
      await t.ensureRoot();
      final objects = await server.folderId('objects');
      await server.seedFile('n.dup.json', objects, enc('first'));
      await server.seedFile('n.dup.json', objects, enc('second'));
      expect(await t.create('objects/n.dup.json', enc('third')), CreateResult.exists);
      expect(dec(await t.read('objects/n.dup.json')), 'first');
      expect((await t.list(null)).added.where((e) => e.name == 'objects/n.dup.json'), hasLength(1));
      await t.remove('objects/n.dup.json');
      expect(await t.read('objects/n.dup.json'), isNull);
      await t.remove('objects/n.dup.json'); // already gone: not an error
    });

    test('finds only files tagged by CogNotez', () async {
      final t = real();
      await t.ensureRoot();
      await server.seedFile('n.other.json', await server.folderId('objects'), enc('x'), props: {});
      expect(await t.read('objects/n.other.json'), isNull);
      expect((await t.list(null)).added, isEmpty);
    });

    test('handles names with quotes and backslashes', () async {
      final t = real();
      await t.ensureRoot();
      const name = "objects/n.it's\\odd.json";
      expect(await t.create(name, enc('v')), CreateResult.created);
      expect(await t.create(name, enc('v')), CreateResult.exists);
      expect(dec(await t.read(name)), 'v');
    });

    test('rejects names outside meta.json, objects/ and media/', () async {
      final t = real();
      await t.ensureRoot();
      await expectLater(t.read('other/x'), throwsArgumentError);
      await expectLater(t.create('objects/a/b', enc('x')), throwsArgumentError);
    });
  });

  group('errors and retries (stub Drive)', () {
    late _Stub stub;
    late List<Duration> sleeps;

    setUp(() {
      stub = _Stub();
      sleeps = [];
    });

    DriveTransport stubbed({Duration timeout = const Duration(seconds: 30), TokenProvider? token}) => DriveTransport(
          getAccessToken: token ?? (({bool force = false}) async => stub.validToken),
          client: stub.client,
          apiBase: 'https://drive.test',
          email: 'me@example.test',
          sleep: (d) async => sleeps.add(d),
          timeout: timeout,
        );

    test('retries 429 and 5xx with backoff, then succeeds', () async {
      final t = stubbed();
      await t.ensureRoot();
      stub.fail(429, 2, _isGetFiles);
      stub.fail(503, 1, _isGetFiles);
      expect(await t.read('objects/none.json'), isNull);
      expect(sleeps, hasLength(3));
      expect(sleeps[1] >= sleeps[0] ~/ 2, isTrue); // grows (with jitter)
      expect(sleeps.every((s) => s > Duration.zero && s <= const Duration(seconds: 8)), isTrue);
    });

    test('gives up after 5 tries with a readable message', () async {
      final t = stubbed();
      await t.ensureRoot();
      stub.requests.clear();
      stub.fail(500, 5, _isGetFiles);
      await expectLater(
        t.read('objects/x.json'),
        throwsA(isA<SyncError>().having((e) => e.message, 'message', contains('Google Drive is having trouble (HTTP 500)'))),
      );
      expect(stub.requests.where((x) => x == 'GET /drive/v3/files'), hasLength(5));
    });

    test('treats quota-style rate limits (403 rateLimitExceeded) as retryable', () async {
      final t = stubbed();
      await t.ensureRoot();
      stub.fail(403, 1, _isGetFiles, body: '{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}');
      expect(await t.read('meta.json'), isNull);
    });

    test('refreshes the token once on 401, then retries', () async {
      var current = 'v1';
      var forced = 0;
      final t = stubbed(token: ({bool force = false}) async {
        if (force) {
          forced++;
          current = 'v2';
        }
        return current;
      });
      await t.ensureRoot();
      stub.validToken = 'v2'; // the token in use is now expired
      expect(await t.read('meta.json'), isNull);
      expect(forced, 1);
    });

    test('stops after one refresh when 401 persists', () async {
      var calls = 0;
      final t = stubbed(token: ({bool force = false}) async {
        calls++;
        return 'bad-token';
      });
      await expectLater(
        t.ensureRoot(),
        throwsA(isA<SyncError>().having((e) => e.message, 'message', contains('Reconnect your Google account'))),
      );
      expect(calls, 2);
    });

    test('passes sign-in expiry through unchanged', () async {
      final t = stubbed(token: ({bool force = false}) async => throw SyncError('Google sign-in expired. Reconnect in Settings.'));
      await expectLater(
        t.ensureRoot(),
        throwsA(isA<SyncError>().having((e) => e.message, 'message', 'Google sign-in expired. Reconnect in Settings.')),
      );
    });

    test('explains network failures', () async {
      final t = DriveTransport(
        getAccessToken: ({bool force = false}) async => 'v1',
        client: MockClient((_) async => throw http.ClientException('fetch failed')),
        apiBase: 'https://drive.test',
        sleep: (d) async => sleeps.add(d),
      );
      await expectLater(t.ensureRoot(), throwsA(isA<SyncError>().having((e) => e.message, 'message', contains('Could not reach Google Drive'))));
      expect(sleeps, hasLength(4)); // 5 tries, a backoff between each
    });

    test('gives up on a request that never answers, with a readable message, and keeps working afterwards', () async {
      final t = stubbed(timeout: const Duration(milliseconds: 150));
      await t.ensureRoot();
      stub.stall(1, (r) => r.url.path == '/drive/v3/changes/startPageToken');
      var started = DateTime.now();
      await expectLater(t.list(null), throwsA(isA<SyncError>().having((e) => e.message, 'message', _stalledMsg)));
      expect(DateTime.now().difference(started), lessThan(const Duration(seconds: 2)));

      stub.stall(1, _isUpload);
      started = DateTime.now();
      await expectLater(t.create('objects/n.stall.json', enc('x')), throwsA(isA<SyncError>().having((e) => e.message, 'message', _stalledMsg)));
      expect(DateTime.now().difference(started), lessThan(const Duration(seconds: 2)));
      expect((await t.list(null)).full, isTrue); // still usable
    });

    test('gives big uploads more time than the base timeout', () async {
      // Uploads take 250 ms here; the base timeout is 100 ms, so only the allowance of 1 s per 256 KB lets the big one finish.
      final t = stubbed(timeout: const Duration(milliseconds: 100));
      await t.ensureRoot();
      stub.uploadDelay = const Duration(milliseconds: 250);
      await expectLater(t.create('objects/n.small.json', enc('x')), throwsA(isA<SyncError>().having((e) => e.message, 'message', _stalledMsg)));
      expect(await t.create('objects/n.big.json', Uint8List(300 * 1024)), CreateResult.created);
    });

    test('explains a full Drive', () async {
      final t = stubbed();
      await t.ensureRoot();
      stub.fail(403, 1, _isUpload, body: '{"error":{"errors":[{"reason":"storageQuotaExceeded"}]}}');
      await expectLater(
        t.create('objects/n.q.json', enc('x')),
        throwsA(isA<SyncError>().having((e) => e.message, 'message', contains('Google Drive is full'))),
      );
    });
  });
}
