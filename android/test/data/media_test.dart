import 'dart:typed_data';

import 'package:cognotez/sync/media.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  final hash = 'ab' * 32;

  test('sniffMime: magic bytes first, then the extension', () {
    expect(sniffMime(Uint8List.fromList([0x89, 0x50, 0x4e, 0x47, 1, 2]), 'x.bin'), 'image/png');
    expect(sniffMime(Uint8List.fromList([0xff, 0xd8, 0xff, 0xe0])), 'image/jpeg');
    expect(sniffMime(Uint8List.fromList([0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d])), 'video/mp4');
    expect(sniffMime(Uint8List.fromList([1, 2, 3]), 'clip.WEBM'), 'video/webm');
    expect(sniffMime(Uint8List.fromList([1, 2, 3]), 'mystery'), 'application/octet-stream');
    expect(extForMime('image/jpeg'), '.jpg');
    expect(extForMime('application/octet-stream'), '');
  });

  test('refs: hashes stay, known old ids become hashes, unknown ids are left alone', () {
    final ids = {'abc123': hash};
    const body = 'a cognotez-media://abc123 b cognotez-media:///abc123.png c cognotez-media://zzz999';
    expect(rewriteMediaRefs(body, ids), 'a cognotez-media://$hash b cognotez-media://$hash.png c cognotez-media://zzz999');
    expect(rewriteMediaRefs('cognotez-media://${hash.toUpperCase()}', ids), 'cognotez-media://$hash');
    expect(mediaRefs(body, ids), {hash});
    expect(mediaRefs('cognotez-media://$hash cognotez-media://zzz999', const {}), {hash});
  });
}
