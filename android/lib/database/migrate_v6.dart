// Schema v6: desktop v5 semantics (revs, trash, content-addressed media, sync tables). See docs/v5/sync-v2.md §5, §6.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:crypto/crypto.dart' show sha256;
import 'package:path/path.dart' as p;
import 'package:sqflite/sqflite.dart';

import '../sync/hlc.dart';
import '../sync/media.dart';
import '../sync/notecrypto.dart' show cipherFormatOf;

/// Settings key holding `{oldMediaId: sha256}`, so refs inside still-locked bodies keep resolving.
const String idMapKey = 'media.id_map';

/// Run on a fresh install (after the v5 tables) and by the 5 -> 6 upgrade: both end with the same schema.
const List<String> _v6Schema = [
  'ALTER TABLE notes ADD COLUMN rev TEXT',
  'ALTER TABLE notes ADD COLUMN archived INTEGER NOT NULL DEFAULT 0',
  'ALTER TABLE notes ADD COLUMN deleted_at INTEGER',
  'ALTER TABLE notes ADD COLUMN conflict_of TEXT',
  'ALTER TABLE notes ADD COLUMN cipher_format TEXT',
  'CREATE TABLE sync_state(id TEXT PRIMARY KEY, base_rev TEXT, base_hash TEXT)',
  'CREATE TABLE purged(id TEXT PRIMARY KEY, rev TEXT NOT NULL, purged_at INTEGER NOT NULL)',
  'CREATE TABLE sync_names(name TEXT PRIMARY KEY)',
  'CREATE TABLE media(hash TEXT PRIMARY KEY, mime TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL)',
  'CREATE TABLE note_media(note_id TEXT NOT NULL, hash TEXT NOT NULL, PRIMARY KEY(note_id, hash))',
];

Future<void> createV6Schema(DatabaseExecutor db) async {
  for (final sql in _v6Schema) {
    await db.execute(sql);
  }
}

/// Fills the v6 columns and tables of an upgraded DB: a fresh rev and cipher_format for every note, every media file
/// hashed and stored as `<sha256><ext>`, bodies rewritten to hash refs, `media` and `note_media` filled and the old id
/// -> sha256 map saved. Nothing is deleted: the old media files are returned so the caller can remove them after the
/// transaction committed (until then the DB may still roll back to refs that need them).
Future<List<File>> migrateDataToV6(Database db,
    {required String mediaDir, required Hlc hlc}) async {
  final idMap = parseIdMap(
      (await db.query('settings', where: 'key = ?', whereArgs: [idMapKey]))
          .map((r) => r['value'] as String?)
          .firstOrNull);
  final obsolete = <File>[];
  final dir = Directory(mediaDir);
  if (await dir.exists()) {
    for (final entity in await dir.list().toList()) {
      if (entity is! File) continue;
      final name = p.basename(entity.path);
      final stat = await entity.stat();
      if (name.startsWith('.') || stat.size == 0) continue;
      final head = BytesBuilder();
      await for (final chunk in entity.openRead(0, 1100)) {
        head.add(chunk);
      }
      final mime = sniffMime(head.takeBytes(), name);
      final hash = (await sha256.bind(entity.openRead()).first).toString();
      final newName = hash +
          (extForMime(mime).isNotEmpty ? extForMime(mime) : p.extension(name));
      final target = p.join(mediaDir, newName);
      if (target != entity.path) {
        if (!await File(target).exists()) await entity.copy(target);
        obsolete.add(entity);
      }
      await db.insert(
        'media',
        {
          'hash': hash,
          'mime': mime,
          'bytes': stat.size,
          'created_at': stat.modified.millisecondsSinceEpoch
        },
        conflictAlgorithm: ConflictAlgorithm.ignore,
      );
      idMap[p.basenameWithoutExtension(name)] = hash;
    }
  }
  await db.insert('settings', {'key': idMapKey, 'value': jsonEncode(idMap)},
      conflictAlgorithm: ConflictAlgorithm.replace);

  final known = (await db.query('media', columns: ['hash']))
      .map((r) => r['hash'] as String)
      .toSet();
  for (final r in await db.query('notes', columns: [
    'id',
    'content',
    'is_password_protected',
    'encrypted_content'
  ])) {
    final cipher = r['encrypted_content'] as String?;
    final locked =
        r['is_password_protected'] == 1 && cipher != null && cipher.isNotEmpty;
    final values = <String, Object?>{'rev': hlc.now()};
    if (locked) {
      // v4 desktop envelopes can sync; the legacy Android format (null) can't until the note is locked again.
      values['cipher_format'] = cipherFormatOf(cipher);
    } else {
      final content = r['content'] as String? ?? '';
      final body = rewriteMediaRefs(content, idMap);
      if (body != content) values['content'] = body;
      for (final hash in mediaRefs(body, const {}).where(known.contains)) {
        await db.insert('note_media', {'note_id': r['id'], 'hash': hash},
            conflictAlgorithm: ConflictAlgorithm.ignore);
      }
    }
    await db.update('notes', values, where: 'id = ?', whereArgs: [r['id']]);
  }
  return obsolete;
}
