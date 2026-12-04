// Shared Companion state: config, event routing, and the few things every AI surface needs.
import { SvelteMap } from 'svelte/reactivity'
import type { AiConfig, AiEvent, AiLimits, AiModel, AiRequest, AiStatus } from '../../../shared/api'
import { t } from '../i18n'
import { effortLevels, isLocalUrl } from '../lib/aiText'
import { tabs } from './tabs.svelte'
import { errorText, showToast, ui } from './ui.svelte'

class AiState {
  config = $state.raw<AiConfig | null>(null)
  /** Result of the last connection test; cleared whenever the config changes. */
  status = $state.raw<AiStatus | null>(null)
  /** The provider's models; Claude's come with display names and effort levels. */
  models = $state.raw<AiModel[]>([])
  /** Claude (subscription): the usage the CLI reported with the latest reply. In memory only. */
  limits = $state.raw<AiLimits | null>(null)
  /** Is the Companion drawer open? (setting ui.companion) */
  open = $state(false)
  /** Requests in flight, for the status bar. */
  working = $state(0)
  get local(): boolean {
    if (this.config?.provider === 'claude-code') return false // the CLI sends the text to Anthropic
    return this.status?.local ?? (this.config ? isLocalUrl(this.config.baseUrl) : true)
  }
}
export const ai = new AiState()

// ---------- config ----------

export async function loadAiConfig(): Promise<void> {
  try {
    ai.config = await window.api.ai.getConfig()
  } catch {
    ai.config = null // backend unavailable; the UI shows "no model"
  }
}

/** Saves a change, then re-reads the config because main fills in provider presets. */
export async function patchAiConfig(patch: Partial<AiConfig>): Promise<AiConfig> {
  const was = ai.config?.provider
  await window.api.ai.setConfig(patch)
  ai.status = null
  ai.config = await window.api.ai.getConfig()
  if (ai.config.provider !== was) {
    ai.limits = null // another provider's usage, and another provider's models
    ai.models = []
    asked = false
  }
  return ai.config
}

/** Claude's model names are only known after asking the CLI; ask once per provider choice, for the surfaces that show them. */
let asked = false
export function ensureModels(): void {
  if (asked || ai.models.length) return
  asked = true
  loadModels().catch(() => undefined) // not signed in or not installed: Settings says so
}

export async function loadModels(): Promise<AiModel[]> {
  try {
    ai.models = await window.api.ai.models()
  } catch (e) {
    ai.models = []
    throw e
  }
  return ai.models
}

const claude = (): boolean => ai.config?.provider === 'claude-code'
/** Claude's list has a "default" entry (the CLI picks); the config stores that as no model at all. */
const isDefault = (id: string): boolean => id === '' || id === 'default'

/** What the config stores for a list entry. */
export const modelValue = (id: string): string => (claude() && isDefault(id) ? '' : id)

/** The list entry that stands for the saved model. */
export const modelKey = (): string => (claude() && isDefault(ai.config?.model ?? '') ? 'default' : (ai.config?.model ?? ''))

/** What the user reads for a model id: the display name its provider gave, else the id itself. */
export function modelLabel(id: string): string {
  const key = claude() && isDefault(id) ? 'default' : id
  const label = ai.models.find((m) => m.id === key)?.label
  if (label) return label
  if (!key) return t('ai.noModel')
  return claude() && key === 'default' ? t('ai.claudeDefault') : key
}

/** Saving `id` as the model; a saved effort the new model doesn't offer goes back to Default. */
export function modelPatch(id: string): Partial<AiConfig> {
  if (!claude()) return { model: id }
  const levels = effortLevels(ai.models.find((m) => m.id === (isDefault(id) ? 'default' : id)))
  return levels.includes(ai.config?.effort ?? '') ? { model: id } : { model: id, effort: '' }
}

export async function setModel(entry: string): Promise<void> {
  const id = modelValue(entry)
  try {
    await patchAiConfig(modelPatch(id))
    showToast(t('ai.modelSet', { model: modelLabel(id) }))
  } catch (e) {
    showToast(t('toast.error', { message: errorText(e) }))
  }
}

// ---------- drawer ----------

export function setCompanionOpen(open: boolean, persist = true): void {
  ai.open = open
  if (persist) window.api.settings.set('ui.companion', open).catch(() => undefined)
}
export const toggleCompanion = (): void => setCompanionOpen(!ai.open)

export function openModelList(): void {
  ui.paletteSub = 'models'
  ui.paletteOpen = true
}
export function openEditMenu(): void {
  ui.paletteSub = 'edits'
  ui.paletteOpen = true
}

// ---------- requests and events ----------

type Handler = (e: AiEvent) => void
const handlers = new SvelteMap<string, Handler>()
/** Events can beat the `run()` reply; hold them until their handler is registered. */
const early = new SvelteMap<string, AiEvent[]>()

function dispatch(e: AiEvent): void {
  if (e.type === 'done' && e.limits) ai.limits = e.limits
  const h = handlers.get(e.requestId)
  if (!h) {
    early.set(e.requestId, [...(early.get(e.requestId) ?? []), e])
    if (early.size > 20) early.delete(early.keys().next().value!)
    return
  }
  if (e.type !== 'chunk') forget(e.requestId)
  h(e)
}

/** Subscribes once, from App. */
export const startAiEvents = (): (() => void) => window.api.onAiEvent(dispatch)

// ---------- review of locked notes ----------

/** What the user already approved per locked note: the text they saw and the extra strings they chose to hide. */
const reviewed = new SvelteMap<string, { text: string; hide: string[] }>()

/** The user closed "What the AI will see" without sending. */
class ReviewCancel extends Error {}
export const isReviewCancel = (e: unknown): boolean => e instanceof ReviewCancel

/** Notes that locked again: what they were shown no longer counts. */
export function forgetReviews(ids: string[]): void {
  for (const id of ids) reviewed.delete(id)
}

const askReview = (text: string, hide: string[]): Promise<string[] | null> =>
  new Promise((resolve) => {
    ui.aiReview?.resolve(null) // a stale dialog can't stay open under a new one
    ui.aiReview = { text, hide, resolve }
  })

/** Locked notes: the user sees (and can trim) what leaves the app before the first request and whenever the text grew. */
async function withReview(req: AiRequest): Promise<AiRequest> {
  if (!req.noteId || !tabs.list.some((d) => d.id === req.noteId && d.note.locked)) return req
  const seen = reviewed.get(req.noteId)
  if (!seen?.text.includes(req.text)) {
    const hide = await askReview(req.text, seen?.hide ?? [])
    if (!hide) throw new ReviewCancel()
    reviewed.set(req.noteId, { text: req.text, hide })
    return { ...req, hide }
  }
  return { ...req, hide: seen.hide }
}

/** Starts a request and routes its events to `onEvent`. Rejects with the backend's message. */
export async function runAi(req: AiRequest, onEvent: Handler): Promise<string> {
  const { requestId } = await window.api.ai.run(await withReview(req))
  handlers.set(requestId, onEvent)
  ai.working = handlers.size
  for (const e of early.get(requestId) ?? []) dispatch(e)
  early.delete(requestId)
  return requestId
}

/** Stops listening to a request (it finished, or the caller gave up). */
export function forget(requestId: string): void {
  handlers.delete(requestId)
  ai.working = handlers.size
}

export function abortRun(requestId: string): void {
  forget(requestId)
  window.api.ai.abort(requestId).catch(() => undefined)
}
