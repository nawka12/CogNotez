// Interop: the Android Sync v2 engine and the desktop (TypeScript) engine sync through one shared folder.
// The desktop side runs desktop-v5/tests/interop/driver.ts under node, bundled once per run. Skipped without
// `node` on PATH or without desktop-v5/node_modules (esbuild comes from there).
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/models/note.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;

import 'package:cognotez/sync/crypto.dart' show pbkdf2Sha256;

import '../engine/harness.dart';
import '../support/folder_transport.dart';

final String _desktop = p.normalize(p.join(Directory.current.path, '..', 'desktop-v5'));

String? _skipReason() {
  try {
    if (Process.runSync('node', ['--version']).exitCode != 0) return 'node is not on PATH';
  } on ProcessException {
    return 'node is not on PATH';
  }
  if (!Directory(p.join(_desktop, 'node_modules')).existsSync()) return 'desktop-v5/node_modules is missing';
  return null;
}

final List<Directory> _roots = [];
late String _driver;

Directory _tempRoot() {
  final d = Directory.systemTemp.createTempSync('cognotez-interop-');
  _roots.add(d);
  return d;
}

/// The desktop engine, driven one CLI call at a time over its own state folder and the shared remote.
class Desk {
  Desk(this.stateDir, this.remoteDir, {this.passphrase});

  final String stateDir;
  final String remoteDir;
  final String? passphrase;

  Future<String> _run(String cmd, [Map<String, Object?> arg = const {}]) async {
    final json = {...arg, if (passphrase != null) 'passphrase': passphrase};
    final r = await Process.run('node', [_driver, stateDir, remoteDir, cmd, jsonEncode(json)]);
    expect(r.exitCode, 0, reason: 'desktop $cmd failed: ${r.stderr}');
    return (r.stdout as String).trim();
  }

  Future<Map<String, dynamic>> sync() async => jsonDecode(await _run('sync')) as Map<String, dynamic>;

  Future<String> create({String title = '', String body = '', List<String> tags = const []}) async =>
      jsonDecode(await _run('create', {'title': title, 'body': body, 'tags': tags})) as String;

  /// Only the given fields change.
  Future<void> edit(String id, {String? title, String? body, List<String>? tags, bool? pinned}) => _run('edit', {
        'id': id,
        if (title != null) 'title': title,
        if (body != null) 'body': body,
        if (tags != null) 'tags': tags,
        if (pinned != null) 'pinned': pinned,
      });

  /// A note as a database that never synced has it: this id and updatedAt, a fresh rev, no base.
  Future<void> seed(String id, {required String title, required String body, required DateTime updatedAt}) =>
      _run('seed', {'id': id, 'title': title, 'body': body, 'updatedAt': updatedAt.millisecondsSinceEpoch});

  Future<void> trash(String id) async => _run('trash', {'id': id});
  Future<void> purge(String id) async => _run('purge', {'id': id});

  Future<List<Map<String, dynamic>>> dump() async =>
      (jsonDecode(await _run('dump')) as List).cast<Map<String, dynamic>>();
}

/// Every note as comparable across the two engines.
Map<String, Object?> _view(Map<String, Object?> r) => {
      'id': r['id'],
      'title': r['title'],
      'body': r['body'],
      'deleted_at': r['deleted_at'],
      'pinned': r['pinned'],
      'archived': r['archived'],
      'locked': r['locked'],
      'conflict_of': r['conflict_of'],
      'created_at': r['created_at'],
      'updated_at': r['updated_at'],
      'rev': r['rev'],
      'tags': r['tags'],
    };

List<Map<String, Object?>> _views(List<Map<String, Object?>> rows) => [for (final r in rows) _view(r)];

Future<List<Map<String, Object?>>> _androidView(Device d) async => _views(await d.state());

void main() {
  final skip = _skipReason();
  // Captured here, before any setUp swaps in the test stub (a top-level final would be read too late).
  final realKdf = pbkdf2Sha256;

  setUpAll(() async {
    if (skip != null) return;
    final out = _tempRoot();
    _driver = p.join(out.path, 'driver.mjs');
    final esbuild = p.join(_desktop, 'node_modules', '.bin', 'esbuild');
    final r = await Process.run(esbuild, [
      p.join(_desktop, 'tests', 'interop', 'driver.ts'),
      '--bundle',
      '--platform=node',
      '--format=esm',
      '--packages=external',
      '--outfile=$_driver',
    ]);
    expect(r.exitCode, 0, reason: 'esbuild failed: ${r.stderr}');
  });

  setUp(() {
    if (skip == null) useSyncTestEnv();
  });

  tearDown(() async {
    if (skip == null) await cleanupDevices();
  });

  tearDownAll(() {
    for (final d in _roots) {
      d.deleteSync(recursive: true);
    }
    _roots.clear();
  });

  /// A fresh remote folder and desktop state folder, plus an Android device joined to the folder.
  Future<({String remote, Desk desk, Device android})> fixture() async {
    final root = _tempRoot().path;
    final remote = p.join(root, 'remote');
    final desk = Desk(p.join(root, 'desktop'), remote);
    final android = await makeDevice('android', MemoryRemote(), net: FolderTransport(remote));
    return (remote: remote, desk: desk, android: android);
  }

  group('Android <-> desktop through a shared folder', () {
    test('a. Android creates notes, desktop receives identical notes', skip: skip, () async {
      final f = await fixture();
      final tagged = await f.android.create(title: 'Tagged', body: 'with tags', tags: ['work', 'todo']);
      final pinned = await f.android.create(title: 'Pinned', body: 'stays on top');
      await f.android.save(pinned, pinned: true);
      await f.android.sync();

      await f.desk.sync();
      final desktop = _views(await f.desk.dump());
      final android = await _androidView(f.android);
      expect(desktop, android);
      expect(desktop.map((r) => r['id']).toSet(), {tagged, pinned});
      expect(desktop.firstWhere((r) => r['id'] == tagged)['tags'], ['todo', 'work']);
      expect(desktop.firstWhere((r) => r['id'] == pinned)['pinned'], 1);
    });

    test('b. desktop create and rename reach Android; the next rounds write nothing', skip: skip, () async {
      final f = await fixture();
      final note = await f.android.create(title: 'Alpha', body: 'shared');
      await f.android.sync();
      await f.desk.sync();

      final fromDesk = await f.desk.create(title: 'From desktop', body: 'new here', tags: ['desk']);
      await f.desk.edit(note, title: 'Alpha renamed');
      final d1 = await f.desk.sync();
      expect(d1['written'], greaterThan(0));
      await f.android.sync();

      final android = await _androidView(f.android);
      expect(android.firstWhere((r) => r['id'] == note)['title'], 'Alpha renamed');
      expect(android.firstWhere((r) => r['id'] == fromDesk)['title'], 'From desktop');
      expect(android.firstWhere((r) => r['id'] == fromDesk)['tags'], ['desk']);
      expect(_views(await f.desk.dump()), android);

      expect((await f.desk.sync())['written'], 0);
      expect((await f.android.sync()).written, 0);
    });

    test('c. concurrent body edits make the same winner and conflicted copy on both', skip: skip, () async {
      final f = await fixture();
      final note = await f.android.create(title: 'Shared', body: 'base');
      await f.android.sync();
      await f.desk.sync();

      await f.android.save(note, body: 'android edit');
      await f.desk.edit(note, body: 'desktop edit');
      await f.android.sync();
      await f.desk.sync();
      await f.android.sync();
      await f.desk.sync();

      final android = await _androidView(f.android);
      final desktop = _views(await f.desk.dump());
      expect(desktop, android);

      final original = android.firstWhere((r) => r['id'] == note);
      final copy = android.singleWhere((r) => r['conflict_of'] == note);
      expect(copy['title'], endsWith(' (conflicted copy)'));
      expect({original['body'], copy['body']}, {'android edit', 'desktop edit'});
      expect(android.length, 2);
    });

    test('d. desktop trash and purge reach Android', skip: skip, () async {
      final f = await fixture();
      final trashed = await f.android.create(title: 'To trash', body: 'x');
      final purged = await f.android.create(title: 'To purge', body: 'y');
      await f.android.sync();
      await f.desk.sync();

      await f.desk.trash(trashed);
      await f.desk.purge(purged);
      await f.desk.sync();
      await f.android.sync();

      final android = await _androidView(f.android);
      expect(android.map((r) => r['id']), [trashed]);
      expect(android.single['deleted_at'], isNotNull);
      expect(_views(await f.desk.dump()), android);
    });

    test('f. Android joins with stale copies of the desktop\'s notes: it adopts them, no conflicted copies', skip: skip, () async {
      final f = await fixture();
      final one = await f.desk.create(title: 'Desktop one', body: 'current text one', tags: ['desk']);
      final two = await f.desk.create(title: 'Desktop two', body: 'current text two');
      await f.desk.sync();

      // The phone's database from before it ever synced: the same ids, older text, fresh revs, no base.
      final old = DateTime.utc(2026, 3, 1);
      for (final (id, n) in [(one, 'one'), (two, 'two')]) {
        await f.android.db.insertNote(Note(id: id, title: 'Stale $n', content: 'old text $n', createdAt: old, updatedAt: old, tags: const []));
      }
      final only = await f.android.create(title: 'Phone only', body: 'never on the desktop');

      await f.android.sync();
      await f.desk.sync();
      await f.android.sync();
      await f.desk.sync();

      final android = await _androidView(f.android);
      final desktop = _views(await f.desk.dump());
      expect(desktop, android);
      expect(android.map((r) => r['id']).toSet(), {one, two, only});
      expect(android.where((r) => r['conflict_of'] != null), isEmpty);
      expect(android.firstWhere((r) => r['id'] == one)['body'], 'current text one');
      expect(android.firstWhere((r) => r['id'] == one)['tags'], ['desk']);
      expect(android.firstWhere((r) => r['id'] == two)['title'], 'Desktop two');
    });

    test('g. desktop joins with stale copies of Android\'s notes: it adopts them, no conflicted copies', skip: skip, () async {
      final f = await fixture();
      final one = await f.android.create(title: 'Phone one', body: 'current text one', tags: ['phone']);
      final two = await f.android.create(title: 'Phone two', body: 'current text two');
      await f.android.sync();

      // The desktop's database from before it ever synced: the same ids, older text, fresh revs, no base.
      final old = DateTime.utc(2026, 3, 1);
      for (final (id, n) in [(one, 'one'), (two, 'two')]) {
        await f.desk.seed(id, title: 'Stale $n', body: 'old text $n', updatedAt: old);
      }
      final only = await f.desk.create(title: 'Desktop only', body: 'never on the phone');

      await f.desk.sync();
      await f.android.sync();
      await f.desk.sync();
      await f.android.sync();

      final android = await _androidView(f.android);
      final desktop = _views(await f.desk.dump());
      expect(desktop, android);
      expect(android.map((r) => r['id']).toSet(), {one, two, only});
      expect(android.where((r) => r['conflict_of'] != null), isEmpty);
      expect(android.firstWhere((r) => r['id'] == one)['body'], 'current text one');
      expect(android.firstWhere((r) => r['id'] == one)['tags'], ['phone']);
      expect(android.firstWhere((r) => r['id'] == two)['title'], 'Phone two');
    });

    test('e. encrypted remote: Android joins with the passphrase and no plaintext reaches the folder', skip: skip, () async {
      const pass = 'correct horse battery';
      // The desktop creates the encrypted remote. Android joins it with the real KDF, since the stub the other
      // tests use would not derive the same key.
      pbkdf2Sha256 = realKdf;
      final root = _tempRoot().path;
      final remote = p.join(root, 'remote');
      final desk = Desk(p.join(root, 'desktop'), remote, passphrase: pass);
      await desk.create(title: 'Secret title', body: 'Secret body');
      await desk.sync();

      final android = await makeDevice('android-enc', MemoryRemote(), net: FolderTransport(remote), passphrase: pass);
      await android.sync();
      final rows = await _androidView(android);
      expect(rows.map((r) => r['title']), ['Secret title']);
      expect(rows.single['body'], 'Secret body');

      final plain = [utf8.encode('Secret title'), utf8.encode('Secret body')];
      var files = 0;
      await for (final e in Directory(remote).list(recursive: true)) {
        if (e is! File) continue;
        files++;
        final bytes = e.readAsBytesSync();
        for (final needle in plain) {
          expect(_contains(bytes, needle), isFalse, reason: 'plaintext found in ${e.path}');
        }
      }
      expect(files, greaterThan(1));
    });
  });
}

bool _contains(Uint8List hay, List<int> needle) {
  outer:
  for (var i = 0; i + needle.length <= hay.length; i++) {
    for (var j = 0; j < needle.length; j++) {
      if (hay[i + j] != needle[j]) continue outer;
    }
    return true;
  }
  return false;
}
