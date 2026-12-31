# Read!

A local-first, read-it-later desktop app for Windows, built with Rust and WebView2. Save articles, read them distraction-free, follow RSS/Atom feeds and chat with your library. Everything is stored locally in SQLite, no account or cloud sync required.

One program file of about 37 MB. In the tray it uses about 5 MB of memory, because the browser engine starts only when the window is first opened.

## Features

### Read-it-later library

- Save any article by URL. The full text is extracted (Mozilla Readability), sanitized and stored locally, with code highlighting.
- Organize articles into categories, mark read/unread, favorite, archive or delete.
- Filter by All / Unread / Favorites / Archive, or search by title, author and content.
- Right-click an article card for quick actions.

### Distraction-free reader

- Adjustable font, font size and background.
- Highlight text in 4 colors and attach notes.
- Find in article, estimated reading time and a progress bar.
- External links open in an in-app browser window.

### RSS / Atom feeds

- Subscribe, rename, bulk-delete, and import/export subscriptions via OPML.
- Background scanning on a configurable interval, with one notification per scan that finds something new.
- Feeds that stop responding are flagged.
- Unread counts, "Mark all as read" and an "All Entries" view across every feed.
- Entries open as the real web page inside the app, and can be saved to the library.
- Limits for entries per feed, age and total number.

### Chat

- Ask about one article or the whole library, with OpenCode, Gemini or OpenRouter.
- Optional search by meaning. Its model (about 90 MB) is downloaded from the chat settings and runs on your PC.

### Settings & data

- Light/dark theme, start with Windows, minimize/close to tray.
- Rolling local backups (the last 5), manual backup, and import/export of settings.
- Analytics: reading streaks, time spent, statistics per category.

## Requirements

- Windows 10 or 11 with the [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2) (part of Windows 11).
- To build: [Rust](https://rustup.rs) (MSVC toolchain) and [Node.js](https://nodejs.org) 22.12 or newer.

## Build and run

```
cd ui
npm ci
npm run build
cd ..
cargo build --release
target\release\read.exe
```

The pages in `ui\` become part of the program, so build them first, and again after a change there.

With "Start Minimized to Tray" on, the app starts in the tray. Click its icon, or start the app a second time, to open the window.

## Where your data is

In `data\`: in the project folder when run from there, otherwise beside the program. `--data <folder>` uses another folder.

API keys are encrypted with `data\keys.key`, a normal file, so nothing depends on your Windows account. Keep it together with `data\read.db` when you move to another PC. If it is missing, the app does not silently make a new one while encrypted keys exist. Anyone who has both files can read the keys, so do not share the folder.

The WebView2 engine ties its cookies to the Windows account, and that cannot be turned off. On another PC, sign in to web sites again.

## Coming from the Electron version

Versions before the Rust rewrite kept their data in `%APPDATA%\read-app`. Close both apps, then:

```
target\release\read.exe --import-from-electron     everything
target\release\read.exe --import-sites             only cookies and site data again
```

The old files are only read, and an existing library is not overwritten. API keys can only be copied on the Windows account that saved them. "Start with Windows" is off after the import.

## Development

```
cargo test --workspace
cd ui && npm run typecheck
```

- `logic\`: articles, feeds, settings and chat tools, without windows.
- `src\`: windows, tray, network, search model.
- `ui\`: the pages (React 19, TypeScript, Tailwind CSS).
