// Folder transport (port of desktop-v5/src/main/sync/folder.ts): a directory the user picked, often synced by
// Syncthing/Dropbox/Nextcloud. create() claims the final name with an exclusive create (O_EXCL semantics), so an
// existing name is never overwritten. Dart has no hard-link API, so unlike the desktop temp+link path the bytes are
// written after the claim: a concurrent reader can briefly see an empty file. ponytail: non-atomic publish, temp+link if readers race.
import 'dart:io';
import 'dart:typed_data';

import 'package:cognotez/sync/transport.dart';
import 'package:path/path.dart' as p;

final _nameRe = RegExp(r'^(meta\.json|(objects|media)/[A-Za-z0-9_~+-][A-Za-z0-9._~+-]*)$');

/// Our own temp files plus sync-tool leftovers: `.syncthing.*`, `*.sync-conflict-*`, Dropbox "(conflicted copy)".
bool _isForeign(String f) =>
    f.startsWith('.') || f.startsWith('~') || f.contains('sync-conflict') || !RegExp(r'^[A-Za-z0-9._~+-]+$').hasMatch(f);

class FolderTransport implements Transport {
  final String root;

  FolderTransport(this.root);

  String _path(String name) {
    if (!_nameRe.hasMatch(name) || name.contains('..')) throw ArgumentError('invalid sync file name: $name');
    return p.join(root, name);
  }

  @override
  String get kind => 'folder';

  @override
  String describe() => root;

  @override
  Future<void> ensureRoot() async {
    await Directory(p.join(root, 'objects')).create(recursive: true);
    await Directory(p.join(root, 'media')).create(recursive: true);
  }

  @override
  Future<Uint8List?> read(String name) async {
    final f = File(_path(name));
    if (!await f.exists()) {
      // A missing root (unmounted drive, renamed folder) is an error, never "the file is absent".
      if (!await Directory(root).exists()) throw SyncError('The sync folder is not reachable: $root');
      return null;
    }
    return f.readAsBytes();
  }

  @override
  Future<CreateResult> create(String name, Uint8List bytes) async {
    final f = File(_path(name));
    try {
      await f.create(exclusive: true);
    } on FileSystemException {
      if (await f.exists()) return CreateResult.exists;
      rethrow;
    }
    try {
      await f.writeAsBytes(bytes, flush: true);
    } catch (_) {
      // Don't leave a half-written claim behind: it would block the name for good.
      await f.delete().catchError((_) => f);
      rethrow;
    }
    return CreateResult.created;
  }

  @override
  Future<ListResult> list(String? cursor, {void Function(int listed)? onPage}) async {
    final added = <RemoteEntry>[];
    for (final sub in ['objects', 'media']) {
      final dir = Directory(p.join(root, sub));
      if (!await dir.exists()) continue;
      await for (final e in dir.list()) {
        final leaf = p.basename(e.path);
        if (_isForeign(leaf) || e is! File) continue;
        try {
          added.add(RemoteEntry('$sub/$leaf', await e.length()));
        } on PathNotFoundException {
          // vanished between listing and stat
        }
      }
    }
    onPage?.call(added.length);
    return ListResult(added: added, removed: const [], cursor: '', full: true);
  }

  @override
  Future<void> remove(String name) async {
    try {
      await File(_path(name)).delete();
    } on PathNotFoundException {
      // a missing file is not an error
    }
  }
}
