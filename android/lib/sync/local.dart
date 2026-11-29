// The device side of a sync round: notes <-> revision objects, sync_state, purged, and the listing cache.
// Port of desktop-v5/src/main/sync/local.ts onto the Android schema (docs/v5/sync-v2.md §6). Every write is one
// transaction that re-checks the note's rev, so a save made during a round always wins. Applying never goes through
// DatabaseHelper's save path (that would give the note a new rev).
import 'dart:convert';

import 'package:sqflite/sqflite.dart';
import 'package:uuid/uuid.dart';

import '../database/database_helper.dart';
import 'format.dart';
import 'hlc.dart';
import 'limits.dart';

const String cursorKey = 'sys.sync_cursor';

class Snapshot {
  const Snapshot(this.revs, this.bases, this.updated);

  /// notes.rev of every local note.
  final Map<String, String> revs;

  /// notes.updated_at in ms, read together with [revs]. Only the join rule (engine.dart) compares it with the wall clock.
  final Map<String, int> updated;

  /// sync_state.base_rev, also kept for notes that are gone (the applied tombstone).
  final Map<String, String> bases;
}

typedef _Row = Map<String, Object?>;

String? _iso(int ms) {
  // DateTime only reaches +-8.64e15 ms, a little less than a "safe" JSON timestamp.
  if (ms.abs() > 8640000000000000) return null;
  return DateTime.fromMillisecondsSinceEpoch(ms, isUtc: true).toIso8601String();
}

int _ms(Object? iso) => DateTime.tryParse(iso as String? ?? '')?.millisecondsSinceEpoch ?? 0;

/// Tags as the desktop validator wants them: trimmed, valid, case-insensitively unique, sorted, at most 50.
List<String> _cleanTags(Iterable<String> names) {
  final seen = <String>{};
  final out = <String>[];
  final all = {
    for (final n in names)
      if (isValidTagName(n.trim()) && n.trim().length <= Limits.tag) n.trim()
  }.toList()
    ..sort();
  for (final t in all) {
    if (seen.add(t.toLowerCase())) out.add(t);
  }
  return out.length > Limits.tags ? out.sublist(0, Limits.tags) : out;
}

String _cleanTitle(String t) {
  if (t.length <= Limits.title) return t;
  final cut = t.codeUnitAt(Limits.title - 1);
  return t.substring(0, cut >= 0xd800 && cut <= 0xdbff ? Limits.title - 1 : Limits.title);
}

class Local {
  Local._(this.helper, this._db, this._hlc);

  final DatabaseHelper helper;
  final Database _db;
  final Hlc _hlc;

  static Future<Local> open(DatabaseHelper helper) async => Local._(helper, await helper.database, await helper.hlc);

  String get deviceId => _hlc.deviceId;
  Hlc get hlc => _hlc;

  Future<_Row?> _one(DatabaseExecutor db, String sql, [List<Object?> args = const []]) async {
    final rows = await db.rawQuery(sql, args);
    return rows.isEmpty ? null : rows.first;
  }

  /// The object for a note as this device would upload it; null when the note is gone or cannot be represented.
  Future<NoteRev?> toObject(DatabaseExecutor db, String id, String deviceName) async {
    final r = await _one(db, 'SELECT * FROM notes WHERE id = ?', [id]);
    if (r == null || r['rev'] == null) return null;
    final base = await _one(db, 'SELECT base_rev FROM sync_state WHERE id = ?', [id]);
    final tags = (await db.rawQuery(
            'SELECT t.name FROM note_tags nt JOIN tags t ON t.id = nt.tag_id WHERE nt.note_id = ?', [id]))
        .map((t) => t['name'] as String);
    final media = (await db.rawQuery('SELECT hash FROM note_media WHERE note_id = ? ORDER BY hash', [id]))
        .map((m) => m['hash'] as String)
        .take(maxMediaRefs)
        .toList();
    final locked = r['is_password_protected'] == 1;
    final format = r['cipher_format'];
    final envelope = r['encrypted_content'];
    final synced = locked && (format == 'v4' || format == 'v5') && envelope is String && envelope.isNotEmpty;
    final conflictOf = r['conflict_of'] as String?;
    return NoteRev(
      id: id,
      rev: r['rev'] as String,
      parents: base?['base_rev'] is String ? [base!['base_rev'] as String] : [],
      device: deviceId,
      deviceName: deviceName.length > deviceNameMax ? deviceName.substring(0, deviceNameMax) : deviceName,
      title: _cleanTitle(r['title'] as String),
      body: locked ? '' : r['content'] as String? ?? '',
      tags: _cleanTags(tags),
      pinned: r['is_pinned'] == 1,
      archived: r['archived'] == 1,
      trashedAt: r['deleted_at'] as int?,
      createdAt: _ms(r['created_at']),
      updatedAt: _ms(r['updated_at']),
      locked: locked,
      cipher: synced ? base64.encode(utf8.encode(envelope)) : null,
      cipherFormat: synced ? format as String : null,
      media: media,
      conflictOf: conflictOf != null && noteIdRe.hasMatch(conflictOf) ? conflictOf : null,
    );
  }

  Future<void> _setBase(DatabaseExecutor db, String id, String rev, String? hash) => db.rawInsert(
      'INSERT INTO sync_state(id, base_rev, base_hash) VALUES (?, ?, ?) '
      'ON CONFLICT(id) DO UPDATE SET base_rev = excluded.base_rev, base_hash = excluded.base_hash',
      [id, rev, hash]);

  Future<String?> _localHash(DatabaseExecutor db, String id) async {
    final o = await toObject(db, id, '');
    return o == null ? null : contentHash(o);
  }

  Future<Snapshot> snapshot() async {
    final notes = await _db.rawQuery('SELECT id, rev, updated_at FROM notes WHERE rev IS NOT NULL');
    return Snapshot(
      {for (final r in notes) r['id'] as String: r['rev'] as String},
      {
        for (final r in await _db.rawQuery('SELECT id, base_rev FROM sync_state WHERE base_rev IS NOT NULL'))
          r['id'] as String: r['base_rev'] as String
      },
      {for (final r in notes) r['id'] as String: _ms(r['updated_at'])},
    );
  }

  /// Notes whose rev differs from the agreed base, as objects to upload. Locked notes without a syncable envelope
  /// (the legacy Android format) are left out until they are locked again.
  Future<List<NoteRev>> dirty(String deviceName) async {
    final rows = await _db.rawQuery('SELECT n.id FROM notes n LEFT JOIN sync_state s ON s.id = n.id '
        'WHERE n.rev IS NOT NULL AND (s.base_rev IS NULL OR s.base_rev != n.rev) ORDER BY n.id');
    // One transaction, so every object is read from one consistent state (a save can't land between its queries).
    return _db.transaction((txn) async {
      final out = <NoteRev>[];
      for (final r in rows) {
        final o = await toObject(txn, r['id'] as String, deviceName);
        if (o != null && !(o.locked && o.cipher == null)) out.add(o);
      }
      return out;
    });
  }

  Future<List<({String id, String rev})>> purged() async =>
      [for (final r in await _db.rawQuery('SELECT id, rev FROM purged ORDER BY id')) (id: r['id'] as String, rev: r['rev'] as String)];

  /// After a create succeeded (created or exists). A note purged meanwhile gets its tombstone parent moved here.
  Future<void> markUploaded(NoteRev o) => _db.transaction((txn) async {
        if (await _one(txn, 'SELECT 1 AS x FROM notes WHERE id = ?', [o.id]) != null) {
          await _setBase(txn, o.id, o.rev, contentHash(o));
        } else {
          await txn.rawInsert('INSERT OR REPLACE INTO purged(id, rev, purged_at) VALUES (?, ?, ?)',
              [o.id, o.rev, DateTime.now().millisecondsSinceEpoch]);
        }
      });

  Future<void> markTombstoneUploaded(Tombstone t, String parent) => _db.transaction((txn) async {
        await txn.rawDelete('DELETE FROM purged WHERE id = ? AND rev = ?', [t.id, parent]);
        await _setBase(txn, t.id, t.rev, contentHash(t));
      });

  /// Recovery (§7): the remote head is the local rev.
  Future<void> adoptBase(String id, String rev) => _db.transaction((txn) async {
        if ((await _one(txn, 'SELECT rev FROM notes WHERE id = ?', [id]))?['rev'] == rev) {
          await _setBase(txn, id, rev, await _localHash(txn, id));
        }
      });

  /// Makes a note dirty again with a fresh rev (the remote lost its revision, or local content drifted from base).
  Future<void> restamp(String id, String expectRev) => _db.transaction((txn) async {
        await txn.rawUpdate('UPDATE notes SET rev = ? WHERE id = ? AND rev = ?', [_hlc.now(), id, expectRev]);
      });

  /// Applies a head in one transaction (§7.5). Skips (returns false) when the note changed since the snapshot, has a
  /// pending purge, or has local changes, or when the object cannot be stored here (a warning says why).
  /// [replace] is the join rule's adoption (engine.dart): the note's base is gone from the remote, so its local
  /// content (dirty or not) is deliberately replaced by [o]. Every other check stays, so a save made since the
  /// snapshot (a changed rev) or a pending purge still wins.
  Future<bool> apply(RevObject o, String? expectRev, void Function(String) warn, {bool replace = false}) async {
    String? envelope;
    String? created;
    String? updated;
    if (o is NoteRev) {
      if (o.cipher != null) {
        try {
          envelope = utf8.decode(base64.decode(o.cipher!));
        } on FormatException {
          warn('note ${o.id} has a locked body that is not text; skipped');
          return false;
        }
      }
      created = _iso(o.createdAt);
      updated = _iso(o.updatedAt);
      if (created == null || updated == null) {
        warn('note ${o.id} has a timestamp this device cannot store; skipped');
        return false;
      }
    }
    return _db.transaction((txn) async {
      final cur = await _one(txn, 'SELECT rev FROM notes WHERE id = ?', [o.id]);
      if ((cur?['rev'] as String?) != expectRev) return false;
      if (await _one(txn, 'SELECT 1 AS x FROM purged WHERE id = ?', [o.id]) != null) return false;
      if (cur != null) {
        final s = await _one(txn, 'SELECT base_rev, base_hash FROM sync_state WHERE id = ?', [o.id]);
        if (!replace && s?['base_rev'] != cur['rev']) return false;
        final hash = s?['base_hash'];
        if (s?['base_rev'] == cur['rev'] && hash is String && hash != await _localHash(txn, o.id)) {
          // Content changed without a new rev: never overwrite it; upload it instead.
          await txn.rawUpdate('UPDATE notes SET rev = ? WHERE id = ?', [_hlc.now(), o.id]);
          return false;
        }
      }
      if (o is! NoteRev) {
        if (cur != null) {
          for (final t in ['note_tags', 'note_media']) {
            await txn.delete(t, where: 'note_id = ?', whereArgs: [o.id]);
          }
          await txn.delete('ai_conversations', where: 'note_id = ?', whereArgs: [o.id]);
          await txn.delete('notes', where: 'id = ?', whereArgs: [o.id]);
        }
        await _setBase(txn, o.id, o.rev, contentHash(o));
        return true;
      }
      final cols = <String, Object?>{
        'title': o.title,
        'content': o.body,
        'created_at': created,
        'updated_at': updated,
        'deleted_at': o.trashedAt,
        'is_pinned': o.pinned ? 1 : 0,
        'archived': o.archived ? 1 : 0,
        'is_password_protected': o.locked ? 1 : 0,
        'encrypted_content': envelope,
        'encryption_salt': o.locked ? '' : null,
        'encryption_iv': o.locked ? '' : null,
        'cipher_format': o.cipherFormat,
        'conflict_of': o.conflictOf,
        'rev': o.rev,
      };
      if (cur != null) {
        await txn.update('notes', cols, where: 'id = ?', whereArgs: [o.id]);
      } else {
        await txn.insert('notes', {'id': o.id, ...cols});
      }
      await _setTags(txn, o.id, o.tags);
      await txn.delete('note_media', where: 'note_id = ?', whereArgs: [o.id]);
      for (final h in o.media) {
        await txn.rawInsert('INSERT OR IGNORE INTO note_media(note_id, hash) SELECT ?, hash FROM media WHERE hash = ?', [o.id, h]);
      }
      await _setBase(txn, o.id, o.rev, await _localHash(txn, o.id));
      return true;
    });
  }

  /// Tag names -> ids, case-insensitively; a missing tag is created. Tags left without notes are kept.
  Future<void> _setTags(Transaction txn, String noteId, List<String> names) async {
    await txn.delete('note_tags', where: 'note_id = ?', whereArgs: [noteId]);
    for (final name in names) {
      final found = await _one(txn, 'SELECT id FROM tags WHERE name = ? COLLATE NOCASE', [name]);
      var id = found?['id'] as String?;
      if (id == null) {
        id = const Uuid().v4();
        await txn.insert('tags', {'id': id, 'name': name, 'color': null, 'created_at': DateTime.now().toUtc().toIso8601String()});
      }
      await txn.rawInsert('INSERT OR IGNORE INTO note_tags(note_id, tag_id) VALUES (?, ?)', [noteId, id]);
    }
  }

  Future<Set<String>> knownNames() async => {for (final r in await _db.rawQuery('SELECT name FROM sync_names')) r['name'] as String};

  Future<String?> cursor() async => helper.getSetting(cursorKey);

  Future<void> saveListing(Set<String> names, String cursor) => _db.transaction((txn) async {
        await txn.delete('sync_names');
        final b = txn.batch();
        for (final n in names) {
          b.insert('sync_names', {'name': n});
        }
        b.insert('settings', {'key': cursorKey, 'value': cursor}, conflictAlgorithm: ConflictAlgorithm.replace);
        await b.commit(noResult: true);
      });

  /// Drops the cached listing and cursor (sync turned off): the next round lists everything again.
  Future<void> forgetListing() => _db.transaction((txn) async {
        await txn.delete('sync_names');
        await txn.delete('settings', where: 'key = ?', whereArgs: [cursorKey]);
      });

  /// True when a round would upload something (a changed note or a pending purge).
  Future<bool> hasPending() async {
    const dirty = 'SELECT 1 AS x FROM notes n LEFT JOIN sync_state s ON s.id = n.id WHERE n.rev IS NOT NULL '
        'AND (s.base_rev IS NULL OR s.base_rev != n.rev) '
        "AND NOT (n.is_password_protected = 1 AND NOT (n.cipher_format IN ('v4', 'v5') AND IFNULL(n.encrypted_content, '') != '')) LIMIT 1";
    return await _one(_db, dirty) != null || await _one(_db, 'SELECT 1 AS x FROM purged LIMIT 1') != null;
  }

  /// Conflicted copies that are not in the trash.
  Future<int> conflicts() async =>
      Sqflite.firstIntValue(await _db.rawQuery('SELECT count(*) FROM notes WHERE conflict_of IS NOT NULL AND deleted_at IS NULL')) ?? 0;

  /// Joining a different remote: nothing local is known there, so every note uploads again under a fresh rev.
  Future<void> resetForNewRemote() => _db.transaction((txn) async {
        for (final t in ['sync_state', 'purged', 'sync_names']) {
          await txn.delete(t);
        }
        await txn.delete('settings', where: 'key = ?', whereArgs: [cursorKey]);
        for (final r in await txn.rawQuery('SELECT id FROM notes')) {
          await txn.rawUpdate('UPDATE notes SET rev = ? WHERE id = ?', [_hlc.now(), r['id']]);
        }
      });
}
