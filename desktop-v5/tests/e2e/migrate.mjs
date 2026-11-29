// v4 -> v5 migration in the real Electron app, driven over CDP: a v4 profile is imported on first launch with no clicks,
// theme/language/Drive client carry over, the sync hint shows; a relaunch does not import again; a profile that already has notes
// is only offered the import.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=/tmp/cgn node tests/e2e/migrate.mjs
// CDP port 9355. The v4 profile is synthetic and lives in a temp dir (COGNOTEZ_V4_DIR); each v5 profile has its own XDG_CONFIG_HOME.
// localStorage can't be faked here, so the importer reads the JSON mirror (cognotez_data.json). v4 kept theme and language in
// localStorage only; in a JSON file they come from the blob's `settings` entries, which the importer treats the same way.
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const port = 9355
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}

// ---- synthetic v4 profile -----------------------------------------------------------------------------------------
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==', 'base64')
const v4 = mkdtempSync(join(tmpdir(), 'cogn-v4-'))
mkdirSync(join(v4, 'media'))
writeFileSync(join(v4, 'media', 'mg5w30vvs3emcw8uz3.png'), PNG)
const iso = (d) => `2025-09-${d}T10:00:00.000Z`
writeFileSync(join(v4, 'cognotez_data.json'), JSON.stringify({
  notes: {
    n1xxxxxxxxxx1: { id: 'n1xxxxxxxxxx1', title: 'Plain note', content: 'hello from v4', tags: [], created_at: iso('10'), updated_at: iso('10') },
    n2xxxxxxxxxx2: { id: 'n2xxxxxxxxxx2', title: 'Tagged note', content: 'tagged body', tags: ['tagwork0000001'], created_at: iso('11'), updated_at: iso('11') },
    n3xxxxxxxxxx3: { id: 'n3xxxxxxxxxx3', title: 'Media note', content: 'pic ![a](cognotez-media://mg5w30vvs3emcw8uz3)', tags: [], created_at: iso('12'), updated_at: iso('12') }
  },
  tags: { tagwork0000001: { id: 'tagwork0000001', name: 'work' } },
  settings: { theme: { value: 'dark' }, language: { value: 'id' } },
  sync: { enabled: true, provider: 'google-drive' }
}))
writeFileSync(join(v4, 'google-drive-credentials.json'), JSON.stringify({
  installed: { client_id: 'fake-v4.apps.googleusercontent.com', client_secret: 'fake-secret', redirect_uris: ['http://localhost'] }
}))
writeFileSync(join(v4, 'google-drive-tokens.json'), JSON.stringify({ refresh_token: 'fake', access_token: 'fake' }))

/** Starts the app (own CDP page), runs `fn(cdp)`, then kills it and waits for it to exit so the next launch can open the DB. */
async function session(name, cfg, fn, v4Dir = v4) {
  process.stdout.write(`-- ${name}\n`)
  const app = launch({ appDir: here, port, env: { COGNOTEZ_V4_DIR: v4Dir, ...(cfg ? { XDG_CONFIG_HOME: cfg } : {}) } })
  let cdp
  try {
    cdp = await connectCdp(port)
    await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
    await sleep(1500)
    await fn(cdp, app)
    const bad = cdp.events.filter((e) => e.method === 'Runtime.exceptionThrown' || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error'))
    check(bad.length === 0, `${name}: no renderer errors in the console`, bad.map((e) => JSON.stringify(e.params).slice(0, 200)).join(' | '))
    // Opening Settings lists the AI models; with no Ollama running that logs a handled error, which is not what this checks.
    const mainLog = app.log.join('').split('\n').filter((l) => /renderer:|Error|invalid argument/.test(l) && !/'ai:models'/.test(l))
    check(mainLog.length === 0, `${name}: no renderer/IPC errors in the main log`, mainLog.slice(0, 3).join(' | '))
  } catch (e) {
    failures++
    process.stdout.write(`FAIL ${name}: ${e.stack ?? e}\n`)
  } finally {
    cdp?.close()
    const exited = new Promise((r) => app.child.once('exit', r))
    app.kill()
    await Promise.race([exited, sleep(5000)])
  }
  return app.cfg
}

const titles = (c) => c.ev("window.api.notes.list({ kind: 'all' }).then((l) => l.map((n) => n.title).sort())")
const dialogText = (c) => c.ev("document.querySelector('dialog[open]')?.innerText ?? ''")

// ---- 1. fresh profile, v4 data present: imports with no clicks -------------------------------------------------------
const cfg = await session('first launch', undefined, async (c) => {
  await until(async () => (await titles(c)).length === 3, 'the three v4 notes to appear without a click', 20000)
  check(JSON.stringify(await titles(c)) === JSON.stringify(['Media note', 'Plain note', 'Tagged note']), 'the v4 notes were imported', (await titles(c)).join(', '))
  const rec = await c.ev("window.api.settings.get('import.v4')")
  check(rec?.stats?.notes === 3 && rec.stats.media === 1 && rec.stats.tags === 1 && rec.stats.syncWasOn === true, 'import record: 3 notes, 1 tag, 1 media, syncWasOn', JSON.stringify(rec?.stats))
  const tags = await c.ev("window.api.tags.list().then((l) => l.map((t) => t.name))")
  check(tags.includes('work'), 'the tag came along', tags.join(', '))
  const media = await c.ev("window.api.notes.get('n3xxxxxxxxxx3').then((n) => n.body)")
  check(/cognotez-media:\/\/[0-9a-f]{64}/.test(media), 'the media reference points at a stored file', media)

  await until(() => c.ev('!!document.querySelector("dialog[open]")'), 'the summary dialog', 5000)
  const text = await dialogText(c)
  check(/Impor selesai/.test(text), 'summary dialog is open and in Indonesian', text.replace(/\n+/g, ' | '))
  check(/Sinkronisasi Drive dari CogNotez 4/.test(text), 'summary shows the sync line')
  check(await c.ev("document.documentElement.dataset.theme") === 'dark', 'theme is dark')
  check(await c.ev("document.documentElement.lang") === 'id', 'html lang is id')
  check(await c.ev("Promise.all([window.api.settings.get('ui.theme'), window.api.settings.get('ui.language')])").then((v) => v.join() === 'dark,id'), 'ui.theme / ui.language were stored')

  check(await c.clickText('Buka pengaturan sinkronisasi', 'dialog[open] button'), 'the summary has a button for sync settings')
  await until(() => c.ev('!!document.getElementById("h-sync")'), 'Settings -> Sync', 5000)
  await sleep(300)
  const g = await c.ev('window.api.google.status()')
  check(g.clientConfigured === true && g.connected === false, 'google client adopted, not connected', JSON.stringify(g))
  const body = await c.text()
  check(body.includes('Hubungkan akun Google') && !body.includes('Impor berkas klien OAuth Google'), 'Settings shows the connect button, not "import client file"')
})

// ---- 2. relaunch the same profile: nothing imported again --------------------------------------------------------
await session('relaunch', cfg, async (c) => {
  await sleep(2000)
  const t = await titles(c)
  check(t.length === 3, 'still exactly 3 notes after relaunch', t.join(', '))
  check(!(await c.ev('!!document.querySelector("dialog[open]")')), 'no summary dialog on relaunch')
  const d = await c.ev('window.api.importer.detectV4()')
  check(d.found && d.alreadyImported?.stats?.notes === 3, 'detect reports the earlier import', JSON.stringify({ found: d.found, at: !!d.alreadyImported }))
  check(await c.ev("document.documentElement.dataset.theme") === 'dark' && (await c.ev('document.documentElement.lang')) === 'id', 'theme and language persist')
})

// ---- 3. a fresh profile that already has a note (live, or only in the trash): no auto-import, manual import stays ----------
const empty = mkdtempSync(join(tmpdir(), 'cogn-v4-none-'))
for (const trashed of [false, true]) {
  const name = trashed ? 'profile with only a trashed note' : 'profile with a note'
  const own = mkdtempSync(join(tmpdir(), 'cogn-e2e-b-'))
  // Seed with a v4 dir that holds nothing, so the first launch has nothing to import.
  await session(`${name} (seed)`, own, async (c) => {
    const id = await c.ev("window.api.notes.create({ title: 'mine', body: 'mine' }).then((n) => n.id)")
    if (trashed) await c.ev(`window.api.notes.trash(${JSON.stringify(id)})`)
  }, empty)
  await session(name, own, async (c) => {
    await sleep(2500)
    const all = await c.ev("window.api.notes.list({ kind: 'all' }).then((l) => l.map((n) => n.title))")
    check(JSON.stringify(all) === JSON.stringify(trashed ? [] : ['mine']), `${name}: nothing was imported`, all.join(', '))
    check(!(await c.ev('!!document.querySelector("dialog[open]")')), `${name}: no summary dialog`)
    const d = await c.ev('window.api.importer.detectV4()')
    check(d.found && d.alreadyImported === null, `${name}: v4 data is still offered, never imported`, JSON.stringify({ found: d.found, imported: d.alreadyImported }))
    check((await c.ev("document.documentElement.dataset.theme")) !== 'dark' && (await c.ev('document.documentElement.lang')) !== 'id', `${name}: theme and language untouched`)
    if (trashed) {
      check(await c.ev("!!document.body.innerText.match(/Impor catatan Anda dari CogNotez 4|Import your notes from CogNotez 4/)"), `${name}: the manual offer is on screen`)
    }
  })
}

process.stdout.write(failures ? `${failures} check(s) failed\n` : "all e2e checks passed\n")
process.exit(failures ? 1 : 0)
