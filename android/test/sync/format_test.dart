// Port of desktop-v5/tests/sync-format.test.ts, plus every vector in docs/v5/sync-v2-fixtures/names.json.
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/hlc.dart';

const String noteId = 'note-0000-aaaa';
const String devA = 'devaaaaaaaa';
const String devB = 'devbbbbbbbb';

/// An edit rev: ms offset, counter, device.
String rev(int ms, [String dev = devA, int counter = 0]) =>
    '${(1791860000000 + ms).toString().padLeft(13, '0')}-${counter.toRadixString(36).padLeft(4, '0')}-$dev';

NoteRev note(String r, List<String> parents, {String? title, String? body, List<String>? tags, bool? pinned, bool? archived,
    int? trashedAt, int? createdAt, int? updatedAt, bool? locked, String? cipher, String? cipherFormat, List<String>? media,
    String? conflictOf}) {
  final device = r.split('-')[2].split('~')[0];
  return NoteRev(
    id: noteId,
    rev: r,
    parents: [...parents]..sort(),
    device: device,
    deviceName: device,
    title: title ?? 'Title',
    body: body ?? 'Body',
    tags: tags ?? ['a'],
    pinned: pinned ?? false,
    archived: archived ?? false,
    trashedAt: trashedAt,
    createdAt: createdAt ?? 1791860000000,
    updatedAt: updatedAt ?? 1791860000000 + int.parse(r.substring(9, 13)),
    locked: locked ?? false,
    cipher: cipher,
    cipherFormat: cipherFormat,
    media: media ?? [],
    conflictOf: conflictOf,
  );
}

Tombstone tomb(String r, List<String> parents) {
  final device = r.split('-')[2];
  return Tombstone(id: noteId, rev: r, parents: [...parents]..sort(), device: device, deviceName: device);
}

Map<String, dynamic> _readJson(String path) =>
    jsonDecode(File(path).readAsStringSync()) as Map<String, dynamic>;

void main() {
  final r1 = rev(1);
  final r2 = rev(2, devB);
  final m = mergeRev([r1, r2]);

  group('sortedJson string escaping (matches JavaScript JSON.stringify)', () {
    test('escapes controls, quotes, backslashes and lone surrogates like JS', () {
      const input = '\u0000\u001f"\\\n\t\b\f\r é\u{1f600}\ud800';
      // Output of JSON.stringify on the same string in Node.
      const js = r'"\u0000\u001f\"\\\n\t\b\f\r é😀\ud800"';
      expect(sortedJson(input), js);
    });

    test('keeps U+2028, U+2029 and DEL literal; sorts keys by UTF-16 code unit', () {
      expect(sortedJson('  \u007f'), '"  \u007f"');
      expect(sortedJson({'b': 1, 'a': [true, null, 1.5], 'B': 'x'}), '{"B":"x","a":[true,null,1.5],"b":1}');
    });
  });

  group('sync names', () {
    test('round-trips object and media names', () {
      for (final (r, parents) in [(r1, <String>[]), (r2, [r1]), (m, [r1, r2]), (mergeRev([m, r1]), [r1, m])]) {
        for (final enc in [false, true]) {
          final name = objectName(noteId, r, parents, enc);
          final p = parseObjectName(name)!;
          expect(p.name, name);
          expect(p.id, noteId);
          expect(p.rev, r);
          expect(p.parents, ([...parents]..sort()));
          expect(p.encrypted, enc);
        }
      }
      expect(objectName(noteId, r1, [], false), 'objects/n.$noteId.$r1.0.json');
      expect(objectName(noteId, m, [r2, r1], true), 'objects/n.$noteId.$m.$r1+$r2.bin');
      final h = 'ab' * 32;
      expect(parseMediaName(mediaName(h, false))!.key, h);
      expect(parseMediaName(mediaName(h, false))!.encrypted, false);
      expect(parseMediaName(mediaName(h, true))!.encrypted, true);
    });

    test('rejects malformed names', () {
      final ok = 'objects/n.$noteId.$r2.$r1.json';
      expect(parseObjectName(ok), isNotNull);
      final bad = [
        ok.replaceFirst('objects/', 'media/'), ok.replaceFirst('.json', '.txt'), '$ok.tmp', '.syncthing.$ok',
        ok.replaceFirst('n.', 'note.'),
        'objects/n.short.$r2.$r1.json', // id too short
        'objects/n.$noteId.${r2.toUpperCase()}.$r1.json',
        'objects/n.$noteId.$r2.$r1+$r1.json', // duplicate parents
        'objects/n.$noteId.$r2.$r2+$r1.json', // unsorted
        'objects/n.$noteId.$m.$r1+$r2+${rev(3)}.json', // three parents
        'objects/n.$noteId.$r1.$r1.json', // own parent
        'objects/n.$noteId.${r1.replaceFirst(devA, 'dev')}.0.json', // device id too short
        'objects/n.$noteId.$r1~12345678~abcdef01.0.json', // nested merge rev
        'objects/n.$noteId.$r1.0.sync-conflict-20261013.json',
        'objects/n.$noteId (conflicted copy).$r1.0.json',
        'objects/../n.$noteId.$r1.0.json', '', 'meta.json',
      ];
      for (final b in bad) {
        expect(parseObjectName(b), isNull, reason: b);
      }
      for (final b in ['media/m.${'AB' * 32}', 'media/m.${'ab' * 31}', 'media/m.${'ab' * 32}.json', 'objects/m.${'ab' * 32}']) {
        expect(parseMediaName(b), isNull, reason: b);
      }
    });

    test('a merge rev sorts after all of its parents, never nests, and is a function of the parent set', () {
      // Device ids that are prefixes of each other, counters near the carry, and parents that are merges themselves.
      final devs = [devA, '${devA}0', '${devA}zz', devB, 'z' * 32, '00000000'];
      final counters = [0, 1, 1294, 1295, 36 * 36 * 36 * 36 - 2, 36 * 36 * 36 * 36 - 1];
      var x = 12345;
      int rnd(int n) {
        x = (x * 1103515245 + 12345) & 0xFFFFFFFF;
        return x % n;
      }

      final pool = [r1, r2];
      for (var i = 0; i < 400; i++) {
        final fresh = rev(rnd(3), devs[rnd(devs.length)], counters[rnd(counters.length)]);
        final ps = {pool[rnd(pool.length)], rnd(2) == 1 ? fresh : pool[rnd(pool.length)]}.toList();
        if (ps.length < 2) continue;
        final mr = mergeRev(ps);
        expect(revRe.hasMatch(mr), isTrue, reason: mr);
        expect(mr.split('~'), hasLength(2));
        for (final p in ps) {
          expect(mr.compareTo(p) > 0, isTrue, reason: '$mr > $p');
        }
        expect(mergeRev(ps.reversed.toList()), mr);
        // Every device's next local rev after reading the merge rev sorts after it.
        expect(Hlc('devcccccccc', () => 0).receive(mr).compareTo(mr) > 0, isTrue);
        pool..add(mr)..add(fresh);
      }
      expect(m.startsWith('$r2~'), isTrue);
      expect(mergeRev([r1, r2, rev(3)]).substring(mergeRev([r1, r2, rev(3)]).length - 8), isNot(m.substring(m.length - 8)));
    });

    test('a merge over a merge prefixes the HLC successor of its edit part, carrying zzzz into the next ms', () {
      const top = '1791860000000-zzzz-$devA';
      final low = rev(0, devB, 5); // 1791860000000-0005-devbbbbbbbb, below top
      final m1 = mergeRev([low, top]);
      expect(m1.startsWith('$top~'), isTrue);
      final m2 = mergeRev([m1, low]);
      expect(m2.startsWith('1791860000001-0000-$devA~'), isTrue); // the carry path of bump()
      expect(m2.compareTo(m1) > 0, isTrue);
      expect(mergeRev([mergeRev([r1, r2]), r1]).startsWith('${rev(2, devB, 1)}~'), isTrue); // the plain counter + 1
      expect(copyId(noteId, r1), matches(RegExp(r'^c[0-9a-f]{31}$')));
    });

    test('edit revs stay below 9e12 ms; a merge rev prefix may carry to it and is still valid', () {
      const atMax = '8999999999999-zzzz-$devA';
      const low = '8999999999999-0001-$devB';
      expect(revRe.hasMatch(atMax), isTrue);
      expect(revRe.hasMatch('9000000000000-0000-$devA'), isFalse);
      expect(parseObjectName('objects/n.$noteId.9000000000000-0000-$devA.0.json'), isNull);
      final mr = mergeRev([mergeRev([low, atMax]), low]); // bump(atMax) carries into 9000000000000
      expect(mr.startsWith('9000000000000-0000-$devA~'), isTrue);
      expect(parseObjectName(objectName(noteId, mr, [mergeRev([low, atMax]), low], false)), isNotNull);
    });

    test('keeps names under 255 bytes at the maximum sizes', () {
      String longRev(int ms, int c) => '${1791860000000 + ms}-${c.toRadixString(36).padLeft(4, '0')}-${'z' * 32}';
      final a = mergeRev([longRev(1, 0), longRev(2, 0)]);
      final b = mergeRev([longRev(3, 0), a]);
      final name = objectName('x' * 64, mergeRev([a, b]), [a, b], false);
      expect(name.length - 'objects/'.length, lessThanOrEqualTo(255));
    });
  });

  group('sync objects', () {
    final valid = note(r2, [r1], tags: ['a', 'b/c'], media: ['ab' * 32]);
    Map<String, dynamic> json(RevObject o) => o.toJson();
    RevObject parse(Map<String, dynamic> o, [String? name]) =>
        parseObject(utf8Bytes(sortedJson(o)), parseObjectName(name ?? objectName(noteId, r2, [r1], false))!);

    test('round-trips valid notes and tombstones', () {
      final parsed = parseObject(serialize(valid), parseObjectName(objectName(noteId, r2, [r1], false))!);
      expect(parsed.toJson(), json(valid));
      final t = tomb(r2, [r1]);
      expect(parse(json(t)).toJson(), json(t));
      final locked = note(r2, [r1],
          locked: true, body: '', cipher: base64.encode(utf8.encode('{"v":5}')), cipherFormat: 'v5');
      expect(parse(json(locked)).toJson(), json(locked));
    });

    test('rejects objects that do not match their name or the field rules', () {
      final cases = <String, Map<String, dynamic>>{
        'wrongId': {'id': 'other-note-id'},
        'wrongRev': {'rev': r1},
        'wrongParents': {'parents': []},
        'version': {'v': 3},
        'device': {'device': 'BAD'},
        'lockedBody': {'locked': true, 'body': 'plain', 'cipher': 'AAAA', 'cipherFormat': 'v5'},
        'cipherNoLock': {'cipher': 'AAAA'},
        'format': {'locked': true, 'body': '', 'cipher': 'AAAA', 'cipherFormat': 'v9'},
        'tagSlash': {'tags': ['/x']},
        'tagDup': {'tags': ['A', 'a']},
        'tagUntrimmed': {'tags': [' a']},
        'tooManyTags': {'tags': List.generate(51, (i) => 't$i')},
        'title': {'title': 'x' * 1001},
        'media': {'media': ['nothex']},
        'conflictOf': {'conflictOf': 'bad id!'},
        'createdAt': {'createdAt': -1},
        'pinned': {'pinned': 'yes'},
      };
      for (final entry in cases.entries) {
        expect(() => parse({...json(valid), ...entry.value}), throwsA(isA<InvalidObjectException>()), reason: entry.key);
      }
      expect(() => parseObject(utf8Bytes('not json'), parseObjectName(objectName(noteId, r2, [r1], false))!),
          throwsA(isA<InvalidObjectException>()));
    });

    test('canonical content is stable, sorted, and ignores rev/parents/device/deviceName/updatedAt', () {
      final a = note(r2, [r1]);
      final b = note(rev(9, devB), [], updatedAt: 1);
      expect(canonical(a), canonical(b));
      expect(contentHash(a), contentHash(b));
      expect(
        canonical(a),
        '{"archived":false,"body":"Body","cipher":null,"cipherFormat":null,"conflictOf":null,"createdAt":1791860000000,'
        '"deleted":false,"id":"note-0000-aaaa","locked":false,"media":[],"pinned":false,"tags":["a"],"title":"Title",'
        '"trashedAt":null,"v":2}',
      );
      expect(contentHash(note(r2, [r1], title: 'Other')) == contentHash(a), isFalse);
    });
  });

  group('names.json fixture', () {
    final fx = _readJson('../docs/v5/sync-v2-fixtures/names.json');
    final valid = fx['valid'] as Map<String, dynamic>;

    test('every valid object name parses to the listed fields and rebuilds exactly', () {
      final objects = valid['objects'] as List<dynamic>;
      expect(objects, isNotEmpty);
      for (final o in objects.cast<Map<String, dynamic>>()) {
        final p = parseObjectName(o['name'] as String);
        expect(p, isNotNull, reason: o['name'] as String);
        expect(p!.toJson(), o);
        expect(objectName(p.id, p.rev, p.parents, p.encrypted), o['name']);
      }
    });

    test('every valid media name parses to the listed fields', () {
      for (final mo in (valid['media'] as List<dynamic>).cast<Map<String, dynamic>>()) {
        final p = parseMediaName(mo['name'] as String);
        expect(p, isNotNull, reason: mo['name'] as String);
        expect({'name': mo['name'], 'key': p!.key, 'encrypted': p.encrypted}, mo);
        expect(mediaName(p.key, p.encrypted), mo['name']);
      }
    });

    test('every invalid name is rejected', () {
      for (final i in (fx['invalid'] as List<dynamic>).cast<Map<String, dynamic>>()) {
        final n = i['name'] as String;
        expect(parseObjectName(n) ?? parseMediaName(n), isNull, reason: '${i['why']}: $n');
      }
    });

    test('merge revs and conflicted copy ids match', () {
      for (final mr in (fx['mergeRevs'] as List<dynamic>).cast<Map<String, dynamic>>()) {
        final parents = (mr['parents'] as List<dynamic>).cast<String>();
        expect(([...parents]..sort()).join('+'), mr['hashInput']);
        expect(mergeRev(parents), mr['rev']);
      }
      for (final ci in (fx['copyIds'] as List<dynamic>).cast<Map<String, dynamic>>()) {
        final noteIdV = ci['noteId'] as String;
        final losing = ci['losingRev'] as String;
        expect('$noteIdV:$losing', ci['input']);
        expect(copyId(noteIdV, losing), ci['id']);
      }
    });
  });
}

/// Test-only alias so the port reads like the TS test.
final RegExp revRe = RegExp(r'^(?:[0-8]\d{12}-[0-9a-z]{4}-[a-z0-9]{8,32}|\d{13}-[0-9a-z]{4}-[a-z0-9]{8,32}~[0-9a-f]{8})$');
