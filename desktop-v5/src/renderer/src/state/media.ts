// "Insert image, video or audio…": file dialog in main, then the embeds go in at the cursor of the current note.
import { t } from '../i18n'
import { mediaBlock } from '../lib/media'
import { insertText, tabs } from './tabs.svelte'
import { errorText, showToast, ui } from './ui.svelte'

/** Is there a note on screen that can take text? */
export const canInsertMedia = (): boolean => ui.view === 'notes' && !!tabs.current && !tabs.current.readOnly

export async function insertMedia(): Promise<void> {
  const doc = tabs.current
  if (!doc || !canInsertMedia()) return
  let r
  try {
    r = await window.api.media.pick()
  } catch (e) {
    return showToast(t('toast.error', { message: errorText(e) }))
  }
  if (r.skipped.length) showToast(t('toast.mediaSkipped', { n: r.skipped.length }))
  if (!r.refs.length || !tabs.list.includes(doc) || doc.readOnly) return
  const { from } = doc.cm.selection.main
  insertText(doc, mediaBlock(r.refs, doc.cm.doc.sliceString(Math.max(0, from - 2), from)))
}
