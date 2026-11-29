// Sync configuration, Google account, scheduling and status for the UI. Port of desktop-v5/src/main/sync/service.ts
// onto the Dart engine (lib/sync). Sign-in and transport are injected so tests can fake them.
import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart' show PlatformException;
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:google_sign_in/google_sign_in.dart';

import '../database/database_helper.dart';
import '../sync/crypto.dart';
import '../sync/drive.dart' show DriveTransport;
import '../sync/engine.dart' hide needsPassphrase;
import '../sync/engine.dart' as engine show needsPassphrase;
import '../sync/format.dart' show metaName;
import '../sync/local.dart';
import '../sync/transport.dart';

const notConnected = 'Google account is not connected. Connect it in Settings.';
const passphraseMin = 8;

/// The Google account behind the Drive transport.
abstract class SyncSignIn {
  String? get email;

  /// The account that is still signed in, or null.
  Future<String?> silent();

  /// Asks the person to pick an account; null when cancelled.
  Future<String?> interactive();
  Future<void> signOut();

  /// An access token for Drive; [force] drops the cached one first. Errors are human-readable [SyncError]s.
  Future<String> token({bool force = false});
}

class GoogleSyncSignIn implements SyncSignIn {
  final GoogleSignIn _google = GoogleSignIn(scopes: ['email', 'https://www.googleapis.com/auth/drive.file']);

  @override
  String? get email => _google.currentUser?.email;

  @override
  Future<String?> silent() async => (await _google.signInSilently())?.email;

  @override
  Future<String?> interactive() async => (await _google.signIn())?.email;

  @override
  Future<void> signOut() async {
    await _google.signOut();
  }

  @override
  Future<String> token({bool force = false}) async {
    try {
      final account = _google.currentUser ?? await _google.signInSilently();
      if (account == null) throw SyncError(notConnected);
      if (force) await account.clearAuthCache();
      final token = (await account.authentication).accessToken;
      if (token == null) throw SyncError('Google sign-in failed: no access token returned.');
      return token;
    } on PlatformException catch (e) {
      throw SyncError('Google sign-in failed: ${e.message ?? e.code}');
    }
  }
}

enum SyncState { off, idle, syncing, needsPassphrase, error }

enum RemoteKind { missing, plain, encrypted }

typedef TimerFactory = Timer Function(Duration d, void Function() cb);

class SyncService extends ChangeNotifier {
  SyncService({
    required this.db,
    required this.mediaDir,
    this.reloadNotes,
    SyncSignIn? signIn,
    Transport Function(SyncSignIn)? transportFor,
    FlutterSecureStorage? secrets,
    TimerFactory? timer,
    int Function()? wall,
  })  : _signIn = signIn ?? GoogleSyncSignIn(),
        _secrets = secrets ?? const FlutterSecureStorage(aOptions: AndroidOptions(encryptedSharedPreferences: true)),
        _timer = timer ?? Timer.new,
        _wall = wall ?? (() => DateTime.now().millisecondsSinceEpoch) {
    _transportFor = transportFor ?? (s) => DriveTransport(getAccessToken: ({bool force = false}) => s.token(force: force), email: s.email);
  }

  static const startupDelay = Duration(seconds: 10);
  static const interval = Duration(minutes: 5);
  static const afterEdit = Duration(seconds: 30);
  static const backoffStart = Duration(seconds: 30);
  static const backoffMax = Duration(minutes: 30);

  static const configKey = 'sys.sync';

  /// The remote this device last joined. Survives turning sync off, so re-joining it keeps the agreed bases.
  static const lastRemoteKey = 'sys.sync_last_remote';
  static const nameKey = 'sync.device_name';
  static const dekKey = 'sync_dek';
  static const defaultDeviceName = 'Android';

  final DatabaseHelper db;
  final Future<String> Function() mediaDir;
  final Future<void> Function()? reloadNotes;
  final SyncSignIn _signIn;
  final FlutterSecureStorage _secrets;
  final TimerFactory _timer;
  final int Function() _wall;
  late final Transport Function(SyncSignIn) _transportFor;

  Local? _local;
  Transport? _transport;
  Uint8List? _dek;
  Future<void>? _running;
  bool _started = false;
  bool _foreground = true;
  Timer? _editTimer;
  Timer? _intervalTimer;
  final _timers = <Timer>{};
  final _changes = StreamController<List<String>>.broadcast();

  // Persisted config
  bool _enabled = false;
  RemoteId? _remote;
  bool _encrypted = false;
  String _deviceName = defaultDeviceName;

  // Live status
  bool _syncing = false;
  bool _failed = false;
  SyncPhase? _phase;
  int _done = 0;
  int _total = 0;
  String? _lastError;
  DateTime? _lastSyncAt;
  int _conflicts = 0;
  int _failures = 0;
  int _notBefore = 0;

  /// Ids of the notes a round changed, after the notes list was reloaded.
  Stream<List<String>> get changedNotes => _changes.stream;

  bool get enabled => _enabled;
  String? get account => _signIn.email;
  bool get encrypted => _encrypted;
  bool get needsPassphrase => _enabled && _encrypted && _dek == null;
  String get deviceName => _deviceName;
  String? get lastError => _lastError;
  DateTime? get lastSyncAt => _lastSyncAt;
  int get conflicts => _conflicts;
  ({SyncPhase phase, int done, int total})? get progress => _syncing && _phase != null ? (phase: _phase!, done: _done, total: _total) : null;

  SyncState get state {
    if (!_enabled) return SyncState.off;
    if (needsPassphrase) return SyncState.needsPassphrase;
    if (_syncing) return SyncState.syncing;
    return _failed ? SyncState.error : SyncState.idle;
  }

  // ---- start up ---------------------------------------------------------------------------------

  /// Loads the saved configuration, signs in silently and starts the schedule when sync is on.
  Future<void> init() async {
    await _loadConfig();
    try {
      await _signIn.silent();
    } catch (e) {
      debugPrint('[Sync] silent sign-in failed: $e');
    }
    notifyListeners();
    if (_enabled) {
      await _loadKey();
      _start();
    }
    unawaited(refresh());
  }

  /// Re-reads what the UI shows from the database (conflicted copies, device name).
  Future<void> refresh() async {
    final local = await _open();
    _conflicts = await local.conflicts();
    notifyListeners();
  }

  Future<Local> _open() async => _local ??= await Local.open(db);

  Future<void> _loadConfig() async {
    try {
      final c = jsonDecode(await db.getSetting(configKey) ?? '{}') as Map<String, dynamic>;
      _enabled = c['enabled'] == true;
      _encrypted = c['encrypted'] == true;
      final r = c['remote'];
      _remote = r is Map && r['created'] is int && r['createdBy'] is String ? RemoteId(r['created'] as int, r['createdBy'] as String) : null;
      if (_remote == null) _enabled = false;
    } catch (_) {
      _enabled = false;
    }
    final n = await db.getSetting(nameKey);
    _deviceName = n != null && n.trim().isNotEmpty ? n.trim() : defaultDeviceName;
  }

  Future<void> _saveConfig() => db.saveSetting(
      configKey,
      jsonEncode({
        'enabled': _enabled,
        'email': _signIn.email,
        'encrypted': _encrypted,
        if (_remote != null) 'remote': {'created': _remote!.created, 'createdBy': _remote!.createdBy},
      }));

  Future<void> _loadKey() async {
    String? hex;
    try {
      hex = _encrypted ? await _secrets.read(key: dekKey) : null;
    } catch (e) {
      debugPrint('[Sync] could not read the sync key: $e');
    }
    if (hex != null && RegExp(r'^[0-9a-f]{64}$').hasMatch(hex)) {
      _dek = Uint8List.fromList([for (var i = 0; i < 64; i += 2) int.parse(hex.substring(i, i + 2), radix: 16)]);
    } // else: never drop a key held in memory only (no keychain) for an empty read
  }

  Future<void> _storeKey(Uint8List? key) async {
    _dek?.fillRange(0, _dek!.length, 0);
    _dek = key;
    try {
      if (key == null) {
        await _secrets.delete(key: dekKey);
      } else {
        await _secrets.write(key: dekKey, value: key.map((b) => b.toRadixString(16).padLeft(2, '0')).join());
      }
    } catch (e) {
      // No keychain: the key stays in memory for this session and the passphrase is asked again next launch.
      debugPrint('[Sync] could not store the sync key: $e');
    }
  }

  // ---- rounds -----------------------------------------------------------------------------------

  Future<void> _round() async {
    if (!_enabled || needsPassphrase) return;
    _syncing = true;
    _phase = SyncPhase.upload;
    _done = _total = 0;
    notifyListeners();
    try {
      final local = await _open();
      final t = _transport ??= _transportFor(_signIn);
      final r = await syncRound(RoundDeps(
        local: local,
        mediaDir: await mediaDir(),
        transport: t,
        remote: _remote!,
        dek: _dek,
        deviceName: _deviceName,
        onProgress: (phase, done, total) {
          _phase = phase;
          _done = done;
          _total = total;
          notifyListeners();
        },
      ));
      _lastSyncAt = DateTime.fromMillisecondsSinceEpoch(_wall());
      _lastError = r.warnings.cast<String?>().firstWhere((w) => w!.contains('too large'), orElse: () => null);
      _failed = false;
      _failures = 0;
      _notBefore = 0;
      _conflicts = await local.conflicts();
      if (r.changed.isNotEmpty) {
        await reloadNotes?.call();
        _changes.add(r.changed);
      }
    } catch (e) {
      _lastError = humanError(e);
      _failed = true;
      _failures++;
      _notBefore = _wall() + math.min(backoffMax.inMilliseconds, backoffStart.inMilliseconds * math.pow(2, _failures - 1).toInt());
      debugPrint('[Sync] round failed: $_lastError');
    }
    _syncing = false;
    _phase = null;
    notifyListeners();
  }

  /// One round at a time; a request while one runs waits for it and then runs a fresh round.
  Future<void> _run(bool force) async {
    while (_running != null) {
      await _running;
    }
    if (!force && _wall() < _notBefore) return;
    final r = _running = _round();
    try {
      await r;
    } finally {
      _running = null;
    }
  }

  void _later(Duration d) {
    late Timer t;
    t = _timer(d, () {
      _timers.remove(t);
      unawaited(_run(false));
    });
    _timers.add(t);
  }

  void _armInterval() {
    _intervalTimer = _timer(interval, () {
      _armInterval();
      if (_foreground) unawaited(_run(false));
    });
  }

  void _start() {
    if (_started || !_enabled) return;
    _started = true;
    _later(startupDelay);
    _armInterval();
    notifyListeners();
  }

  void _stop() {
    for (final t in _timers) {
      t.cancel();
    }
    _timers.clear();
    _intervalTimer?.cancel();
    _intervalTimer = null;
    _editTimer?.cancel();
    _editTimer = null;
    _started = false;
  }

  /// A change was made on this device: one round 30 s after the last one.
  void noteChanged() {
    if (!_started) return;
    if (!_foreground) {
      unawaited(_run(false)); // saved while going to the background (editor auto-save): there may be no 30 s left
      return;
    }
    _editTimer?.cancel();
    _editTimer = _timer(afterEdit, () {
      _editTimer = null;
      unawaited(_run(false));
    });
  }

  /// A round on resume; on going to the background, one round when changes are waiting.
  void lifecycle(AppLifecycleState s) {
    if (!_started) return;
    if (s == AppLifecycleState.resumed) {
      _foreground = true;
      unawaited(_run(false));
    } else if (s == AppLifecycleState.paused) {
      _foreground = false;
      unawaited(_flush());
    }
  }

  Future<void> _flush() async {
    final waiting = _editTimer != null || await (await _open()).hasPending();
    _editTimer?.cancel();
    _editTimer = null;
    if (waiting) await _run(false);
  }

  /// "Sync now": runs even during a backoff.
  Future<void> syncNow() async {
    if (_enabled && !_started) _start();
    await _run(true);
  }

  // ---- setup ------------------------------------------------------------------------------------

  /// Asks for a Google account. Returns its email, or null when cancelled.
  Future<String?> connect() async {
    final email = await _signIn.interactive();
    if (email != null) {
      if (_enabled) {
        _lastError = null;
        _failed = false;
        _notBefore = 0;
        await _saveConfig();
        unawaited(_run(true));
      }
      notifyListeners();
    }
    return email;
  }

  /// Signs out of Google. Only while sync is off: turn it off first otherwise.
  Future<void> disconnect() async {
    if (_enabled) return;
    await _signIn.signOut();
    _transport = null;
    notifyListeners();
  }

  /// Looks at the remote without creating anything, so the UI can ask for the right thing.
  Future<RemoteKind> inspect() async {
    final t = _transport = _transportFor(_signIn);
    final bytes = await t.read(metaName);
    if (bytes == null) {
      if (_enabled && _remote != null) throw SyncError(gone);
      return RemoteKind.missing;
    }
    return parseMeta(bytes).enc == null ? RemoteKind.plain : RemoteKind.encrypted;
  }

  /// Turns sync on. [passphrase] encrypts a new remote, or unlocks an existing encrypted one.
  /// Throws [SyncCryptoException] (`wrongPassphrase`) when it does not open the remote.
  Future<void> enable({String? passphrase}) async {
    if (_signIn.email == null) throw SyncError(notConnected);
    if (passphrase != null && (passphrase.length < passphraseMin || passphrase.length > 1024)) {
      throw SyncError('The passphrase must be $passphraseMin to 1024 characters.');
    }
    final t = _transportFor(_signIn);
    final was = _started;
    _stop(); // no round may run while the configuration (and possibly every base) changes underneath it
    while (_running != null) {
      await _running;
    }
    final local = await _open();
    Uint8List? key;
    late final Meta meta;
    try {
      // Same location as the current config: a missing meta.json is an error, never a reason to re-create it.
      final opened = await openRemote(t, known: _enabled ? _remote : null, deviceId: local.deviceId, passphrase: passphrase, wall: _wall);
      if (!opened.created && passphrase != null && opened.meta.enc == null) {
        throw SyncError('This Google Drive location already exists without encryption, and that can\'t be changed. To encrypt: turn sync off on every '
            'device, delete the "CogNotez Sync" folder in Google Drive (and empty the Drive trash), then turn sync on again with encryption.');
      }
      meta = opened.meta;
      key = opened.dek;
      if (key == null && meta.enc != null && passphrase != null) key = await unwrapDek(passphrase, meta.enc!);
    } catch (e) {
      if (was) _start(); // keep syncing with the current configuration
      rethrow;
    }
    final remote = RemoteId(meta.created, meta.createdBy);
    Map<String, dynamic>? last;
    try {
      last = jsonDecode(await db.getSetting(lastRemoteKey) ?? 'null') as Map<String, dynamic>?;
    } catch (_) {}
    if (last == null || last['created'] != remote.created || last['createdBy'] != remote.createdBy) await local.resetForNewRemote();
    await db.saveSetting(lastRemoteKey, jsonEncode({'created': remote.created, 'createdBy': remote.createdBy}));
    _enabled = true;
    _remote = remote;
    _encrypted = meta.enc != null;
    await _saveConfig();
    _transport = t;
    await _storeKey(key);
    _lastError = null;
    _failed = false;
    _lastSyncAt = null;
    _failures = 0;
    _notBefore = 0;
    _start();
    notifyListeners();
    unawaited(_run(true));
  }

  /// Unlocks an encrypted remote this device already joined (the key is gone from the keychain).
  Future<void> unlock(String passphrase) async {
    if (!_enabled || !_encrypted) return;
    final t = _transport ??= _transportFor(_signIn);
    final bytes = await t.read(metaName);
    if (bytes == null) throw SyncError(gone);
    final meta = parseMeta(bytes);
    if (meta.enc == null || !sameRemote(meta, _remote)) throw SyncError(gone);
    await _storeKey(await unwrapDek(passphrase, meta.enc!));
    if (_lastError == engine.needsPassphrase) _lastError = null;
    _failed = false;
    notifyListeners();
    unawaited(_run(true));
  }

  /// Forgets the location, cursor and key on this device. Local notes and the remote are untouched.
  Future<void> disable() async {
    _stop();
    while (_running != null) {
      await _running;
    }
    _enabled = false;
    _remote = null;
    _encrypted = false;
    await _saveConfig();
    await (await _open()).forgetListing();
    await _storeKey(null);
    _transport = null;
    _failed = false;
    _lastError = null;
    _lastSyncAt = null;
    notifyListeners();
  }

  Future<void> setDeviceName(String name) async {
    final n = name.trim();
    if (n.isEmpty || n == _deviceName) return;
    _deviceName = n.length > 64 ? n.substring(0, 64) : n;
    await db.saveSetting(nameKey, _deviceName);
    notifyListeners();
  }

  @override
  void dispose() {
    _stop();
    _changes.close();
    super.dispose();
  }
}
