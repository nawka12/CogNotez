import type { Note } from '../../../shared/api'
import { t } from '../i18n'
import { cleanTag, hasTag, mergeTags } from '../lib/tags'
import { library, refresh, scheduleRefresh } from './library.svelte'
import { adopt, closeTab, flush, flushAll, openNote, reloadOpen, saveMeta, tabs } from './tabs.svelte'
import type { Doc } from './tabs.svelte'
import { errorText, showToast, ui } from './ui.svelte'

/** Handles a `notes changed` event from main. */
export function notesChanged(ids: string[]): void {
  scheduleRefresh()
  reloadOpen(ids)
}

async function guarded<T>(fn: () => Promise<T>): Promise<T | undefined> {
  try {
    return await fn()
  } catch (e) {
    showToast(t('toast.error', { message: errorText(e) }))
    return undefined
  }
}

export async function createNote(): Promise<void> {
  const note = await guarded<Note>(() => window.api.notes.create({}))
  if (!note) return
  if (ui.filter.kind === 'trash') ui.filter = { kind: 'all' }
  await openNote(note.id, note)
  void refresh()
  ui.titleFocus++
}

export async function trashNote(id: string, message = t('toast.trashed')): Promise<void> {
  const doc = tabs.list.find((d) => d.id === id)
  if (doc) await flush(doc)
  const ok = await guarded(async () => {
    await window.api.notes.trash(id)
    return true
  })
  if (!ok) return
  closeTab(id, true)
  showToast(message, {
    label: t('toast.undo'),
    run: () =>
      void guarded(async () => {
        await window.api.notes.restore(id)
        await openNote(id)
      })
  })
}

export async function restoreNote(id: string): Promise<void> {
  const ok = await guarded(async () => {
    await window.api.notes.restore(id)
    return true
  })
  if (!ok) return
  if (ui.filter.kind === 'trash') ui.filter = { kind: 'all' }
  showToast(t('toast.restored'))
}

export function askDeleteForever(id: string, title: string): void {
  ui.confirm = {
    title: t('confirm.delete.title'),
    message: t('confirm.delete.message', { title: title || t('untitled') }),
    confirmLabel: t('confirm.delete.ok'),
    run: () =>
      void guarded(async () => {
        closeTab(id, true)
        await window.api.notes.deleteForever(id)
        showToast(t('toast.deleted'))
      })
  }
}

export async function togglePin(doc: Doc): Promise<void> {
  await saveMeta(doc, { pinned: !doc.note.pinned })
}

export async function addTags(doc: Doc, names: string[]): Promise<void> {
  const next = mergeTags(doc.note.tags, names)
  if (next.length !== doc.note.tags.length) await saveMeta(doc, { tags: next })
}

export async function removeTag(doc: Doc, tag: string): Promise<void> {
  await saveMeta(doc, { tags: doc.note.tags.filter((x) => x !== tag) })
}

// ---------- rename / delete a tag everywhere ----------

/** Is the list currently filtered on `path` or something below it? */
const filteredUnder = (path: string): boolean => ui.filter.kind === 'tag' && hasTag([ui.filter.tag], path)

export function askRenameTag(path: string): void {
  ui.prompt = {
    title: t('tags.renameTitle'),
    label: t('tags.renameLabel'),
    initial: path,
    confirmLabel: t('tags.renameOk'),
    run: (value) => {
      const to = cleanTag(value)
      if (!to) return void showToast(t('tags.invalid'))
      if (to !== path) void renameTag(path, to)
    }
  }
}

// Main broadcasts `notes:changed` for the changed notes, which refreshes the list and the open tabs.
async function renameTag(from: string, to: string): Promise<void> {
  await flushAll()
  const ids = await guarded(() => window.api.tags.rename(from, to))
  if (!ids) return
  if (ui.filter.kind === 'tag' && filteredUnder(from)) ui.filter = { kind: 'tag', tag: to + ui.filter.tag.slice(from.length) }
}

export function askDeleteTag(path: string): void {
  const n = [...library.all, ...library.trash].filter((x) => hasTag(x.tags, path)).length
  ui.confirm = {
    title: t('tags.deleteTitle'),
    message: t('tags.deleteMessage', { tag: path, n }),
    confirmLabel: t('tags.deleteOk'),
    run: () =>
      void (async () => {
        await flushAll()
        const ids = await guarded(() => window.api.tags.remove(path))
        if (!ids) return
        if (filteredUnder(path)) ui.filter = { kind: 'all' }
      })()
  }
}

// ---------- locked notes ----------

/** "Lock note…" on a plain note, "Change password…" on an unlocked one. */
export function askPassword(doc: Doc): void {
  ui.passwordDialog = { docId: doc.id, mode: doc.note.locked ? 'change' : 'set' }
}

/** Saves, then asks main to forget the key; the `locks:changed` event swaps the editor for the lock panel. */
export async function lockNow(doc: Doc): Promise<void> {
  if (!(await flush(doc))) {
    showToast(t('toast.error', { message: t('save.failed') }))
    return
  }
  await guarded(async () => {
    await window.api.locks.lock(doc.id)
    showToast(t('toast.locked'))
  })
}

export function askRemoveLock(doc: Doc): void {
  ui.confirm = {
    title: t('confirm.removeLock.title'),
    message: t('confirm.removeLock.message', { title: doc.title || t('untitled') }),
    confirmLabel: t('confirm.removeLock.ok'),
    run: () =>
      void guarded(async () => {
        await flush(doc)
        adopt(doc, await window.api.locks.removeLock(doc.id))
        showToast(t('toast.lockRemoved'))
      })
  }
}
