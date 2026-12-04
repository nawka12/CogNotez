<script lang="ts">
  import { placeholderRe, createRedactor } from '../../../shared/redact'
  import { t } from '../i18n'
  import { ui } from '../state/ui.svelte'

  let dlg: HTMLDialogElement
  let box = $state<HTMLElement>()
  /** The strings the user chose to hide; starts from the last review of this note. */
  let hide = $state<string[]>([])
  /** The text currently selected inside the box. */
  let selected = $state('')

  // The same call main makes, so this is exactly what leaves the app.
  type Part = { text: string } | { placeholder: string; original: string; picked: boolean }
  const view = $derived.by((): { parts: Part[]; count: number } => {
    if (!ui.aiReview) return { parts: [], count: 0 }
    const redactor = createRedactor(hide)
    const shown = redactor.redact(ui.aiReview.text)
    const originals = new Map(redactor.entries())
    const out: Part[] = []
    let at = 0
    for (const m of shown.matchAll(placeholderRe())) {
      const placeholder = `[[S${Number(m[1])}]]`
      const original = originals.get(placeholder) ?? ''
      if (m.index > at) out.push({ text: shown.slice(at, m.index) })
      out.push({ placeholder: m[0], original, picked: hide.includes(original) })
      at = m.index + m[0].length
    }
    if (at < shown.length) out.push({ text: shown.slice(at) })
    return { parts: out, count: originals.size }
  })

  $effect(() => {
    const r = ui.aiReview
    if (r) {
      hide = [...r.hide]
      selected = ''
      if (!dlg.open) dlg.showModal()
    } else if (dlg.open) dlg.close()
  })

  /** Resolves exactly once: a second call (the dialog's close event after Send) finds nothing open. */
  function finish(result: string[] | null): void {
    const r = ui.aiReview
    if (!r) return
    ui.aiReview = null
    r.resolve(result)
  }

  function onSelection(): void {
    const sel = getSelection()
    const inside = !!box && !!sel && !sel.isCollapsed && !!sel.anchorNode && !!sel.focusNode && box.contains(sel.anchorNode) && box.contains(sel.focusNode)
    selected = inside ? sel.toString() : ''
  }

  function hideSelection(): void {
    // Placeholders inside the selection are already hidden; what sits between them is new.
    const picks = selected
      .replace(placeholderRe(), '\0')
      .split('\0')
      .map((s) => s.trim())
      .filter((s) => s && !hide.includes(s))
    hide = [...hide, ...new Set(picks)]
    getSelection()?.removeAllRanges()
    selected = ''
  }
</script>

<svelte:document onselectionchange={onSelection} />

<dialog bind:this={dlg} class="modal" aria-labelledby="review-title" onclose={() => finish(null)}>
  {#if ui.aiReview}
    <div class="body">
      <h2 id="review-title">{t('ai.reviewTitle')}</h2>
      <div class="text" bind:this={box}>
        {#each view.parts as p, i (i)}
          {#if 'text' in p}{p.text}{:else if p.picked}<button class="chip picked" title={t('ai.reviewShow')} onclick={() => (hide = hide.filter((h) => h !== p.original))}>{p.placeholder}</button>{:else}<span class="chip">{p.placeholder}</span>{/if}
        {/each}
      </div>
      <div class="foot">
        <span class="count">{t('ai.reviewHidden', { n: view.count })}</span>
        <!-- mousedown would clear the selection before the click reads it -->
        <button class="btn" disabled={!selected.trim()} onmousedown={(e) => e.preventDefault()} onclick={hideSelection}>{t('ai.reviewHideSelection')}</button>
      </div>
      <div class="acts">
        <!-- svelte-ignore a11y_autofocus -->
        <button class="btn" autofocus onclick={() => finish(null)}>{t('confirm.cancel')}</button>
        <button class="btn primary" onclick={() => finish([...hide])}>{t('ai.reviewSend')}</button>
      </div>
    </div>
  {/if}
</dialog>

<style>
  dialog {
    width: min(640px, calc(100vw - 32px));
  }
  .body {
    padding: 18px 20px;
  }
  h2 {
    margin: 0 0 0.8rem;
    font: 600 15px var(--ui);
  }
  .text {
    max-height: 60vh;
    overflow: auto;
    padding: 10px 12px;
    border: 1px solid var(--rule);
    border-radius: 6px;
    background: var(--paper);
    font: 13px/1.6 var(--mono);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .chip {
    padding: 0 6px;
    border: 1px solid var(--accent);
    border-radius: 4px;
    background: var(--accent-soft);
    color: var(--ink);
    font: inherit;
    user-select: none;
  }
  /* The ones the user added can be taken back. */
  button.chip {
    cursor: pointer;
  }
  button.chip:hover {
    border-style: dashed;
    color: var(--ink-3);
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-top: 10px;
    color: var(--ink-3);
    font-size: 13px;
  }
  .acts {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 14px;
  }
</style>
