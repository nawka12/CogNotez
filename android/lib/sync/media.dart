// Content-addressed media helpers: refs in note bodies and mime sniffing.
// Port of the pure parts of desktop-v5/src/main/media.ts (docs/v5/sync-v2.md §5).
import 'dart:convert';
import 'dart:typed_data';

/// `cognotez-media://<token>` or `cognotez-media:///<token>`. The token is a sha256 (v5) or an old Android/v4 id.
final RegExp mediaRefRe = RegExp(r'cognotez-media:///?([A-Za-z0-9_-]+)');
final RegExp _hashRe = RegExp(r'^[0-9a-f]{64}$');

const Map<String, String> _extMime = {
  'png': 'image/png',
  'jpg': 'image/jpeg',
  'jpeg': 'image/jpeg',
  'gif': 'image/gif',
  'webp': 'image/webp',
  'avif': 'image/avif',
  'svg': 'image/svg+xml',
  'mp4': 'video/mp4',
  'm4v': 'video/mp4',
  'webm': 'video/webm',
  'mov': 'video/quicktime',
  'mp3': 'audio/mpeg',
  'ogg': 'audio/ogg',
  'oga': 'audio/ogg',
  'wav': 'audio/wav',
  'm4a': 'audio/mp4',
  'pdf': 'application/pdf',
  'ogv': 'video/ogg',
};

const Map<String, String> _mimeExt = {
  'image/png': '.png',
  'image/jpeg': '.jpg',
  'image/gif': '.gif',
  'image/webp': '.webp',
  'image/avif': '.avif',
  'image/svg+xml': '.svg',
  'video/mp4': '.mp4',
  'video/webm': '.webm',
  'video/quicktime': '.mov',
  'video/ogg': '.ogv',
  'audio/mpeg': '.mp3',
  'audio/ogg': '.ogg',
  'audio/wav': '.wav',
  'audio/mp4': '.m4a',
  'application/pdf': '.pdf',
};

/// The file extension (with dot) a stored media file gets for [mime], or '' when unknown.
String extForMime(String mime) => _mimeExt[mime] ?? '';

bool isMediaHash(String s) => _hashRe.hasMatch(s);

String _ascii(Uint8List b, int from, int to) => String.fromCharCodes(b.sublist(
    from < b.length ? from : b.length, to < b.length ? to : b.length));

/// Magic bytes first, then the file extension (desktop's `sniffMime` without the caller hint).
String sniffMime(Uint8List b, [String name = '']) {
  bool at(int i, int v) => b.length > i && b[i] == v;
  if (at(0, 0x89) && _ascii(b, 1, 4) == 'PNG') return 'image/png';
  if (at(0, 0xff) && at(1, 0xd8) && at(2, 0xff)) return 'image/jpeg';
  if (_ascii(b, 0, 4) == 'GIF8') return 'image/gif';
  if (_ascii(b, 0, 4) == 'RIFF') {
    if (_ascii(b, 8, 12) == 'WEBP') return 'image/webp';
    if (_ascii(b, 8, 12) == 'WAVE') return 'audio/wav';
  }
  if (_ascii(b, 4, 8) == 'ftyp') {
    final brand = _ascii(b, 8, 12);
    if (brand == 'avif' || brand == 'avis') return 'image/avif';
    if (brand == 'M4A ') return 'audio/mp4';
    if (brand == 'qt  ') return 'video/quicktime';
    return 'video/mp4';
  }
  if (at(0, 0x1a) && at(1, 0x45) && at(2, 0xdf) && at(3, 0xa3)) {
    return 'video/webm';
  }
  if (_ascii(b, 0, 4) == 'OggS') return 'audio/ogg';
  if (_ascii(b, 0, 3) == 'ID3' ||
      (at(0, 0xff) && b.length > 1 && (b[1] & 0xe0) == 0xe0)) {
    return 'audio/mpeg';
  }
  if (_ascii(b, 0, 4) == '%PDF') return 'application/pdf';
  if (RegExp(r'<svg[\s>]').hasMatch(_ascii(b, 0, 1024))) return 'image/svg+xml';
  final dot = name.lastIndexOf('.');
  return _extMime[dot < 0 ? '' : name.substring(dot + 1).toLowerCase()] ??
      'application/octet-stream';
}

/// `cognotez-media://<oldId>` -> `cognotez-media://<sha256>` for every id in [oldIds]; other refs stay as they are.
String rewriteMediaRefs(String body, Map<String, String> oldIds) =>
    body.replaceAllMapped(mediaRefRe, (m) {
      final token = m[1]!;
      final hash = isMediaHash(token.toLowerCase())
          ? token.toLowerCase()
          : oldIds[token];
      return hash == null ? m[0]! : 'cognotez-media://$hash';
    });

/// sha256 hashes of every media ref in a body (old ids resolved through [oldIds]).
Set<String> mediaRefs(String body, Map<String, String> oldIds) => {
      for (final m in mediaRefRe.allMatches(body))
        if (isMediaHash(m[1]!.toLowerCase()))
          m[1]!.toLowerCase()
        else if (oldIds[m[1]!] != null)
          oldIds[m[1]!]!,
    };

/// Parses the settings value that holds the old id -> sha256 map.
Map<String, String> parseIdMap(String? json) {
  if (json == null) return {};
  try {
    return (jsonDecode(json) as Map)
        .map((k, v) => MapEntry(k as String, v as String));
  } catch (_) {
    return {};
  }
}
