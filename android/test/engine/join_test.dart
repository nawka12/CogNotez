// The join rule (docs/v5/sync-v2.md §6/§7): a device whose local copies have no base on the remote (never synced, or
// the remote lost its uploads) adopts the remote head when its copy is not newer, instead of letting the stale copy win.
import 'package:cognotez/models/note.dart';
import 'package:cognotez/sync/format.dart';
import 'package:flutter_test/flutter_test.dart';

import 'harness.dart';

final _old = DateTime.utc(2026, 3, 1);
final _late = DateTime.utc(2026, 10, 1);
final _newer = DateTime.utc(2026, 11, 1);

/// The device's clock far ahead of the other's, so its revs win §8's "b has the greater rev".
final _ahead = defaultStart + 10 * 86400000;

/// A note with an explicit id and updatedAt, as a migrated database has it (fresh rev, no base).
Future<void> put(Device d, String id, String title, String body, DateTime at) =>
    d.db.insertNote(Note(id: id, title: title, content: body, createdAt: _old, updatedAt: at, tags: const []));

/// What the pre-join engine did: upload every dirty note as it is (parents from base, none here), mark it uploaded.
Future<List<String>> uploadAsIs(Device d) async {
  final names = <String>[];
  for (final o in await d.local.dirty(d.name)) {
    final name = objectName(o.id, o.rev, o.parents, false);
    await d.transport.create(name, serialize(o));
    await d.local.markUploaded(o);
    names.add(name);
  }
  return names;
}

Future<Map<String, Object?>> view(Device d, String id) async {
  final n = await d.note(id);
  return {'title': n.title, 'body': n.content};
}

void main() {
  setUpAll(useSyncTestEnv);
  tearDown(cleanupDevices);

  test('1. a stale device joins: the remote wins where it is newer, the local copy where it is newer, no stray copies', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('desktop', remote);
    final b = await makeDevice('phone', remote, start: _ahead);
    final ids = {for (final k in ['n1', 'n2', 'n3', 'n4', 'n5']) k: newNoteId()};
    for (final k in ['n1', 'n2', 'n3', 'n4']) {
      await put(a, ids[k]!, 'A $k', 'A body $k', _late);
      await put(b, ids[k]!, 'old $k', 'old body $k', k == 'n4' ? _newer : _old);
    }
    await put(b, ids['n5']!, 'B only', 'phone note', _old);

    await a.sync();
    await b.sync();
    await settle([a, b], remote);

    for (final d in [a, b]) {
      for (final k in ['n1', 'n2', 'n3']) {
        expect(await view(d, ids[k]!), {'title': 'A $k', 'body': 'A body $k'});
      }
      expect(await view(d, ids['n4']!), {'title': 'old n4', 'body': 'old body n4'}); // the phone's copy is newer
      expect(await view(d, ids['n5']!), {'title': 'B only', 'body': 'phone note'});
      // §8 with unknown base: the greater rev (the phone's) keeps the note, the desktop's older text is the one copy.
      final copies = [for (final n in await d.state()) if (n['conflict_of'] != null) n];
      expect([for (final c in copies) c['conflict_of']], [ids['n4']]);
      expect(copies.single['body'], 'A body n4');
    }
    await expectSameState(a, b);
  });

  test('2. the remote lost the phone\'s uploads: the phone adopts the desktop\'s notes again, nothing resurrects stale text', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('desktop', remote);
    final b = await makeDevice('phone', remote, start: _ahead);
    final ids = [for (var i = 0; i < 3; i++) newNoteId()];
    final only = newNoteId();
    for (final (i, id) in ids.indexed) {
      await put(a, id, 'A $i', 'A body $i', _late);
      await put(b, id, 'old $i', 'old body $i', _old);
    }
    await put(b, only, 'B only', 'phone note', _old);
    await a.sync();
    final desktopObjects = remote.files.keys.toSet();
    final desktopBefore = await a.state();

    // The incident: the phone uploads everything as roots, then a round merges and applies (stale text wins).
    await uploadAsIs(b);
    await b.sync();
    expect((await b.note(ids[0])).content, 'old body 0');
    // ...and someone moves everything the phone wrote to the trash.
    for (final name in remote.files.keys.toList()) {
      if (!desktopObjects.contains(name)) await b.transport.remove(name);
    }
    expect(remote.files.keys.toSet(), desktopObjects);
    final localCopies = {for (final n in await copies(b)) n['id']};
    expect(localCopies, hasLength(3)); // the desktop's text, set aside by the phone's own merge

    await b.sync();
    for (final (i, id) in ids.indexed) {
      expect(await view(b, id), {'title': 'A $i', 'body': 'A body $i'});
    }
    await settle([a, b], remote);
    // Every note of the desktop is as it was. The phone's own copies go up again (their ids are not on the remote);
    // adopting makes no new ones.
    for (final n in desktopBefore) {
      expect(await view(a, n['id'] as String), {'title': n['title'], 'body': n['body']});
    }
    for (final d in [a, b]) {
      expect({for (final n in await copies(d)) n['id']}, localCopies);
      expect(await view(d, only), {'title': 'B only', 'body': 'phone note'});
    }
    await expectSameState(a, b);
  });

  test('2b. only the roots were uploaded and then lost: clean notes with a vanished base adopt too, a phone-only note goes up again',
      () async {
    final remote = MemoryRemote();
    final a = await makeDevice('desktop', remote);
    final b = await makeDevice('phone', remote, start: _ahead);
    final shared = newNoteId();
    final only = newNoteId();
    await put(a, shared, 'A title', 'A body', _late);
    await put(b, shared, 'old title', 'old body', _old);
    await put(b, only, 'B only', 'phone note', _old);
    await a.sync();
    final desktopObjects = remote.files.keys.toSet();
    for (final name in await uploadAsIs(b)) {
      await b.transport.remove(name);
    }
    expect(remote.files.keys.toSet(), desktopObjects);
    expect((await b.row(shared))!['rev'], isNotNull);

    await b.sync();
    expect(await view(b, shared), {'title': 'A title', 'body': 'A body'});
    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect(await view(d, shared), {'title': 'A title', 'body': 'A body'});
      expect(await view(d, only), {'title': 'B only', 'body': 'phone note'});
      expect(await copies(d), isEmpty);
    }
  });

  test('3. a remote tombstone against a stale local copy: older is deleted, newer comes back', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('desktop', remote);
    final b = await makeDevice('phone', remote, start: _ahead);
    final gone = newNoteId();
    final back = newNoteId();
    for (final id in [gone, back]) {
      await put(a, id, 'A $id', 'A body', _late);
    }
    await a.sync();
    for (final id in [gone, back]) {
      await a.trash(id);
      await a.purge(id);
    }
    await a.sync();

    await put(b, gone, 'stale', 'older than the deletion', _old);
    await put(b, back, 'edited', 'newer than the deletion', DateTime.utc(2027, 1, 1));
    await b.sync();
    expect(await b.db.getNoteById(gone), isNull);
    expect((await b.note(back)).content, 'newer than the deletion');
    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect(await d.db.getNoteById(gone), isNull);
      expect(await view(d, back), {'title': 'edited', 'body': 'newer than the deletion'});
      expect(await copies(d), isEmpty);
    }
  });

  test('4. typing during the round wins over adoption', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('desktop', remote);
    final b = await makeDevice('phone', remote, start: _ahead);
    final id = newNoteId();
    await put(a, id, 'A title', 'A body', _late);
    await put(b, id, 'old title', 'old body', _old);
    await a.sync();

    b.hooks.before = (op, name) async {
      if (op == MemoryOp.list) await b.save(id, body: 'typed during the round');
    };
    final r = await b.sync();
    b.hooks.before = null;
    expect(r.changed, isNot(contains(id)));
    expect((await b.note(id)).content, 'typed during the round');

    await settle([a, b], remote);
    for (final d in [a, b]) {
      expect(await bodies(d), ['A body', 'typed during the round']); // the desktop's text survives as a conflicted copy
      expect((await d.note(id)).content, 'typed during the round');
    }
    await expectSameState(a, b);
  });
}

Future<List<Map<String, Object?>>> copies(Device d) async => [for (final n in await d.state()) if (n['conflict_of'] != null) n];
Future<List<String>> bodies(Device d) async => [for (final n in await d.state()) n['body'] as String]..sort();
Future<void> expectSameState(Device a, Device b) async => expect(await b.state(), equals(await a.state()));
