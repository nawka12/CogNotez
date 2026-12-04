<script lang="ts">
  import { onMount } from 'svelte'
  import Companion from './components/Companion.svelte'
  import ClosingDialog from './components/ClosingDialog.svelte'
  import AiReview from './components/AiReview.svelte'
  import Confirm from './components/Confirm.svelte'
  import EmptyState from './components/EmptyState.svelte'
  import Icon from './components/Icon.svelte'
  import ImportSummary from './components/ImportSummary.svelte'
  import NoteView from './components/NoteView.svelte'
  import Palette from './components/Palette.svelte'
  import PasswordDialog from './components/PasswordDialog.svelte'
  import Prompt from './components/Prompt.svelte'
  import Settings from './components/Settings.svelte'
  import ShortcutDialog from './components/ShortcutDialog.svelte'
  import Sidebar from './components/Sidebar.svelte'
  import Sprite from './components/Sprite.svelte'
  import StatusBar from './components/StatusBar.svelte'
  import TagSuggest from './components/TagSuggest.svelte'
  import Tabs from './components/Tabs.svelte'
  import Toast from './components/Toast.svelte'
  import { locale, t } from './i18n'
  import { notesChanged } from './state/actions'
  import { ai, forgetReviews, loadAiConfig, setCompanionOpen, startAiEvents, toggleCompanion } from './state/ai.svelte'
  import './state/aiedit.svelte'
  import { appMenu, runCommand } from './state/commands'
  import { startContextMenu } from './state/contextMenu'
  import { refresh } from './state/library.svelte'
  import { restoreSession, trackSession } from './state/session.svelte'
  import { startSyncStatus } from './state/sync.svelte'
  import { startUpdateStatus } from './state/updates.svelte'
  import { flushAll, sealOpen, tabs } from './state/tabs.svelte'
  import { MOD, isTheme, setTheme, ui } from './state/ui.svelte'

  const doc = $derived(tabs.current)
  trackSession()

  function onKey(e: KeyboardEvent): void {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault()
      e.stopPropagation()
      ui.paletteSub = null
      ui.paletteOpen = !ui.paletteOpen
    } else if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'j') {
      e.preventDefault()
      e.stopPropagation()
      toggleCompanion()
    } else if (e.key === 'Escape' && !ui.paletteOpen && !ui.confirm && !ui.prompt && !ui.aiReview && !ui.passwordDialog) {
      if (ui.sideOpen) ui.sideOpen = false
      else if (ui.view === 'settings') ui.view = 'notes'
    }
  }

  // The application menu is built in the active language, so it is sent again when that changes.
  $effect(() => {
    void locale.lang
    window.api.app.setMenu(appMenu()).catch((e) => console.error('app menu:', String(e)))
  })

  onMount(() => {
    window.api.settings
      .get('ui.theme')
      .then((v) => setTheme(isTheme(v) ? v : 'system', false))
      .catch(() => setTheme('system', false))
    window.api.settings.get('ui.companion').then((v) => setCompanionOpen(v === true, false)).catch(() => undefined)
    void loadAiConfig()
    const offAi = startAiEvents()
    const offSync = startSyncStatus()
    const offUpdates = startUpdateStatus()
    void refresh()
    void restoreSession()
    const offChanged = window.api.onNotesChanged(({ ids }) => notesChanged(ids))
    const offLocks = window.api.onLocksChanged(({ ids }) => {
      forgetReviews(ids)
      sealOpen(ids)
    })
    const offFlush = window.api.onFlushRequest(flushAll)
    const offMenu = window.api.onMenuCommand(runCommand)
    const offContext = startContextMenu()
    const onBlur = (): void => void flushAll()
    const tick = setInterval(() => (ui.now = Date.now()), 30_000)
    window.addEventListener('blur', onBlur)
    // Capture phase: Mod-K must win even while CodeMirror has focus.
    window.addEventListener('keydown', onKey, true)
    return () => {
      offChanged()
      offLocks()
      offFlush()
      offMenu()
      offContext()
      offAi()
      offSync()
      offUpdates()
      clearInterval(tick)
      window.removeEventListener('blur', onBlur)
      window.removeEventListener('keydown', onKey, true)
      void flushAll()
    }
  })
</script>

<Sprite />
<div class="app" class:side-open={ui.sideOpen} class:comp-open={ai.open}>
  <Sidebar />
  <main class="main">
    <div class="bar">
      <button class="icon-btn menu-btn" aria-label={t('sidebar.show')} onclick={() => (ui.sideOpen = !ui.sideOpen)}><Icon name="menu" /></button>
      <Tabs />
      <div class="bar-tools">
        <button class="btn comp-toggle" aria-pressed={ai.open} title="{t('ai.toggle')} ({MOD} J)" onclick={toggleCompanion}>
          <Icon name="panel" /><span class="comp-label">{t('ai.title')}</span>
        </button>
      </div>
    </div>
    {#if ui.view === 'settings'}<Settings />{:else if doc}<NoteView {doc} />{:else}<EmptyState />{/if}
  </main>
  {#if ai.open}<Companion />{/if}
  <StatusBar />
  <Toast />
</div>
<Palette />
<Confirm />
<ClosingDialog />
<Prompt />
<AiReview />
<PasswordDialog />
<ImportSummary />
<ShortcutDialog />
<TagSuggest />

<style>
  .app {
    position: relative;
    height: 100%;
    display: grid;
    grid-template-columns: var(--side) minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr) auto;
    background: var(--paper);
    /* clip, not hidden: a hidden-overflow box can still be scrolled by scrollIntoView()/focus(), which shifted the
       whole window up with no way back (status-bar sync chip → Settings). A clip box is never scrolled. */
    overflow: clip;
  }
  .main {
    grid-row: 1;
    grid-column: 2;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
  }
  .bar {
    height: 44px;
    flex: none;
    display: flex;
    align-items: stretch;
    border-bottom: 1px solid var(--rule);
  }
  .menu-btn {
    display: none;
    align-self: center;
    margin-left: 6px;
  }
  .bar-tools {
    margin-left: auto;
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 10px;
  }
  .comp-open {
    grid-template-columns: var(--side) minmax(0, 1fr) var(--comp-w, 340px);
  }
  .comp-toggle {
    height: 28px;
    padding: 0 10px;
    background: var(--panel);
  }
  .comp-toggle[aria-pressed='true'] {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  @media (max-width: 1000px) {
    .comp-label {
      display: none;
    }
    .comp-open :global(.comp) {
      position: absolute;
      grid-area: auto; /* else its containing block is the (zero-width) third grid column and it renders 1px wide */
      top: 0;
      right: 0;
      bottom: 30px;
      width: min(340px, 100%);
      z-index: 8;
      box-shadow: var(--shadow);
    }
    .comp-open {
      grid-template-columns: var(--side) minmax(0, 1fr);
    }
  }
  @media (max-width: 760px) {
    .app {
      --side: 0px;
    }
    .menu-btn {
      display: grid;
    }
  }
</style>
