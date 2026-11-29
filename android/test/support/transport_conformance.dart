// The Transport contract (port of desktop-v5/tests/sync-transport-conformance.ts), shared by every transport's tests.
// `make()` must return a new instance (a "device") over the same remote each time it is called. Names are spec-valid
// and unique per test, so a remote shared across tests is fine.
import 'dart:typed_data';

import 'package:cognotez/sync/transport.dart';
import 'package:flutter_test/flutter_test.dart';

Uint8List enc(String s) => Uint8List.fromList(s.codeUnits);

// Merge rev of R1 and R2: mergeRev([R1, R2]) from desktop-v5/src/main/sync/format.ts. Hard-coded: the top parent is R2
// (an edit rev), so the prefix is R2, then "~" and the first 8 hex of sha256('R1+R2') (computed with package:crypto).
const _r1 = '1791860000001-0000-devaaaaaaaa';
const _r2 = '1791860000002-0000-devbbbbbbbb';
const _m = '1791860000002-0000-devbbbbbbbb~bdd7485f';

/// A root revision of note `id` (ids are [A-Za-z0-9_-]{8,64}).
String obj(String id, [String ext = 'json']) => 'objects/n.$id.$_r1.0.$ext';
String media(String byte) => 'media/m.${byte * 32}';

void expectEntry(List<RemoteEntry> added, String name, int size) {
  expect(added.where((e) => e.name == name && e.size == size), hasLength(1), reason: 'entry $name ($size) in $added');
}

class ConformanceOptions {
  /// list(cursor) after a full listing is incremental (full: false) and reports removals.
  final bool incremental;

  /// Concurrent creates of one name yield exactly one 'created' (folder, memory). Drive may duplicate (§10).
  final bool atomicCreate;

  const ConformanceOptions({this.incremental = false, this.atomicCreate = false});
}

void runConformance(String name, Future<Transport> Function() make, {bool incremental = false, bool atomicCreate = false}) {
  final opts = ConformanceOptions(incremental: incremental, atomicCreate: atomicCreate);

  Future<Transport> ready() async {
    final t = await make();
    await t.ensureRoot();
    return t;
  }

  group('transport conformance: $name', () {
    test('ensureRoot is idempotent; an empty root lists nothing and reads null', () async {
      final t = await make();
      await t.ensureRoot();
      await t.ensureRoot();
      await (await make()).ensureRoot();
      final r = await t.list(null);
      expect(r.full, isTrue);
      expect(r.added, isEmpty);
      expect(r.removed, isEmpty);
      expect(await t.read('meta.json'), isNull);
      expect(await t.read(obj('missing-note')), isNull);
      expect(await t.read(media('00')), isNull);
    });

    test('create is create-only: a second create says exists and keeps the original bytes', () async {
      final a = await ready();
      final b = await ready();
      expect(await a.create('meta.json', enc('{"format":2}')), CreateResult.created);
      expect(await a.create('meta.json', enc('other')), CreateResult.exists);
      expect(await b.create('meta.json', enc('other again')), CreateResult.exists);
      expect(await b.read('meta.json'), enc('{"format":2}'));
    });

    test("a second instance sees the first one's writes, in reads and in a full listing", () async {
      final a = await ready();
      final b = await ready();
      await a.create(obj('shared-note'), enc('{"x":1}'));
      expect(await b.read(obj('shared-note')), enc('{"x":1}'));
      final r = await b.list(null);
      expect(r.full, isTrue);
      expectEntry(r.added, obj('shared-note'), 7);
    });

    test('binary bytes round-trip exactly, including every byte value', () async {
      final t = await ready();
      final bytes = Uint8List.fromList(List.generate(512, (i) => i % 256));
      expect(await t.create('${media('ab')}.bin', bytes), CreateResult.created);
      expect(await (await ready()).read('${media('ab')}.bin'), bytes);
      expectEntry((await t.list(null)).added, '${media('ab')}.bin', 512);
    });

    test('names with "+" and "~" (merge revisions) work', () async {
      final t = await ready();
      final name = 'objects/n.merge-note.$_m.$_r1+$_r2.bin';
      expect(await t.create(name, enc('m')), CreateResult.created);
      expect(await t.create(name, enc('n')), CreateResult.exists);
      expect(await t.read(name), enc('m'));
      expect((await t.list(null)).added.map((e) => e.name), contains(name));
    });

    test('list(cursor) reports what changed since the cursor, removals included', () async {
      final t = await ready();
      await t.create(obj('inc-old'), enc('old'));
      final first = await t.list(null);
      await t.create(obj('inc-new'), enc('new'));
      await t.remove(obj('inc-old'));
      final second = await t.list(first.cursor);
      final names = second.added.map((e) => e.name).toList();
      expect(names, contains(obj('inc-new')));
      expect(names, isNot(contains(obj('inc-old'))));
      if (opts.incremental) {
        expect(second.full, isFalse);
        expect(names, [obj('inc-new')]);
        expect(second.removed, contains(obj('inc-old')));
        final third = await t.list(second.cursor);
        expect(third.full, isFalse);
        expect(third.added, isEmpty);
        expect(third.removed, isEmpty);
      } else {
        // A transport without an incremental mode answers every cursor with a complete listing.
        expect(second.full, isTrue);
        expect(second.removed, isEmpty);
      }
    });

    test('remove deletes, and removing a missing file is not an error', () async {
      final t = await ready();
      await t.create(obj('rm-note'), enc('x'));
      await t.remove(obj('rm-note'));
      expect(await t.read(obj('rm-note')), isNull);
      await t.remove(obj('rm-note'));
      await t.remove(obj('never-existed'));
    });

    if (opts.atomicCreate) {
      test('concurrent creates of one name: exactly one wins and its bytes stay', () async {
        final ts = await Future.wait([for (var i = 0; i < 5; i++) ready()]);
        final results = await Future.wait([for (var i = 0; i < ts.length; i++) ts[i].create(obj('race-note'), enc('writer $i'))]);
        expect(results.where((r) => r == CreateResult.created), hasLength(1));
        expect(await ts[0].read(obj('race-note')), enc('writer ${results.indexOf(CreateResult.created)}'));
      });
    }
  });
}
