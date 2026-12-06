// One Sync v2 round (docs/v5/sync-v2.md §7) and remote bootstrap (§4). Electron-free: tests drive it directly.
import { readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { randomBytes } from 'node:crypto'
import type { SyncProgress } from '../../shared/api'
import { sniffMime } from '../media'
import type { Media } from '../media'
import type { Store } from '../store/notes'
import { decryptBlob, encryptBlob, mediaKey, newEnc, parseMeta, serializeMeta } from './crypto'
import type { Meta, Rand } from './crypto'
import {
  aadOf, MAX_MEDIA_BYTES, MAX_OBJECT_BYTES, META_NAME, mediaName, objectName, parseMediaName, parseObject, parseObjectName,
  REV_RE, revMs, serialize, sha256hex
} from './format'
import type { ObjectName, RevObject, Tombstone } from './format'
import { buildGraphs, NoteGraph } from './graph'
import { foldHeads } from './merge'
import { createLocal } from './local'
import { SyncError } from './transport'
import type { ListResult, Transport } from './transport'
import type { Snapshot } from './local'

export { SyncError }

export const GONE = 'The sync location looks empty or was replaced.'
export const NEEDS_PASSPHRASE = 'This sync location is encrypted. Enter its passphrase on this device.'
export const ORPHAN_DATA = 'This location has CogNotez sync files but no meta.json. Pick the sync folder itself, or restore its meta.json.'

export interface RemoteId {
  created: number
  createdBy: string
}

export const sameRemote = (m: RemoteId, r: RemoteId | null): boolean => !!r && m.created === r.created && m.createdBy === r.createdBy

export interface RoundDeps {
  store: Store
  media: Media
  transport: Transport
  remote: RemoteId
  /** The data key of an encrypted remote; null for a plaintext one. */
  dek: Buffer | null
  deviceName: string
  warn?: (msg: string) => void
  rand?: Rand
  /** Purely observational. `done` of `total` items of the phase are finished (total 0 = unknown, as while listing). */
  onProgress?: (phase: SyncProgress['phase'], done: number, total: number) => void
}

export interface RoundResult {
  /** Local notes that were created, changed or deleted by this round. */
  changed: string[]
  /** Files this round created on the remote (not counting 'exists'). */
  written: number
  warnings: string[]
}

async function readMeta(t: Transport): Promise<Meta | null> {
  const bytes = await t.read(META_NAME)
  return bytes ? parseMeta(bytes) : null
}

/**
 * Opens or creates the remote for setup. Creates meta.json only when it is provably absent: the read said "no file"
 * AND a successful full listing shows no sync files. `known` is the remote this device synced with at this location
 * before, if any: then a missing meta.json is an error, never a reason to re-create it.
 */
export async function openRemote(
  t: Transport, opts: { known: RemoteId | null; deviceId: string; passphrase?: string; wall?: () => number; rand?: Rand }
): Promise<{ meta: Meta; created: boolean; dek: Buffer | null }> {
  await t.ensureRoot()
  const found = await readMeta(t)
  if (found) return { meta: found, created: false, dek: null }
  if (opts.known) throw new SyncError(GONE)
  const listing = await t.list(null)
  if (listing.added.some((e) => parseObjectName(e.name) || parseMediaName(e.name))) throw new SyncError(ORPHAN_DATA)
  let dek: Buffer | null = null
  let enc: Meta['enc'] = null
  if (opts.passphrase !== undefined) ({ enc, dek } = await newEnc(opts.passphrase, opts.rand))
  const meta: Meta = { format: 2, created: (opts.wall ?? Date.now)(), createdBy: opts.deviceId, enc }
  await t.create(META_NAME, serializeMeta(meta))
  // Re-read: when another device won a bootstrap race, its meta is the one (§4).
  const winner = await readMeta(t)
  if (!winner) throw new SyncError('Could not create the sync location. Try again.')
  if (!sameRemote(winner, meta)) {
    dek?.fill(0)
    return { meta: winner, created: false, dek: null }
  }
  return { meta: winner, created: true, dek }
}

export async function syncRound(d: RoundDeps): Promise<RoundResult> {
  const { store, transport: t, dek } = d
  const local = createLocal(store)
  const warnings: string[] = []
  const warn = (m: string): void => {
    warnings.push(m)
    d.warn?.(m)
  }
  const rand = d.rand ?? randomBytes
  const progress = d.onProgress ?? ((): void => undefined)
  let written = 0

  // 1. Meta. Never bootstraps here: a round only runs against a remote this device already joined.
  const meta = await readMeta(t)
  if (!meta || !sameRemote(meta, d.remote)) throw new SyncError(GONE)
  const enc = meta.enc !== null
  if (enc && !dek) throw new SyncError(NEEDS_PASSPHRASE)
  if (!enc && dek) throw new SyncError(GONE) // the remote we unlocked was encrypted; this one is not

  const known = local.knownNames()
  const createdNames = new Set<string>()
  const put = async (name: string, plain: Uint8Array): Promise<'created' | 'exists'> => {
    const data = dek ? encryptBlob(dek, aadOf(name), plain, rand) : plain
    const r = await t.create(name, data)
    if (r === 'created') written++
    createdNames.add(name)
    return r
  }
  const remoteMediaName = (sha: string): string => mediaName(dek ? mediaKey(dek, sha) : sha, enc)
  const localMediaPath = (sha: string): string => join(d.media.dir, sha)
  const hasLocalMedia = (sha: string): boolean => {
    if (!store.db.prepare('SELECT 1 FROM media WHERE hash = ?').get(sha)) return false
    try {
      return statSync(localMediaPath(sha)).size > 0
    } catch {
      return false
    }
  }

  // 2. Upload local changes first (media before the revisions that use them), then tombstones.
  // A rev outside the name grammar (only a clock pinned at hlc.MAX_MS can make one) is skipped, never thrown.
  const unusable = (id: string, rev: string): boolean => {
    if (REV_RE.test(rev)) return false
    warn(`note ${id} has an unusable rev ${rev}; not uploaded`)
    return true
  }
  const upload = async (): Promise<void> => {
    const dirty = local.dirty(d.deviceName)
    const purged = local.purged()
    const uploads = dirty.length + purged.length
    for (const [i, o] of dirty.entries()) {
      if (uploads) progress('upload', i, uploads)
      if (unusable(o.id, o.rev)) continue
      const bytes = serialize(o)
      if (bytes.length > MAX_OBJECT_BYTES) {
        warn(`"${o.title || 'Untitled'}" is too large to sync (over 8 MB).`)
        continue
      }
      for (const sha of o.media) {
        const name = remoteMediaName(sha)
        if (known.has(name) || createdNames.has(name)) continue
        if (!hasLocalMedia(sha)) {
          warn(`media ${sha.slice(0, 12)} is missing on this device`)
          continue
        }
        await put(name, readFileSync(localMediaPath(sha)))
      }
      await put(objectName(o.id, o.rev, o.parents, enc), bytes)
      local.markUploaded(o)
    }
    for (const [i, p] of purged.entries()) {
      progress('upload', dirty.length + i, uploads)
      const tomb: Tombstone = { v: 2, id: p.id, rev: store.hlc.now(), parents: [p.rev], device: store.deviceId, deviceName: d.deviceName.slice(0, 100), deleted: true }
      if (unusable(tomb.id, tomb.rev)) continue
      await put(objectName(tomb.id, tomb.rev, tomb.parents, enc), serialize(tomb))
      local.markTombstoneUploaded(tomb, p.rev)
    }
    if (uploads) progress('upload', uploads, uploads)
  }

  // 3. List and build the graphs.
  let names = new Set<string>()
  let listing!: ListResult
  let graphs = new Map<string, NoteGraph>()

  const listRemote = async (): Promise<void> => {
    progress('list', 0, 0)
    listing = await t.list(local.cursor(), (n) => progress('list', n, 0))
    progress('list', listing.added.length, listing.added.length)
    names = listing.full ? new Set<string>() : new Set(known)
    if (!listing.full) for (const n of listing.removed) names.delete(n)
    for (const e of listing.added) names.add(e.name)
    const objects: ObjectName[] = []
    for (const n of new Set([...names, ...createdNames])) {
      const p = parseObjectName(n)
      if (p && p.encrypted === enc) objects.push(p) // never read plaintext objects on an encrypted remote
    }
    graphs = buildGraphs(objects)
    for (const n of createdNames) names.add(n)

    // 5 (clock). The next local rev must be greater than anything seen (within hlc.MAX_DRIFT_MS of the wall clock).
    // receive() caps another device's far-future rev, so also receive this device's own greatest rev in full: own revs
    // must stay unique.
    let top = ''
    let own = ''
    for (const o of objects) {
      for (const r of [o.rev, ...o.parents]) {
        if (r > top) top = r
        if (r > own && r.endsWith(`-${store.deviceId}`)) own = r
      }
    }
    for (const r of [top, own]) if (r) store.hlc.receive(r)
  }

  const cache = new Map<string, RevObject>()
  const loadByName = async (name: string): Promise<RevObject | null> => {
    const hit = cache.get(name)
    if (hit) return hit
    const parsed = parseObjectName(name)
    const data = await t.read(name) // a transport error aborts the round
    if (!parsed || !data) return null
    try {
      if (data.length > MAX_OBJECT_BYTES + 28) throw new Error('object is over 8 MB')
      const o = parseObject(dek ? decryptBlob(dek, aadOf(name), data) : data, parsed)
      cache.set(name, o)
      return o
    } catch (e) {
      warn(`skipped ${name}: ${e instanceof Error ? e.message : String(e)}`)
      return null
    }
  }
  const loader = (g: NoteGraph) => async (rev: string): Promise<RevObject | null> => {
    const name = g.names.get(rev)
    return name ? loadByName(name) : null
  }

  const changed: string[] = []
  const applyHead = async (o: RevObject, expectRev: string | null, replace = false): Promise<boolean> => {
    if (!o.deleted) {
      for (const sha of o.media) if (!hasLocalMedia(sha)) await download(sha)
    }
    return local.apply(o, expectRev, replace)
  }

  // The join rule (§7): a note is unanchored when its base is null or gone from the remote (a device that joins with
  // copies it never synced, or a remote that lost this device's uploads). Notes handled here are skipped by step 5.
  const joined = new Set<string>()

  /**
   * A note with exactly one remote head: adopt the head when the local copy is not newer (the wall clock only decides
   * this, never a merge); otherwise the local copy goes up and §8 settles it. Notes with several heads are folded as
   * usual; a note the remote has no trace of uploads again.
   */
  const joinUnanchored = async (s: Snapshot): Promise<void> => {
    // First pass decides everything but the remote read, so the reads can report their own progress.
    const reads: { id: string; rev: string; clean: boolean; name: string }[] = []
    for (const id of [...s.revs.keys()].sort()) {
      const rev = s.revs.get(id)!
      const base = s.bases.get(id) ?? null
      const g = graphs.get(id)
      if (base !== null && g?.has(base)) continue // anchored
      const clean = rev === base
      // An edit made on a base the remote lost: its rev dates the edit, so the upload and §8 settle it (§9: a copy,
      // never a loss). Only never-synced notes (base null, revs minted at migration) and clean notes are judged here.
      if (base !== null && !clean) continue
      if (!g) {
        if (!clean) continue // dirty: uploads as a new note
        warn(`the remote lost note ${id}; re-uploading this device's copy`)
        local.restamp(id, rev)
        continue
      }
      const heads = g.heads()
      if (heads.length !== 1 || heads[0] === rev) continue
      const name = g.names.get(heads[0]!)
      if (name) reads.push({ id, rev, clean, name })
    }
    for (const [i, r] of reads.entries()) {
      progress('join', i, reads.length)
      const o = await loadByName(r.name)
      if (!o) continue
      const remoteMs = o.deleted ? revMs(o.rev) : o.updatedAt
      joined.add(r.id)
      if (s.updated.get(r.id)! <= remoteMs) {
        if (await applyHead(o, r.rev, true)) changed.push(r.id)
      } else if (r.clean) {
        warn(`the remote lost a revision of note ${r.id}; re-uploading this device's copy`)
        local.restamp(r.id, r.rev)
      }
    }
    if (reads.length) progress('join', reads.length, reads.length)
  }

  // The join rule must see the listing before a never-synced note (no base) uploads, but only where the remote may
  // already hold that id: on the first round with this remote, or when the saved listing has it. Every other round
  // keeps its order (upload, then list), so merges see the freshest graph; clean notes whose base vanished are judged
  // on the listing below.
  let snap = local.snapshot()
  const knownIds = new Set([...known].map((n) => parseObjectName(n)?.id))
  if (local.cursor() === null || [...snap.revs.keys()].some((id) => !snap.bases.has(id) && knownIds.has(id))) {
    await listRemote()
    await joinUnanchored(snap)
    await upload()
    // List again, as the upload-then-list order does: merges must see what other devices wrote meanwhile (and this
    // device's own uploads), or two devices fold different graphs. Costs one extra listing on a first round only.
    await listRemote()
    // Step 5 applies a head only to notes unchanged since here, so a note uploaded above takes its merge this round.
    snap = local.snapshot()
  } else {
    await upload()
    snap = local.snapshot()
    await listRemote()
    await joinUnanchored(snap)
  }

  // 4. Merge notes with several heads. Copies go up before the merge that hides the losing side.
  const toMerge = [...graphs.keys()].sort().filter((id) => graphs.get(id)!.heads().length >= 2)
  for (const [i, id] of toMerge.entries()) {
    const g = graphs.get(id)!
    progress('merge', i, toMerge.length)
    const r = await foldHeads(g, loader(g))
    if (!r) {
      warn(`could not merge note ${id} this round (a head is unreadable)`)
      continue
    }
    for (const w of r.writes) {
      const name = objectName(w.id, w.rev, w.parents, enc)
      await put(name, serialize(w))
      let wg = graphs.get(w.id)
      if (!wg) graphs.set(w.id, (wg = new NoteGraph()))
      wg.add(w.rev, w.parents, name)
      // Never cached: step 5 applies what the remote holds. Where create isn't atomic (Drive), two devices that saw
      // different graphs can both get 'created' for one name, and readers see only the oldest file. A read-back that
      // finds nothing yet (Drive search lag) skips the apply; the next round retries.
    }
  }
  if (toMerge.length) progress('merge', toMerge.length, toMerge.length)

  // 5. Apply each note's single head, one transaction per note.
  const plan = (id: string): 'adopt' | 'restamp' | 'apply' | null => {
    if (joined.has(id)) return null
    const g = graphs.get(id)!
    const heads = g.heads()
    if (heads.length !== 1) return null
    const localRev = snap.revs.get(id) ?? null
    const base = snap.bases.get(id) ?? null
    if (heads[0] === localRev) return base !== heads[0] ? 'adopt' : null
    if (localRev === null && heads[0] === base) return null
    if (localRev !== null && localRev !== base) return null // edited locally and not uploaded (too large): keep it
    return localRev !== null && !g.has(localRev) ? 'restamp' : 'apply'
  }
  const todo = [...graphs.keys()].sort().map((id) => [id, plan(id)] as const)
  const toApply = todo.filter(([, a]) => a === 'apply').length
  let applying = 0
  for (const [id, act] of todo) {
    if (!act) continue
    const g = graphs.get(id)!
    const head = g.heads()[0]!
    const localRev = snap.revs.get(id) ?? null
    if (act === 'adopt') local.adoptBase(id, head)
    if (act === 'restamp') {
      // The remote no longer has the revision we agreed on (restored or rolled back): upload ours again.
      warn(`the remote lost a revision of note ${id}; re-uploading this device's copy`)
      local.restamp(id, localRev!)
    }
    if (act !== 'apply') continue
    progress('apply', applying++, toApply)
    const name = g.names.get(head)
    const o = name ? await loadByName(name) : null
    if (!o) continue
    if (await applyHead(o, localRev)) changed.push(id)
  }
  if (toApply) progress('apply', toApply, toApply)

  // 6. Save the listing and cursor.
  local.saveListing(names, listing.cursor)
  return { changed, written, warnings }

  async function download(sha: string): Promise<void> {
    const data = await t.read(remoteMediaName(sha))
    if (!data) return warn(`media ${sha.slice(0, 12)} is not on the remote yet`)
    let plain: Uint8Array
    try {
      plain = dek ? decryptBlob(dek, aadOf(remoteMediaName(sha)), data) : data
    } catch {
      return warn(`media ${sha.slice(0, 12)} could not be decrypted`)
    }
    if (plain.length > MAX_MEDIA_BYTES || sha256hex(plain) !== sha) return warn(`media ${sha.slice(0, 12)} failed its checksum`)
    d.media.store(plain)
    store.db.prepare('INSERT OR IGNORE INTO media(hash, mime, bytes, created_at) VALUES (?, ?, ?, ?)').run(sha, sniffMime(plain), plain.length, Date.now())
  }
}
