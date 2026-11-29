// An editor save is a patch: it writes only what the editor changed, on top of the row as it is now, so a change
// that sync applied while the note was open (pin, tag, title) survives a save made from the stale copy.
import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/models/note.dart';
import 'package:cognotez/models/tag.dart';
import 'package:flutter_test/flutter_test.dart';

import 'helpers.dart';

void main() {
  setUpAll(useHostSqlite);

  late DatabaseHelper db;
  var clock = 1700000000000;
  setUp(() {
    clock = 1700000000000;
    db = Env().helper(wall: () => clock += 1000);
  });

  Tag tag(String id, String name) => Tag(id: id, name: name, color: '#fff', createdAt: DateTime.utc(2025));
  Future<Note> get(String id) async => (await db.getNoteById(id))!;

  /// A note with tags work/home, opened in an "editor" (the stale copy), then changed by "sync".
  Future<Note> openAndSync(String id, Future<void> Function(Note cur) remote) async {
    await db.insertTag(tag('t1', 'work'));
    await db.insertTag(tag('t2', 'home'));
    await db.insertTag(tag('t3', 'play'));
    await db.insertNote(mkNote(id, title: 'old title', content: 'old body', tags: ['t1']));
    final loaded = await get(id);
    await remote(loaded);
    return loaded;
  }

  test('a body save from a stale copy keeps a remote pin, tag and title change', () async {
    const id = 'note-0001-aaaa';
    final loaded = await openAndSync(id, (cur) => db.updateNote(cur.copyWith(title: 'remote title', isPinned: true, tags: ['t1', 't2'])));

    await db.patchNote(loaded, loaded.copyWith(content: 'my new body', updatedAt: DateTime.utc(2026)));

    final now = await get(id);
    expect(now.content, 'my new body');
    expect(now.title, 'remote title');
    expect(now.isPinned, isTrue);
    expect(now.tags.toSet(), {'t1', 't2'});
  });

  test('the old whole-note save would have lost them (what the patch prevents)', () async {
    const id = 'note-0002-aaaa';
    final loaded = await openAndSync(id, (cur) => db.updateNote(cur.copyWith(title: 'remote title', isPinned: true)));
    await db.updateNote(loaded.copyWith(content: 'my new body'));
    final now = await get(id);
    expect(now.title, 'old title');
    expect(now.isPinned, isFalse);
  });

  test('where both changed the same field the edit wins; tags merge', () async {
    const id = 'note-0003-aaaa';
    final loaded = await openAndSync(id, (cur) => db.updateNote(cur.copyWith(title: 'remote title', tags: ['t1', 't2'])));

    // The editor retitles, adds t3 and removes t1.
    await db.patchNote(loaded, loaded.copyWith(title: 'my title', tags: ['t3']));

    final now = await get(id);
    expect(now.title, 'my title');
    expect(now.content, 'old body');
    expect(now.tags.toSet(), {'t2', 't3'}); // remote's t2 kept, own t3 added, own removal of t1 applied
  });

  test('a save that changes nothing leaves the rev alone', () async {
    const id = 'note-0004-aaaa';
    final loaded = await openAndSync(id, (cur) async {});
    final rev = (await get(id)).rev;
    await db.patchNote(loaded, loaded.copyWith(updatedAt: DateTime.utc(2030)));
    expect((await get(id)).rev, rev);
  });

  test('a note that was removed meanwhile is created again from the edit', () async {
    const id = 'note-0005-aaaa';
    final loaded = await openAndSync(id, (cur) async {
      await db.trashNote(cur.id);
      await db.purgeNote(cur.id);
    });
    expect(await db.getNoteById(id), isNull);
    await db.patchNote(loaded, loaded.copyWith(content: 'kept'));
    expect((await get(id)).content, 'kept');
  });
}
