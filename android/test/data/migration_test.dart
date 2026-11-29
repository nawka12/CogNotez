// v5 -> v6: nothing is lost, bodies and revs and media are brought up to desktop v5 semantics.
import 'dart:convert';
import 'dart:io';

import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/hlc.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:sqflite_common_ffi/sqflite_ffi.dart';

import 'helpers.dart';

final fixture = jsonDecode(File('test/data/fixtures/locks.json').readAsStringSync()) as Map<String, dynamic>;

Future<Env> seeded() async {
  final env = Env();
  final png = pngBytes(1);
  env.media('aaa111.png', png);
  env.media('dup444.png', png); // same bytes under another id
  env.media('vid222.mp4', [0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 1, 2, 3]);
  env.media('abc123def456.png', pngBytes(9)); // referenced from inside the v4 locked note
  env.media('noext333', [1, 2, 3, 4, 5]);
  await createV5Db(env, (db) async {
    await v5Note(db, 'plain-note-0001',
        title: 'Plain',
        content: 'see ![a](cognotez-media://aaa111) and ![gone](cognotez-media://missing1) and <video src="cognotez-media://vid222"></video>',
        pinned: false);
    await v5Note(db, 'pinned-note-0002', title: 'Pinned', content: 'pinned body', pinned: true);
    await v5Note(db, 'v4locked-note-03',
        title: 'Locked v4',
        locked: true,
        encrypted: (fixture['v4'] as Map)['cipher'] as String,
        salt: '',
        iv: '');
    await v5Note(db, 'legacy-lock-note4',
        title: 'Locked legacy', locked: true, encrypted: 'bGVnYWN5LWNpcGhlcg==', salt: 'c2FsdHNhbHRzYWx0c2Fs', iv: 'aXZpdml2aXZpdml2aXY=');
    await v5Tag(db, 't1', 'work', notes: ['plain-note-0001', 'v4locked-note-03']);
    await v5Tag(db, 't2', 'ideas', notes: ['plain-note-0001']);
    await v5Tag(db, 't3', 'unused');
    await db.insert('settings', {'key': 'theme', 'value': 'dark'});
  });
  return env;
}

Future<List<Map<String, Object?>>> schemaOf(Database db) async => [
      for (final r in await db.rawQuery("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name"))
        {...r, 'sql': (r['sql'] as String?)?.replaceAll(RegExp(r'\s+'), ' ').trim()}
    ];

void main() {
  setUpAll(useHostSqlite);

  test('keeps every note, tag, lock and media file; makes a backup first', () async {
    final env = await seeded();
    final before = await openDatabase(env.dbPath, readOnly: true);
    final oldNotes = await before.query('notes', orderBy: 'id');
    await before.close();

    final db = await env.helper().database;

    // backup: the v5 file, untouched
    final bak = await openDatabase('${env.dbPath}.pre-v6.bak', readOnly: true);
    expect(await bak.getVersion(), 5);
    expect(await bak.query('notes', orderBy: 'id'), oldNotes);
    expect((await bak.rawQuery('PRAGMA table_info(notes)')).map((c) => c['name']), isNot(contains('rev')));
    await bak.close();

    expect(await db.getVersion(), 6);
    final notes = {for (final r in await db.query('notes')) r['id'] as String: r};
    expect(notes.length, 4);
    for (final old in oldNotes) {
      final now = notes[old['id']]!;
      for (final col in ['title', 'created_at', 'updated_at', 'is_pinned', 'is_password_protected', 'encrypted_content', 'encryption_salt', 'encryption_iv']) {
        expect(now[col], old[col], reason: '${old['id']}.$col');
      }
      expect(now['archived'], 0);
      expect(now['deleted_at'], isNull);
      expect(now['conflict_of'], isNull);
    }
    expect((await db.query('tags')).length, 3);
    expect((await db.query('note_tags')).length, 3);
    expect((await db.query('settings', where: "key = 'theme'")).single['value'], 'dark');

    // revs: fresh, unique, valid, from this device
    final deviceId = (await db.query('settings', where: "key = 'sys.device_id'")).single['value'] as String;
    expect(deviceId, matches(RegExp(r'^[a-z0-9]{16}$')));
    final revs = notes.values.map((r) => r['rev'] as String).toList();
    expect(revs.toSet().length, 4);
    for (final r in revs) {
      expect(revRe.hasMatch(r), isTrue);
      expect(parseRev(r)!.deviceId, deviceId);
    }

    // cipher_format: v4 envelope syncs, legacy format does not
    expect(notes['v4locked-note-03']!['cipher_format'], 'v4');
    expect(notes['legacy-lock-note4']!['cipher_format'], isNull);
    expect(notes['plain-note-0001']!['cipher_format'], isNull);
    expect(notes['pinned-note-0002']!['is_pinned'], 1);
    expect(notes['v4locked-note-03']!['content'], '');

    // media: hashed, stored as <sha><ext>, bodies rewritten, links recorded, old ids remembered
    final shaA = sha256hex(pngBytes(1));
    final shaB = sha256hex(pngBytes(9));
    final media = {for (final r in await db.query('media')) r['hash'] as String: r};
    expect(media.length, 4); // the duplicate collapsed
    expect(media[shaA], containsPair('mime', 'image/png'));
    expect(media[shaA], containsPair('bytes', pngBytes(1).length));
    expect(media[shaB], containsPair('mime', 'image/png'));
    expect(media.values.map((m) => m['mime']), containsAll(['video/mp4', 'application/octet-stream']));
    final shaV = media.keys.firstWhere((h) => media[h]!['mime'] == 'video/mp4');
    expect(File(p.join(env.mediaDir, '$shaA.png')).readAsBytesSync(), pngBytes(1));
    expect(File(p.join(env.mediaDir, '$shaV.mp4')).existsSync(), isTrue);
    expect(Directory(env.mediaDir).listSync().map((e) => p.basename(e.path)), isNot(contains('aaa111.png')));
    expect(Directory(env.mediaDir).listSync().length, 4);

    expect(notes['plain-note-0001']!['content'],
        'see ![a](cognotez-media://$shaA) and ![gone](cognotez-media://missing1) and <video src="cognotez-media://$shaV"></video>');
    expect(
        (await db.query('note_media')).map((r) => '${r['note_id']}/${r['hash']}').toSet(), {'plain-note-0001/$shaA', 'plain-note-0001/$shaV'});
    final idMap = jsonDecode((await db.query('settings', where: "key = 'media.id_map'")).single['value'] as String) as Map;
    expect(idMap, containsPair('aaa111', shaA));
    expect(idMap, containsPair('dup444', shaA));
    expect(idMap, containsPair('abc123def456', shaB));
    expect(idMap, containsPair('vid222', shaV));

    // the new tables exist and are empty
    for (final t in ['sync_state', 'purged', 'sync_names']) {
      expect(await db.query(t), isEmpty, reason: t);
    }
  });

  test('a fresh install has exactly the migrated schema', () async {
    final migrated = await seeded();
    final fresh = Env();
    final a = await migrated.helper().database;
    final b = await fresh.helper().database;
    expect(await schemaOf(b), await schemaOf(a));
    expect(await b.getVersion(), 6);
    expect(await b.query('notes'), isEmpty);
    // a fresh install has no old DB to back up
    expect(File('${fresh.dbPath}.pre-v6.bak').existsSync(), isFalse);
  });

  test('reopening keeps the device id and the clock stays ahead of every rev', () async {
    final env = await seeded();
    final first = env.helper();
    final id = await first.deviceId;
    final top = (await (await first.database).rawQuery('SELECT max(rev) AS r FROM notes')).single['r'] as String;
    await first.close();

    final second = env.helper(wall: () => 1000); // the wall clock went way back
    expect(await second.deviceId, id);
    expect((await second.hlc).now().compareTo(top), greaterThan(0));
    expect(File('${env.dbPath}.pre-v6.bak').existsSync(), isTrue);
  });

  test('an old id inside a locked body still resolves to its file', () async {
    final env = await seeded();
    final map = await env.helper().mediaIdMap();
    expect(map['abc123def456'], sha256hex(pngBytes(9)));
    expect(File(p.join(env.mediaDir, '${map['abc123def456']}.png')).existsSync(), isTrue);
  });

  test('empty media folder and empty DB migrate', () async {
    final env = Env();
    Directory(env.mediaDir).deleteSync();
    await createV5Db(env, (db) async {});
    final db = await env.helper().database;
    expect(await db.getVersion(), 6);
  });
}
