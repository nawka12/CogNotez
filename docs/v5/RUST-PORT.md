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
| R3 | AI Companion: client, prompts, research mode with SSRF guard, inline review. | |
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
- **UI tests:** `gpui-kit` `test-support` drives the window by element id: `row`/`tab`/`tag` with an index, `note-title`, `note-body`, `search` (opens the palette), `open-settings`, `font-size`/`note-width` with an index, `lock`, `lock-now`, `unlock-password`, `pw-new`, `pw-confirm`, `pw-ok`, `save-status`, `add-tag`, `tag-input`, `pin`, `trash`, `restore`, `delete-forever`, `backup-now`, `backup-restore` with an index, `export-all`, `import-files`, `import-v4`, `import-file`. Plain divs need `.test_support()` to be findable.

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
- **Images:** pasting an image stores it and inserts a `cognotez-media://` link, but the editor shows the link, not the picture.
- **Editor:** title and meta stay put while the body scrolls inside the editor. In v5 the whole note scrolls.
- **Dates and word counts:** dates use English month names (no ICU yet). Word counts split on whitespace and count CJK per character.

## Follow-ups
- Arrow-key navigation in the note list (v5 has Up/Down/Home/End).
- A second launch prints "already running" and exits; v5 focuses the running window.
