import { describe, expect, it } from 'vitest'
import { memStore, tickingClock } from './helpers'

const rev = (s: ReturnType<typeof memStore>, id: string): string =>
  String((s.db.prepare('SELECT rev FROM notes WHERE id = ?').get(id) as { rev: string }).rev)
const names = (s: ReturnType<typeof memStore>): string[] => s.tags.list().map((t) => t.name)

describe('tags.rename', () => {
  it('replaces the prefix on the tag and its children, keeping the rest', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['work', 'keep'] })
    const b = s.notes.create({ title: 'b', tags: ['Work/a/deep'] }) // children match case-insensitively
    const c = s.notes.create({ title: 'c', tags: ['workshop'] }) // shares the letters, not the path
    expect(s.tags.rename('work', 'projects').sort()).toEqual([a.id, b.id].sort())
    expect(s.notes.get(a.id).tags).toEqual(['keep', 'projects'])
    expect(s.notes.get(b.id).tags).toEqual(['projects/a/deep'])
    expect(s.notes.get(c.id).tags).toEqual(['workshop'])
    expect(names(s)).toEqual(['keep', 'projects', 'projects/a/deep', 'workshop'])
  })

  it('merges into an existing tag, de-duplicating on notes that carry both', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['old', 'new'] })
    const b = s.notes.create({ title: 'b', tags: ['old/x'] })
    const c = s.notes.create({ title: 'c', tags: ['new/x'] })
    s.tags.rename('old', 'new')
    expect(s.notes.get(a.id).tags).toEqual(['new'])
    expect(s.notes.get(b.id).tags).toEqual(['new/x'])
    expect(s.tags.list()).toEqual([
      { name: 'new', count: 1 },
      { name: 'new/x', count: 2 }
    ])
    expect(s.notes.get(c.id).tags).toEqual(['new/x'])
    expect(s.db.prepare('SELECT count(*) AS c FROM tags').get()).toEqual({ c: 2 })
  })

  it('a case-only rename changes the spelling everywhere', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['work', 'work/a'] })
    expect(s.tags.rename('work', 'Work')).toEqual([a.id])
    expect(s.notes.get(a.id).tags).toEqual(['Work', 'Work/a'])
    expect(names(s)).toEqual(['Work', 'Work/a'])
  })

  it('includes trashed and locked notes', async () => {
    const s = memStore(tickingClock())
    const trashed = s.notes.create({ title: 't', tags: ['x'] })
    s.notes.trash(trashed.id)
    const locked = s.notes.create({ title: 'l', body: 'secret', tags: ['x/y'] })
    await s.locks.setPassword(locked.id, 'correct horse battery')
    s.locks.lock(locked.id)
    expect(s.tags.rename('x', 'z').sort()).toEqual([trashed.id, locked.id].sort())
    expect(s.notes.get(trashed.id).tags).toEqual(['z'])
    expect(s.notes.get(locked.id).tags).toEqual(['z/y'])
    expect(s.notes.get(locked.id).locked).toBe(true)
  })

  it('bumps rev but not updated_at, and leaves other notes alone', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['x'] })
    const other = s.notes.create({ title: 'o', tags: ['y'] })
    const [revA, revO] = [rev(s, a.id), rev(s, other.id)]
    const [upA, upO] = [s.notes.get(a.id).updatedAt, s.notes.get(other.id).updatedAt]
    s.tags.rename('x', 'z')
    expect(rev(s, a.id)).not.toBe(revA)
    expect(s.notes.get(a.id).updatedAt).toBe(upA)
    expect(rev(s, other.id)).toBe(revO)
    expect(s.notes.get(other.id).updatedAt).toBe(upO)
    s.tags.remove('y')
    expect(rev(s, other.id)).not.toBe(revO)
    expect(s.notes.get(other.id).updatedAt).toBe(upO)
  })

  it('does nothing for the same name, rejects a move into its own child, and returns [] for an unknown tag', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['work'] })
    const r = rev(s, a.id)
    expect(s.tags.rename('work', 'work')).toEqual([])
    expect(() => s.tags.rename('work', 'work/x')).toThrow(/itself/)
    expect(() => s.tags.rename('work', 'WORK/x')).toThrow(/itself/)
    expect(s.tags.rename('nope', 'other')).toEqual([])
    expect(rev(s, a.id)).toBe(r)
    expect(names(s)).toEqual(['work'])
  })

  it('treats % and _ in a name literally', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['a_b/c'] })
    const b = s.notes.create({ title: 'b', tags: ['axb/c'] })
    expect(s.tags.rename('a_b', 'z')).toEqual([a.id])
    expect(s.notes.get(b.id).tags).toEqual(['axb/c'])
  })
})

describe('tags.remove', () => {
  it('removes the tag and its children from every note and garbage-collects them', () => {
    const s = memStore(tickingClock())
    const a = s.notes.create({ title: 'a', tags: ['work', 'keep'] })
    const b = s.notes.create({ title: 'b', tags: ['work/a'] })
    s.notes.trash(b.id)
    const c = s.notes.create({ title: 'c', tags: ['workshop'] })
    expect(s.tags.remove('WORK').sort()).toEqual([a.id, b.id].sort())
    expect(s.notes.get(a.id).tags).toEqual(['keep'])
    expect(s.notes.get(b.id).tags).toEqual([])
    expect(s.notes.get(c.id).tags).toEqual(['workshop'])
    expect(s.db.prepare('SELECT count(*) AS c FROM tags').get()).toEqual({ c: 2 })
    expect(s.tags.remove('work')).toEqual([])
  })
})
