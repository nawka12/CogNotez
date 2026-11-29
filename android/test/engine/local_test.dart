// The Android <-> revision object mapping in lib/sync/local.dart.
import 'package:cognotez/sync/format.dart';
import 'package:flutter_test/flutter_test.dart';

import 'harness.dart';

void main() {
  setUpAll(useSyncTestEnv);
  tearDown(cleanupDevices);

  test('an object built from Android data passes the desktop validator; odd tags and long titles are sanitized', () async {
    final a = await makeDevice('alpha', MemoryRemote());
    final long = '😀' * 600; // 1200 UTF-16 units
    final id = await a.create(title: long, body: 'b', tags: ['Work', 'work', ' padded ', '/bad', 'a//b', 'ok/deep', '', 'x' * 101]);
    final o = (await a.local.dirty('alpha')).single;
    expect(o.title.length, lessThanOrEqualTo(1000));
    expect(o.tags, [' padded '.trim(), 'Work', 'ok/deep']..sort());
    final bytes = serialize(o);
    final parsed = parseObject(bytes, parseObjectName(objectName(id, o.rev, o.parents, false))!) as NoteRev;
    expect(contentHash(parsed), contentHash(o));
  });

  test('timestamps round-trip exactly, so base_hash stays stable after an apply', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('alpha', remote);
    final b = await makeDevice('bravo', remote);
    final id = await a.create(title: 't', body: 'x');
    await settle([a, b], remote);
    final oa = (await a.local.toObject(await a.db.database, id, 'alpha'))!;
    final ob = (await b.local.toObject(await b.db.database, id, 'bravo'))!;
    expect([ob.createdAt, ob.updatedAt], [oa.createdAt, oa.updatedAt]);
    expect(contentHash(ob), contentHash(oa));
    expect((await b.local.dirty('bravo')), isEmpty);
  });

  test('a legacy locked note (no v4/v5 envelope) is never uploaded; a v5 one is, as ciphertext', () async {
    final remote = MemoryRemote();
    final a = await makeDevice('alpha', remote);
    final id = await a.create(title: 'old lock', body: '');
    final db = await a.db.database;
    await db.update('notes',
        {'is_password_protected': 1, 'encrypted_content': 'bGVnYWN5', 'encryption_salt': 'c2FsdA==', 'encryption_iv': 'aXY='},
        where: 'id = ?', whereArgs: [id]);
    expect(await a.local.dirty('alpha'), isEmpty);
    await a.sync();
    expect(remote.files.keys.where((k) => k.startsWith('objects/')), isEmpty);

    await db.update('notes', {'cipher_format': 'v5', 'encrypted_content': '{"v":5,"kdf":"pbkdf2-sha256"}'}, where: 'id = ?', whereArgs: [id]);
    final o = (await a.local.dirty('alpha')).single;
    expect([o.locked, o.body, o.cipherFormat], [true, '', 'v5']);
  });
}
