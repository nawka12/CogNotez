// CLI for the Android<->desktop interop test (android/test/interop/desktop_test.dart).
// Usage: node driver.mjs <stateDir> <remoteDir> <command> [json]
// Commands: sync | create | edit | trash | purge | seed | dump. The optional json may carry `passphrase` for any command.
// Prints one line of JSON on stdout (the new id for `create`); everything else goes to stderr.
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { createMedia } from '../../src/main/media'
import { unwrapDek } from '../../src/main/sync/crypto'
import { openRemote, syncRound } from '../../src/main/sync/engine'
import { createFolderTransport } from '../../src/main/sync/folder'
import { openDb } from '../../src/main/store/db'
import { createStore } from '../../src/main/store/notes'

const [stateDir, remoteDir, command, rawArg] = process.argv.slice(2)
interface Arg {
  id: string
  title?: string
  body?: string
  tags?: string[]
  pinned?: boolean
  /** `seed` only: the note's updated_at in ms. */
  updatedAt?: number
  passphrase?: string
}
const arg = (rawArg ? JSON.parse(rawArg) : {}) as Arg

mkdirSync(join(stateDir, 'media'), { recursive: true })
const db = openDb(join(stateDir, 'desktop.db'))
const store = createStore(db)
const media = createMedia(join(stateDir, 'media'), db)
const transport = createFolderTransport(remoteDir)

const opened = await openRemote(transport, { known: null, deviceId: store.deviceId, passphrase: arg.passphrase })
let dek = opened.dek
if (!dek && opened.meta.enc) {
  if (!arg.passphrase) throw new Error('encrypted remote: passphrase required')
  dek = await unwrapDek(arg.passphrase, opened.meta.enc)
}
const remote = { created: opened.meta.created, createdBy: opened.meta.createdBy }

const out = (v: unknown): void => {
  process.stdout.write(JSON.stringify(v) + '\n')
}

switch (command) {
  case 'sync':
    out(await syncRound({ store, media, transport, remote, dek, deviceName: 'desktop' }))
    break
  case 'create':
    out(store.notes.create({ title: arg.title ?? '', body: arg.body ?? '', tags: arg.tags ?? [] }).id)
    break
  case 'edit': {
    const { id, title, body, tags, pinned } = arg
    store.notes.save({ id, title, body, tags, pinned })
    out(id)
    break
  }
  case 'trash':
    store.notes.trash(arg.id)
    out(arg.id)
    break
  case 'purge':
    // Purging needs the note in the trash first, so trash it when it is not there yet.
    if (!(db.prepare('SELECT deleted_at FROM notes WHERE id = ?').get(arg.id) as { deleted_at: number | null }).deleted_at)
      store.notes.trash(arg.id)
    store.notes.deleteForever(arg.id)
    out(arg.id)
    break
  case 'seed':
    // A note as a database that never synced has it: explicit id and updatedAt, a fresh rev, no sync_state row.
    db.prepare('INSERT INTO notes(id, title, body, created_at, updated_at, rev) VALUES (?, ?, ?, ?, ?, ?)').run(
      arg.id, arg.title ?? '', arg.body ?? '', arg.updatedAt ?? 0, arg.updatedAt ?? 0, store.hlc.now()
    )
    out(arg.id)
    break
  case 'dump': {
    const rows = db.prepare('SELECT id, title, body, deleted_at, pinned, archived, locked, cipher, conflict_of, created_at, updated_at, rev FROM notes ORDER BY id').all() as ({ id: string; cipher: Uint8Array | null } & Record<string, unknown>)[]
    out(
      rows.map((r) => ({
        ...r,
        cipher: r.cipher ? Buffer.from(r.cipher).toString('base64') : null,
        tags: (
          db.prepare('SELECT t.name FROM note_tags nt JOIN tags t ON t.id = nt.tag_id WHERE nt.note_id = ? ORDER BY t.name').all(r.id) as { name: string }[]
        ).map((t) => t.name)
      }))
    )
    break
  }
  default:
    throw new Error(`unknown command: ${command}`)
}
db.close()
