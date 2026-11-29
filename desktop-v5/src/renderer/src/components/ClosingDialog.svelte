<script lang="ts">
  import { onMount } from 'svelte'
  import { t } from '../i18n'
  import { syncProgressText } from '../lib/syncChip'
  import { sync } from '../state/sync.svelte'

  let dlg: HTMLDialogElement
  let open = $state(false)

  onMount(() => window.api.onClosing(() => ((open = true), dlg.showModal())))

  const quitNow = (): void => void window.api.app.quitNow()
  const progress = $derived(sync.status?.state === 'syncing' ? sync.status.progress : null)
</script>

<!-- Esc is "Quit now" too, so the dialog never closes without the window following. -->
<dialog bind:this={dlg} class="modal" aria-labelledby="closing-title" oncancel={(e) => (e.preventDefault(), quitNow())}>
  {#if open}
    <div class="body">
      <h2 id="closing-title">{t('sync.closing')}</h2>
      {#if progress}<p>{syncProgressText(progress, Date.now())}</p>{/if}
      <div class="acts">
        <!-- svelte-ignore a11y_autofocus -->
        <button class="btn" autofocus onclick={quitNow}>{t('sync.quitNow')}</button>
      </div>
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
    margin: 0 0 0.4rem;
    font: 600 15px var(--ui);
  }
  p {
    margin: 0;
    color: var(--ink-2);
    font-size: 14px;
  }
  .acts {
    display: flex;
    justify-content: flex-end;
    margin-top: 18px;
  }
</style>
