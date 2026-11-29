// In-memory transport for tests (port of desktop-v5/src/main/sync/memory.ts). One MemoryRemote is the shared "cloud";
// each device gets its own MemoryTransport with hooks that can delay an operation or throw to inject a failure.
import 'dart:typed_data';

import 'package:cognotez/sync/transport.dart';

enum MemoryOp { ensureRoot, read, create, list, remove }

class MemoryHooks {
  /// Runs before the operation touches the remote. Await to interleave; throw to fail the operation.
  Future<void> Function(MemoryOp op, String name)? before;

  /// Runs after a create decided its result (for counting writes).
  void Function(String name, CreateResult result)? created;
}

class MemoryRemote {
  final files = <String, Uint8List>{};

  /// Append-only change log for incremental listing; the cursor is an index into it.
  final log = <({String name, bool removed})>[];

  /// Count of files created (not 'exists').
  int writes = 0;

  /// false = create behaves like Drive's check-then-upload losing a race: a name that exists still answers
  /// 'created', the duplicate is counted and readers keep seeing the first (oldest) file.
  bool atomicCreate = true;
  int duplicates = 0;
}

class MemoryTransport implements Transport {
  final MemoryRemote remote;
  final MemoryHooks hooks;

  MemoryTransport(this.remote, [MemoryHooks? hooks]) : hooks = hooks ?? MemoryHooks();

  /// Tests may reshape what this device sees: the listing it gets and the bytes a read returns (null = not found).
  ListResult Function(ListResult)? filterList;
  Uint8List? Function(String name, Uint8List? bytes)? filterRead;

  Future<void> _step(MemoryOp op, String name) async {
    await hooks.before?.call(op, name);
  }

  @override
  String get kind => 'memory';

  @override
  String describe() => 'memory';

  @override
  Future<void> ensureRoot() => _step(MemoryOp.ensureRoot, '');

  @override
  Future<Uint8List?> read(String name) async {
    await _step(MemoryOp.read, name);
    final b = remote.files[name];
    final bytes = b == null ? null : Uint8List.fromList(b);
    return filterRead == null ? bytes : filterRead!(name, bytes);
  }

  @override
  Future<CreateResult> create(String name, Uint8List bytes) async {
    await _step(MemoryOp.create, name);
    CreateResult r;
    if (remote.files.containsKey(name) && !remote.atomicCreate) {
      remote.duplicates++;
      r = CreateResult.created;
    } else if (!remote.files.containsKey(name)) {
      remote.files[name] = Uint8List.fromList(bytes);
      remote.log.add((name: name, removed: false));
      remote.writes++;
      r = CreateResult.created;
    } else {
      r = CreateResult.exists;
    }
    hooks.created?.call(name, r);
    return r;
  }

  @override
  Future<ListResult> list(String? cursor, {void Function(int listed)? onPage}) async {
    final r = await _list(cursor, onPage);
    return filterList == null ? r : filterList!(r);
  }

  Future<ListResult> _list(String? cursor, void Function(int listed)? onPage) async {
    await _step(MemoryOp.list, '');
    final from = cursor == null ? -1 : int.tryParse(cursor) ?? -1;
    if (from < 0 || from > remote.log.length) {
      final added = [for (final e in remote.files.entries) RemoteEntry(e.key, e.value.length)];
      onPage?.call(added.length);
      return ListResult(added: added, removed: const [], cursor: '${remote.log.length}', full: true);
    }
    final added = <RemoteEntry>[];
    final removed = <String>[];
    for (final e in remote.log.sublist(from)) {
      final b = remote.files[e.name];
      if (e.removed) {
        removed.add(e.name);
      } else if (b != null) {
        added.add(RemoteEntry(e.name, b.length));
      }
    }
    onPage?.call(added.length + removed.length);
    return ListResult(added: added, removed: removed, cursor: '${remote.log.length}', full: false);
  }

  @override
  Future<void> remove(String name) async {
    await _step(MemoryOp.remove, name);
    if (remote.files.remove(name) != null) remote.log.add((name: name, removed: true));
  }
}
