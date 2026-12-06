// The join rule (docs/v5/sync-v2.md §7): a device whose local copies have no base on the remote (never synced, or the
// remote lost its uploads) adopts the remote head when its copy is not newer, instead of letting the stale copy win.
import { randomUUID } from 'node:crypto'
import { afterEach, describe, expect, it } from 'vitest'
import { objectName, serialize } from '../src/main/sync/format'
import { createLocal } from '../src/main/sync/local'
import { cleanupDevices, makeDevice, MemoryRemote, settle, stateOf } from './sync-harness'
import type { Device } from './sync-harness'

afterEach(cleanupDevices)

const OLD = Date.UTC(2026, 2, 1)
const LATE = Date.UTC(2026, 9, 1)
const NEWER = Date.UTC(2026, 10, 1)

/** The device's clock far ahead of the other's, so its revs win §8's "b has the greater rev". */
const AHEAD = Date.UTC(2026, 9, 13) + 10 * 86_400_000

/** A note with an explicit id and updatedAt, as a migrated database has it (fresh rev, no base). */
function put(d: Device, id: string, title: string, body: string, at: number): void {
  d.store.db.prepare('INSERT INTO notes(id, title, body, created_at, updated_at, rev) VALUES (?, ?, ?, ?, ?, ?)').run(id, title, body, OLD, at, d.store.hlc.now())
}

/** What the pre-join engine did: upload every dirty note as it is (parents from base, none here), mark it uploaded. */
async function uploadAsIs(d: Device): Promise<string[]> {
  const local = createLocal(d.store)
  const names: string[] = []
  for (const o of local.dirty(d.name)) {
    const name = objectName(o.id, o.rev, o.parents, false)
    await d.transport.create(name, serialize(o))
    local.markUploaded(o)
    names.push(name)
  }
  return names
}

const view = (d: Device, id: string) => {
  const n = d.store.notes.get(id)
  return { title: n.title, body: n.body }
}
const copies = (d: Device) => stateOf(d).filter((n) => n.conflict_of !== null)
const bodies = (d: Device): string[] => stateOf(d).map((n) => n.body).sort()

async function pair(remote = new MemoryRemote()) {
  return { remote, a: await makeDevice('desktop', remote), b: await makeDevice('phone', remote, { start: AHEAD }) }
}

describe('join rule', () => {
  it('1. a stale device joins: the remote wins where it is newer, the local copy where it is newer, no stray copies', async () => {
    const { remote, a, b } = await pair()
    const ids = Object.fromEntries(['n1', 'n2', 'n3', 'n4', 'n5'].map((k) => [k, randomUUID()]))
    for (const k of ['n1', 'n2', 'n3', 'n4']) {
      put(a, ids[k]!, `A ${k}`, `A body ${k}`, LATE)
      put(b, ids[k]!, `old ${k}`, `old body ${k}`, k === 'n4' ? NEWER : OLD)
    }
    put(b, ids['n5']!, 'B only', 'phone note', OLD)

    await a.sync()
    await b.sync()
    await settle([a, b], remote)

    for (const d of [a, b]) {
      for (const k of ['n1', 'n2', 'n3']) expect(view(d, ids[k]!)).toEqual({ title: `A ${k}`, body: `A body ${k}` })
      expect(view(d, ids['n4']!)).toEqual({ title: 'old n4', body: 'old body n4' }) // the phone's copy is newer
      expect(view(d, ids['n5']!)).toEqual({ title: 'B only', body: 'phone note' })
      // §8 with unknown base: the greater rev (the phone's) keeps the note, the desktop's older text is the one copy.
      const c = copies(d)
      expect(c.map((n) => n.conflict_of)).toEqual([ids['n4']])
      expect(c[0]!.body).toBe('A body n4')
    }
    expect(stateOf(b)).toEqual(stateOf(a))
  })

  it("2. the remote lost the phone's uploads: the phone adopts the desktop's notes again, nothing resurrects stale text", async () => {
    const { remote, a, b } = await pair()
    const ids = [0, 1, 2].map(() => randomUUID())
    const only = randomUUID()
    ids.forEach((id, i) => {
      put(a, id, `A ${i}`, `A body ${i}`, LATE)
      put(b, id, `old ${i}`, `old body ${i}`, OLD)
    })
    put(b, only, 'B only', 'phone note', OLD)
    await a.sync()
    const desktopObjects = new Set(remote.files.keys())
    const desktopBefore = stateOf(a)

    // The incident: the phone uploads everything as roots, then a round merges and applies (stale text wins).
    await uploadAsIs(b)
    await b.sync()
    expect(b.store.notes.get(ids[0]!).body).toBe('old body 0')
    // ...and someone moves everything the phone wrote to the trash.
    for (const name of [...remote.files.keys()]) if (!desktopObjects.has(name)) await b.transport.remove(name)
    expect(new Set(remote.files.keys())).toEqual(desktopObjects)
    const localCopies = new Set(copies(b).map((n) => n.id))
    expect(localCopies.size).toBe(3) // the desktop's text, set aside by the phone's own merge

    await b.sync()
    ids.forEach((id, i) => expect(view(b, id)).toEqual({ title: `A ${i}`, body: `A body ${i}` }))
    await settle([a, b], remote)
    // Every note of the desktop is as it was. The phone's own copies go up again (their ids are not on the remote);
    // adopting makes no new ones.
    for (const n of desktopBefore) expect(view(a, n.id)).toEqual({ title: n.title, body: n.body })
    for (const d of [a, b]) {
      expect(new Set(copies(d).map((n) => n.id))).toEqual(localCopies)
      expect(view(d, only)).toEqual({ title: 'B only', body: 'phone note' })
    }
    expect(stateOf(b)).toEqual(stateOf(a))
  })

  it('2b. only the roots were uploaded and then lost: clean notes with a vanished base adopt too, a phone-only note goes up again', async () => {
    const { remote, a, b } = await pair()
    const shared = randomUUID()
    const only = randomUUID()
    put(a, shared, 'A title', 'A body', LATE)
    put(b, shared, 'old title', 'old body', OLD)
    put(b, only, 'B only', 'phone note', OLD)
    await a.sync()
    const desktopObjects = new Set(remote.files.keys())
    for (const name of await uploadAsIs(b)) await b.transport.remove(name)
    expect(new Set(remote.files.keys())).toEqual(desktopObjects)

    await b.sync()
    expect(view(b, shared)).toEqual({ title: 'A title', body: 'A body' })
    await settle([a, b], remote)
    for (const d of [a, b]) {
      expect(view(d, shared)).toEqual({ title: 'A title', body: 'A body' })
      expect(view(d, only)).toEqual({ title: 'B only', body: 'phone note' })
      expect(copies(d)).toEqual([])
    }
  })

  it('3. a remote tombstone against a stale local copy: older is deleted, newer comes back', async () => {
    const { remote, a, b } = await pair()
    const gone = randomUUID()
    const back = randomUUID()
    for (const id of [gone, back]) put(a, id, `A ${id}`, 'A body', LATE)
    await a.sync()
    for (const id of [gone, back]) {
      a.store.notes.trash(id)
      a.store.notes.deleteForever(id)
    }
    await a.sync()

    put(b, gone, 'stale', 'older than the deletion', OLD)
    put(b, back, 'edited', 'newer than the deletion', Date.UTC(2027, 0, 1))
    await b.sync()
    expect(stateOf(b).some((n) => n.id === gone)).toBe(false)
    expect(b.store.notes.get(back).body).toBe('newer than the deletion')
    await settle([a, b], remote)
    for (const d of [a, b]) {
      expect(stateOf(d).some((n) => n.id === gone)).toBe(false)
      expect(view(d, back)).toEqual({ title: 'edited', body: 'newer than the deletion' })
      expect(copies(d)).toEqual([])
    }
  })

  it('4. typing during the round wins over adoption', async () => {
    const { remote, a, b } = await pair()
    const id = randomUUID()
    put(a, id, 'A title', 'A body', LATE)
    put(b, id, 'old title', 'old body', OLD)
    await a.sync()

    b.hooks.before = (op) => {
      if (op === 'list') b.store.notes.save({ id, body: 'typed during the round' })
    }
    const r = await b.sync()
    b.hooks.before = undefined
    expect(r.changed).not.toContain(id)
    expect(b.store.notes.get(id).body).toBe('typed during the round')

    await settle([a, b], remote)
    for (const d of [a, b]) {
      expect(bodies(d)).toEqual(['A body', 'typed during the round']) // the desktop's text survives as a conflicted copy
      expect(d.store.notes.get(id).body).toBe('typed during the round')
    }
    expect(stateOf(b)).toEqual(stateOf(a))
  })
})
