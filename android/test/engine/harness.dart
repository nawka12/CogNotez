// Simulated devices for sync tests (port of desktop-v5/tests/sync-harness.ts): each has its own database file, HLC,
// media folder and transport hooks, all talking to one shared MemoryRemote.
import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/models/note.dart';
import 'package:cognotez/models/tag.dart';
import 'package:cognotez/sync/crypto.dart';
import 'package:cognotez/sync/engine.dart';
import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/hlc.dart';
import 'package:cognotez/sync/local.dart';
import 'package:cognotez/sync/media.dart';
import 'package:cognotez/sync/transport.dart';
import 'package:crypto/crypto.dart' as c;
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:sqflite_common_ffi/sqflite_ffi.dart';

import '../support/memory_transport.dart';

export '../support/memory_transport.dart';
export 'package:cognotez/sync/transport.dart' show CreateResult, ListResult, Transport;

/// Host SQLite, and a cheap KDF so an encrypted remote costs milliseconds (the real KDF has its own tests).
void useSyncTestEnv() {
  sqfliteFfiInit();
  databaseFactory = databaseFactoryFfi;
  final real = pbkdf2Sha256;
  pbkdf2Sha256 = (pw, salt, iter, len) async => Uint8List.fromList(c.sha256.convert([...pw, 0, ...salt]).bytes.sublist(0, len));
  addTearDown(() => pbkdf2Sha256 = real);
}

/// Deterministic ids and randomness, so a failing seed reproduces exactly.
int idCounter = 0;
String _hex(String tag) => c.sha256.convert('$tag${++idCounter}'.codeUnits).toString();
String newNoteId() => 'n${_hex('note').substring(0, 31)}';
String _newDeviceId() => _hex('dev').substring(0, 16);
Uint8List detRand(int n) => Uint8List.fromList(c.sha256.convert('rb${++idCounter}'.codeUnits).bytes.sublist(0, n));

final List<Directory> _dirs = [];
final List<DatabaseHelper> _open = [];

/// Closes every device's database and removes its folder.
Future<void> cleanupDevices() async {
  for (final h in _open) {
    try {
      await h.close().timeout(const Duration(seconds: 5));
    } catch (_) {}
  }
  _open.clear();
  for (final d in _dirs) {
    d.deleteSync(recursive: true);
  }
  _dirs.clear();
}

/// A clock that advances [step] ms per call, starting at [start].
int Function() clock(int start, [int step = 7]) {
  var t = start;
  return () => t += step;
}

final int defaultStart = DateTime.utc(2026, 10, 13).millisecondsSinceEpoch;

/// [net] replaces the in-memory transport, e.g. a [FolderTransport] shared with the desktop engine.
Future<Device> makeDevice(String name, MemoryRemote remote, {String? passphrase, int? start, Transport? net}) async {
  final dir = Directory.systemTemp.createTempSync('cognotez-sync-$name-');
  _dirs.add(dir);
  final wall = clock(start ?? defaultStart);
  final mediaDir = p.join(dir.path, 'media');
  Directory(mediaDir).createSync();
  final db = DatabaseHelper(path: p.join(dir.path, 'cognotez.db'), mediaDir: mediaDir, wall: wall, deviceId: _newDeviceId());
  final local = await Local.open(db);
  final hooks = MemoryHooks();
  final transport = MemoryTransport(remote, hooks);
  final link = net ?? transport;
  final opened = await openRemote(link, deviceId: local.deviceId, passphrase: passphrase, rand: detRand, iter: 100000);
  var dek = opened.dek;
  if (dek == null && opened.meta.enc != null && passphrase != null) dek = await unwrapDek(passphrase, opened.meta.enc!);
  final d = Device._(name, db, local, mediaDir, wall, hooks, transport, link, RemoteId(opened.meta.created, opened.meta.createdBy));
  d.dek = dek;
  _open.add(db);
  return d;
}

class Device {
  Device._(this.name, this.db, Local local, this.mediaDir, this.wall, this.hooks, this.transport, this.net, this.remoteId)
      : _local = local;

  final String name;
  final DatabaseHelper db;
  final Local _local;
  final AsyncLock lock = AsyncLock();
  late final GuardedLocal local = GuardedLocal(_local, lock);
  final String mediaDir;
  final int Function() wall;
  final MemoryHooks hooks;
  final MemoryTransport transport;
  /// The transport rounds use: [transport] unless makeDevice was given another.
  final Transport net;
  final RemoteId remoteId;
  Uint8List? dek;

  Future<RoundResult> sync({Transport? over, RemoteId? remote, void Function(SyncPhase, int, int)? onProgress}) => syncRound(RoundDeps(
        local: local,
        mediaDir: mediaDir,
        transport: over ?? net,
        remote: remote ?? remoteId,
        dek: dek,
        deviceName: name,
        rand: detRand,
        onProgress: onProgress,
      ));

  // ---- local operations, as the app does them -------------------------------------------------

  DateTime get _now => DateTime.fromMillisecondsSinceEpoch(wall(), isUtc: true);

  Future<String> tagId(String name) async {
    final rows = await (await db.database).rawQuery('SELECT id FROM tags WHERE name = ? COLLATE NOCASE', [name]);
    if (rows.isNotEmpty) return rows.first['id'] as String;
    final id = newNoteId();
    await db.insertTag(Tag(id: id, name: name, createdAt: _now));
    return id;
  }

  Future<String> create({String title = '', String body = '', List<String> tags = const []}) => lock.run(() async {
        final id = newNoteId();
        final now = _now;
        await db.insertNote(Note(
            id: id, title: title, content: body, createdAt: now, updatedAt: now, tags: [for (final t in tags) await tagId(t)]));
        return id;
      });

  Future<Note> note(String id) async => (await db.getNoteById(id)) ?? (throw StateError('note not found'));

  /// Edits fields of a note and returns the note as it was edited. Local operations never interleave with a sync
  /// round's writes to this device (see [GuardedLocal]): desktop's save is one atomic patch, while the Android
  /// editor saves a whole note, which would overwrite what a round applied after the note was read.
  Future<Note> save(String id, {String? title, String? body, List<String>? tags, bool? pinned}) => lock.run(() async {
        final n = await note(id);
        await db.updateNote(n.copyWith(
            title: title,
            content: body,
            tags: tags == null ? null : [for (final t in tags) await tagId(t)],
            isPinned: pinned,
            updatedAt: _now));
        return n;
      });

  /// Each of these returns the note as it was just before.
  Future<Note?> _before(String id, Future<Object?> Function() op) => lock.run(() async {
        final n = await db.getNoteById(id);
        await op();
        return n;
      });

  Future<Note?> trash(String id) => _before(id, () => db.trashNote(id));
  Future<Note?> restore(String id) => _before(id, () => db.restoreNote(id));
  Future<Note?> purge(String id) => _before(id, () => db.purgeNote(id));

  Future<List<String>> tagNames(String id) async => [
        for (final r in await (await db.database)
            .rawQuery('SELECT t.name FROM note_tags nt JOIN tags t ON t.id = nt.tag_id WHERE nt.note_id = ? ORDER BY t.name', [id]))
          r['name'] as String
      ];

  Future<Map<String, Object?>?> row(String id) async {
    final rows = await (await db.database).query('notes', where: 'id = ?', whereArgs: [id]);
    return rows.isEmpty ? null : rows.first;
  }

  /// Every note, comparable across devices (rev included).
  Future<List<Map<String, Object?>>> state() async {
    final rows = await (await db.database).query('notes', orderBy: 'id');
    int ms(Object? iso) => DateTime.parse(iso as String).millisecondsSinceEpoch;
    return [
      for (final r in rows)
        {
          'id': r['id'],
          'title': r['title'],
          'body': r['content'],
          'deleted_at': r['deleted_at'],
          'pinned': r['is_pinned'],
          'archived': r['archived'],
          'locked': r['is_password_protected'],
          'cipher': r['encrypted_content'],
          'cipher_format': r['cipher_format'],
          'conflict_of': r['conflict_of'],
          'created_at': ms(r['created_at']),
          'updated_at': ms(r['updated_at']),
          'rev': r['rev'],
          'tags': await tagNames(r['id'] as String),
        }
    ];
  }

  /// Writes a media file the way the app stores one, and returns its hash.
  Future<String> importBytes(Uint8List bytes, String mime) async {
    final hash = sha256hex(bytes);
    File(p.join(mediaDir, '$hash${extForMime(mime)}')).writeAsBytesSync(bytes);
    await db.insertMedia(hash, mime, bytes.length);
    return hash;
  }
}

/// Syncs every device in turn until a full pass changes nothing locally and writes nothing remotely.
Future<int> settle(List<Device> devs, MemoryRemote remote, [int maxPasses = 12]) async {
  for (var pass = 1; pass <= maxPasses; pass++) {
    final before = remote.writes;
    var changed = 0;
    for (final d in devs) {
      changed += (await d.sync()).changed.length;
    }
    if (remote.writes == before && changed == 0) return pass;
  }
  throw StateError('devices did not settle');
}

/// Runs async actions one at a time, in call order.
class AsyncLock {
  Future<void> _tail = Future.value();

  Future<T> run<T>(Future<T> Function() f) {
    final done = Completer<void>();
    final prev = _tail;
    _tail = done.future;
    return prev.then((_) => f()).whenComplete(() {
      done.complete();
    });
  }
}

/// A [Local] whose writes take the device's lock, so they never run in the middle of a local operation.
class GuardedLocal implements Local {
  GuardedLocal(this._l, this._lock);

  final Local _l;
  final AsyncLock _lock;

  @override
  DatabaseHelper get helper => _l.helper;
  @override
  String get deviceId => _l.deviceId;
  @override
  Hlc get hlc => _l.hlc;
  @override
  Future<NoteRev?> toObject(DatabaseExecutor db, String id, String deviceName) => _l.toObject(db, id, deviceName);
  @override
  Future<Snapshot> snapshot() => _l.snapshot();
  @override
  Future<List<NoteRev>> dirty(String deviceName) => _l.dirty(deviceName);
  @override
  Future<List<({String id, String rev})>> purged() => _l.purged();
  @override
  Future<Set<String>> knownNames() => _l.knownNames();
  @override
  Future<String?> cursor() => _l.cursor();
  @override
  Future<void> saveListing(Set<String> names, String cursor) => _l.saveListing(names, cursor);
  @override
  Future<void> markUploaded(NoteRev o) => _lock.run(() => _l.markUploaded(o));
  @override
  Future<void> markTombstoneUploaded(Tombstone t, String parent) => _lock.run(() => _l.markTombstoneUploaded(t, parent));
  @override
  Future<void> adoptBase(String id, String rev) => _lock.run(() => _l.adoptBase(id, rev));
  @override
  Future<void> restamp(String id, String expectRev) => _lock.run(() => _l.restamp(id, expectRev));
  @override
  Future<bool> apply(RevObject o, String? expectRev, void Function(String) warn, {bool replace = false}) =>
      _lock.run(() => _l.apply(o, expectRev, warn, replace: replace));
  @override
  Future<void> resetForNewRemote() => _lock.run(() => _l.resetForNewRemote());
  @override
  Future<void> forgetListing() => _lock.run(() => _l.forgetListing());
  @override
  Future<bool> hasPending() => _l.hasPending();
  @override
  Future<int> conflicts() => _l.conflicts();
}
