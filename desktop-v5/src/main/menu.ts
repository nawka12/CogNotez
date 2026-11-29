import { BrowserWindow, Menu } from 'electron'
import type { MenuItemConstructorOptions, WebContents } from 'electron'
import type { MenuItemSpec } from '../shared/api'

/** The validated spec as a native template; an item with an `id` reports its click through `onClick`. */
function template(items: MenuItemSpec[], onClick: (id: string) => void): MenuItemConstructorOptions[] {
  return items.map(({ id, submenu, ...rest }) => ({
    ...rest,
    ...(id ? { click: () => onClick(id) } : {}),
    ...(submenu ? { submenu: template(submenu, onClick) } : {})
  }))
}

/** Clicks come back to the renderer as `menu:command`. macOS gets its app menu in front. */
export function setAppMenu(sender: WebContents, items: MenuItemSpec[]): void {
  const tpl = template(items, (id) => {
    if (!sender.isDestroyed()) sender.send('menu:command', id)
  })
  Menu.setApplicationMenu(Menu.buildFromTemplate(process.platform === 'darwin' ? [{ role: 'appMenu' }, ...tpl] : tpl))
}

/** Resolves the clicked item's id once, or null when the menu closes without one. */
export function popupMenu(sender: WebContents, items: MenuItemSpec[]): Promise<string | null> {
  const window = BrowserWindow.fromWebContents(sender)
  if (!window) return Promise.resolve(null)
  return new Promise((resolve) => {
    // The close callback can run before `click`, so "closed" waits a moment for a click to win.
    Menu.buildFromTemplate(template(items, resolve)).popup({ window, callback: () => setTimeout(() => resolve(null), 50) })
  })
}
