// Sync v2 file names and revision objects (docs/v5/sync-v2.md §2, §3, §5, §6, §8). Pure and I/O-free.
// Port of desktop-v5/src/main/sync/format.ts.
import 'dart:convert';
import 'dart:typed_data';

import 'package:crypto/crypto.dart' as crypto;

import 'hlc.dart' show counterMax;
import 'limits.dart';

final RegExp deviceRe = RegExp(r'^[a-z0-9]{8,32}$');
final RegExp noteIdRe = RegExp(r'^[A-Za-z0-9_-]{8,64}$');
// An edit rev's ms is below 9e12 (maxMs in hlc.dart); a merge rev's prefix may carry one past it, so it gets all 13 digits.
const String _edit = r'[0-8]\d{12}-[0-9a-z]{4}-[a-z0-9]{8,32}';
const String _rev = '(?:$_edit|\\d{13}-[0-9a-z]{4}-[a-z0-9]{8,32}~[0-9a-f]{8})';
final RegExp revRe = RegExp('^$_rev\$');
final RegExp _editRe = RegExp('^$_edit\$');
final RegExp _objectRe = RegExp(
    '^objects/n\\.([A-Za-z0-9_-]{8,64})\\.($_rev)\\.(0|$_rev(?:\\+$_rev)?)\\.(json|bin)\$');
final RegExp _mediaRe = RegExp(r'^media/m\.([0-9a-f]{64})(\.bin)?$');
final RegExp _hashRe = RegExp(r'^[0-9a-f]{64}$');
final RegExp _base64Re = RegExp(r'^[A-Za-z0-9+/]*={0,2}$');

const String metaName = 'meta.json';
const int maxObjectBytes = 8 * 1024 * 1024;
const int maxMediaBytes = 50 * 1024 * 1024;

/// Writers never name more than two parents (merges are binary), which keeps names under 255 bytes.
const int maxParents = 2;
const int deviceNameMax = 100;
const int maxMediaRefs = 1000;
const String copySuffix = ' (conflicted copy)';

String sha256hex(List<int> data) => crypto.sha256.convert(data).toString();

// ---- JSON (byte-exact with JavaScript's JSON.stringify for strings) ---------------------------

/// JSON with object keys sorted (recursively) and no whitespace: the file format and the hashing format.
String sortedJson(Object? v) {
  if (v == null) return 'null';
  if (v is String) return _jsonString(v);
  if (v is bool) return v ? 'true' : 'false';
  if (v is int) return v.toString();
  if (v is double) {
    if (!v.isFinite) return 'null';
    return v == v.truncateToDouble() && v.abs() < 1e21 ? v.toInt().toString() : v.toString();
  }
  if (v is List) return '[${v.map(sortedJson).join(',')}]';
  if (v is Map) {
    final keys = v.keys.map((k) => k as String).toList()..sort();
    return '{${keys.map((k) => '${_jsonString(k)}:${sortedJson(v[k])}').join(',')}}';
  }
  throw ArgumentError('not JSON-serialisable: ${v.runtimeType}');
}

/// Same output as JavaScript's JSON.stringify(s): escapes `"` `\`, \b \f \n \r \t, other U+0000-U+001F as \u00xx,
/// and lone surrogates as \udxxx. Everything else (including U+2028/2029 and astral characters) stays literal.
String _jsonString(String s) {
  final out = StringBuffer('"');
  String hex4(int c) => '\\u${c.toRadixString(16).padLeft(4, '0')}';
  for (var i = 0; i < s.length; i++) {
    final c = s.codeUnitAt(i);
    if (c == 0x22) {
      out.write(r'\"');
    } else if (c == 0x5c) {
      out.write(r'\\');
    } else if (c == 0x08) {
      out.write(r'\b');
    } else if (c == 0x0c) {
      out.write(r'\f');
    } else if (c == 0x0a) {
      out.write(r'\n');
    } else if (c == 0x0d) {
      out.write(r'\r');
    } else if (c == 0x09) {
      out.write(r'\t');
    } else if (c < 0x20) {
      out.write(hex4(c));
    } else if (c >= 0xd800 && c <= 0xdbff) {
      final next = i + 1 < s.length ? s.codeUnitAt(i + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        out.writeCharCode(c);
        out.writeCharCode(next);
        i++;
      } else {
        out.write(hex4(c));
      }
    } else if (c >= 0xdc00 && c <= 0xdfff) {
      out.write(hex4(c));
    } else {
      out.writeCharCode(c);
    }
  }
  return (out..write('"')).toString();
}

Uint8List utf8Bytes(String s) => Uint8List.fromList(utf8.encode(s));

// ---- names ----------------------------------------------------------------------------------

class ObjectName {
  const ObjectName({required this.name, required this.id, required this.rev, required this.parents, required this.encrypted});

  final String name;
  final String id;
  final String rev;

  /// Sorted ascending; empty for a root revision.
  final List<String> parents;
  final bool encrypted;

  Map<String, dynamic> toJson() => {'name': name, 'id': id, 'rev': rev, 'parents': parents, 'encrypted': encrypted};
}

String objectName(String id, String rev, List<String> parents, bool encrypted) {
  final ps = [...parents]..sort();
  final name = 'objects/n.$id.$rev.${ps.isNotEmpty ? ps.join('+') : '0'}.${encrypted ? 'bin' : 'json'}';
  if (parseObjectName(name) == null) throw ArgumentError('cannot build a valid object name for $id $rev');
  return name;
}

ObjectName? parseObjectName(String name) {
  final m = _objectRe.firstMatch(name);
  if (m == null) return null;
  final rev = m.group(2)!;
  final parents = m.group(3) == '0' ? <String>[] : m.group(3)!.split('+');
  // Sorted, distinct, and never the rev itself.
  if (parents.length == 2 && !(parents[0].compareTo(parents[1]) < 0)) return null;
  if (parents.contains(rev)) return null;
  return ObjectName(name: name, id: m.group(1)!, rev: rev, parents: parents, encrypted: m.group(4) == 'bin');
}

/// `key` is the sha256 (plaintext remote) or the HMAC name (encrypted remote), both 64 hex.
String mediaName(String key, bool encrypted) => 'media/m.$key${encrypted ? '.bin' : ''}';

({String key, bool encrypted})? parseMediaName(String name) {
  final m = _mediaRe.firstMatch(name);
  return m == null ? null : (key: m.group(1)!, encrypted: m.group(2) == '.bin');
}

/// AAD for an encrypted file: its path without `.bin` (§5).
String aadOf(String name) => name.replaceFirst(RegExp(r'\.bin$'), '');

// ---- revs -----------------------------------------------------------------------------------

/// The next HLC value after an edit rev: same device part, counter + 1 (carrying into ms).
String _bump(String edit) {
  final parts = edit.split('-');
  var m = int.parse(parts[0]);
  var c = int.parse(parts[1], radix: 36) + 1;
  if (c > counterMax) {
    m++;
    c = 0;
  }
  return '${m.toString().padLeft(13, '0')}-${c.toRadixString(36).padLeft(4, '0')}-${parts[2]}';
}

/// Merge rev (§2): `<greatest parent>~<first 8 hex of sha256(sorted parents joined by "+")>`. When the greatest parent
/// is itself a merge rev `E~h`, the prefix is bump(E) instead, so revs never nest and keep a fixed maximum length.
/// Either way the result sorts after every parent.
String mergeRev(List<String> parents) {
  final ps = [...parents]..sort();
  if (ps.isEmpty || ps.last.isEmpty) throw ArgumentError('a merge needs parents');
  final top = ps.last;
  final prefix = _editRe.hasMatch(top) ? top : _bump(top.substring(0, top.indexOf('~')));
  return '$prefix~${sha256hex(utf8Bytes(ps.join('+'))).substring(0, 8)}';
}

/// Conflicted copy id (§8): `c` + first 31 hex of sha256(noteId + ":" + losingRev).
String copyId(String noteId, String losingRev) =>
    'c${sha256hex(utf8Bytes('$noteId:$losingRev')).substring(0, 31)}';

/// The 13-digit millisecond field of a rev.
int revMs(String rev) => int.parse(rev.substring(0, 13));

// ---- objects --------------------------------------------------------------------------------

sealed class RevObject {
  RevObject({required this.id, required this.rev, required this.parents, required this.device, required this.deviceName});

  final String id;
  final String rev;
  final List<String> parents;
  final String device;
  final String deviceName;

  bool get deleted;

  Map<String, dynamic> toJson();
}

class Tombstone extends RevObject {
  Tombstone({required super.id, required super.rev, required super.parents, required super.device, required super.deviceName});

  @override
  bool get deleted => true;

  @override
  Map<String, dynamic> toJson() => {
        'v': 2,
        'id': id,
        'rev': rev,
        'parents': parents,
        'device': device,
        'deviceName': deviceName,
        'deleted': true,
      };
}

class NoteRev extends RevObject {
  NoteRev({
    required super.id,
    required super.rev,
    required super.parents,
    required super.device,
    required super.deviceName,
    required this.title,
    required this.body,
    required this.tags,
    required this.pinned,
    required this.archived,
    required this.trashedAt,
    required this.createdAt,
    required this.updatedAt,
    required this.locked,
    required this.cipher,
    required this.cipherFormat,
    required this.media,
    required this.conflictOf,
  });

  final String title;
  final String body;
  final List<String> tags;
  final bool pinned;
  final bool archived;
  final int? trashedAt;
  final int createdAt;
  final int updatedAt;
  final bool locked;

  /// base64 of the locked-note envelope bytes.
  final String? cipher;
  final String? cipherFormat;
  final List<String> media;
  final String? conflictOf;

  @override
  bool get deleted => false;

  @override
  Map<String, dynamic> toJson() => {
        'v': 2,
        'id': id,
        'rev': rev,
        'parents': parents,
        'device': device,
        'deviceName': deviceName,
        'deleted': false,
        'title': title,
        'body': body,
        'tags': tags,
        'pinned': pinned,
        'archived': archived,
        'trashedAt': trashedAt,
        'createdAt': createdAt,
        'updatedAt': updatedAt,
        'locked': locked,
        'cipher': cipher,
        'cipherFormat': cipherFormat,
        'media': media,
        'conflictOf': conflictOf,
      };
}

/// Canonical content (§6): the object minus rev, parents, device, deviceName and updatedAt.
String canonical(RevObject o) {
  final c = Map<String, dynamic>.from(o.toJson())
    ..removeWhere((k, _) => const {'rev', 'parents', 'device', 'deviceName', 'updatedAt'}.contains(k));
  return sortedJson(c);
}

String contentHash(RevObject o) => sha256hex(utf8Bytes(canonical(o)));

Uint8List serialize(RevObject o) => utf8Bytes(sortedJson(o.toJson()));

// ---- validation -----------------------------------------------------------------------------

class InvalidObjectException implements Exception {
  const InvalidObjectException(this.message);

  final String message;

  @override
  String toString() => 'InvalidObjectException: $message';
}

Never _bad(String msg) => throw InvalidObjectException(msg);

Object? _field(Map<String, dynamic> o, String key) {
  if (!o.containsKey(key)) _bad('$key is missing');
  return o[key];
}

String _str(Object? v, String name, int max) =>
    v is String && v.length <= max ? v : _bad('$name must be a string of at most $max');

bool _bool(Object? v, String name) => v is bool ? v : _bad('$name must be a boolean');

bool isSafeInt(Object? v) {
  const maxSafe = 9007199254740991;
  if (v is int) return v.abs() <= maxSafe;
  if (v is double) return v.isFinite && v == v.truncateToDouble() && v.abs() <= maxSafe;
  return false;
}

int _time(Object? v, String name) {
  if (!isSafeInt(v)) _bad('$name must be a timestamp');
  final n = v as num;
  if (n < 0) _bad('$name must be a timestamp');
  return n.toInt();
}

/// The local tag rules (limits.isValidTagName), except that tags must already be trimmed.
List<String> _tags(Object? v) {
  if (v is! List || v.length > Limits.tags) _bad('tags must be an array of at most 50');
  final seen = <String>{};
  final out = <String>[];
  for (final t in v) {
    final s = _str(t, 'tag', Limits.tag);
    if (!isValidTagName(s)) _bad('tag is malformed');
    if (!seen.add(s.toLowerCase())) _bad('duplicate tag');
    out.add(s);
  }
  return out;
}

/// JavaScript's Array.prototype.join on the values of a decoded JSON array (null becomes '').
String _jsJoin(List<dynamic> l) => l.map((e) => e == null ? '' : e.toString()).join('+');

/// Parses and validates a revision object against its file name (§5). Throws [InvalidObjectException] on anything
/// wrong; the caller skips the object with a warning and never deletes it. Unknown fields are ignored (and dropped).
RevObject parseObject(Uint8List bytes, ObjectName name) {
  if (bytes.length > maxObjectBytes) _bad('object is over 8 MB');
  Object? decoded;
  try {
    decoded = jsonDecode(utf8.decode(bytes, allowMalformed: true));
  } on FormatException {
    _bad('not JSON');
  }
  if (decoded is! Map<String, dynamic>) _bad('not an object');
  final o = decoded;
  if (!(o['v'] is num && o['v'] == 2)) _bad('unsupported object version');
  if (o['id'] != name.id || o['rev'] != name.rev) _bad('id/rev do not match the file name');
  final p = o['parents'];
  if (p is! List || _jsJoin(p) != name.parents.join('+')) _bad('parents do not match the file name');
  final device = _str(o['device'], 'device', 32);
  if (device != 'merge' && !deviceRe.hasMatch(device)) _bad('device is malformed');
  final deviceName = _str(o['deviceName'], 'deviceName', deviceNameMax);
  final head = (id: name.id, rev: name.rev, parents: [...name.parents], device: device, deviceName: deviceName);
  if (_bool(o['deleted'], 'deleted')) {
    return Tombstone(id: head.id, rev: head.rev, parents: head.parents, device: device, deviceName: deviceName);
  }

  final locked = _bool(o['locked'], 'locked');
  final cipherRaw = _field(o, 'cipher');
  final String? cipher = cipherRaw == null ? null : _str(cipherRaw, 'cipher', maxObjectBytes);
  final cf = _field(o, 'cipherFormat');
  String? cipherFormat;
  if (cf != null) {
    if (cf != 'v4' && cf != 'v5') _bad('cipherFormat is unknown');
    cipherFormat = cf as String;
  }
  final body = _str(o['body'], 'body', Limits.body);
  if (locked != (cipher != null) || locked != (cipherFormat != null)) _bad('locked, cipher and cipherFormat disagree');
  if (locked && body != '') _bad('a locked note must have an empty body');
  if (cipher != null && !_base64Re.hasMatch(cipher)) _bad('cipher is not base64');
  final media = o['media'];
  if (media is! List || media.length > maxMediaRefs) _bad('media must be an array');
  if (!media.every((h) => h is String && _hashRe.hasMatch(h))) _bad('media must be sha256 hex');
  final mediaSorted = media.cast<String>().toSet().toList()..sort();
  final co = _field(o, 'conflictOf');
  String? conflictOf;
  if (co != null) {
    conflictOf = _str(co, 'conflictOf', 64);
    if (!noteIdRe.hasMatch(conflictOf)) _bad('conflictOf is malformed');
  }
  final ta = _field(o, 'trashedAt');
  return NoteRev(
    id: head.id,
    rev: head.rev,
    parents: head.parents,
    device: device,
    deviceName: deviceName,
    title: _str(o['title'], 'title', Limits.title),
    body: body,
    tags: _tags(o['tags']),
    pinned: _bool(o['pinned'], 'pinned'),
    archived: _bool(o['archived'], 'archived'),
    trashedAt: ta == null ? null : _time(ta, 'trashedAt'),
    createdAt: _time(o['createdAt'], 'createdAt'),
    updatedAt: _time(o['updatedAt'], 'updatedAt'),
    locked: locked,
    cipher: cipher,
    cipherFormat: cipherFormat,
    media: mediaSorted,
    conflictOf: conflictOf,
  );
}
