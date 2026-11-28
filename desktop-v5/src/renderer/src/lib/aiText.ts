import { EFFORT_LEVELS } from '../../../shared/api'
import type { AiLimits, AiModel } from '../../../shared/api'
import { t } from '../i18n'
import type { Key } from '../i18n'
import { mergeTags } from './tags'
import { countWords } from './text'

/** Does this base URL point at this computer? Used before (or without) a connection test. */
export function isLocalUrl(url: string): boolean {
  try {
    const host = new URL(url).hostname.replace(/^\[|\]$/g, '').toLowerCase()
    return host === 'localhost' || host === '::1' || /^127(?:\.\d{1,3}){3}$/.test(host)
  } catch {
    return false
  }
}

/** Who gets the text: a friendly name for OpenRouter, otherwise the server's host name. */
export function remoteName(provider: string, baseUrl: string): string {
  if (provider === 'openrouter') return 'OpenRouter'
  if (provider === 'claude-code') return 'Anthropic'
  try {
    return new URL(baseUrl).hostname
  } catch {
    return baseUrl
  }
}

/** The honest line(s) under the composer. Research searches the web, so "nothing is sent anywhere" would be untrue. */
export function hintKeys(remote: boolean, research: boolean): Key[] {
  const where: Key[] = remote ? ['ai.hint.remote'] : research ? [] : ['ai.hint.local']
  return research ? [...where, 'ai.hint.research'] : where
}

/** The effort levels to offer for a model: none unless it supports effort. A model that supports effort but names no levels gets all of them. */
export function effortLevels(model: AiModel | undefined): string[] {
  if (model?.supportsEffort !== true) return []
  const own = model.supportedEffortLevels
  return own ? EFFORT_LEVELS.filter((l) => own.includes(l)) : [...EFFORT_LEVELS]
}

/** "pro" -> "Pro". */
export const planName = (plan: string): string => plan.charAt(0).toUpperCase() + plan.slice(1)

/** "14:30" when it's today, otherwise "Tue 26 Nov, 14:30": local time, in the user's language. */
export function resetTime(ts: number): string {
  const d = new Date(ts * 1000)
  if (Number.isNaN(d.getTime())) return ''
  const hm: Intl.DateTimeFormatOptions = { hour: '2-digit', minute: '2-digit' }
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString([], hm)
    : d.toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', ...hm })
}

/** "5-hour limit: 5% used", "Weekly: 70% used"...: one per window the CLI reported (those without a number are skipped).
 *  `warn` marks a window that isn't plainly "allowed"; it also carries its reset time. */
export function usageSegments(l: AiLimits): { text: string; warn: boolean }[] {
  return l.windows.flatMap((w) => {
    if (w.utilization === undefined) return []
    const pct = Math.round(w.utilization * 100)
    const text =
      w.name === 'five_hour' ? t('ai.limit.five_hour', { pct })
      : w.name === 'seven_day' ? t('ai.limit.seven_day', { pct })
      : t('ai.limit.other', { name: w.name.replaceAll('_', ' '), pct })
    const warn = w.status !== undefined && w.status !== 'allowed'
    const when = warn && w.resetsAt !== undefined ? resetTime(w.resetsAt) : ''
    return [{ text: when ? t('ai.limit.resets', { line: text, when }) : text, warn }]
  })
}

export const wordDelta = (before: string, after: string): number => countWords(after) - countWords(before)

/** "12 fewer words", "1 more word", "Same word count". */
export function deltaLabel(delta: number): string {
  if (delta < 0) return t('ai.fewer', { n: -delta })
  if (delta > 0) return t('ai.more', { n: delta })
  return t('ai.sameWords')
}

/**
 * Makes the model's answer fit where it goes. Rewrites keep the selection's own leading and trailing whitespace
 * (models trim or add newlines at will). A continuation gets a space when it would otherwise glue onto a word.
 */
export function fitResult(kind: string, original: string, before: string, result: string): string {
  if (kind === 'continue') {
    const out = result.replace(/\s+$/, '')
    return before && !/\s$/.test(before) && /^[\p{L}\p{N}]/u.test(out) ? ` ${out}` : out
  }
  const lead = /^\s*/.exec(original)![0]
  const trail = /\s*$/.exec(original)![0]
  return lead + result.trim() + trail
}

const LIST_MARK = /^\s*(?:[-*•]|\d+[.)])\s+/
const MAX_TAGS = 12

/** Tags from a model answer (a prose prefix like "Here are tags: work" is dropped): the first JSON array of strings if there is one, otherwise comma or line separated words. */
export function parseTags(text: string): string[] {
  let names: string[] = []
  for (const m of text.matchAll(/\[[^[\]]*\]/g)) {
    try {
      const v: unknown = JSON.parse(m[0])
      const strings = Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []
      if (strings.length) {
        names = strings
        break
      }
    } catch {
      /* not JSON; try the next bracket */
    }
  }
  if (!names.length) {
    names = text
      .split(/[,\n]/)
      .map((s) => s.replace(LIST_MARK, '').replace(/^[^:]*:\s*/, '').replace(/^["'`\s]+|["'`\s.]+$/g, ''))
      .filter((s) => s && !s.endsWith(':') && s.split(/\s+/).length <= 3) // longer pieces are prose, not tags
  }
  return mergeTags([], names).slice(0, MAX_TAGS)
}
