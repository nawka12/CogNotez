// Editing a rendered table cell in place, in the real Electron app over CDP: real clicks at a cell's rect, real typing and keys.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=<short dir> node tests/e2e/table-edit.mjs
// Own temp XDG_CONFIG_HOME, CDP port 9361; the app is killed at the end.
import { resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const port = 9361
const app = launch({ appDir: here, port, env: {} })
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}

const LINK = '[Shopee Wiegand Controller](https://shopee.co.id/Wiegand-26-34-Access-Control-Board-Controller-Module-Reader-Converter-i.123456789.9876543210?sp_atk=0f1e2d3c)'
const BODY = `Intro\n\n| Item | Link | Qty |\n| --- | --- | --- |\n| Reader | ${LINK} | 2 |\n| Cable | **bold** | 5 |\n\nAfter`

let cdp
try {
  cdp = await connectCdp(port)
  await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
  await sleep(500)

  const id = await cdp.ev(`window.api.notes.create(${JSON.stringify({ title: 'zz table', body: BODY })}).then((n) => n.id)`)
  await cdp.ev('location.reload()').catch(() => undefined)
  await sleep(1500)
  await until(() => cdp.ev("!!document.querySelector('.list .row')"), 'the list after reload', 10000)
  await cdp.ev("[...document.querySelectorAll('.list .row')].find((e) => e.textContent.includes('zz table')).click()")
  await until(() => cdp.ev("!!document.querySelector('.cm-lp-block[data-table]')"), 'the rendered table', 8000)

  // The page's EditorView, through CodeMirror's DOM back-reference (test-only).
  const V = "document.querySelector('.cm-content').cmTile.root.view"
  const doc = () => cdp.ev(`${V}.state.doc.toString()`)
  const rendered = () => cdp.ev("!!document.querySelector('.cm-lp-block[data-table] table')")
  const cellEd = () => cdp.ev(`(() => { const t = document.querySelector('textarea.cm-lp-cell'); if (!t) return null; const td = t.closest('td, th')
    return { value: t.value, focused: document.activeElement === t, row: td.parentElement.rowIndex, col: td.cellIndex, caret: t.selectionStart, cells: td.closest('tr').cells.length } })()`)
  const click = async (expr) => {
    const r = await cdp.ev(`(() => { const r = (${expr}).getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 } })()`)
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.x, y: r.y })
    for (const type of ['mousePressed', 'mouseReleased']) await cdp.send('Input.dispatchMouseEvent', { type, x: r.x, y: r.y, button: 'left', clickCount: 1 })
    await sleep(150)
  }
  const press = async (key, code, vk, modifiers = 0) => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
    await sleep(150)
  }
  const cell = (r, c) => `document.querySelector('.cm-lp-block[data-table] table').rows[${r}].cells[${c}]`
  await cdp.ev(`${V}.dispatch({ selection: { anchor: 0 } })`)

  // ---- click a cell: only that cell turns into its source ----
  await click(cell(1, 1))
  let ed = await cellEd()
  check(await rendered(), 'after a click the table is still rendered')
  check(ed?.value === LINK && ed.focused && ed.caret === LINK.length, 'the clicked cell shows its raw Markdown, focused, caret at the end', JSON.stringify(ed))
  check(await cdp.ev(`!!${cell(1, 0)}.textContent.includes('Reader') && !!${cell(2, 1)}.querySelector('strong')`), 'other cells stay rendered')

  // ---- typing writes the note, focus stays ----
  let focusKept = true
  for (const ch of 'abc') {
    await cdp.send('Input.insertText', { text: ch })
    await sleep(60)
    focusKept &&= (await cellEd())?.focused === true
  }
  check(focusKept, 'focus stays in the cell after each keystroke')
  check((await doc()).includes(`| ${LINK}abc | 2 |`), 'typing updates the note text', (await doc()).split('\n')[4])
  await cdp.send('Input.insertText', { text: '|' })
  await sleep(60)
  check((await doc()).includes(`| ${LINK}abc\\| | 2 |`) && (await cellEd())?.value === `${LINK}abc|`, '| is written as \\| and shows as |', (await doc()).split('\n')[4])
  const saved = await until(async () => (await cdp.ev(`window.api.notes.get(${JSON.stringify(id)}).then((n) => n.body)`)).includes('abc\\|'), 'autosave', 8000).catch(() => false)
  check(saved, 'the edit reaches the saved note')

  // ---- Tab and Enter ----
  await press('Tab', 'Tab', 9)
  ed = await cellEd()
  check(ed?.row === 1 && ed.col === 2 && ed.value === '2' && ed.focused, 'Tab moves to the next cell', JSON.stringify(ed))
  check(await cdp.ev(`!!${cell(1, 1)}.querySelector('a') && ${cell(1, 1)}.textContent === 'Shopee Wiegand Controllerabc|'`), 'the cell left behind renders again', await cdp.ev(`${cell(1, 1)}.innerHTML`))
  await press('Enter', 'Enter', 13)
  ed = await cellEd()
  check(ed?.row === 2 && ed.col === 2 && ed.value === '5' && ed.focused, 'Enter moves down in the same column', JSON.stringify(ed))
  await cdp.send('Input.insertText', { text: '0' })
  await sleep(60)
  await press('Tab', 'Tab', 9)
  const out = await cdp.ev(`(() => { const v = ${V}; return { line: v.state.doc.lineAt(v.state.selection.main.head).number, col: v.state.selection.main.head - v.state.doc.lineAt(v.state.selection.main.head).from, focus: v.hasFocus } })()`)
  check(!(await cellEd()) && out.line === 7 && out.col === 0 && out.focus && (await rendered()), 'Tab from the last cell leaves below the table, which stays rendered', JSON.stringify(out))

  // ---- Escape: the raw table, cursor in that row ----
  await cdp.ev(`${V}.dispatch({ selection: { anchor: 0 } })`)
  await click(cell(2, 2))
  await press('Escape', 'Escape', 27)
  const esc = await cdp.ev(`(() => { const v = ${V}, h = v.state.selection.main.head, l = v.state.doc.lineAt(h); return { line: l.number, text: l.text, before: l.text.slice(0, h - l.from), focus: v.hasFocus } })()`)
  check(!(await rendered()) && esc.line === 6 && esc.before === '| Cable | **bold** | 50' && esc.focus, 'Escape reveals the raw table with the cursor at the cell', JSON.stringify(esc))

  // ---- blur re-renders; undo afterwards restores ----
  await cdp.ev(`${V}.dispatch({ selection: { anchor: 0 } })`)
  await click(cell(1, 1))
  check((await cellEd())?.value === `${LINK}abc|`, 'the cell shows its edited source again')
  await cdp.send('Input.insertText', { text: 'Z' })
  await sleep(60)
  await click("document.querySelector('.cm-line')")
  check(!(await cellEd()) && (await cdp.ev(`!!${cell(1, 1)}.querySelector('a') && ${cell(1, 1)}.textContent === 'Shopee Wiegand Controllerabc|Z'`)), 'clicking outside ends editing and renders the link again', await cdp.ev(`${cell(1, 1)}.innerHTML`))
  let undos = 0
  for (; undos < 10 && (await doc()) !== BODY; undos++) await press('z', 'KeyZ', 90, 2)
  check((await doc()) === BODY, 'undo after leaving restores the text', `${undos} undo steps`)

  const bad = cdp.events.filter((e) => e.method === 'Runtime.exceptionThrown' || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error'))
  check(bad.length === 0, 'no renderer errors in the console', bad.map((e) => JSON.stringify(e.params).slice(0, 200)).join(' | '))
} catch (e) {
  failures++
  process.stdout.write(`FAIL ${e.stack ?? e}\n`)
} finally {
  cdp?.close()
  app.kill()
}
process.exit(failures ? 1 : 0)
