// Tag tree in the real Electron app, driven over CDP: the "Untagged" row, and tag rename / delete reaching the sidebar and the open note.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=<short dir> node tests/e2e/tags.mjs
// Own temp XDG_CONFIG_HOME, CDP port 9351; the app is killed at the end. The right-click menu is native (not visible over CDP),
// so rename/delete go through window.api.tags.*, the same calls the menu actions make, and the renderer must follow on its own.
import { resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const port = 9351
const app = launch({ appDir: here, port, env: {} })
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}

let cdp
try {
  cdp = await connectCdp(port)
  await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
  await sleep(500)

  const tagRows = () => cdp.ev("[...document.querySelectorAll('.tags .tag-btn')].map((b) => b.dataset.tag ?? 'UNTAGGED:' + b.querySelector('.n').textContent)")
  const rowTitles = () => cdp.ev("[...document.querySelectorAll('.list .row-title')].map((e) => e.textContent.trim())")
  const chips = () => cdp.ev("[...document.querySelectorAll('.meta .tagl')].map((e) => e.textContent.trim())")
  const seed = (title, tags) => cdp.ev(`window.api.notes.create(${JSON.stringify({ title, body: title, tags })}).then((n) => n.id)`)

  const baseUntagged = await cdp.ev("window.api.notes.list({ kind: 'all' }).then((l) => l.filter((n) => !n.tags.length).length)")
  await seed('zz work note', ['work'])
  const idB = await seed('zz sub note', ['work/a'])
  await seed('zz plain note', [])
  await cdp.ev('location.reload()').catch(() => undefined)
  await sleep(1500)
  await until(() => cdp.ev("!!document.querySelector('.tags .tag-btn')"), 'the tag tree after reload', 10000)

  let rows = await tagRows()
  check(rows.includes('work') && rows.includes('work/a'), 'tag tree shows work and work/a', rows.join(', '))
  check(rows.at(-1) === `UNTAGGED:${baseUntagged + 1}`, 'Untagged is the last row, with the right count', `${rows.at(-1)} (want ${baseUntagged + 1})`)

  await cdp.ev("[...document.querySelectorAll('.tags .tag-btn')].at(-1).click()")
  await until(async () => (await rowTitles()).includes('zz plain note'), 'the Untagged list', 5000)
  const titles = await rowTitles()
  check(titles.length === baseUntagged + 1 && !titles.includes('zz work note') && !titles.includes('zz sub note'), 'Untagged filters the list to notes without tags', titles.join(' | '))
  check(await cdp.ev("[...document.querySelectorAll('.tags .tag-btn')].at(-1).getAttribute('aria-pressed') === 'true'"), 'the Untagged row is aria-pressed')
  check((await cdp.ev("document.querySelector('.list-head').innerText")).startsWith('Untagged'), 'the list heading says Untagged')

  // Open the sub note, then rename work -> projects behind the UI's back.
  await cdp.ev("document.querySelector('.tags .tag-btn[data-tag=\"work/a\"]').click()")
  await until(async () => (await rowTitles()).join() === 'zz sub note', 'the work/a list', 5000)
  await cdp.ev("document.querySelector('.list .row').click()")
  await until(async () => (await chips()).join() === '#work/a', 'the open note to show #work/a', 5000)
  const changed = await cdp.ev("window.api.tags.rename('work', 'projects')")
  check(changed.length === 2 && changed.includes(idB), 'tags.rename returns the changed note ids', JSON.stringify(changed))
  const renamed = await until(async () => (await tagRows()).includes('projects/a'), 'the tree to show projects/a', 5000).catch(() => false)
  rows = await tagRows()
  check(renamed && rows.includes('projects') && !rows.includes('work') && !rows.includes('work/a'), 'rename updated the tag tree', rows.join(', '))
  check(await until(async () => (await chips()).join() === '#projects/a', 'the chip', 5000).catch(() => false), 'rename updated the tags of the open note', (await chips()).join())

  // Case-only rename.
  await cdp.ev("window.api.tags.rename('projects', 'Projects')")
  check(await until(async () => (await tagRows()).includes('Projects/a'), 'the new spelling', 5000).catch(() => false), 'a case-only rename changes the spelling in the tree', (await tagRows()).join(', '))

  await cdp.ev("window.api.tags.remove('Projects')")
  const gone = await until(async () => !(await tagRows()).some((r) => /projects/i.test(r)), 'the tag to vanish', 5000).catch(() => false)
  rows = await tagRows()
  check(gone, 'delete removed the tag and its children from the tree', rows.join(', '))
  check(await until(async () => (await chips()).length === 0, 'the chips', 5000).catch(() => false), 'delete removed the tags from the open note')
  check(await cdp.ev("window.api.notes.list({ kind: 'all' }).then((l) => ['zz work note', 'zz sub note'].every((t) => l.some((n) => n.title === t)))"), 'the notes themselves stay')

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
