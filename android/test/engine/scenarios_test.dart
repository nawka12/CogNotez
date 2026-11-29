// Multi-device scenarios over a shared in-memory remote (port of desktop-v5/tests/sync-scenarios.test.ts).
// Each one pins a v4 data-loss case (audit §2, §3.2).
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/models/note.dart';
import 'package:cognotez/services/encryption_service.dart';
import 'package:cognotez/sync/crypto.dart';
import 'package:cognotez/sync/engine.dart';
import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/notecrypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;

import 'harness.dart';

final png = Uint8List.fromList([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, //
  0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00
]);

Matcher throwsMsg(String m) => throwsA(predicate((e) => e.toString().contains(m), 'throws "$m"'));

Future<({MemoryRemote remote, Device a, Device b})> pair({String? passphrase}) async {
  final remote = MemoryRemote();
  final a = await makeDevice('alpha', remote, passphrase: passphrase);
  final b = await makeDevice('bravo', remote, passphrase: passphrase);
  return (remote: remote, a: a, b: b);
}

/// A note created on [a] and synced to [b].
Future<String> shared(Device a, Device b, MemoryRemote remote,
    {String title = 'Shared', String body = 'base body', List<String> tags = const ['t1']}) async {
  final id = await a.create(title: title, body: body, tags: tags);
  await settle([a, b], remote);
  expect((await b.note(id)).content, body);
  return id;
}

Future<List<String>> bodies(Device d) async => [for (final n in await d.state()) n['body'] as String]..sort();
Future<List<Map<String, Object?>>> copies(Device d) async => [for (final n in await d.state()) if (n['conflict_of'] != null) n];
String remoteText(MemoryRemote r) => r.files.values.map(latin1.decode).join('\n');
Future<void> expectSame(Device a, Device b) async => expect(await b.state(), equals(await a.state()));
Future<void> expectGone(Device d, String id) async => expect(await d.db.getNoteById(id), isNull);

/// What the editor does: lock = seal the body, hand the note over with the password.
Future<void> lockNote(Device d, String id, String password) async {
  final n = await d.note(id);
  final r = await EncryptionService.encrypt(n.content, password, noteId: id);
  await d.db.updateNote(
      n.copyWith(isPasswordProtected: true, encryptedContent: r['encrypted_content'], encryptionSalt: '', encryptionIv: ''),
      password: password);
}

Future<String> unlock(Device d, String id, String password) async {
  final n = await d.note(id);
  return EncryptionService.decryptNote(id: id, encrypted: n.encryptedContent!, password: password);
}

void main() {
  setUpAll(useSyncTestEnv);
  tearDown(cleanupDevices);

  test('1. an edit made during a sync round survives (C4)', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await b.save(id, body: 'edited on B');
    await b.sync();

    // A's round: the upload step is done; the user types before the remote head is applied.
    a.hooks.before = (op, name) async {
      if (op == MemoryOp.list) await a.save(id, body: 'typed on A during sync');
    };
    final r = await a.sync();
    a.hooks.before = null;
    expect(r.changed, isNot(contains(id)));
    expect((await a.note(id)).content, 'typed on A during sync');

    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect(await bodies(d), ['edited on B', 'typed on A during sync']);
    }
    await expectSame(a, b);
  });

  test('2. a download failure mid-round overwrites nothing (C2)', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await b.save(id, body: 'B version');
    await b.sync();
    final before = {for (final e in remote.files.entries) e.key: base64.encode(e.value)};
    final local = await a.state();

    a.hooks.before = (op, name) async {
      if (op == MemoryOp.read && name.startsWith('objects/')) throw Exception('HTTP 503');
    };
    await expectLater(a.sync(), throwsMsg('HTTP 503'));
    a.hooks.before = null;

    expect(await a.state(), equals(local));
    for (final e in before.entries) {
      expect(base64.encode(remote.files[e.key]!), e.value);
    }
    expect(remote.files.length, before.length);
    // And the next round recovers normally.
    await a.sync();
    expect((await a.note(id)).content, 'B version');
  });

  test('3. concurrent offline body edits give the same conflicted copy on both devices (C3)', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.save(id, body: 'offline on A');
    await b.save(id, body: 'offline on B');
    // B uploads; A uploads, merges and applies the merge in the same round; B picks it up in one more.
    await b.sync();
    await a.sync();
    await b.sync();
    await expectSame(a, b);
    expect(await settle([a, b], remote), 1);

    final ca = await copies(a);
    expect(ca, hasLength(1));
    expect(ca, equals(await copies(b)));
    expect(ca[0]['conflict_of'], id);
    expect(ca[0]['title'], 'Shared (conflicted copy)');
    expect(await bodies(a), ['offline on A', 'offline on B']);
    await expectSame(a, b);
    expect((await a.note(ca[0]['id'] as String)).conflictOf, id);
  });

  test('4. a remote title edit and a local tag edit merge without a copy', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.save(id, title: 'New title');
    await b.save(id, tags: ['t1', 'added']);
    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect((await d.note(id)).title, 'New title');
      expect(await d.tagNames(id), ['added', 't1']);
      expect(await copies(d), isEmpty);
    }
    await expectSame(a, b);
  });

  test('5a. delete on A while B edits: the edit wins and the note comes back', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.trash(id);
    await a.purge(id);
    await b.save(id, body: 'B kept writing');
    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect((await d.note(id)).content, 'B kept writing');
      expect(await copies(d), isEmpty);
    }
    await expectSame(a, b);
  });

  test('5c. delete on A while B saves the same content again: the delete wins (an unchanged side)', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.trash(id);
    await settle([a, b], remote);
    await a.purge(id);
    // A new rev with the same canonical content (an unchanged save keeps the rev, so change it and change it back).
    await b.save(id, body: 'something else');
    await b.save(id, body: 'base body');
    await settle([a, b], remote);
    for (final d in [a, b]) {
      await expectGone(d, id);
    }
  });

  test('5d. concurrent metadata-only edits (pin on A, trash on B) merge without a copy', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.save(id, pinned: true);
    await b.trash(id);
    await settle([a, b], remote);
    for (final d in [a, b]) {
      final n = await d.note(id);
      expect(n.isPinned, isTrue);
      expect(n.content, 'base body');
      expect(n.deletedAt, isNotNull);
      expect(await copies(d), isEmpty);
    }
    await expectSame(a, b);
  });

  test('5b. delete on A with no other edit: deleted everywhere', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.trash(id);
    await settle([a, b], remote);
    await a.purge(id);
    await settle([a, b], remote);
    for (final d in [a, b]) {
      await expectGone(d, id);
    }
    // And it stays deleted on later rounds.
    await settle([a, b], remote);
    await expectGone(b, id);
  });

  test('6. trash and restore sync', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote);
    await a.trash(id);
    await settle([a, b], remote);
    expect((await b.note(id)).deletedAt, isNotNull);
    expect([for (final n in await b.db.getTrashedNotes()) n.id], [id]);
    await b.restore(id);
    await settle([a, b], remote);
    expect((await a.note(id)).deletedAt, isNull);
  });

  test('7. a locked note syncs as ciphertext; a remote re-key replaces the local copy', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote, title: 'Diary', body: 'zebracorn secret', tags: []);
    await lockNote(a, id, 'first password');
    await settle([a, b], remote);
    // The pre-lock plaintext revision stays in remote history (no GC yet); text written after locking never appears.
    await a.db.updateNote((await a.note(id)).copyWith(content: 'quokkaflux after lock'), password: 'first password');
    await settle([a, b], remote);
    expect(remoteText(remote), isNot(contains('quokkaflux')));

    final nb = await b.note(id);
    expect(nb.isPasswordProtected, isTrue);
    expect(nb.content, '');
    expect(nb.cipherFormat, 'v5');
    expect(await unlock(b, id, 'first password'), 'quokkaflux after lock');

    // Android keeps no unlocked-key cache, so "the local copy gets locked again" is: the stored envelope is replaced.
    final before = (await b.note(id)).encryptedContent;
    final resealed = await EncryptionService.encrypt('quokkaflux after lock', 'second password', noteId: id);
    await a.db.updateNote(
        (await a.note(id)).copyWith(encryptedContent: resealed['encrypted_content'], encryptionSalt: '', encryptionIv: ''));
    await settle([a, b], remote);
    expect((await b.note(id)).encryptedContent, isNot(before));
    await expectLater(unlock(b, id, 'first password'), throwsA(isA<WrongPasswordException>()));
    expect(await unlock(b, id, 'second password'), 'quokkaflux after lock');
  });

  test('7b. a conflicted copy of a locked note can still be unlocked, and kept', () async {
    final (:remote, :a, :b) = await pair();
    final id = await shared(a, b, remote, title: 'Vault', body: 'v0', tags: []);
    await lockNote(a, id, 'shared password');
    await settle([a, b], remote);
    await a.db.updateNote((await a.note(id)).copyWith(content: 'secret from A'), password: 'shared password');
    await b.db.updateNote((await b.note(id)).copyWith(content: 'secret from B'), password: 'shared password');
    await settle([a, b], remote);
    final copy = (await copies(a)).single;
    final copyId = copy['id'] as String;
    expect(copy['locked'], 1);
    // A copy keeps the AAD of the note it was split from (§8).
    Future<String> openCopy(Device d) async {
      final n = await d.note(copyId);
      return openWithPassword(Uint8List.fromList(utf8.encode(n.encryptedContent!)), n.cipherFormat, [copyId, id], 'shared password');
    }

    final texts = [await unlock(a, id, 'shared password'), await openCopy(a)];
    expect(texts..sort(), ['secret from A', 'secret from B']);

    // "Keep both" re-seals the copy under its own id, so it still opens after the link is gone.
    final plain = await openCopy(a);
    final sealed = await sealV5(copyId, plain, 'shared password');
    final n = await a.note(copyId);
    await a.db.updateNote(Note(
        id: copyId,
        title: n.title,
        content: '',
        createdAt: n.createdAt,
        updatedAt: n.updatedAt,
        tags: n.tags,
        isPasswordProtected: true,
        encryptedContent: utf8.decode(sealed),
        encryptionSalt: '',
        encryptionIv: '',
        conflictOf: null));
    expect((await a.note(copyId)).conflictOf, isNull);
    expect(await unlock(a, copyId, 'shared password'), startsWith('secret from'));
    await settle([a, b], remote);
    expect(await copies(b), isEmpty);
    expect(await unlock(b, copyId, 'shared password'), startsWith('secret from'));
  });

  test('8. media referenced by a note syncs, and is never deleted (C5)', () async {
    final (:remote, :a, :b) = await pair();
    final hash = await a.importBytes(png, 'image/png');
    final id = await a.create(title: 'Pic', body: 'look ![](cognotez-media://$hash)');
    await settle([a, b], remote);
    expect(remote.files.containsKey('media/m.$hash'), isTrue);
    expect(File(p.join(b.mediaDir, '$hash.png')).existsSync(), isTrue);
    expect((await (await b.db.database).rawQuery('SELECT mime FROM media WHERE hash = ?', [hash])), [
      {'mime': 'image/png'}
    ]);
    expect((await (await b.db.database).rawQuery('SELECT hash FROM note_media WHERE note_id = ?', [id])), [
      {'hash': hash}
    ]);

    await a.save(id, body: 'no picture any more');
    await a.trash(id);
    await a.purge(id);
    await settle([a, b], remote);
    await expectGone(b, id);
    expect(remote.files.containsKey('media/m.$hash'), isTrue);
    expect(File(p.join(a.mediaDir, '$hash.png')).existsSync(), isTrue);
    expect(File(p.join(b.mediaDir, '$hash.png')).existsSync(), isTrue);
  });

  test('9. an encrypted remote: no key means no plaintext upload; after unlock it syncs', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('alpha', remote, passphrase: 'correct horse');
    final hash = await a.importBytes(png, 'image/png');
    final id = await a.create(title: 'Wombatique title', body: 'narwhalesque body ![](cognotez-media://$hash)', tags: ['ocelotic']);
    await a.sync();

    final b = await makeDevice('bravo', remote); // joins without the passphrase
    await b.create(title: 'B local', body: 'axolotlish plaintext');
    expect(b.dek, isNull);
    await expectLater(b.sync(), throwsMsg(needsPassphrase));
    for (final name in remote.files.keys) {
      expect(name == 'meta.json' || name.endsWith('.bin'), isTrue, reason: name);
    }

    final enc = parseMeta(remote.files['meta.json']!).enc!;
    await expectLater(unwrapDek('wrong horse', enc), throwsMsg('wrong passphrase'));
    b.dek = await unwrapDek('correct horse', enc);
    await settle([a, b], remote);
    expect((await b.note(id)).title, 'Wombatique title');
    expect([for (final n in await a.db.getAllNotes()) n.title], contains('B local'));
    final text = remoteText(remote);
    for (final word in ['Wombatique', 'narwhalesque', 'ocelotic', 'axolotlish', 'PNG']) {
      expect(text, isNot(contains(word)));
    }
    for (final name in remote.files.keys) {
      expect(name == 'meta.json' || name.endsWith('.bin'), isTrue, reason: name);
    }
    expect(File(p.join(b.mediaDir, '$hash.png')).existsSync(), isTrue);
  });

  test('10. meta.json vanishing after a sync is an error, never a re-bootstrap', () async {
    final (:remote, :a, :b) = await pair();
    await shared(a, b, remote);
    remote.files.remove('meta.json');
    await a.create(title: 'after');
    await expectLater(a.sync(), throwsMsg(gone));
    await expectLater(openRemote(a.transport, known: a.remoteId, deviceId: a.local.deviceId), throwsMsg(gone));
    expect(remote.files.containsKey('meta.json'), isFalse);
    // A replaced remote (different meta) is refused the same way.
    remote.files['meta.json'] = Uint8List.fromList(utf8.encode(jsonEncode({'format': 2, 'created': 1, 'createdBy': 'someoneelse', 'enc': null})));
    await expectLater(b.sync(), throwsMsg(gone));
  });

  test('11. two devices merging the same divergence write identical files; a third round writes nothing', () async {
    final remote = MemoryRemote();
    final names = ['alpha', 'bravo', 'charlie', 'delta'];
    final devs = [for (final (i, n) in names.indexed) await makeDevice(n, remote, start: defaultStart + i)];
    final [a, b, c, d] = devs;
    final id = await shared(a, b, remote);
    await settle(devs, remote);
    await a.save(id, body: 'A side', title: 'A title');
    await b.save(id, body: 'B side', tags: ['t1', 'b']);
    // Both upload, but neither gets to merge (their rounds fail right after the upload).
    for (final x in [a, b]) {
      x.hooks.before = (op, name) async {
        if (op == MemoryOp.list) throw Exception('offline');
      };
      await expectLater(x.sync(), throwsMsg('offline'));
      x.hooks.before = null;
    }
    // C and D see the same two heads and merge at the same time.
    final attempts = <String, List<({String name, CreateResult result})>>{'charlie': [], 'delta': []};
    Completer<void>? waiting;
    for (final x in [c, d]) {
      var first = true;
      x.hooks.before = (op, name) async {
        if (op != MemoryOp.create || !first) return;
        first = false;
        if (waiting != null) {
          waiting!.complete();
          return;
        }
        waiting = Completer<void>();
        await waiting!.future;
      };
      x.hooks.created = (name, result) => attempts[x.name]!.add((name: name, result: result));
    }
    await Future.wait([c.sync(), d.sync()]);
    List<String> namesOf(String k) => [for (final x in attempts[k]!) x.name];
    expect(namesOf('charlie'), namesOf('delta'));
    expect(namesOf('charlie'), hasLength(2)); // the conflicted copy, then the merge
    expect([for (final k in attempts.keys) for (final x in attempts[k]!) x.result.name]..sort(), ['created', 'created', 'exists', 'exists']);
    expect(await c.state(), equals(await d.state()));

    await settle(devs, remote);
    final writes = remote.writes;
    for (final x in devs) {
      await x.sync();
    }
    expect(remote.writes, writes);
    for (final x in [b, c, d]) {
      await expectSame(a, x);
    }
  });

  test('12. a bootstrap race resolves to the single winner meta', () async {
    final remote = MemoryRemote();
    Completer<void>? release;
    Future<void> gate(MemoryOp op, String name) async {
      if (op != MemoryOp.create || name != 'meta.json') return;
      if (release != null) return release!.complete();
      release = Completer<void>();
      await release!.future;
    }

    final x = MemoryTransport(remote, MemoryHooks()..before = gate);
    final y = MemoryTransport(remote, MemoryHooks()..before = gate);
    final (rx, ry) = await (
      openRemote(x, deviceId: 'devicexxxx', passphrase: 'passphrase x', rand: detRand, iter: 100000),
      openRemote(y, deviceId: 'deviceyyyy', passphrase: 'passphrase y', rand: detRand, iter: 100000)
    ).wait;
    expect([rx.created, ry.created]..sort((p, q) => p == q ? 0 : (p ? 1 : -1)), [false, true]);
    expect(rx.meta.toJson(), ry.meta.toJson());
    expect((rx.created ? ry : rx).dek, isNull); // must unlock with the winner's passphrase
    expect(remote.files.keys.toList(), ['meta.json']);
  });

  test('13. both devices join a fresh remote holding the same notes: unknown base, identical content needs no copy', () async {
    final (:remote, :a, :b) = await pair();
    final same = await shared(a, b, remote);
    final differs = await a.create(title: 'Diverges', body: 'v1');
    await settle([a, b], remote);
    await a.save(differs, body: 'A only'); // never uploaded to the old remote
    // B's copy must be the newer one: a device joining with an older copy adopts the remote's (join rule), no copy.
    for (var i = 0; (await b.note(differs)).updatedAt.isBefore((await a.note(differs)).updatedAt); i++) {
      await b.save(differs, body: 'B scratch $i');
    }
    await b.save(differs, body: 'B only');

    final fresh = MemoryRemote();
    Future<Future<void> Function()> join(Device d) async {
      final t = MemoryTransport(fresh);
      final opened = await openRemote(t, deviceId: d.local.deviceId);
      await d.local.resetForNewRemote();
      final id = RemoteId(opened.meta.created, opened.meta.createdBy);
      return () async {
        await d.sync(over: t, remote: id);
      };
    }

    final sa = await join(a);
    final sb = await join(b);
    for (var i = 0; i < 4; i++) {
      await sa();
      await sb();
    }
    await expectSame(a, b);
    expect((await a.note(same)).content, 'base body');
    expect([for (final n in await copies(a)) n['conflict_of']], [differs]); // two root revisions, different bodies
    expect([for (final x in await bodies(a)) if (x == 'A only' || x == 'B only') x]..sort(), ['A only', 'B only']);
  });

  test('14. a duplicate-name race on a non-atomic remote: every device applies the file readers see', () async {
    final remote = MemoryRemote()..atomicCreate = false; // Drive: check-then-upload, two creators can both get 'created'
    final a = await makeDevice('alpha', remote);
    final b = await makeDevice('bravo', remote, start: defaultStart + 1);
    final d = await makeDevice('delta', remote, start: defaultStart + 2);
    final id = await shared(a, b, remote);
    await settle([a, b, d], remote);
    final old = remote.files.keys.toSet();
    await a.save(id, body: 'A body');
    await b.save(id, pinned: true);
    for (final x in [a, b]) {
      x.hooks.before = (op, name) async {
        if (op == MemoryOp.list) throw Exception('offline');
      };
      await expectLater(x.sync(), throwsMsg('offline'));
      x.hooks.before = null;
    }

    // C joins while the old revisions aren't listed yet, so it merges A's and B's heads with an unknown base (a copy,
    // different content); D sees the base and merges without one. D's file lands first; C's create is a duplicate.
    final c = await makeDevice('charlie', remote, start: defaultStart + 3);
    c.transport.filterList = (r) => ListResult(
        added: [for (final e in r.added) if (!old.contains(e.name)) e], removed: r.removed, cursor: r.cursor, full: r.full);
    // And Drive search lag: C's first read of a file it just created finds nothing.
    final mine = <String>{};
    final lagged = <String>{};
    c.hooks.created = (name, _) => mine.add(name);
    c.transport.filterRead = (name, bytes) => mine.contains(name) && lagged.add(name) ? null : bytes;
    final gate = Completer<void>();
    c.hooks.before = (op, name) async {
      if (op == MemoryOp.create) await gate.future;
    };
    final cRound = c.sync();
    await d.sync();
    gate.complete();
    await cRound;
    c.hooks.before = null;
    c.transport.filterList = null;

    expect(remote.duplicates, greaterThan(0));
    expect(lagged, isNotEmpty);
    await expectGone(c, id); // the read-back found nothing: skipped, not guessed
    await c.sync();
    final nc = await c.note(id);
    expect(nc.content, 'A body'); // D's file, not C's own merge
    expect(nc.isPinned, isTrue);
    Map<String, Object?> mineOf(List<Map<String, Object?>> s) => s.firstWhere((n) => n['id'] == id);
    expect(mineOf(await c.state()), equals(mineOf(await d.state())));

    await settle([a, b, c, d], remote);
    for (final x in [b, c, d]) {
      await expectSame(a, x);
    }
    expect(await bodies(a), contains('A body'));
  });

  test('15. a device whose clock is years ahead: other clocks stay near their wall clock, and nothing is lost', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('alpha', remote);
    final x = await makeDevice('future', remote, start: DateTime.utc(2036).millisecondsSinceEpoch);
    final id = await shared(a, x, remote);
    await x.save(id, body: 'from the future');
    await a.save(id, body: 'from now');
    await settle([a, x], remote);
    expect(await bodies(a), ['from now', 'from the future']);
    await expectSame(a, x);
    // A's new revs sort below X's, which is fine; A's clock was not dragged ten years ahead.
    final n = await a.create(title: 'after');
    expect(revMs((await a.row(n))!['rev'] as String), lessThan(DateTime.utc(2026, 10, 15).millisecondsSinceEpoch));
    await a.save(id, body: 'edited after the merge');
    await settle([a, x], remote);
    expect((await x.note(id)).content, 'edited after the merge'); // a later edit still wins, whatever its rev
    await expectSame(a, x);
  });

  test('humanError passes transport messages through and prefixes unexpected ones', () {
    expect(humanError(SyncError('Google sign-in expired. Reconnect in Settings.')), 'Google sign-in expired. Reconnect in Settings.');
    expect(humanError(const FileSystemException('x', '', OSError('No space left on device', 28))), 'The sync location is out of space.');
    expect(humanError(const FileSystemException('x', '', OSError('Permission denied', 13))), 'CogNotez is not allowed to write to the sync folder.');
    expect(humanError(const FileSystemException('x', '', OSError('No such file', 2))), 'The sync folder is not reachable.');
    expect(humanError(Exception('boom')), 'Sync failed: boom');
  });
}
