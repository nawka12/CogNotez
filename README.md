# <img src="desktop/assets/icon.svg" alt="CogNotez Logo" width="48" height="48"> CogNotez

![Version](https://img.shields.io/badge/version-5.0.0-blue.svg)
![License](https://img.shields.io/badge/license-MIT-green.svg)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS-lightgrey.svg)
![Electron](https://img.shields.io/badge/Electron-44-9feaf9.svg)

An offline-first, privacy-focused Markdown note app with an AI Companion that can run on your own machine.

**[Download](https://github.com/nawka12/CogNotez/releases/latest)** | **[Report an issue](https://github.com/nawka12/CogNotez/issues)**

## Quick start

1. Download the latest release: AppImage (Linux), installer (Windows) or dmg (macOS).
2. Open CogNotez and press `Ctrl+N` (`⌘N` on macOS) for a new note. `Ctrl+K` opens the command palette; `F1` lists every shortcut.
3. For AI features, pick a provider in Settings → AI: [Ollama](https://ollama.com) or another local server, OpenRouter, or your Claude subscription.

**Coming from CogNotez 4?** Just update. On first launch CogNotez 5 brings your notes, tags, media, locked notes, AI conversations and settings, templates, theme and language over by itself. Your CogNotez 4 data is only read, never changed. Sync needs a new setup (see [Google Drive sync](GOOGLE_DRIVE_SYNC.md)).

## Features

**Writing**
- Live-preview Markdown editor: formatting renders as you type; images, video, audio, tables and checkboxes show inline.
- Tabs (middle-click closes, drag to reorder), find and replace, spellcheck with suggestions on right-click.
- Insert images, video and audio by pasting, dropping, or from a file.
- Templates (built-in and your own), adjustable note width and font size.

**Organizing**
- Nested tags (`work/meetings`); right-click a tag to rename or delete it everywhere. Pinned, Untagged and Trash views.
- Full-text search in the command palette.
- Locked notes: encrypted with a password, locked again when the screen locks.

**AI Companion**
- Chat about the current note, summaries, key points, tag suggestions.
- Rewrite, fix spelling and grammar, translate and continue writing, reviewed inline before anything changes.
- Research mode with optional SearXNG web search.
- Providers: Ollama, LM Studio, llama.cpp, OpenRouter, any OpenAI-compatible server, or Claude (your subscription, through the Claude Code CLI).

**Sync and data**
- Sync to Google Drive or to any folder (Syncthing, Dropbox, Nextcloud…), with optional end-to-end encryption and a clear view of conflicts.
- Closing the app finishes a pending sync first.
- Export to Markdown, plain text or PDF; import Markdown files; automatic backups with one-click restore.
- Five languages: English, Español, Bahasa Indonesia, 日本語, Basa Jawa. Updates install from inside the app.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| New note | `Ctrl+N` |
| Command palette / search | `Ctrl+K` |
| AI Companion | `Ctrl+J` |
| AI actions on the selection | `Ctrl+Shift+E` |
| Switch AI model | `Ctrl+Shift+M` |
| Find / Replace | `Ctrl+F` / `Ctrl+H` (`⌘⌥F` on macOS) |
| Import Markdown files | `Ctrl+O` |
| Settings | `Ctrl+,` |
| All shortcuts | `F1` |

On macOS use `⌘` for `Ctrl`.

## Development

The desktop app lives in [`desktop-v5/`](desktop-v5) (Electron 44, Svelte 5, TypeScript, CodeMirror 6, SQLite via `node:sqlite`).

```bash
cd desktop-v5
npm install
npm run dev          # run with hot reload
npm run lint && npm run typecheck && npm test && npm run build
npm run dist -- --publish never   # local installers in dist/
```

Development data lives in `~/.config/cognotez-v5` (CogNotez 4 used `~/.config/cognotez`). End-to-end scripts are in `desktop-v5/tests/e2e/`.

| Folder | What |
|---|---|
| `desktop-v5/` | CogNotez 5 desktop app |
| `desktop/` | CogNotez 4 (legacy, read by the v5 importer) |
| `android/` | Android app (Flutter); not on Sync v2 yet |
| `docs/v5/` | Status, [Sync v2 spec](docs/v5/sync-v2.md), [releasing](docs/v5/RELEASING.md) |

> **Android:** the Android app still uses CogNotez 4's sync format, so it doesn't sync with CogNotez 5 until it is ported to Sync v2.

## License

MIT, see [LICENSE](LICENSE).
