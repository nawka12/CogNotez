// Reproduces every vector in docs/v5/sync-v2-fixtures/crypto.json (KDF, meta.json, object and media encryption).
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:cognotez/sync/crypto.dart';
import 'package:cognotez/sync/format.dart';

Uint8List _hex(String h) =>
    Uint8List.fromList(List.generate(h.length ~/ 2, (i) => int.parse(h.substring(2 * i, 2 * i + 2), radix: 16)));

String _toHex(List<int> b) => b.map((x) => x.toRadixString(16).padLeft(2, '0')).join();

/// Deterministic "random" bytes: each call returns the next buffer given, and checks its length.
Rand fixed(List<String> hexes) {
  final queue = hexes.map(_hex).toList();
  return (int n) {
    final b = queue.removeAt(0);
    if (b.length != n) throw StateError('fixture rand: wanted $n bytes, have ${b.length}');
    return b;
  };
}

void main() {
  final fx = jsonDecode(File('../docs/v5/sync-v2-fixtures/crypto.json').readAsStringSync()) as Map<String, dynamic>;
  const timeout = Timeout(Duration(minutes: 10));

  test('KDF: KEK derivation and the iteration clamp', timeout: timeout, () async {
    for (final k in (fx['kdf'] as List<dynamic>).cast<Map<String, dynamic>>()) {
      final iter = k['iter'] as int;
      expect(clampIter(iter), k['iterUsed'], reason: 'clamp of $iter');
      final kek = await deriveKek(k['passphrase'] as String, _hex(k['salt'] as String), iter);
      expect(_toHex(kek), k['kek'], reason: k['passphrase'] as String);
    }
  });

  test('meta.json: unwrap, wrong passphrase, and re-creation from fixed randomness', timeout: timeout, () async {
    final meta = fx['meta'] as Map<String, dynamic>;
    final passphrase = meta['passphrase'] as String;
    expect(wrapAad, meta['wrapAad']);

    final parsed = parseMeta(utf8Bytes(meta['json'] as String));
    expect(sortedJson(parsed.toJson()), meta['json']);
    expect(_toHex(await unwrapDek(passphrase, parsed.enc!)), meta['dek']);
    await expectLater(
      unwrapDek(meta['wrongPassphrase'] as String, parsed.enc!),
      throwsA(isA<SyncCryptoException>().having((e) => e.message, 'message', wrongPassphrase)),
    );

    // Same salt, IV and DEK as the fixture: the wrap and the whole meta.json are reproduced byte for byte.
    final kdf = (fx['kdf'] as List<dynamic>).first as Map<String, dynamic>;
    final r = await newEnc(
      passphrase,
      rand: fixed([kdf['salt'] as String, _wrapIv, meta['dek'] as String]),
      iter: 100000,
    );
    expect(_toHex(r.dek), meta['dek']);
    final rebuilt = Meta(created: parsed.created, createdBy: parsed.createdBy, enc: r.enc);
    expect(sortedJson(rebuilt.toJson()), meta['json']);
    expect(serializeMeta(rebuilt), utf8Bytes(meta['json'] as String));
  });

  test('object: name, AAD, plaintext serialization and AES-GCM blob', timeout: timeout, () async {
    final o = fx['object'] as Map<String, dynamic>;
    final dek = _hex(o['dek'] as String);
    final name = o['name'] as String;
    final plaintext = o['plaintext'] as String;

    final p = parseObjectName(name)!;
    expect(p.encrypted, isTrue);
    expect(objectName(p.id, p.rev, p.parents, true), name);
    expect(aadOf(name), o['aad']);
    // The plaintext is the object's canonical serialization, and it parses back against its name.
    final obj = parseObject(utf8Bytes(plaintext), p);
    expect(serialize(obj), utf8Bytes(plaintext));

    final blob = await encryptBlob(dek, aadOf(name), utf8Bytes(plaintext), rand: fixed([o['iv'] as String]));
    expect(base64.encode(blob), o['blob']);
    final opened = await decryptBlob(dek, aadOf(name), base64.decode(o['blob'] as String));
    expect(opened, utf8Bytes(plaintext));
    await expectLater(decryptBlob(dek, aadOf(name.replaceFirst(p.rev, '1791860003000-0000-devaaaaaaaa')),
        base64.decode(o['blob'] as String)), throwsA(anything));
  });

  test('media: content key, names and AES-GCM blob', timeout: timeout, () async {
    final m = fx['media'] as Map<String, dynamic>;
    final dek = _hex(m['dek'] as String);
    final plain = _hex(m['plaintext'] as String);
    final sha = m['sha256'] as String;
    expect(sha256hex(plain), sha);
    expect(m['hmacInput'], 'media:$sha');
    final key = mediaKey(dek, sha);
    expect(mediaName(key, true), m['name']);
    expect(parseMediaName(m['name'] as String)!.encrypted, isTrue);
    expect(aadOf(m['name'] as String), m['aad']);
    expect(mediaName(sha, false), m['plaintextName']);

    final blob = await encryptBlob(dek, m['aad'] as String, plain, rand: fixed([m['iv'] as String]));
    expect(base64.encode(blob), m['blob']);
  });

  test('KDF over the native channel: the key comes back writable although the reply is read-only', () async {
    TestWidgetsFlutterBinding.ensureInitialized();
    const codec = StandardMethodCodec();
    final messenger = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    // On a phone the engine hands the reply over in a read-only buffer, so the Uint8List decoded from it is read-only.
    messenger.setMockMessageHandler('cognotez/crypto', (msg) async {
      final reply = codec.encodeSuccessEnvelope(Uint8List(32)..fillRange(0, 32, 7));
      // ignore: sdk_version_since
      return reply.buffer.asUint8List(reply.offsetInBytes, reply.lengthInBytes).asUnmodifiableView().buffer.asByteData();
    });
    addTearDown(() => messenger.setMockMessageHandler('cognotez/crypto', null));
    final key = await pbkdf2Sha256([1], [2], 1, 32);
    expect(key, List.filled(32, 7)); // the channel answered (no fallback)
    key.fillRange(0, key.length, 0); // every caller zeroes its key: this threw on the phone and failed every unlock
  });
}

const String _wrapIv = 'a0a1a2a3a4a5a6a7a8a9aaab';
