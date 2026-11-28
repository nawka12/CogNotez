// The "Claude (subscription)" provider: every request runs the user's own, installed Claude Code CLI (`claude`) in
// print mode, and sign-in/out wrap `claude auth login/status/logout`. Deliberate limits, do not "optimize" them away:
//   - CogNotez never reads Claude Code's credential files or keychain entries, never calls api.anthropic.com itself and
//     never sends Claude Code's headers or user agent. Everything goes through the `claude` binary.
//   - The note and the chat history reach the CLI through stdin only. argv (world-readable in /proc) holds flags, the
//     model alias and the instructions-only system prompt.
//   - The CLI runs in an empty private folder (`<userData>/claude-cwd`, 0700) with `--safe-mode` and no tools, so it
//     picks up no CLAUDE.md, project settings, hooks, MCP servers or skills, and can't touch the user's files.
//
// Output is `--output-format stream-json`: JSON lines. `text_delta` stream events are the chunks, `system/init` names
// the model, the last `rate_limit_event` carries the 5-hour and weekly usage the CLI itself reports, and `result` ends it.
// Port of desktop-rs/core/src/ai/claude.rs.
import { spawn } from 'node:child_process'
import type { ChildProcess, SpawnOptions } from 'node:child_process'
import { accessSync, chmodSync, constants, mkdirSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { delimiter, isAbsolute, join } from 'node:path'
import type { AiConfig, AiLimits, AiLimitWindow, AiModel, AiStatus, ClaudeAuth } from '../../shared/api'
import { AiError, LineBuffer } from './client'
import type { Built } from './prompts'

/** The entry of the CLI's model list that means "no `--model`": the CLI picks. */
export const DEFAULT_MODEL = 'default'

/** `--model` is left out for an empty value and for the list's "default" entry. */
export const isDefaultModel = (model: string): boolean => model === '' || model === DEFAULT_MODEL

/** Everything but the model and the system prompt, which follow. The prompt itself goes to stdin. */
export const RUN_ARGS: readonly string[] = [
  '-p', '--output-format', 'stream-json', '--include-partial-messages', '--verbose',
  '--safe-mode', '--tools', '', '--disable-slash-commands', '--strict-mcp-config', '--no-session-persistence'
]
/** The sandbox flags: same as a chat's. */
const SANDBOX_ARGS = RUN_ARGS.slice(5)

const AUTH_MS = 15_000
export const INSTALL = "Claude Code isn't installed. Install it, then sign in from Settings."
export const SIGN_IN = "You're not signed in to Claude. Sign in from Settings."
const INIT_ID = 'cognotez-init'

/** Where to find `claude` and where to run it. */
export interface ClaudeEnv {
  /** Tests (and unpackaged builds, through COGNOTEZ_CLAUDE_BIN) point this at a fake script. Unset = search for `claude`. */
  bin?: string
  /** The empty working folder. Created (0700) on first use. */
  dir: string
}

// ---- the child ---------------------------------------------------------------------------

/**
 * Claude Code reads these to decide who is calling and how to meter it. Same environment T3 Code gives its `claude -p`
 * children (pingdotgg/t3code PR #25597): print mode launched as an SDK/print entrypoint drains the 5-hour limit faster,
 * so we name ourselves honestly instead (never "cli", never the interactive TUI), and drop whatever a Claude Code session
 * we may have been started from leaked into our environment, so we aren't treated as its child.
 */
const ENTRYPOINT = 'cognotez'
const INHERITED = [
  'CLAUDECODE', 'CLAUDE_CODE_SESSION_ID', 'CLAUDE_CODE_HOST_SESSION_ID', 'CLAUDE_CODE_CHILD_SESSION', 'CLAUDE_CODE_SESSION_ATTENDED',
  'CLAUDE_CODE_MESSAGING_SOCKET', 'CLAUDE_CODE_MESSAGING_TOKEN', 'CLAUDE_CODE_EXECPATH', 'CLAUDE_CODE_DESKTOP_APP_VERSION',
  'CLAUDE_EFFORT', 'CLAUDE_PID', 'CLAUDE_AGENT_SDK_VERSION', 'ELECTRON_RUN_AS_NODE'
]

/** Applied to every `claude` process we start. Everything else (CLAUDE_CONFIG_DIR, PATH, proxies) is inherited. */
export function scrubEnv(base: NodeJS.ProcessEnv = process.env): NodeJS.ProcessEnv {
  const env = { ...base }
  for (const k of INHERITED) delete env[k]
  // A subscription provider must not silently bill an API key that happens to be set.
  delete env['ANTHROPIC_API_KEY']
  delete env['ANTHROPIC_AUTH_TOKEN']
  env['CLAUDE_CODE_ENTRYPOINT'] = ENTRYPOINT
  return env
}

function isExec(p: string): boolean {
  try {
    if (!statSync(p).isFile()) return false
    accessSync(p, constants.X_OK)
    return true
  } catch {
    return false
  }
}

/** PATH first (a GUI app may not have ~/.local/bin on it), then the places the installers use. */
function binary(env: ClaudeEnv): string {
  if (env.bin !== undefined) {
    if (isExec(env.bin)) return env.bin
    throw new AiError(INSTALL)
  }
  const names = process.platform === 'win32' ? ['claude.exe'] : ['claude']
  const found = (process.env['PATH'] ?? '').split(delimiter).filter((p) => p && isAbsolute(p)).flatMap((p) => names.map((n) => join(p, n)))
  const home = homedir()
  found.push(...['.local/bin/claude', '.claude/local/claude', '.npm-global/bin/claude'].map((p) => join(home, p)))
  found.push('/usr/local/bin/claude', '/opt/homebrew/bin/claude')
  const hit = found.find(isExec)
  if (!hit) throw new AiError(INSTALL)
  return hit
}

function cwd(env: ClaudeEnv): string {
  try {
    mkdirSync(env.dir, { recursive: true, mode: 0o700 })
    chmodSync(env.dir, 0o700)
  } catch {
    throw new AiError("Couldn't prepare the folder Claude Code runs in.")
  }
  return env.dir
}

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms))

/** Starts `claude` with `args`. A freshly written script can briefly be "text file busy" (ETXTBSY): try again. */
async function start(env: ClaudeEnv, args: readonly string[], stdio: SpawnOptions['stdio']): Promise<ChildProcess> {
  const bin = binary(env)
  const opts: SpawnOptions = { cwd: cwd(env), env: scrubEnv(), stdio, shell: false, windowsHide: true }
  for (let attempt = 0; ; attempt++) {
    let child: ChildProcess
    try {
      child = spawn(bin, [...args], opts)
    } catch {
      throw new AiError("Couldn't start Claude Code.") // e.g. a NUL byte in an argument
    }
    const err = await new Promise<NodeJS.ErrnoException | null>((resolve) => {
      child.once('spawn', () => resolve(null))
      child.once('error', resolve)
    })
    if (!err) return child
    if (err.code === 'ETXTBSY' && attempt < 10) await sleep(20)
    else throw new AiError(err.code === 'ENOENT' ? INSTALL : "Couldn't start Claude Code.")
  }
}

/** Stops the process and lets go of its output, so a reader waiting on it ends right away. */
const kill = (child: ChildProcess): void => {
  child.kill('SIGKILL')
  child.stdout?.destroy()
}

/** Resolves the exit code (null if killed by a signal). */
const exitOf = (child: ChildProcess): Promise<number | null> =>
  new Promise((resolve) => {
    if (child.exitCode !== null || child.signalCode !== null) return resolve(child.exitCode)
    child.once('exit', (code) => resolve(code))
  })

/** stderr as it arrives, capped; `settled()` resolves once the stream has closed (or after `ms`). */
function collect(child: ChildProcess): { text(): string; settled(ms: number): Promise<void> } {
  let buf = ''
  child.stderr?.setEncoding('utf8')
  child.stderr?.on('data', (d: string) => {
    if (buf.length < 65_536) buf += d
  })
  const closed = new Promise<void>((resolve) => (child.stderr ? child.stderr.once('close', () => resolve()) : resolve()))
  return { text: () => buf, settled: (ms) => Promise.race([closed, sleep(ms)]) }
}

/** stdout as lines. Ends with the stream, or when the child is killed. */
async function* lines(child: ChildProcess): AsyncGenerator<string> {
  const out = child.stdout
  if (!out) return
  out.setEncoding('utf8')
  const buf = new LineBuffer()
  try {
    for await (const chunk of out as AsyncIterable<string>) yield* buf.push(chunk)
  } catch {
    return // destroyed along with the kill
  }
  yield* buf.flush()
}

/** Runs a short command to its end. */
async function capture(env: ClaudeEnv, args: string[]): Promise<{ ok: boolean; out: string; err: string }> {
  const child = await start(env, args, ['ignore', 'pipe', 'pipe'])
  const timer = setTimeout(() => kill(child), AUTH_MS)
  let out = ''
  const err = collect(child)
  child.stdout?.setEncoding('utf8')
  child.stdout?.on('data', (d: string) => {
    if (out.length < 1_000_000) out += d
  })
  try {
    const code = await exitOf(child)
    if (child.signalCode) throw new AiError("Claude Code didn't answer in time.")
    await err.settled(500)
    return { ok: code === 0, out, err: err.text() }
  } finally {
    clearTimeout(timer)
    kill(child)
  }
}

// ---- limits ------------------------------------------------------------------------------

const num = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) ? v : undefined)
const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined)
const obj = (v: unknown): Record<string, unknown> | undefined => (typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : undefined)

/** Drops the undefined fields, so the object crosses IPC and `toEqual`s without them. */
function defined<T extends object>(o: T): T {
  for (const k of Object.keys(o) as (keyof T)[]) if (o[k] === undefined) delete o[k]
  return o
}

/** `event` is the whole JSON line. Lenient: a missing or odd field is just left out. */
export function parseLimits(event: unknown): AiLimits | null {
  const info = obj(obj(event)?.['rate_limit_info'])
  if (!info) return null
  const status = str(info['status'])
  const resetsAt = num(info['resetsAt'])
  const windows: AiLimitWindow[] = Object.entries(obj(info['unifiedWindows']) ?? {}).map(([name, w]) => {
    const o = obj(w) ?? {}
    return defined({ name, utilization: num(o['utilization']), resetsAt: num(o['resetsAt']), status: str(o['status']) })
  })
  const type = str(info['rateLimitType'])
  if (!windows.length && type) windows.push(defined({ name: type, utilization: num(info['utilization']), resetsAt, status }))
  return defined({ status, resetsAt, windows })
}

/** The window is closed: no more requests until it resets. */
const reached = (w: AiLimitWindow): boolean => w.status !== undefined && !w.status.startsWith('allowed')

/** The window that has run out, with the time it comes back. */
function closed(l: AiLimits): { name?: string; resetsAt?: number } | null {
  const w = l.windows.find(reached)
  if (w) return { name: w.name, resetsAt: w.resetsAt ?? l.resetsAt }
  return l.status !== undefined && !l.status.startsWith('allowed') ? { resetsAt: l.resetsAt } : null
}

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
const two = (n: number): string => String(n).padStart(2, '0')

/** "14:30" when it's today, otherwise "Tue 26 Nov, 14:30": local time. */
export function resetTime(ts: number): string {
  const t = new Date(ts * 1000)
  if (Number.isNaN(t.getTime())) return ''
  const hm = `${two(t.getHours())}:${two(t.getMinutes())}`
  return t.toDateString() === new Date().toDateString() ? hm : `${DAYS[t.getDay()]} ${t.getDate()} ${MONTHS[t.getMonth()]}, ${hm}`
}

const windowLabel = (name: string): string => (name === 'five_hour' ? '5-hour' : name === 'seven_day' ? 'weekly' : name.replaceAll('_', ' '))

// ---- errors ------------------------------------------------------------------------------

function limitError(window: string | undefined, resets: number | undefined): AiError {
  const what = window === undefined ? 'usage' : windowLabel(window)
  const at = resets === undefined ? '' : resetTime(resets)
  return new AiError(at ? `Your Claude ${what} limit is reached. It resets at ${at}.` : `Your Claude ${what} limit is reached. Try again later.`)
}

/** Never cuts a surrogate pair in half. */
const truncate = (s: string, max: number): string => {
  const cut = s.slice(0, max)
  return s.length > max && /[\ud800-\udbff]$/.test(cut) ? cut.slice(0, -1) : cut
}

/** The CLI's own message, reduced to a sentence for the user. The prompt is never part of it. */
function failure(msg: string, limits?: AiLimits | null): AiError {
  const c = limits ? closed(limits) : null
  if (c) return limitError(c.name, c.resetsAt)
  const lower = msg.toLowerCase()
  if (['not logged in', '/login', 'invalid api key', 'authentication', 'oauth token', '401'].some((k) => lower.includes(k))) return new AiError(SIGN_IN)
  if (lower.includes('limit') && ['reached', 'exceeded', 'resets', 'usage limit', 'rate limit'].some((k) => lower.includes(k))) {
    return limitError(undefined, limits?.resetsAt)
  }
  const clean = truncate(msg.split(/\s+/).filter(Boolean).join(' '), 300)
  return new AiError(clean ? `Claude Code reported an error: ${clean}` : 'Claude Code stopped without a reply.')
}

// ---- running -----------------------------------------------------------------------------

/** What goes to stdin: the note block, the earlier turns as a labeled transcript, then the current message. */
export function stdinFor(b: Built): string {
  const last = b.messages.at(-1)?.content ?? ''
  const earlier = b.messages.slice(1, -1)
  const parts: string[] = []
  if (b.context) parts.push(b.context)
  if (earlier.length) {
    const turns = earlier.map((m) => `${m.role === 'assistant' ? 'Assistant' : 'User'}: ${m.content}`)
    parts.push(`Earlier messages in this conversation:\n\n${turns.join('\n\n')}`)
    parts.push(`Current message from the user:\n\n${last}`)
  } else parts.push(last)
  return parts.join('\n\n')
}

export interface Reply {
  text: string
  /** From the init event; empty if the CLI never said. */
  model: string
  limits?: AiLimits
}

export interface RunOptions {
  model: string
  effort: string
  system: string
  input: string
  signal: AbortSignal
  firstByteMs: number
  idleMs: number
  onDelta(text: string): void
}

class Stream {
  model = ''
  text = ''
  limits: AiLimits | null = null
  result: { bad: boolean; text: string } | null = null

  feed(line: string, onDelta: (t: string) => void): void {
    let v: Record<string, unknown> | undefined
    try {
      v = obj(JSON.parse(line))
    } catch {
      return
    }
    if (!v) return
    const ev = obj(v['event'])
    const delta = obj(ev?.['delta'])
    switch (v['type']) {
      case 'system':
        if (v['subtype'] === 'init') this.model = str(v['model']) ?? ''
        break
      case 'stream_event': {
        const t = str(delta?.['text'])
        if (ev?.['type'] === 'content_block_delta' && delta?.['type'] === 'text_delta' && t) {
          this.text += t
          onDelta(t)
        }
        break
      }
      case 'rate_limit_event':
        this.limits = parseLimits(v) ?? this.limits
        break
      case 'result': {
        const sub = str(v['subtype'])
        const bad = typeof v['is_error'] === 'boolean' ? v['is_error'] : sub !== undefined && sub !== 'success'
        this.result = { bad, text: str(v['result']) ?? '' }
        break
      }
    }
  }
}

/** Runs one request through the CLI. Chunks go to `onDelta`; the timers are the HTTP path's (`firstByteMs` until the
 *  first line of output, `idleMs` between lines) and aborting the signal kills the process. */
export async function runClaude(env: ClaudeEnv, o: RunOptions): Promise<Reply> {
  const args = [...RUN_ARGS, ...(isDefaultModel(o.model) ? [] : ['--model', o.model]), ...(o.effort ? ['--effort', o.effort] : []), '--system-prompt', o.system]
  const child = await start(env, args, ['pipe', 'pipe', 'pipe'])
  const stderr = collect(child)
  const exited = exitOf(child)
  let timeout: AiError | undefined
  let timer: NodeJS.Timeout | undefined
  const arm = (ms: number, message: string): void => {
    clearTimeout(timer)
    timer = setTimeout(() => {
      timeout = new AiError(message)
      kill(child)
    }, ms)
  }
  const onAbort = (): void => kill(child)
  o.signal.addEventListener('abort', onAbort, { once: true })
  try {
    if (o.signal.aborted) onAbort()
    // A note can be bigger than the pipe, and the child may exit before reading it all: errors here are not ours to report.
    child.stdin?.on('error', () => undefined)
    child.stdin?.end(o.input)
    const st = new Stream()
    arm(o.firstByteMs, `Claude Code didn't respond within ${Math.round(o.firstByteMs / 1000)} seconds.`)
    for await (const line of lines(child)) {
      arm(o.idleMs, 'Claude Code stopped responding.')
      st.feed(line, o.onDelta)
    }
    if (o.signal.aborted) throw o.signal.reason
    if (timeout) throw timeout
    clearTimeout(timer)

    // Output is closed: it should exit right away.
    const code = await Promise.race([exited, sleep(3000).then(() => undefined)])
    if (o.signal.aborted) throw o.signal.reason
    await stderr.settled(300)
    const err = stderr.text()
    const limits = st.limits ?? undefined
    const model = st.model
    const r = st.result
    if (r?.bad) throw failure(r.text.trim() ? r.text : err, st.limits)
    if (r) {
      if (!st.text && r.text) {
        o.onDelta(r.text) // no partial messages came through: the answer arrives whole
        st.text = r.text
      }
      return { text: st.text, model, ...(limits ? { limits } : {}) }
    }
    // No result line: what came through counts if the CLI didn't fail (or never exited).
    if ((code === undefined || code === 0) && st.text) return { text: st.text, model, ...(limits ? { limits } : {}) }
    throw failure(err, st.limits)
  } finally {
    clearTimeout(timer)
    o.signal.removeEventListener('abort', onAbort)
    kill(child)
  }
}

// ---- models ------------------------------------------------------------------------------

/**
 * The models this CLI offers, as it reports them to its SDK clients. `initialize` is answered from local data: no model
 * call is made, so it costs no usage. The CLI runs sandboxed like a chat does; stdin stays open until the answer is in.
 */
export async function claudeModels(env: ClaudeEnv, limitMs = AUTH_MS): Promise<AiModel[]> {
  const child = await start(env, ['-p', '--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', ...SANDBOX_ARGS], ['pipe', 'pipe', 'pipe'])
  const stderr = collect(child)
  let timedOut = false
  const timer = setTimeout(() => {
    timedOut = true
    kill(child)
  }, limitMs)
  try {
    child.stdin?.on('error', () => undefined)
    const request = { type: 'control_request', request_id: INIT_ID, request: { subtype: 'initialize' } }
    if (!child.stdin?.write(`${JSON.stringify(request)}\n`)) await Promise.race([new Promise((r) => child.stdin?.once('drain', r)), sleep(1000)])
    for await (const line of lines(child)) {
      let v: Record<string, unknown> | undefined
      try {
        v = obj(JSON.parse(line))
      } catch {
        continue
      }
      const res = obj(v?.['response'])
      if (v?.['type'] !== 'control_response' || res?.['request_id'] !== INIT_ID) continue
      if (res['subtype'] !== 'success') throw failure(str(res['error']) ?? '')
      return parseModels(v)
    }
    if (timedOut) throw new AiError("Claude Code didn't answer in time.")
    await stderr.settled(300)
    throw failure(stderr.text())
  } finally {
    clearTimeout(timer)
    kill(child) // it stays up after answering: killed, not waited for
  }
}

const text = (m: Record<string, unknown>, k: string): string | undefined => str(m[k])?.trim() || undefined

/** `response.response.models` of the initialize answer. Lenient: only `value` is needed. */
function parseModels(v: Record<string, unknown>): AiModel[] {
  const list = obj(obj(v['response'])?.['response'])?.['models']
  const models: AiModel[] = []
  for (const raw of Array.isArray(list) ? list : []) {
    const m = obj(raw)
    const id = m && text(m, 'value')
    if (!m || !id) continue
    const levels = m['supportedEffortLevels']
    models.push(
      defined({
        id,
        label: text(m, 'displayName'),
        description: text(m, 'description'),
        supportsEffort: typeof m['supportsEffort'] === 'boolean' ? m['supportsEffort'] : undefined,
        supportedEffortLevels: Array.isArray(levels) ? levels.filter((l): l is string => typeof l === 'string') : undefined
      })
    )
  }
  if (!models.length) throw new AiError("Claude Code didn't list any models.")
  return models
}

// ---- account -----------------------------------------------------------------------------

/** `claude auth status --json`. Signed out, the CLI exits 1 and still prints the JSON. */
export async function claudeStatus(env: ClaudeEnv): Promise<ClaudeAuth> {
  try {
    binary(env)
  } catch {
    return { installed: false, loggedIn: false }
  }
  const installed: ClaudeAuth = { installed: true, loggedIn: false }
  let v: Record<string, unknown> | undefined
  try {
    v = obj(JSON.parse((await capture(env, ['auth', 'status', '--json'])).out))
  } catch {
    return installed
  }
  if (!v) return installed
  const s = (k: string): string | undefined => str(v[k]) || undefined
  return defined({ installed: true, loggedIn: v['loggedIn'] === true, email: s('email'), plan: s('subscriptionType') ?? s('planTier') })
}

/** `claude auth logout`. */
export async function claudeLogout(env: ClaudeEnv): Promise<void> {
  const r = await capture(env, ['auth', 'logout'])
  if (!r.ok) throw failure(`${r.err} ${r.out}`)
}

/**
 * A running `claude auth login --claudeai`. It opens the browser itself and prints a link as a fallback, then waits for
 * the browser flow to finish. `cancel()` kills the process.
 */
export interface ClaudeLogin {
  /** The sign-in link the CLI printed ("If the browser didn't open, visit: <url>"), once it has. */
  url(): string | null
  /** null while it waits; else whether the process succeeded. */
  exited(): boolean | null
  cancel(): void
}

export async function claudeLogin(env: ClaudeEnv): Promise<ClaudeLogin> {
  const child = await start(env, ['auth', 'login', '--claudeai'], ['ignore', 'pipe', 'ignore'])
  let url: string | null = null
  let ok: boolean | null = null
  child.once('exit', (code) => (ok = code === 0))
  void (async () => {
    for await (const line of lines(child)) url ??= line.split(/\s+/).find((w) => w.startsWith('https://')) ?? null
  })()
  return { url: () => url, exited: () => ok, cancel: () => kill(child) }
}

/** "pro" -> "Pro". */
export const planName = (plan: string): string => plan.charAt(0).toUpperCase() + plan.slice(1)

/** `AiService.test` for this provider. */
export async function claudeTest(cfg: AiConfig, env: ClaudeEnv): Promise<AiStatus> {
  const a = await claudeStatus(env)
  const status: AiStatus = { ok: false, provider: 'claude-code', model: cfg.model, local: false }
  if (a.loggedIn) {
    const model = isDefaultModel(cfg.model) ? 'Claude' : cfg.model
    return { ...status, ok: true, model: `${model}${a.plan ? ` (${planName(a.plan)} plan)` : ''}` }
  }
  return { ...status, error: a.installed ? SIGN_IN : INSTALL }
}
