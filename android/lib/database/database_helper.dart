import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'package:sqflite/sqflite.dart';
import 'package:path/path.dart';
import 'package:path_provider/path_provider.dart';
import '../models/note.dart';
import '../models/tag.dart';
import '../services/encryption_service.dart';
import '../sync/format.dart' show deviceRe;
import '../sync/hlc.dart';
import '../sync/media.dart';
import '../sync/notecrypto.dart';
import 'migrate_v6.dart';

class DatabaseHelper {
  static final DatabaseHelper instance = DatabaseHelper();

  /// [path] and [mediaDir] default to the app's database and media folders; [wall] is the clock (ms). [deviceId]
  /// (tests) is used instead of a random one when the DB has none yet.
  DatabaseHelper({String? path, String? mediaDir, int Function()? wall, String? deviceId})
      : _path = path,
        _mediaDir = mediaDir,
        _newDeviceId = deviceId,
        _wall = wall ?? (() => DateTime.now().millisecondsSinceEpoch);

  static const int schemaVersion = 6;
  static const String deviceKey = 'sys.device_id';

  final String? _path;
  final String? _mediaDir;
  final String? _newDeviceId;
  final int Function() _wall;
  Future<Database>? _opening;
  Hlc? _hlc;
  Map<String, String>? _idMap;
  List<File> _obsoleteMedia = [];

  Future<Database> get database => _opening ??= _initDB();

  /// This device's revision clock. Its state lives in the notes' revs: see [_loadHlc].
  Future<Hlc> get hlc async {
    await database;
    return _hlc!;
  }

  Future<Database> _initDB() async {
    final path = _path ?? join(await getDatabasesPath(), 'cognotez.db');
    await _backupBeforeUpgrade(path);
    final db = await openDatabase(
      path,
      version: schemaVersion,
      onCreate: _createDB,
      onUpgrade: _upgradeDB,
    );
    _hlc ??= await _loadHlc(db);
    for (final file in _obsoleteMedia) {
      try {
        await file.delete();
      } catch (_) {
        // ponytail: an orphaned old file only costs disk space; a media cleanup can sweep it later.
      }
    }
    _obsoleteMedia = [];
    return db;
  }

  /// An existing DB older than v6 is copied to `<db>.pre-v6.bak` before anything touches it (the first copy is kept).
  Future<void> _backupBeforeUpgrade(String path) async {
    if (!await File(path).exists()) return;
    final probe = await openReadOnlyDatabase(path);
    final version = await probe.getVersion();
    await probe.close();
    final backup = File('$path.pre-v6.bak');
    if (version > 0 && version < schemaVersion && !await backup.exists()) {
      await File(path).copy(backup.path);
    }
  }

  /// A random [a-z0-9]{16} device id, created once. The clock stays monotonic across restarts because it is seeded
  /// with the newest rev in the DB (desktop does the same), even if the wall clock moved backwards in between.
  Future<Hlc> _loadHlc(Database db) async {
    final stored =
        (await db.query('settings', where: 'key = ?', whereArgs: [deviceKey]))
            .map((r) => r['value'] as String)
            .firstOrNull;
    var deviceId = stored;
    if (deviceId == null || !deviceRe.hasMatch(deviceId)) {
      const alphabet = 'abcdefghijklmnopqrstuvwxyz0123456789';
      final random = Random.secure();
      deviceId = _newDeviceId ??
          String.fromCharCodes(
              List.generate(16, (_) => alphabet.codeUnitAt(random.nextInt(36))));
      await db.insert('settings', {'key': deviceKey, 'value': deviceId},
          conflictAlgorithm: ConflictAlgorithm.replace);
    }
    final hlc = Hlc(deviceId, _wall);
    final top =
        (await db.rawQuery('SELECT max(rev) AS r FROM notes')).first['r'];
    if (top is String && parseRev(top) != null) hlc.receive(top);
    return hlc;
  }

  Future<String> get deviceId async => (await hlc).deviceId;

  Future<void> _upgradeDB(Database db, int oldVersion, int newVersion) async {
    // Migration from version 1 to 2: Add encryption columns
    if (oldVersion < 2) {
      // Check if columns exist before adding them
      final tableInfo = await db.rawQuery('PRAGMA table_info(notes)');
      final columnNames = tableInfo.map((col) => col['name'] as String).toSet();

      if (!columnNames.contains('encryption_salt')) {
        await db.execute('ALTER TABLE notes ADD COLUMN encryption_salt TEXT');
      }
      if (!columnNames.contains('encryption_iv')) {
        await db.execute('ALTER TABLE notes ADD COLUMN encryption_iv TEXT');
      }
      if (!columnNames.contains('encrypted_content')) {
        await db.execute('ALTER TABLE notes ADD COLUMN encrypted_content TEXT');
      }
      if (!columnNames.contains('metadata')) {
        await db.execute('ALTER TABLE notes ADD COLUMN metadata TEXT');
      }
    }

    // Migration from version 2 to 3: Add pinned column
    if (oldVersion < 3) {
      final tableInfo = await db.rawQuery('PRAGMA table_info(notes)');
      final columnNames = tableInfo.map((col) => col['name'] as String).toSet();

      if (!columnNames.contains('is_pinned')) {
        await db.execute(
            'ALTER TABLE notes ADD COLUMN is_pinned INTEGER NOT NULL DEFAULT 0');
      }
    }

    // Migration from version 3 to 4: Add favorite column
    if (oldVersion < 4) {
      final tableInfo = await db.rawQuery('PRAGMA table_info(notes)');
      final columnNames = tableInfo.map((col) => col['name'] as String).toSet();

      if (!columnNames.contains('is_favorite')) {
        await db.execute(
            'ALTER TABLE notes ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0');
      }
    }

    // Migration from version 4 to 5: Add word_count, char_count, collaboration
    if (oldVersion < 5) {
      final tableInfo = await db.rawQuery('PRAGMA table_info(notes)');
      final columnNames = tableInfo.map((col) => col['name'] as String).toSet();

      if (!columnNames.contains('word_count')) {
        await db.execute(
            'ALTER TABLE notes ADD COLUMN word_count INTEGER NOT NULL DEFAULT 0');
      }
      if (!columnNames.contains('char_count')) {
        await db.execute(
            'ALTER TABLE notes ADD COLUMN char_count INTEGER NOT NULL DEFAULT 0');
      }
      if (!columnNames.contains('collaboration')) {
        await db.execute('ALTER TABLE notes ADD COLUMN collaboration TEXT');
      }
    }

    // Migration from version 5 to 6: desktop v5 semantics
    if (oldVersion < 6) {
      await createV6Schema(db);
      _hlc = await _loadHlc(db);
      final mediaDir = _mediaDir ??
          join((await getApplicationDocumentsDirectory()).path, 'media');
      _obsoleteMedia =
          await migrateDataToV6(db, mediaDir: mediaDir, hlc: _hlc!);
      _idMap = null;
    }
  }

  Future<void> _createDB(Database db, int version) async {
    await _createV5(db);
    await createV6Schema(db);
  }

  Future<void> _createV5(Database db) async {
    // Notes table
    await db.execute('''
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
    ''');

    // Tags table
    await db.execute('''
      CREATE TABLE tags (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        color TEXT,
        created_at TEXT NOT NULL
      )
    ''');

    // Note-Tag junction table
    await db.execute('''
      CREATE TABLE note_tags (
        note_id TEXT NOT NULL,
        tag_id TEXT NOT NULL,
        PRIMARY KEY (note_id, tag_id),
        FOREIGN KEY (note_id) REFERENCES notes(id) ON DELETE CASCADE,
        FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
      )
    ''');

    // Settings table
    await db.execute('''
      CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
      )
    ''');

    // AI conversations table
    await db.execute('''
      CREATE TABLE ai_conversations (
        id TEXT PRIMARY KEY,
        note_id TEXT,
        messages TEXT NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
      )
    ''');
  }

  // Helper method to convert database row to Note
  Note _noteFromDbRow(Map<String, dynamic> row, List<String> tags) {
    Map<String, dynamic>? metadata;
    if (row['metadata'] != null) {
      try {
        metadata =
            jsonDecode(row['metadata'] as String) as Map<String, dynamic>;
      } catch (e) {
        // If metadata can't be parsed, set to null
        metadata = null;
      }
    }

    Map<String, dynamic>? collaboration;
    if (row['collaboration'] != null) {
      try {
        collaboration =
            jsonDecode(row['collaboration'] as String) as Map<String, dynamic>;
      } catch (e) {
        collaboration = null;
      }
    }

    return Note(
      id: row['id'] as String,
      title: row['title'] as String,
      content: row['content'] as String? ?? '',
      createdAt: DateTime.parse(row['created_at'] as String),
      updatedAt: DateTime.parse(row['updated_at'] as String),
      tags: tags,
      isPasswordProtected: (row['is_password_protected'] as int? ?? 0) == 1,
      encryptedContent: row['encrypted_content'] as String?,
      encryptionSalt: row['encryption_salt'] as String?,
      encryptionIv: row['encryption_iv'] as String?,
      metadata: metadata,
      isPinned: (row['is_pinned'] as int? ?? 0) == 1,
      wordCount: row['word_count'] as int? ?? 0,
      charCount: row['char_count'] as int? ?? 0,
      collaboration: collaboration,
      rev: row['rev'] as String?,
      archived: (row['archived'] as int? ?? 0) == 1,
      deletedAt: row['deleted_at'] == null
          ? null
          : DateTime.fromMillisecondsSinceEpoch(row['deleted_at'] as int),
      conflictOf: row['conflict_of'] as String?,
      cipherFormat: row['cipher_format'] as String?,
    );
  }

  // ---- notes --------------------------------------------------------------------------------

  /// Inserts the note, or replaces it when the id exists. See [updateNote] for [password].
  Future<String> insertNote(Note note, {String? password}) async {
    await _saveNote(note, password, insert: true);
    return note.id;
  }

  /// Saves an existing note and returns 1 (0 when there is no such note). The rev only changes when a synced field
  /// does (title, content, tags, pinned, archived, deleted_at, locked, encrypted_content, cipher_format, conflict_of,
  /// created_at), so a no-op save leaves the note alone.
  ///
  /// A locked note is stored with an empty `content`. If the caller holds the plaintext in `content` of a locked note:
  /// with a new `encryptedContent` it was sealed by the caller (lock); with the unchanged one and the [password] the
  /// plaintext is compared with the sealed body and re-sealed as v5 when it differs. Without the password the
  /// plaintext is kept as is (ponytail: legacy behaviour, the editor passes the password it unlocked with).
  Future<int> updateNote(Note note, {String? password}) =>
      _saveNote(note, password, insert: false);

  /// Saves an editor's changes on top of the row as it is now, so a change made meanwhile (a synced pin, tag or title)
  /// survives. [base] is the note as the editor loaded (or last saved) it, [edited] as it is now: only fields that differ
  /// between them are written, and where both sides changed a field the edit wins. Tags merge (the editor's added and
  /// removed tags apply to the current set). Locking travels with the body. A note that is gone is created from [edited].
  /// ponytail: the current row is read just before the save, not in the same transaction; a sync apply landing in
  /// between would still be overwritten (a few ms), wrap both in one transaction if that ever shows up.
  Future<void> patchNote(Note base, Note edited, {String? password}) async {
    final cur = await getNoteById(base.id);
    if (cur == null) {
      await _saveNote(edited, password, insert: true);
      return;
    }
    final lockChanged = edited.isPasswordProtected != base.isPasswordProtected ||
        edited.encryptedContent != base.encryptedContent;
    final added = edited.tags.toSet()..removeAll(base.tags);
    final removed = base.tags.toSet()..removeAll(edited.tags);
    var out = cur.copyWith(
      title: edited.title != base.title ? edited.title : null,
      content: lockChanged || edited.content != base.content
          ? edited.content
          : null,
      tags: added.isEmpty && removed.isEmpty
          ? null
          : ({...cur.tags, ...added}..removeAll(removed)).toList(),
      updatedAt: edited.updatedAt,
    );
    if (lockChanged) {
      out = out.copyWith(
        isPasswordProtected: edited.isPasswordProtected,
        encryptedContent: edited.encryptedContent,
        encryptionSalt: edited.encryptionSalt,
        encryptionIv: edited.encryptionIv,
        clearEncryption: edited.encryptedContent == null,
      );
    }
    await _saveNote(out, password, insert: false);
  }

  Future<int> _saveNote(Note note, String? password,
      {required bool insert}) async {
    final db = await database;
    final ids = await mediaIdMap();
    final found =
        await db.query('notes', where: 'id = ?', whereArgs: [note.id]);
    final old = found.isEmpty ? null : found.first;
    if (old == null && !insert) return 0;

    var cipher = note.encryptedContent;
    final locked =
        note.isPasswordProtected && cipher != null && cipher.isNotEmpty;
    var salt = note.encryptionSalt;
    var iv = note.encryptionIv;
    var content = note.content;
    String? plain = note.content; // the plaintext body, when this save knows it
    if (!locked) {
      content = plain = rewriteMediaRefs(note.content, ids);
    } else if (note.content.isEmpty) {
      plain = null; // locked notes keep their last recorded media refs
    } else if (password != null &&
        old != null &&
        old['is_password_protected'] == 1 &&
        old['encrypted_content'] is String) {
      // Already locked in the DB: its sealed body is the baseline, whatever envelope the caller still holds.
      String? before;
      try {
        before = await EncryptionService.decryptNote(
          id: note.id,
          encrypted: old['encrypted_content'] as String,
          salt: old['encryption_salt'] as String?,
          iv: old['encryption_iv'] as String?,
          password: password,
          conflictOf: old['conflict_of'] as String?,
        );
      } catch (_) {
        // not this password: a changed envelope is a re-lock the caller sealed, otherwise the plaintext stays as is
        if (cipher != old['encrypted_content']) content = '';
      }
      if (before != null) {
        plain = rewriteMediaRefs(note.content, ids);
        content = '';
        cipher = old['encrypted_content'] as String;
        salt = old['encryption_salt'] as String?;
        iv = old['encryption_iv'] as String?;
        // a legacy or v4 lock, or a conflicted copy still sealed for its original, is sealed again as v5 for this id
        if (before != plain || old['cipher_format'] != 'v5' || old['conflict_of'] != null) {
          cipher = utf8.decode(await sealV5(note.id, plain, password));
          salt = iv = '';
        }
      }
    } else if (old == null || cipher != old['encrypted_content']) {
      content = ''; // just locked: the caller sealed it
    }
    final format = locked ? cipherFormatOf(cipher) : null;

    final tagIds = note.tags.toSet().toList()..sort();
    final oldTags = old == null
        ? <String>[]
        : ((await db.query('note_tags',
                columns: ['tag_id'],
                where: 'note_id = ?',
                whereArgs: [note.id]))
            .map((r) => r['tag_id'] as String)
            .toList()
          ..sort());
    final tagsSame = tagIds.length == oldTags.length &&
        Iterable<int>.generate(tagIds.length)
            .every((i) => tagIds[i] == oldTags[i]);
    int? ms(Object? iso) =>
        DateTime.tryParse(iso as String? ?? '')?.millisecondsSinceEpoch;
    final createdSame = old != null &&
        ms(old['created_at']) == note.createdAt.millisecondsSinceEpoch;
    final changed = old == null ||
        old['rev'] == null ||
        old['title'] != note.title ||
        old['content'] != content ||
        (old['is_pinned'] == 1) != note.isPinned ||
        (old['archived'] == 1) != note.archived ||
        old['deleted_at'] != note.deletedAt?.millisecondsSinceEpoch ||
        (old['is_password_protected'] == 1) != note.isPasswordProtected ||
        old['encrypted_content'] != cipher ||
        old['cipher_format'] != format ||
        old['conflict_of'] != note.conflictOf ||
        !createdSame ||
        !tagsSame;

    final row = <String, Object?>{
      'id': note.id,
      'title': note.title,
      'content': content,
      'created_at':
          createdSame ? old['created_at'] : note.createdAt.toIso8601String(),
      'updated_at':
          changed ? note.updatedAt.toIso8601String() : old['updated_at'],
      'is_password_protected': note.isPasswordProtected ? 1 : 0,
      'encrypted_content': cipher,
      'encryption_salt': salt,
      'encryption_iv': iv,
      'metadata': note.metadata != null ? jsonEncode(note.metadata) : null,
      'is_pinned': note.isPinned ? 1 : 0,
      'is_favorite': 0, // Deprecated: favorites feature removed
      'word_count': note.wordCount,
      'char_count': note.charCount,
      'collaboration':
          note.collaboration != null ? jsonEncode(note.collaboration) : null,
      'rev': changed ? _hlc!.now() : old['rev'],
      'archived': note.archived ? 1 : 0,
      'deleted_at': note.deletedAt?.millisecondsSinceEpoch,
      'conflict_of': note.conflictOf,
      'cipher_format': format,
    };
    await db.transaction((txn) async {
      if (old == null) {
        await txn.insert('notes', row,
            conflictAlgorithm: ConflictAlgorithm.replace);
      } else {
        await txn.update('notes', row, where: 'id = ?', whereArgs: [note.id]);
      }
      if (!tagsSame) {
        await txn
            .delete('note_tags', where: 'note_id = ?', whereArgs: [note.id]);
        for (final tagId in tagIds) {
          await txn.insert('note_tags', {'note_id': note.id, 'tag_id': tagId},
              conflictAlgorithm: ConflictAlgorithm.replace);
        }
      }
      if (plain != null) await _linkMedia(txn, note.id, mediaRefs(plain, ids));
    });
    return 1;
  }

  /// Links a note to the stored media its body references (sync uploads exactly these).
  Future<void> _linkMedia(
      DatabaseExecutor db, String noteId, Set<String> hashes) async {
    await db.delete('note_media', where: 'note_id = ?', whereArgs: [noteId]);
    for (final hash in hashes) {
      await db.rawInsert(
          'INSERT OR IGNORE INTO note_media(note_id, hash) SELECT ?, hash FROM media WHERE hash = ?',
          [noteId, hash]);
    }
  }

  Future<List<Note>> _withTags(
      Database db, List<Map<String, Object?>> rows) async {
    final notes = <Note>[];
    for (final row in rows) {
      final tagMaps = await db.query('note_tags',
          where: 'note_id = ?', whereArgs: [row['id'] as String]);
      notes.add(_noteFromDbRow(
          row, tagMaps.map((map) => map['tag_id'] as String).toList()));
    }
    return notes;
  }

  /// Notes that are not in the trash, pinned first.
  Future<List<Note>> getAllNotes() async {
    final db = await database;
    return _withTags(
        db,
        await db.query('notes',
            where: 'deleted_at IS NULL',
            orderBy: 'is_pinned DESC, updated_at DESC'));
  }

  /// Notes in the trash, most recently deleted first.
  Future<List<Note>> getTrashedNotes() async {
    final db = await database;
    return _withTags(
        db,
        await db.query('notes',
            where: 'deleted_at IS NOT NULL', orderBy: 'deleted_at DESC'));
  }

  Future<int> trashCount() async {
    final db = await database;
    return Sqflite.firstIntValue(await db
            .rawQuery('SELECT COUNT(*) FROM notes WHERE deleted_at IS NOT NULL')) ??
        0;
  }

  Future<Note?> getNoteById(String id) async {
    final db = await database;
    final notes = await _withTags(
        db, await db.query('notes', where: 'id = ?', whereArgs: [id]));
    return notes.isEmpty ? null : notes.first;
  }

  /// Moves a note to the trash (a no-op for a note that is not there or already trashed). Returns the rows changed.
  Future<int> trashNote(String id) => _setDeleted(id, _wall());

  Future<int> restoreNote(String id) => _setDeleted(id, null);

  Future<int> _setDeleted(String id, int? deletedAt) async {
    final db = await database;
    final rows = await db.query('notes',
        columns: ['deleted_at'], where: 'id = ?', whereArgs: [id]);
    if (rows.isEmpty ||
        (rows.first['deleted_at'] == null) == (deletedAt == null)) {
      return 0;
    }
    return db.update(
      'notes',
      {
        'deleted_at': deletedAt,
        'updated_at':
            DateTime.fromMillisecondsSinceEpoch(_wall()).toIso8601String(),
        'rev': _hlc!.now(),
      },
      where: 'id = ?',
      whereArgs: [id],
    );
  }

  /// Deletes a trashed note for good. A note the sync remote knows about (it has a base) leaves a `purged` row, one
  /// it never saw leaves nothing (desktop notes.ts deleteForever). Throws if the note is not in the trash.
  Future<void> purgeNote(String id) async {
    final db = await database;
    await db.transaction((txn) => _purge(txn, id));
  }

  Future<void> emptyTrash() async {
    final db = await database;
    await db.transaction((txn) async {
      for (final row in await txn.query('notes',
          columns: ['id'], where: 'deleted_at IS NOT NULL')) {
        await _purge(txn, row['id'] as String);
      }
    });
  }

  Future<void> _purge(Transaction txn, String id) async {
    final rows = await txn.query('notes',
        columns: ['deleted_at'], where: 'id = ?', whereArgs: [id]);
    if (rows.isEmpty) return;
    if (rows.first['deleted_at'] == null) {
      throw StateError('note is not in the trash');
    }
    final base = (await txn.query('sync_state',
            columns: ['base_rev'], where: 'id = ?', whereArgs: [id]))
        .firstOrNull;
    if (base?['base_rev'] is String) {
      await txn.insert(
          'purged', {'id': id, 'rev': base!['base_rev'], 'purged_at': _wall()},
          conflictAlgorithm: ConflictAlgorithm.replace);
    }
    for (final table in ['note_tags', 'note_media']) {
      await txn.delete(table, where: 'note_id = ?', whereArgs: [id]);
    }
    await txn.delete('ai_conversations', where: 'note_id = ?', whereArgs: [id]);
    await txn.delete('notes', where: 'id = ?', whereArgs: [id]);
  }

  // Tags CRUD
  Future<String> insertTag(Tag tag) async {
    final db = await database;
    await db.transaction((txn) async {
      final old = (await txn.query('tags',
              columns: ['name'], where: 'id = ?', whereArgs: [tag.id]))
          .firstOrNull;
      await txn.insert('tags', tag.toJson(),
          conflictAlgorithm: ConflictAlgorithm.replace);
      if (old != null && old['name'] != tag.name) {
        await _bumpTagNotes(txn, tag.id);
      }
    });
    return tag.id;
  }

  Future<List<Tag>> getAllTags() async {
    final db = await database;
    final tags = await db.query('tags', orderBy: 'name ASC');
    return tags.map((map) => Tag.fromJson(map)).toList();
  }

  Future<Tag?> getTagById(String id) async {
    final db = await database;
    final tags = await db.query('tags', where: 'id = ?', whereArgs: [id]);
    if (tags.isEmpty) return null;
    return Tag.fromJson(tags.first);
  }

  /// Renaming a tag gives every note that has it (trashed and locked too) a new rev.
  Future<int> updateTag(Tag tag) async {
    final db = await database;
    return db.transaction((txn) async {
      final old = (await txn.query('tags',
              columns: ['name'], where: 'id = ?', whereArgs: [tag.id]))
          .firstOrNull;
      final n = await txn
          .update('tags', tag.toJson(), where: 'id = ?', whereArgs: [tag.id]);
      if (old != null && old['name'] != tag.name) {
        await _bumpTagNotes(txn, tag.id);
      }
      return n;
    });
  }

  /// Deleting a tag removes it from every note and gives each of them (trashed and locked too) a new rev.
  Future<int> deleteTag(String id) async {
    final db = await database;
    return db.transaction((txn) async {
      await _bumpTagNotes(txn, id);
      await txn.delete('note_tags', where: 'tag_id = ?', whereArgs: [id]);
      return txn.delete('tags', where: 'id = ?', whereArgs: [id]);
    });
  }

  /// Tag housekeeping gives notes a new rev (so sync uploads them) but leaves updated_at, so lists keep their order.
  Future<void> _bumpTagNotes(Transaction txn, String tagId) async {
    for (final row in await txn.query('note_tags',
        columns: ['note_id'], where: 'tag_id = ?', whereArgs: [tagId])) {
      await txn.update('notes', {'rev': _hlc!.now()},
          where: 'id = ?', whereArgs: [row['note_id']]);
    }
  }

  // Search notes (not trashed)
  Future<List<Note>> searchNotes(String query) async {
    final db = await database;
    final searchTerm = '%${query.toLowerCase()}%';
    // Search title/content and tag names (desktop parity), keep pinned first
    final notes = await db.rawQuery('''
      SELECT DISTINCT n.*
      FROM notes n
      LEFT JOIN note_tags nt ON n.id = nt.note_id
      LEFT JOIN tags t ON nt.tag_id = t.id
      WHERE n.deleted_at IS NULL
        AND (LOWER(n.title) LIKE ?
         OR LOWER(n.content) LIKE ?
         OR LOWER(COALESCE(t.name, '')) LIKE ?)
      ORDER BY n.is_pinned DESC, n.updated_at DESC
    ''', [searchTerm, searchTerm, searchTerm]);
    return _withTags(db, notes);
  }

  // ---- media --------------------------------------------------------------------------------

  /// Old media id (Android or v4) -> sha256, saved by the v6 migration.
  Future<Map<String, String>> mediaIdMap() async =>
      _idMap ??= parseIdMap(await getSetting(idMapKey));

  Future<void> insertMedia(String hash, String mime, int bytes) async {
    final db = await database;
    await db.insert('media',
        {'hash': hash, 'mime': mime, 'bytes': bytes, 'created_at': _wall()},
        conflictAlgorithm: ConflictAlgorithm.ignore);
  }

  // Settings
  Future<void> saveSetting(String key, String value) async {
    final db = await database;
    await db.insert(
      'settings',
      {'key': key, 'value': value},
      conflictAlgorithm: ConflictAlgorithm.replace,
    );
  }

  Future<String?> getSetting(String key) async {
    final db = await database;
    final settings =
        await db.query('settings', where: 'key = ?', whereArgs: [key]);
    if (settings.isEmpty) return null;
    return settings.first['value'] as String?;
  }

  Future<void> close() async {
    final db = await database;
    await db.close();
    _opening = null;
  }
}
