// Per-note revision DAG built from file names alone (docs/v5/sync-v2.md §7.3, §8). Pure and deterministic.
// Port of desktop-v5/src/main/sync/graph.ts.
import 'format.dart';

class NoteGraph {
  /// Known revs (a file exists) and their parents. A parent that is not a key here is "unknown".
  final Map<String, List<String>> parents = {};

  /// rev -> file name.
  final Map<String, String> names = {};

  void add(String rev, List<String> revParents, [String? name]) {
    // Two names for one rev should never happen; if it does, the union of parents keeps the graph deterministic.
    final cur = parents[rev];
    parents[rev] = cur != null ? ({...cur, ...revParents}.toList()..sort()) : [...revParents];
    if (name != null && (!names.containsKey(rev) || name.compareTo(names[rev]!) < 0)) names[rev] = name;
  }

  /// Known or referenced as a parent.
  bool has(String rev) {
    if (parents.containsKey(rev)) return true;
    return parents.values.any((ps) => ps.contains(rev));
  }

  /// Revs that no other rev names as a parent, sorted ascending.
  List<String> heads() {
    final named = <String>{};
    for (final ps in parents.values) {
      named.addAll(ps);
    }
    return parents.keys.where((r) => !named.contains(r)).toList()..sort();
  }

  /// Strict ancestors, following known edges; unknown parents are included but have no parents of their own.
  Set<String> ancestors(String rev, [Set<String>? into]) {
    final out = into ?? <String>{};
    final stack = [...(parents[rev] ?? const <String>[])];
    while (stack.isNotEmpty) {
      final r = stack.removeLast();
      if (out.contains(r)) continue;
      out.add(r);
      stack.addAll(parents[r] ?? const <String>[]);
    }
    return out;
  }

  /// Base candidates: the common ancestors (each side counts as its own ancestor) that are not ancestors of another
  /// common ancestor, greatest rev first. More than one means a criss-cross; the base is then their virtual merge
  /// (merge.dart resolveBase, §8).
  List<String> lcaCandidates(String a, String b) {
    final aSet = ancestors(a)..add(a);
    final bSet = ancestors(b)..add(b);
    final common = aSet.where(bSet.contains).toList();
    final dominated = <String>{};
    for (final c in common) {
      if (!dominated.contains(c)) ancestors(c, dominated);
    }
    return common.where((c) => !dominated.contains(c)).toList()..sort((x, y) => y.compareTo(x));
  }
}

Map<String, NoteGraph> buildGraphs(Iterable<ObjectName> names) {
  final out = <String, NoteGraph>{};
  for (final n in names) {
    final g = out.putIfAbsent(n.id, NoteGraph.new);
    g.add(n.rev, n.parents, n.name);
  }
  return out;
}
