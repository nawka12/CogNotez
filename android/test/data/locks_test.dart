// Locked notes: v4 read, v5 read/write (AAD = note id), legacy read, and what the database does around them.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/models/note.dart';
import 'package:cognotez/services/database_service.dart';
import 'package:cognotez/services/encryption_service.dart';
import 'package:cognotez/services/notes_service.dart';
import 'package:cognotez/sync/crypto.dart';
import 'package:cognotez/sync/notecrypto.dart';
import 'package:crypto/crypto.dart' as c;
import 'package:encrypt/encrypt.dart' as enc;
import 'package:flutter_test/flutter_test.dart';

import 'helpers.dart';

final fx = jsonDecode(File('test/data/fixtures/locks.json').readAsStringSync()) as Map<String, dynamic>;
final pw = fx['password'] as String;
final realKdf = pbkdf2Sha256;

/// A cheap stand-in KDF for the database flows (the format tests below use the real one).
Future<Uint8List> fakeKdf(List<int> p, List<int> s, int iter, int len) async =>
    Uint8List.fromList(c.sha256.convert([...p, 0, ...s]).bytes.sublist(0, len));

Uint8List bytes(String s) => Uint8List.fromList(utf8.encode(s));

void main() {
  setUpAll(useHostSqlite);
  tearDown(() => pbkdf2Sha256 = realKdf);

  group('notecrypto', () {
    test('opens an envelope made by desktop-v5 (v5, AAD = note id) and one in the v4 format', () async {
      final v4 = fx['v4'] as Map<String, dynamic>;
      final v5 = fx['v5'] as Map<String, dynamic>;
      expect(cipherFormatOf(v4['cipher'] as String), 'v4');
      expect(cipherFormatOf(v5['cipher'] as String), 'v5');
      expect(await openWithPassword(bytes(v4['cipher'] as String), 'v4', ['any-id'], pw), v4['content']);
      expect(await openWithPassword(bytes(v5['cipher'] as String), 'v5', [v5['id'] as String], pw), v5['body']);
    });

    test('v5 round trip; the wrong password, id or format all say "wrong password"', () async {
      final sealed = await sealV5('note-id-aaaa-0001', 'secret ✓ "body"\n', pw, iter: 100000);
      final env = jsonDecode(utf8.decode(sealed)) as Map<String, dynamic>;
      expect(env, containsPair('v', 5));
      expect(env, containsPair('kdf', 'pbkdf2-sha256'));
      expect(env, containsPair('iter', 100000));
      expect(await openWithPassword(sealed, 'v5', ['note-id-aaaa-0001'], pw), 'secret ✓ "body"\n');
      // a conflicted copy still carries the AAD of the note it was split from
      expect(await openWithPassword(sealed, 'v5', ['copy-id-bbbb-0002', 'note-id-aaaa-0001'], pw), 'secret ✓ "body"\n');

      for (final bad in <Future<String> Function()>[
        () => openWithPassword(sealed, 'v5', ['note-id-aaaa-0001'], 'wrong password!'),
        () => openWithPassword(sealed, 'v5', ['another-note-id'], pw),
        () => openWithPassword(sealed, 'v4', ['note-id-aaaa-0001'], pw),
        () => openWithPassword(bytes('not json'), 'v5', ['x'], pw),
      ]) {
        await expectLater(bad(), throwsA(isA<WrongPasswordException>()));
      }
    });

    test('a fresh salt and iv every time', () async {
      pbkdf2Sha256 = fakeKdf;
      final a = jsonDecode(utf8.decode(await sealV5('note-id-aaaa-0001', 'x', pw)));
      final b = jsonDecode(utf8.decode(await sealV5('note-id-aaaa-0001', 'x', pw)));
      expect(a['salt'], isNot(b['salt']));
      expect(a['iv'], isNot(b['iv']));
    });
  });

  group('locked notes in the database', () {
    late DatabaseHelper db;
    late Env env;
    setUp(() {
      pbkdf2Sha256 = fakeKdf;
      env = Env();
      db = env.helper();
    });

    Future<Map<String, Object?>> row(String id) async =>
        (await (await db.database).query('notes', where: 'id = ?', whereArgs: [id])).single;

    /// What the editor does: lock = seal the body, hand the note over with the password.
    Future<Note> lock(Note n, String password) async {
      final r = await EncryptionService.encrypt(n.content, password, noteId: n.id);
      final locked = n.copyWith(
          isPasswordProtected: true,
          encryptedContent: r['encrypted_content'],
          encryptionSalt: r['salt'],
          encryptionIv: r['iv']);
      await db.updateNote(locked, password: password);
      return locked;
    }

    test('locking writes a v5 envelope, never plaintext; unlocking reads it back', () async {
      await db.insertMedia('ab' * 32, 'image/png', 3);
      final n = mkNote('lock-note-0001', content: 'secret ![](cognotez-media://${'ab' * 32})');
      await db.insertNote(n);
      final before = (await row(n.id))['rev'] as String;

      await lock(n, pw);
      final r = await row(n.id);
      expect(r['content'], '');
      expect(r['is_password_protected'], 1);
      expect(r['cipher_format'], 'v5');
      expect(cipherFormatOf(r['encrypted_content'] as String), 'v5');
      expect((r['rev'] as String).compareTo(before), greaterThan(0));
      // the refs of the plaintext were recorded at lock time
      expect((await (await db.database).query('note_media')).map((m) => m['hash']), ['ab' * 32]);

      final loaded = (await db.getNoteById(n.id))!;
      expect(loaded.content, '');
      expect(loaded.cipherFormat, 'v5');
      expect(await EncryptionService.decryptNote(id: n.id, encrypted: loaded.encryptedContent!, password: pw),
          'secret ![](cognotez-media://${'ab' * 32})');
      await expectLater(EncryptionService.decryptNote(id: n.id, encrypted: loaded.encryptedContent!, password: 'nope'),
          throwsA(isA<WrongPasswordException>()));
    });

    test('saving a locked note: no change keeps the rev, an edit reseals with the password', () async {
      final n = mkNote('lock-note-0002', content: 'first');
      await db.insertNote(n);
      final locked = await lock(n, pw);
      final sealed = await row(n.id);

      // list-style save (content empty), and the editor's save of unchanged plaintext (stale envelope in memory)
      await db.updateNote((await db.getNoteById(n.id))!.copyWith(isPinned: false));
      await db.updateNote(locked.copyWith(content: 'first', updatedAt: DateTime.utc(2031)), password: pw);
      var r = await row(n.id);
      expect(r['rev'], sealed['rev']);
      expect(r['encrypted_content'], sealed['encrypted_content']);
      expect(r['content'], '');

      // an edit, saved with the (now stale) envelope the editor still holds
      await db.updateNote(locked.copyWith(content: 'second'), password: pw);
      r = await row(n.id);
      expect((r['rev'] as String).compareTo(sealed['rev'] as String), greaterThan(0));
      expect(r['encrypted_content'], isNot(sealed['encrypted_content']));
      expect(r['content'], '');
      expect(r['cipher_format'], 'v5');
      expect(await EncryptionService.decryptNote(id: n.id, encrypted: r['encrypted_content'] as String, password: pw), 'second');

      // and once more with the envelope the DB now holds: still no change
      final again = (await db.getNoteById(n.id))!;
      await db.updateNote(again.copyWith(content: 'second'), password: pw);
      expect((await row(n.id))['rev'], r['rev']);
    });

    test('removing the password stores the body in the clear and drops the envelope', () async {
      final n = mkNote('lock-note-0003', content: 'open me');
      await db.insertNote(n);
      final locked = await lock(n, pw);
      final before = (await row(n.id))['rev'] as String;

      await db.updateNote(locked.copyWith(isPasswordProtected: false, clearEncryption: true));
      final r = await row(n.id);
      expect(r['content'], 'open me');
      expect(r['is_password_protected'], 0);
      expect(r['encrypted_content'], isNull);
      expect(r['cipher_format'], isNull);
      expect((r['rev'] as String).compareTo(before), greaterThan(0));
    });

    test('a v4 envelope opens, and editing it moves the note to v5', () async {
      final v4 = fx['v4'] as Map<String, dynamic>;
      // the fixture's 10 000 rounds run for real; the 600 000 of the v5 reseal are the cheap stand-in
      pbkdf2Sha256 = (p, s, iter, len) => iter <= 210000 ? realKdf(p, s, iter, len) : fakeKdf(p, s, iter, len);
      final raw = await db.database;
      await raw.insert('notes', {
        'id': 'v4-lock-note-01',
        'title': 'desktop',
        'content': '',
        'created_at': '2024-01-01T00:00:00.000',
        'updated_at': '2024-01-01T00:00:00.000',
        'is_password_protected': 1,
        'encrypted_content': v4['cipher'],
        'rev': '0000000000001-0000-aaaaaaaa',
      });
      final note = (await db.getNoteById('v4-lock-note-01'))!;
      final plain = await EncryptionService.decryptNote(id: note.id, encrypted: note.encryptedContent!, password: pw);
      expect(plain, v4['content']);

      await db.updateNote(note.copyWith(content: '$plain more'), password: pw);
      final r = await row(note.id);
      expect(r['cipher_format'], 'v5');
      expect(await EncryptionService.decryptNote(id: note.id, encrypted: r['encrypted_content'] as String, password: pw), '$plain more');
    });

    test('unlocking a v4 note re-seals it as v5 with the same password, without touching the content, once', () async {
      final v4 = fx['v4'] as Map<String, dynamic>;
      pbkdf2Sha256 = (p, s, iter, len) => iter <= 210000 ? realKdf(p, s, iter, len) : fakeKdf(p, s, iter, len);
      await (await db.database).insert('notes', {
        'id': 'v4-unlock-note1',
        'title': 'desktop',
        'content': '',
        'created_at': '2024-01-01T00:00:00.000',
        'updated_at': '2024-01-01T00:00:00.000',
        'is_password_protected': 1,
        'encrypted_content': v4['cipher'],
        'cipher_format': 'v4',
        'rev': '0000000000001-0000-aaaaaaaa',
      });
      final service = NotesService(DatabaseService(db));
      var note = (await db.getNoteById('v4-unlock-note1'))!;
      expect(note.cipherFormat, 'v4');
      final plain = await EncryptionService.decryptNote(id: note.id, encrypted: note.encryptedContent!, password: pw);

      await service.sealForSync(note.copyWith(content: plain), pw);
      final r = await row(note.id);
      expect(r['cipher_format'], 'v5');
      expect(r['content'], '');
      expect(r['is_password_protected'], 1);
      expect(r['updated_at'], '2024-01-01T00:00:00.000');
      expect((r['rev'] as String).compareTo('0000000000001-0000-aaaaaaaa'), greaterThan(0));
      expect(await EncryptionService.decryptNote(id: note.id, encrypted: r['encrypted_content'] as String, password: pw), plain);

      // already v5: unlocking again changes nothing
      note = (await db.getNoteById(note.id))!;
      await service.sealForSync(note.copyWith(content: plain), pw);
      expect(await row(note.id), r);
    });

    test('a locked conflicted copy opens with the original id, and unlocking re-seals it for its own id', () async {
      pbkdf2Sha256 = fakeKdf;
      final sealed = utf8.decode(await sealV5('original-note1', 'loser body', pw));
      await (await db.database).insert('notes', {
        'id': 'ccopy-note1',
        'title': 'x (conflicted copy)',
        'content': '',
        'created_at': '2024-01-01T00:00:00.000',
        'updated_at': '2024-01-01T00:00:00.000',
        'is_password_protected': 1,
        'encrypted_content': sealed,
        'cipher_format': 'v5',
        'conflict_of': 'original-note1',
        'rev': '0000000000001-0000-aaaaaaaa',
      });
      final service = NotesService(DatabaseService(db));
      final note = (await db.getNoteById('ccopy-note1'))!;
      await expectLater(EncryptionService.decryptNote(id: note.id, encrypted: sealed, password: pw), throwsA(anything));
      final plain = await EncryptionService.decryptNote(
          id: note.id, encrypted: sealed, password: pw, conflictOf: note.conflictOf);
      expect(plain, 'loser body');

      await service.sealForSync(note.copyWith(content: plain), pw);
      final r = await row(note.id);
      expect(r['content'], '');
      expect(r['conflict_of'], 'original-note1');
      expect(await EncryptionService.decryptNote(id: note.id, encrypted: r['encrypted_content'] as String, password: pw),
          'loser body');
    });

    test('the legacy Android format still unlocks, and re-locking makes it syncable', () async {
      // legacy: AES-GCM with a 210000-round key from the salt column, nonce in the iv column
      final salt = EncryptionService.generateSalt();
      final key = EncryptionService.deriveKey(pw, salt);
      final iv = enc.IV.fromSecureRandom(16);
      final cipher = enc.Encrypter(enc.AES(key, mode: enc.AESMode.gcm)).encrypt('legacy body', iv: iv).base64;
      final raw = await db.database;
      await raw.insert('notes', {
        'id': 'legacy-note-0001',
        'title': 'old',
        'content': '',
        'created_at': '2024-01-01T00:00:00.000',
        'updated_at': '2024-01-01T00:00:00.000',
        'is_password_protected': 1,
        'encrypted_content': cipher,
        'encryption_salt': salt,
        'encryption_iv': iv.base64,
        'rev': '0000000000001-0000-aaaaaaaa',
      });
      final note = (await db.getNoteById('legacy-note-0001'))!;
      expect(note.cipherFormat, isNull);
      final plain = await EncryptionService.decryptNote(
          id: note.id, encrypted: note.encryptedContent!, salt: note.encryptionSalt, iv: note.encryptionIv, password: pw);
      expect(plain, 'legacy body');

      await db.updateNote(note.copyWith(content: 'legacy body edited'), password: pw);
      final r = await row(note.id);
      expect(r['cipher_format'], 'v5');
      expect(await EncryptionService.decryptNote(id: note.id, encrypted: r['encrypted_content'] as String, password: pw),
          'legacy body edited');
    }, timeout: const Timeout(Duration(minutes: 3)));
  });
}
