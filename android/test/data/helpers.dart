// Shared setup for the data-layer tests: host SQLite through FFI, a temp folder per test, and a DB built with the
// schema that shipped before v6 (v5), so the migration is tested against what real installs have on disk.
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/models/note.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;
import 'package:sqflite_common_ffi/sqflite_ffi.dart';

const v5Schema = <String>[
  '''
      CREATE TABLE notes (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        content TEXT NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        is_password_protected INTEGER NOT NULL DEFAULT 0,
        encrypted_content TEXT,
        encryption_salt TEXT,
        encryption_iv TEXT,
        metadata TEXT,
        is_pinned INTEGER NOT NULL DEFAULT 0,
        is_favorite INTEGER NOT NULL DEFAULT 0,
        word_count INTEGER NOT NULL DEFAULT 0,
        char_count INTEGER NOT NULL DEFAULT 0,
        collaboration TEXT
      )
    ''',
  '''
      CREATE TABLE tags (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        color TEXT,
        created_at TEXT NOT NULL
      )
    ''',
  '''
      CREATE TABLE note_tags (
        note_id TEXT NOT NULL,
        tag_id TEXT NOT NULL,
        PRIMARY KEY (note_id, tag_id),
        FOREIGN KEY (note_id) REFERENCES notes(id) ON DELETE CASCADE,
        FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
      )
    ''',
  '''
      CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      )
    ''',
  '''
      CREATE TABLE ai_conversations (
        id TEXT PRIMARY KEY,
        note_id TEXT,
        messages TEXT NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
      )
    ''',
];

/// A temp folder holding `cognotez.db` and `media/`, removed after the test.
class Env {
  Env() : dir = Directory.systemTemp.createTempSync('cognotez_data_') {
    Directory(mediaDir).createSync();
    addTearDown(() async {
      for (final h in opened) {
        try {
          await h.close();
        } catch (_) {}
      }
      dir.deleteSync(recursive: true);
    });
  }

  final Directory dir;
  final List<DatabaseHelper> opened = [];

  String get dbPath => p.join(dir.path, 'cognotez.db');
  String get mediaDir => p.join(dir.path, 'media');

  DatabaseHelper helper({int Function()? wall}) {
    final h = DatabaseHelper(path: dbPath, mediaDir: mediaDir, wall: wall);
    opened.add(h);
    return h;
  }

  File media(String name, List<int> bytes) => File(p.join(mediaDir, name))..writeAsBytesSync(bytes);
}

void useHostSqlite() {
  sqfliteFfiInit();
  databaseFactory = databaseFactoryFfi;
}

/// Creates `cognotez.db` with the v5 schema, lets [fill] add rows, and closes it.
Future<void> createV5Db(Env env, Future<void> Function(Database db) fill) async {
  final db = await openDatabase(env.dbPath, version: 5, onCreate: (db, _) async {
    for (final sql in v5Schema) {
      await db.execute(sql);
    }
  });
  await fill(db);
  await db.close();
}

Future<void> v5Note(Database db, String id,
    {String title = 'T',
    String content = '',
    bool locked = false,
    String? encrypted,
    String? salt,
    String? iv,
    bool pinned = false,
    String created = '2024-03-01T10:00:00.000',
    String updated = '2024-03-02T11:30:00.000'}) {
  return db.insert('notes', {
    'id': id,
    'title': title,
    'content': content,
    'created_at': created,
    'updated_at': updated,
    'is_password_protected': locked ? 1 : 0,
    'encrypted_content': encrypted,
    'encryption_salt': salt,
    'encryption_iv': iv,
    'is_pinned': pinned ? 1 : 0,
  });
}

Future<void> v5Tag(Database db, String id, String name, {List<String> notes = const []}) async {
  await db.insert('tags', {'id': id, 'name': name, 'color': '#112233', 'created_at': '2024-01-01T00:00:00.000'});
  for (final n in notes) {
    await db.insert('note_tags', {'note_id': n, 'tag_id': id});
  }
}

/// An unlocked note as the UI would build it.
Note mkNote(String id,
    {String title = 'title', String content = 'body', List<String> tags = const [], bool pinned = false}) {
  final t = DateTime.utc(2025, 5, 1, 12);
  return Note(id: id, title: title, content: content, createdAt: t, updatedAt: t, tags: tags, isPinned: pinned);
}

/// PNG magic + filler: sniffs as image/png and hashes differently per [seed].
Uint8List pngBytes(int seed) => Uint8List.fromList([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, seed, seed + 1, 7, 7]);
