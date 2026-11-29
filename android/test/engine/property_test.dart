// Randomised convergence / no-lost-update test (port of desktop-v5/tests/sync-property.test.ts): 3 devices, a seeded
// PRNG, random local operations, sync rounds that interleave with each other and with local edits, and injected
// transport failures. SYNC_PROPERTY_SEEDS / SYNC_PROPERTY_FIRST_SEED rerun a failing seed.
import 'dart:io';

import 'package:cognotez/models/note.dart';
import 'package:cognotez/sync/crypto.dart';
import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/graph.dart';
import 'package:flutter_test/flutter_test.dart';

import 'harness.dart';

final int seeds = int.parse(Platform.environment['SYNC_PROPERTY_SEEDS'] ?? '50');
final int firstSeed = int.parse(Platform.environment['SYNC_PROPERTY_FIRST_SEED'] ?? '1');
final int ops = int.parse(Platform.environment['SYNC_PROPERTY_OPS'] ?? '300');

/// mulberry32 on unsigned 32-bit ints.
double Function() mulberry32(int seed) {
  const m = 0xffffffff;
  int imul(int a, int b) => (a * b) & m;
  var a = seed & m;
  return () {
    a = (a + 0x6d2b79f5) & m;
    var t = a;
    t = imul(t ^ (t >> 15), t | 1);
    t ^= (t + imul(t ^ (t >> 7), t | 61)) & m;
    return ((t ^ (t >> 14)) & m) / 4294967296;
  };
}

/// One local edit. Every body string is introduced by exactly one edit (`body <seed>-<n>`), so `prevBody` (what the
/// device showed when the user acted) identifies the content this edit causally replaced.
class Edit {
  Edit(this.id, this.rev, this.prevBody, this.body, this.prevTitle, this.title);

  final String id;
  final String rev;
  final String? prevBody;

  /// null for a permanent delete.
  final String? body;

  /// Titles are unique per introduction too, and checked the same way.
  String? prevTitle;
  String? title;
}

/// How often each §8 situation occurred, summed over all seeds: the test must actually exercise every rule.
final seen = {
  'merges': 0,
  'copies': 0,
  'deleteVsChange': 0,
  'deleteVsUnchanged': 0,
  'unknownBase': 0,
  'crissCross': 0,
  'foldSteps': 0,
  'encryptedSeeds': 0,
  'duplicates': 0,
};

Future<void> run(int seed) async {
  idCounter = seed * 1000000;
  final rng = mulberry32(seed);
  T pick<T>(List<T> xs) => xs[(rng() * xs.length).floor()];
  final remote = MemoryRemote()..atomicCreate = seed % 2 == 0; // odd seeds race like Drive
  final devs = <Device>[];
  // Every fourth seed runs against an encrypted remote.
  final encrypted = seed % 4 == 0;
  for (final name in ['alpha', 'bravo', 'charlie']) {
    final d = await makeDevice(name, remote,
        start: defaultStart + (rng() * 5000).floor(), passphrase: encrypted && devs.isEmpty ? 'property passphrase' : null);
    if (devs.isNotEmpty) d.dek = devs[0].dek;
    devs.add(d);
  }
  if (encrypted) seen['encryptedSeeds'] = seen['encryptedSeeds']! + 1;

  var failRate = 0.04;
  Future<void> tick() => Future<void>.delayed(Duration.zero);
  for (final d in devs) {
    d.hooks.before = (op, name) async {
      for (var i = (rng() * 4).floor(); i > 0; i--) {
        await tick();
      }
      if (rng() < failRate) throw Exception('injected transport failure');
    };
  }

  final edits = <Edit>[];
  Future<({String rev, String body, String title})?> row(Device d, String id) async {
    final r = await d.row(id);
    return r == null ? null : (rev: r['rev'] as String, body: r['content'] as String, title: r['title'] as String);
  }

  /// Runs a local operation (it returns the note as it was when the operation read it) and records the edit.
  Future<void> edit(Device d, String id, Future<Note?> Function() fn) async {
    Note? prev;
    try {
      prev = await fn();
    } on StateError {
      return; // a sync round removed the note after it was picked: the user can't edit it any more
    }
    final r = await row(d, id);
    edits.add(Edit(id, r?.rev ?? '', prev?.content ?? r?.body, r?.body, prev?.title ?? r?.title, r?.title));
  }

  Future<List<({String id, bool trashed, bool pinned})>> notesOf(Device d) async => [
        for (final r in await (await d.db.database).rawQuery('SELECT id, deleted_at, is_pinned FROM notes'))
          (id: r['id'] as String, trashed: r['deleted_at'] != null, pinned: r['is_pinned'] == 1)
      ];
  final rounds = <Device, Future<void>>{};
  var n = 0;

  for (var i = 0; i < ops; i++) {
    final d = pick(devs);
    final notes = await notesOf(d);
    final live = [for (final x in notes) if (!x.trashed) x];
    final trashed = [for (final x in notes) if (x.trashed) x];
    final op = rng();
    n++;
    if (op < 0.12 || notes.isEmpty) {
      final id = await d.create(title: 'title $seed-$n', body: 'body $seed-$n', tags: rng() < 0.5 ? ['x'] : []);
      edits.add(Edit(id, (await row(d, id))!.rev, null, 'body $seed-$n', null, 'title $seed-$n'));
    } else if (op < 0.3 && live.isNotEmpty) {
      final id = pick(live).id;
      await edit(d, id, () => d.save(id, body: 'body $seed-$n'));
    } else if (op < 0.4 && live.isNotEmpty) {
      final id = pick(live).id;
      await edit(d, id, () => d.save(id, title: 'title $seed-$n'));
    } else if (op < 0.5 && live.isNotEmpty) {
      final id = pick(live).id;
      final tags = await d.tagNames(id);
      final t = pick(['x', 'y', 'z', 'deep/tag']);
      await edit(d, id, () => d.save(id, tags: tags.contains(t) ? [for (final x in tags) if (x != t) x] : [...tags, t]));
    } else if (op < 0.55 && live.isNotEmpty) {
      final x = pick(live);
      await edit(d, x.id, () => d.save(x.id, pinned: !x.pinned));
    } else if (op < 0.62 && live.isNotEmpty) {
      final id = pick(live).id;
      await edit(d, id, () => d.trash(id));
    } else if (op < 0.67 && trashed.isNotEmpty) {
      final id = pick(trashed).id;
      await edit(d, id, () => d.restore(id));
    } else if (op < 0.71 && trashed.isNotEmpty) {
      final id = pick(trashed).id;
      await edit(d, id, () => d.purge(id));
    } else if (!rounds.containsKey(d)) {
      rounds[d] = d.sync().then<void>((_) {}).catchError((Object _) {}).whenComplete(() {
        rounds.remove(d);
      });
    }
    for (var k = (rng() * 6).floor(); k > 0; k--) {
      await tick();
    }
  }
  await Future.wait(rounds.values.toList());

  // Quiesce: no failures, sync everyone until nothing changes.
  failRate = 0;
  await settle(devs, remote, 20);

  seen['duplicates'] = seen['duplicates']! + remote.duplicates;

  // (a) Convergence.
  final fin = await devs[0].state();
  for (final d in devs.skip(1)) {
    expect(await d.state(), equals(fin), reason: 'seed $seed: ${d.name} diverged');
  }

  // (c) Quiescence: another full pass writes nothing at all.
  var creates = 0;
  for (final d in devs) {
    d.hooks.before = (op, name) async {
      if (op == MemoryOp.create) creates++;
    };
  }
  for (final d in devs) {
    await d.sync();
  }
  expect(creates, 0, reason: 'seed $seed: writes after quiescence');

  // (b) No lost update: every body that was uploaded is either in the final state (in its note or a conflicted
  // copy), or some device showed it and the user replaced it (an edit whose prevBody is that body), which puts the
  // replaced content in that edit's causal past.
  final uploaded = <String>{};
  final parents = <String, List<String>>{};
  final dek = devs[0].dek;
  final objects = <String, RevObject>{};
  final parsedNames = <ObjectName>[];
  for (final e in remote.files.entries) {
    final pn = parseObjectName(e.key);
    if (pn == null) continue;
    parsedNames.add(pn);
    expect(pn.encrypted, encrypted, reason: 'seed $seed: ${e.key}');
    if (encrypted) expect(String.fromCharCodes(e.value), isNot(matches(RegExp(r'body \d|title \d'))));
    objects['${pn.id} ${pn.rev}'] = parseObject(dek != null ? await decryptBlob(dek, aadOf(e.key), e.value) : e.value, pn);
    uploaded.add('${pn.id} ${pn.rev}');
    parents[pn.rev] = [...?parents[pn.rev], ...pn.parents];
  }
  bool isAncestor(String anc, String rev) {
    final done = <String>{};
    final stack = [...?parents[rev]];
    while (stack.isNotEmpty) {
      final r = stack.removeLast();
      if (r == anc) return true;
      if (done.add(r)) stack.addAll(parents[r] ?? const []);
    }
    return false;
  }

  final replaced = {for (final x in edits) if (x.prevBody != null && x.body != x.prevBody) x.prevBody};
  String? bare(String? t) => t?.replaceAll(' (conflicted copy)', '');
  for (final e in edits) {
    e
      ..title = bare(e.title)
      ..prevTitle = bare(e.prevTitle);
  }
  final replacedTitles = {for (final x in edits) if (x.prevTitle != null && x.title != x.prevTitle) x.prevTitle};
  final finalBodies = {for (final x in fin) x['body'] as String};
  final finalTitles = {for (final x in fin) bare(x['title'] as String)};
  var checked = 0;
  for (final e in edits) {
    if (e.body == null || e.title == null || !uploaded.contains('${e.id} ${e.rev}')) continue;
    checked++;
    // Titles are scalars (§8): a concurrent title change to the same note may win; an unchanged side never may.
    // Title W beat e legitimately only if e's author never saw W: no uploaded revision carrying W is in e's past.
    List<Edit> carriers(String w) => [for (final x in edits) if (x.id == e.id && x.title == w && uploaded.contains('${x.id} ${x.rev}')) x];
    final others = {for (final x in edits) if (x.id == e.id && x.title != null && x.title != e.title) x.title!};
    final lostToConcurrent = others.any((w) => carriers(w).isNotEmpty && carriers(w).every((x) => !isAncestor(x.rev, e.rev)));
    final ok = finalBodies.contains(e.body) || replaced.contains(e.body);
    final titleOk = finalTitles.contains(e.title) || replacedTitles.contains(e.title) || lostToConcurrent;
    if ((!ok || !titleOk) && Platform.environment['SYNC_PROPERTY_DEBUG'] != null) {
      for (final o in objects.values) {
        if (o.id == e.id || (o is NoteRev && o.conflictOf == e.id)) {
          stderr.writeln('${o.id.substring(0, 8)} ${o.rev} <- ${o.parents.join(' + ')} ${o.device} ${o is NoteRev ? [o.title, o.body, o.tags, o.trashedAt] : 'TOMBSTONE'}');
        }
      }
      for (final x in edits.where((x) => x.id == e.id)) {
        stderr.writeln('edit ${x.rev} prev=${x.prevBody}/${x.prevTitle} body=${x.body}/${x.title}');
      }
    }
    expect(finalTitles.contains(e.title) || replacedTitles.contains(e.title) || lostToConcurrent, isTrue,
        reason: 'seed $seed: lost title ${e.id} ${e.rev} "${e.title}"');
    expect(ok, isTrue, reason: 'seed $seed: lost update ${e.id} ${e.rev} "${e.body}"');
  }
  expect(checked, greaterThan(10));

  // Which merge rules this seed exercised (read back from the merge revisions on the remote).
  final graphs = buildGraphs(parsedNames);
  for (final o in objects.values) {
    if (o.device != 'merge' || o.parents.length != 2) continue;
    seen['merges'] = seen['merges']! + 1;
    final x = objects['${o.id} ${o.parents[0]}'];
    final y = objects['${o.id} ${o.parents[1]}'];
    if (o.parents.any((r) => graphs[o.id]!.parents[r]?.length == 2)) seen['foldSteps'] = seen['foldSteps']! + 1;
    final candidates = graphs[o.id]!.lcaCandidates(o.parents[0], o.parents[1]);
    if (candidates.isEmpty) seen['unknownBase'] = seen['unknownBase']! + 1;
    if (candidates.length > 1) seen['crissCross'] = seen['crissCross']! + 1;
    if (x != null && y != null && x.deleted != y.deleted) {
      final k = o.deleted ? 'deleteVsUnchanged' : 'deleteVsChange';
      seen[k] = seen[k]! + 1;
    }
  }
  for (final o in objects.values) {
    if (o is NoteRev && o.conflictOf != null && o.parents.isEmpty) seen['copies'] = seen['copies']! + 1;
  }
}

void main() {
  setUpAll(useSyncTestEnv);

  test('converges with no lost update over $seeds seeds', timeout: const Timeout(Duration(minutes: 60)), () async {
    final t0 = DateTime.now();
    for (var seed = firstSeed; seed < firstSeed + seeds; seed++) {
      try {
        await run(seed);
        stderr.writeln('sync property: seed $seed ok (${DateTime.now().difference(t0).inSeconds} s)');
      } catch (e) {
        stderr.writeln('$e');
        stderr.writeln('sync property test failed with seed $seed (rerun: SYNC_PROPERTY_FIRST_SEED=$seed SYNC_PROPERTY_SEEDS=1)');
        rethrow;
      } finally {
        await cleanupDevices();
      }
    }
    stderr.writeln('sync property: seeds $firstSeed..${firstSeed + seeds - 1}, $ops ops each, '
        '${DateTime.now().difference(t0).inMilliseconds} ms $seen');
    if (seeds >= 50) {
      for (final e in seen.entries) {
        if (e.key != 'unknownBase') expect(e.value, greaterThan(0), reason: 'no seed exercised ${e.key}');
      }
    }
  });
}
