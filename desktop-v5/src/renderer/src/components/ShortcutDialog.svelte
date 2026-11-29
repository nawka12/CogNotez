<script lang="ts">
  import { t } from '../i18n'
  import { shortcutRows } from '../state/commands'
  import { ui } from '../state/ui.svelte'

  let dlg: HTMLDialogElement

  $effect(() => {
    if (ui.shortcutsOpen && !dlg.open) dlg.showModal()
    else if (!ui.shortcutsOpen && dlg.open) dlg.close()
  })
</script>

<dialog bind:this={dlg} class="modal" aria-labelledby="shortcuts-title" onclose={() => (ui.shortcutsOpen = false)}>
  {#if ui.shortcutsOpen}
    <div class="body">
      <h2 id="shortcuts-title">{t('menu.shortcuts')}</h2>
      <dl>
        {#each shortcutRows() as row (row.label)}
          <dt>{row.label}</dt>
          <dd>{#each row.keys as k, i (i)}<kbd>{k}</kbd>{/each}</dd>
        {/each}
      </dl>
    </div>
  {/if}
</dialog>

<style>
  dialog {
    width: min(420px, calc(100vw - 32px));
  }
  .body {
    padding: 18px 20px;
  }
  h2 {
    margin: 0 0 0.6rem;
    font: 600 15px var(--ui);
  }
  dl {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 6px 16px;
    margin: 0;
    font-size: 14px;
  }
  dt {
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    display: flex;
    justify-content: flex-end;
    gap: 4px;
  }
</style>
