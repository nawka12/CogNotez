// Hides secrets from the AI: each one becomes a placeholder like [[S1]] before a request leaves main, and the reply
// gets the originals back. Pure (no Node, no DOM), so the renderer's review dialog shows exactly what main will send.

/** A placeholder, tolerating the spacing and case drift models add ("[[ s1 ]]"). Group 1 is the number. Fresh per call: it is global. */
export const placeholderRe = (): RegExp => /\[\[\s*S\s*(\d+)\s*\]\]/gi

export interface Redactor {
  /** Replaces detected secrets and every `hide` string with placeholders. Use one redactor per request: the same
   *  value always gets the same placeholder, across the note, the message and the history. */
  redact(text: string): string
  /** Puts the originals back; placeholders it never handed out stay as they are. */
  restore(text: string): string
  /** For streamed replies: `push` returns what can be shown now, holding back a trailing piece that may still turn
   *  into a placeholder; `end` flushes the rest. */
  stream(): { push(delta: string): string; end(): string }
  /** [placeholder, original] for every value hidden so far, in the order they were handed out. */
  entries(): [string, string][]
}

// ---- detection ------------------------------------------------------------------------------

type Span = [start: number, end: number]

const PRIVATE_KEY = /-----BEGIN ([A-Z0-9 ]*PRIVATE KEY[A-Z0-9 ]*)-----(?:[\s\S]*?-----END \1-----|[\s\S]*$)/gi

const TOKENS = [
  /(?<![A-Za-z0-9])sk-[A-Za-z0-9_-]{20,}/g, // OpenAI, sk-ant-, sk-proj-
  /(?<![A-Za-z0-9])gh[pousr]_[A-Za-z0-9]{20,}/g,
  /(?<![A-Za-z0-9])github_pat_[A-Za-z0-9_]{20,}/g,
  /(?<![A-Za-z0-9])glpat-[A-Za-z0-9_-]{16,}/g,
  /(?<![A-Za-z0-9])xox[abprs]-[A-Za-z0-9-]{10,}/g,
  /(?<![A-Za-z0-9])(?:AKIA|ASIA)[A-Z0-9]{16}(?![A-Za-z0-9])/g,
  /(?<![A-Za-z0-9])AIza[A-Za-z0-9_-]{35}/g,
  /(?<![A-Za-z0-9])(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{10,}/g,
  /(?<![A-Za-z0-9])ya29\.[A-Za-z0-9_-]{20,}/g,
  /(?<![A-Za-z0-9])npm_[A-Za-z0-9]{20,}/g,
  /(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{5,}\.eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]*/g // JWT
]

// The token after "Bearer": it needs a digit or a symbol, so "Bearer authentication" stays.
const BEARER = /\bBearer[ \t]+((?=[A-Za-z0-9._~+/=-]*[\d._+/=])[A-Za-z0-9._~+/=-]{8,})/gi
// scheme://user:pass@host: only pass.
const URL_PASS = /[a-z][a-z0-9+.-]*:\/\/[^\s/:@]+:([^\s/]+)@/gi

const LABELS =
  'passphrase|passcode|password|passwd|pwd|pass|secret|token|api[ _-]?key|access[ _-]?key|private[ _-]?key|client[ _-]?secret|auth|credentials?|pin|otp|' +
  'seed(?:[ _-]?phrase)?|mnemonic|recovery[ _-]?(?:codes?|phrase|key)|backup[ _-]?codes?|kata[ _-]?sandi|sandi'
// label (not inside a word, not a prefix of one) + identifier chars / closing quotes / Markdown emphasis + : = =>; the value is the rest of the line.
const LABELLED = new RegExp(`(?<![A-Za-z0-9])(?:${LABELS})(?![A-Za-z])[A-Za-z0-9_.-]*["'\`*_ \\t]*(?::|=>|=)[ \\t]*([^\\n]*)`, 'gi')

// `=` only as base64 padding at the end, so in NAME=value the name stays visible.
const RUN = /(?<![A-Za-z0-9+/_-])[A-Za-z0-9+/_-]{20,}={0,2}(?![A-Za-z0-9+/_=-])/g

/** A long run with a digit and a letter that is either hex (UUID, hash) or mixed-case with real case humps (so Title-Kebab-2024 slugs pass). */
function looksRandom(run: string): boolean {
  if (!/\d/.test(run) || !/[A-Za-z]/.test(run)) return false
  const hex = run.replaceAll('-', '')
  if (hex.length >= 32 && /^[0-9a-f]+$/i.test(hex)) return true
  return /[a-z]/.test(run) && /[A-Z]/.test(run) && /[a-z][A-Z]/.test(run)
}

function detect(text: string): Span[] {
  const spans: Span[] = []
  const add = (start: number, end: number): void => void (end > start && spans.push([start, end]))
  for (const m of text.matchAll(PRIVATE_KEY)) add(m.index, m.index + m[0].length)
  for (const re of TOKENS) for (const m of text.matchAll(re)) add(m.index, m.index + m[0].length)
  // Both of these end in their group, so its start is derivable without the `d` flag.
  for (const m of text.matchAll(BEARER)) add(m.index + m[0].length - m[1]!.length, m.index + m[0].length)
  for (const m of text.matchAll(URL_PASS)) add(m.index + m[0].length - 1 - m[1]!.length, m.index + m[0].length - 1)
  for (const m of text.matchAll(LABELLED)) {
    const rest = m[1]!
    let start = m.index + m[0].length - rest.length
    let end = start + rest.trimEnd().length
    if (/[,;]$/.test(text.slice(start, end))) end--
    if (/["'`]/.test(text[start] ?? '')) start++
    if (end > start && /["'`]/.test(text[end - 1] ?? '')) end--
    add(start, end)
  }
  for (const m of text.matchAll(RUN)) if (looksRandom(m[0])) add(m.index, m.index + m[0].length)
  return spans
}

/** Union of overlapping spans, sorted. */
function merge(spans: Span[]): Span[] {
  const out: Span[] = []
  for (const s of spans.sort((a, b) => a[0] - b[0] || b[1] - a[1])) {
    const last = out.at(-1)
    if (last && s[0] < last[1]) last[1] = Math.max(last[1], s[1])
    else out.push([s[0], s[1]])
  }
  return out
}

// A placeholder cut short at the end of the text: "[", "[[", "[[ S", "[[S12", "[[S1]" (never a finished "[[S1]]").
const PARTIAL = /^\[(?:\[\s*(?:S\s*(?:\d+\s*\]?)?)?)?$/i
const HOLD_LOOKBACK = 64

export function createRedactor(hide: readonly string[] = []): Redactor {
  const extra = hide.filter((h) => h.length > 0)
  const byValue = new Map<string, number>()
  const byNumber = new Map<number, string>()

  const holder = (value: string): string => {
    let n = byValue.get(value)
    if (n === undefined) {
      n = byValue.size + 1
      byValue.set(value, n)
      byNumber.set(n, value)
    }
    return `[[S${n}]]`
  }

  const redact = (text: string): string => {
    const spans = detect(text)
    for (const h of extra) for (let i = text.indexOf(h); i !== -1; i = text.indexOf(h, i + h.length)) spans.push([i, i + h.length])
    let out = ''
    let at = 0
    for (const [a, b] of merge(spans)) {
      out += text.slice(at, a) + holder(text.slice(a, b))
      at = b
    }
    return out + text.slice(at)
  }

  // ponytail: a note that literally contains "[[S1]]" gets it swapped for the original on restore; no escaping.
  const restore = (text: string): string => text.replace(placeholderRe(), (m, n: string) => byNumber.get(Number(n)) ?? m)

  return {
    redact,
    restore,
    stream() {
      let pending = ''
      return {
        push(delta) {
          const buf = pending + delta
          let cut = buf.length
          for (let i = Math.max(0, buf.length - HOLD_LOOKBACK); i < buf.length; i++) {
            if (buf[i] === '[' && PARTIAL.test(buf.slice(i))) {
              cut = i
              break
            }
          }
          pending = buf.slice(cut)
          return restore(buf.slice(0, cut))
        },
        end() {
          const rest = restore(pending)
          pending = ''
          return rest
        }
      }
    },
    entries: () => [...byValue].map(([value, n]) => [`[[S${n}]]`, value])
  }
}
