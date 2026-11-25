# v5 in Rust + GPUI: status / handoff

Branch `v5-gpui`, code in `desktop-rs/`. The Electron build in `desktop-v5/` stays as the reference until the port reaches parity.

## Shape
- `desktop-rs/core` (`cognotez-core`): everything that isn't UI. A port of `desktop-v5/src/main`, with the same SQL and rules.
- `desktop-rs/app` (`cognotez`): the GPUI window, on [gpui-kit](https://gpui-kit.com) 0.11 (GPUI + gpui-component).
- **Same data as Electron v5.** The app uses `~/.config/cognotez-v5/cognotez.db`, with the same schema and `user_version`, the same JSON settings and the same session keys. Either app can open the folder, but not both at once:
  - The Rust app takes `cognotez-rs.lock`.
  - It refuses to start while Electron's `SingletonLock` points at a live pid.
- `COGNOTEZ_DATA_DIR` overrides the folder. Use it for every manual run on copies of real data.

## Milestones
| | Scope | State |
|---|---|---|
| R1 | Store (notes, tags, FTS search, settings, HLC revs). Main window: sidebar with search, filters, tag tree and list; tabs with session restore; note view with title, tags, meta, pin and trash; trash/restore/delete forever with confirm. Also autosave (400 ms, plus a flush on blur and close), light/dark/system theme, v5's 5 languages, single instance. | done |
| R2 | Locked notes: notecrypto, locks, key cache, unlock UI. Backups and restore, export/import (v4 importer, .md files), media (`cognotez-media://`), templates, Settings view, command palette. | done |
| R3 | AI Companion: client, prompts, research mode with SSRF guard, inline review. | done |
| R4 | Sync v2: engine, folder and Drive transports, E2EE, conflict UI. It must pass `docs/v5/sync-v2-fixtures/`. | |
| R5 | Live preview editor, bundled fonts (Source Serif 4, Fraunces), window bounds, focusing the running instance, updater, packaging and release workflow. | |

## Run, test, look
```sh
cd desktop-rs
cargo test --workspace          # core unit tests + app UI tests (real clicks/typing in a headless GPUI window)
cargo clippy --workspace --all-targets -- -D warnings
COGNOTEZ_DATA_DIR=/some/copy cargo run -p cognotez
```
- The first build compiles about 600 crates (about 18 min here). Dependencies build at `opt-level = 2`, because GPUI is slow unoptimized.
- `/tmp` on this machine is a 3.8 GB tmpfs, so keep `target/` on disk.
- **Screenshots without touching the desktop:** `desktop-rs/scripts/shot.sh OUT.png WAIT_SECONDS CMD...` runs the app in a headless nested KWin (`kwin_wayland --virtual` inside `dbus-run-session`) and captures it with `spectacle`. Use it on a copy of real data:
  ```sh
  D=<scratch dir>/data; mkdir -p $D && cp ~/.config/cognotez-v5/cognotez.db* $D/   # read-only copy; never run against the real folder
  cargo build -p cognotez && COGNOTEZ_DATA_DIR=$D COGNOTEZ_DEBUG_OPEN=settings desktop-rs/scripts/shot.sh /path/out.png 6 target/debug/cognotez
  ```
- **UI tests:** `gpui-kit` `test-support` drives the window by element id: `row`/`tab`/`tag` with an index, `note-title`, `note-body`, `search` (opens the palette), `open-settings`, `font-size`/`note-width` with an index, `lock`, `lock-now`, `unlock-password`, `pw-new`, `pw-confirm`, `pw-ok`, `save-status`, `add-tag`, `tag-input`, `pin`, `trash`, `restore`, `delete-forever`, `backup-now`, `backup-restore` with an index, `export-all`, `import-files`, `import-v4`, `import-file`. Companion: `companion-toggle`, `ai-input`, `ai-send`, `ai-stop`, `ai-summarize`, `ai-keypoints`, `ai-translate`, `ai-tags`, `ai-model-pill`, `ai-clear`, `ai-reply`/`ai-user` with an index, `ai-live-reply`; edits: `ai-review`, `ai-proposal`, `ai-accept`, `ai-reject`, `ai-edit-stop`, `ai-prompt-input`, `ai-prompt-ok`, `ai-tag` with an index, `ai-tags-add`; settings: `ai-provider`/`ai-model-pick` with an index, `ai-base-url`, `ai-model`, `ai-refresh-models`, `ai-key`, `ai-key-save`, `ai-key-remove`, `ai-context`, `ai-searxng`, `ai-test`, `ai-test-result`. AI tests use core's fake model server (`cognotez-core` feature `test-support`) and wait with `wait()`: the model runs on a real thread, polled every 30 ms. Plain divs need `.test_support()` to be findable.

## GPUI notes (gpui-kit 0.11 / gpui-pre 0.3.14)
- **Icons:** the full Lucide catalog is `gpui_kit::assets::IconName`, registered with `.with_assets(AllAssets)`. `component::IconName` is a small subset.
- **Input sizing:** `Input::h()` only sizes multi-line inputs; set the frame with `Styled::h`. The line height is fixed at 1.25 rem unless you override `.line_height()`.
- **Keys:** `KeyBinding::new` needs `cmd-`/`ctrl-`. `secondary-` is rejected, so the `m!()` macro in `workspace.rs` picks the right one.
- **Dialogs and restart:** `prompt_for_paths`/`prompt_for_new_path` return a receiver to await in `spawn_in`; tests answer the save dialog with `simulate_new_path_selection`. `cx.restart()` on Linux relaunches after this process exits, with the same environment (so `COGNOTEZ_DATA_DIR` carries over).
- **Return types:** a render helper that returns `impl IntoElement` captures `&mut self` (Rust 2024). Return `AnyElement` when the element is built inside a `uniform_list` closure.

## Differences from Electron v5 (known, deliberate for now)
- **Spellcheck:** the GPUI editor has none, so Settings leaves out v5's spellcheck toggle.
- **Auto-lock:** keys idle out (5 min, swept every 30 s), but nothing locks on screen lock or suspend, because GPUI has no power events.
- **PDF export:** not ported (it used Electron's `printToPDF`).
- **AI edits:** the proposal streams into a card above the note and is accepted or rejected whole (Ctrl+Enter / Esc). v5's per-chunk accept/reject, its in-editor "working" marker and Ctrl+Shift+E are not ported; the palette has the edit actions.
- **AI networking:** reqwest's blocking client runs each stream on a reader thread; the caller keeps v5's timers (60 s to headers, 120 s between chunks) and polls cancel. System proxy settings are ignored, as in Node's fetch.
- **Claude (subscription) provider (Rust only):** stored as `"claude-code"` in `sys.ai_config`; Electron v5 doesn't know it and falls back to its default provider. Every request runs the user's own Claude Code CLI (`claude -p --output-format stream-json --include-partial-messages --verbose --safe-mode --tools "" --disable-slash-commands --strict-mcp-config --no-session-persistence [--model m] --system-prompt <instructions>`) in an empty private folder (`<data dir>/claude-cwd`, 0700). Notes and chat history go through stdin only. CogNotez never reads Claude Code's credential files, never calls api.anthropic.com and never sends Claude Code's headers: sign-in, sign-out and status are `claude auth login --claudeai / logout / status --json`. The 5-hour and weekly usage under the Companion comes from the CLI's own `rate_limit_event`. Every `claude` child gets `CLAUDE_CODE_ENTRYPOINT=cognotez` and loses the inherited Claude Code session variables (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, ..., `ELECTRON_RUN_AS_NODE`) plus `ANTHROPIC_API_KEY`/`ANTHROPIC_AUTH_TOKEN`: the same fix as T3 Code (pingdotgg/t3code PR #25597) for the faster 5-hour limit drain of SDK/print entrypoints, under our own honest name. Tests use a fake `claude` script (`cognotez-core` `test-support`: `FakeClaude`); debug builds also read `COGNOTEZ_CLAUDE_BIN`. UI test ids: `ai-claude-account`, `ai-claude-sign-in`, `ai-claude-sign-out`, `ai-claude-cancel`, `ai-claude-link`, `ai-claude-install`, `ai-usage`.
- **Images:** pasting an image stores it and inserts a `cognotez-media://` link, but the editor shows the link, not the picture.
- **Editor:** title and meta stay put while the body scrolls inside the editor. In v5 the whole note scrolls.
- **Dates and word counts:** dates use English month names (no ICU yet). Word counts split on whitespace and count CJK per character.

## Follow-ups
- Arrow-key navigation in the note list (v5 has Up/Down/Home/End).
- A second launch prints "already running" and exits; v5 focuses the running window.
