// The Claude (subscription) provider against a fake `claude` script (tests/fixtures/fake-claude.ts): no real CLI, no network.
// Port of desktop-rs/core/src/ai/claude_tests.rs.
import { readdirSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterAll, describe, expect, it } from 'vitest'
import { createAi } from '../src/main/ai'
import type { AiDeps } from '../src/main/ai'
import {
  claudeLogin, claudeLogout, claudeModels, claudeStatus, isDefaultModel, parseLimits, planName, resetTime, runClaude, scrubEnv
} from '../src/main/ai/claude'
import type { ClaudeEnv } from '../src/main/ai/claude'
import { createConfig } from '../src/main/ai/config'
import type { AiEvent, AiRequest } from '../src/shared/api'
import { FakeClaude, sampleModels } from './fixtures/fake-claude'
import { memStore } from './helpers'

const NOTE = 'SECRET-NOTE-TEXT about quarterly plans'
const INSTALL = "Claude Code isn't installed. Install it, then sign in from Settings."
const SIGN_IN = "You're not signed in to Claude. Sign in from Settings."

const fakes: FakeClaude[] = []
const fakeClaude = (): FakeClaude => {
  const f = new FakeClaude()
  fakes.push(f)
  return f
}
afterAll(() => fakes.forEach((f) => f.dispose()))

const owner = {}

/** A service set to the Claude provider, with `fake` standing in for the CLI. */
function setup(fake: FakeClaude, model = '', extra: Partial<AiDeps> = {}, env: ClaudeEnv = fake.env()) {
  const store = memStore()
  const ai = createAi({ store, secrets: { get: () => null }, claude: env, ...extra })
  ai.setConfig({ provider: 'claude-code', model })
  const noteId = store.notes.create({ title: 't', body: NOTE }).id
  const events: AiEvent[] = []
  const sink = { owner, send: (e: AiEvent) => events.push(e) }
  const finished = async (id: string): Promise<AiEvent[]> => {
    for (let i = 0; i < 400 && !events.some((e) => e.requestId === id && (e.type === 'done' || e.type === 'error')); i++) {
      await new Promise((r) => setTimeout(r, 25))
    }
    return events.filter((e) => e.requestId === id)
  }
  const ask = async (req: AiRequest): Promise<AiEvent[]> => finished(ai.run(req, sink).requestId)
  const chat = (input: string): Promise<AiEvent[]> => ask({ kind: 'chat', noteId, text: NOTE, input })
  return { store, ai, noteId, events, sink, finished, ask, chat }
}

/** The last event of a run, which must be its `error`. */
const errorOf = (ev: AiEvent[]): string => {
  const e = ev.at(-1)
  if (e?.type !== 'error') throw new Error(`expected an error, got ${JSON.stringify(e)}`)
  return e.error
}
const doneOf = (ev: AiEvent[]) => {
  const e = ev.at(-1)
  if (e?.type !== 'done') throw new Error(`expected done, got ${JSON.stringify(e)}`)
  return e
}
const after = (args: string[], flag: string): string | undefined => args[args.indexOf(flag) + 1]
const resultLine = (isError: boolean, text: string): string =>
  JSON.stringify({ type: 'result', subtype: isError ? 'error_during_execution' : 'success', is_error: isError, result: text }) + '\n'

describe('config', () => {
  it('claude-code keeps the shared address, switches the context window to Claude\'s and back, and is never local', () => {
    const ai = createAi({ store: memStore(), secrets: { get: () => null } })
    const c = ai.setConfig({ provider: 'claude-code' })
    expect(c).toMatchObject({ provider: 'claude-code', contextTokens: 200_000, model: '', baseUrl: 'http://localhost:11434' })
    expect(ai.setConfig({ provider: 'ollama' }).contextTokens).toBe(8192)
    // A value the user changed is theirs: it survives leaving Claude.
    ai.setConfig({ provider: 'claude-code' })
    ai.setConfig({ contextTokens: 50_000 })
    expect(ai.setConfig({ provider: 'custom' }).contextTokens).toBe(50_000)
    // An explicit value wins over the preset.
    expect(ai.setConfig({ provider: 'claude-code', contextTokens: 4096 }).contextTokens).toBe(4096)
    // Switching between two non-Claude providers keeps the value.
    ai.setConfig({ provider: 'ollama', contextTokens: 16_384 })
    expect(ai.setConfig({ provider: 'lmstudio' }).contextTokens).toBe(16_384)
  })

  it('effort is "" or one of low|medium|high|xhigh|max, and is trimmed', () => {
    const ai = createAi({ store: memStore(), secrets: { get: () => null } })
    expect(ai.getConfig().effort).toBe('')
    for (const bad of ['ultra', 'High', '1', 5, null, {}]) expect(() => ai.setConfig({ effort: bad }), String(bad)).toThrow(/invalid argument/)
    expect(ai.setConfig({ effort: ' max ' }).effort).toBe('max')
    expect(ai.setConfig({ effort: 'xhigh' }).effort).toBe('xhigh')
    expect(ai.setConfig({ effort: '' }).effort).toBe('')
  })

  it('a bad stored value falls back per field, and a stored claude-code config reads back as written', () => {
    const store = memStore()
    store.settings.set('sys.ai_config', { provider: 'claude-code', baseUrl: 'http://localhost:11434', model: 'opus', contextTokens: 200_000, searxngUrl: '', effort: 'high' })
    expect(createConfig(store.settings).getConfig()).toEqual({
      provider: 'claude-code', baseUrl: 'http://localhost:11434', model: 'opus', contextTokens: 200_000, searxngUrl: '', effort: 'high'
    })
    store.settings.set('sys.ai_config', { provider: 'claude-code', model: 'opus', effort: 'ultra' })
    expect(createConfig(store.settings).getConfig()).toMatchObject({ provider: 'claude-code', model: 'opus', effort: '' })
    store.settings.set('sys.ai_config', { provider: 'ollama', effort: 7 })
    expect(createConfig(store.settings).getConfig()).toMatchObject({ provider: 'ollama', effort: '' })
  })
})

describe('a chat through the CLI', () => {
  it('streams text deltas and reports the model and the limits', async () => {
    const fake = fakeClaude().reply('claude-haiku-5-5', ['Hel', 'lo ', 'there'])
    const t = setup(fake)
    const ev = await t.chat('say hello')
    expect(ev.filter((e) => e.type === 'chunk').map((e) => (e.type === 'chunk' ? e.delta : ''))).toEqual(['Hel', 'lo ', 'there'])
    const done = doneOf(ev)
    expect([done.text, done.model]).toEqual(['Hello there', 'claude-haiku-5-5'])
    expect(done.limits).toEqual({
      status: 'allowed', resetsAt: 1795583400,
      windows: [
        { name: 'five_hour', utilization: 0.05, resetsAt: 1795583400, status: 'allowed' },
        { name: 'seven_day', utilization: 0.69, resetsAt: 1795827600, status: 'allowed' }
      ]
    })
    // The thread keeps the model the CLI named.
    expect(t.ai.thread(t.noteId).map((m) => [m.role, m.content, m.model])).toEqual([['user', 'say hello', null], ['assistant', 'Hello there', 'claude-haiku-5-5']])
  })

  it('sends the note and the question through stdin only, with the sandbox flags, in a private empty folder', async () => {
    const fake = fakeClaude().reply('m', ['ok'])
    await setup(fake, 'sonnet').chat('what are the plans?')
    const args = fake.args()
    for (const flag of ['-p', '--safe-mode', '--disable-slash-commands', '--strict-mcp-config', '--no-session-persistence', '--include-partial-messages', '--verbose']) {
      expect(args, flag).toContain(flag)
    }
    expect(args).not.toContain('--bare')
    expect(after(args, '--tools')).toBe('')
    expect(after(args, '--output-format')).toBe('stream-json')
    expect(after(args, '--model')).toBe('sonnet')
    expect(after(args, '--system-prompt')).toContain('writing companion')
    expect(after(args, '--system-prompt')).not.toContain('SECRET')
    const argv = args.join(' ')
    expect(argv).not.toContain('SECRET-NOTE-TEXT')
    expect(argv).not.toContain('what are the plans')
    const stdin = fake.read('stdin.txt')
    expect(stdin).toContain(NOTE)
    expect(stdin).toContain('what are the plans?')
    // The folder it runs in is private and empty.
    expect(readdirSync(join(fake.dir, 'cwd'))).toEqual([])
    expect(fake.read('cwd.txt').trim()).toMatch(/\/cwd$/)
    expect(statSync(join(fake.dir, 'cwd')).mode & 0o777).toBe(0o700)
  })

  it('leaves out --model for an empty or "default" model, and an earlier exchange arrives as a labeled transcript', async () => {
    const fake = fakeClaude().reply('m', ['ok'])
    const t = setup(fake, '')
    await t.chat('first')
    expect(fake.args()).not.toContain('--model')
    await t.chat('second')
    const stdin = fake.read('stdin.txt')
    const [a, b, c] = [stdin.indexOf('Earlier messages'), stdin.indexOf('User: first'), stdin.indexOf('Current message from the user:\n\nsecond')]
    expect(a).toBeGreaterThanOrEqual(0)
    expect(a < b && b < c).toBe(true)
    expect(stdin).toContain('Assistant: ok')
    expect(stdin.indexOf('<note>')).toBeLessThan(a) // the note comes first
    t.ai.setConfig({ model: 'default' })
    await t.chat('third')
    expect(fake.args()).not.toContain('--model')
    t.ai.setConfig({ model: 'claude-opus-4-8' })
    await t.chat('fourth')
    expect(after(fake.args(), '--model')).toBe('claude-opus-4-8')
    expect([isDefaultModel(''), isDefaultModel('default'), isDefaultModel('opus')]).toEqual([true, true, false])
  })

  it('edits send only the user prompt on stdin, the instructions in --system-prompt', async () => {
    const fake = fakeClaude().reply('m', ['fixed'])
    const t = setup(fake)
    const ev = await t.ask({ kind: 'fix', noteId: t.noteId, text: 'teh cat' })
    expect(doneOf(ev).text).toBe('fixed')
    expect(fake.read('stdin.txt').trim()).toBe('<text>\nteh cat\n</text>')
    expect(after(fake.args(), '--system-prompt')).toContain('Fix spelling')
    expect(t.ai.thread(t.noteId)).toEqual([]) // edits are never stored
  })

  it('passes --effort only when one is set', async () => {
    const fake = fakeClaude().reply('m', ['ok'])
    const t = setup(fake, 'opus')
    t.ai.setConfig({ effort: 'high' })
    await t.chat('hi')
    expect(fake.args().join(' ')).toContain('--effort high')
    t.ai.setConfig({ effort: '' })
    await t.chat('hi again')
    expect(fake.args()).not.toContain('--effort')
  })

  it('runs without an API key and needs no model chosen first', async () => {
    const fake = fakeClaude().reply('m', ['ok'])
    const t = setup(fake, '')
    expect(doneOf(await t.chat('hi')).text).toBe('ok')
  })

  it('a reply that arrives whole (no partial messages) is still streamed once', async () => {
    const fake = fakeClaude().set('run.jsonl', resultLine(false, 'whole answer'))
    const ev = await setup(fake).chat('hi')
    expect(ev.filter((e) => e.type === 'chunk')).toHaveLength(1)
    expect(doneOf(ev).text).toBe('whole answer')
  })
})

describe('the CLI child', () => {
  it('names CogNotez and drops the inherited Claude Code session variables and API keys, keeping the rest', () => {
    const leaked = ['CLAUDECODE', 'CLAUDE_CODE_SESSION_ID', 'CLAUDE_CODE_EXECPATH', 'CLAUDE_EFFORT', 'ELECTRON_RUN_AS_NODE', 'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN']
    const env = scrubEnv({ ...Object.fromEntries(leaked.map((k) => [k, 'leaked'])), CLAUDE_CODE_ENTRYPOINT: 'cli', CLAUDE_CONFIG_DIR: '/keep/me', PATH: '/bin' })
    expect(env['CLAUDE_CODE_ENTRYPOINT']).toBe('cognotez')
    expect(env['CLAUDE_CONFIG_DIR']).toBe('/keep/me')
    expect(env['PATH']).toBe('/bin')
    for (const k of leaked) expect(env, k).not.toHaveProperty(k)
  })

  it('every claude process (chat, models, status, login) gets that environment', async () => {
    const prev = Object.fromEntries(['CLAUDECODE', 'CLAUDE_EFFORT', 'ANTHROPIC_API_KEY'].map((k) => [k, process.env[k]]))
    Object.assign(process.env, { CLAUDECODE: '1', CLAUDE_EFFORT: 'max', ANTHROPIC_API_KEY: 'sk-leak' })
    try {
      const fake = fakeClaude().reply('m', ['ok']).status('{"loggedIn":true}').models(sampleModels())
      const has = (file: string, line: string): boolean => fake.read(file).split('\n').includes(line)
      await setup(fake).chat('hi')
      expect(has('env.txt', 'CLAUDE_CODE_ENTRYPOINT=cognotez')).toBe(true)
      expect(fake.read('env.txt')).not.toMatch(/^(CLAUDECODE|CLAUDE_EFFORT|ANTHROPIC_API_KEY)=/m)
      await claudeModels(fake.env())
      expect(has('env.txt', 'CLAUDE_CODE_ENTRYPOINT=cognotez')).toBe(true)
      await claudeStatus(fake.env())
      expect(has('auth-env.txt', 'CLAUDE_CODE_ENTRYPOINT=cognotez')).toBe(true)
      expect(fake.read('auth-env.txt')).not.toMatch(/^(CLAUDECODE|CLAUDE_EFFORT|ANTHROPIC_API_KEY)=/m)
      fake.clear('auth-env.txt')
      const login = await claudeLogin(fake.env())
      for (let i = 0; i < 200 && !fake.read('auth-env.txt'); i++) await new Promise((r) => setTimeout(r, 20))
      expect(has('auth-env.txt', 'CLAUDE_CODE_ENTRYPOINT=cognotez')).toBe(true)
      login.cancel()
    } finally {
      for (const [k, v] of Object.entries(prev)) {
        if (v === undefined) delete process.env[k]
        else process.env[k] = v
      }
    }
  })

  it('finds claude on PATH when no binary is injected', async () => {
    const fake = fakeClaude().status('{"loggedIn":true,"email":"a@b.c"}')
    const path = process.env['PATH']
    process.env['PATH'] = `relative/bin:${fake.dir}:${path}` // a relative entry is never trusted
    try {
      expect(await claudeStatus({ dir: join(fake.dir, 'cwd') })).toMatchObject({ installed: true, loggedIn: true, email: 'a@b.c' })
    } finally {
      process.env['PATH'] = path
    }
  })

  it('cancel kills the process', async () => {
    const fake = fakeClaude().reply('m', ['partial']).set('hang', '')
    // The script prints everything then hangs; without the result line the run keeps waiting.
    fake.set('run.jsonl', fake.read('run.jsonl').split('\n').filter((l) => l && !l.includes('"result"')).join('\n') + '\n')
    const t = setup(fake)
    const { requestId } = t.ai.run({ kind: 'chat', noteId: t.noteId, text: NOTE, input: 'hi' }, t.sink)
    for (let i = 0; i < 200 && !t.events.some((e) => e.type === 'chunk'); i++) await new Promise((r) => setTimeout(r, 20))
    expect(t.events.some((e) => e.type === 'chunk')).toBe(true)
    const started = Date.now()
    t.ai.abort(requestId, owner)
    const ev = await t.finished(requestId)
    expect(ev.at(-1)).toMatchObject({ type: 'error', aborted: true, error: 'Cancelled.' })
    expect(Date.now() - started).toBeLessThan(5000) // it did not wait for the sleep
    expect(await fake.pidGone()).toBe(true)
  })

  it('a silent CLI times out, and one that goes quiet midway says so', async () => {
    const fake = fakeClaude().set('hang', '')
    const first = errorOf(await setup(fake, '', { firstByteMs: 300, idleMs: 300 }).chat('hi'))
    expect(first).toMatch(/^Claude Code didn't respond within/)
    expect(await fake.pidGone()).toBe(true)
    fake.reply('m', ['partial'])
    fake.set('run.jsonl', fake.read('run.jsonl').split('\n').filter((l) => l && !l.includes('"result"')).join('\n') + '\n')
    expect(errorOf(await setup(fake, '', { firstByteMs: 2000, idleMs: 300 }).chat('hi'))).toBe('Claude Code stopped responding.')
  })

  it('error results become sentences for the user', async () => {
    const fake = fakeClaude()
    const t = setup(fake)
    const msg = async (out: string, code: string): Promise<string> => {
      fake.set('run.jsonl', out).set('run.code', code)
      return errorOf(await t.chat('hi'))
    }
    expect(await msg(resultLine(true, 'Not logged in · Please run /login'), '1')).toBe(SIGN_IN)
    expect(await msg(resultLine(true, 'Something\n  odd   happened'), '1')).toBe('Claude Code reported an error: Something odd happened')
    expect(await msg('', '1')).toBe('Claude Code stopped without a reply.')
    expect((await msg(resultLine(true, 'x'.repeat(1000)), '1')).length).toBeLessThan(400)
    expect(await msg('garbage\n', '2')).toBe('Claude Code stopped without a reply.')
    expect(await msg(resultLine(false, ''), '0')).toBe('The model returned an empty reply.')
  })

  it('a closed usage window says when it resets', async () => {
    const fake = fakeClaude()
    const t = setup(fake)
    const limit = {
      type: 'rate_limit_event',
      rate_limit_info: {
        status: 'rejected', resetsAt: 1795583400,
        unifiedWindows: { five_hour: { utilization: 1.0, resetsAt: 1795583400, status: 'rejected' }, seven_day: { utilization: 0.3, status: 'allowed' } }
      }
    }
    fake.set('run.jsonl', `${JSON.stringify(limit)}\n${resultLine(true, '5-hour limit reached ∙ resets 3pm')}`).set('run.code', '1')
    const e = errorOf(await t.chat('hi'))
    expect(e.startsWith('Your Claude 5-hour limit is reached. It resets at ')).toBe(true)
    expect(e).toContain(resetTime(1795583400))
    // Without the event, the message alone is enough to say so.
    fake.set('run.jsonl', resultLine(true, 'Claude AI usage limit reached'))
    expect(errorOf(await t.chat('hi again'))).toBe('Your Claude usage limit is reached. Try again later.')
  })

  it('limits parse leniently', () => {
    expect(parseLimits({ type: 'rate_limit_event' })).toBeNull()
    expect(parseLimits({ rate_limit_info: {} })).toEqual({ windows: [] })
    const l = parseLimits({ rate_limit_info: { status: 'allowed_warning', rateLimitType: 'seven_day', resetsAt: 5, utilization: 0.9 } })
    expect(l?.windows).toEqual([{ name: 'seven_day', utilization: 0.9, resetsAt: 5, status: 'allowed_warning' }])
    const odd = parseLimits({ rate_limit_info: { unifiedWindows: { five_hour: { utilization: 'bad' } } } })
    expect(odd?.windows).toEqual([{ name: 'five_hour' }])
  })

  it('reset times read as clock time today and with the date otherwise', () => {
    const now = Math.floor(Date.now() / 1000)
    expect(resetTime(now)).toMatch(/^\d\d:\d\d$/)
    expect(resetTime(now + 3 * 86400)).toMatch(/^\w{3} \d{1,2} \w{3}, \d\d:\d\d$/)
  })
})

describe('the model list', () => {
  it('comes from the CLI in order, with labels, descriptions and effort levels, at no cost in usage', async () => {
    const fake = fakeClaude().models(sampleModels())
    const t = setup(fake)
    const list = await t.ai.models()
    expect(list.map((m) => m.id)).toEqual(['default', 'opus', 'claude-opus-4-8', 'claude-sonnet-4-6', 'claude-fable-5-1'])
    expect(list[0]).toEqual({ id: 'default', label: 'Default (recommended)', description: 'Opus 5.5 · Best for everyday, complex tasks', supportsEffort: true })
    expect(list[1]).toMatchObject({ id: 'opus', label: 'Opus 5.5', supportsEffort: true, supportedEffortLevels: ['low', 'high'] })
    expect(list[2]).toEqual({ id: 'claude-opus-4-8', label: 'Opus 4.8', description: 'Previous Opus' })
    expect(list[3]).toEqual({ id: 'claude-sonnet-4-6', label: 'Sonnet 4.6' })

    // One initialize request on stdin, sandboxed like a chat, never a prompt.
    const req = JSON.parse(fake.read('init-stdin.txt').trim()) as { type: string; request_id: string; request: { subtype: string } }
    expect([req.type, req.request.subtype]).toEqual(['control_request', 'initialize'])
    expect(req.request_id).toBeTruthy()
    const args = fake.args()
    for (const flag of ['-p', '--input-format', '--verbose', '--safe-mode', '--disable-slash-commands', '--strict-mcp-config', '--no-session-persistence']) {
      expect(args, flag).toContain(flag)
    }
    expect([after(args, '--input-format'), after(args, '--output-format'), after(args, '--tools')]).toEqual(['stream-json', 'stream-json', ''])
    expect(args).not.toContain('--model')
    expect(args).not.toContain('--system-prompt')
    expect(fake.read('cwd.txt').trim()).toMatch(/cwd$/)
    // The CLI stays up after answering: it is killed, not waited for.
    expect(await fake.pidGone()).toBe(true)
  })

  it('is lenient about entries and reports failures as sentences', async () => {
    const fake = fakeClaude()
    const env = fake.env()
    // Only `value` is needed; entries without one are skipped.
    fake.models([{ value: 'a' }, { displayName: 'no value' }, { value: 'b', displayName: ' ', description: '' }, 7])
    expect(await claudeModels(env)).toEqual([{ id: 'a' }, { id: 'b' }])
    fake.models([])
    await expect(claudeModels(env)).rejects.toThrow("Claude Code didn't list any models.")
    const answer = (response: object): void => void fake.set('models.jsonl', JSON.stringify({ type: 'control_response', response }) + '\n')
    answer({ subtype: 'error', request_id: '@ID@', error: 'Not logged in · Please run /login' })
    await expect(claudeModels(env)).rejects.toThrow(SIGN_IN)
    answer({ subtype: 'error', request_id: '@ID@', error: 'boom' })
    await expect(claudeModels(env)).rejects.toThrow('Claude Code reported an error: boom')
    // A response to another request is ignored; the CLI then neither answers nor exits.
    answer({ subtype: 'success', request_id: 'other', response: { models: [{ value: 'x' }] } })
    const started = Date.now()
    await expect(claudeModels(env, 400)).rejects.toThrow("Claude Code didn't answer in time.")
    expect(Date.now() - started).toBeLessThan(5000)
    // The CLI exits with nothing to say.
    fake.clear('models.jsonl')
    await expect(claudeModels(env)).rejects.toThrow('Claude Code stopped without a reply.')
    // A silent CLI times out.
    fake.set('hang', '')
    await expect(claudeModels(env, 300)).rejects.toThrow("Claude Code didn't answer in time.")
  })

  it('a missing binary says to install Claude Code', async () => {
    const gone: ClaudeEnv = { bin: '/nonexistent/claude', dir: join(fakeClaude().dir, 'cwd') }
    await expect(claudeModels(gone)).rejects.toThrow(INSTALL)
  })
})

describe('the account', () => {
  it('a missing binary: chats, status, login and logout all say it is not installed', async () => {
    const gone: ClaudeEnv = { bin: '/nonexistent/claude', dir: join(fakeClaude().dir, 'cwd') }
    const t = setup(fakeClaude(), '', {}, gone)
    expect(errorOf(await t.chat('hi'))).toBe(INSTALL)
    expect(await claudeStatus(gone)).toEqual({ installed: false, loggedIn: false })
    await expect(claudeLogin(gone)).rejects.toThrow(INSTALL)
    await expect(claudeLogout(gone)).rejects.toThrow(INSTALL)
    expect(await t.ai.test()).toMatchObject({ ok: false, provider: 'claude-code', local: false, error: INSTALL })
  })

  it('auth status, signed in and out', async () => {
    const fake = fakeClaude()
    fake.status('{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"me@example.com","subscriptionType":"pro","planTier":"pro"}')
    expect(await claudeStatus(fake.env())).toEqual({ installed: true, loggedIn: true, email: 'me@example.com', plan: 'pro' })
    expect(fake.read('auth-args.bin')).toBe('auth\0status\0--json\0')
    // Signed out: the CLI exits 1 and still prints JSON.
    fake.status('{"loggedIn":false,"authMethod":"none"}').set('status.code', '1')
    expect(await claudeStatus(fake.env())).toEqual({ installed: true, loggedIn: false })
    // Unparseable output is "installed, not signed in".
    fake.status('boom').set('status.code', '0')
    expect(await claudeStatus(fake.env())).toEqual({ installed: true, loggedIn: false })
    expect(planName('max')).toBe('Max')
  })

  it('the connection test reports the plan, or that you are signed out', async () => {
    const fake = fakeClaude().status('{"loggedIn":true,"subscriptionType":"max"}')
    const t = setup(fake, 'sonnet')
    expect(await t.ai.test()).toEqual({ ok: true, provider: 'claude-code', local: false, model: 'sonnet (Max plan)' })
    t.ai.setConfig({ model: '' })
    expect((await t.ai.test()).model).toBe('Claude (Max plan)')
    fake.status('{"loggedIn":false}')
    expect(await t.ai.test()).toMatchObject({ ok: false, error: SIGN_IN })
  })

  it('login exposes the fallback link, can be cancelled, and logout works', async () => {
    const fake = fakeClaude().set('login.txt', "Opening browser to sign in…\nIf the browser didn't open, visit:\nhttps://claude.ai/oauth/authorize?abc\n")
    const t = setup(fake)
    expect(t.ai.claude.loginState()).toEqual({ state: 'idle', url: null })
    await t.ai.claude.login()
    let s = t.ai.claude.loginState()
    for (let i = 0; i < 250 && !s.url; i++) {
      await new Promise((r) => setTimeout(r, 20))
      s = t.ai.claude.loginState()
    }
    expect(s).toEqual({ state: 'waiting', url: 'https://claude.ai/oauth/authorize?abc' }) // still waiting for the browser
    expect(fake.read('auth-args.bin')).toBe('auth\0login\0--claudeai\0')
    t.ai.claude.cancelLogin()
    expect(t.ai.claude.loginState()).toEqual({ state: 'idle', url: null })
    await expect(t.ai.claude.logout()).resolves.toBeUndefined()
    fake.set('logout-fails', '')
    await expect(t.ai.claude.logout()).rejects.toThrow('logout failed')
  })

  it('a login that ends is reported once, as ok or failed', async () => {
    const fake = fakeClaude()
    writeFileSync(fake.bin, '#!/bin/sh\necho "visit https://claude.ai/x"\nexit "$(cat "$(dirname "$0")/code")"\n')
    const t = setup(fake)
    for (const [code, state] of [['0', 'ok'], ['1', 'failed']] as const) {
      fake.set('code', code)
      await t.ai.claude.login()
      let s = t.ai.claude.loginState()
      for (let i = 0; i < 250 && s.state === 'waiting'; i++) {
        await new Promise((r) => setTimeout(r, 20))
        s = t.ai.claude.loginState()
      }
      expect(s).toEqual({ state, url: 'https://claude.ai/x' })
      expect(t.ai.claude.loginState().state).toBe('idle')
    }
  })
})

describe('runClaude', () => {
  it('stops when the signal is already aborted, without a reply', async () => {
    const fake = fakeClaude().reply('m', ['ok'])
    const ctl = new AbortController()
    const reason = new Error('stop')
    ctl.abort(reason)
    await expect(
      runClaude(fake.env(), { model: '', effort: '', system: 's', input: 'i', signal: ctl.signal, firstByteMs: 5000, idleMs: 5000, onDelta: () => undefined })
    ).rejects.toBe(reason)
  })
})
