// Sync v2 transport over Google Drive v3 REST (scope drive.file: only files this app created are visible).
// Port of desktop-v5/src/main/sync/drive.ts. Layout in My Drive: "CogNotez Sync" / { meta.json, objects/, media/ },
// every item tagged appProperties.cognotez = 'sync-v2'.
import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:http/http.dart' as http;

import 'transport.dart';

const driveRootName = 'CogNotez Sync';
const _tag = 'sync-v2';
const _folderMime = 'application/vnd.google-apps.folder';
const _maxTries = 5;
const _stalled = 'Google Drive stopped responding. Sync will try again shortly.';
const _tagged = "appProperties has { key='cognotez' and value='sync-v2' }";
const _fileFields = 'id,name,size,createdTime,parents,trashed';

/// Escapes a value for use inside '...' in a Drive query.
String driveQuote(String s) => s.replaceAll(r'\', r'\\').replaceAll("'", r"\'");

/// Gives the access token for a request. `force` asks for a fresh one (after a 401).
typedef TokenProvider = Future<String> Function({bool force});

class DriveError extends SyncError {
  final int status;
  DriveError(super.message, this.status);
}

class _DriveFile {
  final String id;
  final String name;
  final int? size;
  final String createdTime;
  final List<String> parents;
  final bool trashed;

  _DriveFile.fromJson(Map<String, dynamic> j)
      : id = j['id'] as String,
        name = (j['name'] as String?) ?? '',
        size = int.tryParse('${j['size'] ?? ''}'),
        createdTime = (j['createdTime'] as String?) ?? '',
        parents = ((j['parents'] as List?) ?? const []).cast<String>(),
        trashed = j['trashed'] == true;
}

/// Oldest first, so concurrent creators converge on the same folder.
int _byAge(_DriveFile a, _DriveFile b) {
  final c = a.createdTime.compareTo(b.createdTime);
  return c != 0 ? c : a.id.compareTo(b.id);
}

String humanError(int status, String body) {
  var message = '';
  var reason = '';
  try {
    final e = (jsonDecode(body) as Map)['error'] as Map?;
    message = (e?['message'] as String?) ?? '';
    final errors = (e?['errors'] as List?) ?? const [];
    if (errors.isNotEmpty) reason = ((errors.first as Map)['reason'] as String?) ?? '';
  } catch (_) {
    // not JSON
  }
  final detail = message.isNotEmpty ? ': $message' : '';
  if (status == 401) return 'Google rejected the sign-in. Reconnect your Google account in Settings.';
  if (reason == 'storageQuotaExceeded') return 'Your Google Drive is full. Free some space and sync again.';
  if (status == 403 && RegExp('rateLimit', caseSensitive: false).hasMatch(reason)) return 'Google Drive is busy. Try again in a minute.';
  if (status == 403) return 'Google Drive refused the request$detail. Check that CogNotez may use Drive in your Google account.';
  if (status == 404) return 'A file was not found on Google Drive.';
  if (status == 429) return 'Google Drive is limiting requests. Try again in a minute.';
  if (status >= 500) return 'Google Drive is having trouble (HTTP $status). Try again in a minute.';
  return 'Google Drive error (HTTP $status)$detail';
}

bool _retryable(int status, String body) =>
    status == 429 || status >= 500 || (status == 403 && RegExp(r'rateLimitExceeded|userRateLimitExceeded').hasMatch(body));

class DriveTransport implements Transport {
  final TokenProvider getAccessToken;
  final String apiBase;
  final String? email;

  /// Base time a request may take, body included; uploads and downloads get 1 s more per 256 KB.
  final Duration timeout;

  final http.Client _client;
  final Future<void> Function(Duration) _sleep;
  final math.Random _rng = math.Random.secure();

  /// [apiBase] defaults to https://www.googleapis.com. Tests inject [client] (MockClient) and a [sleep] that returns at once.
  DriveTransport({
    required this.getAccessToken,
    http.Client? client,
    this.apiBase = 'https://www.googleapis.com',
    this.email,
    Future<void> Function(Duration)? sleep,
    this.timeout = const Duration(seconds: 30),
  })  : _client = client ?? http.Client(),
        _sleep = sleep ?? ((d) => Future<void>.delayed(d));

  @override
  String get kind => 'gdrive';

  @override
  String describe() => email ?? 'Google Drive';

  Duration _backoff(int attempt) {
    final base = math.min(8000, 400 * (1 << (attempt - 1)));
    return Duration(milliseconds: (base * (0.5 + _rng.nextDouble() * 0.5)).round());
  }

  Uri _uri(String path, Map<String, String>? query) {
    final base = Uri.parse(apiBase.replaceFirst(RegExp(r'/+$'), ''));
    return base.replace(path: base.path + path, queryParameters: query);
  }

  /// One exchange. Null on a network failure (retryable); throws the stall message when the deadline passes (not retryable).
  Future<({int status, Uint8List body})?> _attempt(String method, Uri uri, Map<String, String> headers, List<int>? body, Duration deadline) async {
    try {
      final req = http.Request(method, uri)..headers.addAll(headers);
      if (body != null) req.bodyBytes = body;
      return await (() async {
        final streamed = await _client.send(req);
        return (status: streamed.statusCode, body: await streamed.stream.toBytes());
      })().timeout(deadline);
    } on TimeoutException {
      throw SyncError(_stalled);
    } catch (_) {
      return null;
    }
  }

  /// One request with auth, a single refresh on 401, and jittered exponential backoff on 429 / 5xx / network errors.
  /// One deadline covers the request and its body: `bytes` (upload size, or the expected download size) lengthens it.
  /// A timeout is not retried here: an upload may have landed (the next round's name check sees it).
  Future<Uint8List> _request(
    String path, {
    String method = 'GET',
    Map<String, String>? query,
    Map<String, String>? headers,
    List<int>? body,
    int bytes = 0,
  }) async {
    final deadline = timeout + Duration(milliseconds: (bytes / 262.144).round());
    var refreshed = false;
    var force = false;
    for (var attempt = 1;; attempt++) {
      final token = await getAccessToken(force: force); // its errors are already human-readable
      force = false;
      final res = await _attempt(
        method,
        _uri(path, query),
        {...?headers, 'authorization': 'Bearer $token'},
        body,
        deadline,
      );
      if (res == null) {
        if (attempt >= _maxTries) throw SyncError('Could not reach Google Drive. Check your internet connection.');
        await _sleep(_backoff(attempt));
        continue;
      }
      if (res.status >= 200 && res.status < 300) return res.body;
      final text = utf8.decode(res.body, allowMalformed: true);
      if (res.status == 401 && !refreshed) {
        refreshed = true;
        force = true;
        attempt--; // refreshing the token is not a retry
        continue;
      }
      final failure = DriveError(humanError(res.status, text), res.status);
      if (!_retryable(res.status, text) || attempt >= _maxTries) throw failure;
      await _sleep(_backoff(attempt));
    }
  }

  Future<Map<String, dynamic>> _json(
    String path, {
    String method = 'GET',
    Map<String, String>? query,
    Map<String, String>? headers,
    List<int>? body,
    int bytes = 0,
  }) async {
    final buf = await _request(path, method: method, query: query, headers: headers, body: body, bytes: bytes);
    return jsonDecode(utf8.decode(buf)) as Map<String, dynamic>;
  }

  Future<List<_DriveFile>> _find(String query, {String fields = _fileFields, void Function(int)? onPage}) async {
    final out = <_DriveFile>[];
    var pageToken = '';
    do {
      final r = await _json('/drive/v3/files', query: {
        'q': query,
        'fields': 'nextPageToken,files($fields)',
        'pageSize': '1000',
        'spaces': 'drive',
        'orderBy': 'createdTime',
        if (pageToken.isNotEmpty) 'pageToken': pageToken,
      });
      out.addAll(((r['files'] as List?) ?? const []).map((f) => _DriveFile.fromJson(f as Map<String, dynamic>)));
      onPage?.call(out.length);
      pageToken = (r['nextPageToken'] as String?) ?? '';
    } while (pageToken.isNotEmpty);
    return out;
  }

  Future<String> _folder(String name, String parent) async {
    final query = "mimeType = '$_folderMime' and name = '${driveQuote(name)}' and '${driveQuote(parent)}' in parents and trashed = false and $_tagged";
    final existing = [...await _find(query)]..sort(_byAge);
    if (existing.isNotEmpty) return existing.first.id;
    final made = _DriveFile.fromJson(await _json(
      '/drive/v3/files',
      method: 'POST',
      query: {'fields': 'id'},
      headers: {'content-type': 'application/json'},
      body: utf8.encode(jsonEncode({
        'name': name,
        'mimeType': _folderMime,
        'parents': [parent],
        'appProperties': {'cognotez': _tag},
      })),
    ));
    // Another device may have created it at the same moment: the oldest wins, the loser removes its own.
    final all = [...await _find(query)]..sort(_byAge);
    if (all.isNotEmpty && all.first.id != made.id) {
      try {
        await _request('/drive/v3/files/${made.id}', method: 'DELETE');
      } catch (_) {
        // best effort, as in the desktop transport
      }
      return all.first.id;
    }
    return made.id;
  }

  ({String root, String objects, String media})? _ids;

  Future<({String root, String objects, String media})> _folders() async {
    if (_ids != null) return _ids!;
    final root = await _folder(driveRootName, 'root');
    final objects = await _folder('objects', root);
    final media = await _folder('media', root);
    return _ids = (root: root, objects: objects, media: media);
  }

  /// "objects/n.x.json" -> the folder id and the bare file name. "meta.json" lives in the root.
  Future<({String parent, String leaf})> _locate(String name) async {
    final f = await _folders();
    final i = name.indexOf('/');
    final dir = i < 0 ? '' : name.substring(0, i);
    final leaf = i < 0 ? name : name.substring(i + 1);
    if (leaf.isEmpty || leaf.contains('/') || (dir != '' && dir != 'objects' && dir != 'media')) {
      throw ArgumentError('Invalid sync file name: $name');
    }
    final parent = dir == 'objects' ? f.objects : (dir == 'media' ? f.media : f.root);
    return (parent: parent, leaf: leaf);
  }

  /// fileId -> remote name. Kept after deletions on purpose: the changes feed will report them as removed later.
  final _names = <String, String>{};

  Future<List<_DriveFile>> _filesNamed(String name) async {
    final loc = await _locate(name);
    final found = [...await _find("name = '${driveQuote(loc.leaf)}' and '${driveQuote(loc.parent)}' in parents and trashed = false and $_tagged")]
      ..sort(_byAge);
    for (final f in found) {
      _names[f.id] = name;
    }
    return found;
  }

  Future<ListResult> _fullListing(void Function(int)? onPage) async {
    final f = await _folders();
    // Take the start token first: anything that changes while we list shows up in the next incremental call.
    final start = await _json('/drive/v3/changes/startPageToken');
    final seen = <String, RemoteEntry>{};
    var before = 0;
    for (final (dir, id) in [('objects', f.objects), ('media', f.media)]) {
      final listed = await _find(
        "'${driveQuote(id)}' in parents and trashed = false and $_tagged",
        onPage: (n) => onPage?.call(before + n),
      );
      before += listed.length;
      for (final file in listed) {
        final name = '$dir/${file.name}';
        _names[file.id] = name;
        // Oldest first: duplicates collapse onto the first one seen.
        seen.putIfAbsent(name, () => RemoteEntry(name, file.size ?? 0));
      }
    }
    return ListResult(added: seen.values.toList(), removed: const [], cursor: start['startPageToken'] as String, full: true);
  }

  Future<ListResult> _incremental(String cursor, void Function(int)? onPage) async {
    final f = await _folders();
    final added = <String, RemoteEntry>{};
    final removed = <String>{};
    var pageToken = cursor;
    var next = cursor;
    var seen = 0;
    while (pageToken.isNotEmpty) {
      final r = await _json('/drive/v3/changes', query: {
        'pageToken': pageToken,
        'pageSize': '1000',
        'includeRemoved': 'true',
        'spaces': 'drive',
        'fields': 'nextPageToken,newStartPageToken,changes(fileId,removed,file($_fileFields))',
      });
      final changes = (r['changes'] as List?) ?? const [];
      seen += changes.length;
      onPage?.call(seen);
      for (final raw in changes) {
        final c = raw as Map<String, dynamic>;
        final file = c['file'] == null ? null : _DriveFile.fromJson(c['file'] as Map<String, dynamic>);
        final gone = c['removed'] == true;
        final dir = file == null ? null : (file.parents.contains(f.objects) ? 'objects' : (file.parents.contains(f.media) ? 'media' : null));
        if (file != null && !gone && !file.trashed) {
          if (dir == null) continue;
          final name = '$dir/${file.name}';
          _names[file.id] = name;
          added[name] = RemoteEntry(name, file.size ?? 0);
        } else {
          final id = (c['fileId'] as String?) ?? file?.id;
          final name = (id == null ? null : _names[id]) ?? (file != null && dir != null ? '$dir/${file.name}' : null);
          // A removal of an id we never saw (e.g. after a restart) could be ours: fall back to a full listing.
          if (name == null) {
            if (file != null && dir == null) continue;
            return _fullListing(onPage);
          }
          removed.add(name);
        }
      }
      pageToken = (r['nextPageToken'] as String?) ?? '';
      next = (r['newStartPageToken'] as String?) ?? (r['nextPageToken'] as String?) ?? next;
    }
    for (final n in removed) {
      added.remove(n);
    }
    return ListResult(added: added.values.toList(), removed: removed.toList(), cursor: next, full: false);
  }

  @override
  Future<void> ensureRoot() async {
    await _folders();
  }

  @override
  Future<Uint8List?> read(String name) async {
    final files = await _filesNamed(name);
    if (files.isEmpty) return null;
    try {
      return await _request('/drive/v3/files/${files.first.id}', query: {'alt': 'media'}, bytes: files.first.size ?? 0);
    } on DriveError catch (e) {
      if (e.status == 404) return null;
      rethrow;
    }
  }

  @override
  Future<CreateResult> create(String name, Uint8List bytes) async {
    if ((await _filesNamed(name)).isNotEmpty) return CreateResult.exists;
    final loc = await _locate(name);
    final boundary = 'cognotez-${List.generate(12, (_) => _rng.nextInt(256).toRadixString(16).padLeft(2, '0')).join()}';
    final meta = jsonEncode({
      'name': loc.leaf,
      'parents': [loc.parent],
      'appProperties': {'cognotez': _tag},
    });
    final payload = (BytesBuilder()
          ..add(utf8.encode('--$boundary\r\ncontent-type: application/json; charset=UTF-8\r\n\r\n$meta\r\n'
              '--$boundary\r\ncontent-type: application/octet-stream\r\n\r\n'))
          ..add(bytes)
          ..add(utf8.encode('\r\n--$boundary--')))
        .takeBytes();
    final made = _DriveFile.fromJson(await _json(
      '/upload/drive/v3/files',
      method: 'POST',
      query: {'uploadType': 'multipart', 'fields': 'id'},
      headers: {'content-type': 'multipart/related; boundary=$boundary'},
      body: payload,
      bytes: payload.length,
    ));
    _names[made.id] = name;
    return CreateResult.created;
  }

  @override
  Future<ListResult> list(String? cursor, {void Function(int listed)? onPage}) =>
      cursor == null ? _fullListing(onPage) : _incremental(cursor, onPage);

  @override
  Future<void> remove(String name) async {
    for (final file in await _filesNamed(name)) {
      try {
        await _request('/drive/v3/files/${file.id}', method: 'DELETE');
      } on DriveError catch (e) {
        if (e.status != 404) rethrow;
      }
    }
  }
}
