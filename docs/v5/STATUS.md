# v5 status / handoff

*Updated 2026-12-06. v5 is merged into `main` (also kept on branch `v5`); code lives in `desktop-v5/`. v4 in `desktop/` is untouched. 5.0.0 is released; 5.0.1 (2026-12-04) adds Reconnect for an expired Google sign-in; 5.0.2 (2026-12-04) hides secrets from the AI, opens the Companion to unlocked locked notes, and edits table cells in place; 5.0.3 (2026-12-06) lets a desktop join a remote with stale copies of its notes (the join rule); 5.0.4 (2026-12-06) shows the join step's progress.*

## Done (committed)
| Commit | Milestone |
|---|---|
| `829ad1a` | Audit, redesign plan, approved interface sample |
| `60efd63` | M1: foundation (Electron 44, Svelte 5, sandbox/CSP/validated IPC), SQLite + FTS5 store, v4 importer, new UI with CodeMirror |
| `4a18489` | M2: locked notes (v4 → v5 upgrade), backups/restore, export/import, settings, templates, AppImage `5.0.0-alpha.1` |
| `97d63f2` | M3: AI Companion: streaming, inline merge review, research mode with SSRF guard |
| `fb37196` | Sync v2 spec (`docs/v5/sync-v2.md`) + `sync.*`/`google.*` bridge contract |
| `e82c340` | M4: Sync v2: engine, folder + Google Drive transports, E2EE, conflict UI, fixtures |
| `74628d1`, `9778157` | M5: translations, auto-update, release pipeline, v4 Drive import, sync hardening, fixes |

The AppImage at `desktop-v5/dist/` is rebuilt at M5.

## M4: Sync v2 (what shipped)
- **Engine** (`src/main/sync/`): format, crypto, graph, merge, engine, local, service; transports folder, memory, Google Drive. Spec: `docs/v5/sync-v2.md`.
- **Google sign-in:** loopback + PKCE + `state`, scope `drive.file`. No app-owned client is baked in yet (no `.env`), so users import their own OAuth client JSON in Settings → Sync.
- **UI:** Settings → Sync, status-bar chip, conflict banner (Open original / Keep both / Move copy to Trash), conflicted-copy marker in the list.
- **Fixtures for Android:** `docs/v5/sync-v2-fixtures/` (crypto, names, merge-*), see its README. `tests/sync-fixtures.test.ts` re-derives them; regenerate with `UPDATE_SYNC_FIXTURES=1`.
- **Tests:** scenarios, a 50-seed property test (every §8 situation is asserted to occur), the shared transport contract `tests/sync-transport-conformance.ts` run against memory, folder and Drive.
- **E2E (two real Electron instances, scratch `XDG_CONFIG_HOME`):**
  - Folder: `npm run build && TMPDIR=<short dir> node tests/e2e/sync-folder.mjs` (CDP ports 9341/9342). Keep TMPDIR short: the single-instance lock puts a Unix socket there (108-char path limit).
  - Drive (fake Drive + fake OAuth): `npm run build`, copy `out/` and `package.json` to `<work>/app/`, then `node tests/e2e/sync-drive.mjs <work> [folder|plain|enc]` (CDP ports 9343/9344, fake server 11999). It also writes screenshots to `<work>/screens/`.
  - Covered: create/receive, concurrent body edits → identical conflicted copy on both sides, metadata-only merge without a copy, delete vs edit (edit wins), media, encrypted remote (wrong passphrase rejected, no plaintext on the remote), `meta.json` missing → stops, expired Google sign-in.

**Spec changes made during M4** (`sync-v2.md`):
- §2 merge rev: never nests (a merge over a merge prefixes the HLC successor), max 60 chars.
- §3 at most 2 parents (binary merges) so names stay under 255 bytes.
- §4 meta race: read back, every device adopts the oldest candidate; nobody deletes `meta.json`.
- §5 byte format: sorted keys, no whitespace.
- §8 criss-cross base is the recursive virtual merge of the candidates. The old "greatest rev" rule lost edits (fixture `merge-base.json` › criss-cross).
- §8 `conflictOf` merges as a scalar; tag normalization, media and conflicted-copy fields are fully specified; one merge revision per fold step.
- §3/§8 "same name = same content" now holds only for devices that see the same graph; the first file created wins.

## M5: ship polish (what shipped)
- **Translations:** es, id, ja, jv alongside en (`src/renderer/src/i18n/`), reusing v4's terminology. Settings → General → Language (System by default), switches live without losing editor text. Dates and sizes follow the language. Tests keep every locale in step with en and flag unreachable keys. Only 2 en keys were actually unused (the "179" was v4 keys never ported).
- **Auto-update:** electron-updater from GitHub Releases, nothing downloads until the user chooses (Settings → About, status-bar item). One background check a minute after start, opt-out toggle. Builds that can't replace themselves (dev, Linux outside an AppImage, unsigned macOS) say so; electron-updater is only loaded when an update is possible.
- **Release pipeline:** `.github/workflows/release-v5.yml` on `v5.*` tags: draft → Linux/Windows/macOS (universal) → publish; versions with `-` publish as prereleases and never become "latest", so v4 users don't get them. v4's `release.yml` skips `v5.*`. Signing and notarization turn on only when the secrets exist. See `docs/v5/RELEASING.md`.
- **Import:** the v4 Google Drive sync file (`cognotez_sync_backup.json`, plain or passphrase-encrypted) via Settings → Data, the palette or the empty state; `importer.files()` reports skipped files.
- **Sync hardening:** the engine always applies what the remote holds (fixes the Drive duplicate-name race); the HLC caps other devices' far-future revs at wall + 24 h and edit revs stay below 9e12 ms. Spec §2/§7.5/§10 updated.
- **Fixes:** research fetch pins the vetted DNS answer (DNS rebinding closed); closing a tab whose locked note holds unsaved text asks first; no tab looks active while Settings is open; the note info line no longer wraps next to the Companion; AI review Esc/Mod-Enter work anywhere in the note view.
- **Data folder decision:** v5 keeps `~/.config/cognotez-v5`. Sharing v4's folder would let v5's Chromium open v4's Local Storage in place, risking the rollback and import source.

## After M5 (2026-10-13, from the user's own testing)
- **One note view:** Split and Preview are gone. The editor renders Markdown in place (Obsidian-style live preview, `editor/livePreview.ts`): syntax shows only on the line or block the cursor is in; images, v4 video/audio embeds, tables, checkboxes, bullets, quotes, code and rules render inline; Ctrl/Cmd+click opens links. Raw source while an AI review is open. About 1 ms extra editor work per keystroke on a 5,000-line note.
- **Note width:** Settings → Editor: Narrow (old 560 px), Wide (default), Full.
- **Sync:** live progress (status bar, Settings, dev terminal) and 30 s+ timeouts on every Drive request; an actionable message when encryption is asked for on an existing plain location.
- **Fixes:** the app no longer shifts up after clicking the status-bar sync chip (`overflow: clip` on the shell); long words wrap in rendered Markdown.

## Ported back from the Rust port (2026-11-28)
The Rust + GPUI port (branch `v5-gpui`, `desktop-rs/`) is on hold; Electron stays the v5 desktop app. Its new features are now here:
- **Claude (subscription) provider** (`src/main/ai/claude.ts`, commit `4fc4439`): runs the user's own Claude Code CLI with `--safe-mode`, no tools and no saved session; note text goes on stdin only; it runs in `<userData>/claude-cwd` (0700). Sign in/out through `claude auth`, the model list through the CLI's `initialize` request (costs no usage), effort levels limited to what each model supports, 5-hour/weekly usage under the Companion. It stores the same `sys.ai_config` shape as the Rust build (`"claude-code"`, `effort`). `COGNOTEZ_CLAUDE_BIN` works only in unpackaged runs; tests use `tests/fixtures/fake-claude.ts`.
- **Palette:** "Sync now" (while sync is set up and unlocked) and "Sync settings" (commit `c29cb55`).

## Ported from v4 (2026-11-29)
From a v4 ↔ v5 gap review; each milestone has an e2e script under `tests/e2e/` (run after `npm run build`, `TMPDIR=<short dir>`).
- **Menus and shortcuts** (`72a4a4b`): translated app menu built in the renderer from one command table (`state/commands.ts`), main validates (`guards.menuItems`) and renders it (`main/menu.ts`). Right-click menu (`state/contextMenu.ts`): spelling suggestions + Add to dictionary, cut/copy/paste, AI edit actions in the editor. Ctrl+N/S/O/, F1 (shortcut list), Ctrl+Shift+M, Ctrl+H (Cmd+Alt+F on macOS); zoom/fullscreen in View. Find/replace panel translated. `menu.mjs`: menu accelerators fire only while the window has OS focus, so don't use another window during the run.
- **Tags** (`c61f82b`): right-click a tag → Rename / Delete (tag and sub-tags, every note incl. trashed and locked; rename onto an existing tag merges). Bumps `rev`, keeps `updated_at`. "Untagged" row in the tag tree and the palette. `tags.mjs`.
- **Sync before quit** (`9adc4ea`): closing with unsynced local changes runs one round (≤ 10 s) behind a "Syncing your changes…" overlay with Quit now; nothing pending = instant close. `sync-quit.mjs`.
- **Media and tabs** (`bd3adfc`): Insert image, video or audio… (Edit menu, right-click, palette; main reads the files, 50 MB cap); tab middle-click closes, drag reorders. `media-tabs.mjs`.
- **Not verified on real hardware:** clicking native menus/popups (CDP can't), spelling replacement inside CodeMirror, macOS key behaviour, a native tab drag.

**v4 gaps still open** (smaller): AI generate from a prompt, regenerate an answer, Ask AI about a selection (chat always gets the whole note), per-action AI shortcuts, copy note to clipboard, resizable sidebar, clear all AI conversations, SearXNG max results, auto-sync / sync-on-startup toggles, encryption choice after setup, a filtered/sorted search list in the sidebar (search is palette-only, 30 hits). Creating an empty tag doesn't fit v5's model (tags exist only on notes).

## Secrets hidden from the AI (2026-12-04)
- Every AI request runs through `src/shared/redact.ts` in main: private key blocks, known token shapes, URL passwords, labelled values (`password:`, `DB_PASSWORD=`, `seed:`, `kata sandi:` …) and long random strings become `[[S1]]`…; replies (and streamed chunks) get the originals back. `fix`/`translate` fail if the model drops a placeholder.
- Locked notes work with every AI action while unlocked. The first request (and any request whose text isn't part of what was already reviewed) opens "What the AI will see" (`AiReview.svelte`): select text to hide more, click a picked item to show it again. Reviews and picks are forgotten when the note locks.
- A locked note's chat lives in main's memory only (never `ai_messages`), dropped when the note locks.
- Known gaps: camelCase labels (`dbPassword:`), bare account numbers and seed phrases without a label (the review covers those for locked notes; unlocked notes get auto-detection only).

## Table cells edit in place (2026-12-04)
- Clicking a rendered table cell keeps the table rendered and puts a textarea in that cell with its Markdown (`livePreview.ts` `editCell`, helpers in `editor/tableCells.ts`). Each input rewrites the cell's source as a normal transaction; `updateDOM` keeps the widget DOM (and focus) while the table keeps its shape. `|` is written as `\|`; newlines become spaces.
- Tab/Shift-Tab: next/previous cell (past the ends: leave the table). Enter/Shift-Enter: down/up in the column. Esc: the raw table at that cell. Arrow keys into a table still reveal the source.
- E2E: `TMPDIR=<short dir> node tests/e2e/table-edit.mjs` (CDP port 9361, real clicks and keys).
- Next: add/remove rows and columns. Not verified: IME composition in a cell.

## Desktop joins with stale copies (2026-12-06)
- The desktop engine now has the Sync v2 join rule (sync-v2.md §7, "Joining with stale copies"), ported from Android `b29df16`: `engine.ts` `joinUnanchored`, `local.ts` `apply(…, replace)` and `snapshot().updated`. A note with no base, or clean with its base gone from the remote, whose id has one remote head adopts the head when its `updatedAt` is not newer (a tombstone counts by its rev time) and uploads otherwise. An edit on a vanished base still uploads.
- The round lists before uploading only on the first round with a remote or when a never-synced note's id is in the saved listing. Difference from Android: that round lists again after uploading, so merges see the same graph as the upload-then-list order. Without the second listing the property sweep failed seeds 198 and 733 (a title decided on two different graphs); with it, seeds 1..749 pass.
- Tests: `tests/sync-join.test.ts` (the five cases of Android's `join_test.dart`); scenario 13 now gives device B the newer copy. Interop scenario g (`android/test/interop/desktop_test.dart`: the desktop joins stale, the phone is current) needs a new `seed` command in `tests/interop/driver.ts`; passes on the friend machine with the other six (`flutter test test/interop`, 7 passed).
- Checks: `npm test` 548 passed, `npm run lint`, `npm run typecheck` clean; property sweep seeds 50..249 passed.
- 5.0.4: the join step reports its own progress ("Comparing notes: 40 of 160", phase `join`); 5.0.3 kept showing "Reading the sync location" for minutes while it read one remote copy per note.

## v4 → v5 migration (2026-11-29, for 5.0.0)
- v5 updates installed v4 apps in place (same appId and GitHub feed; 5.0.0 is the first stable v5, so v4's updater offers it).
- First launch with no v5 notes imports the v4 profile automatically (summary dialog, no clicks); with any v5 note (live or trashed) it never auto-imports and the manual offer stays.
- Carried over: notes, tags, media, locked notes, AI conversations and settings, custom templates, theme, language, and v4's own Google OAuth client file (`google-drive-credentials.json`; tokens are not copied, the user reconnects once). If v4 synced, the summary offers Settings → Sync (Sync v2 needs a new setup).
- Two migrated devices syncing to one remote end with the same notes, no duplicates or conflicted copies (`tests/import-v4.test.ts`). Dry run on the real v4 profile: 162 notes, 10 tags, 21 media, 9 locked, 0 warnings. `tests/e2e/migrate.mjs`.
- Desktop ↔ Android sync works again once the Android app is on its v6 database (see below).

## Acceptance run on the packaged AppImage (2026-10-13)
On scratch copies of the real data, launched like a user (sandbox on, no `--no-sandbox`):
- **Upgrade of the existing v5 DB (schema 1 → 2):** 162 notes, 9 locked, 2 pinned, 10 tags, 21 media, identical id/title set, search and media intact. A pre-migration copy now lands in Backups first.
- **Fresh install + v4 import:** 162 notes / 9 locked / 21 media, identical to the upgraded data.
- **Daily use, restart persistence, two-instance folder sync with conflict banner, updates row:** all pass. Window in about 1.1 s (3–8 s through the AppImageLauncher wrapper on this machine).
- **Fixed from the run:** video in notes was blocked by the CSP (`media-src` was missing in both the header and the `<meta>` copy; a test now keeps the two equal); no backup before a schema migration.

## Needs the user (before a public release)
- Register the Google OAuth client and add `MAIN_VITE_GOOGLE_CLIENT_ID/SECRET` as GitHub secrets (steps in `RELEASING.md`). Until then users import their own client JSON.
- Optional signing secrets (Windows, macOS + notarization).
- ~~Decide when to publish the first non-prerelease v5~~: 5.0.0 released 2026-11-29.

## Android on Sync v2 (2026-11-29)
**Framework decision: stay on Flutter.** Leaving it means rewriting all of `android/` (about 17k lines of Dart). Native Kotlin would need about 15–17k new lines and shares nothing with desktop. React Native would need about 14–15k and could reuse only the ~1k lines of TS sync core. Staying took about 4k lines, roughly 20% of the app. No phone or emulator was attached, so a rewritten UI couldn't have been checked beyond compiling.

| Commit | What |
|---|---|
| `b55d577` | Sync core in Dart (`android/lib/sync/`: hlc, format, crypto, graph, merge). Reproduces every vector in `sync-v2-fixtures/`. |
| `87d6af9` | Drive transport (`drive.dart`); memory and folder transports plus the shared contract in `test/support/`. Checked against the desktop's fake Drive server. |
| `95289ae` | Schema v6 with a backup first (`cognotez.db.pre-v6.bak`). Adds HLC revs, trash, archived, conflict_of, cipher_format, sync_state, purged, sync_names, media, note_media. Media is content-addressed; old ids still resolve through `media.id_map`. New locks are v5 envelopes. PBKDF2 runs natively over a MethodChannel (`MainActivity.kt`). |
| `7086c92` | Engine and device adapter (`engine.dart`, `local.dart`). Desktop scenarios 1–15 and the 50-seed property test are ported. |
| `a6b1520` | `SyncService` (Google sign-in with `drive.file`, DEK in secure storage, desktop's schedule, plus a round when the app goes to background), Settings → Sync, a status icon. v4 Drive sync and `googleapis` removed. Editor saves are now patches, and an open note reloads when sync changes it. |
| `fcbe564` | Trash screen and banner, conflicted-copy chip and banner. Legacy, v4 and conflicted-copy locks re-seal as v5 for their own id on unlock, so they sync. Host screenshots: `SCREENSHOTS_DIR=<dir> flutter test test/screenshots`. |
| `7d93b71` | Interop: `android/test/interop` drives the real desktop engine (`desktop-v5/tests/interop/driver.ts`, bundled with esbuild) through a shared folder. Covers create, rename, concurrent edits giving an identical conflicted copy, trash/purge, and an encrypted remote. Both sides end in identical state. |

- **Checks:** `cd android && flutter test` passes 152 tests with 7 skipped (the screenshot tests, which run only with `SCREENSHOTS_DIR` set); the interop tests run when `node` and `desktop-v5/node_modules` exist.
- **Builds:** never run Gradle on the laptop: it ran out of memory and killed the session. Build on aingthepc-linux with `caf` and `./gradlew` under JDK 17; Flutter there picks Android Studio's Java 25. The app on the user's phone is signed with aingthepc-linux's debug key (SHA-1 `94:76:E4:…:29:E5`), so a plain `assembleRelease` there installs over it with `adb install -r`. This laptop's debug key (`49:39:85:…`) differs. Never uninstall to work around a signature mismatch: it erases the app's data.
- **Google setup:** the Android OAuth client must be in the same Cloud project as the desktop client, because `drive.file` is per project. See `GOOGLE_DRIVE_SYNC.md` → Android.
- **Verified on the phone (2026-11-29):** Google sign-in and Drive sync with the desktop's remote, unencrypted; unlocking a desktop-locked v5 note through the native PBKDF2 channel (after `67acdb9`: the channel's reply is read-only on a device).
- **Not verified on a device:** whether a round started when the app goes to background finishes before Android freezes it, and the editor's behaviour on screen.
- **Known gaps:**
  - `patchNote` reads the row outside the write transaction, a few-millisecond window.
  - Media files are never garbage-collected.
  - `AppSettings` still has dead v4 sync fields.
  - Saving an unlocked locked note runs the KDF once or twice (no key cache, unlike desktop).
  - `sync-progress.test.ts` is not ported.
  - While Android judges unanchored notes (one Drive search and one read per note), the status still reads "Reading the sync location".

## Next
- Try an encrypted remote on the real phone (passphrase join, DEK unwrap).

## Follow-up list (small)
- **Main-process strings are English:** sync/Google error messages, file-dialog filter names, "Untitled" in exports (the app menu is translated now). The conflicted-copy title suffix is written into synced data, so translating it is a protocol decision.
- **Locked note, unsaved text on quit:** the close-tab warning exists, but quitting the app while a re-locked note holds unsaved text still drops it (memory only).
- **Markdown re-import** is not idempotent: importing the same `.md` twice makes two notes.
- **Sync, startup clock corner:** at startup the store receives only the greatest rev; this device's own far-future revs from a past wrong clock are received at the first round.
- **Untested here:** the macOS and Windows release jobs, notarization, `quitAndInstall`, and Drive 429/5xx/storage-full in the real app (unit-tested only).
- **Meta line:** with many tags the stats can start a new row with a stray "·"; at es 1100 px the pin/trash icons wrap.
- **Trash view:** a locked note that is still unlocked in memory shows its body in Trash while its row says "Locked".
- **Import summary** after a v4 import doesn't show the tag count.
- **Live preview gaps:** tables/HTML nested in a list or quote stay as source; a revealed table shows plain source; reference links `[text][ref]` don't open; a Setext underline leaves an empty line; wrapped list items have no hanging indent; an image's first load in a session can shift layout once.
- **Research rebinding test** dials a real public IP for up to 700 ms (TEST-NET ranges are blocked by the guard, by design).
