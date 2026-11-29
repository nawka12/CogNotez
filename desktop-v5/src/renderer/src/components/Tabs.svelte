<script lang="ts">
  import { t } from '../i18n'
  import { activeTabId } from '../lib/tabs'
  import { closeTab, moveTab, openNote, tabs } from '../state/tabs.svelte'
  import { ui } from '../state/ui.svelte'
  import Icon from './Icon.svelte'

  // No tab looks selected while Settings is shown; the current one keeps tabindex 0 so the list stays reachable.
  const active = $derived(activeTabId(ui.view, tabs.currentId))

  /** The tab being dragged, and the tab it hovers with the side the marker is on. Only tab drags set `id`, so file drags pass through. */
  let drag = $state<{ id: string; over: string | null; after: boolean } | null>(null)

  function ondragover(e: DragEvent, id: string): void {
    if (!drag) return
    e.preventDefault()
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect()
    drag = { id: drag.id, over: id, after: e.clientX > r.left + r.width / 2 }
  }
  function ondrop(e: DragEvent): void {
    if (!drag) return
    e.preventDefault()
    e.stopPropagation()
    const { id, over, after } = drag
    drag = null
    const from = tabs.list.findIndex((d) => d.id === id)
    const target = tabs.list.findIndex((d) => d.id === over)
    if (from < 0 || target < 0) return
    const slot = target + (after ? 1 : 0) // the gap the pointer is in, counted before the dragged tab leaves
    moveTab(from, slot > from ? slot - 1 : slot)
  }

  /** Left/Right move between tabs, as a tablist should. */
  function onkey(e: KeyboardEvent, i: number): void {
    const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0
    if (!step) return
    const next = tabs.list[(i + step + tabs.list.length) % tabs.list.length]
    if (!next) return
    e.preventDefault()
    void openNote(next.id)
    queueMicrotask(() => document.getElementById(`tab-${next.id}`)?.focus())
  }
</script>

<div class="tabs" role="tablist" aria-label={t('tabs.label')}>
  {#each tabs.list as d, i (d.id)}
    {@const title = d.title || t('untitled')}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="tab"
      draggable="true"
      data-drop={drag?.over === d.id && drag.id !== d.id ? (drag.after ? 'after' : 'before') : undefined}
      onmousedown={(e) => e.button === 1 && e.preventDefault()}
      onauxclick={(e) => {
        if (e.button !== 1) return
        e.preventDefault()
        closeTab(d.id)
      }}
      ondragstart={(e) => {
        drag = { id: d.id, over: null, after: false }
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move'
          e.dataTransfer.setData('application/x-cognotez-tab', d.id)
        }
      }}
      ondragover={(e) => ondragover(e, d.id)}
      {ondrop}
      ondragend={() => (drag = null)}
    >
      <button
        class="tab-open"
        id="tab-{d.id}"
        role="tab"
        aria-selected={d.id === active}
        tabindex={d.id === tabs.currentId ? 0 : -1}
        onclick={() => void openNote(d.id)}
        onkeydown={(e) => onkey(e, i)}
      >
        {#if d.note.locked}<Icon name="lock" />{/if}<span>{title}</span>
      </button>
      <button class="tab-x" aria-label={t('tabs.close', { title })} onclick={() => closeTab(d.id)}><Icon name="x" /></button>
    </div>
  {/each}
</div>

<style>
  .tabs {
    display: flex;
    min-width: 0;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .tab {
    position: relative;
    display: flex;
    align-items: center;
    max-width: 210px;
    flex: none;
    border-right: 1px solid var(--rule);
  }
  .tab-open {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    height: 100%;
    padding: 0 4px 0 14px;
    border: 0;
    background: transparent;
    color: var(--ink-3);
  }
  .tab-open span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tab-open :global(.i) {
    width: 14px;
    height: 14px;
  }
  .tab-open[aria-selected='true'] {
    color: var(--ink);
  }
  .tab[data-drop='before'] {
    box-shadow: inset 2px 0 0 var(--accent);
  }
  .tab[data-drop='after'] {
    box-shadow: inset -2px 0 0 var(--accent);
  }
  .tab:has([aria-selected='true'])::after {
    content: '';
    position: absolute;
    left: 0;
    right: 0;
    bottom: -1px;
    height: 2px;
    background: var(--accent);
  }
  .tab-x {
    width: 22px;
    height: 22px;
    margin-right: 6px;
    display: grid;
    place-items: center;
    padding: 0;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--ink-3);
    opacity: 0;
  }
  .tab:hover .tab-x,
  .tab:has([aria-selected='true']) .tab-x,
  .tab-x:focus-visible {
    opacity: 1;
  }
  .tab-x:hover {
    background: var(--hover);
    color: var(--ink);
  }
  .tab-x :global(.i) {
    width: 13px;
    height: 13px;
  }
  .tab-open:focus-visible,
  .tab-x:focus-visible {
    outline-offset: -2px;
  }
</style>
