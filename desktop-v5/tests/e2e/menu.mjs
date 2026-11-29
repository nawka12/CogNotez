// App-menu accelerators, F1 dialog and Find/Replace in the real Electron app, driven over CDP with real key events.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=<short dir> node tests/e2e/menu.mjs
// Own temp XDG_CONFIG_HOME, CDP port 9350; the app is killed at the end. Native menus can't be inspected over CDP:
// Menu accelerators (Ctrl+N, F1) fire only while the window has OS focus: use no other window during the run.
// Ctrl+N only works if the menu was sent and its accelerator fired, which is what the first check proves.
import { resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const port = 9350
const app = launch({ appDir: here, port, env: {} })
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}

// CTRL = 2, SHIFT = 8. rawKeyDown: a key press with no text, which is what accelerators and shortcuts see.
async function press(cdp, key, code, vk, modifiers = 0) {
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
}

let cdp
try {
  cdp = await connectCdp(port)
  await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
  await cdp.send('Page.bringToFront')
  await sleep(1500) // the menu is sent from an effect right after mount

  const count = () => cdp.ev("window.api.notes.list({ kind: 'all' }).then((n) => n.length)")
  const before = await count()
  await press(cdp, 'n', 'KeyN', 78, 2)
  const made = await until(async () => (await count()) === before + 1, 'Ctrl+N to create a note', 5000).catch(() => false)
  check(made, 'Ctrl+N (menu accelerator) creates a note', `${before} -> ${await count()}`)
  const opened = await until(() => cdp.ev("!!document.querySelector('.cm-editor')"), 'the editor', 5000).catch(() => false)
  check(opened, 'the new note is open in the editor')

  await press(cdp, 'F1', 'F1', 112)
  const dlg = await until(() => cdp.ev("document.querySelector('dialog[aria-labelledby=shortcuts-title]')?.open ? document.querySelector('dialog[aria-labelledby=shortcuts-title]').innerText : ''"), 'the shortcuts dialog', 5000).catch(() => '')
  check(/Ctrl[\s\S]*N/.test(dlg) && /F1/.test(dlg) && /Ctrl[\s\S]*Shift[\s\S]*M/.test(dlg), 'F1 opens the shortcut dialog with the command shortcuts', dlg.replace(/\s+/g, ' ').slice(0, 120))
  await press(cdp, 'Escape', 'Escape', 27)
  check(await until(() => cdp.ev("!document.querySelector('dialog[aria-labelledby=shortcuts-title]')?.open"), 'the dialog to close', 3000).catch(() => false), 'Esc closes the shortcut dialog')

  await cdp.ev("document.querySelector('.cm-content').focus()")
  await press(cdp, 'h', 'KeyH', 72, 2)
  const replace = await until(() => cdp.ev("document.activeElement?.getAttribute('name') === 'replace' && !!document.querySelector('.cm-search')"), 'the replace field', 5000).catch(() => false)
  check(replace, 'Ctrl+H in the editor opens the search panel with Replace focused')
  check(await cdp.ev("document.querySelector('.cm-search')?.innerText.includes('replace all')"), 'the search panel is in the active language (English here)')

  await press(cdp, 'Escape', 'Escape', 27)
  await cdp.ev("document.querySelector('.cm-content').focus()")
  await press(cdp, 'f', 'KeyF', 70, 2)
  check(await until(() => cdp.ev("document.activeElement?.getAttribute('name') === 'search'"), 'the find field', 5000).catch(() => false), 'Ctrl+F in the editor opens the search panel with Find focused')

  // Language switch: the search panel and the shortcut dialog read the new language the next time they open.
  await press(cdp, 'Escape', 'Escape', 27)
  await cdp.ev("window.api.settings.set('ui.language', 'es').then(() => location.reload())").catch(() => undefined)
  await sleep(1500)
  await until(() => cdp.ev("!!document.querySelector('.cm-editor')"), 'the editor after reload', 10000)
  await cdp.ev("document.querySelector('.cm-content').focus()")
  await press(cdp, 'f', 'KeyF', 70, 2)
  const es = await until(() => cdp.ev("document.querySelector('.cm-search')?.innerText ?? ''"), 'the Spanish search panel', 5000).catch(() => '')
  check(es.includes('reemplazar todo'), 'the search panel follows the language (es)', es.replace(/\s+/g, ' ').slice(0, 80))
  await press(cdp, 'F1', 'F1', 112)
  check(await until(() => cdp.ev("document.querySelector('dialog[aria-labelledby=shortcuts-title]')?.innerText.includes('Atajos de teclado')"), 'the Spanish dialog', 5000).catch(() => false), 'the shortcut dialog follows the language (es)')
  await press(cdp, 'Escape', 'Escape', 27)

  await press(cdp, 'k', 'KeyK', 75, 2)
  check(await until(() => cdp.ev("!!document.getElementById('pal-input')?.closest('dialog').open"), 'the palette', 5000).catch(() => false), 'Ctrl+K still opens the palette (and only toggles once)')
  await press(cdp, 'Escape', 'Escape', 27)

  const bad = cdp.events.filter((e) => e.method === 'Runtime.exceptionThrown' || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error'))
  check(bad.length === 0, 'no renderer errors in the console', bad.map((e) => JSON.stringify(e.params).slice(0, 200)).join(' | '))
  const mainLog = app.log.join('').split('\n').filter((l) => /renderer:|Error|invalid argument/.test(l))
  check(mainLog.length === 0, 'no renderer/IPC errors in the main log', mainLog.slice(0, 3).join(' | '))
} catch (e) {
  failures++
  process.stdout.write(`FAIL ${e.stack ?? e}\n`)
} finally {
  cdp?.close()
  app.kill()
}
process.exit(failures ? 1 : 0)
