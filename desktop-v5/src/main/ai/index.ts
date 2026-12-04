// The AI service: config, requests, streaming, abort and chat threads. No Electron imports: ipc.ts is the adapter.
import { randomUUID } from 'node:crypto'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { AiConfig, AiEvent, AiLimits, AiMessage, AiModel, AiRequest, AiStatus, ClaudeAuth, ClaudeLoginState } from '../../shared/api'
import { createRedactor, placeholderRe } from '../../shared/redact'
import * as g from '../guards'
import { tx } from '../store/db'
import type { Secrets } from '../secrets'
import type { Store } from '../store/notes'
import { claudeLogin, claudeLogout, claudeModels, claudeStatus, claudeTest, runClaude, stdinFor } from './claude'
import type { ClaudeEnv, ClaudeLogin } from './claude'
import { AiError, humanize, listModels, streamChat, testConnection, USER_ABORT } from './client'
import type { ClientDeps } from './client'
import { createConfig } from './config'
import { build, TASKS } from './prompts'
import { formatResearch, research } from './research'
import type { Resolver } from './research'

export interface AiDeps {
  store: Pick<Store, 'db' | 'settings'>
  secrets: Pick<Secrets, 'get'>
  /** Tests inject a fake fetch, a fake DNS resolver and short timeouts. */
  fetch?: typeof fetch
  resolve?: Resolver
  firstByteMs?: number
  idleMs?: number
  /** Where `claude` is and where it runs. The app passes its data folder; tests point `bin` at a fake script. */
  claude?: ClaudeEnv
  warn?: (...a: unknown[]) => void
}

/** Where a request's events go. `owner` is the window: its requests are aborted when it goes away. */
export interface AiSink {
  owner: object
  send(e: AiEvent): void
}

const MAX_TEXT = 2 * 1024 * 1024
const MAX_INPUT = 4_000
const MAX_HIDE = 200
const MAX_HIDE_LEN = 4_000
const DROPPED = 'The AI dropped some hidden text, so nothing was changed. Try again.'

const fail = (msg: string): never => {
  throw new Error(`invalid argument: ${msg}`)
}

export function parseRequest(v: unknown): AiRequest {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) fail('request must be an object')
  const o = v as Record<string, unknown>
  for (const k of Object.keys(o)) if (!['kind', 'noteId', 'text', 'input', 'research', 'hide'].includes(k)) fail(`${k} is not allowed`)
  if (typeof o['kind'] !== 'string' || !Object.hasOwn(TASKS, o['kind'])) fail('unknown kind')
  const kind = o['kind'] as AiRequest['kind']
  if (typeof o['text'] !== 'string') fail('text must be a string')
  if ((o['text'] as string).length > MAX_TEXT) fail('text is too long (max 2 MB)')
  if (o['input'] !== undefined && typeof o['input'] !== 'string') fail('input must be a string')
  if (((o['input'] as string | undefined) ?? '').length > MAX_INPUT) fail(`input is too long (max ${MAX_INPUT})`)
  if (o['research'] !== undefined && typeof o['research'] !== 'boolean') fail('research must be a boolean')
  const hide = o['hide']
  if (hide !== undefined) {
    if (!Array.isArray(hide) || hide.length > MAX_HIDE) fail(`hide must be a list of at most ${MAX_HIDE} strings`)
    for (const h of hide as unknown[]) if (typeof h !== 'string' || h.length > MAX_HIDE_LEN) fail(`hide entries must be strings of at most ${MAX_HIDE_LEN} characters`)
  }
  const noteId = o['noteId'] === null ? null : g.id(o['noteId'])
  if (noteId === null && kind !== 'chat') fail('noteId is required')
  if ((kind === 'chat' || kind === 'translate') && !((o['input'] as string | undefined) ?? '').trim()) fail('input is required')
  const req: AiRequest = { kind, noteId, text: o['text'] as string }
  if (o['input'] !== undefined) req.input = o['input'] as string
  if (o['research'] !== undefined) req.research = o['research'] as boolean
  if (hide !== undefined) req.hide = [...(hide as string[])]
  return req
}

export function createAi(deps: AiDeps) {
  const { db, settings } = deps.store
  const { getConfig, setConfig } = createConfig(settings)
  const claude: ClaudeEnv = deps.claude ?? { dir: join(tmpdir(), `cognotez-${process.pid}`, 'claude-cwd') }
  let login: ClaudeLogin | null = null
  const active = new Map<string, { ctl: AbortController; owner: object }>()
  const client: ClientDeps = {
    ...(deps.fetch ? { fetch: deps.fetch } : {}),
    ...(deps.firstByteMs ? { firstByteMs: deps.firstByteMs } : {}),
    ...(deps.idleMs ? { idleMs: deps.idleMs } : {})
  }
  /** Main-only. openrouter has its own key; every other provider uses the generic one, if set. */
  const keyFor = (cfg: AiConfig): string | null =>
    cfg.provider === 'claude-code' ? null : deps.secrets.get(cfg.provider === 'openrouter' ? 'openrouter_api_key' : 'ai_api_key')

  // ---- threads ----------------------------------------------------------------------------
  // A locked note's chat never touches the database: it lives here until the note locks again (`forget`) or the app quits.
  const memory = new Map<string, AiMessage[]>()
  // v4's imported conversations live in `v4-<id>` threads; they are shown with the note's own.
  const threads = (noteId: string | null): [string, string] => [noteId ?? 'global', `v4-${noteId ?? 'global'}`]

  function thread(noteId: string | null): AiMessage[] {
    const rows = db
      .prepare(
        `SELECT id, note_id, role, content, model, created_at FROM ai_messages
         WHERE thread_id IN (?, ?) AND role IN ('user', 'assistant') ORDER BY created_at, rowid`
      )
      .all(...threads(noteId)) as { id: string; note_id: string | null; role: 'user' | 'assistant'; content: string; model: string | null; created_at: number }[]
    const stored = rows.map((r) => ({ id: r.id, noteId: r.note_id, role: r.role, content: r.content, model: r.model, createdAt: r.created_at }))
    const kept = noteId === null ? [] : (memory.get(noteId) ?? [])
    return kept.length ? [...stored, ...kept].sort((a, b) => a.createdAt - b.createdAt) : stored // stable: ties keep stored-first
  }

  function clearThread(noteId: string | null): void {
    db.prepare('DELETE FROM ai_messages WHERE thread_id IN (?, ?)').run(...threads(noteId))
    if (noteId !== null) memory.delete(noteId)
  }

  function saveExchange(noteId: string | null, user: string, assistant: string, model: string, at: number, locked: boolean): void {
    if (locked && noteId !== null) {
      const done = Math.max(Date.now(), at + 1)
      const msg = (role: 'user' | 'assistant', content: string, createdAt: number): AiMessage =>
        ({ id: randomUUID(), noteId, role, content, model: role === 'assistant' ? model || null : null, createdAt })
      memory.set(noteId, [...(memory.get(noteId) ?? []), msg('user', user, at), msg('assistant', assistant, done)])
      return
    }
    const ins = db.prepare('INSERT INTO ai_messages(id, note_id, thread_id, role, content, model, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)')
    const thread = threads(noteId)[0]
    tx(db, () => {
      ins.run(randomUUID(), noteId, thread, 'user', user, null, at)
      ins.run(randomUUID(), noteId, thread, 'assistant', assistant, model || null, Math.max(Date.now(), at + 1))
    })
  }

  // ---- requests ---------------------------------------------------------------------------

  /** Throws for a missing note; says whether it is locked. A locked note's text is only here while it is unlocked, and
   *  the user chose to send it: secrets are hidden as for any note, and its chat stays in memory. */
  function checkNote(noteId: string | null): boolean {
    if (noteId === null) return false
    const row = db.prepare('SELECT locked FROM notes WHERE id = ?').get(noteId) as { locked: number } | undefined
    if (!row) throw new Error('note not found')
    return row.locked !== 0
  }

  function run(raw: unknown, sink: AiSink): { requestId: string } {
    const req = parseRequest(raw)
    const locked = checkNote(req.noteId) // before anything touches the network
    const cfg = getConfig()
    if (!cfg.model && (cfg.provider === 'ollama' || cfg.provider === 'openrouter')) throw new Error('Choose a model in Settings first.')
    const researching = req.kind === 'chat' && req.research === true
    if (researching && !cfg.searxngUrl) throw new Error('Research needs a SearXNG address in Settings.')
    // One redactor per request, so a value gets the same placeholder in the note, the question and the history.
    const hider = createRedactor(req.hide ?? [])
    const safe: AiRequest = { ...req, text: hider.redact(req.text), ...(req.input === undefined ? {} : { input: hider.redact(req.input) }) }
    const history = req.kind === 'chat' ? thread(req.noteId).map((m) => ({ role: m.role, content: hider.redact(m.content) })) : []
    const hidden = hider.entries().length > 0
    const first = build({ req: safe, contextTokens: cfg.contextTokens, history, hidden }) // rejects an oversized edit right here

    const requestId = randomUUID()
    const ctl = new AbortController()
    active.set(requestId, { ctl, owner: sink.owner })
    const started = Date.now()

    const execute = async (): Promise<void> => {
      try {
        let built = first
        if (researching) {
          try {
            const sources = await research(cfg.searxngUrl, safe.input ?? '', {
              signal: ctl.signal,
              ...(deps.fetch ? { fetch: deps.fetch } : {}),
              ...(deps.resolve ? { resolve: deps.resolve } : {})
            })
            built = build({ req: safe, contextTokens: cfg.contextTokens, history, hidden, research: formatResearch(sources) })
          } catch (e) {
            if (ctl.signal.aborted) throw e
            throw new AiError(`Couldn't search the web through SearXNG at ${cfg.searxngUrl}.`)
          }
        }
        let text = ''
        let model = cfg.model
        let limits: AiLimits | undefined
        const shown = hider.stream()
        const emit = (delta: string): void => {
          if (delta) sink.send({ type: 'chunk', requestId, delta })
        }
        const each = (delta: string): void => {
          text += delta
          emit(shown.push(delta)) // only restored text reaches the window
        }
        if (cfg.provider === 'claude-code') {
          const r = await runClaude(claude, {
            model: cfg.model, effort: cfg.effort, system: built.instructions, input: stdinFor(built), signal: ctl.signal,
            firstByteMs: deps.firstByteMs ?? 60_000, idleMs: deps.idleMs ?? 120_000, onDelta: each
          })
          model = r.model || cfg.model
          limits = r.limits
        } else {
          for await (const delta of streamChat(cfg, keyFor(cfg), built.messages, built.temperature, ctl.signal, client)) each(delta)
        }
        emit(shown.end())
        if (!text.trim()) throw new AiError('The model returned an empty reply.')
        if ((req.kind === 'fix' || req.kind === 'translate') && hidden) {
          // An edit replaces the user's own words, so a lost placeholder would silently delete a secret.
          const kept = new Set([...text.matchAll(placeholderRe())].map((m) => Number(m[1])))
          for (const m of safe.text.matchAll(placeholderRe())) if (!kept.has(Number(m[1]))) throw new AiError(DROPPED)
        }
        const reply = hider.restore(text)
        if (req.kind === 'chat') {
          try {
            saveExchange(req.noteId, (req.input ?? '').trim(), reply, model, started, locked)
          } catch (e) {
            deps.warn?.('could not store the chat exchange:', String(e)) // e.g. the note was deleted meanwhile
          }
        }
        sink.send({ type: 'done', requestId, text: reply, model, ...(limits ? { limits } : {}) })
      } catch (e) {
        const aborted = ctl.signal.aborted && ctl.signal.reason === USER_ABORT
        sink.send({ type: 'error', requestId, error: aborted ? 'Cancelled.' : humanize(e, cfg), aborted })
      } finally {
        active.delete(requestId)
      }
    }
    // After the caller has the id, so no event can beat the reply.
    setImmediate(() => void execute())
    return { requestId }
  }

  return {
    getConfig,
    setConfig,
    async models(): Promise<AiModel[]> {
      const cfg = getConfig()
      if (cfg.provider === 'claude-code') return claudeModels(claude)
      return (await listModels(cfg, keyFor(cfg), client)).map((id) => ({ id }))
    },
    test(): Promise<AiStatus> {
      const cfg = getConfig()
      if (cfg.provider === 'claude-code') return claudeTest(cfg, claude)
      return testConnection(cfg, keyFor(cfg), client)
    },
    run,
    /** The cancelled request reports itself with an `error` event (aborted: true). */
    abort(requestId: string, owner?: object): void {
      const a = active.get(requestId)
      if (a && (owner === undefined || a.owner === owner)) a.ctl.abort(USER_ABORT)
    },
    abortOwner(owner: object): void {
      for (const a of active.values()) if (a.owner === owner) a.ctl.abort(USER_ABORT)
    },
    thread,
    clearThread,
    /** Drops the in-memory chats of notes that just locked. */
    forget(ids: string[]): void {
      for (const id of ids) memory.delete(id)
    },
    claude: {
      status: (): Promise<ClaudeAuth> => claudeStatus(claude),
      logout: (): Promise<void> => claudeLogout(claude),
      /** Starts a browser sign-in (a running one is replaced). Follow it with `loginState()`. */
      async login(): Promise<void> {
        login?.cancel()
        login = null
        login = await claudeLogin(claude)
      },
      /** An ended sign-in is reported once, then it is `idle` again. */
      loginState(): ClaudeLoginState {
        if (!login) return { state: 'idle', url: null }
        const url = login.url()
        const ended = login.exited()
        if (ended === null) return { state: 'waiting', url }
        login = null
        return { state: ended ? 'ok' : 'failed', url }
      },
      cancelLogin(): void {
        login?.cancel()
        login = null
      }
    }
  }
}

export type Ai = ReturnType<typeof createAi>
