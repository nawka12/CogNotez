// A stand-in `claude` CLI for tests: a shell script that records what it was given (argv, cwd, env, stdin) next to
// itself and prints what the test staged. Port of FakeClaude in desktop-rs/core/src/ai/fake.rs. No real CLI, no network.
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import type { ClaudeEnv } from '../../src/main/ai/claude'

const SCRIPT = `#!/bin/sh
D=$(dirname "$0")
if [ "$1" = auth ]; then
  printf '%s\\0' "$@" > "$D/auth-args.bin"
  env > "$D/auth-env.txt"
  case "$2" in
    status) cat "$D/status.json" 2>/dev/null; exit "$(cat "$D/status.code" 2>/dev/null || echo 0)" ;;
    login) cat "$D/login.txt" 2>/dev/null; exec sleep 30 ;;
    logout) [ -f "$D/logout-fails" ] && { echo "logout failed" >&2; exit 1; }; echo '{"loggedIn":false,"authMethod":"none"}' > "$D/status.json"; echo "Logged out"; exit 0 ;;
  esac
  exit 0
fi
printf '%s\\0' "$@" > "$D/args.bin"
pwd > "$D/cwd.txt"
env > "$D/env.txt"
echo $$ > "$D/pid.txt"
case " $* " in *" --input-format "*)
  # The model list: reads the one request line, answers with models.jsonl (its @ID@ is the request id) and stays up.
  read -r L
  printf '%s\\n' "$L" > "$D/init-stdin.txt"
  if [ -f "$D/hang" ]; then exec sleep 30; fi
  [ -f "$D/models.jsonl" ] || exit 0
  ID=$(printf '%s' "$L" | sed 's/.*"request_id":"\\([^"]*\\)".*/\\1/')
  sed "s/@ID@/$ID/" "$D/models.jsonl"
  exec sleep 30 ;;
esac
cat > "$D/stdin.txt"
cat "$D/run.jsonl" 2>/dev/null
[ -f "$D/hang" ] && exec sleep 30
exit "$(cat "$D/run.code" 2>/dev/null || echo 0)"
`

export class FakeClaude {
  readonly dir = mkdtempSync(join(tmpdir(), 'cognotez-fake-claude-'))
  readonly bin = join(this.dir, 'claude')

  constructor() {
    writeFileSync(this.bin, SCRIPT)
    chmodSync(this.bin, 0o755)
  }

  /** The working folder is inside the fake's folder too. */
  env(): ClaudeEnv {
    return { bin: this.bin, dir: join(this.dir, 'cwd') }
  }

  set(file: string, content: string): this {
    writeFileSync(join(this.dir, file), content)
    return this
  }

  clear(file: string): this {
    rmSync(join(this.dir, file), { force: true })
    return this
  }

  read(file: string): string {
    return existsSync(join(this.dir, file)) ? readFileSync(join(this.dir, file), 'utf8') : ''
  }

  /** The argv of the last run (not an `auth` run). */
  args(): string[] {
    return this.read('args.bin').split('\0').slice(0, -1)
  }

  /** The stream a successful run prints: init, `chunks` as text deltas, an assistant message, the limits, the result. */
  reply(model: string, chunks: string[]): this {
    const all = chunks.join('')
    const lines = [
      { type: 'system', subtype: 'init', model },
      ...chunks.map((text) => ({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'text_delta', text } } })),
      { type: 'assistant', message: { content: [{ type: 'text', text: all }] } },
      {
        type: 'rate_limit_event',
        rate_limit_info: {
          status: 'allowed', resetsAt: 1795583400, rateLimitType: 'five_hour', overageStatus: 'rejected', isUsingOverage: false,
          unifiedWindows: {
            five_hour: { utilization: 0.05, resetsAt: 1795583400, status: 'allowed' },
            seven_day: { utilization: 0.69, resetsAt: 1795827600, status: 'allowed' }
          }
        }
      },
      { type: 'result', subtype: 'success', is_error: false, result: all }
    ]
    return this.set('run.jsonl', lines.map((l) => JSON.stringify(l)).join('\n') + '\n')
  }

  /** What `initialize` answers with: an unrelated line first, then the success response carrying `models`. */
  models(models: unknown): this {
    const noise = { type: 'system', subtype: 'hook_started' }
    const ok = { type: 'control_response', response: { subtype: 'success', request_id: '@ID@', response: { commands: [], models } } }
    return this.set('models.jsonl', `${JSON.stringify(noise)}\n${JSON.stringify(ok)}\n`)
  }

  status(json: string): this {
    return this.set('status.json', json)
  }

  /** The process of the last run is gone (it is killed asynchronously: wait a moment). */
  async pidGone(): Promise<boolean> {
    const pid = Number(this.read('pid.txt').trim())
    for (let i = 0; i < 100; i++) {
      try {
        process.kill(pid, 0)
      } catch {
        return true
      }
      await new Promise((r) => setTimeout(r, 20))
    }
    return false
  }

  dispose(): void {
    rmSync(this.dir, { recursive: true, force: true })
  }
}

export const sampleModels = (): unknown => [
  { value: 'default', displayName: 'Default (recommended)', description: 'Opus 5.5 · Best for everyday, complex tasks', supportsEffort: true },
  { value: 'opus', resolvedModel: 'claude-opus-5-5', displayName: 'Opus 5.5', description: 'For complex work and everyday tasks', supportsEffort: true, supportedEffortLevels: ['low', 'high'] },
  { value: 'claude-opus-4-8', displayName: 'Opus 4.8', description: 'Previous Opus' },
  { value: 'claude-sonnet-4-6', displayName: 'Sonnet 4.6' },
  { value: 'claude-fable-5-1', displayName: 'Fable 5.1', description: 'Fast and light' }
]

