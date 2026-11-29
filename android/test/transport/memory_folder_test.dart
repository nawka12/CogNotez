// The shared Transport contract against the in-memory and the folder transports.
import 'dart:io';

import 'package:cognotez/sync/transport.dart';
import 'package:flutter_test/flutter_test.dart';

import '../support/folder_transport.dart';
import '../support/memory_transport.dart';
import '../support/transport_conformance.dart';

late MemoryRemote _remote;
late Directory _dir;

void main() {
  setUp(() {
    _remote = MemoryRemote();
    _dir = Directory.systemTemp.createTempSync('cognotez-folder-');
  });

  tearDown(() {
    _dir.deleteSync(recursive: true);
  });

  runConformance('memory', () async => MemoryTransport(_remote), incremental: true, atomicCreate: true);
  runConformance('folder', () async => FolderTransport(_dir.path), atomicCreate: true);

  group('folder transport specifics', () {
    test('names outside meta.json, objects/ and media/ are rejected', () async {
      final t = FolderTransport(_dir.path);
      await t.ensureRoot();
      await expectLater(t.read('other/x'), throwsArgumentError);
      await expectLater(t.create('objects/a/b', enc('x')), throwsArgumentError);
      await expectLater(t.create('objects/../x', enc('x')), throwsArgumentError);
    });

    test('a vanished root is an error, not an absent file', () async {
      final t = FolderTransport('${_dir.path}/gone');
      await expectLater(t.read('meta.json'), throwsA(isA<SyncError>().having((e) => e.message, 'message', contains('not reachable'))));
    });

    test('foreign sync-tool files are not listed', () async {
      final t = FolderTransport(_dir.path);
      await t.ensureRoot();
      await t.create(obj('keep'), enc('k'));
      File('${_dir.path}/objects/.syncthing.junk').writeAsStringSync('x');
      File('${_dir.path}/objects/n.a.sync-conflict-1.json').writeAsStringSync('x');
      expect((await t.list(null)).added.map((e) => e.name), [obj('keep')]);
    });
  });
}
