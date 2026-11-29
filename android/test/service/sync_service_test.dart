// SyncService: setup, scheduling and state transitions, with a fake Google sign-in, a memory transport, fake timers
// (nothing waits for real minutes) and a controlled clock.
import 'dart:async';

import 'package:cognotez/database/database_helper.dart';
import 'package:cognotez/services/sync_service.dart';
import 'package:cognotez/sync/crypto.dart' show SyncCryptoException;
import 'package:cognotez/sync/engine.dart' show gone;
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';

import '../data/helpers.dart';
import '../engine/harness.dart' show useSyncTestEnv;
import '../support/memory_transport.dart';

class FakeSignIn implements SyncSignIn {
  FakeSignIn({this.remembered});

  String? remembered;
  @override
  String? email;

  @override
  Future<String?> silent() async => email = remembered;

  @override
  Future<String?> interactive() async => email = remembered = 'me@example.com';

  @override
  Future<void> signOut() async => email = remembered = null;

  @override
  Future<String> token({bool force = false}) async => 'token';
}

class FakeTimer implements Timer {
  FakeTimer(this.duration, this.callback);

  final Duration duration;
  final void Function() callback;
  bool active = true;

  void fire() {
    if (!active) return;
    active = false;
    callback();
  }

  @override
  void cancel() => active = false;

  @override
  bool get isActive => active;

  @override
  int get tick => 0;
}

/// One "phone": a database, a sign-in, timers and a service over a transport to [remote].
class Phone {
  Phone(this.remote, {FlutterSecureStorage? secrets, DatabaseHelper? helper, Env? env, String? account}) {
    this.env = env ?? Env();
    db = helper ?? this.env.helper();
    this.secrets = secrets ?? const FlutterSecureStorage();
    signIn = FakeSignIn(remembered: account ?? 'me@example.com');
    transport = MemoryTransport(remote, hooks);
    sync = SyncService(
      db: db,
      mediaDir: () async => this.env.mediaDir,
      reloadNotes: () async => reloads++,
      signIn: signIn,
      transportFor: (_) => transport,
      secrets: this.secrets,
      timer: (d, cb) => FakeTimer(d, cb)..also(timers.add),
      wall: () => now,
    );
    sync.changedNotes.listen(changed.add);
    hooks.before = (op, _) async {
      if (op != MemoryOp.list) return;
      lists++;
      running++;
      if (running > maxRunning) maxRunning = running;
      try {
        await gate?.future;
        if (failure != null) throw failure!;
      } finally {
        running--;
      }
    };
  }

  final MemoryRemote remote;
  late final Env env;
  late final DatabaseHelper db;
  late final FlutterSecureStorage secrets;
  late final FakeSignIn signIn;
  late final MemoryTransport transport;
  late final SyncService sync;
  final hooks = MemoryHooks();
  final timers = <FakeTimer>[];
  final changed = <List<String>>[];
  var now = 1700000000000;
  var reloads = 0;
  var lists = 0;
  var running = 0;
  var maxRunning = 0;
  Completer<void>? gate;
  Object? failure;

  List<FakeTimer> get live => [for (final t in timers) if (t.active) t];
  FakeTimer live_(Duration d) => live.lastWhere((t) => t.duration == d);

  /// Waits until no round has been running for a while (a round can start a moment after its trigger: the
  /// lifecycle flush looks at the database first).
  Future<void> settle() async {
    var quiet = 0;
    for (var i = 0; i < 1000 && quiet < 8; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 15));
      quiet = sync.state == SyncState.syncing ? 0 : quiet + 1;
    }
  }

  Future<void> note(String id, [String body = 'body']) => db.insertNote(mkNote(id, content: body));
}

extension on FakeTimer {
  void also(void Function(FakeTimer) f) => f(this);
}

void main() {
  setUpAll(useHostSqlite);
  setUp(() {
    useSyncTestEnv();
    FlutterSecureStorage.setMockInitialValues({});
  });

  Future<Phone> enabled({MemoryRemote? remote, String? passphrase}) async {
    final p = Phone(remote ?? MemoryRemote());
    await p.sync.init();
    await p.sync.enable(passphrase: passphrase);
    await p.settle();
    return p;
  }

  test('setup creates the remote, syncs, and schedules the startup delay and the interval', () async {
    final p = Phone(MemoryRemote());
    await p.sync.init();
    expect(p.sync.state, SyncState.off);
    expect(p.sync.account, 'me@example.com'); // silent sign-in
    expect(p.live, isEmpty);
    expect(await p.sync.inspect(), RemoteKind.missing);

    await p.note('note-0001-aaaa');
    await p.sync.enable();
    expect(p.sync.state, SyncState.syncing); // the first round starts at once
    await p.settle();

    expect(p.sync.state, SyncState.idle);
    expect(p.sync.lastSyncAt, isNotNull);
    expect(p.remote.files.keys, contains('meta.json'));
    expect(p.remote.files.keys.where((k) => k.startsWith('objects/')), hasLength(1));
    expect(p.live.map((t) => t.duration), unorderedEquals([SyncService.startupDelay, SyncService.interval]));
    expect(await p.sync.inspect(), RemoteKind.plain);
  });

  test('timers: startup, every 5 min in the foreground only, 30 s after the last edit, on resume', () async {
    final p = await enabled();
    final n = p.lists; // setup itself lists once (the orphan check) plus the first round

    p.live_(SyncService.startupDelay).fire();
    await p.settle();
    expect(p.lists, n + 1);

    // Two edits: only the last one's timer is live.
    p.sync.noteChanged();
    p.sync.noteChanged();
    final edits = p.timers.where((t) => t.duration == SyncService.afterEdit).toList();
    expect(edits, hasLength(2));
    expect(edits.map((t) => t.active), [false, true]);
    edits.last.fire();
    await p.settle();
    expect(p.lists, n + 2);

    p.live_(SyncService.interval).fire(); // foreground: runs, and re-arms
    await p.settle();
    expect(p.lists, n + 3);

    p.sync.lifecycle(AppLifecycleState.paused); // nothing waiting
    await p.settle();
    expect(p.lists, n + 3);
    p.live_(SyncService.interval).fire(); // background: skipped
    await p.settle();
    expect(p.lists, n + 3);

    p.sync.lifecycle(AppLifecycleState.resumed);
    await p.settle();
    expect(p.lists, n + 4);
  });

  test('going to the background runs one round when local changes are waiting', () async {
    final p = await enabled();
    final before = p.lists;
    await p.note('note-0002-aaaa');
    p.sync.lifecycle(AppLifecycleState.paused);
    await p.settle();
    expect(p.lists, before + 1);
    expect(p.remote.files.keys.where((k) => k.startsWith('objects/')), hasLength(1));

    p.sync.lifecycle(AppLifecycleState.paused); // everything is uploaded now
    await p.settle();
    expect(p.lists, before + 1);

    // The editor auto-saves while the app goes to the background: no 30 s timer, the round runs at once.
    await p.note('note-0003-aaaa');
    p.sync.noteChanged();
    await p.settle();
    expect(p.remote.files.keys.where((k) => k.startsWith('objects/')), hasLength(2));
  });

  test('errors back off 30 s, 60 s...; Sync now ignores the backoff; success clears the error', () async {
    final p = await enabled();
    p.failure = Exception('boom');
    p.live_(SyncService.startupDelay).fire();
    await p.settle();
    expect(p.sync.state, SyncState.error);
    expect(p.sync.lastError, 'Sync failed: boom');
    final tries = p.lists;

    p.now += 10000; // still inside the 30 s backoff
    p.live_(SyncService.interval).fire();
    await p.settle();
    expect(p.lists, tries);

    p.now += 21000; // past it: tries (and fails) again, now backing off 60 s
    p.live_(SyncService.interval).fire();
    await p.settle();
    expect(p.lists, tries + 1);
    p.now += 31000;
    p.live_(SyncService.interval).fire();
    await p.settle();
    expect(p.lists, tries + 1);

    await p.sync.syncNow(); // forced
    expect(p.lists, tries + 2);
    expect(p.sync.state, SyncState.error);

    p.failure = null;
    await p.sync.syncNow();
    expect(p.sync.state, SyncState.idle);
    expect(p.sync.lastError, isNull);
  });

  test('never two rounds at once; a request during a round runs a fresh one afterwards', () async {
    final p = await enabled();
    final before = p.lists;
    p.gate = Completer();
    final a = p.sync.syncNow();
    final b = p.sync.syncNow();
    for (var i = 0; i < 500 && p.running == 0; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
    expect(p.running, 1);
    p.gate!.complete();
    p.gate = null;
    await Future.wait([a, b]);
    expect(p.maxRunning, 1);
    expect(p.lists, before + 2);
  });

  test('encrypted: only the key is kept (never the passphrase); a lost key asks for the passphrase', () async {
    const pass = 'correct horse battery';
    final remote = MemoryRemote();
    final p = await enabled(remote: remote, passphrase: pass);
    expect(p.sync.encrypted, isTrue);
    expect(p.sync.state, SyncState.idle);
    final stored = await p.secrets.readAll();
    expect(stored.keys, ['sync_dek']);
    expect(stored['sync_dek'], matches(RegExp(r'^[0-9a-f]{64}$')));
    expect(await p.db.getSetting(SyncService.configKey), isNot(contains(pass)));

    // Restart: the key comes back from secure storage.
    final again = Phone(remote, secrets: p.secrets, helper: p.db, env: p.env);
    await again.sync.init();
    expect(again.sync.state, SyncState.idle);
    expect(again.live, hasLength(2));

    // Key gone (cleared app data in the keychain): paused, no rounds, until unlocked.
    FlutterSecureStorage.setMockInitialValues({});
    final locked = Phone(remote, secrets: const FlutterSecureStorage(), helper: p.db, env: p.env);
    await locked.sync.init();
    expect(locked.sync.state, SyncState.needsPassphrase);
    await locked.sync.syncNow();
    expect(locked.lists, 0);
    await expectLater(locked.sync.unlock('not the passphrase'), throwsA(isA<SyncCryptoException>()));
    expect(locked.sync.state, SyncState.needsPassphrase);
    await locked.sync.unlock(pass);
    await locked.settle();
    expect(locked.sync.state, SyncState.idle);
    expect(locked.lists, 1);
  });

  test('an existing encrypted remote needs its passphrase to join; a wrong one changes nothing', () async {
    const pass = 'correct horse battery';
    final remote = MemoryRemote();
    await enabled(remote: remote, passphrase: pass);

    final other = Phone(remote);
    await other.sync.init();
    expect(await other.sync.inspect(), RemoteKind.encrypted);
    await expectLater(other.sync.enable(passphrase: 'wrong passphrase!'), throwsA(isA<SyncCryptoException>()));
    expect(other.sync.state, SyncState.off);
    await other.sync.enable(passphrase: pass);
    await other.settle();
    expect(other.sync.state, SyncState.idle);
  });

  test('a round that changes notes reloads the list and announces the ids', () async {
    final remote = MemoryRemote();
    final a = await enabled(remote: remote);
    await a.note('note-0004-aaaa', 'from A');
    await a.sync.syncNow();

    final b = Phone(remote);
    await b.sync.init();
    await b.sync.enable();
    await b.settle();
    expect(b.reloads, 1);
    expect(b.changed, [
      ['note-0004-aaaa']
    ]);
    expect((await b.db.getNoteById('note-0004-aaaa'))!.content, 'from A');

    await b.sync.syncNow(); // nothing new: no reload
    expect(b.reloads, 1);
  });

  test('turning sync off keeps the notes and the remote, and stays off after a restart', () async {
    final p = await enabled();
    await p.note('note-0005-aaaa');
    await p.sync.syncNow();
    final files = p.remote.files.length;

    await p.sync.disable();
    expect(p.sync.state, SyncState.off);
    expect(p.live, isEmpty);
    expect(p.remote.files.length, files);
    expect(await p.db.getNoteById('note-0005-aaaa'), isNotNull);

    final again = Phone(p.remote, secrets: p.secrets, helper: p.db, env: p.env);
    await again.sync.init();
    expect(again.sync.state, SyncState.off);
    expect(again.live, isEmpty);
  });

  test('a remote that disappeared stops with the GONE error and is never re-created', () async {
    final p = await enabled();
    p.remote.files.clear();
    await p.sync.syncNow();
    expect(p.sync.state, SyncState.error);
    expect(p.sync.lastError, gone);
    expect(p.remote.files, isEmpty);
  });

  test('joining a different remote uploads every note again', () async {
    final first = MemoryRemote();
    final p = await enabled(remote: first);
    await p.note('note-0006-aaaa');
    await p.sync.syncNow();
    await p.sync.disable();

    final second = MemoryRemote();
    final q = Phone(second, secrets: p.secrets, helper: p.db, env: p.env);
    await q.sync.init();
    q.now += 5000; // another meta.created: a different remote
    await q.sync.enable();
    await q.settle();
    expect(q.sync.lastError, isNull);
    expect(second.files.keys.where((k) => k.startsWith('objects/')), hasLength(1));
  });

  test('the device name is kept, trimmed; Android by default', () async {
    final p = await enabled();
    expect(p.sync.deviceName, 'Android');
    await p.sync.setDeviceName('  Pixel  ');
    expect(p.sync.deviceName, 'Pixel');
    final again = Phone(p.remote, secrets: p.secrets, helper: p.db, env: p.env);
    await again.sync.init();
    expect(again.sync.deviceName, 'Pixel');
  });
}
