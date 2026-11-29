// Remote storage contract for Sync v2 (docs/v5/sync-v2.md §10), mirroring desktop-v5/src/main/sync/transport.ts.
// Names are relative to the sync root: "meta.json", "objects/n.<id>.<rev>.<parents>.json|.bin", "media/m.<hash>[.bin]".
// Writers only ever create; remove() exists for GC alone.
import 'dart:typed_data';

/// A round-stopping problem whose message is ready to show as is.
class SyncError implements Exception {
  final String message;
  SyncError(this.message);
  @override
  String toString() => message;
}

class RemoteEntry {
  final String name;
  final int size;
  const RemoteEntry(this.name, this.size);
}

class ListResult {
  /// Names present now (full listing) or added since the cursor (incremental).
  final List<RemoteEntry> added;

  /// Names removed since the cursor (incremental only).
  final List<String> removed;

  /// Opaque; pass back to list() next time.
  final String cursor;

  /// True when [added] is the complete set (first run, or no incremental mode).
  final bool full;

  const ListResult({required this.added, required this.removed, required this.cursor, required this.full});
}

enum CreateResult { created, exists }

abstract class Transport {
  /// 'gdrive', 'folder' or 'memory'.
  String get kind;

  /// Human label for the UI: the Google account email or the folder path.
  String describe();

  /// Makes sure the root and objects/ + media/ exist. Never deletes anything.
  Future<void> ensureRoot();

  /// null when the file does not exist.
  Future<Uint8List?> read(String name);

  /// Create-only. [CreateResult.exists] when a file with this name is already there.
  Future<CreateResult> create(String name, Uint8List bytes);

  /// [cursor] null = full listing. [onPage] reports the names listed so far (optional).
  Future<ListResult> list(String? cursor, {void Function(int listed)? onPage});

  /// GC only. A missing file is not an error.
  Future<void> remove(String name);
}
