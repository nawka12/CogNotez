// Locked-note crypto (docs/v5/sync-v2.md §5). Port of desktop-v5/src/main/crypto/notecrypto.ts.
//
// v4 (read only): the cipher is the UTF-8 JSON { v:1, alg:'AES-256-GCM', kdf:'PBKDF2-SHA256', iter, salt, iv, ct, tag }
//   (binary fields base64); key = PBKDF2-SHA256(password UTF-8, salt, iter, 32); AES-256-GCM, 12-byte IV, 16-byte
//   tag, no AAD; plaintext = UTF-8 JSON {content}. A missing `iter` means 210000.
// v5 (read/write): { v:5, kdf:'pbkdf2-sha256', iter:600000, salt, iv, ct, tag }, AAD = UTF-8 of the note id,
//   plaintext = UTF-8 JSON {body}. Fresh 16-byte salt and 12-byte IV for every seal.
import 'dart:convert';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart' show debugPrint;

import 'crypto.dart' show Rand, decodeB64, pbkdf2Sha256, secureRandom;
import 'format.dart' show sortedJson;

const int v5Iter = 600000;
const int _v4DefaultIter = 210000;
const String wrongPassword = 'wrong password';

/// Every failure while opening reads the same, so nothing says which step failed.
class WrongPasswordException implements Exception {
  const WrongPasswordException();

  @override
  String toString() => wrongPassword;
}

Never _wrong() => throw const WrongPasswordException();

class Envelope {
  const Envelope(
      {required this.iter,
      required this.salt,
      required this.iv,
      required this.ct,
      required this.tag});

  final int iter;
  final Uint8List salt;
  final Uint8List iv;
  final Uint8List ct;
  final Uint8List tag;
}

final AesGcm _aes = AesGcm.with256bits();

int _clamp(num n, int lo, int hi) => n.floor().clamp(lo, hi);

/// 'v4' or 'v5' for a stored envelope text, null for anything else (e.g. the legacy Android format).
String? cipherFormatOf(String? encrypted) {
  if (encrypted == null || !encrypted.trimLeft().startsWith('{')) return null;
  try {
    final o = jsonDecode(encrypted);
    if (o is! Map) return null;
    if (o['v'] == 1 && o['alg'] == 'AES-256-GCM') return 'v4';
    if (o['v'] == 5 && o['kdf'] == 'pbkdf2-sha256') return 'v5';
  } catch (_) {}
  return null;
}

/// The envelope comes from a file, so nothing in it is trusted: shapes, sizes and `iter` are all checked.
Envelope parseEnvelope(Uint8List cipher, String? format) {
  try {
    final o = jsonDecode(utf8.decode(cipher));
    if (o is! Map) _wrong();
    int iter;
    if (format == 'v4') {
      if (o['v'] != 1 || o['alg'] != 'AES-256-GCM') _wrong();
      final n = o['iter'];
      iter = n is num && n != 0 && n.isFinite
          ? _clamp(n, 10000, 2000000)
          : _v4DefaultIter;
    } else if (format == 'v5') {
      if (o['v'] != 5 || o['kdf'] != 'pbkdf2-sha256') _wrong();
      final n = o['iter'];
      iter = n is num && n.isFinite ? _clamp(n, 100000, 2000000) : v5Iter;
    } else {
      _wrong();
    }
    Uint8List b64(Object? v) => v is String ? decodeB64(v) : _wrong();
    final env = Envelope(
        iter: iter,
        salt: b64(o['salt']),
        iv: b64(o['iv']),
        ct: b64(o['ct']),
        tag: b64(o['tag']));
    if (env.iv.length != 12 || env.tag.length != 16 || env.salt.length < 8) {
      _wrong();
    }
    return env;
  } catch (e) {
    debugPrint('notecrypto: envelope ($format) does not parse: ${e.runtimeType}');
    _wrong();
  }
}

Future<String> _gcmOpen(Envelope env, List<int> key, List<int> aad) async {
  try {
    final box = SecretBox(env.ct, nonce: env.iv, mac: Mac(env.tag));
    return utf8
        .decode(await _aes.decrypt(box, secretKey: SecretKey(key), aad: aad));
  } catch (_) {
    _wrong();
  }
}

/// v5 AAD candidates: the note id first, then (for a sync conflicted copy, §8) the id of the note it was split from.
Future<String> _openAad(Envelope env, List<int> key, List<String> ids) async {
  for (final id in ids.take(ids.length - 1)) {
    try {
      return await _gcmOpen(env, key, utf8.encode(id));
    } on WrongPasswordException {
      // try the next id
    }
  }
  return _gcmOpen(env, key, utf8.encode(ids.isEmpty ? '' : ids.last));
}

/// Decrypts with a password. Throws [WrongPasswordException] for anything that does not open.
Future<String> openWithPassword(
    Uint8List cipher, String? format, List<String> ids, String password) async {
  final env = parseEnvelope(cipher, format);
  final key = await pbkdf2Sha256(utf8.encode(password), env.salt, env.iter, 32);
  try {
    final text = format == 'v5'
        ? await _openAad(env, key, ids)
        : await _gcmOpen(env, key, const []);
    final field =
        (jsonDecode(text) as Map)[format == 'v5' ? 'body' : 'content'];
    return field is String ? field : _wrong();
  } catch (e) {
    debugPrint('notecrypto: $format envelope does not open (iter ${env.iter}, ${ids.length} AAD ids): ${e.runtimeType}');
    _wrong();
  } finally {
    key.fillRange(0, key.length, 0);
  }
}

/// Encrypts a body as a v5 envelope (UTF-8 JSON bytes). [rand] and [iter] are injectable for tests.
Future<Uint8List> sealV5(String id, String body, String password,
    {Rand rand = secureRandom, int iter = v5Iter}) async {
  final salt = rand(16);
  final iv = rand(12);
  final key = await pbkdf2Sha256(utf8.encode(password), salt, iter, 32);
  try {
    final box = await _aes.encrypt(utf8.encode(sortedJson({'body': body})),
        secretKey: SecretKey(key), nonce: iv, aad: utf8.encode(id));
    return Uint8List.fromList(utf8.encode(jsonEncode({
      'v': 5,
      'kdf': 'pbkdf2-sha256',
      'iter': iter,
      'salt': base64.encode(salt),
      'iv': base64.encode(iv),
      'ct': base64.encode(box.cipherText),
      'tag': base64.encode(box.mac.bytes),
    })));
  } finally {
    key.fillRange(0, key.length, 0);
  }
}
