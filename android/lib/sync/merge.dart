// Deterministic merge (docs/v5/sync-v2.md §8). Every output is a function of remote objects only, so every device
// that sees the same heads writes the same files. Port of desktop-v5/src/main/sync/merge.ts.
import 'dart:math' as math;

import 'format.dart';
import 'graph.dart';
import 'limits.dart';

class MergeStep {
  const MergeStep(this.merged, this.copy);

  final RevObject merged;

  /// The losing content of a body conflict, as a new note.
  final NoteRev? copy;
}

/// null = unreadable or invalid.
typedef Loader = Future<RevObject?> Function(String rev);

bool _contentEq(NoteRev a, NoteRev b) =>
    a.body == b.body && a.locked == b.locked && a.cipher == b.cipher && a.cipherFormat == b.cipherFormat;

List<String> _union(Iterable<String> a, Iterable<String> b) => ({...a, ...b}.toList()..sort());

/// Sorted by UTF-16 code units, case-insensitive duplicates dropped (first wins), at most 50 (the local limit).
List<String> _normTags(Iterable<String> tags) {
  final seen = <String>{};
  final out = <String>[];
  for (final t in (tags.toSet().toList()..sort())) {
    if (!seen.add(t.toLowerCase())) continue;
    out.add(t);
  }
  return out.length > Limits.tags ? out.sublist(0, Limits.tags) : out;
}

/// Conflicted copy of the losing side (§8): one root revision whose rev is the loser's rev.
NoteRev conflictCopy(String noteId, NoteRev loser) {
  const cut = Limits.title - copySuffix.length;
  final title = loser.title.length > cut ? loser.title.substring(0, cut) : loser.title;
  return NoteRev(
    id: copyId(noteId, loser.rev),
    rev: loser.rev,
    parents: [],
    device: loser.device,
    deviceName: loser.deviceName,
    title: '$title$copySuffix',
    body: loser.body,
    tags: [...loser.tags],
    pinned: false,
    archived: false,
    trashedAt: null,
    createdAt: loser.updatedAt,
    updatedAt: loser.updatedAt,
    locked: loser.locked,
    cipher: loser.cipher,
    cipherFormat: loser.cipherFormat,
    media: [...loser.media],
    conflictOf: noteId,
  );
}

/// merge(x, y) with base = their LCA object, or null when the base is unknown. Argument order does not matter.
MergeStep mergePair(RevObject x, RevObject y, RevObject? base) {
  final xFirst = x.rev.compareTo(y.rev) < 0;
  final a = xFirst ? x : y;
  final b = xFirst ? y : x; // b has the greater rev
  final parents = [a.rev, b.rev]..sort();
  final rev = mergeRev([a.rev, b.rev]);
  final baseKey = base != null ? canonical(base) : null;
  bool changed(RevObject s) => baseKey == null || canonical(s) != baseKey;

  // Tombstones: a change beats a delete; a delete beats an unchanged side; with an unknown base a note always wins.
  if (a.deleted || b.deleted) {
    if (a.deleted && b.deleted) {
      return MergeStep(Tombstone(id: b.id, rev: rev, parents: parents, device: 'merge', deviceName: 'merge'), null);
    }
    final note = (a.deleted ? b : a) as NoteRev;
    if (base == null || base.deleted || changed(note)) {
      return MergeStep(
        NoteRev(
          id: b.id,
          rev: rev,
          parents: parents,
          device: 'merge',
          deviceName: 'merge',
          title: note.title,
          body: note.body,
          tags: note.tags,
          pinned: note.pinned,
          archived: note.archived,
          trashedAt: note.trashedAt,
          createdAt: note.createdAt,
          updatedAt: note.updatedAt,
          locked: note.locked,
          cipher: note.cipher,
          cipherFormat: note.cipherFormat,
          media: note.media,
          conflictOf: note.conflictOf,
        ),
        null,
      );
    }
    return MergeStep(Tombstone(id: b.id, rev: rev, parents: parents, device: 'merge', deviceName: 'merge'), null);
  }

  final na = a as NoteRev;
  final nb = b as NoteRev;
  final bs = base is NoteRev ? base : null; // a tombstone base tells nothing about fields
  T pick<T>(T Function(NoteRev n) f) {
    final av = f(na);
    final bv = f(nb);
    if (av == bv) return av;
    if (bs != null && av != f(bs) && bv == f(bs)) return av;
    return bv; // only b changed, both changed, or the base is unknown
  }

  final tagsRaw = bs != null
      ? [
          ...na.tags.where((t) => !bs.tags.contains(t)),
          ...nb.tags.where((t) => !bs.tags.contains(t)),
          ...bs.tags.where((t) => na.tags.contains(t) && nb.tags.contains(t)),
        ]
      : [...na.tags, ...nb.tags];

  late final NoteRev content;
  late final List<String> media;
  NoteRev? copy;
  if (_contentEq(na, nb)) {
    content = nb;
    media = _union(na.media, nb.media);
  } else if (bs != null && _contentEq(nb, bs)) {
    content = na;
    media = na.media;
  } else if (bs != null && _contentEq(na, bs)) {
    content = nb;
    media = nb.media;
  } else {
    content = nb;
    media = nb.media;
    copy = conflictCopy(nb.id, na);
  }

  final merged = NoteRev(
    id: b.id,
    rev: rev,
    parents: parents,
    device: 'merge',
    deviceName: 'merge',
    title: pick((n) => n.title),
    body: content.body,
    tags: _normTags(tagsRaw),
    pinned: pick((n) => n.pinned),
    archived: pick((n) => n.archived),
    trashedAt: pick((n) => n.trashedAt),
    createdAt: math.min(na.createdAt, nb.createdAt),
    updatedAt: math.max(na.updatedAt, nb.updatedAt),
    locked: content.locked,
    cipher: content.cipher,
    cipherFormat: content.cipherFormat,
    media: [...media],
    conflictOf: pick((n) => n.conflictOf),
  );
  return MergeStep(merged, copy);
}

/// The base for merging `x` and `y` (§8): their single lowest common ancestor, or for a criss-cross the virtual merge
/// of all candidates (folded in ascending rev order with these same rules, recursively; never written, copies
/// dropped). Unreadable candidates are left out; none readable = unknown base (null).
Future<RevObject?> resolveBase(NoteGraph g, String x, String y, Loader load) async {
  final added = <String>[];
  final virtual = <String, RevObject>{};
  Future<RevObject?> get(String rev) async => virtual[rev] ?? await load(rev);

  Future<RevObject?> resolve(String p, String q) async {
    RevObject? acc;
    for (final c in g.lcaCandidates(p, q).reversed) {
      final o = await get(c);
      if (o == null) continue;
      if (acc == null) {
        acc = o;
        continue;
      }
      final v = mergePair(acc, o, await resolve(acc.rev, c)).merged;
      if (!g.parents.containsKey(v.rev)) {
        g.add(v.rev, v.parents);
        added.add(v.rev);
      }
      virtual[v.rev] = v;
      acc = v;
    }
    return acc;
  }

  try {
    return await resolve(x, y);
  } finally {
    for (final r in added) {
      g.parents.remove(r);
    }
  }
}

class FoldResult {
  const FoldResult(this.writes, this.head);

  /// Every object the fold creates, in write order.
  final List<RevObject> writes;
  final RevObject head;
}

/// Folds the heads pairwise in ascending rev order (§8). Each step is written as its own two-parent merge revision,
/// preceded by its conflicted copy, so a round that stops halfway never hides a losing edit behind a merge.
/// Returns null when a head cannot be read (the note is retried next round). The graph gains the merge nodes.
Future<FoldResult?> foldHeads(NoteGraph g, Loader load) async {
  final heads = g.heads();
  final made = <String, RevObject>{};
  Future<RevObject?> get(String rev) async => made[rev] ?? await load(rev);

  if (heads.isEmpty) return null;
  final first = await get(heads[0]);
  if (first == null) return null;
  var acc = first;
  final writes = <RevObject>[];
  for (final rev in heads.skip(1)) {
    final next = await get(rev);
    if (next == null) return null;
    final base = await resolveBase(g, acc.rev, rev, get);
    final step = mergePair(acc, next, base);
    if (step.copy != null) writes.add(step.copy!);
    writes.add(step.merged);
    g.add(step.merged.rev, step.merged.parents);
    made[step.merged.rev] = step.merged;
    acc = step.merged;
  }
  return FoldResult(writes, acc);
}
