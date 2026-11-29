// Revs only move with synced fields; tag rename/delete bump every note that had the tag; trash like desktop.
import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/models/note.dart';
import 'package:cognotez/models/tag.dart';
import 'package:cognotez/services/database_service.dart';
import 'package:cognotez/services/notes_service.dart';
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

  Future<Map<String, Object?>> row(String id) async =>
      (await (await db.database).query('notes', where: 'id = ?', whereArgs: [id])).single;
  Future<String> rev(String id) async => (await row(id))['rev'] as String;
  Tag tag(String id, String name) => Tag(id: id, name: name, color: '#fff', createdAt: DateTime.utc(2025));

  group('revs on save', () {
    test('a new note gets a rev; a no-op save keeps rev and updated_at', () async {
      final n = mkNote('note-0001-aaaa', tags: ['t1']);
      await db.insertTag(tag('t1', 'work'));
      await db.insertNote(n);
      final first = await row(n.id);
      expect(first['rev'], isNotNull);

      final later = (await db.getNoteById(n.id))!.copyWith(updatedAt: DateTime.utc(2030));
      expect(await db.updateNote(later), 1);
      final second = await row(n.id);
      expect(second['rev'], first['rev']);
      expect(second['updated_at'], first['updated_at']);
    });

    test('each synced field bumps the rev, and revs only grow', () async {
      await db.insertTag(tag('t1', 'work'));
      await db.insertTag(tag('t2', 'home'));
      final n = mkNote('note-0002-aaaa', tags: ['t1']);
      await db.insertNote(n);
      var last = await rev(n.id);

      Future<void> changes(Note edited, String what) async {
        await db.updateNote(edited);
        final now = await rev(n.id);
        expect(now.compareTo(last), greaterThan(0), reason: what);
        last = now;
      }

      var cur = (await db.getNoteById(n.id))!;
      await changes(cur = cur.copyWith(title: 'new title'), 'title');
      await changes(cur = cur.copyWith(content: 'new body'), 'content');
      await changes(cur = cur.copyWith(tags: ['t1', 't2']), 'tag set');
      await changes(cur = cur.copyWith(isPinned: true), 'pinned');
      await changes(cur = cur.copyWith(archived: true), 'archived');
      await changes(cur = cur.copyWith(deletedAt: DateTime.utc(2025, 6)), 'deleted_at');
      await changes(cur = cur.copyWith(createdAt: DateTime.utc(2020)), 'created_at');
      await changes(
          Note(
              id: cur.id,
              title: cur.title,
              content: cur.content,
              createdAt: cur.createdAt,
              updatedAt: cur.updatedAt,
              tags: cur.tags,
              isPinned: true,
              archived: true,
              deletedAt: cur.deletedAt,
              conflictOf: 'note-0001-aaaa'),
          'conflict_of');
    });

    test('the same tags in another order are not a change; metadata is not a synced field', () async {
      await db.insertTag(tag('t1', 'a'));
      await db.insertTag(tag('t2', 'b'));
      final n = mkNote('note-0003-aaaa', tags: ['t1', 't2']);
      await db.insertNote(n);
      final r = await rev(n.id);
      await db.updateNote(n.copyWith(tags: ['t2', 't1'], metadata: {'x': 1}));
      expect(await rev(n.id), r);
    });

    test('updating a note that does not exist does nothing', () async {
      expect(await db.updateNote(mkNote('nope-nope-0001')), 0);
      expect(await db.getNoteById('nope-nope-0001'), isNull);
    });
  });

  group('tags', () {
    test('rename bumps every note that had the tag (trashed too) and nobody else', () async {
      await db.insertTag(tag('t1', 'work'));
      await db.insertTag(tag('t2', 'home'));
      await db.insertNote(mkNote('note-live-0001', tags: ['t1']));
      await db.insertNote(mkNote('note-trash-001', tags: ['t1', 't2']));
      await db.trashNote('note-trash-001');
      await db.insertNote(mkNote('note-other-001', tags: ['t2']));
      final before = {for (final id in ['note-live-0001', 'note-trash-001', 'note-other-001']) id: await rev(id)};
      final updated = await row('note-live-0001');

      await db.updateTag(tag('t1', 'job'));
      expect((await rev('note-live-0001')).compareTo(before['note-live-0001']!), greaterThan(0));
      expect((await rev('note-trash-001')).compareTo(before['note-trash-001']!), greaterThan(0));
      expect(await rev('note-other-001'), before['note-other-001']);
      expect((await row('note-live-0001'))['updated_at'], updated['updated_at']); // list order unchanged

      // changing only the colour is not a rename
      final r = await rev('note-live-0001');
      await db.updateTag(Tag(id: 't1', name: 'job', color: '#000', createdAt: DateTime.utc(2025)));
      expect(await rev('note-live-0001'), r);
    });

    test('delete bumps the notes, unlinks the tag, and tags may exist without notes', () async {
      await db.insertTag(tag('t1', 'work'));
      await db.insertTag(tag('t2', 'lonely'));
      await db.insertNote(mkNote('note-live-0001', tags: ['t1']));
      await db.insertNote(mkNote('note-trash-001', tags: ['t1']));
      await db.trashNote('note-trash-001');
      final a = await rev('note-live-0001');
      final b = await rev('note-trash-001');

      await db.deleteTag('t1');
      expect((await rev('note-live-0001')).compareTo(a), greaterThan(0));
      expect((await rev('note-trash-001')).compareTo(b), greaterThan(0));
      expect((await db.getNoteById('note-live-0001'))!.tags, isEmpty);
      expect((await db.getAllTags()).map((t) => t.id), ['t2']);
    });
  });

  group('trash', () {
    test('trash hides from lists and search, restore brings it back', () async {
      await db.insertNote(mkNote('note-0001-aaaa', title: 'findme'));
      await db.insertNote(mkNote('note-0002-aaaa', title: 'findme too'));
      final r = await rev('note-0001-aaaa');

      expect(await db.trashNote('note-0001-aaaa'), 1);
      expect((await rev('note-0001-aaaa')).compareTo(r), greaterThan(0));
      expect((await row('note-0001-aaaa'))['deleted_at'], isA<int>());
      expect((await db.getAllNotes()).map((n) => n.id), ['note-0002-aaaa']);
      expect((await db.searchNotes('findme')).map((n) => n.id), ['note-0002-aaaa']);
      final trashed = await db.getTrashedNotes();
      expect(trashed.map((n) => n.id), ['note-0001-aaaa']);
      expect(trashed.single.deletedAt, isNotNull);

      final trashedRev = await rev('note-0001-aaaa');
      expect(await db.trashNote('note-0001-aaaa'), 0); // already there: no new rev
      expect(await rev('note-0001-aaaa'), trashedRev);

      expect(await db.restoreNote('note-0001-aaaa'), 1);
      expect((await rev('note-0001-aaaa')).compareTo(trashedRev), greaterThan(0));
      expect((await row('note-0001-aaaa'))['deleted_at'], isNull);
      expect((await db.getAllNotes()).length, 2);
      expect(await db.getTrashedNotes(), isEmpty);
    });

    test('purge only works from the trash; a purged row exists only when the note had a sync base', () async {
      final raw = await db.database;
      await db.insertTag(tag('t1', 'work'));
      await db.insertMedia('ab' * 32, 'image/png', 3);
      for (final id in ['note-nobase-01', 'note-based-001']) {
        await db.insertNote(mkNote(id, tags: ['t1'], content: '![](cognotez-media://${'ab' * 32})'));
      }
      expect(await raw.query('note_media'), hasLength(2));
      await raw.insert('sync_state', {'id': 'note-based-001', 'base_rev': '1700000000001-0000-otherdevice1', 'base_hash': 'h'});

      await expectLater(db.purgeNote('note-nobase-01'), throwsStateError);
      await db.trashNote('note-nobase-01');
      await db.trashNote('note-based-001');

      await db.purgeNote('note-nobase-01');
      expect(await db.getNoteById('note-nobase-01'), isNull);
      expect(await raw.query('purged'), isEmpty);

      await db.purgeNote('note-based-001');
      expect(await db.getNoteById('note-based-001'), isNull);
      final purged = (await raw.query('purged')).single;
      expect(purged['id'], 'note-based-001');
      expect(purged['rev'], '1700000000001-0000-otherdevice1');
      expect(purged['purged_at'], isA<int>());

      expect(await raw.query('note_tags'), isEmpty);
      expect(await raw.query('note_media'), isEmpty);
      expect(await db.getAllTags(), hasLength(1)); // tags outlive their notes
    });

    test('empty trash purges every trashed note and leaves the rest', () async {
      final raw = await db.database;
      for (final id in ['note-0001-aaaa', 'note-0002-aaaa', 'note-0003-aaaa']) {
        await db.insertNote(mkNote(id));
      }
      await raw.insert('sync_state', {'id': 'note-0001-aaaa', 'base_rev': '1700000000001-0000-otherdevice1'});
      await db.trashNote('note-0001-aaaa');
      await db.trashNote('note-0002-aaaa');
      await db.emptyTrash();
      expect((await db.getAllNotes()).map((n) => n.id), ['note-0003-aaaa']);
      expect(await db.getTrashedNotes(), isEmpty);
      expect((await raw.query('purged')).map((r) => r['id']), ['note-0001-aaaa']);
    });
  });

  group('trash and conflicted copies in the UI service', () {
    test('trash count follows trash, restore and purge; keeping both clears conflict_of through a normal save', () async {
      final service = NotesService(DatabaseService(db));
      await db.insertNote(mkNote('note-0001-aaaa'));
      await db.insertNote(Note(
          id: 'note-0002-copy',
          title: 'copy',
          content: 'x',
          createdAt: DateTime.utc(2025),
          updatedAt: DateTime.utc(2025),
          conflictOf: 'note-0001-aaaa'));
      await service.loadNotes();
      expect(service.trashCount, 0);

      await service.deleteNote('note-0001-aaaa');
      expect(service.trashCount, 1);
      await service.restoreNote('note-0001-aaaa');
      expect(service.trashCount, 0);
      await service.deleteNote('note-0001-aaaa');
      await service.purgeNote('note-0001-aaaa');
      expect(service.trashCount, 0);

      final before = await rev('note-0002-copy');
      await service.keepConflictedCopy('note-0002-copy');
      expect((await row('note-0002-copy'))['conflict_of'], isNull);
      expect((await rev('note-0002-copy')).compareTo(before), greaterThan(0));
    });
  });

  group('media links', () {
    test('every save records the hashes the body references (known ones only)', () async {
      final raw = await db.database;
      await db.insertMedia('cd' * 32, 'image/png', 3);
      final n = mkNote('note-0001-aaaa', content: '![](cognotez-media://${'cd' * 32}) ![](cognotez-media://${'ef' * 32})');
      await db.insertNote(n);
      expect((await raw.query('note_media')).map((r) => r['hash']), ['cd' * 32]);

      await db.updateNote((await db.getNoteById(n.id))!.copyWith(content: 'no media now'));
      expect(await raw.query('note_media'), isEmpty);
    });
  });
}
