// One table of app commands: it feeds the application menu, runs the clicks, and lists the shortcuts in the F1 dialog.
// Shortcut model: Electron hands the page a keydown first and fires a menu accelerator only if the page left it alone,
// so CodeMirror's own keys (Mod-F, Mod-H, Mod-Shift-E) and App.svelte's Mod-K / Mod-J win while the editor has focus.
import { openSearchPanel } from '@codemirror/search'
import type { ExportFormat, MenuItemSpec, MenuRole } from '../../../shared/api'
import { openReplace } from '../editor/setup'
import { t } from '../i18n'
import type { Key } from '../i18n'
import { keyCaps } from '../lib/shortcuts'
import { openEditMenu, openModelList, toggleCompanion } from './ai.svelte'
import { aiReady, askEdit, suggestTags } from './aiedit.svelte'
import type { EditKind } from './aiedit.svelte'
import { summarizeNote } from './companion.svelte'
import { createNote } from './actions'
import { backupNow, exportAll, exportNote, importFiles, openSettings } from './data'
import { importFromV4 } from './importer.svelte'
import { insertMedia } from './media'
import { flushAll, tabs } from './tabs.svelte'
import { checkForUpdates, openAboutSettings } from './updates.svelte'
import { MOD, ui } from './ui.svelte'

interface Command {
  label: Key
  accelerator?: string
  run: () => void
}

const MAC = MOD === '⌘'

const exportCurrent = (format: ExportFormat) => (): void => {
  const doc = tabs.current
  if (doc && !doc.note.locked) void exportNote(doc, format)
}
const openPalette = (sub: 'templates' | null) => (): void => {
  ui.paletteSub = sub
  ui.paletteOpen = sub ? true : !ui.paletteOpen
}
const edit = (kind: EditKind) => (): void => askEdit(kind)

export const commands = {
  'file.new': { label: 'note.new', accelerator: 'CmdOrCtrl+N', run: () => void createNote() },
  'file.template': { label: 'palette.newFromTemplate', run: openPalette('templates') },
  'file.save': { label: 'menu.save', accelerator: 'CmdOrCtrl+S', run: () => void flushAll() },
  'file.import': { label: 'palette.importFiles', accelerator: 'CmdOrCtrl+O', run: () => void importFiles() },
  'file.import-v4': { label: 'palette.importV4', run: () => void importFromV4() },
  'file.export-md': { label: 'palette.exportMd', run: exportCurrent('md') },
  'file.export-txt': { label: 'palette.exportTxt', run: exportCurrent('txt') },
  'file.export-pdf': { label: 'palette.exportPdf', run: exportCurrent('pdf') },
  'file.export-all': { label: 'palette.exportAll', run: () => void exportAll() },
  'file.backup': { label: 'palette.backupNow', run: () => void backupNow() },
  'file.settings': { label: 'palette.settings', accelerator: 'CmdOrCtrl+,', run: openSettings },
  'edit.find': {
    label: 'menu.find',
    accelerator: 'CmdOrCtrl+F',
    run: () => {
      const view = tabs.current?.view
      if (view) openSearchPanel(view)
    }
  },
  'edit.replace': {
    label: 'menu.replace',
    accelerator: MAC ? 'Cmd+Alt+F' : 'Ctrl+H',
    run: () => {
      const view = tabs.current?.view
      if (view) openReplace(view)
    }
  },
  'edit.insert-media': { label: 'menu.insertMedia', run: () => void insertMedia() },
  'view.palette': { label: 'palette.label', accelerator: 'CmdOrCtrl+K', run: openPalette(null) },
  'view.companion': { label: 'ai.toggle', accelerator: 'CmdOrCtrl+J', run: toggleCompanion },
  'ai.rewrite': { label: 'palette.rewrite', run: edit('rewrite') },
  'ai.fix': { label: 'palette.fix', run: edit('fix') },
  'ai.translate': { label: 'palette.translate', run: edit('translate') },
  'ai.continue': { label: 'palette.continue', run: edit('continue') },
  'ai.summarize': {
    label: 'palette.summarize',
    run: () => {
      const doc = tabs.current
      if (aiReady(doc)) summarizeNote(doc)
    }
  },
  'ai.tags': { label: 'palette.suggestTags', run: () => void suggestTags() },
  'ai.actions': { label: 'menu.aiActions', accelerator: 'CmdOrCtrl+Shift+E', run: openEditMenu },
  'ai.model': { label: 'palette.switchModel', accelerator: 'CmdOrCtrl+Shift+M', run: openModelList },
  'help.shortcuts': { label: 'menu.shortcuts', accelerator: 'F1', run: () => (ui.shortcutsOpen = true) },
  'help.updates': { label: 'menu.checkUpdates', run: () => void checkForUpdates() },
  'help.about': { label: 'menu.about', run: openAboutSettings }
} satisfies Record<string, Command>

type Id = keyof typeof commands

export function runCommand(id: string): void {
  ;(commands as Record<string, Command | undefined>)[id]?.run()
}

/** A command as a menu item; `accelerator: false` for the context menu, which shows none. */
export function commandItem(id: Id, accelerator = true): MenuItemSpec {
  const c: Command = commands[id]
  return { id, label: t(c.label), ...(accelerator && c.accelerator ? { accelerator: c.accelerator } : {}) }
}

const sep: MenuItemSpec = { type: 'separator' }
const role = (r: MenuRole, label: Key): MenuItemSpec => ({ role: r, label: t(label) })

/** The application menu, in the current language. */
export function appMenu(): MenuItemSpec[] {
  const c = (id: Id): MenuItemSpec => commandItem(id)
  return [
    {
      label: t('menu.file'),
      submenu: [
        c('file.new'), c('file.template'), c('file.save'), sep,
        c('file.import'), c('file.import-v4'),
        { label: t('menu.export'), submenu: [c('file.export-md'), c('file.export-txt'), c('file.export-pdf'), sep, c('file.export-all')] },
        c('file.backup'), sep,
        c('file.settings'), sep,
        role('quit', 'menu.quit')
      ]
    },
    {
      label: t('menu.edit'),
      submenu: [
        role('undo', 'menu.undo'), role('redo', 'menu.redo'), sep,
        role('cut', 'menu.cut'), role('copy', 'menu.copy'), role('paste', 'menu.paste'), role('selectAll', 'menu.selectAll'), sep,
        c('edit.find'), c('edit.replace'), sep,
        c('edit.insert-media')
      ]
    },
    {
      label: t('menu.view'),
      submenu: [
        c('view.palette'), c('view.companion'), sep,
        role('zoomIn', 'menu.zoomIn'), role('zoomOut', 'menu.zoomOut'), role('resetZoom', 'menu.resetZoom'), sep,
        role('togglefullscreen', 'menu.fullscreen'),
        ...(import.meta.env.DEV ? [role('toggleDevTools', 'menu.devTools')] : [])
      ]
    },
    {
      label: t('menu.ai'),
      submenu: [
        c('ai.rewrite'), c('ai.fix'), c('ai.translate'), c('ai.continue'), sep,
        c('ai.summarize'), c('ai.tags'), sep,
        c('ai.actions'), c('ai.model')
      ]
    },
    { label: t('menu.help'), submenu: [c('help.shortcuts'), c('help.updates'), c('help.about')] }
  ]
}

export interface ShortcutRow {
  label: string
  keys: string[]
}

/** Every command with a shortcut, then the keys that live in the editor only. */
export function shortcutRows(): ShortcutRow[] {
  const caps = (acc: string): string[] => keyCaps(acc, MAC)
  return [
    ...Object.values<Command>(commands).filter((c) => c.accelerator).map((c) => ({ label: t(c.label), keys: caps(c.accelerator!) })),
    { label: t('ai.acceptAll'), keys: caps('CmdOrCtrl+Enter') },
    { label: t('ai.rejectAll'), keys: caps('Escape') },
    { label: t('shortcuts.openLink'), keys: [...caps('CmdOrCtrl'), t('shortcuts.click')] }
  ]
}
