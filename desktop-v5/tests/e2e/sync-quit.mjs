// Sync before quit in the real Electron app, driven over CDP: closing the window with an unsynced edit uploads it first,
// quitting with nothing pending is instant, and "Quit now" in the overlay skips the wait.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=<short dir> node tests/e2e/sync-quit.mjs
// Own temp XDG_CONFIG_HOME per instance, CDP ports 9361/9362, inspector ports +100; every app is killed at the end.
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const apps = []
const dirs = []
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}

async function start(port, folder) {
  const app = launch({ appDir: here, port, env: { COGNOTEZ_TEST_SYNC_FOLDER: folder }, args: [`--inspect=${port + 100}`] })
  app.inspect = port + 100
  app.exited = new Promise((r) => app.child.once('exit', () => r(Date.now())))
  apps.push(app)
  const cdp = await connectCdp(port)
  await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
  return { app, cdp }
}
/** cdp.ev never settles once the window is gone, so every poll of a closing window gets a deadline. */
const soon = (p) => Promise.race([p, sleep(2000).then(() => '')]).catch(() => '')
const api = (cdp, code) => cdp.ev(`(async () => { const api = window.api; ${code} })()`)
/** Runs code in the app's main process over the Node inspector (the app is started with --inspect). */
async function inMain(app, code) {
  const [t] = await until(() => fetch(`http://127.0.0.1:${app.inspect}/json`).then((r) => r.json()), 'the inspector', 10000)
  const ws = new WebSocket(t.webSocketDebuggerUrl)
  await new Promise((res, rej) => ((ws.onopen = res), (ws.onerror = rej)))
  ws.send(JSON.stringify({ id: 1, method: 'Runtime.evaluate', params: { expression: `(() => { const e = process.mainModule.require('electron'); ${code} })()` } }))
  await sleep(200)
  ws.close()
}
/** The two ways a user quits, both through the window's close handling: the X button, and Ctrl+Q / File > Quit. */
const closeWindow = (app) => inMain(app, 'e.BrowserWindow.getAllWindows()[0].close()')
const quitApp = (app) => inMain(app, 'e.app.quit()')
/** Resolves how long the process took to exit after `how(app)` (null = still running after `limit`). */
async function quitAndWait(app, how, limit) {
  const t0 = Date.now()
  await how(app)
  const t = await Promise.race([app.exited, sleep(limit).then(() => null)])
  return t === null ? null : t - t0
}
const logHas = (app, text) => app.log.join('').includes(text)

try {
  const folder = mkdtempSync(join(tmpdir(), 'cgq-folder-'))
  dirs.push(folder)

  // ---- 1. an edit made just before closing reaches the folder ----------------------------------------
  const a = await start(9361, folder)
  const sa = await api(a.cdp, "return api.sync.setup({ transport: 'folder' })")
  check(sa?.configured, 'A sets up the folder sync')
  await until(() => api(a.cdp, 'return (await api.sync.status()).lastSyncAt !== null'), 'the first round', 20000)
  const note = await api(a.cdp, "return api.notes.create({ title: 'Quit note', body: 'first body' })")
  await sleep(300)
  await api(a.cdp, `return api.notes.save({ id: '${note.id}', body: 'edited right before quitting' })`)
  const ms = await quitAndWait(a.app, closeWindow, 15000)
  check(ms !== null && ms < 12000, 'A exits by itself within 12 s of closing its window', ms === null ? 'still running' : `${ms} ms`)
  check(logHas(a.app, 'sync before quit: synced'), 'A logged the final round')

  const b = await start(9362, folder)
  await api(b.cdp, "return api.sync.setup({ transport: 'folder' })")
  await api(b.cdp, 'return api.sync.now()')
  const got = await api(b.cdp, `return api.notes.get('${note.id}').catch(() => null)`)
  check(got?.body === 'edited right before quitting', 'B receives the edit A made just before closing', JSON.stringify(got?.body))

  // ---- 2. nothing pending: closing is instant ---------------------------------------------------------
  await api(b.cdp, 'return api.sync.now()')
  const fast = await quitAndWait(b.app, quitApp, 15000)
  check(fast !== null && fast < 3000, 'Ctrl+Q with nothing pending exits within 3 s', fast === null ? 'still running' : `${fast} ms`)
  check(logHas(b.app, 'sync before quit: skipped'), 'B skipped the final round')

  // ---- 3. the overlay shows during a long final round, and Quit now ends the wait ---------------------
  const folder2 = mkdtempSync(join(tmpdir(), 'cgq-folder-'))
  dirs.push(folder2)
  const c = await start(9361, folder2)
  await api(c.cdp, "return api.sync.setup({ transport: 'folder' })")
  await until(() => api(c.cdp, 'return (await api.sync.status()).lastSyncAt !== null'), 'the first round', 20000)
  await api(c.cdp, 'for (let i = 0; i < 1500; i++) await api.notes.create({ title: `bulk ${i}`, body: `body ${i}` })')
  const t0 = Date.now()
  await closeWindow(c.app)
  const shown = await until(() => soon(c.cdp.ev("document.querySelector('dialog[open] h2')?.textContent ?? ''")), 'the closing overlay', 5000).catch(() => '')
  const progress = shown ? await soon(c.cdp.ev("document.querySelector('dialog[open]')?.innerText ?? ''")) : ''
  check(shown === 'Syncing your changes…', 'the overlay shows "Syncing your changes…"', JSON.stringify(shown))
  if (shown) {
    await soon(c.cdp.shot(join(tmpdir(), 'cgq-overlay.png')))
    process.stdout.write(`overlay text: ${JSON.stringify(progress)}\n`)
    await soon(c.cdp.ev("document.querySelector('dialog[open] button').click()"))
    const t = await Promise.race([c.app.exited, sleep(5000).then(() => null)])
    check(t !== null && t - t0 < 5000, 'Quit now closes the app', t === null ? 'still running' : `${t - t0} ms after the close`)
  } else {
    process.stdout.write('overlay not caught (the round finished first); Quit now not exercised\n')
  }
} catch (err) {
  failures++
  process.stdout.write(`FAIL driver: ${err.stack ?? err}\n`)
} finally {
  if (process.env.E2E_VERBOSE) for (const app of apps) process.stdout.write(`--- app log ${app.cfg}\n${app.log.join('')}`)
  for (const app of apps) app.kill()
  await sleep(500)
  if (!process.env.E2E_KEEP) for (const d of [...dirs, ...apps.map((x) => x.cfg)]) rmSync(d, { recursive: true, force: true })
  process.stdout.write(failures ? `${failures} check(s) failed\n` : 'all e2e checks passed\n')
  process.exit(failures ? 1 : 0)
}
