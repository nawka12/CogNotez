// Sync v2 meta.json, key wrapping and file encryption (docs/v5/sync-v2.md §4, §5). Pure: no I/O.
// Port of desktop-v5/src/main/sync/crypto.ts. Randomness is injectable so the fixtures in docs/v5/sync-v2-fixtures
// can use fixed salts and IVs.
import 'dart:convert';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:crypto/crypto.dart' as c;
import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart' show debugPrint;
import 'package:flutter/services.dart' show MethodChannel;

import 'format.dart';

typedef Rand = Uint8List Function(int n);

const String wrapAad = 'cognotez-sync-v2-dek';
const int iterDefault = 600000;
const int iterMin = 100000;
const int iterMax = 2000000;
const String wrongPassphrase = 'wrong passphrase';

final math.Random _secureRandom = math.Random.secure();

/// The default randomness: a cryptographically secure source.
Uint8List secureRandom(int n) => Uint8List.fromList(List<int>.generate(n, (_) => _secureRandom.nextInt(256)));

class SyncCryptoException implements Exception {
  const SyncCryptoException(this.message);

  final String message;

  @override
  String toString() => 'SyncCryptoException: $message';
}

class EncWrap {
  const EncWrap({required this.iv, required this.ct, required this.tag});

  final String iv;
  final String ct;
  final String tag;

  Map<String, dynamic> toJson() => {'iv': iv, 'ct': ct, 'tag': tag};
}

class EncInfo {
  const EncInfo({required this.iter, required this.salt, required this.wrap});

  static const String kdf = 'pbkdf2-sha256';

  final int iter;

  /// base64 of the 16-byte salt.
  final String salt;
  final EncWrap wrap;

  Map<String, dynamic> toJson() => {'kdf': kdf, 'iter': iter, 'salt': salt, 'wrap': wrap.toJson()};
}

class Meta {
  const Meta({required this.created, required this.createdBy, required this.enc});

  static const int format = 2;

  final int created;
  final String createdBy;
  final EncInfo? enc;

  Map<String, dynamic> toJson() => {
        'format': format,
        'created': created,
        'createdBy': createdBy,
        'enc': enc?.toJson(),
      };
}

/// Decodes base64 like Node's Buffer.from(s, 'base64') for canonical input, and also accepts missing padding.
Uint8List decodeB64(String s) {
  var t = s.replaceAll(RegExp(r'=+$'), '');
  final rem = t.length % 4;
  if (rem == 1) throw const FormatException('bad base64 length');
  if (rem != 0) t += '=' * (4 - rem);
  return base64.decode(t);
}

String _b64len(Object? v, int n) {
  if (v is! String) throw const SyncCryptoException('meta.json is malformed');
  try {
    if (decodeB64(v).length != n) throw const SyncCryptoException('meta.json is malformed');
  } on FormatException {
    throw const SyncCryptoException('meta.json is malformed');
  }
  return v;
}

Meta parseMeta(Uint8List bytes) {
  Object? decoded;
  try {
    decoded = jsonDecode(utf8.decode(bytes, allowMalformed: true));
  } on FormatException {
    throw const SyncCryptoException('meta.json is not valid JSON');
  }
  if (decoded is! Map<String, dynamic>) throw const SyncCryptoException('meta.json is malformed');
  final o = decoded;
  final format = o['format'];
  if (format is num && format > 2) {
    throw const SyncCryptoException('This sync location was created by a newer CogNotez. Update this app to sync with it.');
  }
  if (format != 2) throw const SyncCryptoException('This sync location uses an older sync format that CogNotez 5 cannot read.');
  final created = o['created'];
  final createdBy = o['createdBy'];
  if (!isSafeInt(created) || createdBy is! String || !deviceRe.hasMatch(createdBy)) {
    throw const SyncCryptoException('meta.json is malformed');
  }
  if (!o.containsKey('enc')) throw const SyncCryptoException('meta.json is malformed');
  final encRaw = o['enc'];
  EncInfo? enc;
  if (encRaw != null) {
    if (encRaw is! Map<String, dynamic>) throw const SyncCryptoException('meta.json is malformed');
    final w = encRaw['wrap'];
    if (encRaw['kdf'] != EncInfo.kdf || encRaw['iter'] is! num || w is! Map<String, dynamic>) {
      throw const SyncCryptoException('meta.json is malformed');
    }
    enc = EncInfo(
      iter: (encRaw['iter'] as num).toInt(),
      salt: _b64len(encRaw['salt'], 16),
      wrap: EncWrap(iv: _b64len(w['iv'], 12), ct: _b64len(w['ct'], 32), tag: _b64len(w['tag'], 16)),
    );
  }
  return Meta(created: (created as num).toInt(), createdBy: createdBy, enc: enc);
}

Uint8List serializeMeta(Meta m) => utf8Bytes(sortedJson(m.toJson()));

/// iter clamped to 100 000..2 000 000 (non-finite values use the default).
int clampIter(num iter) => iter.isFinite ? math.min(iterMax, math.max(iterMin, iter.floor())) : iterDefault;

/// PBKDF2-HMAC-SHA256 over raw password bytes.
typedef Pbkdf2Fn = Future<Uint8List> Function(List<int> password, List<int> salt, int iterations, int length);

const MethodChannel _kdfChannel = MethodChannel('cognotez/crypto');

/// The KDF every key derivation goes through. On a phone it is the native channel (600 000 rounds in pure Dart take
/// far too long); anywhere the channel is missing (host tests) it falls back to the `cryptography` package.
/// Tests may swap it.
Pbkdf2Fn pbkdf2Sha256 = _defaultPbkdf2;

Future<Uint8List> _defaultPbkdf2(List<int> password, List<int> salt, int iterations, int length) async {
  try {
    final out = await _kdfChannel.invokeMethod<Uint8List>('pbkdf2Sha256', {
      'password': Uint8List.fromList(password),
      'salt': Uint8List.fromList(salt),
      'iterations': iterations,
      'length': length,
    });
    // A channel reply is read-only on a device; callers zero the key when done, so hand them a copy.
    if (out != null && out.length == length) return Uint8List.fromList(out);
    debugPrint('kdf channel returned ${out?.length} bytes; using the Dart fallback');
  } catch (e) {
    // ponytail: any channel failure (missing plugin, no binding in host tests, native error) takes the slow path.
    debugPrint('kdf channel failed (${e.runtimeType}); using the Dart fallback');
  }
  final kdf = Pbkdf2(macAlgorithm: Hmac.sha256(), iterations: iterations, bits: length * 8);
  final key = await kdf.deriveKey(secretKey: SecretKey(password), nonce: salt);
  return Uint8List.fromList(await key.extractBytes());
}

/// KEK = PBKDF2-SHA256(passphrase, salt, clampIter(iter), 32).
Future<Uint8List> deriveKek(String passphrase, List<int> salt, num iter) =>
    pbkdf2Sha256(utf8.encode(passphrase), salt, clampIter(iter), 32);

final AesGcm _aes = AesGcm.with256bits();

Future<({Uint8List ct, Uint8List tag})> _gcmSeal(List<int> key, List<int> iv, List<int> plain, String aad) async {
  final box = await _aes.encrypt(plain, secretKey: SecretKey(key), nonce: iv, aad: utf8.encode(aad));
  return (ct: Uint8List.fromList(box.cipherText), tag: Uint8List.fromList(box.mac.bytes));
}

/// Throws when the data was tampered with, moved to another name, or sealed with another key.
Future<Uint8List> _gcmOpen(List<int> key, List<int> iv, List<int> ct, List<int> tag, String aad) async {
  final box = SecretBox(ct, nonce: iv, mac: Mac(tag));
  return Uint8List.fromList(await _aes.decrypt(box, secretKey: SecretKey(key), aad: utf8.encode(aad)));
}

/// A fresh DEK wrapped under a passphrase. The caller owns `dek`.
Future<({EncInfo enc, Uint8List dek})> newEnc(String passphrase, {Rand rand = secureRandom, int iter = iterDefault}) async {
  final salt = rand(16);
  final iv = rand(12);
  final dek = rand(32);
  final kek = await deriveKek(passphrase, salt, iter);
  try {
    final sealed = await _gcmSeal(kek, iv, dek, wrapAad);
    final enc = EncInfo(
      iter: iter,
      salt: base64.encode(salt),
      wrap: EncWrap(iv: base64.encode(iv), ct: base64.encode(sealed.ct), tag: base64.encode(sealed.tag)),
    );
    return (enc: enc, dek: dek);
  } finally {
    kek.fillRange(0, kek.length, 0);
  }
}

/// Throws [SyncCryptoException] ('wrong passphrase') when the wrap does not open.
Future<Uint8List> unwrapDek(String passphrase, EncInfo enc) async {
  final kek = await deriveKek(passphrase, decodeB64(enc.salt), enc.iter);
  try {
    final dek = await _gcmOpen(
      kek,
      decodeB64(enc.wrap.iv),
      decodeB64(enc.wrap.ct),
      decodeB64(enc.wrap.tag),
      wrapAad,
    );
    if (dek.length != 32) throw const SyncCryptoException(wrongPassphrase);
    return dek;
  } catch (_) {
    throw const SyncCryptoException(wrongPassphrase);
  } finally {
    kek.fillRange(0, kek.length, 0);
  }
}

/// iv(12) ‖ ciphertext ‖ tag(16), AES-256-GCM with AAD = the file path without `.bin` (§5).
Future<Uint8List> encryptBlob(List<int> dek, String aad, List<int> plain, {Rand rand = secureRandom}) async {
  final iv = rand(12);
  final sealed = await _gcmSeal(dek, iv, plain, aad);
  return Uint8List.fromList([...iv, ...sealed.ct, ...sealed.tag]);
}

/// Throws when the data was tampered with, moved to another name, or sealed with another key.
Future<Uint8List> decryptBlob(List<int> dek, String aad, Uint8List data) {
  if (data.length < 28) throw const SyncCryptoException('encrypted file is truncated');
  return _gcmOpen(
    dek,
    data.sublist(0, 12),
    data.sublist(12, data.length - 16),
    data.sublist(data.length - 16),
    aad,
  );
}

/// Encrypted media key: hex(HMAC-SHA256(DEK, "media:" + sha256hex)).
String mediaKey(List<int> dek, String sha) => c.Hmac(c.sha256, dek).convert(utf8.encode('media:$sha')).toString();
