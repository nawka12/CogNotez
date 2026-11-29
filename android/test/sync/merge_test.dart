// Runs every case in docs/v5/sync-v2-fixtures/merge-*.json as the README describes: build the graph from the names
// alone, find the heads, fold them, and compare every write (name and object, in order) and the final head.
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

import 'package:cognotez/sync/format.dart';
import 'package:cognotez/sync/graph.dart';
import 'package:cognotez/sync/merge.dart';

void main() {
  for (final group in ['scalars', 'tags', 'content', 'tombstones', 'base']) {
    test('merge-$group.json', () async {
      final cases = jsonDecode(File('../docs/v5/sync-v2-fixtures/merge-$group.json').readAsStringSync()) as List<dynamic>;
      expect(cases, isNotEmpty);
      for (final c in cases.cast<Map<String, dynamic>>()) {
        final name = c['name'] as String;
        final graph = (c['graph'] as List<dynamic>).cast<Map<String, dynamic>>();
        final byName = {for (final e in graph) e['name'] as String: e};
        final parsed = [for (final e in graph) parseObjectName(e['name'] as String)!];
        final g = buildGraphs(parsed)[parsed.first.id]!;

        Future<RevObject?> load(String rev) async {
          final n = g.names[rev];
          final entry = n == null ? null : byName[n];
          if (entry == null) return null;
          final bytes = entry.containsKey('raw')
              ? utf8Bytes(entry['raw'] as String)
              : utf8Bytes(sortedJson(entry['object']));
          try {
            return parseObject(bytes, parseObjectName(entry['name'] as String)!);
          } on Exception {
            return null;
          }
        }

        final result = await foldHeads(g, load);
        expect(result, isNotNull, reason: name);
        final writes = [
          for (final w in result!.writes) {'name': objectName(w.id, w.rev, w.parents, false), 'object': w.toJson()},
        ];
        final expected = c['expected'] as Map<String, dynamic>;
        expect(writes, expected['writes'], reason: name);
        expect(result.head.rev, expected['head'], reason: name);
      }
    });
  }
}
