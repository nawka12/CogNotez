// Right-click menu. Main reports the click (spelling suggestions, edit flags); this decides what to offer and runs the pick.
import type { ContextMenuParams, MenuItemSpec } from '../../../shared/api'
import { t } from '../i18n'
import { askDeleteTag, askRenameTag } from './actions'
import { aiReady } from './aiedit.svelte'
import { commandItem, runCommand } from './commands'
import { canInsertMedia } from './media'
import { tabs } from './tabs.svelte'

const sep: MenuItemSpec = { type: 'separator' }
const SPELL = 'spell.'
const TAG_PATH = '[data-tag]'

/** The DOM `contextmenu` event fires just before main's, so it tells where the click landed. */
let target: EventTarget | null = null

async function show(p: ContextMenuParams): Promise<void> {
  const items: MenuItemSpec[] = []
  const group = (more: MenuItemSpec[]): void => {
    if (more.length) items.push(...(items.length ? [sep] : []), ...more)
  }
  const suggestions = p.suggestions.slice(0, 6)
  if (p.misspelledWord) {
    group([
      ...suggestions.map((label, i) => ({ id: `${SPELL}${i}`, label })),
      { id: `${SPELL}add`, label: t('menu.addToDictionary') }
    ])
  }
  const f = p.editFlags
  if (p.isEditable) {
    group([
      { role: 'cut', label: t('menu.cut'), enabled: f.canCut },
      { role: 'copy', label: t('menu.copy'), enabled: f.canCopy },
      { role: 'paste', label: t('menu.paste'), enabled: f.canPaste },
      { role: 'selectAll', label: t('menu.selectAll'), enabled: f.canSelectAll }
    ])
  } else if (p.selectionText) group([{ role: 'copy', label: t('menu.copy') }])
  const tag = target instanceof Element ? target.closest<HTMLElement>(TAG_PATH)?.dataset['tag'] : undefined
  if (tag) group([{ id: 'tag.rename', label: t('tags.rename') }, { id: 'tag.delete', label: t('tags.delete') }])
  if (target instanceof Element && target.closest('.cm-editor') && aiReady(tabs.current)) {
    const ids = p.selectionText.trim() ? (['ai.rewrite', 'ai.fix', 'ai.translate'] as const) : (['ai.continue'] as const)
    group(ids.map((id) => commandItem(id, false)))
  }
  if (target instanceof Element && target.closest('.cm-editor') && canInsertMedia()) group([commandItem('edit.insert-media', false)])
  if (!items.length) return
  const id = await window.api.app.popup(items)
  if (!id) return
  if (id === `${SPELL}add`) await window.api.app.addToDictionary(p.misspelledWord)
  else if (tag && id === 'tag.rename') askRenameTag(tag)
  else if (tag && id === 'tag.delete') askDeleteTag(tag)
  else if (id.startsWith(SPELL)) await window.api.app.replaceMisspelling(suggestions[Number(id.slice(SPELL.length))] ?? '')
  else runCommand(id)
}

/** Starts listening; returns the stop function. */
export function startContextMenu(): () => void {
  const remember = (e: MouseEvent): void => void (target = e.target)
  window.addEventListener('contextmenu', remember, true)
  const off = window.api.onContextMenu((p) => void show(p).catch(() => undefined))
  return () => {
    window.removeEventListener('contextmenu', remember, true)
    off()
  }
}
