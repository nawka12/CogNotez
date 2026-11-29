// One Sync v2 round (docs/v5/sync-v2.md §7) and remote bootstrap (§4). Port of desktop-v5/src/main/sync/engine.ts.
// UI-free: tests drive it directly. Media files live in an injected per-device directory.
import 'dart:io';
import 'dart:typed_data';

import 'package:path/path.dart' as p;

import 'crypto.dart';
import 'format.dart';
import 'graph.dart';
import 'hlc.dart' show parseRev;
import 'limits.dart';
import 'local.dart';
import 'media.dart';
import 'merge.dart';
import 'transport.dart';

export 'transport.dart' show SyncError;

const String gone = 'The sync location looks empty or was replaced.';
const String needsPassphrase = 'This sync location is encrypted. Enter its passphrase on this device.';
const String orphanData =
    'This location has CogNotez sync files but no meta.json. Pick the sync folder itself, or restore its meta.json.';

enum SyncPhase { upload, list, merge, apply }

class RemoteId {
  const RemoteId(this.created, this.createdBy);

  final int created;
  final String createdBy;
}

bool sameRemote(Meta m, RemoteId? r) => r != null && m.created == r.created && m.createdBy == r.createdBy;

class RoundResult {
  const RoundResult(this.changed, this.written, this.warnings);

  /// Local notes that were created, changed or deleted by this round.
  final List<String> changed;

  /// Files this round created on the remote (not counting 'exists').
  final int written;
  final List<String> warnings;
}

Future<Meta?> _readMeta(Transport t) async {
  final bytes = await t.read(metaName);
  return bytes == null ? null : parseMeta(bytes);
}

/// Opens or creates the remote for setup. Creates meta.json only when it is provably absent: the read said "no file"
/// AND a successful full listing shows no sync files. [known] is the remote this device synced with at this location
/// before, if any: then a missing meta.json is an error, never a reason to re-create it.
Future<({Meta meta, bool created, Uint8List? dek})> openRemote(Transport t,
    {RemoteId? known, required String deviceId, String? passphrase, int Function()? wall, Rand rand = secureRandom, int iter = iterDefault}) async {
  await t.ensureRoot();
  final found = await _readMeta(t);
  if (found != null) return (meta: found, created: false, dek: null);
  if (known != null) throw SyncError(gone);
  final listing = await t.list(null);
  if (listing.added.any((e) => parseObjectName(e.name) != null || parseMediaName(e.name) != null)) throw SyncError(orphanData);
  Uint8List? dek;
  EncInfo? enc;
  if (passphrase != null) {
    final made = await newEnc(passphrase, rand: rand, iter: iter);
    enc = made.enc;
    dek = made.dek;
  }
  final meta = Meta(created: (wall ?? () => DateTime.now().millisecondsSinceEpoch)(), createdBy: deviceId, enc: enc);
  await t.create(metaName, serializeMeta(meta));
  // Re-read: when another device won a bootstrap race, its meta is the one (§4).
  final winner = await _readMeta(t);
  if (winner == null) throw SyncError('Could not create the sync location. Try again.');
  if (!sameRemote(winner, RemoteId(meta.created, meta.createdBy))) {
    dek?.fillRange(0, dek.length, 0);
    return (meta: winner, created: false, dek: null);
  }
  return (meta: winner, created: true, dek: dek);
}

/// Turns anything thrown into one line a person can act on.
String humanError(Object e) {
  if (e is SyncError) return e.message;
  if (e is SyncCryptoException) return e.message;
  if (e is FileSystemException) {
    switch (e.osError?.errorCode) {
      case 1: // EPERM
      case 13: // EACCES
        return 'CogNotez is not allowed to write to the sync folder.';
      case 28: // ENOSPC
        return 'The sync location is out of space.';
      case 2: // ENOENT
        return 'The sync folder is not reachable.';
    }
  }
  return 'Sync failed: ${e.toString().replaceFirst(RegExp(r'^Exception: '), '')}';
}

/// Everything one round needs. [mediaDir] is this device's media folder (files named `<sha256><ext>`).
class RoundDeps {
  RoundDeps({
    required this.local,
    required this.mediaDir,
    required this.transport,
    required this.remote,
    required this.dek,
    required this.deviceName,
    this.warn,
    this.rand = secureRandom,
    this.onProgress,
  });

  final Local local;
  final String mediaDir;
  final Transport transport;
  final RemoteId remote;

  /// The data key of an encrypted remote; null for a plaintext one.
  final Uint8List? dek;
  final String deviceName;
  final void Function(String)? warn;
  final Rand rand;

  /// Purely observational. [done] of [total] items of the phase are finished (total 0 = unknown, as while listing).
  final void Function(SyncPhase phase, int done, int total)? onProgress;
}

Future<RoundResult> syncRound(RoundDeps d) async {
  final t = d.transport;
  final dek = d.dek;
  final local = d.local;
  final hlc = local.hlc;
  final warnings = <String>[];
  void warn(String m) {
    warnings.add(m);
    d.warn?.call(m);
  }

  void progress(SyncPhase ph, int done, int total) => d.onProgress?.call(ph, done, total);
  var written = 0;

  // 1. Meta. Never bootstraps here: a round only runs against a remote this device already joined.
  final meta = await _readMeta(t);
  if (meta == null || !sameRemote(meta, d.remote)) throw SyncError(gone);
  final enc = meta.enc != null;
  if (enc && dek == null) throw SyncError(needsPassphrase);
  if (!enc && dek != null) throw SyncError(gone); // the remote we unlocked was encrypted; this one is not

  final known = await local.knownNames();
  final createdNames = <String>{};
  Future<CreateResult> put(String name, Uint8List plain) async {
    final data = dek != null ? await encryptBlob(dek, aadOf(name), plain, rand: d.rand) : plain;
    final r = await t.create(name, data);
    if (r == CreateResult.created) written++;
    createdNames.add(name);
    return r;
  }

  String remoteMediaName(String sha) => mediaName(dek != null ? mediaKey(dek, sha) : sha, enc);
  final db = local.helper;

  /// The stored file of a media hash, or null when there is no row or no non-empty file.
  Future<File?> localMedia(String sha) async {
    final rows = await (await db.database).rawQuery('SELECT mime FROM media WHERE hash = ?', [sha]);
    if (rows.isEmpty) return null;
    for (final ext in {extForMime(rows.first['mime'] as String), ''}) {
      final f = File(p.join(d.mediaDir, '$sha$ext'));
      if (await f.exists() && await f.length() > 0) return f;
    }
    // Files stored under an older name (migrated, unknown type) keep the extension they came with.
    final dir = Directory(d.mediaDir);
    if (await dir.exists()) {
      await for (final e in dir.list()) {
        if (e is File && p.basename(e.path).startsWith(sha) && await e.length() > 0) return e;
      }
    }
    return null;
  }

  // 2. Upload local changes first (media before the revisions that use them), then tombstones.
  // A rev outside the name grammar (only a clock pinned at hlc.maxMs can make one) or an id outside it is skipped.
  bool unusable(String id, String rev) {
    if (revRe.hasMatch(rev) && noteIdRe.hasMatch(id)) return false;
    warn('note $id has an unusable rev $rev; not uploaded');
    return true;
  }

  Future<void> upload() async {
    final dirty = await local.dirty(d.deviceName);
    final purged = await local.purged();
    final uploads = dirty.length + purged.length;
    for (final (i, o) in dirty.indexed) {
      if (uploads > 0) progress(SyncPhase.upload, i, uploads);
      if (unusable(o.id, o.rev)) continue;
      final bytes = serialize(o);
      if (bytes.length > maxObjectBytes || o.body.length > Limits.body) {
        warn('"${o.title.isEmpty ? 'Untitled' : o.title}" is too large to sync (over 8 MB).');
        continue;
      }
      for (final sha in o.media) {
        final name = remoteMediaName(sha);
        if (known.contains(name) || createdNames.contains(name)) continue;
        final file = await localMedia(sha);
        if (file == null) {
          warn('media ${sha.substring(0, 12)} is missing on this device');
          continue;
        }
        await put(name, await file.readAsBytes());
      }
      await put(objectName(o.id, o.rev, o.parents, enc), bytes);
      await local.markUploaded(o);
    }
    for (final (i, pg) in purged.indexed) {
      progress(SyncPhase.upload, dirty.length + i, uploads);
      final tomb = Tombstone(
          id: pg.id,
          rev: hlc.now(),
          parents: [pg.rev],
          device: local.deviceId,
          deviceName: d.deviceName.length > deviceNameMax ? d.deviceName.substring(0, deviceNameMax) : d.deviceName);
      if (unusable(tomb.id, tomb.rev)) continue;
      await put(objectName(tomb.id, tomb.rev, tomb.parents, enc), serialize(tomb));
      await local.markTombstoneUploaded(tomb, pg.rev);
    }
    if (uploads > 0) progress(SyncPhase.upload, uploads, uploads);
  }

  // 3. List and build the graphs.
  late Set<String> names;
  late ListResult listing;
  late Map<String, NoteGraph> graphs;

  /// Adds what this round created to the listing, so merges see this device's uploads.
  void absorbCreated() {
    names.addAll(createdNames);
    for (final n in createdNames) {
      final pn = parseObjectName(n);
      if (pn != null && pn.encrypted == enc) graphs.putIfAbsent(pn.id, NoteGraph.new).add(pn.rev, pn.parents, pn.name);
    }
  }

  Future<void> listRemote() async {
    progress(SyncPhase.list, 0, 0);
    listing = await t.list(await local.cursor(), onPage: (n) => progress(SyncPhase.list, n, 0));
    progress(SyncPhase.list, listing.added.length, listing.added.length);
    names = listing.full ? <String>{} : {...known};
    if (!listing.full) names.removeAll(listing.removed);
    names.addAll(listing.added.map((e) => e.name));
    final objects = <ObjectName>[];
    for (final n in {...names, ...createdNames}) {
      final pn = parseObjectName(n);
      if (pn != null && pn.encrypted == enc) objects.add(pn); // never read plaintext objects on an encrypted remote
    }
    graphs = buildGraphs(objects);
    names.addAll(createdNames);

    // 5 (clock). The next local rev must be greater than anything seen (within hlc.maxDriftMs of the wall clock).
    // receive() caps another device's far-future rev, so also receive this device's own greatest rev in full: own revs
    // must stay unique.
    var top = '';
    var own = '';
    for (final o in objects) {
      for (final r in [o.rev, ...o.parents]) {
        if (r.compareTo(top) > 0) top = r;
        if (r.compareTo(own) > 0 && r.endsWith('-${local.deviceId}')) own = r;
      }
    }
    for (final r in [top, own]) {
      if (r.isNotEmpty) hlc.receive(r);
    }
  }

  final cache = <String, RevObject>{};
  Future<RevObject?> loadByName(String name) async {
    final hit = cache[name];
    if (hit != null) return hit;
    final parsed = parseObjectName(name);
    final data = await t.read(name); // a transport error aborts the round
    if (parsed == null || data == null) return null;
    try {
      if (data.length > maxObjectBytes + 28) throw StateError('object is over 8 MB');
      final o = parseObject(dek != null ? await decryptBlob(dek, aadOf(name), data) : data, parsed);
      cache[name] = o;
      return o;
    } catch (e) {
      warn('skipped $name: $e');
      return null;
    }
  }

  Loader loader(NoteGraph g) => (rev) async {
        final name = g.names[rev];
        return name == null ? null : loadByName(name);
      };

  final changed = <String>[];

  Future<void> download(String sha) async {
    final name = remoteMediaName(sha);
    final data = await t.read(name);
    if (data == null) return warn('media ${sha.substring(0, 12)} is not on the remote yet');
    Uint8List plain;
    try {
      plain = dek != null ? await decryptBlob(dek, aadOf(name), data) : data;
    } catch (_) {
      return warn('media ${sha.substring(0, 12)} could not be decrypted');
    }
    if (plain.length > maxMediaBytes || sha256hex(plain) != sha) return warn('media ${sha.substring(0, 12)} failed its checksum');
    final mime = sniffMime(plain);
    await Directory(d.mediaDir).create(recursive: true);
    final file = File(p.join(d.mediaDir, '$sha${extForMime(mime)}'));
    if (!await file.exists() || await file.length() == 0) await file.writeAsBytes(plain);
    await db.insertMedia(sha, mime, plain.length);
  }

  Future<bool> applyHead(RevObject o, String? expectRev, {bool replace = false}) async {
    if (o is NoteRev) {
      for (final sha in o.media) {
        if (await localMedia(sha) == null) await download(sha);
      }
    }
    return local.apply(o, expectRev, warn, replace: replace);
  }

  // The join rule (§6/§7): a note is unanchored when its base is null or gone from the remote (a device that joins
  // with copies it never synced, or a remote that lost this device's uploads). Notes already handled here are
  // skipped by step 5.
  final joined = <String>{};

  /// A note with exactly one remote head: adopt the head when the local copy is not newer (the wall clock only
  /// decides this, never a merge); otherwise the local copy goes up and §8 settles it. Notes with several heads are
  /// folded as usual; a note the remote has no trace of uploads again.
  Future<void> joinUnanchored(Snapshot s) async {
    for (final id in s.revs.keys.toList()..sort()) {
      final rev = s.revs[id]!;
      final base = s.bases[id];
      final g = graphs[id];
      if (base != null && g != null && g.has(base)) continue; // anchored
      final clean = rev == base;
      // An edit made on a base the remote lost: its rev dates the edit, so the upload and §8 settle it (§9: a copy,
      // never a loss). Only never-synced notes (base null, revs minted at migration) and clean notes are judged here.
      if (base != null && !clean) continue;
      if (g == null) {
        if (!clean) continue; // dirty: uploads as a new note
        warn('the remote lost note $id; re-uploading this device\'s copy');
        await local.restamp(id, rev);
        continue;
      }
      final heads = g.heads();
      if (heads.length != 1 || heads[0] == rev) continue;
      final name = g.names[heads[0]];
      final o = name == null ? null : await loadByName(name);
      if (o == null) continue;
      final remoteMs = o is NoteRev ? o.updatedAt : parseRev(o.rev)?.ms ?? 0;
      joined.add(id);
      if (s.updated[id]! <= remoteMs) {
        if (await applyHead(o, rev, replace: true)) changed.add(id);
      } else if (clean) {
        warn("the remote lost a revision of note $id; re-uploading this device's copy");
        await local.restamp(id, rev);
      }
    }
  }

  var snap = await local.snapshot();
  // The join rule must see the listing before a never-synced note (no base) uploads, but only where the remote may
  // already hold that id: on the first round with this remote, or when the saved listing has it. Every other round
  // keeps its order (upload, then list), so merges see the freshest graph; clean notes whose base vanished are judged
  // on the listing below.
  final knownIds = {for (final n in known) parseObjectName(n)?.id};
  final listFirst =
      await local.cursor() == null || snap.revs.keys.any((id) => snap.bases[id] == null && knownIds.contains(id));
  if (listFirst) {
    await listRemote();
    await joinUnanchored(snap);
    await upload();
    absorbCreated();
    // Step 5 applies a head only to notes unchanged since here, so a note uploaded above takes its merge this round.
    snap = await local.snapshot();
  } else {
    await upload();
    snap = await local.snapshot();
    await listRemote();
    await joinUnanchored(snap);
  }

  // 4. Merge notes with several heads. Copies go up before the merge that hides the losing side.
  final toMerge = (graphs.keys.toList()..sort()).where((id) => graphs[id]!.heads().length >= 2).toList();
  for (final (i, id) in toMerge.indexed) {
    final g = graphs[id]!;
    progress(SyncPhase.merge, i, toMerge.length);
    final r = await foldHeads(g, loader(g));
    if (r == null) {
      warn('could not merge note $id this round (a head is unreadable)');
      continue;
    }
    for (final w in r.writes) {
      final name = objectName(w.id, w.rev, w.parents, enc);
      await put(name, serialize(w));
      graphs.putIfAbsent(w.id, NoteGraph.new).add(w.rev, w.parents, name);
      // Never cached: step 5 applies what the remote holds. Where create isn't atomic (Drive), two devices that saw
      // different graphs can both get 'created' for one name, and readers see only the oldest file. A read-back that
      // finds nothing yet (Drive search lag) skips the apply; the next round retries.
    }
  }
  if (toMerge.isNotEmpty) progress(SyncPhase.merge, toMerge.length, toMerge.length);

  // 5. Apply each note's single head, one transaction per note.
  String? plan(String id) {
    if (joined.contains(id)) return null;
    final g = graphs[id]!;
    final heads = g.heads();
    if (heads.length != 1) return null;
    final localRev = snap.revs[id];
    final base = snap.bases[id];
    if (heads[0] == localRev) return base != heads[0] ? 'adopt' : null;
    if (localRev == null && heads[0] == base) return null;
    if (localRev != null && localRev != base) return null; // edited locally and not uploaded (too large): keep it
    return localRev != null && !g.has(localRev) ? 'restamp' : 'apply';
  }

  final todo = [for (final id in graphs.keys.toList()..sort()) (id, plan(id))];
  final toApply = todo.where((x) => x.$2 == 'apply').length;
  var applying = 0;

  for (final (id, act) in todo) {
    if (act == null) continue;
    final g = graphs[id]!;
    final head = g.heads().first;
    final localRev = snap.revs[id];
    if (act == 'adopt') await local.adoptBase(id, head);
    if (act == 'restamp') {
      // The remote no longer has the revision we agreed on (restored or rolled back): upload ours again.
      warn("the remote lost a revision of note $id; re-uploading this device's copy");
      await local.restamp(id, localRev!);
    }
    if (act != 'apply') continue;
    progress(SyncPhase.apply, applying++, toApply);
    final name = g.names[head];
    final o = name == null ? null : await loadByName(name);
    if (o == null) continue;
    if (await applyHead(o, localRev)) changed.add(id);
  }
  if (toApply > 0) progress(SyncPhase.apply, toApply, toApply);

  // 6. Save the listing and cursor.
  await local.saveListing(names, listing.cursor);
  return RoundResult(changed, written, warnings);
}
