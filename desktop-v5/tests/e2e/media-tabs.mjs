// Insert image/video/audio from a file, and tab middle-click close / drag-to-reorder, in the real Electron app over CDP.
// Usage (from desktop-v5/, after `npm run build`): TMPDIR=<short dir> node tests/e2e/media-tabs.mjs   (needs ffmpeg for the sample files)
// Own temp XDG_CONFIG_HOME, CDP port 9353; the app is killed at the end. The native file dialog can't be driven, so
// COGNOTEZ_TEST_MEDIA_FILES (dev-only, like the other COGNOTEZ_TEST_* dialog stand-ins) names the files "picked";
// everything after the dialog (main reads/stores, renderer inserts, live preview renders) is the real code.
// The tab drag uses DOM drag events: CDP can't start a native drag, but the handlers are the same ones.
import { execFileSync } from 'node:child_process'
import { mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { connectCdp, launch, sleep, until } from './cdp.mjs'

const here = resolve(import.meta.dirname, '../..')
const port = 9353
const media = mkdtempSync(join(tmpdir(), 'cogn-media-'))
const ff = (...a) => execFileSync('ffmpeg', ['-y', '-loglevel', 'error', ...a], { cwd: media })
const color = ['-f', 'lavfi', '-i', 'color=c=red:s=64x64:d=0.3:r=10']
ff(...color, '-frames:v', '1', 'pic.png')
ff(...color, '-c:v', 'libvpx', 'clip.webm')
ff(...color, '-c:v', 'libx264', '-pix_fmt', 'yuv420p', 'clip.mp4')
ff('-f', 'lavfi', '-i', 'sine=d=0.3', '-c:a', 'libmp3lame', 'song.mp3')
writeFileSync(join(media, 'notes.txt'), 'not media')
const picked = ['pic.png', 'clip.webm', 'clip.mp4', 'song.mp3', 'notes.txt'].map((n) => join(media, n)).join(':')

const app = launch({ appDir: here, port, env: { COGNOTEZ_TEST_MEDIA_FILES: picked } })
let failures = 0
const check = (ok, what, detail = '') => {
  if (!ok) failures++
  process.stdout.write(`${ok ? 'PASS' : 'FAIL'} ${what}${detail ? `: ${detail}` : ''}\n`)
}
async function press(cdp, key, code, vk, modifiers = 0) {
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers })
}

let cdp
try {
  cdp = await connectCdp(port)
  await until(() => cdp.ev("!!document.querySelector('.app') && !!window.api"), 'the app to render')
  await sleep(500)

  const seed = (title) => cdp.ev(`window.api.notes.create(${JSON.stringify({ title, body: title })}).then((n) => n.id)`)
  const ids = { a: await seed('zz tab A'), b: await seed('zz tab B'), c: await seed('zz tab C'), m: await seed('zz media') }
  await cdp.ev('location.reload()').catch(() => undefined)
  await sleep(1500)
  await until(() => cdp.ev("!!document.querySelector('.list .row')"), 'the list after reload', 10000)

  const open = (title) => cdp.ev(`(() => { const r = [...document.querySelectorAll('.list .row')].find((e) => e.textContent.includes(${JSON.stringify(title)})); r?.click(); return !!r })()`)
  const tabTitles = () => cdp.ev("[...document.querySelectorAll('.tabs .tab')].map((e) => e.querySelector('.tab-open').textContent.trim())")

  // ---- insert media ----
  await open('zz media')
  await until(() => cdp.ev("!!document.querySelector('.cm-editor')"), 'the editor', 5000)
  await cdp.ev("document.querySelector('.cm-content').focus()")
  await press(cdp, 'k', 'KeyK', 75, 2)
  await until(() => cdp.ev("!!document.getElementById('pal-input')?.closest('dialog').open"), 'the palette', 5000)
  await cdp.setValue('#pal-input', 'Insert image')
  await until(() => cdp.ev("document.getElementById('pal-0')?.textContent.includes('Insert image, video or audio')"), 'the palette action', 5000)
  await press(cdp, 'Enter', 'Enter', 13)
  const body = await until(async () => {
    const b = await cdp.ev(`window.api.notes.get(${JSON.stringify(ids.m)}).then((n) => n.body)`)
    return b.includes('<audio') ? b : ''
  }, 'the media markup to be saved', 10000).catch(() => '')
  const refs = [...body.matchAll(/cognotez-media:\/\/[0-9a-f]{64}/g)].map((m) => m[0])
  check(body.includes('![](cognotez-media://') && /<video controls src="cognotez-media:\/\/[0-9a-f]{64}"><\/video>/.test(body) && /<audio controls src="cognotez-media:\/\/[0-9a-f]{64}"><\/audio>/.test(body), 'palette action inserts ![](), <video controls> and <audio controls> at the cursor', JSON.stringify(body))
  check((body.match(/<video/g) ?? []).length === 2 && refs.length === 4, 'png, webm, mp4 and mp3 were inserted; the .txt was left out', `${refs.length} refs`)
  check(/\n\n<video[^\n]*<\/video>\n\n/.test(body), 'each embed is its own paragraph')
  check(await cdp.ev("document.querySelector('.toast, [role=status]')?.textContent.includes('1 file skipped') ?? false"), 'a toast reports the skipped file')

  const count = () => cdp.ev("(() => { const e = document.querySelector('.cm-editor'); return `${e.querySelectorAll('video').length} video, ${e.querySelectorAll('audio').length} audio, ${e.querySelectorAll('img.cm-lp-img').length} img` })()")
  const dom = await until(async () => (await count()).startsWith('2 video, 1 audio, 1 img') ? 'ok' : '', 'live preview media', 8000).catch(() => '')
  check(dom === 'ok', 'live preview renders 2 <video>, 1 <audio> and 1 <img> in the editor', await count())
  await sleep(1000)
  const state = await cdp.ev("(() => { const e = document.querySelector('.cm-editor'); return { img: e.querySelector('img.cm-lp-img').naturalWidth, video: [...e.querySelectorAll('video')].map((v) => v.readyState + '/' + (v.error?.code ?? 0)), audio: e.querySelector('audio').readyState + '/' + (e.querySelector('audio').error?.code ?? 0), controls: [...e.querySelectorAll('video, audio')].every((m) => m.controls) } })()")
  check(state.img === 64 && state.controls, 'the image loads and the players have controls', JSON.stringify(state))
  check(state.video.every((v) => /^[1-4]\/0$/.test(v)) && /^[1-4]\/0$/.test(state.audio), 'webm, mp4 and mp3 load without a media error', JSON.stringify(state))

  // ---- tabs ----
  for (const n of ['zz tab A', 'zz tab B', 'zz tab C']) {
    await open(n)
    await until(async () => (await cdp.ev("document.querySelector('.tabs .tab [aria-selected=true]')?.textContent.trim()")) === n, `tab ${n}`, 5000)
  }
  let titles = await tabTitles()
  check(titles.join() === 'zz media,zz tab A,zz tab B,zz tab C', 'four tabs are open in opening order', titles.join())

  const center = (title) => cdp.ev(`(() => { const t = [...document.querySelectorAll('.tabs .tab')].find((e) => e.textContent.includes(${JSON.stringify(title)})); const r = t.getBoundingClientRect(); return { x: r.left + r.width / 2 - 10, y: r.top + r.height / 2 } })()`)
  const middle = async (title) => {
    const { x, y } = await center(title)
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'middle', buttons: 4, clickCount: 1 })
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'middle', buttons: 0, clickCount: 1 })
  }
  await middle('zz tab B')
  const closed = await until(async () => !(await tabTitles()).includes('zz tab B'), 'the middle-clicked tab to close', 3000).catch(() => false)
  titles = await tabTitles()
  check(closed && titles.join() === 'zz media,zz tab A,zz tab C', 'middle-click closes that tab only', titles.join())
  const sel = await cdp.ev("document.querySelector('.tabs .tab [aria-selected=true]')?.textContent.trim()")
  check(sel === 'zz tab C', 'the current tab stays current', sel)

  // Drag "zz tab C" onto the left half of "zz media": it goes first. Then "zz media" onto the right half of "zz tab C": it goes last.
  const drag = (from, to, side) => cdp.ev(`(async () => {
    const tabs = [...document.querySelectorAll('.tabs .tab')]
    const src = tabs.find((e) => e.textContent.includes(${JSON.stringify(from)}))
    const dst = tabs.find((e) => e.textContent.includes(${JSON.stringify(to)}))
    const dt = new DataTransfer()
    const r = dst.getBoundingClientRect()
    const x = ${side === 'left'} ? r.left + 4 : r.right - 4
    const fire = (el, type, extra = {}) => el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, clientX: x, clientY: r.top + 5, ...extra }))
    fire(src, 'dragstart')
    fire(dst, 'dragover')
    await new Promise((r) => setTimeout(r, 50)) // Svelte paints the marker a tick later
    const marker = dst.dataset.drop ?? null
    const dropOk = fire(dst, 'drop') === false
    fire(src, 'dragend')
    await new Promise((r) => setTimeout(r, 50))
    return { marker, dropOk, after: document.querySelectorAll('[data-drop]').length }
  })()`)
  let r = await drag('zz tab C', 'zz media', 'left')
  await sleep(200)
  titles = await tabTitles()
  check(r.marker === 'before' && r.after === 0, 'dragover shows the insertion marker on the left, and it clears after the drop', JSON.stringify(r))
  check(titles.join() === 'zz tab C,zz media,zz tab A', 'dropping on the left half moves the tab before the target', titles.join())
  r = await drag('zz tab C', 'zz tab A', 'right')
  await sleep(200)
  titles = await tabTitles()
  check(r.marker === 'after' && titles.join() === 'zz media,zz tab A,zz tab C', 'dropping on the right half moves the tab after the target', `${r.marker} ${titles.join()}`)
  r = await drag('zz media', 'zz media', 'right')
  titles = await tabTitles()
  check(titles.join() === 'zz media,zz tab A,zz tab C' && r.marker === null, 'dropping a tab on itself changes nothing', titles.join())
  await drag('zz tab C', 'zz media', 'left')
  titles = await tabTitles()
  check(titles.join() === 'zz tab C,zz media,zz tab A', 'reordered once more for the reload check', titles.join())

  // A file drag over a tab must not be swallowed, and a tab drag over the editor must not insert anything.
  const editorDrop = await cdp.ev(`(() => {
    const src = document.querySelector('.tabs .tab'); const dt = new DataTransfer()
    src.dispatchEvent(new DragEvent('dragstart', { bubbles: true, dataTransfer: dt }))
    const ed = document.querySelector('.cm-content'); const before = document.querySelector('.cm-editor').innerText
    const over = ed.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt }))
    ed.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }))
    src.dispatchEvent(new DragEvent('dragend', { bubbles: true, dataTransfer: dt }))
    return { over, same: before === document.querySelector('.cm-editor').innerText }
  })()`)
  check(editorDrop.over === true && editorDrop.same, 'a tab drag over the editor is not a drop target and inserts nothing', JSON.stringify(editorDrop))

  await sleep(600) // let the session saver write ui.tabs
  const saved = await cdp.ev("window.api.settings.get('ui.tabs')")
  check(JSON.stringify(saved) === JSON.stringify([ids.c, ids.m, ids.a]), 'the new order is saved in ui.tabs', JSON.stringify(saved))
  await cdp.ev('location.reload()').catch(() => undefined)
  await sleep(1500)
  await until(() => cdp.ev("document.querySelectorAll('.tabs .tab').length === 3"), 'the tabs after reload', 10000)
  titles = await tabTitles()
  check(titles.join() === 'zz tab C,zz media,zz tab A', 'the order survives a reload (session restore)', titles.join())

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
