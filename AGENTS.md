# AGENTS.md

Operating manual for coding agents — and the humans reviewing them — working in this
repository. Read it once in full; consult the [Module map](#module-map) and
[Definition of done](#definition-of-done) on every change.

## Contents

1. [Product summary](#product-summary)
2. [Quick start](#quick-start)
3. [Architecture](#architecture)
4. [Module map](#module-map)
5. [Development workflow](#development-workflow)
6. [Invariants](#invariants)
7. [Testing](#testing)
8. [Code style](#code-style)
9. [Commits and pull requests](#commits-and-pull-requests)
10. [Reference](#reference)

## Product summary

**Git Graph Studio** is a standalone desktop application (Tauri 2 + TypeScript + Rust) that
hosts the `git-graph-rs` engine in a VS Code-class workbench: a File Explorer with git status
decoration, Source Control, a tabbed Editor Suite with split groups, an Integrated Terminal,
the Git Graph view, a VSIX Extension Platform, and a CAN Trace Analyzer.

| Document | Role |
| -------- | ---- |
| `README.md` | What ships: features, repository layout, build instructions |
| `docs/ggs-development-plan.md` | The authoritative plan. §3 *Architecture principles* binds every change; §5 lists milestones; §9 defines the quality bar |
| `AGENTS.md` (this file) | How to change the code without breaking its structure |

When this file and the plan disagree, the plan wins; fix this file in the same change.

## Quick start

Prerequisites: Rust 1.94+ (`rust-version` in `src-tauri/Cargo.toml`; the floor is
big-code-analysis, module 17's metrics engine), Node.js 20+, and a
`git` executable on `PATH`.

```sh
# The app — self-contained: no submodule, no plugin source; every extension package a
# build carries is fetched from the marketplace (Open VSX) by prepare.mjs
npm install
npx tauri dev            # run with the real backend (the only mode that catches packaged regressions)
```

Everyday commands, from the repository root:

| Command | Purpose |
| ------- | ------- |
| `npm run typecheck` | `tsc --noEmit` — must pass before a change is considered done |
| `npm test` | vitest (jsdom, scripted Tauri backend); runs `scripts/check-seams.mjs` as global setup |
| `npx vitest run tests/<module>.test.ts` | One module's suite |
| `scripts\test-studio.bat` (Windows) / `bash scripts/test-studio.sh` (Linux/macOS) | The CI mirror — every check studio.yml's test jobs run on this platform, `GGS_PERF_FILES=20000` included, so a green local run is a green CI run (the bat also cross-clippies the pure-Rust crates for `x86_64-unknown-linux-gnu` — the `#[cfg(windows)]` classes a Windows machine cannot see otherwise — and `--linux` adds the full Linux backend suite in the floor container; the residual is a `cfg(target_os = "macos")`-only path) |
| `cargo test --workspace --all-features` (in `src-tauri/`) | Backend unit and integration tests across every crate — needs `node scripts/prepare.mjs --icons-only` run once first (`generate_context!()` embeds the icons it derives into `target/studio/icons/`, and the pass stages the sidecar copies tauri-build verifies; Linux/macOS add `--exclude ggs-bash`) |
| `cargo clippy --all-targets --all-features -- -D warnings` (in `src-tauri/`) | Backend lint, warnings are errors in CI |
| `npx tauri build` | Installers into `target/studio/cargo/release/bundle/` |
| `npm run dev:vite` | Frontend only, against the scripted fake backend; open `dev/dev-harness.html` |
| `node scripts/measure.mjs --repo .` | Size and performance measurement (this repository as the probe repo) — recorded to `target/studio/metrics.json` (no budgets; see principle 6) |

All generated output — the Vite public dir and dist, the Cargo target, installers, coverage,
`metrics.json` — lands under `target/studio/` (gitignored). Nothing generated is ever written
into the source tree.

## Architecture

The app process plus one extension-host process per installed package, joined by Tauri IPC:

```text
┌──────────────────────── Frontend (src/, TypeScript, no framework) ────────────────────────┐
│ workbench.ts composes the shell; every view is hand-written DOM over the ui.ts kit;        │
│ every action is a command in commands.ts; every backend call is a Tauri `invoke`.         │
└──────────────────────────────────────────┬────────────────────────────────────────────────┘
                                           │ invoke / Channel / events
┌──────────────────────────────────────────┴────────────────────────────────────────────────┐
│ Backend (src-tauri/, Rust): one cmd_*.rs per domain, exposing #[tauri::command]s.         │
│ The app's own git reads and writes run the git CLI (git.rs); generic plugin surfaces       │
│ (ext_*, ext_process) list and speak to whatever is installed — naming no plugin.           │
└──────────────────────────────────────────┬────────────────────────────────────────────────┘
                                           │ the extension platform (ext_process, ggs:// pages)
┌──────────────────────────────────────────┴────────────────────────────────────────────────┐
│ The extension (git-graph-rs, in its own repository — its studio/ packer ships the         │
│ the store-format .vsix — pages (ggs://) and the engine .node, loaded natively by the      │
│ real-Node extension host (nodeHost.ts) — no executable inside. The app tree carries no    │
│ plugin code; the app binary never links the engine and names no plugin.                   │
└───────────────────────────────────────────────────────────────────────────────────────────┘
```

The principles below are the plan's §3, condensed. They apply to every change.

1. **Pure-Rust backend.** No C bindings beyond the one sanctioned exception (plan §3.1):
   tree-sitter grammars compiled by cargo's `cc`, each behind a `grammar-*` feature;
   syntect runs on `default-fancy`, git access is gix.
2. **The app works without any plugin.** Its own git reads (status, file-at-revision, file
   history, submodules) and writes (stage, commit, fetch, push, …) run the `git` CLI, and
   only through `src-tauri/crates/ggs-git/src/runner.rs`. A plugin that declares a process backend is a warm
   sibling reached over the one wire protocol, `ggs-ext/1` — the Git Graph view's engine
   backend speaks; the app binary never links
   `git-graph-core` and names no plugin id anywhere under `src/`.
3. **No frontend framework.** Hand-written DOM via `el()`; new views are built from the
   `ui.ts` primitives (quick input, context menu, notifications, codicons).
4. **Heavy work runs in the backend and streams.** Search, indexing, folder compare and hex
   diff push batches through `tauri::ipc::Channel`; the first batch reaches the UI within
   200 ms; every long task is cancellable.
5. **Three artefacts per feature.** A `#[tauri::command]` with a Rust test (scratch
   repository via `src-tauri/src/test_git_helpers.rs`), a vitest over the `tauriMock` recording, and a
   `dev/dev-harness.html` scenario for behaviour jsdom cannot express.
6. **Sizes are measured, not gated.** Artefact sizes and probe timings are recorded to
   `target/studio/metrics.json`. The size budgets and their CI gate were removed on
   2026-09-15 at the owner's request ("stop gating sizes"); backend performance budgets remain
   enforced by `src-tauri/tests/it/perf.rs`.
7. **The engine is consumed through exactly two seams**, both build-enforced — see
   [Invariants](#invariants).

## Module map

The product is developed, reviewed and tested **module by module**. Every source file belongs
to exactly one module. When you add a file, place it in its module and update this map in the
same change; when you add a module, give it a product-grade name (what a datasheet or the
Extensions view would call it), a mission line, and a test file.

| # | Module | Mission |
| - | ------ | ------- |
| 1 | Workbench Shell | The application frame and first-paint boot |
| 2 | Command System | Commands, keybindings, settings, language, theme quality |
| 3 | File Explorer | The workspace tree and its filesystem services |
| 4 | Quick Open | Fuzzy file go-to |
| 5 | Workspace Search | Text search & replace, symbol navigation |
| 6 | Editor Suite | Text editing, completion, find, decorations |
| 7 | Large-File Viewers | Million-line and binary viewing |
| 8 | Compare & Merge | Folder sync, three-way merge, diffs |
| 9 | Source Control | Stage / commit / history / git commands |
| 10 | Git Graph Engine | The graph view and the engine seam |
| 11 | Integrated Terminal | Shells inside the panel |
| 12 | Extension Platform | VSIX installs and the extension host |
| 13 | CAN Trace Analyzer | CANoe-style `.blf` / `.asc` analysis and the CAN database (`.dbc`) browser |
| 14 | Performance Lab | Measurement, metrics, the perf gate and the module self-tests |
| 15 | Build & Release Pipeline | Asset preparation, packaging, installers, CI |
| 16 | Symbol MCP Server | The `ggs --mcp` AI bridge over the symbol index |
| 17 | Code Analysis | tree-sitter parsing and the five analysis tools |
| 18 | GGS Bash | The Windows-only bundled bash-like shell and the Terminal Shell setting |
| 19 | Remote Access | The tray daemon, the Hub relay and the browser workbench (ggs-remote) |
| 20 | Data Table | CSV/TSV table browsing, sorting and multi-column plotting |
| 21 | Memory Dump Viewer | Windows minidump browsing, embedded-file carving and module extraction |
| 22 | ELF Inspector | ELF32/64 images: summary, segments, sections and the symbol table |
| 23 | Device Tree | Device tree source and blob: the node tree over one parse |

### 1. Workbench Shell

The application frame: custom title bar (menus, command center, window controls), activity
bar, side bar, editor area host, bottom panel and status bar, plus the boot splash that
guarantees the window is never a blank dark rectangle.

- Frontend: `src/main.ts` (boot entry), `src/workbench/workbench.ts` (the Workbench class
  shell — fields, constructor, quick open, the editor/extension command surfaces, the
  context-symbol cluster and the keyboard handlers; every layout/menu/boot/lifecycle method
  is declared here and lives in its concern file), `src/workbench/layout.ts` (activity bar,
  sidebar/sash, extension views — and the webview views' two homes: **Open in New Tab**
  (2026-12-01, the owner's direction) is the title-bar button every webview view carries
  whose page this frontend hosts; it moves the view's ONE page from its side bar section into
  an editor tab the way VS Code's "Move View → Editor" does — the mount is re-made, never
  re-parented (a moved iframe reloads its document): the section's mount is released, the
  tab's own mount paints the record's retained html, and the visible note sent again resolves
  the provider afresh; the section says where the page went, closing the tab moves it back,
  the button is the toggle ("Move to Side Bar" while the tab hosts the page), the view's
  `view/title` actions keep working off the section header, and the extension's
  `webviewView.visible` follows whichever of the two is showing (`syncExtViewVisibility`: the
  side bar view's sections plus the editor tab that is the one its group shows,
  `EditorArea.isTabShowing`). A section rebuild moves nothing; a view whose extension
  deactivated (its page is gone) or that left the manifests goes home by closing its tab. A
  remote copy, which hosts no page of its own, carries no button, and an extension
  contributing its own tab opener to the title — Kimi Code's `kimi.openInTab` — keeps that
  button alone), `src/workbench/menus.ts`, `src/workbench/boot.ts` (first
  paint, command registration, the wiring pass incl. the window-level drag-drop routing),
  `src/workbench/lifecycle.ts` (folder open/close, snapshots, fs-change refreshes; the menus' folder opens — Open Folder, Open Recent — win a NEW window once the current one shows something, `openElsewhere`, the drop's rule; an empty window or a mirror viewer driving keeps it in place; the deferred services' start rides the painted frame on a visible page and the microtask queue on a hidden one — a hidden page's rAF is suspended, and a start that waited for it would leave the watcher uninstalled and the status bar's dot gray forever),
  `src/workbench/index.ts` (the facade that Object.assigns the concerns onto the prototype —
  import the directory, not the file),
  `src/workbench/titlebar.ts`, `src/workbench/statusbar.ts` (the status bar's items include
  the file watcher's dot — green while every open root's watch answers, red once one is
  refused or degraded, the state where only the Refresh actions keep the views current),
  `src/workbench/panel.ts` (panel chrome; its Output view is
  the Git channel), `src/platform/ui/` (shared DOM kit: dom, busy, codicon, notify, progress,
  contextMenu, quickInput, globalContextMenu under one facade — codicons, notifications,
  context menus, quick input, and the app-wide fallback context menu (Copy/Paste/Select
  All over every unclaimed surface — selectable text is copyable on every page, popups
  included; the terminal's renderer-kept selection registers a selection source)), `src/platform/ipc/` (the typed IPC seam: one file per backend domain —
  `core.ts` is the only door to `@tauri-apps/api`, the domain files' function signatures
  are the contract `tests/ipcContract.test.ts` and `scripts/check-ipc.mjs` hold against
  the backend's registration; the shared result shapes — StatusMap, FileContents,
  WsSymbol, ExtInfo, CanLogStats... — live there once), `src/platform/fileIcons.ts` / `src/platform/extAssets.ts` (the file-icon mapping and
  extension-asset data URLs every view decorates with), `src/platform/lazy.ts` (async-chunk
  loaders), `src/platform/highlight.ts` + `highlight.css` (the panels' shared line
  highlighter — the references rows, the relation declaration card, the Definition page's
  body and the Context Window's code color their lines through its tokenizer, the
  searched name riding the emphasis class; 2026-11-21, the owner's direction: the
  definition code must be colored too — the definition page and the context window
  joined, each line one colored span and the newline as text, so the pane's text content
  stays the code verbatim), `src/platform/coalesce.ts` (single-flight coalescing for refresh-shaped work —
  the SCM and Explorer refreshes: one run in flight, one queued), `src/platform/windowDrag.ts`
  (the native window move's gate: a title-bar mousedown plus each `tauri://move` mark the
  drag, a 250 ms quiet decay ends it, and the workbench's scheduled refreshes defer for as
  long as the mark lives — git processes never start against the OS's move loop),
  `src/platform/state.ts`
  (localStorage persistence; its recents are the taskbar jump list's — `syncJumpList`
  rides every remember/forget/clear), `src/workbench/shell.css`, `src/workbench/appUpdate.ts` +
  `src/platform/ipc/update.ts` (the app's own update flow, module 12's GitHub channel and
  mirror setting reused: Help → Check for App Updates, the `help.checkForUpdates` command)
- Backend: `src-tauri/src/lib.rs` / `main.rs` (crate inventory and app entry),
  `src-tauri/src/app_update.rs` (the app update's backend: the repository's newest
  release as an offer, this platform's installer picked off Tauri's own bundle
  spellings, the streaming download through the marketplace engine's ceilings, then
  launched (Windows exits so it can replace the running exe; a dev run keeps running) or
  mounted/revealed — macOS and Linux keep their manual step),
  `src-tauri/src/cmd_app.rs` (the app-instance domain: File → New Window's
  `app_new_instance` spawns a sibling process — the multi-open entry every platform
  shares, optionally carrying a folder (`open -n <bundle> --args <path>` on a packaged
  macOS run, plain argv elsewhere), blank by default since 2026-11-18 (the
  argumentless spawn carries `--new-window`, whose window skips the remembered-folder
  restore — the Windows taskbar jump list's and the Dock menu's New Window ride the
  same spawn), the handoff a Finder "Open With" makes of an
  occupied window; a packaged macOS run reaches Launch Services through
  `open -n <bundle>`, since activating a bundled app's icon only focuses the running
  instance. On macOS the Dock icon's right-click menu offers the same:
  `dock_menu` injects `applicationDockMenu:` into tao's application-delegate class at
  boot, additively via `class_addMethod`, the item's label following the persisted
  display language. The Finder "Open With" handoff itself is lib.rs's run loop routing
  `RunEvent::Opened` (`handle_opened`): one that beats the frontend's `boot_context`
  seeds the launch context exactly like a `ggs <path>` argv launch; one that arrives
  later crosses as the `studio://open-paths` event, which workbench.ts routes — a
  folder takes over an empty window and wins a new instance otherwise, a file opens
  like a drop), `src-tauri/src/window.rs` (the main window's platform chrome: devtools,
  boot stamps, the asset-revalidation hook, WebKitGTK's DMABUF compat — and, since
  2026-10-27, the **webview liveness watcher**, the fix for the long-running gray
  window that could not be closed: the WebView2 renderer dies (memory exhaustion in
  long sessions) and wry 0.57 never subscribes `ProcessFailed`, so nothing notices;
  and Tauri hands the whole close to the page (`prevent_close` the moment a
  `tauri://close-requested` listener exists, the JS wrapper performs the destroy), so
  a dead page's X button is inert forever. The watcher's sweep thread evals a probe
  into the main window every 20 s — the page answers via `webview_beat` (main.ts's
  `__ggsAliveProbe` hook, with Tauri's injected IPC bridge as the fallback any page
  answers through) — and two consecutive silent probes (~40–80 s) reload the window,
  the only recovery a crashed renderer allows (§17's never-reload invariant covers
  show/hide; a page that answers nothing has no state left to keep); devtools paused
  on a breakpoint and hidden macOS windows (App Nap) are never judged, and five
  reloads without a single beat stand the sweep down. The close watchdog keys off the
  run loop's `CloseRequested`: boot.ts's handler acks first thing via
  `window_close_ack` (before any await), and an unacked request — 4 s — means the page
  cannot run the handler at all, so Rust performs the close itself: hidden when
  remote sessions still ride the instance, destroyed otherwise. Verified live by
  killing the renderer child of a dev run: the sweep reloaded the page back, and a
  WM_CLOSE against the dead page destroyed the window and exited cleanly)

### 2. Command System

Every action is a command with id, title, keybinding and enablement; the palette, the menus
and the keyboard all resolve through one registry. Settings, keybindings and display
language are user data under `~/.ggs/`; theme and UI quality are enforced, not hoped for.

- Frontend: `src/platform/commands.ts` (registry), `src/platform/keybindings.ts`, `src/platform/settings.ts` (setting
  registry `SETTING_DEFS`), `src/workbench/settingsPanel.ts` (generated Settings dialog — near-fullscreen, flat and
  compact since 2026-10-16: every modified row carries a reset-to-default button, a badge-counted Modified
  pseudo-category collects them, the search box names its result count, and the enum schemas' i18n-key labels
  translate through `t()`),
  `src/platform/i18n.ts` (`t(key)`, en / zh-cn; the string tables live in `src/platform/i18n/{en,zh-cn}.ts`, the
  English table the key set is typed against; and `trText`, the English-text display table
  every rendering primitive localizes through — menus' labels (contextMenu), notification
  bodies and buttons (notify, the centre replay in statusbar), quick input's
  titles/placeholders/validate errors/pick-row descriptions, `actionButton` tooltips, editor
  tab labels, and the diff side headers' label word — so a view may pass its English literal
  and the zh-cn session still shows Chinese; the table lives beside the command-title pairs
  in `zhCnText`, extended by `registerZhCnText` for extension manifests), `src/themeMetrics.ts` (WCAG contrast per theme),
  `src/uiMetrics.ts` (layout invariants)
- Backend: `src-tauri/src/cmd_assoc.rs` (the File Associations setting: OS-level
  "open with" registration per platform — HKCU ProgIds + RegisteredApplications on
  Windows, desktop entry / MIME package / `mimeapps.list` on Linux, bundle-declared on
  macOS: the file types from `bundle.fileAssociations`, mirrored — plus `public.folder`,
  the Finder folder right-click's "Open With → Git Graph Studio" entry — in
  `src-tauri/Info.plist`, which the bundler merges after the generated keys and whose
  `CFBundleDocumentTypes` therefore replaces theirs (the module's tests fail the build
  when the two drift apart); the Explorer context-menu entry `context_menu_apply` — the
  "Open with Git Graph Studio" static shell verb under `*` / `Directory` /
  `Directory\Background` / `Drive`, re-applied at every boot, removed by the NSIS
  uninstall hooks; the `ggs` launcher's PATH entry `user_path_apply` — the install
  directory appended to HKCU\Environment\Path at every boot, idempotently and without
  length limits: the NSIS hooks no longer write PATH, whose string-limited read once
  mistook a long user PATH for an empty one and wiped it, 2026-09-23; and, since
  2026-11-18, the **taskbar jump list** `jump_list_apply` (Windows) — the recent
  folders as launch tasks (each opens exactly as a `ggs <folder>` launch) beside a
  blank "New Window" task (`ggs --new-window`), written through
  `ICustomDestinationList` on every recents change (`state.syncJumpList` at boot and
  every folder open/forget/clear; a remote session's invoke is refused — the PC's
  shell is the PC's), the pure `jump_items` builder tested on every platform)
- Assets: `static/theme/*.css` (the colour themes)

### 3. File Explorer

The workspace folder tree — lazy, with git status colouring, inline new/rename inputs, the
full context menu, and external file drops (a drag from the OS over the tree copies into
the folder under the cursor — the row itself, a file row's parent, or the root; elsewhere
the drop keeps opening the files, `workbench.ts` routes Tauri's window-level drag events)
— over filesystem services that also serve the editors — and the workbench's **file
transfers** (the remote's own since 2026-10-15, docs/remote-client-plan.md §11/K16):
upload and download are the BROWSER session's vocabulary and nobody else's.
`src/features/explorer/transfer.ts` is the layer the remote Explorer's context menu and the
remote shell's commands ride — `uploadInto` / `downloadTo` run the remote wire transport
(module 19's chunked `fs_write_chunk` uploads and one-time ticket downloads,
`src/remote/transfer.ts`); a frontend with no `transferWire` hook (the desktop app) has no
transfers at all and the entry points answer empty. The desktop's same-day-retired pair —
native pickers over `fs_import` / `fs_export`, its rows in the PC's menu, the mirrored
viewer's appended device-run rows — is deleted front and back: copying between two folders
of one machine is the system file manager's job, and the commands no longer exist to
refuse. `zip_tree` / `zip_trees` (the remote download's packing — one path, or the
multi-select's several) and `copy_into` (the external drop's
no-clobber copy — not a transfer) stay.

- Frontend: `src/features/explorer/explorer.ts` (the context menu adapts to the remote shell: the
  desktop-only Reveal hides; the transfer rows show on the remote shell alone), `src/features/explorer/transfer.ts` (the wire-only transfer layer, the `TransferSink` progress
  surface the mirror page re-installs), `src/features/explorer/explorer.css` (the tree's own
  styles — the clipboard's cut-dim, the rows' hover/focus states)
- Backend: `src-tauri/src/cmd_fs.rs` (tree, file contents of the working tree / index / any
  revision, new-rename-delete, the external-drop copy-in `copy_into` — a dragged entry
  never clobbers what exists: it lands beside it as a " (copy)" sibling; the shared
  `zip_tree` the remote download path packs through; the confined chunked upload writes),
  `src-tauri/src/watcher.rs` (one recursive `notify` watch,
  debounced `FsChange` batches — external changes appear by themselves; a `.git/index`
  rewrite rides as the batch's own `gitIndexChanged` flag, the completing write of every
  staged-state change whose worktree need not move (a stash apply's final correction,
  `stash push --staged`, a terminal `git add` / `git reset`), so the git-derived views
  re-check although no path they list changed; each watch also
  carries a live status cell, and a refused install is recorded, so `fs_watcher_status` and
  the `studio://watcher-status` pushes can show the status bar's dot where the automatic
  refreshes do not exist or have stopped; and since 2026-11-18 the install self-heals
  (2026-11-18, the owner's report: auto-refresh turns gray after a while — the install is fire-once,
  so the hiccup that lost it — a first-paint invoke swallowed on a busy page, a drain
  racing a folder switch — left the dot gray for the rest of the session): the status
  query re-arms an open root whose report says starting while nothing is pending in
  `deferred` and no install is in flight (the `Watchers` install claim folds racing
  starters into one watch), and the frontend's `noteWatcherStatus` re-invokes
  `post_first_paint` on a 1 s→16 s backoff while a starting report stands, so a lost
  install converges back to green without a folder switch)
- Tests: `tests/explorer.test.ts` (the tree, the menus, the drops, the transfer rows'
  environments), `tests/transfer.test.ts` (the wire half over the tauriMock recording —
  the picker-to-upload flow, the no-wire desktop's empty answers), `ggs-fs`'s copy tests
  (the no-clobber engine the drop copy rides), the dev harness's real-IPC transfer check
  (`?full=1`, the Channel's events over the real bridge)

### 4. Quick Open

VS Code's anythingQuickAccess model: the walked file list pre-lowered once, queries scanned
in event-loop-yielding chunks. A single-folder window never pulls the list into the page
(2026-10-22, the memory pass): the backend scores it over its cached walk — shared as one
`Arc` list, never copied per keystroke — and only a multi-root workspace, or a backend that
fails to answer, loads the pre-lowered entries the TS scan runs over.

- Frontend: `src/features/quickOpen/filePicker.ts`, `src/features/quickOpen/fuzzy.ts` (the fuzzyScorer port)
- Backend: the `ggs-index` crate's `fuzzy` module (server-side scoring — a keystroke ships
  rows, not the tree) behind the `src-tauri/src/cmd_fuzzy.rs` command adapters

### 5. Workspace Search

Workspace-wide search & replace with streaming results, and symbol
navigation (Go-to-Definition, Find References, Call Tree, Quick Open's `@` / `#` symbol
modes, the Context Window, the Symbol Window sidebar page, the Relation panel page, the
declaration ↔ definition switch)
over the persistent workspace symbol index: interned names,
per-file fingerprints and per-name occurrence lists in the analyzed folder's own hidden
analysis database (2026-11-21, the owner's direction: add a hidden code-analysis folder
inside the project — the program may delete it, it never enters the git index, and the same
files regenerate — the project-local symbol database beside the code it describes): the
nine `project.ggs_*` volumes (2026-11-23: the store's own payload, the symbol table, the
three signature volumes, the parse-order map and the paged name indexes — the earlier
`symbols.bin` / `ggs.db` / `ggs.tix` triad is removed, and a save deletes any legacy files
an older version left behind) under `<root>/.ggs/analysis/<hash>/`, hidden in Explorer (the `.git` attribute
treatment), excluded from the git index through `.git/info/exclude` (ascend to the
repository, worktree `commondir` honoured) and from every walk (`SKIPPED_DIRS`) and the
Explorer tree (`EXCLUDED`); a read-only folder falls back to `~/.ggs/index/<hash>/`, whose
older copies still resume. The Rebuild command is the delete-and-regenerate surface: it
wipes the store first, and the fresh build writes the same bytes whole.
file-by-file by the watcher. **Nothing is indexed on open** (2026-10-22, the owner's
direction: opening a big project drives memory use extremely high — do not analyze the
project on open; start analyzing only when a feature needs it, and release the memory once
done): the first symbol query resumes (or builds) the index, and it leaves
memory once idle — module 17's Code Analysis index follows the same lifetime.

- Frontend: `src/features/search/searchView.ts`, `src/features/search/searchView.css` (the
  results' focus and the per-row replace styles), `src/features/search/callTree.ts`, `src/features/search/contextView.ts` (the Context
  Window panel page - the definition of the symbol under the cursor; 2026-11-23, the
  live view beside the definition page: the fed fragment paints
  first and the whole declaring file replaces it — the symbol's span marked, the
  declaration scrolled to, files past the 1 MiB+1 ceiling keeping the fragment —
  and the body's one click relocates onto the clicked word's definition),
  `src/features/search/symbolDbView.ts` (the Symbol Database page - the index as a collapsible
  folder / file / symbol tree with reference counts, filter and rebuild, with a
  Folders/Categories toggle over the same cached data — the category arm groups by kind
  with counts and the filter works across both arms; 2026-11-20),
  `src/features/search/symbolWindowView.ts` + `symbolWindow.css` (the Symbol Window sidebar
  page — the outline pane: the active file's imports and its index outline
  as icon rows with the container prefix, click jumping through `onOpen`, the filter box,
  and the cursor's enclosing-symbol row highlighted from the cached [line, end_line] spans —
  a same-file cursor move only swaps the highlight class, never re-queries, and a highlight
  CHANGE scrolls the row into view (hidden page never scrolls); the include rows jump to
  their own line since 2026-11-20, the line riding `symbol_file_outline`'s
  `FileOutlineImport`; member rows indent one level per container chain (a nested class's
  members read two deep); the Current-function section lists the covering symbol's
  parameters and locals from `symbol_locals` over the host-provided live buffer
  (`provideText`, wired beside the setFile feed), refetched only when the covering
  symbol's identity changes; reload rides the showView hook, the active-tab change and the
  scheduled refresh; `workbench.showSymbolWindow`, Alt+L;
  since 2026-11-20 the lower half — under a draggable sash, collapsible from its own head —
  is the relation graph (`relationGraph.ts`), rooted on the covering symbol over the
  host-provided repo (`provideRepo`, the editor's absolute path relativized before it
  reaches the index), re-rooted on every covering-symbol identity change unless pinned or
  collapsed; the hover card's relations jump rides `openGraphRoot`, which pins the graph
  on the hovered symbol and opens the section; 2026-11-23, the outline is a collapsible
  tree (the owner's direction: the windows must read as one
  coherent set): the container rows carry their own +/− twisties folding their
  members in place (`outlineRows`, pure and exported — structural depth kept, the filter
  keeping a row when it or any descendant matches), Expand All / Collapse All /
  Expand Special (the asked number of tree levels) answer the tree commands, reachable
  from the palette too (`symbols.outlineExpandAll` / `…CollapseAll` / `…ExpandSpecial` /
  `…Sort`), and the sort cycles three states — By Line (the tree,
  the only state that folds, with the "Items can only be collapsed when sorted by
  line." note answering elsewhere), By Name and By Type as the flat lists — cycled from the
  head's button (persisted); the fold state starts over on a file switch; 2026-11-20),
  `src/features/search/relationGraph.ts` + `relationGraph.css` (the relation graph — the
  Symbol Window's lower half, drawn on the view's **own SVG board** reading as the reference
  relation window (2026-11-23, the owner's direction: calls carry their line numbers on
  the graph): the cards joined by **orthogonal trunk links** in the connection red —
  out of the parent card's facing face, to the mid-band bus every sibling edge shares,
  into each child's facing face, the V-shaped arrowhead landing on the referenced side
  (the kind's own direction); a **multi-site edge carries its numbered rows** ("1. line
  113", the reference ShowGraphDetails — the card grows downward under a separator, one row per
  kept site line, a row's click jumping to that site, a "+N" tail when the count outran
  the backend's 16-line cap; a single-site edge stays a clean card, and its ×N label —
  or the cross edge's — speaks the count instead). The board replaced the bezier
  mind-map drawing that came out of the 2026-11-21 direction (drop @antv/g6, rewrite
  after worktile/plait's code); the layout keeps that direction's shape: a **mind map,
  re-planned on every draw** over the visible tree, TOP-DOWN (2026-11-21, the owner's
  direction: the relation graph runs top to bottom) — the root's card at the top, every
  depth its own row, the children of one card packing side by side by their subtree
  widths, a card centered between its outermost children, the links dropping from the
  card's bottom face to the child's top face — and the cards **glide** to their new spots
  when a ring's expansion or collapse re-plans the drawing (2026-11-21, the owner's
  direction: mind-map curve links, and the nodes move by themselves; it replaces the
  stable-slot tree, whose fixed slots crossed and overlapped), a short rAF tween moving
  each displaced card while the links redraw from the moving ends every frame
  (`whenSettled` resolves once any glide has landed). The cards speak the relation
  window's own vocabulary (2026-11-20, the owner's direction: the panels'
  operation logic one convention across the symbol views): one plain click on a card —
  or an Outline row, or a numbered site row — shows the jump in the Definition page
  (2026-11-23, the owner's direction: a relation click shows the jump in the Definition
  page, the code page never jumps, the Definition page's right-click syncs to the code
  page — `onShowDefinition` carries the subject, 0-based, and the host's
  wiring pins the page, shows it and feeds it, so the activation's cursor-follow never
  clobbers the symbol the click named; the code page stays where it stands) and the
  double click and the card menu's "Open the definition" are the editor's jump
  (`onOpen`); the ring's +/− expander is its own small circle
  at the branch point (the tree row's box), whose click alone drills and collapses,
  instantly — the deferred whole-card merge is gone; the right-click menu drills
  (expand/collapse), re-roots or opens; resting floats the declaration card (its file
  read resolving through `resolvePath`, the host-joined absolute spelling), its lines
  colored by the shared tokenizer. Cards size to their labels, carry the ⋯ a cut-short ring
  appends, the root the accent, and an aggregating edge its ×N label (the numbered rows
  standing it down where they speak the count; the kind colours went with the reference
  redrawing — one connection red — palette literals, the SVG reads attributes, not CSS
  variables); a symbol already drawn gains the cross edge instead of a second card (kept
  while both ends stand drawn), a ring naming only drawn symbols leaves the node a leaf,
  and the 3-depth cap answers the ⋯ instead of a request; `pinRoot` seeds an explicit
  pinned root; the board's viewport is its own — the wheel zooms at the cursor (2026-11-21,
  the owner's direction: the wheel zooms in and out, it must not scroll the drawing up and
  down), a background drag pans, and Fit frames the whole drawing;
  2026-11-20, the relation TYPE set is the relation window's own (the owner's
  direction: the references and relations must give a fluid, predictable
  navigation experience):
  the section head's picker lists the thirteen view names the relation window offers —
  Calls, Callers, Calls and Callers, Referenced by Functions/Files/Modules, Contains,
  Container, Base/Derived Classes, Member Types/Classes, Types Used (PICKER_KINDS, the
  active one checked) — and every ring drills by the graph's own type, the combined
  view's branches reading the node's edge coordinates for its side (a callee's edge
  site sits in the root's own file → Calls; anywhere else → Callers); the arrows point
  the kind's own way (the referencing side at the referenced — refsTo's family,
  Container, Derived Classes; the subject at what it names — refsFrom's family,
  Contains, Base Classes; the `base` edge its own colour), the depth guard — five levels of cards,
  the fifth a leaf carrying the ⋯ — the per-ring cap the
  backend's 64, and an empty root ring answers the kind's own verdict ("No callers.",
  "No contents.", … — EMPTY_VERDICTS, the wording the relation window itself prints);
  the dev harness's `?relgraph=1` surface scripts the Symbol Window
  whole — outline, sash, graph, the type picker and the cursor buttons that re-root it
  — for eyeballing; 2026-11-23, the window speaks the relation
  view set and commands (the owner's
  direction: the windows must read as one coherent set): the three views — the
  Outline multi-column list (the name with its Calls/Callers suffix, the reference count,
  the file, the 1-based line, under the relation type's own header; a row's click shows
  the jump in the Definition page like a card's, its twistie drills — the rows walking
  the same visible tree the board draws, so
  the rings' state carries across the views), the Graph Horizontal (a column per depth
  advanced by the layer's widest card, the siblings stacked down the Y, the card centered
  on its children's run, the expander on the card's right face, the bezier links running
  the X) and the Graph Vertical (the top-down mind map as before) — cycled from the head's
  view button (persisted, `relations.nextView` the palette's cycle command); Back/Forward
  replay the visited roots (capped at 100); a new root's category names its opening type
  by the ViewRelationRules (functions and variables References, other types
  Contents, classes Derived Classes — re-applied only across categories, so a manual pick
  rides within one); and Expand Special expands a card's subtree an asked number of
  levels at once (the card menu's entry, the prompt asking the level count); 2026-11-20),
  `src/features/search/relationPage.ts` (the Relation Graph as a full editor tab —
  2026-12-01, module-analysis parity for the relation window: the sidebar graph's
  "Open in Editor Tab" control and the `relations.openInTab` palette command open it
  through the editor's `relation` input (`EditorGroup.openRelationTab`, mirrored by
  the remote workbench sync); the graph mounts in `tabMode` — the floating zoombar
  (stepped zoom, Fit, the LR/TB direction toggle, reset layout, the minimap switch),
  the interactive minimap whose click/drag jumps the camera, draggable cards whose
  custom positions reroute their incident edges live and reset from the zoombar,
  neighborhood isolation, and the right-hand Properties Inspector drawer over the
  selected node's reference sites and related symbols (one click shows the jump in
  the Definition page like the sidebar's, double click opens the source) — while the
  page head carries the workspace symbol search (a pick re-roots the graph), the
  13-kind selector, Back/Forward and the Mermaid/SVG copy exports; the tab's label
  follows the root),
  `src/features/search/definitionView.ts` + `definition.css` (the Definition panel page —
  2026-11-20, it replaces the relation tree the panel used to host: the clicked symbol's
  definition content, drawn from the index — the workbench resolves the cursor word
  (`followDefinitionSymbol` / `resolveDefinitionSymbol`, the same gate/debounce/generation
  discipline the context window keeps: the panel up, this page active, the pin off) and
  hands the row over; the header's location button jumps at the 1-based line through
  `onOpenDefinition`; the page's own right-click carries the sync (2026-11-23, the
  owner's direction: the Definition page's right-click syncs its current position onto
  the code page) — "Sync the current position to
  the code page", the location button's jump offered in place, riding the same
  `onOpenDefinition` wiring; the body's read resolves through
  `resolvePath` (the index speaks repo-relative paths, the backend's `read_file` needs
  the absolute spelling — the same hook the references page and the graph's declaration
  card carry; 2026-11-20, the missing hook left the page answering "the symbol index is not responding" on
  every read); the body's code is colored through the shared tokenizer — each line one
  colored span and the newline as text, the pane's text content staying the code verbatim
  (2026-11-21, the owner's direction: the definition code must be colored too); 2026-11-23,
  the page is a live view (the owner's direction: the windows must read as one
  coherent set): the whole declaring file stands as the view — scrolled to the
  declaration, the symbol's own span marked as the selection — not a slice, a file past
  the 1 MiB+1 ceiling refusing with the same "ShowCode: file too big" note; and
  the body's one click relocates the page (chain browsing): the word under
  the caret (`caretRangeFromPoint`'s hit test read back through the row's text nodes,
  `wordAt` in `src/platform/highlight.ts`) resolves against the index and re-roots the
  page — the context window carries the same upgrade (the fed fragment paints first, the
  whole file replaces it, the click relocates); pin freezes the content;
  `workbench.showDefinition`),
  `src/features/search/referencesView.ts` + `references.css` (the References panel page —
  2026-11-20, Lookup References over the index's occurrence list
  (`symbol_references`) with the definitions' markers (`symbol_lookup`): the clicked
  symbol's every whole-word site grouped by file with per-group counts (two hits on one
  line are one site), a file group opening on its header's click over a cached
  `read_file` + `symbol_file_outline` pair (both resolving through the same `resolvePath`
  absolute-join hook — without it every site row painted its number over an empty line;
  2026-11-20; the rows carry the shared tokenizer's colors, the searched name its own
  class), and — the special processing the raw list
  never shows — the folded context slice (`foldedContext`, pure
  and exported) behind each site's own arrow: the innermost enclosing definition's
  declaration line, a window of lines
  around the site (the site row highlighted, its click jumping 1-based through `onOpen`),
  and the body's middle folded into
  `… N lines …` rows that click open in place (200-line cap, the remainder its own fold
  row); with nothing enclosing, a raw ±4 window; a definition site is its own head with
  the whole body folded behind it; a site row's one click is the jump — the search-results
  convention — the arrow alone folds (the arrow keys walk the rows, Enter
  jumps); the same cursor-follow gate the definition page keeps
  (the panel up, this page active, the pin off) resolves the subject — one
  `resolveDefinitionSymbol` feeding whichever of the two pages is active; the 100-file /
  500-site caps answer cut notes; 2026-11-23, the page carries the Search
  Results' own options (the owner's direction: the windows must read as one coherent
  set) —
  the four display switches on the head's gear
  (`ResultsOptions`, persisted: the container function or class's name joined as
  `Class:Function:` ahead of the site row through `containerPrefix`, the file name, the
  line number, the line text — each segment present per its switch), and the
  output policy for repeated lookups: append, replace, or ask — the ask answering the
  confirm, the page accumulating the lookups as sections (8 kept, the group and
  site keys namespaced per section);
  `workbench.showReferences`; the dev harness's
  `?references=1` surface scripts a two-file fixture for eyeballing; 2026-11-20),
  `src/features/search/renameView.ts` + `rename.css` (the rename dialog over
  `symbol_rename_preview` / `symbol_rename_apply` — `symbols.rename` opens it with the
  cursor word: the preview groups every site by file (`rename.locations` headlines,
  sites jumping through `onOpen`), the conflict list disables the apply, and the result
  reports the apply's per-file outcomes; the Explorer owns F2, so the command is
  palette-reachable only; the dev harness's `?rename=1` surface scripts preview and
  apply for eyeballing)
- Backend: the `ggs-index` crate (`src-tauri/crates/ggs-index/`) — `scan` (the shared
  matcher / glob / searchable-read vocabulary), `search` (the rayon-parallelised streaming
  text search), `replace`, `compare` (the folder comparison), `hexdiff` (the byte
  comparison), `symbols::parse` (the tree-sitter parser layer, plan M4.1: one embedded
  `.scm` query per language over defs, call sites and imports, each grammar behind a
  `grammar-*` Cargo feature, the outline scan as the fallback; 2026-11-20, a class-like
  declaration carries its base types' simple names (`ParsedSymbol::bases`, the
  `extends`/`implements`/`: public Base`/superclass/supertrait clause walked two levels,
  the qualified or templated spelling reduced to its last segment — the Base/Derived
  Classes rings' data; and the container walk stopped matching a class-like declaration's
  own node — a self-container made every C++/Java/C#/TS class its own member and blinded
  the nested-class chains the contains rings walk)), `symbols::store` (the
  compact on-disk store; format v7, 2026-11-20: the per-file base table — one record per
  deriving declaration, the base names interned beside the others — and the container fix
  both rebuild a version-6 file; `bases_of`/`derived_of` answer the inheritance rings off
  the table, never the texts; since 2026-11-21 the store lives in the analyzed folder's
  hidden `.ggs/analysis/<hash>/` — hidden attribute, `.git/info/exclude` line, home
  fallback for a read-only folder, the Rebuild command wiping it before the clean
  regenerate; 2026-11-23 the store's payload rides the nine `project.ggs_*` volumes
  (the symbol table's spare slot area carries it, and a save removes any legacy
  `symbols.bin` / `ggs.db` / `ggs.tix` an older version left)),
  `symbols::projvol` + `symbols::projvol_sig` + `symbols::projvol_indexgen` +
  `symbols::symgen` (the project-volume emitters,
  2026-11-21: the reference layout's fixed-record containers under `.ggs_*` names —
  the 0x200 base-block header, `0xFFFFFFFD`-marked fixed slots, the 180-byte symbol
  records, the 2024-byte djb2-bloom signature records, the paged 16-byte name indexes
  and their page directories; the reference project's own file-table container is read
  side only, never emitted, and nothing this code writes carries any other name;
  `projvol` carries the container layer and
  the structured record constructors, `projvol_sig` the xr/xf/xc signature hashes (djb2
  5381×33 / ×63, %7993, verified 478/478 records against the reference volumes),
  `projvol_indexgen` the name indexes and their page directories, `symgen` the symbol
  skeletons discovered from source text; the
  round-trip tests read the reference snapshot through `GGS_REF_SNAP_DIR` and skip when it
  is absent — research parity work, nothing in the app reads it yet),
  `symbols::index` (the per-root databases, the build / resume /
  rebuild, the reference scan; `wipe_disk` is the delete-and-regenerate surface; the watcher
  batch's persist (2026-11-24, the owner's direction: the save must never stall the queries)
  releases the store's lock while the nine volumes write — the batch applies under the lock,
  snapshots the write's inputs in milliseconds and drains the volume write lock-free, a
  burst of batches folding into the in-flight drainer through a per-root save gate whose
  passes sit at least 1.5 s apart, and the write keeps every file's split rows from its
  single read under a 128 MiB budget, falling back to the cache-warm re-read past it; the
  same-day dirty-aware save (still the owner's lag direction) stops the write from touching
  the whole tree: the batch's re-extracted paths ride the snapshot as the dirty set, the
  previous write's volumes come back as the cache for every other file — the state marker
  `project.ggs_state` pins their identity (length + FNV-1a) and the slot mode the sym
  records were built under, and a per-fid comparison against the previous trailer's file
  table vetoes a stale slot — so one edited file re-derives exactly its own facts and the
  merged bytes equal a full derivation's (the tests assert it); the batch's drift walk
  stats the tree with the store's lock released, a refilled row keeps its id in place so a
  pure content edit skips the whole-table renumber and the name re-sort, and the write's
  rayon pool takes half the cores like the build's background budget), `symbols::mask` (the code mask — the comment/string/char-
  literal byte spans of one text plus its line-start table, the scanner discipline:
  loop-based, escape-aware, unclosed literals degrade to end-of-text; every relation scan
  filters its hits through it so a name inside a comment or a string is never a reference),
  `symbols::relations` (the relation graph's query engine,
  2026-11-19: `relation_children` over one root — refsTo attributes every occurrence of
  the name to its innermost enclosing def via the store's per-file [line, end_line] spans
  (the declaration line's own hit and unattributed hits skip, a hit inside the root's body
  is the kept recursion node), refsFrom word-scans
  the root def's body for indexed names (call when followed by `(`, use otherwise, same-file
  def preferred as the target), `hasChildren` an exact peek for narrow names and refsFrom,
  optimistic for hot names; 2026-11-20, one node per counterpart with
  `edge_count` accumulating every valid site at its earliest `edge_line` (2026-11-23:
  and `edge_lines` keeping every kept site's line, ascending, deduplicated, capped at
  16 — the numbered rows the graph card draws for a multi-site edge, the reference
  ShowGraphDetails), a 250 ms
  wall-clock budget checked every 32 files / 256 hits (a time-slice discipline) answering
  `RelationAnswer { nodes, truncated }` — the cap and the
  budget both set `truncated`; the third direction `contains` answers the root's members
  over the store's `members_of` (container-intern scan, member edges carrying the
  member's own declaration, `hasChildren` peeking whether the member is itself a
  container — nested types drill);
  2026-11-20, the type set speaks the relation window's own vocabulary (the owner's
  direction: the references and relations must read and navigate smoothly): `RelationKind` answers thirteen kinds — the three original
  directions plus `calls`/`callers` (the same scans through the call edges only, the
  peeks asking the same filtered question so a ring marker never promises an empty
  drill), `callsAndCallers` (the caller ring first, the callee ring merged in, a mutual
  counterpart keeping one node whose count is the pair's total — a caller's edge site
  lives in its own file and a callee's in the subject's, the coordinates the frontend
  reads to pick the branch's drill kind), `referencedByFunctions` (refsTo under its own
  view's name), `referencedByFiles`/`referencedByModules` (the attributed sites keyed by their
  file — one node per file, count the kept sites, the earliest line, files answering
  leaves), `container` (the enclosing type one ring up, the membership edge at the
  subject's declaration, the chain walked upward one drill at a time),
  `memberTypes`/`memberClasses` (the members filtered by kind, the store-side filter
  keeping the truncation honest), `typesUsed` (the type-category targets only) and
  `baseClasses`/`derivedClasses` (the parser's base table walked both ways, the edges at
  the derivations' own lines); parse() accepts the relation window's own view names in every spelling
  (camelCase, lower case without spaces, the `callees` alias); the per-ring node cap
  stands at 64),
  `symbols::rename` (the rename engine, 2026-11-20: the plan unions the old name's
  declarations with its masked reference sites and the conflicts refuse all-or-nothing —
  the new name already declared, the same name, not found, over the site cap — while the
  apply re-plans fresh, rewrites word-boundary at the recorded lines through the
  encoding-detected text (an in-memory round-trip guard; EOL and BOM preserved
  byte-exact, GB18030-class encodings survive their comments intact), re-scans each
  written file and restores its original bytes when the verification fails, one file's
  failure never touching the others) and `symbols::cache` (the in-memory fallback) — behind the
  `src-tauri/src/cmd_search.rs` / `cmd_symbols.rs` command adapters (the
  `#[tauri::command]` halves; progress crosses the ggs-base push seams, cancellation is
  the generation counter; every query runs `cmd_symbols::ensure_symbols` first — the
  on-demand resume, concurrent callers sharing one build), and
  `src-tauri/src/index_lease.rs` (the indexes' on-demand lifetime: the sweeper that
  releases the symbol index after 5 idle minutes and the Code Analysis index after one —
  a store still held by a running report counts as in use — announces the `Empty` status
  on the index events, and trims the heap so the memory goes back to the OS; the same
  look drops walked file lists older than 30 s — every reader's freshness window is 5 s,
  so an older list is never served again — and a launch file's prewarmed rope the page
  never claimed within a minute; a folder switch drops every resident index outright,
  `FolderSwitch::reset`). The symbol queries filter inside the store (`lookup`,
  `matching`, `occurrence_counts`) and copy out only their hits — Go-to-Definition used to
  materialize the whole index per lookup. Every walk reuses the Quick Open walk so the
  exclusion policy is one list. And the index is the GLOBAL catalogue only (2026-11-18,
  the owner's direction: variables passed as function arguments must be recognized, and a
local variable only resolves inside its local scope):
  the parser layer extracts every function's parameters and local variables with their
  enclosing function's line range (`ParsedFile::locals`), and they ride the index never —
  `symbol_scope_lookup` parses the caller's live buffer per call (no folder, no disk read)
  and answers the scope-local definitions covering a use site, innermost first; the hover,
  Go-to-Definition and Peek ask it before the global lookup, so a local resolves inside its
  scope and a same-named global is never served there (a v3 symbols.bin is rebuilt); the
  sibling `symbol_locals` answers every covering local of the line — the Symbol Window's
  Current-function section rides it (2026-11-20). A
  parameter whose enclosing-function walk finds no function sits in a TYPE position — a
  prototype's, a function-pointer typedef's, a callback parameter's inner list (the C/C++
  param scope climbs the declarator chains: `c_family_param_scope`) — and owns nothing at
  all: no scope, no index row. Before 2026-11-19 such rows rode the global index (stored
  under the KINDS fallback kind) and the hover's fallback showed one as another function's
  parameter whenever the hovered local's declaration form escaped the query — the owner's
  report that started this; a v4 store is rebuilt for the same reason, and the C/C++
  queries now capture function-pointer parameters and locals (`int (*cb)(void)`) so the
  scope half answers them instead of falling through.

### 6. Editor Suite

VS Code-shaped editing: tabbed editor groups over a split grid, CodeMirror 6 text editing
with on-demand language support, windowed editing of large files over the backend rope,
completion (document words, snippets, paths), the find/replace widget, bracket-pair
colouring, sticky scroll, minimap, bookmarks, markdown preview.

- Frontend: `src/features/editor/group.ts` (the EditorGroup class shell — fields, constructor, the group-lifetime methods, the rest declared and assigned onto the prototype by the module facade), `src/features/editor/open.ts` (the open orchestration: files, diffs, revisions, previews, history, analysis/ext pages), `src/features/editor/mount.ts` (the viewer mounts and fast-view swaps), `src/features/editor/tabs.ts` (tabs + back/forward navigation), `src/features/editor/breadcrumbs.ts`, `src/features/editor/navigate.ts` (go-to-definition, references, goto symbol/line, the Alt+F12 peek-definition popup over `src/features/editor/peek.ts` — the definition shown in place through the symbol index, several definitions picked from a list, Escape or an outside click dismissing, the Open button jumping through the same go-to-definition seam; the scope half rides first in both: a name declared inside the cursor's enclosing function jumps to or peeks that local — `symbolScopeLookup` over the live buffer — and only a site outside every local's scope reaches the global index), `src/features/editor/dirty.ts` (save/close lifecycle, autosave, backups, encodings; and the §7.3 save conflict, 2026-10-16/S1: a watcher batch naming a file this tab holds DIRTY reads the disk — equal to the saved baseline or the buffer it is the save's own echo — else the three-button conflict bar: compare (a disk-vs-mine diff tab), use the disk version, keep mine; a clean external reload flashes the tab instead), `src/features/editor/inputs.ts` (the input vocabulary: EditorInput, Editor, inputId; `EXT_PAGE_WEBVIEW_VIEW` is the `pageId` of the tab a side bar webview view moved into — "Open in New Tab" — which Remote Access's tab sync and the extension pages' id set both leave alone), `src/features/editor/{shared,editorState}.ts` (leaf helpers/state, R5), `src/features/editor/editorArea.ts` (split grid; `isTabShowing` answers whether an open tab is the one its group shows — the editor-tab webview views' visibility follows it),
  `src/features/editor/textEditor.ts` (CodeMirror host), `src/features/editor/expandSelection.ts` (the selection ladder: expand/shrink climbs word → bracket-pair content → bracket pair → indentation block, shrinking back down the remembered path), `src/features/editor/comments.ts` (VS Code's comment toggles),
  `src/features/editor/docEditView.ts` (windowed large-file editor, scrolling on module 7's `src/scroll/`),
  `src/features/editor/docFind.ts` (the whole-file find/replace bar the windowed editor and the Fast Viewer
  serve, over `viewer_find` / `viewer_replace`), `src/features/editor/diffViewer.ts` (the diff editor's
  accessible viewer — VS Code's F7 surface: every change as one overlay row with a +/− preview,
  walked by F7/Shift+F7/arrows, Enter jumping to the change, Escape closing), `src/features/editor/editorProviderViews.ts` (the extension providers' hover/definition bridge beside the workbench's own quick-info hover — a hovered `#define` shows every indexed definition's directive text with the doc comment above it, the slice validated against the live file: the entry's line re-aligns onto the directive the file has now and cuts at the directive's own last `\`-continuation, so a stale index entry shows the macro and its comment, never the declaration below it (2026-11-18, the owner's report: for a macro I only want the macro and its comment — not
the struct below it, and nothing misaligned), a hovered function / struct / enum / class shows its whole definition body through the index's end line (the pane scrolls, so length is no cap), a hovered variable its declaration line, and any entry its doc comment above; the entries rank by what the hover site is — the definition covering the hovered line, the hovered file's own, and the kind the site's text asks for (`hoverKindHint`: `total(` the function, `struct S` that struct, a value position the variable — so a hovered variable leads over a same-named function; 2026-11-17, the owner's reports), each location a click that opens the definition, and macros answer first; and since 2026-11-18 the scope answer leads the whole ranking — a hovered name declared inside the enclosing function of the use site is that parameter or local (`scopeQuickInfoFor`, the declaration line sliced from the live buffer: no disk read, no index), and a same-named global never appears beside it; the hover is sticky — the tooltips keep their hovered word's range and a capture-phase keep-alive guard swallows the pointer's travel toward the tooltip so it can be reached, scrolled and clicked without dismissing; and since 2026-11-20 the card is its own rendering half (`src/features/editor/hoverCard.ts`, the data assembly stays here) that shows each entry's kind, a leading type's members (the contains ring over the store's `members_of`), the files referencing the name (`symbol_ref_stats`) beside a jump that roots the relations window through the `hoverRelations` opener, and a +N count of the definitions past the render cap; and since 2026-11-20 the whole hover answers only under the **Symbol Hover switch** — Settings → Editor's `symbolHover` row and the View menu's `editor.toggleSymbolHover` beside Toggle Word Wrap (the menu entry carries the checked state) — read at hover time, so a flip reaches every already-open editor without a remount, and the extension providers' own hover beside it keeps answering on its own; and since 2026-11-21 the card itself carries the switch too (the owner's direction: put the switch on the popup itself — the head's turn-off-hover
button, on every hover card, flips the setting off and closes the standing tooltip at once)), `src/features/editor/editorExtras.ts`, `src/features/editor/diffView.ts` (the text diff
  view: the backend's git-computed hunks — `scm_diff`'s gix answer — painted as line
  decorations over the split panes or the unified editor, with the hunk's paired lines
  carrying the backend's character-level spans as inline `cm-diff-char-*` marks —
  VS Code's word-diff, so a one-character edit highlights that character (`ggs-git`'s
  diff.rs pairs the deleted and added blocks by index after trimming their shared edge
  lines, then diffs each pair per character, capped per line and budgeted per call),
  unchanged gaps collapsing into
  an expandable pill, VS Code's per-change revert arrows on an editable modified pane;
  the frontend never diffs), `src/features/editor/autocomplete.ts`,
  `src/features/editor/snippetRegistry.ts`, `src/features/editor/findWidget.ts`, `src/platform/find/findOptions.ts` (options shared with
  Workspace Search), `src/platform/find/findHistory.ts` (the find and search fields' query history — the
  Up/Down recall — shared with Workspace Search), `src/features/editor/bookmarks.ts`, `src/features/editor/cmTheme.ts`,
  `src/platform/markdown.ts` (preview; also renders extension READMEs)
- Backend: the `ggs-text` crate (`src-tauri/crates/ggs-text/`: `viewer/doc.rs` ropey rope
  + syntect highlight checkpoints; `viewer/find.rs` the whole-document find/replace
  matcher, scan and replacement pass; `viewer/indexed.rs` the memory-bounded line-index
  viewer for enormous files (index + on-demand windows + streaming find);
  `viewer/outline.rs` symbol outline; `encoding.rs` encoding detection and line endings),
  behind the `src-tauri/src/viewer_commands.rs` adapters

### 7. Large-File Viewers

A million-line file opens as fast as its bytes can be read; a multi-gigabyte binary is
paged, never loaded whole; an image opens in a professional viewer driven equally by the
mouse, the keyboard and the fingers (2026-10-18, the owner's direction: the image viewer must support phone
touch operation — rewrite the PC and phone sides; better to use, more professional, more
complete; the phone side drives the image with gestures);
a video/audio file opens in the media viewer (2026-11-14, the owner's direction: show video/audio information, and open video and audio
in a player) — the webview's own decoder plays it, the
backend's header parsers answer the container facts, and a codec the webview build cannot
decode hands off to the system player.

- Frontend: `src/scroll/` (the row scroll model every viewer and the windowed editor
  share — Zed's ScrollManager in TypeScript: `model.ts` owns the viewport's top as a row
  index, clamped, with the autoscroll strategies; `wheel.ts` reads a wheel event as system
  lines per notch or trackpad pixels; `amount.ts` the page distance; `input.ts` the DOM
  listeners; `scrollbar.ts` the drawn scrollbar; `touch.ts` the finger's drag-and-coast
  scroll and the coarse-pointer fact (module 20's data table browses with it too) — the
  surfaces scroll nothing natively, so
  no document is too tall for the layout engine), `src/features/viewers/fastView.ts` (Fast Viewer —
  backend-rope document, the visible rows only), `src/features/viewers/hexShared.ts` (the leaf the two
  hex surfaces share — the offset formatting, the row grid, the Copy Special vocabulary and its
  10 MiB cap, the 64 KiB slab paging and the row-width probe), `src/features/viewers/hexView.ts` (offset / hex / ASCII),
  `src/features/viewers/hexCompare.ts` (byte-aligned two-pane compare),
  `src/features/viewers/imageView.ts` (the image viewer, a lazy chunk: one GPU-transformed
  layer over a stage that never scrolls natively — the wheel zooms at the cursor, a drag
  pans, a double click toggles Fit/100%, the keys cover every action, the status bar reads
  the pixel and colour under the cursor; on touch two fingers pinch about their centroid,
  one pans with momentum and rubber-banded edges, a double tap zooms at the tap, a long
  press opens the action sheet, a tap hides the chrome, and at Fit a horizontal swipe
  browses the folder's images — the stage carries `data-owns-gestures`, which the phone's
  page pager yields to; plus Fit Width and the zoom presets, rotate/flip, four backgrounds,
  the pixel grid, nearest-neighbour rendering when zoomed, the navigator thumbnail, the
  information panel, copy image/colour/path, and the in-place reload on a disk change),
  `src/features/viewers/imageModel.ts` (its pure geometry: fit, pan limits, the rubber
  band, the zoom about a point, the ladder, the screen → pixel inverse),
  `src/features/viewers/imageGestures.ts` (its Pointer Events recognizer: tap, double tap,
  long press, pan with fling velocity, pinch),
  `src/features/viewers/mediaView.ts` (the media viewer, a lazy chunk: the webview decoder's
  `<video>` over an audio-art stage, a compact toolbar — play/pause, seek slider, mute,
  speed, loop — keyboard (space/arrows/M/L/I) and stage context menu, the container-facts
  information panel (format, duration, bitrate; the video track's codec/resolution/frame
  rate; the audio track's codec/sample rate/channels/sample width — every value copies),
  "Open in System Player" (desktop only, also the Explorer's context menu row for media
  files), the source ladder — `ggsmedia://` streaming first, one bounded whole-file read as
  the no-protocol fallback (the remote shells), the decode failure degrading to the system
  player — and the in-place reload on a disk change)
- Backend: `src-tauri/crates/ggs-text/` (the viewer engine), byte comparison in the
  `ggs-index` crate's `hexdiff`, chunked reads via `ggs-fs` (the `cmd_fs.rs` adapters —
  `read_file_bytes_raw` answers raw IPC bytes, no base64: the image viewer's whole-file
  read and the media fallback skip the webview's per-character decode loop; the hex
  slabs keep `read_file_chunk` for its file-size field), the hex viewer's byte search
  in the `ggs-fs` crate's `search` module
  (memchr over 4 MiB windows, the hit offsets streaming over a Channel with generation
  cancellation — the searched bytes never cross the bridge),
  the media facts and the streaming protocol via the `ggs-fs` crate's `media` module behind
  `src-tauri/src/cmd_media.rs` — `media_info` (the header parsers: MP4/MOV/M4A box walk with
  the moov at the tail, Matroska/WebM EBML, RIFF WAV/AVI, FLAC, MP3 with the Xing frame
  count and the CBR estimate, OGG Vorbis/Opus/FLAC/Theora plus the granule tail scan) and
  the `ggsmedia://` protocol (convertFileSrc, `http://ggsmedia.localhost/…` on Windows),
  whose responses answer the element's HTTP Range requests in ≤8 MiB windows off the main
  thread, confined to the open workspace roots (the `ggs://` extension pages' discipline,
  dynamic to this instance's roots)
- Bench: `src-tauri/crates/ggs-text/examples/viewer_bench.rs` (the open path's phases — syntax set, rope,
  `ViewerDoc::new`, the first highlight window — `viewer_bench [mb]`)
- Dev probe: `dev/hex-probe.html` (the hex view in isolation, against any theme)
- Tests: `tests/imageViewer.test.ts` (the image geometry, the gesture recognizer, and the
  viewer through the editor group — toolbar, wheel, drag, keyboard, pinch, double tap,
  the gallery and its swipe, the context menu, the reload)
  + `tests/mediaView.test.ts` (the media mime routing, the viewer through the editor
  group — the facts panel, the toolbar's play/seek/mute, the context menu, the system
  player hand-off, the decode-failure ladder and its too-large cut, the open routing that
  never reaches the binary probe, the reload, the Explorer's media menu row)
  + the media parsers' fixtures in `ggs-fs/src/media.rs` (byte-built MP4/WebM/WAV/FLAC/
  MP3/OGG/AVI) and the protocol's range/confinement tests in `cmd_media.rs`; the dev
  harness's scroll pass mounts the viewer over a synthesized WAV (`Media viewer` surface)

### 8. Compare & Merge

The Beyond Compare workflow: folder comparison with sync actions, git-conflict resolution
in place, and side-by-side diffs of any two revisions.

- Frontend: `src/features/compare/folderCompare.ts`, `src/features/compare/mergeEditor.ts` (walk conflicts, keep
  ours/theirs/both, Mark Resolved), diff editors in `src/features/editor/textEditor.ts`
- Backend: folder comparison in the `ggs-index` crate's `compare`, revision contents via
  the `ggs-git` crate's `revision` (the `cmd_fs.rs` / `cmd_scm.rs` adapters)

### 9. Source Control

The Source Control view (commit input, Merge / Staged / Changes groups, inline
stage-unstage-discard), the Timeline of a file's commits, and the git command set of VS
Code's Git extension plus the gerrit contributions (amend, soft-reset to remote,
commit-msg hook, `refs/for/` push).

- Frontend: `src/features/scm/view.ts` (the SourceControlView class shell — fields, constructor, the refresh/selection/rendering lifetime and the sub-repo plumbing; the commit input, change groups, row actions and menus live in their concern files, assigned onto the prototype by the module facade), `src/features/scm/commitInput.ts`, `src/features/scm/groups.ts`, `src/features/scm/rowActions.ts`, `src/features/scm/menus.ts`, `src/features/scm/gitCommands.ts`, `src/features/scm/fileHistory.ts`
- Backend: `src-tauri/src/cmd_scm.rs` (status over one parsed `git status --porcelain`, the
  Timeline's `file_log` over `git log --follow`, mutations through the git CLI),
  `src-tauri/crates/ggs-git/src/ops.rs` (the "..." menu operations plus the palette's branch/remote/
  stash/tag writes), `src-tauri/crates/ggs-git/src/runner.rs` (the one and only git-CLI runner, plus the pure
  ref/hash validators `fetch` shares; 2026-10-14, a Git installed to a custom directory the
  PATH never names still answers — the executable is located once per run through the PATH,
  then Git for Windows' registry `InstallPath` and the standard install roots
  (`ggs_bash::pref::find_git_exe`), and `git::backend_env` — registered at the composition
  root onto `ext_process`'s spawn-env sources — prepends the located install's directory to
  every extension backend's PATH, so the Git Graph view's own `findGit` (standard roots,
  then PATH) finds the same git the app runs and its write operations work; and 2026-11-03,
  the Windows error-206 recovery — a spawn failing with ERROR_FILENAME_EXCED_RANGE
  ("the filename or extension is too long", a CreateProcess length limit: the command line, the inherited
  environment block, or a working-directory path past MAX_PATH — never a missing git)
  retries as `git -C <repo>` from the repository's root, then with the accumulated `PATH`
  slimmed to git's own directory and the system roots, then with a curated minimal
  environment, every git invocation in the app riding the ladder; and unbounded text never
  rides the command line at all — the commit message and the gerrit amend's message cross
  on stdin (`commit -F -`, `run_input`), so a message pasted past Windows' 32 767-character
  command-line ceiling commits instead of failing the spawn)

### 10. Git Graph Engine (the git-graph-rs plugin)

The Git Graph view is an extension package: the extension packs itself — its own
`studio/build.mjs`, in the extension's repository outside this tree, builds everything of it
(the extension's own webview page, the config/compare page bundles, the in-page bridges, the
engine, the write path) into one self-contained `.vsix` (the store's own format; the
Studio-specific capabilities ride inside it under `package.json`'s `ggs` key, which VS Code
ignores and the app turns into the runtime `manifest.json` on install —
2026-09-24, before this the package was a bespoke zip), installed from the Extensions
view's one-click offer (or by hand). The page plays the extension host's own role in-page:
its own `studio/bridge.js` (the view) and `studio/compare-bridge.js` (the comparison
pages) generate the extension's own pages, compose the theme and `acquireVsCodeApi`, serve
the shell's own requests through the generic page services, and translate the view's protocol
onto the engine's dispatch surface before forwarding over `backend.run` — the one channel any
plugin's page uses (unified 2026-09-23: the old `backend.message`/`ggx-rpc/1` pair is gone;
the compare bridge gained the same translation layer 2026-09-24 — before it, every one of its
reads named a method the engine does not serve and the comparison pages opened empty).
**The app binary never links `git-graph-core`
and names no plugin id** (moved out of the app 2026-09-23; nothing under `src/` may name
the extension's artifacts — `scripts/check-seams.mjs` fails the build on any reference).

- The real-Node extension host (2026-09-25, replaces the deleted C-ABI engine host; the
  explicit `GGS_REAL_NODE=1` opt-in — the default host for every `node` backend is
  ggs-node, module 12): a system Node runtime (`ext_node_runtime` — `GGS_NODE_EXE`, a
  `node` beside the app, or the `PATH`) runs `node node-host.cjs <extension-dir> <entry>`
  — VS Code's own architecture,
  where an extension host is a node process and a package's `.node` loads as the NAPI addon
  it is. The bundle (`src/hosts/nodeHost.ts`, built by `prepare.mjs` into `node-host.cjs`) carries
  the same `vscode` shim the frames use over the ggs-ext/1 stdio channel: extension→host
  services cross as `ggs.hostRequest` requests (forwarded to the workbench, which answers
  through the same `serve` path a frame's RPC takes), host pushes arrive as
  `ggs.hostEvent` notifications, and only `require('vscode')` is intercepted — a package's
  ESM, workers, `node_modules` and `.node` all behave natively. The ESM graph's static
  `import 'vscode'` rides the same shim through a `module.register()` loader hook
  (`src/hosts/nodeHostEsm.ts`, the generated data-URL hooks; below Node 20.6 the old
  ERR_MODULE_NOT_FOUND stands, logged), and a `"type": "module"` entry's `require` falls
  back to the dynamic import on both refusal codes (`ERR_REQUIRE_ESM`, and
  `ERR_REQUIRE_ASYNC_MODULE` — a top-level-await graph on the Node lines that grew
  require(esm)).
- The package's own web side (the extension repository's `studio/`: `bridge.js`/
  `compare-bridge.js` the in-page extension hosts, `bundle.mjs` the page bundles with
  relative URLs, `config-stdin.js` the config bundle's entry, `vsix.mjs` the zip writer,
  `stubs/` the `vscode` / Node / `fs` shims the bundles build against)
- Host side (generic): the `ggs-ext` crate's `process` module behind `src-tauri/src/ext_process.rs` (spawns every installed backend, the
  start handshake carries the open folders, `notify_workspace` pushes changes, a manifest
  still naming the retired `ggx-rpc/1` fails its start with an upgrade hint),
  `src-tauri/crates/ggs-proto/src/lib.rs` (the one wire protocol, `ggs-ext/1`: JSON-RPC 2.0 over
  stdio, `serve_plugin` dispatching every request onto its own thread — the view's opening
  burst of reads never serializes), `src/features/extensions/host/extensionHost.ts` (the page services:
  `theme.stylesheet`, `backend.run`, `workbench.*`, singleton pages, theme/workspace pushes;
  plus the change pushes that keep a page off polling — the watcher's every batch rides the
  page channel as `kind: 'fs'` (root/paths/`gitChanged`/`truncated`, so a stage or commit's
  `.git` burst is the stage/commit event) and a workbench save as `kind: 'documentSaved'`;
  additive and GGS-internal — under VS Code these posts never exist and a package keeps its
  own degradation path)

### 11. Integrated Terminal

xterm.js fronting portable-pty sessions (ConPTY on Windows), with new/kill actions and the
terminal list. The shell a new terminal opens is the Terminal Shell setting (module 18's
`terminalShell`: Git Bash the default — GGS Bash standing in where none is installed —
GGS Bash, or PowerShell; a Windows-only concern — off Windows neither bash of the
setting exists, the terminal opens the system's own `$SHELL`, and the Settings dialog
hides the row); the choice rides every `pty_create`, so it reaches the next terminal
without a restart.

- Frontend: `src/features/terminal/terminal.ts` (+ `links.ts`, the link layer — the VS Code
  terminal parity pass's core answer to "the paths a shell prints are not clickable": a pure
  per-line scan (`detectLinks`) over URLs, Windows absolute paths, git-bash's MSYS `/c/...`
  spelling and workspace-relative paths, each with its `:LINE:COL` (or `path(LINE,COL)`)
  suffix parsed off and its sentence punctuation trimmed; the xterm-facing half rides the
  public `registerLinkProvider` (no addon — links.ts never imports @xterm/xterm at runtime,
  the terminal module is already an async chunk), whose hover machinery underlines and keeps
  plain clicks free for selection while ctrl+click opens — a URL through the opener, a file
  path through the view's `onOpenFile` (boot resolves the raw target — MSYS unmaps, relative
  joins the workspace root — and lands it in an editor group; an unwired frontend, the remote
  shell, copies the path instead), a hover hint floats the target and the key, and a right
  click gains Open Link / Copy Link over a hovered link; the provider's ranges are CELL
  columns, converted from the scan's string indices through `wcwidth.ts` (the leaf width
  table — East Asian Wide/Fullwidth two cells, combining marks none — without which one
  full-width character shifts every later link's underline onto the wrong cells);
  + `findBar.ts`, the Ctrl+F bar over the shell — @xterm/addon-search (reached through
  `loadXterm`'s `SearchAddon`, per lazy.ts's one-import-point seam) drives `findNext` /
  `findPrevious` with the case/word/regex toggles and highlight-all decorations, Esc closes
  back into the shell, a no-result answer flashes the input; `terminal.find` / `clear` /
  `selectAll` / `runSelectedText` (Ctrl+Shift+Enter) are the palette's terminal commands,
  Ctrl+Insert / Shift+Insert the VS Code copy/paste pair, and the scrollback / font-size /
  copy-on-select settings are read at `makeTerm` (the first two newly-opened-terminals-only);
  + `outputFollow.ts`, the output-follow
  state machine of docs/remote-client-plan.md §6.6: a frontend not looking at the terminal
  page carries no terminal traffic — the remote's `terminalFollow.ts` drives
  `setOutputFollow`, a 30 s grace rides a page hop, the drop after it unsubscribes the
  sessions' OUTPUT listeners alone (their lifetime listeners stay), and a return re-takes
  them catching up from `pty_tail`'s 64 KB replay; the desktop never drives it false;
  + `sessionSync.ts`, the session-sync planner of ggs-remote-plan.md §8.6 #5 — the
  terminals are the INSTANCE's, one backend list, and every open terminal page mirrors it:
  a session this frontend does not hold is ADOPTED (the same shell — the PC's, from a
  remote session; the remote's `shown()` adopts instead of spawning a private shell beside
  them, the bug of 2026-10-18), an adopted one the backend no longer lists is retired, a
  session CREATED here keeps its own owner (its spawn may be in flight, its death arrives
  as the exit event). The view re-lists on every `studio://pty-sessions-changed` broadcast
  while its page is visible, deforms each term along a `studio://pty-resized-{id}`
  broadcast (the shared geometry, one size — the echo back is a same-size resize the
  backend's change gate silences), and a page reload kills only the shells it created —
  never an adopted one; the session ids a page CREATES under draw from that page's own
  crypto base (`drawIdBase`) and step past `pty_list`'s live ids on every spawn
  (`pickSessionId`), so two pages never meet on one number)
- Backend: `src-tauri/src/pty.rs` (`pty_create` refuses to replace a session whose child
  still runs — an id collision costs an error the frontend surfaces, never a killed shell;
  the replace path stays for a session whose child already exited, the half-dead entry its
  reader still holds; the whole spawn — the pty open, the shell process, the insert, the
  reader threads — runs in `spawn_blocking`, never the main thread, because a synchronous
  command executes ON it and the first spawn of a session is the slow one;
  `prewarm_pty_system` opens and drops a throwaway pair at boot so the first click pays
  only the warm spawn; and the frontend wires the input path (`onData` → `pty_write`)
  BEFORE the spawn is issued, because ConPTY's very first output is a cursor-position
  query (`ESC[6n` — conhost's own, every shell's) and conhost passes no shell output
  through until the terminal answers it — an answer channel wired only after `pty_create`
  returned dropped the reply on a slow first spawn and the shell sat blocked forever
  behind a terminal that never printed a prompt (2026-12-05, the owner's first-open
  report, proven with a standalone spawn repro: answering the query unblocks the prompt
  in ~640 ms, ignoring it stalls the ConPTY past 15 s); one undebounced `pty_resize`
  after the spawn converges a fit that landed mid-flight; wiring failures of the view
  itself (the xterm chunk, a listener's registration) surface as a toast, never a
  silent blank panel)
- Tests: `tests/terminal.test.ts` (the session sync: the planner's rules, adoption on
  `shown()` — tail replayed, output live, input shared, never a private spawn — the
  mirror on `pty-sessions-changed`, retirement of a PC-killed terminal, the shared
  geometry's deform without a resize ping-pong, unload killing only created shells, and
  the §6.6 follow's drop/return over adopted sessions)
  + `tests/terminalLinks.test.ts` (the link layer: the pure scan's classification and
  suffix/punctuation rules, the MSYS/root path resolution, the provider's links and cell
  ranges over a buffer line, ctrl+click into the opener and into the wired `onOpenFile`
  against the plain click that must not fire, the clipboard fallback without a wiring, the
  hover hint, the context menu's Open/Copy Link, the find bar over the search-addon mock,
  the three terminal settings' defaults and both language tables, and copy-on-select /
  clear / select-all / run-selected-text; the real-xterm mouse hit-testing lives in the
  dev harness's `?terminal=1` mode)

### 12. Extension Platform

The extension store (`~/.ggs/extensions/`): **one package format, the store's own `.vsix`**
(since 2026-09-24 the only one — the custom `.ggx` package format was removed; an install
made from one before that still runs and uninstalls, nothing new installs from one). A
VSIX is a plain VS Code package — no host-specific `package.json` key is read (2026-10-01,
the owner's direction: the `ggs` key is gone; the retired `ggs/2` vocabulary survives only
as history). The install derives the runtime `manifest.json` from the package itself
(`ext_install_from_vsix` → `resolve_node_binaries`): identity from `package.json`, and a
backend when the package needs one — native `.node` binaries, or a `main` the sandboxed
frame cannot host: too big for the frame's code map (2026-09-27, the Kimi rule), opening
listening sockets through a qualified call (`http.createServer(…)` — the frame's http/net
shims are client halves, nothing there can accept a connection), or calling a crypto
constructor the frame's shim refuses at invocation (`crypto.createHmac(…)`-class — the
frame serves the digests and the randoms; 2026-10-11, Claude Remote 2.0's resident: it
dropped its LAN server and crossed no route until this rule). A minified bundle's aliased
`l.createServer` never trips any of it — only the qualified forms count.
A package with neither entry nor binaries needs no backend at all — the frame host serves
it whole. The named page registry (every page a package can show, opened as editor tabs
over the `ggs://` protocol) registers at runtime through the process-command dispatch, and
the backends are: a
process binary (speaking the `ggs-ext/1` line-JSON-RPC protocol over stdin/stdout — any
language that can write lines to stdout qualifies) or a `node` backend (`kind: "node"`) —
the package's own JS entry. **ggs-node is the default host** (2026-09-25, the owner's
direction): every `node` backend runs on the bundled pretend Node runtime (`ggs-node`,
Boa + CommonJS + the file/os/process builtins, whose `initialize` answers in milliseconds
and queues the activation — shim install, entry `require`, `activate` — as the next job on
the one JS thread (2026-09-27: a multi-megabyte bundle's parse-and-compile is seconds on
the interpreter, and the handshake — the app's `ext_process_start`, the Extensions view's
status — no longer waits it out; requests arriving meanwhile order behind the activation,
the FIFO job queue being the gate), and whose own N-API host (`node_runtime/napi_host.rs`
— the `napi_*` surface bound to the sidecar image) loads a package's `.node` addon right
there: when the extension's activation `require`s the engine `git-graph.node`, it registers
into Boa and serves the reads (an integration test and the live check assert the ggs-node
process carries it). A main-only package with no native binaries installs no backend at
all — the sandboxed frame host owns it. `process.kill` answers with Node's semantics
(2026-12-05: `__ggsProcessKill` — signal `0` probes liveness through a real handle open,
`ESRCH` for a dead pid, `EPERM` for an unopenable one, a named signal terminates): kimi-code's
minidb re-verifies every `db.lock` holder through it, and when the probe threw a bare
TypeError each lock read as dead — competing processes took each other's shards over, the
interleaved writes failed with "partial writes possible" every minute, the session index
never persisted, and the poisoned query store the chat session opens killed the backend's
JS thread outright (a hard stack overflow the per-call native guard never sees — pure Rust
recursion). The poisoned store was deleted; the regression test pins the probe's ESRCH
shape. The real-Node extension host (`node node-host.cjs <extension-dir> <entry>`,
VS Code's own architecture, where `.node` NAPI addons, ESM, workers and `node_modules`
behave natively) is the Settings dialog's `extensionHost: "System Node.js"` pick
(`GGS_REAL_NODE=1` still forces it, `GGS_USE_BOA=1` still forces the sidecar, and a
machine with no usable `node` falls back to Boa whatever the row says). Boa stays the
default and the supported host (2026-11-30, the owner's direction after the same-day
profile: do not reach for system Node — make Boa carry it). That profile found the AI
chat's send path spending 47% of its window in `String.prototype.split` — `JsStr::index_of`
re-advanced `windows` from the string start per separator, quadratic in a megabyte-scale
string — and the fixes since (that one, the JSON fast writer taking clean class
instances, the GC external-pressure step to 128 MiB, the zero-copy fetch chunk) took the
measured first-token gap from 14× to 1.6× on a cold session (383 ms vs native Node's
238 ms); a 5 MB session's first open remains interpreter-bound at ~2.5 s. A plain VSIX with the packers'
engine layout derives, at install, the engine `.node` as its backend only under the
`GGS_REAL_NODE=1` env opt-in; by default its JS `main` is the derived backend (`resolve_node_binaries`);
plus the Extensions view with detail
pages, backend status and restart, and the **marketplace** (2026-09-24): Open VSX — the
open-source registry the VS Code ecosystem publishes to, the same service code-server and
Theia point at. The view offers exactly the featured packages `ext_gallery.rs` names
(`FEATURED`: claude-code, git-graph-rs, kimi-code, and google-antigravity — no free-text search, 2026-09-27), each looked
up by exact id as THIS machine's platform build (the registry's bare listing answers an
arbitrary platform), over `ext_gallery.rs`'s commands (featured ids, lookup, icon,
download-and-install), every URL confined to the gallery's own origin, and
a marketplace package installs through exactly the path a picked `.vsix` takes (forward-
only upgrades, the unhostable-`.node` door). The extension packages download from
nowhere else — the registry and the installer's bundled packages only (2026-11-10, the
owner's direction: a `ggs-remote.vsix` downloaded beside the installers could mismatch
the running app it speaks `ggs-remote/1` to, so the plugins stay on the version-locked
bundled mechanism, whose boot-pass refresh upgrades an installed one with every app
build); GitHub serves THIS APPLICATION's updates instead — Help → Check for App Updates
(`app_update.rs`, module 1) reads the repository's newest release, offers a strictly
newer one, downloads this platform's installer (Tauri's own bundle spellings: NSIS /
DMG / deb) through the same progress stream, optionally through the `githubMirror`
setting's mirror prefix (the ghproxy URL-prefix convention, the free-CDN acceleration),
then launches it (Windows exits so the update replaces the running exe) or
mounts/reveals it. Frame-host extensions run under `extHost.ts` +
`vscodeApi.ts` with a growing `vscode` API surface: commands, configuration (with
`onDidChangeConfiguration` pushed in), message toasts with MessageItem, quick picks (string
and object items), `withProgress` toasts, output channels (the Output view's channel
dropdown), status bar items (`window.createStatusBarItem` / `setStatusBarMessage`, rendered
by the status bar), webview panels (`window.createWebviewPanel` — a sandboxed srcdoc iframe
in an editor tab, with `acquireVsCodeApi()` composed in, `asWebviewUri` mapping onto
`ggs://`; the composed boot also shields `history.replaceState`/`pushState` URL rewrites —
an `about:srcdoc` document admits no history-entry URLs, and claude-code's `?session=` sync
threw SecurityError inside its message pump, which then skipped the message — 2026-10-15;
and re-dispatches host→page messages with `origin: window.origin` — claude-code 2.1.330's
client drops every host message whose origin is not the page's own (its `uUn` gate), and a
bare synthetic MessageEvent's `""` killed them all (2026-11-21, the dead chat panel); the
stamped value is `window.origin`, never `location.origin` — an about:srcdoc URL's own
origin is `"null"` while the document inherits the workbench's — and `source` is the real
`window.parent`, which Antigravity's nested-agent ready/RPC gate requires; every webview
frame — panel tab and side bar view section alike — is born with
`allow="focus-without-user-activation *"` (`FRAME_FOCUS_POLICY`): WebView2 refuses a
document's script-driven focus until the embedder grants the permission policy, and
kimi-code's chat focuses its input from a setTimeout, whose refusal logged exactly there
and left the caret never landing (2026-12-05; the explicit `*` source list is load-bearing
— an about:srcdoc frame has no src origin for a bare directive's default to match; the
loopback-staged frames swap it for the wider set with the clipboard the nested agent's
page asks for)),
persisted `globalState`/`workspaceState` mementos, and `env.clipboard`; VS Code's
own built-in commands (`vscode.diff` / `vscode.open` over a registered text-document content
provider's scheme — the host asks the registering frame for the text and opens the diff
editor or a read-only content tab, decoding nothing of any package's private schemes;
`setContext`; `workbench.view.*` / `openSettings`); `window.showTextDocument` of a
provider-scheme document (claude-code's chat opens its tool outputs and code blocks this
way, as `_claude_vscode_fs_readonly:` Uris) opens the read-only content tab too, and
every placed open — `showTextDocument`'s and `vscode.open`/`vscode.diff`'s `ViewColumn` —
lands where `editorArea.ts`'s `EditorPlacement` says: `Beside` in the side editor group
(a fresh right split when there is none, the same layer reused after — the chat keeps
its half of the area), a column number in that group; `workspace.createFileSystemWatcher`
served from the backend watcher's real batches (`fsChanged` events into every frame, the
batch naming its own creations and removals beside the plain changes — a create fires
`onDidCreate`, a remove `onDidDelete`, the rest `onDidChange`), and the `.git` flag
firing a `.git/HEAD` change; `window.createTerminal` a REAL session of the extension's
own (2026-11-28, the no-degradation direction: the options are the contract, never
advisory — the requested `cwd` / `shellPath` + `shellArgs` / `env` reach `pty_create`
(`pty.rs`'s `build_shell_command`: the explicit executable wins over the Terminal Shell
setting, the caller's arguments replace the per-shell defaults, the env record's null
deletes the variable through the kind-4 Remove mutator), `sendText` writes THAT
session's stdin — never whatever terminal happens to be active — and `dispose` kills
it; the task system's ShellExecution runs in a `Task:`-named session of its own the
same way); and `crypto.createHash` (md5 / sha1 / sha256, pure TypeScript — the
gravatar-class digests, synchronous like Node's). The read half of
`workspace.registerFileSystemProvider` serves too (2026-10-02): the provider parks in its
frame/process, the host remembers the scheme's owner, and `vscode.open` / `vscode.diff`
fetch the text through `fsProvider.read` — claude-code stages its change-review diffs'
both sides in in-memory `_claude_*_fs_*` schemes, and until this bridge those diffs opened
empty; watch and the directory members stay the extension's own (the host never enumerates
a package's VFS).
**Which extension packages the installer carries is the build's choice** (never a
per-install one): `prepare.mjs` packs the marketplace builds — Open VSX, per architecture,
downloaded by `scripts/fetch-marketplace-extensions.mjs` (no marketplace package has a
local source; a selected package the fetch cannot serve from cache leaves the build
unpacked, or fails it in require mode) — into `extensions/`
beside the app. The first launch installs whatever sits there like
VS Code's bundled extensions (`cmd_ext::install_missing_bundled`; a deliberate uninstall
stays uninstalled). Which packages ride is one policy everywhere (2026-11-07, the owner's
direction; claude-code rode in none by default from 2026-09-28 until then): git-graph-rs
and claude-code in every build — the Extensions view's marketplace row still installs a
left-out package online on demand. The `GGS_BUNDLE_GIT_GRAPH` /
`GGS_BUNDLE_CLAUDE_CODE` env are the switches (CI's release form forwards its
checkboxes, both checked by default; `GGS_BUNDLE_CLAUDE_CODE=0` or an unchecked box
opts a build out).
A marketplace package a build left out still installs from
the Extensions view's marketplace row. **Install means run**: the boot
pass starts every installed package that declares a backend
(`ext_process::start_all_installed`, off the window's thread), an install starts its
backend at once, and the first command remains the lazy fallback.
Multiple app instances are independent — each spawns and owns only its own backends
(`GGS_INSTANCE_ID` marks the owner), every backend this instance spawned is stopped on
exit, and an uninstall stops the backend before removing its directory (a directory another
window's backend still holds refuses with a close-that-window hint). Since 2026-12-04 the
uninstall never leaves a husk the listing still serves (the owner's report: a backend whose
spawn cwd sat inside its own install directory — and the children it spawned, an agent's
helper swarm, a console host — held the directory against every delete, so the files went
and the empty directory stuck behind): backends now spawn with the extensions HOME as their
cwd, never the install directory (`backend_cwd`); the uninstall renames the directory aside
first (a rename needs no handle on the files inside, so a running exe never blocks it) and
deletes the renamed copy, and when even the rename is refused (a directory that is some
process's cwd) it guts the manifest files instead — the extension leaves the listing at
once, its bytes wait under the same name for the boot pass's `sweep_remnants` (runs ahead
of every first-launch install, GUI and headless), which also deletes the `.retired-*`
copies past uninstalls and upgrades. A completed uninstall
stays uninstalled: the boot pass brings only *installed* packages current — a bundled build
newer than an install upgrades it forward-only (the install hides the Extensions view's
bundled offer, so this is the id's only update channel), and the same version unpacked
from an older build is refreshed by its recorded build stamp — but nothing installs from
nothing. The swap is per-directory best-effort since 2026-11-19: an install directory a
running binary holds (ggs-remote's login-started daemon inside an old extension version's
`bin/` — the one process no app owns and no swap can ask to exit) no longer blocks the
refresh — the newer version lands BESIDE the held directory, the listing serves the
newest, and the next boot's sweep retires the leftover once its holder is gone; only the
same-version refresh, whose staged directory must take the held one's exact name, still
waits for a freer boot.

**The AI provider bridge** (2026-09-29): the claude-code backend runs under a chosen
model provider — the official Claude service or any Anthropic-compatible endpoint
(DeepSeek, Zhipu GLM, Moonshot Kimi, a custom gateway). The store lives at
`~/.ggs/ai-providers.json` — never Claude's own `~/.claude`: `cmd_providers.rs` seals
every API key with AES-256-GCM under a master key derived from the machine's identity
(2026-11-16, the owner's direction: the encryption must be bound to the machine — Windows' MachineGuid, Linux'
machine-id, macOS' platform UUID, hashed with a domain separator; no key material is
stored anywhere, and `ai-providers.json` copied to another PC does not decrypt —
`keys/ai-providers.key` carried along included, that earlier version's random file key
was retired: the boot pass re-seals legacy entries under the machine key and deletes
the file) and decrypts one only when `ext_process` spawns
the bridged backend — through the spawn-env source the composition root registers
(`lib.rs`'s `run` wires `cmd_providers::backend_env` onto
`ext_process::add_spawn_env_source`), so `ext_process` names no provider knowledge and
the coupling stays one-directional (providers reach the spawn path only through the
composition-root-registered environment source; the spawn path is
provider-agnostic). That spawn always carries `CLAUDE_CONFIG_DIR` under `~/.ggs` (the
extension's own state — login, history — never touches `~/.claude`; an explicit
`CLAUDE_CONFIG_DIR` in the app's own environment wins — the sandbox probe's hermetic
config dir rides on it). Which dir is the profile's own (2026-11-07, the owner's
direction — multiple official logins, freely switchable): the seeded `official`
profile and every third-party profile share `~/.ggs/claude` (the machine's original
login, chat history and analysis MCP registration — per-machine, not per-provider),
while an **official account** — a profile whose preset is `official` and whose id is
anything but `official` (`ggs-providers`' `claude_dir_for`) — owns
`~/.ggs/claude-accounts/<id>`: it signs in once inside the Claude view and keeps its
own login, history, settings and MCP registration there; switching to it is one pick
plus the backend restart (the switch gate compares the dir line beside the provider
env, so a dir-only change still restarts), switching away and back reattaches the
login, deleting the profile leaves the dir (the login survives a re-create under the
same id), and the usage curve aggregates the shared dir's transcripts beside every
account's own. The **active provider is per window** (2026-10-13, the owner's
direction): several GGS instances run at once — one on GLM, one on the official
service, one on Kimi — and a switch in one window never drags another. The window's
choice lives in its own process memory (`effective_choice`: seeded from the store's
`active_id` at the window's first resolution, moved only by its own switches; a
profile deleted from under it falls back to the store's default), and
`provider_activate` writes both — the window's own choice now and the store's
`active_id` on disk, the default a NEW window boots with (`provider_list`'s
`activeId` answers this window's provider, so the chip and the page render the
window's own, never another's). The window's active
third-party profile adds `ANTHROPIC_BASE_URL` / `ANTHROPIC_AUTH_TOKEN` /
`ANTHROPIC_API_KEY` / `ANTHROPIC_MODEL` / `ANTHROPIC_SMALL_FAST_MODEL` plus the tier-alias
remap `ANTHROPIC_DEFAULT_{OPUS,FABLE,SONNET,HAIKU}_MODEL` (the flagship tiers — opus and
fable — take the profile's
main model, the everyday tiers its small one — GLM: opus and fable → glm-5.4, sonnet and
haiku → glm-5.3-flash — so a tier pick in Claude's `/model` never sends or shows a
`claude-*` id a
provider does not serve) and `CLAUDE_CODE_ATTRIBUTION_HEADER=0` (2026-09-30, the owner's
direction: Claude Code's attribution header is off on every third-party endpoint —
Anthropic-compatible gateways fold it into their request identity, so the same prompt
stops hashing equal and prompt-cache reuse drops, while the official endpoint's prefix
cache ignores headers and keeps the default; switching back to official clears it with
the rest) and `CLAUDE_CODE_AUTO_MODE_SERVER=0` (2026-10-01, the owner's direction: auto
mode's server-side classifier checks are off on every third-party endpoint — gateways
strip the `safeguards` fields those checks ride on, so the verdicts never arrive and
Claude Code holds the first checked action on an eligibility notice before falling back
to its own billed classifier requests; asking for the fallback up front keeps auto mode
notice-free, while the official endpoint serves the checks at no charge and keeps the
default), and `CLAUDE_CODE_GIT_BASH_PATH` (2026-10-10, module 18; reworked 2026-10-13, and the
same day made three-way): when GGS Bash is chosen and the bundled sidecar resolves, the
spawn env points Claude Code's shell tool at it — at a `bash`-named copy of the sidecar
under `~/.ggs/shell/` (`ggs_bash::pref::ensure_bash_exe`), because claude-code 2.1.296
whitelist-checks the variable's basename (`bash.exe`/`sh.exe`/`bash`/`sh` — the
sidecar's own name is rejected as "not a bash/sh binary" and the injection silently fell
to auto-detection) — with `CLAUDE_CODE_USE_POWERSHELL_TOOL=0` beside it: claude-code's
Windows PowerShell tool (a rollout makes it the model's first choice even with bash
present) is off, so the Bash tool is the command tool; the Git Bash choice — the
default since 2026-10-13, the owner's direction — points the same keys at Git for
Windows' own bash, located automatically (`ggs_bash::pref::find_git_bash`: the
`GitForWindows\InstallPath` registry value, the standard install
roots, then a PATH entry's `git.exe` or a non-WSL `bash.exe` — never WSL's System32
launcher or the WindowsApps shims), and where none is installed the bundled `bash`
copy stands in — only a machine with neither injects nothing, Claude Code's own
detection standing; off Windows nothing is injected at all (2026-10-13, the owner's
direction: neither bash of the setting exists there, and Claude Code's own POSIX
picker serves itself); the PowerShell choice sets `=1` and pins
`CLAUDE_CODE_GIT_BASH_PATH` empty instead (the user asked, and no git bash path may
survive the choice — the spawn env only adds pairs, so an inherited value, a Git
Bash session that launched the app or a user-level leftover, is overridden empty;
an empty value reads as unset everywhere downstream; the rollout does not decide),
and a change restarts through `providers_shell_refresh`,
the provider switch's own path. The whole env set rides the backend's own process
only — and since 2026-11-16 (the owner's direction: once the user has set the key it
must not be readable, anti-abuse protection) the key does not ride it at all: the endpoint
URL becomes the loopback relay's (`compat::managed_base_url` — a route keyed per
upstream+credential+fold that strips the placeholder `x-api-key` / `authorization`
headers the engine sends and injects the real pair upstream-side) and the pair becomes
`ggs-managed` (`MANAGED_CREDENTIAL_PLACEHOLDER`), which the engine authenticates
against exactly as it did against the real key — so nothing the engine spawns,
PowerShell and Git Bash and Linux terminals and MCP servers alike, inherits anything
stealable, and one `env` in a tool command reads a placeholder (the same takeover
`claude-code-sandbox.mjs` proves against a local server). A relay that cannot start
leaves the direct pair in place: the chat working beats the last bit of hardening.
The UI is the sidebar chip on the Claude view's section header
(`aiProviders.ts` — mounted only for the ids the backend's `bridgedExtIds` names, so
`src/` names no extension id), its quick pick, and the Model Providers page
(`providersPage.ts`, the `ai.providers` command); switching provider (or editing the
profile the window runs under) **restarts this window's running bridged backend**
(`restart_bridged_backends`, 2026-09-30 — the never-restart cut shipped that morning
and left the sidebar on the old provider's login page forever: the extension process
applies its environment once, at its own start, so a running one keeps answering with
the provider it booted under; the fresh process spawns with the window's new provider
env, and the settled start attempt — success or failure, the old process is dead either
way — is announced as the `ext-backend-restarted` event, on which the
extension host re-resolves the extension's webview views — the chat page reloads with
the new provider, a conversation in flight restarting on it; 2026-10-01, the
long-login-page bug, is why the spawn env carries the provider pairs and not only the
redirect: the extension reads `process.env` for Claude Code's own keyless-auth shape —
a token there authenticates from the first state push, where a fresh backend without
one answered its auth status null and rendered the official login page until a config
probe, tens of seconds under ggs-node, said otherwise). **The spawn environment is the
provider configuration's only sink** (2026-10-13, the owner's direction: do not save
the Claude configuration to disk — the API key must never be plaintext at rest):
nothing provider-shaped is written into Claude's own files, and what earlier versions
wrote there is withdrawn (`withdraw_claude_provider_env` → `withdraw_provider_settings`,
run at boot, on every folder change beside the MCP registration, and on every switch):
the `env` map (endpoint, key, models, the flags, the shell keys, a bridge-written
`SHELL`), the top-level `model` pin an earlier version rewrote onto the active
provider's model (a pin naming an id the official service cannot serve is ours-shaped
and goes; the user's own `claude-*` id or bare tier alias survives verbatim), and the
empty `attribution` hide-pin the bridge once wrote on every profile — the user's own
env keys, pins and trailers are preserved verbatim, a clean file is never touched, and
an unparseable file is failed on rather than replaced. The honest cost is stated where
it lives: a `/model` pick Claude Code persists into the settings' top level outranks
the environment, and this bridge no longer rewrites it — the tier aliases still resolve
through the per-window env remap, and a stale `claude-*` pin from an official-era
session is the user's own to clear (the official service serves it, so the withdrawal
never touches it). Commercial finish
(2026-09-30): a **NewAPI gateway** preset beside
DeepSeek / GLM / Kimi, a **Test Connection** probe (a 1-token `/v1/messages` round
trip whose every HTTP answer is a diagnosis — key rejected, wrong base URL, throttled)
and a **Fetch Models** catalogue read (`/v1/models`, the OpenAI-compatible shape every
gateway answers) — both probing with the form's typed key or, untouched, the stored
profile's decrypted one; and a **cc-switch import**: `provider_ccswitch_scan` reads
`~/.cc-switch/config.json` (both the array and id→map shapes, `claude.current` by its
raw key) plus the live `~/.claude/settings.json` env — keys stripped from the answer,
deduplicated by endpoint+key — and `provider_import_ccswitch` seals the named ones
into the store and activates the one cc-switch points at (this window's choice and the
new-window default together). **The analysis rides into
Claude itself** (2026-09-30): `apply_claude_mcp` — wired at the composition root beside
every `notify_workspace` call — keeps a `ggs` entry in the user-scope `mcpServers` of
the window's active Claude state's global config (`~/.ggs/claude/.claude.json`, or an
official account's `~/.ggs/claude-accounts/<id>/.claude.json` since 2026-11-07 — the
one place Claude Code
reads user-level MCP servers from; the first cut of this bridge wrote `settings.json`,
whose schema has no `mcpServers` key at all, so Claude never listed the server — fixed
the same day, the stale entry retired wherever it is found), pointing at the app
binary's own `ggs --mcp <folder>` headless mode for the open folder (removed when no
folder is open, Claude's own login and state keys in the file preserved verbatim, an
unparseable file failed on rather than replaced, the write landing 0600), plus the
`mcp__ggs` auto-allow rule in `settings.json`'s `permissions.allow` — every tool the
server serves is a read-only, repository-confined read, and the zero-configuration
promise is that a session never prompts for one. Every new Claude session therefore
lists the `ggs` MCP server under `/mcp`, no setup and no approval — the persistent
symbol index and the analysis tools, with the `initialize` handshake's `instructions`
teaching the model the workflow (map a name's blast radius before editing, chase
cycles while refactoring, self-check dead code and secrets after). The MCP Server
page shows the integration's state (`claude_mcp_status`).

- Frontend: `src/features/extensions/extensionsPanel.ts` (the Extensions view: the installed list with detail
  pages and backend status: the featured packages' rows, each its Open VSX entry merged
  with its installed state — one-click Install / Update by the installed version, the
  bundled offer as the offline fallback — and anything else installed under "Other
  installed"), `src/features/providers/aiProviders.ts` (the AI provider bridge's store client and the
  sidebar switcher chip — the active provider's name on the Claude section header, the
  quick pick that switches or opens the page), `src/features/providers/providerUsageView.ts` (the bridge's
  usage surfaces: the token-usage curve — `provider_usage`'s per-UTC-hour answer
  re-bucketed into local today / 7-day / 30-day ranges, one smooth line with a hover
  breakdown of cache hits, cache writes, uncached input and output, tokens only, never
  money or durations — and the chat pane's gate, `mountProviderPaneGate`: while the
  active third-party provider of a preset that requires a key has none, the pane
  carries the set-key page over the extension's own login one, and once the key lands
  the curve rides as a compact strip above the chat; the page and the strip share
  `mountUsagePanel`; and while any third-party provider runs the chat, the page's own
  Account & usage bar starts collapsed — 2026-10-13, the owner's direction: its dollars
  are Claude's own estimates, guesses over a gateway's unknown models ("costs may be
  inaccurate"), so the gate watches the pane's chat iframe and clicks the section's own
  toggle once per loaded page when it first renders expanded; the page persists the
  collapsed state itself, the user's later expansion is never fought within a page, and
  under the official provider the page is never touched), `src/features/providers/providersPage.ts` (the Model
  Providers page — flat and compact: the usage card, the profiles as one-line rows,
  the add/edit form whose key field travels once into the
  backend's seal, activate and delete), `src/hosts/nodeHost.ts` (the real-Node
  extension host's entry, compiled to `node-host.cjs`: stdio ggs-ext/1 server, the shared
  `vscode` shim over a stdio bridge, `require('vscode')` interception, ESM fallback —
  VS Code's own extension-host shape), `src/hosts/nodeHostEsm.ts` (the generated loader hooks
  mapping an ESM graph's static `import 'vscode'` onto that same shim — named exports
  over the host instance, the well-known unserved names linking undefined), `src/features/extensions/host/` (the extension host for VSIX
  extensions, split by concern: `extensionHost.ts` the class shell — the fields, constructor
  and statics, the methods declared and assigned onto the prototype by `index.ts` from the
  concern modules (frames/store/activation/dispatch/pages/builtinCommands/webviews/claude/
  statusItems/outputChannels/treeViews/providers/hostRequests/pushes, each a `ThisType<ExtensionHost>`
  object literal over the same class), with `sharedTypes.ts` the leaf holding the cross-concern
  handle/interface vocabulary — frames without a Node runtime, remote handles over ggs-ext/1 with one;
  the page host, the process-command dispatch, and the host services behind the
  `vscode` API — webview panels, webview views, status bar items, output channels, progress
  toasts, memento persistence, tree views, activationEvents; a webview containing a nested
  iframe loads from `ext_webview_document`'s unguessable loopback URL on the desktop (the
  nested page's `frame-ancestors` policy rejects `about:srcdoc`; package assets cross onto
  the same token-confined origin because an HTTP outer document cannot load `ggs://`
  subresources; a nested agent URL's bootstrap `#t=` token is also written as the loopback
  `csrfToken` cookie before its main script loads; since 2026-11-28 the document is served
  by the nested server's own proxy listener — one origin for the page and the agent iframe
  inside it, which is what lets the DOM mirror's recorder run inside that document and read
  the nested page: `src/remote/mirror/frameAgent.ts`, bundled by `scripts/mirror-frame-agent.mjs`
  into the virtual module `virtual:mirror-frame-agent` (a lazy chunk — the first paint carries
  none of it) and inlined as a second `<script>` right after the boot, whose `__ggsMirrorHost`
  door admits the workbench parent's mirror envelopes alone — module 19's replica paragraph),
  while ordinary webviews and remote sessions keep `srcdoc`; the composed boot consumes its private host envelope
  before re-dispatching only the extension's protocol message, so nested bridges never see
  GGS's transport wrapper (and single-quoted data-JSON attributes are apostrophe-escaped,
  so a `when` clause inside Office's `data-config` cannot close the attribute early); the activation policy also
  derives the implicit `onLanguage` events VS Code 1.74 reads off `contributes.languages` /
  `contributes.grammars`) + `ext-host.html` +
  `src/hosts/extHostBoot.ts` (one sandboxed frame per extension), `src/hosts/vscodeApi/` (the `vscode`
  shim the frames require, split by concern — `index.ts` assembles the namespace and owns the
  public surface every host imports; `types/` the value types (`Position`, `Range`, `Uri`,
  `Selection`, the enums and item classes); `commands.ts` / `window.ts` / `workspace.ts` /
  `languages.ts` / `env.ts` / `extensions.ts` the namespace builders over one shared `state.ts`
  (the cross-namespace tables, emitters, document table, editor proxies, registration queues
  and the host-event router); `inert.ts` the degraded namespaces (lm/chat/tasks/tests/debug/
  scm/notebooks/authentication/l10n/comments) with the inert/unsupported vocabulary;
  `mementos.ts` / `webviews.ts` / `treeViews.ts` / `documents.ts` the frame-side object halves;
  `tabs.ts` the Tabs API (`window.tabGroups`, 2026-10-22, for vscode-git-graph-rs 1.0.27's
  in-place replacement of the Git Graph tabs an extension-host restart leaves behind): the
  editor area's real groups and tabs — seeded from the activation context, kept current by
  the host's coalesced `tabsChanged` pushes (`pushes.ts`; a backend-hosted extension sees
  the desktop window's tabs alone), stable Tab/TabGroup objects, webview tabs in VS Code's
  `mainThreadWebview-<viewType>` spelling, and `close` a real tab close (`tabs.close`, routed
  to the desktop window by `ggs-ext`'s `routing`); a restarted process numbers its panels
  past the host's surviving ones (`webviewPanelBase`), and the previous process's panels —
  an older `webviewGenerations` entry — close right after the new process's first panel
  opens, with no `webviewDisposed` crossing into the new process;
  `bridge.ts` / `shimLog.ts` / `util.ts` / `configuration.ts` the shared vocabulary; unsupported
  surfaces degrade to inert registrations instead of
  throwing — an activation must survive whatever a foreign package registers — and every
  value type a load-time destructure touches (`Position`, `Range`, `SnippetString`,
  `CodeActionKind`, …) constructs), `src/hosts/extModuleLoader.ts` (the frame's CommonJS resolver
  over the activation preload `ext_load_code` — un-bundled multi-file packages and their
  `node_modules` load exactly as in Node: relative siblings, package.json `main`, cache,
  circular partials, `MODULE_NOT_FOUND`), `src/hosts/ggsVscodeShim.ts` (the same `vscode` shim bundled as the IIFE ggs-node evaluates when a package's entry is a frame program — ggs-node's own frame-program host; a backend command's arguments cross JSON at both hops, which has no `undefined`, so its dispatch restores a top-level `null` arg to the `undefined` the caller passed — handlers branch on `arg !== void 0` (claude-code's `editor.open` computes its column that way), and the placeholder args the host's `claudeChatRun` sends landed as `null` and threw in Boa; frames need no restore, postMessage's structured clone keeps `undefined`), `src/hosts/nodeShims/` (the Node builtins, one file per builtin — path/events/util/os/fs/crypto/process with index.ts composing the module table; Buffer, the process internals and streams in shared/processSurfaces/stream — `path`,
  `os`, `events`, `util`, `fs` over the preload and the workspace-confined bridge, `Buffer`,
  `process`; real implementations for what a frame can serve — `child_process` through the
  host bridge, `nodeShims/processSurfaces.ts` + `shared.ts`, and `stream` —
  `nodeShims/stream.ts`, Readable / Writable / Duplex / Transform / PassThrough with
  `pipe`, `pipeline` and async iteration — call-time failures for what it cannot
  (`net`), each reported to the extension host log, so a `require` of them never kills
  an activation),
  `src/features/extensions/extLog.ts` (the extension host log: one record of every extension-platform
  anomaly — activation failures with their stacks, command / provider / listener
  exceptions, failed host requests, each unsupported VS Code API a package reaches for —
  into the Output view's "Extension Host" channel and `~/.ggs/logs/ext-host.log`, at the
  `extensionLogLevel` setting's threshold; the `extensions.showLog` /
  `extensions.openLogFile` commands),
  `src/features/extensions/claudeChatInject.ts` (the host's Claude Code chat driver behind
  `ggs.claudeChat.*`: the composer typed into and sent, the turn interrupted, the model
  picker chosen, the AskUserQuestion card answered — `answerChatQuestion` over the
  `pickChatQuestion`/`submitChatQuestion` split — the permission card answered, the
  permission mode set, and the Account & usage bar collapsed through its own toggle — the
  page's own DOM, same-origin),
  `src/features/editor/editorDiagnosticsView.ts (the rendering half) + the store in src/features/extensions/editorDiagnostics.ts` (the diagnostics store: the host's
  `languages.createDiagnosticCollection` entries land as CodeMirror squiggles in the open
  editors) + `src/features/editor/editorDiagnosticsView.ts` (the CodeMirror half, loaded with the editor
  suite so the lint library stays off the first-paint bundle),
  `src/features/extensions/treeView.ts` (the generic tree view host — the sidebar
  surface `contributes.views` declares and `createTreeView` feeds),
  `src/features/extensions/contributions.ts` (manifest contributions merged into the workbench; the manifest
  shapes VS Code accepts — `configuration` as object or array, `keybindings` as object or
  array, views with `type: "webview"` — normalize on read; and VS Code's **submenus**:
  `contributes.submenus` declares a menu under its own id and a `{ submenu: id }` placement
  opens it (2026-12-01, the owner's report: the Antigravity view was missing buttons — the
  `submenu` shape was not read, so such a placement named no command and was skipped as
  undeclared, the "More Actions..." button beside New Conversation was gone, and so were the
  editor's and the terminal's context submenus). `resolvedMenuEntries` answers a placement as
  a command or a submenu (`kind`); a `navigation` submenu is the title bar's own icon button
  (`titleActionButton`, the submenu's icon) opening its items below itself — resolved at each
  click, so their `when` clauses read the context as it stands then (the account rows follow
  a `setContext` key the extension flips while the view is open); a context menu's is a
  nested submenu; a submenu with no visible item is not placed at all, and one naming an
  undeclared id is dropped. `menuEntriesFor` lays a menu's body out as VS Code does — a
  separator between primary groups, each command's keybinding and enablement — the form every
  title bar's "…" menu opens); the surfaces it
  reaches into: `src/workbench/statusbar.ts` (extension items), `src/workbench/panel.ts` (the Output view's
  channel dropdown), `src/platform/ui/` (`progressToast`)
- Backend: the `ggs-ext` crate (`src-tauri/crates/ggs-ext/`: `store` — the install /
  upgrade / uninstall engine and the bundled-package scan over roots the app resolves;
  `vsix` — `.vsix` unpack, the JSONC manifest reader (comments and trailing commas, the
  tolerance VS Code's own reader applies) and `resolve_node_binaries`, the backend
  derivation; `page` — the `ggs://` serving core, composing the page bootstrap into
  every HTML page (`page_boot.js`); `webview` — the loopback-only, token-confined document
  and package-asset host behind `ext_webview_document`, for outer pages whose nested iframe enforces
  `frame-ancestors`; its per-upstream proxy listeners also serve the staged documents (the
  page and its nested agent page share one origin — `document_response` answers
  `/webview/<token>` and `/asset/<token>/…` on either listener), and `parse_loopback_asset` /
  `loopback_asset` answer the remote copy's `__loopback__/<port>/<path>` package-asset path
  off this process's staged listeners alone (`remote_host::ext_asset`; the desktop's own
  `ggs://` pages never take that branch); `fsapi` — `ext_fs`'s workspace-confined core and the
  pages' revision/window byte services; `log`; `loadcode` — the package's bounded
  loadable-code map the frame's CommonJS loader resolves against; `nodeenv` — the Node
  environment facts the frame's `os`/`process` shims carry), behind the
  `src-tauri/src/cmd_ext.rs` adapters (the `#[tauri::command]` halves, the
  `~/.ggs/extensions` resolution and its one-time migration, the bundled-root discovery
  — git-graph-rs, `ext_install_bundled`'s id — and the `ggs://` protocol registration
  over tauri's asset resolver; P3-9 of docs/architecture-restructure-plan.md),
  `src-tauri/src/ext_gallery.rs` (the marketplace commands over the `ggs-ext` crate's `gallery` engine: Open VSX search, icon fetch and
  download-and-install over ureq, origin-confined, a marketplace package installing
  through `cmd_ext`'s ordinary VSIX path),
  the `ggs-providers` crate behind `src-tauri/src/cmd_providers.rs` (the AI provider bridge: the provider store under
  `~/.ggs/ai-providers.json`, the AES-256-GCM key sealing under a master key derived
  from the machine's identity, the
  built-in presets — official / DeepSeek / Zhipu GLM / Moonshot Kimi / custom, each
  flagging whether it can run keyless — `provider_usage` (the usage curve's data: the
  redirected Claude state's session transcripts `~/.ggs/claude/projects/**/*.jsonl`
  beside every official account's `~/.ggs/claude-accounts/<id>/projects/**/*.jsonl`,
  aggregated per UTC hour over the last 31 days,
  tokens only) and the
  spawn-time environment `ext_process` injects into the bridged backend through its
  registered spawn-env sources — the composition root's wiring, so the two modules do
  not name each other; and `compat.rs`, the third-party compatibility relay
  (2026-10-23: Claude Code 2.1.154+ puts `role: "system"` entries mid-`messages[]`,
  which strict gateways and the Qwen chat templates behind NewAPI reject with
  `System message must be at the beginning`; since 2026-11-16 the relay is also the
  credential seam — the owner's direction: once the user has set the key it must not
  be readable, anti-abuse protection): every third-party profile's `ANTHROPIC_BASE_URL`
  points at the loopback relay from `backend_env_for` crate-side — one listener per
  process, an unguessable route token per upstream+credential+fold — that folds the
  system entries into the adjacent user turn as `<system-reminder>` blocks (per the
  profile's `foldSystem` switch), strips the placeholder `x-api-key` /
  `authorization` pair and injects the profile's real key upstream-side, and streams
  every other byte, SSE included, through verbatim; the spawn env therefore carries
  the relay's URL and the `ggs-managed` placeholder where the endpoint and key used
  to ride, and nothing the engine spawns inherits anything stealable),
  `src-tauri/crates/ggs-text/src/grammar.rs` (the TextMate-grammar loader: `.tmLanguage` plists and
  `.json` grammars converted to Sublime syntax and added to the rope viewer's syntect set), the `ggs-ext` crate's `process` module behind `src-tauri/src/ext_process.rs` (the process extension host: eager
  start at boot and install, lazy start on first command as the fallback, `initialize`
  handshake, `runCommand`, crash isolation, remembered status (start count, last error),
  stop on uninstall and at app exit; a `node` backend runs on the bundled `ggs-node` (the
  default) — off the main thread, with the backend's own `ggs.hostRequest`s forwarded to
  the workbench as `ext-host-request` events — or, under the `GGS_REAL_NODE=1` opt-in, on
  the real Node runtime plus `node-host.cjs`; `resolve_node_binaries` (cmd_ext) derives a
  backend from a package's engine `.node` (real-Node host), its `package.json` `main` when
  native binaries are present, or — loadable code the sandboxed frame cannot host — an
  oversized entry, or a qualified `http.createServer`-class or `crypto.createHmac`-class
  call anywhere in the package's `.js`/`.cjs` surface (2026-10-01: the scan reads the
  whole loadable tree, not the entry alone — Claude Remote 0.2 moved its server into
  `server.js` and the entry-only scan left the package `backend: null` in a frame that
  could not even resolve its siblings; 2026-10-11: the crypto constructors the frame's
  shim refuses joined the rule — Claude Remote 2.0 dropped its LAN server and crossed no
  route until `crypto.createHmac` derived its backend, while `createHash` and the randoms
  stay off the list because a frame serves them)),
  `src-tauri/crates/ggs-node/src/` (`ggs-node`, the `node-runtime` feature's
  pretend Node runtime sidecar — the default `node`-backend host: Boa on one JS thread fed
  by a job queue — protocol requests, timers, child-process events, the activation — a CommonJS `require`
  confined to the package root (`require.rs`), real `fs`/`path`/`os`/`child_process`
  builtins over std (`builtins/`: `mod` the registry, `fs`, `path`, `os` — including a
  real `networkInterfaces()` over if-addrs (2026-10-01: Claude Remote's pairing QR needs
  the machine's true LAN addresses; the prelude's empty stub is gone), `child` (a
  child's exit waits at most 2 s for its pipes to drain — a grandchild holding them
  open never again withholds the exit), `net`
  the TCP sockets and the HTTP(S) client under the prelude's `net` / `http` / `fetch`
  (at most 1024 live sockets, two threads each — a LAN listener sheds the rest; a
  refused thread spawn fails its socket, never the accept thread),
  `core` the prelude natives — the crypto ones in Node's own shapes since 2026-10-01:
  PBKDF2 (sha1/256/512, string or Buffer password), AES-128/192/256-GCM whose `update`
  answers as it goes over the GCM counter stream with encodings honoured and AAD read
  at its byte offset, and Buffer's base64/base64url codec; bytes cross as typed arrays,
  the old base64-string hop hung on a 600 KB message — `support` the shared helpers), `alloc.rs` the size-class
  free-list global allocator the `ggs-node` binary installs (a bundle load is millions of
  small allocations, a third of its parse+compile time in Windows `HeapAlloc` round trips
  alone; the JS thread keeps lock-free per-thread lists, other threads share one guarded
  pool), the JS prelude's
  Buffer/EventEmitter/util/`vscode`-stub (`prelude.js`), the N-API host a package's
  `.node` loads through (`native.rs` the loader, `napi_host.rs` the `napi_*` surface —
  its handle arena honours N-API's scopes: a callback, a threadsafe delivery, the
  registration and every explicit scope release what they created, an escapable scope
  keeps one slot below its mark, a settled deferred is freed, and every export runs
  under `catch_unwind` because a panic may not unwind out of `extern "C"`; before
  2026-10-04 the arena only grew, rooting every argument and result an addon touched
  for the process's life; 2026-10-27, the async-work family serves napi-rs 3's
  `AsyncTask` — the seam git-graph-rs 1.1.0's engine binding rides: `execute` on a
  host-spawned runner thread, the `complete` half queued for the owning JS thread and
  delivered beside the threadsafe calls (`drain_async_completions`, in the run loop
  and the blocked request's settle loop; before it, every async export of the 1.1.0
  engine failed at `napi_create_async_work` and the extension found no repositories),
  `napi_delete_async_work` legal from inside `complete` — the runner copies what it
  needs at spawn and never touches the work again; and `napi_get_cb_info` pads the
  caller's argv buffer with `undefined` to its full size, Node's own behaviour (v8
  answers `undefined` past the argument count) that napi-rs 3's unconditional
  `cb.get_arg(i)` depends on: an omitted trailing `Option<T>` reads `undefined`, never
  the buffer's null placeholder) — and the dispatch: launcher → `ggs.onRequest` →
  `exports.dispatch`; stdout is the protocol, package code writes through `ggs.log`
  only. The run loop's crash-proofing (2026-10-04): the JS thread runs on a 64 MiB
  stack reservation with the native stack guard armed; every step that runs package
  code — a job, a timer, an addon completion, the promise jobs, the activation poll —
  runs under `contained` (`catch_unwind` + the VM unwind + the N-API arena release),
  and the state drops before the context however `js_main` leaves; and
  `collect_on_external_pressure` collects the heap when the allocator's live large
  blocks (`alloc::large_live_bytes` — strings, buffers: memory Boa's box-counting pacing
  never sees) grow by half their post-collection watermark, 64 MiB at least — a
  git-graph session's results and claude-code's payloads used to pile up by the
  gigabyte before a collection ran; `examples/boa_bench.rs` the
  scratch parse/compile benchmark — `boa_bench <bundle.js> [parse|compile|lexer|read]`),
  `src-tauri/vendor/` (the patched Boa 0.21.1 crates the sidecar's parser and
  compiler run through, plus the patched wry 0.57 — its per-backend
  `Object.defineProperty(window, 'ipc', …)` injections gained `writable: true,
  configurable: true` (2026-12-01: the script runs in EVERY frame and a frozen,
  non-configurable `window.ipc` crashed any extension page whose bundle declares a
  top-level `var ipc` under strict mode — Antigravity's main.js died whole on
  "Cannot assign to read only property 'ipc'" and the panel showed "Couldn't load
  this view"; `src-tauri/src/window.rs`'s `wry_ipc_patch_drift_tests` fails the build if a
  vendor refresh loses the flags; retire the fork when upstream wry carries the fix) —
  wired by `[patch.crates-io]` in `src-tauri/Cargo.toml`; the
  semantic diffs against crates.io are one match arm each, marked with GGS-patch
  comments: `boa-parser` lets a contextual keyword name a class expression —
  `var e = class of extends Error {}` ships inside real bundles and the stock parser
  dropped the name; `boa-ast` makes the scope-index visitor count a class constructor's
  function scope, without which `constructor(a = 1)` aims parameter locators one
  environment short and `new` panics; `boa-engine` balances the logical-assignment
  locator pair — a short-circuit `x ??= v` stranded its pushed locator and the next
  locator write hit the wrong binding — and degrades a poisoned `PutLexicalValue`
  (the known `Function`-constructor miscompile) instead of killing the JS thread; the
  grammar and semantics are pinned in `src-tauri/crates/ggs-node/tests/it/vscode_shim_boa.rs`, the compile semantics
  end-to-end in `src-tauri/crates/ggs-node/tests/it/node_runtime.rs`; retire the fork when upstream carries the
  fixes. Crash-proofing patches (2026-10-04, same marking): `boa-parser`'s
  `stack_guard.rs` is the native stack guard — the embedder arms it at the top of its
  JS thread with that thread's stack size, the parser's recursion hubs
  (`AssignmentExpression`, `UnaryExpression`, `Statement`, `StatementListItem`) fail
  as a `SyntaxError` once two thirds of the stack is used (the last third is the
  unguarded scope-analysis / bytecompile / drop passes' over the same tree), and
  `boa-engine`'s `check_runtime_limits` (every call), `JSON.stringify`'s
  `serialize_json_property` and `flat`'s `flatten_into_array` throw a catchable
  `RangeError: Maximum call stack size exceeded` with an eighth left — before it, a
  hundred nested closures or a 700-deep array handed to `String()` overflowed the
  native stack (0xC00000FD, the backend gone); `boa-engine`'s `SimpleJobExecutor` pops
  its batch one job at a time and lets a failing job fail alone (upstream `clear()`ed
  every queue on the first error, stranding every pending `await` in the program); and
  `Context::vm_checkpoint` / `unwind_vm_to` put the VM back at rest after a panic the
  embedder caught mid-run (the abandoned frames stayed pushed, charged against the
  512-frame budget, with the environment and realm still swapped to the dead frame).
  Performance patches ride along (2026-09-27, same marking), taking Claude
  Code's 3 MB bundle from 13.2 s of activation to under a second end to end:
  `boa-ast`'s `Scope` carries a name→index map (with a negative-cache sentinel for
  free variables) beside its binding vector — every by-name lookup was a linear scan,
  and a real bundle's scope analysis and bytecode generation resolve identifiers
  millions of times; `boa-ast`'s `SourceText` grew `reserve` and `boa-parser`'s
  `Source` carries a `len_hint` (`from_bytes`/`from_utf16`) that the parser hands to
  the lexer cursor before the first character — the source collector otherwise grows
  by doubling, every growth a full memcpy of the text gathered so far; `boa-engine`'s
  `Script` compiles the module wrapper through the real escape analysis FIRST — register
  locals are plain register `Move`s, and a `for (let …)` loop stops allocating a
  per-iteration environment (2026-09-28: a microbench loop -40%, calls -34%) — with two
  compile-time guards falling the module back to `parse_all_bindings_escaping` (every
  binding in its environment, the mode ggs-node used before): a binding used before its
  declaration point (`TRIPPED_UNINITIALIZED_LOCAL` — Boa 0.21.1 bakes a static TDZ throw
  into such a site, wrong for every use that runs after initialization; claude-code's
  bundle trips it, real bundles carry those sites) or a register file deeper than
  `REGISTER_LOCALS_LIMIT` (4096; the VM stack limit is 10 240 slots shared by every frame
  and one huge frame reads past the checking point) — and parks a large script's compiled-out AST in
  `free_released_sources` instead of dropping it inline (tearing down a bundle's tree
  is millions of frees; the embedder frees it at idle), memoizes `Sym`→`JsString`
  inside a `JsStringMemo` scope (scope analysis and codegen resolve the same few
  thousand names millions of times), and `bytecompiler`'s declaration sets are hash
  sets (the membership tests were quadratic in a bundle's top level); `boa-parser`'s
  lexer cursor peeks through a ring (the old array `rotate_left`ed on every consumed
  character — ~30% of the lexer's time over a bundle); `boa-engine` also carries the
  module bytecode cache (`vm/bytecode_cache.rs`): a compiled wrapper's whole tree
  crosses as a bincode mirror whose scopes are one FLAT table — each distinct scope
  once, `Rc`-deduped, ancestors first (a recursive mirror expanded claude-code's
  25 thousand shared chains into a serialize that never finished) — and whose source
  text is written ONCE (every block's `SpannedSourceText` is an `Rc` clone over it
  with its own span; the naive per-block copy was the full 3 MB per function), and
  `Script::from_compiled` runs the rebuilt tree without parsing; ggs-node's `require`
  keys the blob by the source's SHA-256 under `~/.ggs/cache/bytecode/` (claude-code:
  parse 257 ms + compile 65 ms become one 29 MB read at 57 ms — cold activation
  0.79 s, warm 0.41 s; any decode failure falls back to a normal compile; 2026-10-28,
  the WRITE the 2026-10-01 panic-fallback restructure dropped is restored inside
  `compile_and_run` — since then only the prelude and the vscode shim ever cached, and
  every bundle re-parsed on every backend start; git-graph-rs 1.1.0: first command
  502 ms cold → 386 ms warm, the write itself 27 ms). The INTERACTIVE host requests —
  a message box, a quick pick, an input box — ride `__ggsHostRequestAsync` (same day):
  the shim's `request` surface gets a promise the reader's `Job::HostAnswer` settles,
  and a runCommand whose handler still pends on the user is PARKED with its reply
  (`poll_parked_commands`, the run loop's pass) instead of holding the JS thread
  through `settle`'s budget — before, one standing toast (git-graph-rs's version box)
  queued every later command of the backend behind its 30 s block;
  node_runtime
  runs with the AST optimizer off (its one constant-folding pass is a full extra tree
  walk for what a minifier already folded) and installs `node_runtime/alloc.rs` as the
  sidecar's global allocator. Command registrations cross as one batch —
  `vscodeApi` queues an activation's `registerCommand` calls and every host flushes
  once the activation settles (`__ggsFlushRegistrations`; `extHost.ts`'s
  `commands.registerBatch` serves it) — each separate registration paid its own pipe
  round trip, and claude-code registers 31 on activate. `GGS_PHASE_TRACE=1` (phase
  timing, including the lexer/parser vs scope-analysis split), `GGS_TRACE_BOOT=1`
  (activation milestones), `GGS_OPCODE_STATS=1` / `=time` (per-opcode instruction counts,
  and per-opcode owned time — the interpreter-side diagnosis; claude-code's activation
  spends its execution in `Call` frames, property paths and the per-instruction dispatch
  floor) and `boa_bench` measure it all; keep the scope index fed
  if any binding-creating path changes), and the sidecar builds through its own `[profile.ggs-node]` — the release size
  diet with unwinding panics, because third-party JS must degrade its own miscompiled
  closures, never abort the backend (`scripts/prepare.mjs` builds it that way),
  `src-tauri/crates/ggs-proto/src/lib.rs` (the `ggs-ext/1` wire
  protocol, shared with plugin binaries), the `ggs-ext` crate's `routing` module (which of the
  instance's frontends answers a backend's `ggs.hostRequest` — `main`, or ONE remote
  session `remote/<n>` (the Relay's `x-ggs-frontend` header, believed only from the
  Relay's webview; through a Hub these are different people, and one user's click must
  never land in another's page): every webview panel and view request goes to the
  desktop window (`WEBVIEW_HOME`, 2026-10-12 — one live page per instance, which a
  remote workbench shows as a live copy, module 19's webview streams: before, a webview
  followed whichever frontend last resolved or messaged it, and the other side's Claude
  chat froze) — except the per-frontend webviews (2026-10-18, the owner's direction:
  the remote and the PC are different sizes — the git graph can be a phone page on the
  remote and a PC page on the desktop, no scrollbar sync needed —
  plan §22.9): extensions the curated set `per_frontend_webviews` names (Git Graph alone
  today; the ids live in Rust, cross to `src/` only as `ExtInfo.perFrontendWebviews`)
  get their own page in EVERY frontend, and the backend's webview traffic
  (`webview.postMessage` / `webviewView.postMessage`, a panel's `setHtml`) mirrors to
  exactly the frontends that registered a live page of the stream (`ext_webview_hosted`,
  per stream, swept when the session ends), each mirror named by its `frontend` field and
  carried by that session's link alone — a copy's watchers never carry another page's
  traffic; a panel's html rides the journal behind its create, so a late frontend's own
  page boots —, else the frontend whose call is in flight, else the composition root's
  policy, the Relay then handing a session's request to that session only; plus the
  compacted registration journal — commands, `setContext` keys, providers, views,
  status bar items, and the live panels' create args (with the latest html delivered
  while each lives) — that a frontend attaching to a
  running backend replays through `ext_process_registrations`, and that the
  `ext-host-state` event mirrors live into every frontend but the serving one (a
  panel's create / title / reveal / dispose among them, with the `caller` whose click
  caused it; the desktop's own tab close crosses as a mirrored dispose); and since a backend bakes its webview asset URLs from whichever frontend served
  its activation, every frontend rewrites those roots to its own before rendering
  (`extHost.ts`'s `localizeAssetRoots`); 2026-10-11: a remote page never saw
  claude-code's activation-time `setContext`, so its Claude Code container stayed
  hidden, and a remote "View Git Graph" opened on the desktop), `src-tauri/crates/ggs-ext/src/page_boot.js` (the
  `acquireGgsApi()` bootstrap the protocol composes into served pages),
  `src-tauri/src/ext_child.rs` (the frame host's child processes, over the `ggs-ext` crate's `child` engine: one `ext_child_spawn` +
  stdin/kill follow-ups per spawned tool, stdout/stderr streamed as base64 `Channel` events,
  every handle killed at app exit and on extension reload — the real process surface a
  sandboxed frame cannot have, which `nodeShims.ts` maps onto the Node `child_process`
  shapes; the sync variants stay call-time failures, a frame cannot block its loop)
- The packer lives in the extension's own repository (its `studio/` —
  `build.mjs` the packer, `bundle.mjs` the page-bundle builder, `config-stdin.js`,
  `vsix.mjs` the zip writer, `stubs/` the bundle stubs, plus the two in-page bridges); the
  app tree carries no plugin code, and no build step of this repository runs the packer —
  the package arrives here as the marketplace's VSIX (or a hand-picked `--vsix`).
- Build: `scripts/prepare.mjs` (fetches the bundled packages from the marketplace —
  Open VSX per architecture; `--vsix <path>` / `GGS_BUNDLED_VSIX` bundles a ready-built
  VSIX as-is, outranking the registry for git-graph-rs)
- Tests: `tests/extensions.test.ts` (pages, the process dispatch, the real-Node remote
  handle routing), `tests/providers.test.ts` (the provider bridge's frontend half: the
  store client's seam contract — the key travels only inside `provider_save`, never
  back in a `provider_list` — the sidebar chip and its quick pick, the Model Providers
  page, the usage curve's ranges and hover breakdown, and the chat pane gate's two
  states — the set-key page that saves into `provider_save`, the usage strip after),
  `tests/claudeChatInject.test.ts` (the
  host's chat driver against a stand-in composer: type, send, interrupt, the model
  picker, the AskUserQuestion card, the permission card and the permission-mode menu),
  `tests/editor.test.ts` (the extpage tab), `tests/contributions.test.ts` (the manifest
  contributions: `when` clauses, the title-bar icons, submenus — the placement, the layout
  with its separators and keybinding, the account row read at each click, the dropped and
  self-placing ones), `tests/workbenchLifecycle.test.ts` (the webview view's title actions
  and "Open in New Tab": the submenu button beside the contributed ones, the page's move into
  its tab and back — the frame that receives the extension's html and title, the resolves
  and visibility notes, a background tab — the rebuild that keeps the tab, the uninstall that
  closes it, the own-tab-opener dedupe),
  `tests/editorServices.test.ts` (the diagnostics store and the document-formatting
  registry, booted through the frame bootstrap),
  `src-tauri/crates/ggs-node/tests/it/node_runtime.rs` (the pretend Node runtime: a package's JS entry served
  over `ggs-ext/1`, the process-host chain over the bundled `ggs-node` sidecar, a NAPI
  addon answering under ggs-node, the installed extension's whole activation),
  `src-tauri/crates/ggs-node/tests/it/runtime_compat.rs` (the real-extension Node
  compatibility contracts: timer handles and `unref`, same-path `path.relative`, async
  read-stream iteration, append-mode `FileHandle.writeFile`, and `FormData` multipart bodies),
  `src-tauri/crates/ggs-node/tests/it/vscode_shim_boa.rs` (the Boa define-op repro bed
  for the ggs-node `vscode` shim),
  `scripts/probes/claude-code-live-check.mjs` (the live claude-code check: the backend on
  ggs-node (or `--host real-node`), its commands, the chat webview mounted, the IDE MCP
  server up — the server read off the backend process's own LISTENING socket, the Output
  line being batched and not worth waiting for; the chat page is a same-process srcdoc
  context, so the frame probes read both CDP sessions and execution contexts (2026-10-02:
  a session-only scan reported the new-session page blank forever while it rendered fine);
  `--screenshot` saves the workbench),
  `scripts/probes/claude-code-sandbox.mjs` + `scripts/probes/fake-claude-server.mjs`
  (the logged-in claude-code sandbox, no account and no real network: the fake server
  answers `/v1/messages` (streaming), `/api/hello` and `count_tokens` on the loopback,
  the "login" is a fake API key, and `CLAUDE_CONFIG_DIR` relocates every bit of Claude
  Code's state into `target/studio/claude-sandbox/` — `~/.claude`, `~/.claude.json` and
  the keychain are never touched; the workspace is a clone of a **fake git remote** — a
  seeded bare repository (a merge, a remote-only branch, tags) served by `git daemon` on
  the loopback with receive-pack on, so git-graph-rs's remote branches, tracking state
  and fetch are all testable and all hermetic; the clone sits one commit ahead and two
  behind, and the probe verifies the plugin's fetch moved origin/main to the seeded head;
  the probe pre-flights the bundled CLI against the fake server, then boots the app under
  `tauri dev` straight into the dev harness's sandbox pass (lib.rs's dev-only
  `GGS_DEV_HARNESS` boot hook does the navigation; the harness streams its rows back over
  `write_file`, WKWebView having no CDP) and writes
  `target/studio/claude-sandbox-report.{md,json}`: the measured rows (chat open, warm
  reopen, new-session page, a real conversation send→reply against the fake server, the
  git-graph view over the seeded history, the fetch) plus the process tree's memory.
  `--keep` leaves the app open for interactive testing — chat freely, every reply is
  local, fetch and push land on the fake origin; `--no-harness` opens the plain workbench
  (unbounded until Ctrl-C — the fake remote must not die mid-testing); `--cli-only` stops
  after the pre-flights),
  `scripts/probes/git-graph-live-check.mjs` (the live git-graph-rs check: ggs-node with
  the engine `.node` loaded, the view rendering, settings pushing through),
  `scripts/probes/git-graph-menus-live-check.mjs` (the live git-graph-rs menu check: every
  contributed menu placement — the SCM header button, the "..." entries, the Pull, Push
  submenu, the explorer/editor/tab/change-row context menus — plus every palette command
  run with its observable result)

### 13. CAN Trace Analyzer

The CAN Database viewer is the analyzer's sibling: a `.dbc` opens in `src/features/dbc/dbcView.ts` —
the message list (filter by name or id), the picked frame's signals and comments, and the decode
panel that feeds the backend `dbc_decode` a frame id plus payload hex and reads the physical
values back (byte order, scaling, multiplexing and `VAL_` labels all honoured). The parser and
decoder live in the `ggs-dbc` crate; `dbc_open`/`dbc_decode`/`dbc_close` are the commands, the
documents held in `ggs_dbc::DbcState`. The Text button swaps the tab to the file's editable text
form — the same one-button journey the CAN trace and the data table take.

CANoe's Statistics window and graphics window in one view: `.blf` / `.asc` traces parsed in
the backend, rendered asynchronously — per-channel counts, bus load, per-identifier cycle
times, frame-loss blame, raw frame browsing and SVG charts. Both pages carry a two-row
compact toolbar at every width — the command row over the filter row, never a third
(2026-10-19, the owner's direction: at most two rows of buttons on top, laid out compactly,
adapting to different screen sizes): wide the
desktop dashboard and its sashes with every action visible, under 600 CSS
px of the view's own width the narrow form — the toolbar's two rows at phone heights, flat
inset cards, two-line rows, the charts at the compact viewBox, a coarse pointer's taller rows,
a finger's drag with momentum, and the bottom action sheets the ⋯ overflow and the messages
sort open.

- Frontend: `src/features/can/canLogView.ts`, `src/features/can/canRawView.ts`,
  `src/features/can/canChart.ts` (the SVG charts; `vbw` draws the narrow form's denser
  board, the measure cursor answers a finger's press), `src/features/can/canLayout.ts`
  (the responsive layer: the width watch that spells `data-compact`/`data-pointer` on the
  root, the coarse-pointer fact, `attachTouchScroll` — a finger's drag feeding the row
  model with momentum — and `CanActionSheet`, the bottom sheet)
- Backend: `src-tauri/crates/ggs-can/src/lib.rs` (parsing, statistics, blf↔asc conversion)

### 14. Performance Lab

Measurement is a feature. Sizes, boot stages, open-folder phases and theme contrast are
measured and written to `metrics.json`. Size budgets are gone (removed 2026-09-15); the
performance gate lives in `src-tauri/tests/it/perf.rs`.

The **Module Self-Tests** are the in-app half of the test story: one click (Help → Run
Module Self-Tests, or the `help.selfTest` command) opens a report page that runs every
module's declared checks — grouped in module-map order — and streams pass / skip / fail per
check. Structural checks (a button exists, its menu entry and palette row construct, its
enablement answers) always run; live execution is limited to an explicit safe set (view
switches, toggles, pure helpers) so a click in a real session never writes, spawns or
dialogs. The runner (`src/features/selftest/selftest.ts`) times and streams each check with a per-check
timeout; the suites (`src/features/selftest/selfTestSuites.ts`, a lazy chunk) declare the 17 module groups;
the page (`src/features/selftest/selfTestPage.ts`) renders and copies the report. The same suites run in CI
against the scripted backend (`tests/selfTest.test.ts`), so the in-app click and CI assert
the identical checks.

- Frontend: `src/features/selftest/selftest.ts` (the self-test runner: classification, timing, per-check
  timeout, the Markdown report), `src/features/selftest/selfTestSuites.ts` (the 17 module groups' checks, a
  lazy chunk), `src/features/selftest/selfTestPage.ts` (the report page: streaming rows, per-module re-run,
  copy report)
- Backend: `src-tauri/src/measure.rs` (headless `--measure` probes),
  `src-tauri/src/stage_bench.rs` (launch-stage timing), `src-tauri/tests/it/perf.rs`
  (synthetic repository benchmark; `GGS_PERF_FILES` sets the size, CI runs 20 000)
- Tooling: `scripts/measure.mjs` (sizes + probes + the boot-bench cold-start stages,
  folded into `metrics.json`'s `perf.boot` key; the size keys include `firstPaintJs`
  from `dist/first-paint.json`),
  `scripts/probes/boot-bench.mjs`
  (end-to-end startup latency of the release exe), `scripts/probes/cdp-console.mjs` /
  `cdp-probe.mjs` / `cdp-trace.mjs` (live inspection over WebView2's CDP port),
  `scripts/probes/verify-can-scroll.mjs` (drags a live CAN raw view to its scrollbar's
  bottom and verifies the tail rows are really visible in the layout),
  `scripts/probes/verify-indexed-view.mjs` (the same for the indexed viewer: mount time,
  first text, drag latency), `scripts/probes/run-scroll-harness.mjs` (the harness's
  `?scroll=1` scenario — every scrolling surface through the wheel, the page keys and the
  drawn scrollbar — in headless Edge over CDP, against the dev server),
  `scripts/probes/run-full-harness.mjs` (the harness's `?full=1` scenario — every
  module's self-test checks plus the git-graph-rs and claude-code passes: install state,
  backends, every declared command, the contributed menu placements, the Git Graph view
  rendering, the claude chat mounting; headless over the dev server the extension phases
  skip under the mock — the full pass runs in-app under `tauri dev` through the dev-only
  Help → Open Dev Harness entry, the any-platform equivalent of the Windows CDP live
  checks; repository-mutating commands stay structural there, their execution belongs to
  the temp-repo probes),
  `scripts/probes/extension-pages-check.mjs` (the `?pages=1` compatibility pass: an
  isolated HOME and extension store, real sample documents, and every declared command
  and custom editor of Kimi Code, Google Antigravity and Office Viewer classified; account
  sign-in, paid activation, real model turns and the agy server's unimplemented RPCs are
  explicit skips; `--only` narrows a pass, `--direct` uses the built debug app),
  `dev/dev-harness.html` (the two-mode harness: real Tauri IPC under `tauri dev`, or the
  scripted fake backend under `npm run dev:vite`; the `?full=1` pass gained a sandbox
  mode — `?sandbox=1` runs a measured claude-code conversation against the local fake
  Claude server, `?quick=1` skips the module sweep and the git-graph pass for a
  claude-only run, and `?reportFile=`/`?report=` stream every row out as it lands, over
  `write_file` (the primary channel — no webview fetch policy can eat it) and an HTTP
  POST; `scripts/probes/claude-code-sandbox.mjs` drives it through lib.rs's dev-only
  `GGS_DEV_HARNESS` boot hook, which navigates the window there and keeps it awake —
  macOS suspends an occluded WKWebView's timers, which stalls the pass's bounded waits)

### 16. Symbol MCP Server

The `ggs --mcp <repository>` mode: the persistent symbol index and the Code Analysis
engine served to AI assistants over the Model Context Protocol (newline-delimited
JSON-RPC 2.0 on stdio; headless — no window is ever created). The tool surface is a
progressive-disclosure ladder built for token economy (redesigned 2026-09-30): a model
must understand a project it cannot load without ever being handed a flood.
`project_overview` draws the whole picture in one bounded answer — totals, the language
and kind mixes, the top directories with file/symbol counts, the hub files and hub
names, the heaviest module edges, the dead-code count; `directory_tree` walks the
folder hierarchy with per-directory counts, children ranked by symbols and each level
capped at `top` rows; `file_outline` opens one file's declarations with the containers
the flat listings never showed (it replaced the flat `symbol_tree`, whose 4000-line
dump was the flood the redesign removed). The point tools stay — `symbol_lookup`,
`symbol_references` (the occurrence-narrowed scan), `search_symbols`, `read_file` (a
line-windowed file reader, path-confined to the repository), `search_text` (the
workspace text search), `index_status` — plus module 17's reports and the
comprehension tools (2026-11-24, the owner's direction: the MCP must make the code
easy for an AI to understand, on the nine volumes' own results): `symbol_context`
(one symbol understood in one call — the declaration's location, span and spelling,
its container, its callers and callees over the store's own relation engine, and for
class-like kinds the bases, derived classes, members and the body's first lines —
`bodyLines` caps the window, `path` disambiguates same-named declarations) and
`file_dependencies` (one file's import edges resolved to the workspace files they
name, the package imports counted beside); `analysis_dead_code`, `analysis_security`,
`analysis_import_graph`, `analysis_import_cycles` and `analysis_module_graph` read
the volumes directly too — no engine build behind any of them (the module graph folds
the store's `dependency_facts` through the same `module_overview` the page rides,
since 2026-11-25) — while `analysis_call_graph`, `analysis_call_path` and
`analysis_metrics` stay engine-backed
(their cross-file resolution and measured complexity are tree-sitter's). Every
list-shaped tool speaks one paging contract: `limit` +
`offset`, the exact total in the header, a trailer naming the continuation; the filters
(`path`, `kind`, `severity`, `pathPrefix`) narrow before totals are computed — and no
tool answers a flood (2026-11-14, the owner's direction: MCP returns the top 100, never
a large result): `limit` clamps at 100, and each tool's fold is bounded to the page it
serves — `search_symbols` fetches the store's top-100 matches (the workspace's symbols
are never materialized to show a page), `symbol_references` stores only the window and
counts the rest as they stream (`scan_references_bounded`, prefix-narrowed inside the
scan), `search_text` collects the window from the streaming scan, `analysis_metrics`
selects the ranked top-`limit` through a min-heap while the files stream (one file's
rows plus the big-code-analysis columns in memory at a time), `analysis_dead_code` and
`analysis_security` walk their filters once or twice counting everything and building
only the page's window, `symbol_context` caps each relation ring at 12 rows, and
`analysis_module_graph` pages the overview's module edges with exact totals (no pair
ranking, the heaviest edges previewed in the header). Every call
is logged as one JSON line to `~/.ggs/logs/mcp.log` (rotated past 1 MB), which the
in-app MCP Server page shows. stderr is logs; stdout is protocol only.

- Frontend: `src/features/mcp/mcpPage.ts` (the MCP Server page — the connection snippets with copy
  buttons, the tool catalogue, the recent-call log; listed by module 17's tool registry
  as the Analysis sidebar's sixth entry and hosted in its editor pages, loading lazily
  with them), `src/workbench/mcpBridge.ts` (the Desktop UI Bridge's workbench half: a
  `whenIdle`-started drain timer empties `~/.ggs/mcp-bridge/ui-commands.jsonl` — the
  `ui_open_location` / `ui_show_relation_graph` / `ui_open_diff` tools' queue, one JSONL
  line each, executed by whoever drains it, a hidden window skipping its ticks — and the
  active editor's file, cursor and selection publish (throttled) into `ui-state.json`,
  the `ggs://ui/active-editor` resource's answer; the two halves are the
  `src-tauri/src/mcp.rs` `mcp_drain_ui_commands` / `mcp_publish_ui_state` commands
  behind `src/platform/ipc/mcp.ts`'s typed wrappers)
- Backend: the `ggs-mcp` crate (`src-tauri/crates/ggs-mcp/`: the server loop, the tool
  implementations, the handshake, the call log — headless, no tauri; `ggs --mcp` dispatches
  to `ggs_mcp::run` from the composition root, and the MCP Server page's two commands are
  the `src-tauri/src/mcp.rs` adapters; `protocol.rs` carries the Prompts and Resources
  surface plus the UI bridge's command vocabulary, `p0.rs` the refresh/rename/
  compile-context/git-impact tools, `binary.rs` the CAN/DBC/ELF/DTS/DMP/CSV tools, and
  `src-tauri/crates/ggs-mcp/src/bin/ggs-mcp.rs` the standalone stdio binary the Claude
  Code plugin's `.mcp.json` points at); the index itself is module 5's (the `ggs-index`
  crate's `symbols::store` / `symbols::index`), the analysis tools sit on module 17's
  engine (the `ggs-analysis` crate)
- Plugin: `claude-plugin/` (the Claude Code plugin packaging the bridge: the plugin
  manifest, its `.mcp.json` server entry, six slash commands mirroring the MCP prompts,
  the PostToolUse index-refresh hook, and the `ggs-engineering-brain` skill)
- Tests: `mcp.rs`'s `#[cfg(test)]` module (scratch repository over a temp index home);
  the page's vitest lives in `tests/analysis.test.ts` (it rides the analysis suite)

### 17. Code Analysis

The Code Analysis workbench: an activity bar entry (`Ctrl+Shift+A`) with a sidebar of
five analysis tools plus module 16's MCP Server entry — Module Analysis (the
workspace's cross-file calls as an architecture diagram and a tree:
opened workspace-wide from the sidebar or the palette, or folder-scoped from the
File Explorer — a "Module Analysis" entry on every folder's context menu that
analyzes the picked folder(s) (`analysis_module_overview` takes `scope` / `depth` /
`folders`; one tab per folder set, the scope riding the graphbar as a chip),
a multi-selection of folders unioned and its files passed over (2026-09-29); the
backend decides WHAT the diagram is — since 2026-11-25 `analysis_module_overview`
builds the layered overview purely in memory over the nine-volume store's
`dependency_facts` (module 5's symbol store — no engine build, no disk I/O:
high-specificity symbol references and base-type inheritance edges aggregated into a
scoped, depth-controlled graph, the drill-down scope a directory prefix with
breadcrumbs, iterative Tarjan SCC marking the dependency cycles — back edges kept,
never dropped — Robert C. Martin's fan-in / fan-out and instability per node, and
condensed-DAG topological layers; files outside the scope group into external
context nodes, the connected survivors capped to the top 12 by weight), and
`analysis_module_edge_detail` serves one edge's L2 evidence on demand — the
from-side files' exact resolved imports and call sites (clickable `file:line`),
read only when that edge is inspected; every node a card carrying its kind
(module / file / external), file and symbol counts, ↓fan-in ↑fan-out, its
instability `I=` and the ⟳ cycle marker, every kept dependency an arrow labelled
by its call count (a cycle edge dashed red); the page draws that payload itself —
`moduleDiagram.ts`'s zero-dependency interactive SVG board (2026-11-25, replacing
the mermaid + ELK rendering and with it the last mermaid import): nodes grouped by
the backend's topological layer, one layer a row (a wide layer wraps into balanced
sub-rows), curved connectors with wide invisible hit paths, call-count badges that
auto-hide past 28 edges, the wheel zooming at the cursor, drag panning, pinch via
pointer and WKWebView gesture events, the keyboard panning and fitting, a zoom
toolbar (−/level/+/fit) whose moves glide over 160 ms (skipped under
prefers-reduced-motion), and the board reading the workbench theme's `--vscode-*`
tokens (a theme switch recolors it); a click selects a node or edge and opens the
inspector beside the board — the node's metrics, Depends On / Used By and key
files, an edge's resolved imports and exact call sites (the L2 scan, cached per
edge, "Scanning edge evidence…" while it runs); a background click or the graph
bar's clear chip resets; the right-click menu drills an expandable module in,
opens a file, jumps through the Depends On / Used By submenus (30 neighbours
max, the call count on every row) or copies the path — an edge's menu copies its
pair; double-click drills a module down or opens a file; the header action copies
the backend's mermaid source (still shipped in the payload for exactly that); the
drawing's filter keeps the nodes whose id or label spells the query plus their
neighbours (an edge survives a shared-symbol match too, so the drawing shrinks
with the filter), a cycles-only toggle draws the Tarjan SCCs alone, the focus
("Show Only Related") isolates one node's neighbourhood, and the tree matches
call-site symbols too; the tree collapses
the same data into
module dependencies → file pairs → call sites, children rendering only while expanded),
Complexity & Hotspots, Dead Code, Security Scan (rule-based, no taint tracking) and the
Import Graph (with cycles) — each opening a streamed result page in the editor area. Since 2026-11-24 the reports
split by what their facts need: Dead Code, Security Scan and the Import Graph read the
project volumes' store directly (module 5's `ggs-index` `symbols::sites` masked token
scanner + the store's own catalogue and occurrence lists) and never build the engine —
they answer on any indexed folder instantly, restart included, and each answers under a
store-lock snapshot so the file reads never stall a symbol query; Complexity & Hotspots
streams WHILE a cold engine build parses (the build's per-batch hook,
`ensure_with_batches`, hands every parsed batch's rows to the command, the click's first
answer landing one parse batch in) — the measured shape (complexity, params, nesting)
is tree-sitter's, the volumes do not carry it; Module Analysis reads the volumes'
`dependency_facts` the same way since 2026-11-25 (its overview is store-only —
only an edge's L2 evidence scan touches disk, the from-side files, on demand).
Every page
names the engine build's live `done/total` (boot routes the `studio://analysis-index`
pushes to the open pages) while one runs. The
engine resolves calls by name with receiver hints (no type inference); its honest limits
are stated on the pages themselves. The per-symbol call graph walk and the shortest call
chain remain engine services served to the MCP server (module 16), not a page. The
Module Analysis drawing is the page's own SVG layout over the backend-built
overview payload: the backend decides the layers and the facts, the board lays
the cards out and answers every interaction locally.

- Frontend: `src/features/analysis/analysisView.ts` (the sidebar), `src/features/analysis/analysisTools.ts` (the shared tool
  registry), `src/features/analysis/analysisPages.ts` (the lazy result pages: the streaming reports, the
  Import Graph list, and the Module Analysis page — the store-built overview on the
  native SVG board, its inspector, filter, focus and tree beside it), `src/features/analysis/moduleDiagram.ts` (the Module
  Analysis drawing: the zero-dependency interactive SVG board over
  `analysis_module_overview`'s payload — layered layout, pan/zoom, the zoom
  toolbar, the selection/related/dim states)
- Backend: the `ggs-analysis` crate (`src-tauri/crates/ggs-analysis/`) — `model.rs` the
  compact vocabulary (`Names`, the interned string table; the fixed-size `Sym` and `Call`
  records; the per-site `ResolveClass`), `lib.rs` the engine and the per-symbol call
  graph — the workspace model holds every string interned and **no materialized call
  edges**: a call site stores how its name resolved (one class byte, the old resolver's
  pecking order decided once at derive time) and both graph directions re-derive the
  targets from that record at query time, so the memory a large tree costs is tens of
  bytes per symbol and call site (the materialized caller/callee tables with their
  per-edge path strings and ambiguity fan-out used to be ~95 % of the resident index —
  3.79 GB on the `windows-0.62.2` corpus, now 86 MB; the Module Analysis pass used to
  materialize every cross-file row into `CrossFileCall` and peaked at 15.4 GB of
  process memory, now the calls stream through a bounded two-pass fold at ~200 MB —
  `examples/analysis_mem.rs`, the memory bench, measures it all: build, every report,
  the release, per phase's live/peak heap and process private bytes),
  `index.rs` the per-root `AnalysisIndex` (built
  by the first analysis command, never on a folder open — `ensure_blocking` — and
  released once idle, `release_idle`, through module 5's `index_lease.rs`) and the
  streaming report runners (each batch builds, enriches, sends and drops — a large
  tree's whole row set never sits in memory; `ensure_with_batches` rides the same
  batches into a cold build, the metrics report streaming while it parses;
  the hotspot column asks the symbol
  index per name — `ref_count`, one binary search into the trusted occurrence
  list — where `occurrence_counts` would hold every name and count of the
  workspace in a map for the report's whole run),
  `deadcode.rs` the store-backed dead-code rule (2026-11-24, the owner's direction:
  the reports read the nine volumes instead of rebuilding a parallel analysis —
  `dead_catalogue` snapshots the store's outlines and the candidate names'
  occurrence lists under the store's lock in milliseconds, the confirmation pass
  then reads the declaring files lock-free through `ggs-index`'s
  `symbols::sites` masked token scanner: a name is a candidate when its every
  mention sits in a file that also declares it, and dead when no unmasked `name(`
  stands outside that name's own declaration lines; conservative where the engine's
  tree-sitter call bitset was — a word use in another file keeps its declaration out),
  `security.rs` the rule scan over raw text + the same masked call sites (the
  `scan_file` signature is the file's text alone — no parse tree behind it),
  `imports.rs` the import graph over the volumes' file table (`sites::import_spellings`
  per language, the same per-language resolution and Tarjan SCC as before),
  `metrics.rs`, `modules.rs` the
  Module Analysis pipeline (since 2026-11-25, replacing the deleted `diagram.rs`:
  `module_overview` builds the scoped, layered architecture overview purely in memory
  over the nine-volume store's `StoreDependencyFacts` — high-specificity symbol
  references and base-type inheritance edges, Tarjan SCC cycles with the back edges
  kept, Martin coupling/instability per node, condensed-DAG topological layers,
  external context nodes grouped and capped to the connected top 12, depth
  auto-picked for the scope; since 2026-12-01 the single picked folder is the
  scope — `effective_scope` analyzes the modules *inside* the one folder Module
  Analysis was opened on (a multi-folder pick without an explicit scope steps
  `depth` inside each folder likewise) instead of collapsing it into one node —
  and `module_edge_detail` reads one edge's L2 evidence,
  the from-side files' exact resolved imports and call sites, only when inspected
  (an edge's top-symbol list keeps 12 names, was 6);
  `overview_to_mermaid` renders the ready-to-copy `flowchart TD` source the payload
  carries for the page's Copy action),
  `imports.rs`, `bca.rs` the big-code-analysis
  bridge whose report-time columns — cognitive complexity, Halstead volume, logical SLOC,
  the maintainability index — enrich the Complexity & Hotspots rows; parsing comes from
  module 5's `ggs-index` crate (`symbols::parse`) — behind the
  `src-tauri/src/cmd_analysis.rs` command adapters (the `#[tauri::command]` halves;
  progress crosses the ggs-base push seams)
- Bench: `examples/analysis_mem.rs` (the Code Analysis memory bench — `analysis_mem
  <root> [phase]` against any tree; the harness runs it on a many-thousand-file corpus)
- Tests: `tests/analysis.test.ts`, the crate's `#[cfg(test)]`

### 15. Build & Release Pipeline

Everything that turns the source tree into installers: asset assembly into
`target/studio/`, the seam checks, CI, and the Linux build containers.

- Assets: `scripts/test-studio.bat` (Windows) and `scripts/test-studio.sh` (Linux/macOS)
  — the CI mirror: every check studio.yml's test jobs run on that platform, in the same
  shape (`clippy -D warnings`, the suite, `GGS_PERF_FILES=20000`, the daemon's and — on
  Linux — the hub's fmt/clippy/test), so a green local run is a green CI run. The bat
  adds the two halves a Windows machine otherwise cannot see: a cross-clippy of the
  pure-Rust crates against `x86_64-unknown-linux-gnu` (the `#[cfg(windows)]` classes
  that broke every Linux/macOS job on 2026-10-15 while the suite stayed green locally —
  keep the crate list current when a pure crate joins), and `--linux`, the full Linux
  backend suite inside the ubuntu:22.04 floor container (Docker; the image carries
  clippy/rustfmt for it). The residual, stated honestly: a
  `cfg(target_os = "macos")`-only path has no local answer from Windows or Linux.
- Assets: `scripts/prepare.mjs` (assembles `target/studio/`; the bundled packages are the
  marketplace builds — `scripts/fetch-marketplace-extensions.mjs` downloads them from
  Open VSX per architecture and packs exactly what the build selected:
  `GGS_BUNDLE_GIT_GRAPH` / `GGS_BUNDLE_CLAUDE_CODE`, the release form's checkboxes in CI —
  both packed in every build by default (claude-code rode in none by default until
  2026-11-07; the Extensions view's marketplace row installs a left-out package online;
  `GGS_BUNDLE_CLAUDE_CODE=0` or an unchecked box opts a build out);
  there is no local source for either package — in require mode a fetch a selected package
  cannot serve fails the build. A build pass re-checks the registry
  even when the cache is
  fresh: `prepare.mjs --build` — which `tauri.conf.json`'s `beforeBuildCommand` and CI's
  direct prepare runs pass — sets the fetch TTL to 0 (2026-09-30, the owner's direction: an
  installer must carry open-vsx.org's latest extension builds); the re-check is a lookup, a
  same-version answer reuses the cached file, and a `tauri dev` iteration keeps the TTL and
  never phones home), `vite.config.ts` (whose `manualChunks` names the shared groups —
  `preload` (Vite's dynamic-import helper), `cjs-helpers` (Rollup's CommonJS interop
  helpers, on their own or every CJS consumer drags the xterm chunk in), `xterm`,
  `cm-merge`, `cm-language-data` and the codemirror/tauri groups; the Module Analysis
  drawing is the page's own SVG since 2026-11-25 — mermaid and its ELK chunks, the
  blanket-grouping monolith and the `diagramClosurePlugin` closure gate over them are
  all gone (2026-10-15's docs/mermaid-chunking-plan.md remains as the history);
  `firstPaintPlugin` walks the boot's static-import closure into
  `dist/first-paint.json` for scripts/measure.mjs); `vite.remote.config.ts` mirrors the
  same rules), and `src-tauri/Info.plist` (the macOS bundle's
  merged fragment — the `public.folder` declaration behind the Finder folder right-click's
  "Open With" entry plus the mirrored file associations; see module 2 and its drift test)
- Seam checks: `scripts/check-seams.mjs` (TypeScript / CSS) and `src-tauri/build.rs` (Rust)
- Packaging: `scripts/build-studio.bat` (Windows, one command; builds `ggs-node` and
  `node-host.cjs` through `prepare.mjs` as part of that) and its shell counterpart
  `bash scripts/build-studio.sh` (macOS/Linux, the same release / dev / debug forms; not the
  distributable deb/rpm — those need the floor containers below). The LOCAL release
  compiles ride a speed diet (2026-10-14, docs/ci-speed-plan.md): both scripts export
  `CARGO_PROFILE_RELEASE_LTO=thin` / `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16` (and the
  `ggs-node` profile's pair), trading a slightly larger exe for a fraction of the fat
  LTO + one-unit compile time — CI's published installers keep the size diet, the
  overrides living only in the scripts' environments. **Windows ships exactly
  one package format, the NSIS setup** (2026-10-14, the owner's direction):
  `tauri.conf.json`'s `bundle.targets` is the explicit list `["nsis", "deb", "rpm", "app",
  "dmg"]` — the `"all"` it replaces built a WiX MSI beside the setup exe
  (`Git Graph Studio_0.1.11_x64_en-US.msi`), and no artifact path, checksum filter or
  measurement names the MSI anymore. The macOS build carries the
  DMG safety net `scripts/recover-dmg.mjs`: tauri's bundle_dmg.sh loses the occasional
  Finder/Spotlight detach race (`Resource busy`/EBUSY on the scratch volume, exit 16, the
  `error running bundle_dmg.sh` failure) and leaks the mounted scratch — `--clean-only`
  (before every macOS build) detaches stale scratch volumes and sweeps leaked `rw.*` images,
  and the recover form (when `tauri build` failed) re-runs the same script with tauri's own
  argv, falling back to `--skip-jenkins`, tauri's Finder-less form, which cannot race.
  Linux installers are built
  in floor containers — the base image IS the compatibility floor: `ubuntu:22.04`
  (glibc 2.35) for the deb (both architectures: the arm64 deb is the same base's arm64
  image, built on GitHub's `ubuntu-22.04-arm` runner, 2026-10-15; nothing older than
  Ubuntu 22.04 is reachable whatever the libc — the app dlopens the host's
  libwebkit2gtk-4.1 at runtime, which no older distro ships), `fedora:38` (glibc 2.37)
  for the rpm. CI (`studio.yml`) runs
  the same containers `scripts/build-studio-linux.bat` +
  `scripts/docker/Dockerfile.studio-linux` + `scripts/docker/studio-linux-build.sh` drive
  locally, and the in-container pass fails the build if the binary's glibc requirements
  ever exceed the floor. The `ggs` command line ships with every package:
  the bundled binary is named `ggs` (`mainBinaryName`), `cmd_assoc::user_path_apply`
  appends the install directory to the user's PATH at every boot (the NSIS hooks no
  longer write PATH — an NSIS `ReadRegStr` is string-length limited, and its empty-read
  branch once overwrote a long user PATH with the install directory alone, 2026-09-23;
  the uninstall hook deletes the value only when it is exactly the install directory),
  and the deb/rpm packages install it as `/usr/bin/ggs`. Installer-level file associations for the default
  extension set come from `bundle.fileAssociations` in `tauri.conf.json`; the NSIS hooks also
  remove the runtime-registered ProgIds and the RegisteredApplications entry on uninstall,
  and (2026-10-12, never on an `/UPDATE` run) clean what lives outside the install
  directory: GGS Remote's tray daemon — its "GGS Remote" logon task first, then the process
  (a capped `ggs-remote stop`, then `taskkill` scoped to this user) — its binary and asset
  cache, the bytecode cache and the symbol indexes; the whole of `~/.ggs` (settings,
  extensions, Claude state, provider keys, the remote password and link identity) only
  with the uninstaller's own "Delete the application data" box ticked, and only the
  profile's own `~/.ggs`, never a `GGS_HOME`-chosen path (pinned in
  `tests/marketplace.test.ts`)
- Signing: installer signing is decided from CI secrets, never in the sources —
  `scripts/signing.mjs` writes the `tauri build --config` merge file each build reads
  (the ad-hoc bundle seal when no secrets are configured; a quarantined download of it
  meets Gatekeeper's "damaged" verdict on Sequoia — no dialog escape, but the attribute
  itself is removable by hand (`xattr -dr com.apple.quarantine` on the installed .app;
  the README's install section documents the line and release.yml's release body carries
  it, 2026-11-19) — the 0.1.5 dmg, with no seal at all, shipped exactly that way — so
  `scripts/install-macos.sh` (2026-09-30) is the account-less macOS install channel:
  a curl download sets no quarantine attribute, so what it installs opens on the first
  click, and the script auto-strips any quarantine it nevertheless finds on the installed
  bundle (2026-11-19, was warning-and-fail); Homebrew is no way round it either, brew
  stamping its own quarantine onto every cask), and `scripts/gen-signing-secrets.mjs`
  turns the local
  certificate files into exactly the secret values GitHub expects (`--apply` pushes them
  with `gh secret set`). macOS: Developer ID certificate (`APPLE_CERTIFICATE` /
  `APPLE_CERTIFICATE_PASSWORD` / `APPLE_SIGNING_IDENTITY`) plus notarization through the
  App Store Connect key (`APPLE_API_KEY_ID` / `APPLE_API_ISSUER` / `APPLE_API_KEY`, the
  .p8's content). Windows: Authenticode from `WINDOWS_CERTIFICATE` (base64 PFX) +
  `WINDOWS_CERTIFICATE_PASSWORD` — SHA-256 digests, RFC 3161 timestamp. Linux: the
  packages carry no signature of their own; `release.yml` GPG-signs `SHA256SUMS`
  (`GPG_PRIVATE_KEY` / `GPG_PASSPHRASE`) as the check every download verifies against,
  and its `secrets: inherit` is what carries the signing secrets into studio.yml.
- CI: `.github/workflows/studio.yml` (PRs: typecheck + vitest; `main` and releases: the
  backend test jobs `test-windows` / `test-linux` / `test-macos` run clippy + `cargo
  test` in PARALLEL
  with the installer jobs — tests and packaging were split 2026-10-14, docs/ci-speed-plan.md
  P2, the wall clock being the max of the two rather than the sum; the tests still gate
  every release (a calling workflow fails unless they passed), and each Linux package
  format compiles in its own floor container; one backend test pass per platform (the
  owner's direction, 2026-10-14: rpm and deb are both Linux — the native test-linux job
  covers the platform once, the rpm container leg only packages; macOS joined the same
  day, its suite having never run there before; the Linux and macOS jobs pass
  `-- --skip ggs_bash` — the shell is a Windows-only sidecar, its suite runs in the
  Windows job alone). The test jobs' prepare runs
  `--icons-only` — the window icons are the test compile's only prepare-made input, the
  sidecars/daemon/marketplace belong to the installer builds). The Rust toolchain
  is pinned by the root `rust-toolchain.toml`
  (docs/ci-speed-plan.md P1 #6, 2026-10-14): the `dtolnay/rust-toolchain@<version>` refs
  in both workflows install exactly the ref — keep them and the file in sync on a bump
  (the action does not read toolchain files, and a mismatch means every job downloads a
  second toolchain at run time); the Linux build containers deliberately override back to
  their image's own stable (`RUSTUP_TOOLCHAIN` in `studio-linux-build.sh` — their
  RUSTUP_HOME is not on the cache volume). rust-caches save from `main` only
  (`save-if`; `cache-workspace-crates` keeps the vendored boa warm), the test and
  installer jobs carry separate cache keys (dev half vs release half), PRs cancel their
  predecessor and never cancel a `main` run, the Windows jobs exclude their build paths
  from Defender and redirect `TMP`/`TEMP` to the runner scratch, and CI narrows dev
  debuginfo (`CARGO_PROFILE_DEV_DEBUG=line-tables-only` plus
  `[profile.dev.package."*"] debug = false` in `src-tauri/Cargo.toml`) — all
  docs/ci-speed-plan.md, measured against that plan's baselines;
  `.github/workflows/release.yml` (a pushed `v*` tag publishes installers with `SHA256SUMS`
  and its GPG signature). Every `.sh` is invoked as `bash <script>.sh`, never directly —
  in CI, in docs and in the scripts' own usage notes (2026-10-14, the owner's direction:
  a `.sh` committed from Windows carries no executable bit, and release.yml's
  `deploy/build-deb.sh` call died on the ubuntu runner with Permission denied, exit 126)
- Tests: `tests/marketplace.test.ts` (the marketplace fetch's cache contract — the dev
  iteration's TTL serves offline, the build pass's forced registry re-check, the newer-build
  download, the stale-cache fallback — and the `--build` wiring in `tauri.conf.json`)

### 18. GGS Bash

The bundled bash-like shell and the app's default terminal shell (2026-10-10, the
owner's direction): a pure-Rust `ggs-bash` sidecar (no dependencies beyond std) that
speaks **Git Bash's dialect end to end** — a clean Windows machine has no bash, and
both the interactive terminal and Claude Code's shell tool need one that answers the
way Git Bash does.

The SHIPPED sidecar is Windows-only (2026-10-14, the owner's direction: Linux and macOS
neither install it, nor package it, nor test it there): the `ggs-bash` cargo feature and
the bin's `required-features` gate the binary — tauri.conf.json's `build.features` turns
it on (so every Windows build and every `tauri dev` carries it), while the macOS
signing merge (scripts/signing.mjs) and the Linux builds (the container pass and
build-studio.sh's local path) clear the feature list through their `--config` merges, a
list-replacing JSON merge — cargo and the bundler both skip a bin whose required
features are off. The LIBRARY module stays cross-platform (ggs-config borrows its
pure-std zip reader); in CI its tests run only in the Windows job (test-linux and
test-macos pass `-- --skip ggs_bash`).

- The dialect (`msys.rs`): `/c/...` drive paths accepted everywhere the shell resolves
  and printed everywhere it reports (`pwd` answers `/c/Users/...`, `pwd -W` the Windows
  form) — and the drive ROOT is the bare letter both ways (`/d` ⇄ `D:/`,
  `cd /d && pwd` answering `/d`, 2026-10-13: `D:` alone is drive-relative on
  Windows, the current directory on that drive, not the root — the shape
  behind `ls -la /d/` once failing with a localized "file not found"); the
  dialect reaches EVERY path-taking surface (the applets' `resolve_paths`, the
  builtins' `source`, redirections, glob patterns) through
  `Shell::resolve_working_path`, never a raw `cwd.join`; `/dev/null` (redirects hit the null device, arguments cross to `NUL`);
  `/tmp`; a colon-separated presented `PATH` over a Windows-native stored one
  (`PATH=$PATH:/c/tools` round-trips; children spawn with the `;` form); a `HOME`
  derived from `USERPROFILE`; MSYS-shaped arguments translated for native children
  exactly the way MSYS2 does (`git -C /c/x` works); `cygpath` for explicit conversion
- Git Bash's startup and look: `~/.bashrc` sourced at interactive start, the colored
  `user@host ~/path` prompt — Git Bash's shape without its `MINGW64` segment
  (2026-10-10, the owner's direction; `uname` and `MSYSTEM` keep answering MINGW64 for
  scripts that probe the dialect) — (a hand-set `PS1` with `\u \h \w` wins), `ls`
  colorized on a terminal (bold blue directories, bold green executables), `history`
- The language: quotes and every `$` form, pipes, redirections (heredocs `<<`/`<<-`,
  here-strings), **process substitution `<(cmd)` and `>(cmd)`** (temp-file backed:
  the input form's file carries the command's output, the output form's command
  consumes the file when the caller finishes), `&&`/`||`/`;`/`&`, `if`/`for`/`while`/
  `until`/`case`, functions, subshells, `set -e`/`-x`, aliases, `test`/`[[ ]]`, and
  `./script.sh args` executing through this shell (shebang lines honoured, no chmod
  ceremony), **brace expansion** (`{a,b}`, nested, `{1..10..2}`, `{a..e}`, `{01..10}`;
  quoted or comma-less braces stay literal), `trap 'cmd' EXIT` (fires at script end, `exit`
  and EOF; other signal names are remembered for `trap -p`, never delivered) and
  `break N` / `continue N`, **indexed arrays** (`a=(x y)`, `a+=(z)`, `a[i]=v`, `${a[i]}`,
  `${a[@]}` spliced in double quotes, `${#a[@]}`, `${!a[@]}`, negative indices, `unset a[i]`,
  `declare -a/-x`, `mapfile -t`), the **parameter operators** (`${x#p}` `${x##p}` `${x%p}`
  `${x%%p}` `${x/p/r}` `${x//p/r}` `${x/#p/r}` `${x/%p/r}` `${x:o:l}` `${@:2}` `${x^}` `${x^^}`
  `${x,}` `${x,,}`) and `set -- a b c`, **associative arrays** (`declare -A`, `m[key]=v`, `m=([k]=v)`, `${m[$k]}`,
  `${!m[@]}`, `unset m[k]`), `name[$i]=v` subscripts, `read -a`, **`(( ))` / `let` / C-style
  `for ((i=0;i<n;i++))`** over a full arithmetic engine (`arith.rs`: C precedence, `**`, bitwise,
  shifts, `?:`, `,`, assignments and `++`/`--` on variables and array elements, short-circuit)
  and **job control** (`cmd &` registers a job: `jobs`, `wait [%n]`, `fg`, `bg`, `disown`,
  `$!`, `Done` notices at the next prompt; `kill pid` reaches real processes only — a job is a
  thread of the shell and cannot be signalled); not implemented: `select`, `getopts`, nested
  associative values — unsupported
  constructs fail with a clear syntax error
- The tools — Claude's high-frequency set, analysed and closed to parity (nothing
  external, no MINGW/MSYS component anywhere): the curated applet list wins over
  `PATH` (a script's `find` is never Windows' `find.exe`) — and whatever the list
  and the `PATH` both lack still answers from the local Git Bash's own
  `usr/bin` when one is installed (2026-10-13, the owner's direction "support all
  git bash commands": `stat`, `file`, `chmod`'s GNU cousins… — `exec.rs`'s
  `git_usr_bin_from`, found through a PATH `git.exe` walking up or the standard
  install roots; `which` reports those hits as `/usr/bin/<name>`, and the
  Tab-completion's command list reads the same directory) — `ls(-t/-r/-l/-C/-a/
  -A/-d/-F/-1/-w, GNU coreutils' own shapes 2026-10-13: the `-l` rows carry the
  MSYS uid-name/gid-number columns (`0x100000`+RID) and the `total` block sum,
  the POSIX error wording (`cannot access 'x': No such file or directory`,
  never the Windows locale text), byte-wise C-locale sorting, and the `-C`
  planner is coreutils' `calculate_columns` ported verbatim — pre-seeded
  3-wide columns, the 2-space gap, tab-preferring indent — byte-diffed against
  a live Git Bash across widths) `cat
  grep(-o/-E/-r/-A/-B/-C/--include/--exclude) sed(-i, multiple -e) find(-exec/-delete/
  -o/! / parens/-path/-mtime) head(-c) tail wc sort(-t/-k/-o/-n/-u/-r) uniq cut tr cp mv
  rm mkdir touch env which basename dirname realpath readlink(-f) date sleep seq clear
  diff(Myers, unified) tee xargs(-n/-0/-I/-r, GNU empty-input semantics) uname whoami
  hostname cygpath md5sum sha1sum sha256sum(-c) base64(-d) du(-s/-h) ln(-s) chmod
  timeout(124 on expiry) tar(-c/-x/-t/-z) unzip(-l/-o/-d) gzip/gunzip(-c/-k, stdin
  filters) less/more` (the pager
  prints whole inputs, `-N` numbers; the terminal has its own scrollback) plus **`bash`/`sh`
  as builtins** (`bash script.sh`, `bash -c '…' a b`, `sh -c`, a script on stdin: a fresh
  nested shell over the parent's exported environment and cwd, `run_nested` in `mod.rs`) and a working
  **awk** interpreter (`awk.rs`: patterns and actions, BEGIN/END, `$n` fields with
  assignment, associative arrays, `print`/`printf` with redirection, `sub`/`gsub`/
  `split`/`substr`/`index`/`sprintf`, `if`/`while`/`for`/`for-in`, pre/post `++`/`--`,
  `next`/`exit`, `-F`/`-v`; no user functions, no `getline`/`system`); the archives are
  pure Rust (`compress.rs`: a real DEFLATE inflater, fixed and dynamic Huffman, plus a
  stored-block gzip writer; `archive.rs`: USTAR tar read/write and zip extraction)
- **The 2026-10-14 parity batch** (the owner's direction: "ggs bash is missing many commands
  compared to git bash" — the curated list still left a Git Bash install carrying far more
  than the sidecar answered, and the usr/bin fallback only helps machines that
  already have Git Bash, which a clean one does not). Two halves landed:
  - *The OS-facing half finally compiled* — `sysinfo.rs` (written 2026-10-13)
    had never been declared in `mod.rs`: dead, uncompiled, every one of its
    commands answering nothing. Wired in and fixed where its never-run tests
    disagreed: `df -h/-H/-T` (Windows drives as `C:` rows on `/c`), `free`
    (procps' table, the totals column 15 wide and the rest 12), `ps` (MSYS'
    PID/PPID/PGID/WINPID/TTY/UID/ST/TIME/COMMAND listing over the Toolhelp
    snapshot), `mount`/`umount` (the listing and the honest refusal), `id`/
    `groups`/`logname` (the Cygwin-folded SID identity), `tty`, `nproc`,
    `arch`, `start` (ShellExecuteW)
  - *The pure-Rust text/file half* — ~45 new applets in `applets.rs`: the text
    tools (`nl` — GNU's blank label on unnumbered lines, `tac`, `paste` —
    the delimiter list with the last one repeating, `join` — the merge walk
    with `-a`/`-v`/`-o`/`-t`, `comm` — a suppressed column takes its tab
    with it, `fold -s`, `expand`/`unexpand` — GNU's per-span tab rule where
    any stop a run of ≥2 blanks spans converts, `tsort`, `expr` — the full
    precedence chain with `:` matching through the BRE engine, `factor`,
    `numfmt` — iec/iec-i/si both ways, `shuf -e/-i/-n/-r`, `yes`, `printenv`
    — PATH printed in the MSYS dialect, `column -t/-s`, `cmp -l/-s`,
    `egrep`/`fgrep`, `dir`/`vdir`), the byte inspectors (`od` — GNU's
    little-endian 2-byte words, `-c`'s 3-wide cells, `*` dedup, `-A d/o/x/n`;
    `xxd` — the offset/group/ASCII column widths byte-checked against vim's
    own, `-p`/`-r`), the digests (`sha224sum`/`sha384sum`/`sha512sum`/`b2sum`
    — BLAKE2b in pure Rust — `cksum` — POSIX's CRC with the final complement —
    `sum` BSD and SysV, `base32`), the file tools (`stat` — GNU's default
    column shape and `-c`'s token set over path-derived device/inode
    stand-ins, `file` — shebangs, PE32/PE32+ headers with OS version and
    subsystem, ELF, the archive magics, text/charset/CRLF census, the
    >2-operand name alignment, `truncate -s +N/-N/K/M/G`, `mktemp` — the
    X-run filled, the name printed in the dialect, `shred -n/-u/-z`,
    `install -d/-t/-D`, `link`/`unlink`, `dd` — bs/ibs/obs/skip/seek/count
    with GNU's records-and-bytes stats line, `split -l/-b/-d/-a`, `sync`),
    the converters (`iconv` — UTF-8/16/32 both ends with BOM handling,
    latin1/cp1252, GNU's error wording for the rest; the `dos2unix` family —
    CRLF/LF/CR each way, `-n in out`; `zcat`/`uncompress` over the inflater;
    `dircolors`), the wrappers (`nohup` — nohup.out on a terminal stdout,
    `nice`, `stdbuf`) and the terminal probes (`tput` — clear/cup/cols/lines/
    setaf/bold/sgr0…, `stty size` off the console buffer, `reset`/`tset`,
    `chown`/`chgrp` refusing the way Git Bash does)
  - *The pre-existing bugs the batch's own tests surfaced*: `tr -d` deleted
    EVERY character (the delete arm mapped all of them to nothing — only
    SET1's members go); `gzip -c` wrote `file.gz` and removed the source
    instead of streaming to stdout (and `gzip` with no operand now filters
    stdin, `-k` keeps); a command with TWO process substitutions lost the
    first's temp file (the nested script's pipeline-tail flush drained the
    outer command's pending files — the flush now drains only its own
    depth's entries); `printf '\xHH'`/`'\NNN'` didn't decode (GNU printf's
    byte escapes, and printf's format now accumulates raw bytes so a split
    UTF-8 pair survives); `wc < file` padded its columns (GNU reads a
    redirected stdin bare); `od -A d` printed space-padded decimal offsets
    (GNU zero-pads)
- The setting (`terminalShell`: **gitBash is the default** — 2026-10-13, the owner's
  direction: Git Bash where it is installed, the bundled GGS Bash standing in where it
  is not; ggsBash itself was the 2026-10-10 default, powershell the alternative, and
  a stored old default follows the new one through `migrateStoredSettings`, the
  sticky-scroll rule — and the whole setting is Windows-only: off Windows neither
  bash exists, the terminal opens the system's own `$SHELL`, the bridged environment
  injects no shell keys, and the Settings dialog hides the row): it rides every `pty_create` (new terminals pick it up live),
  the backend reads it from `~/.ggs/settings.json`, and for the bridged claude-code
  backend it injects `CLAUDE_CODE_GIT_BASH_PATH` + `MSYSTEM=MINGW64` + `SHELL` +
  `CLAUDE_CODE_USE_POWERSHELL_TOOL=0` (module 12's two sinks, the provider switch's
  own restart path `providers_shell_refresh`) — the bash path naming the
  auto-located Git for Windows bash when gitBash is chosen (`pref.rs`'s
  `find_git_bash`: the `GitForWindows\InstallPath` registry value HKCU then HKLM,
  `%ProgramFiles%\Git`, `%ProgramFiles(x86)%\Git`, `%LocalAppData%\Programs\Git`,
  then the PATH — a `git.exe` or a non-WSL `bash.exe` entry derives the root; WSL's
  System32 launcher and the WindowsApps shims are never taken for Git Bash) — the same
  roots `pref.rs`'s `find_git_exe` (2026-10-14) turns into the app-wide `git.exe`
  location: the PATH first, then those roots, answering `git.rs`'s runner, the shell's
  own `git` (`exec.rs`'s resolution tail — `usr\bin` never carries the exe) and the
  extension backends' spawn PATH (module 9's `git::backend_env`), so a custom-directory
  install the PATH never names is one git everywhere — or a
  `bash.exe` copy of the sidecar under `~/.ggs/shell/` when ggsBash is chosen or no
  Git Bash was found (claude-code 2.1.296 whitelist-checks the basename and rejects
  `ggs-bash.exe` as "not a bash/sh binary", 2026-10-13 — which is why the copy's
  name is `bash`) — the PowerShell tool switch keeping the Bash tool as the command
  tool (a claude-code rollout makes PowerShell primary on Windows even with bash
  present); the PowerShell choice injects `CLAUDE_CODE_USE_POWERSHELL_TOOL=1` with
  `CLAUDE_CODE_GIT_BASH_PATH` pinned empty — a path the app itself inherited (a Git
  Bash session launching it, a user-level leftover) is overridden empty, never
  surviving the choice — so Claude Code writes its commands exactly as on Git Bash,
  on whichever bash serves the choice, or exactly as on PowerShell when the user
  picks it
- `uname` answers `MINGW64_NT-...` (the dialect's identity, stated on purpose); the
  checksums are pure-Rust MD5/SHA-1/SHA-256 (`hashes.rs`); the regex engine
  (`regexlite.rs`) is a backtracking VM on an explicit heap stack — no pattern can
  overflow a thread stack

- The line editor (`lineedit.rs`): the REPL's readline — raw mode only while a line is read
  (Win32 console mode / `stty`, restored before any command runs; a stdin that cannot
  enter it falls back to plain `read_line`), cursor motion, Ctrl-A/E/U/K/W/L, word motion,
  history recall on Up/Down, Ctrl-R reverse incremental search, `!!` / `!$` / `!^` / `!*` /
  `!n` / `!-n` / `!prefix` / `!?text` history expansion (single quotes and `\!` keep a bang
  literal), Ctrl-C/Ctrl-D, and **Tab completion**: command names
  (builtins, applets, functions, aliases, PATH executables), files and directories
  (`~`, `/c/...`, spaces escaped, hidden files on a leading dot, `cd` dirs only),
  `$VARIABLES`, git subcommands and — after `checkout`/`switch`/`merge`/… — branch,
  remote and tag names; a unique match is inserted, an ambiguous one extends to the common
  prefix and then lists in columns
- The shell: `src-tauri/crates/ggs-bash/src/` (`lex.rs` the tokenizer, `parse.rs` the parser,
  `expand.rs` word expansion, `exec.rs` the interpreter over in-process pipes and the
  PATH/HOME plumbing, `builtins.rs` the shell builtins, `applets.rs` the line tools,
  `sysinfo.rs` the OS-facing applets (df/free/ps/id/…, direct Win32 declarations),
  `awk.rs` the awk interpreter, `arith.rs` shell arithmetic, `lineedit.rs` the line editor,
  `regexlite.rs`, `glob.rs`, `hashes.rs`, `localtime.rs`,
  `msys.rs` the path dialect, `compress.rs`/`archive.rs` the pure-Rust archives,
  `mod.rs` the CLI entry and REPL, `pref.rs` the setting
  read + the claude env), the binary `src-tauri/crates/ggs-bash/src/main.rs` (no feature gates:
  `cargo test` builds and runs its suite everywhere, and the bundler ships it as the
  crate's own additional binary beside `ggs.exe` — never also as a staged `externalBin`
  sidecar: two components installing the same `ggs-bash.exe` fail MSI validation with
  ICE30)
- The setting: `terminalShell` in `src/platform/settings.ts` (switching it awaits the
  `~/.ggs/settings.json` write and only then invokes `providers_shell_refresh` —
  the restart thread re-reads that file for the spawn environment, and a refresh
  racing the write respawned the backend under the old shell, 2026-10-13), the
  shell choice on every `pty_create` in `src/features/terminal/terminal.ts`, the shell spawn in
  `src-tauri/src/pty.rs` (`shell_command`)
- Tests: the `#[cfg(test)]` suites through `src-tauri/crates/ggs-bash/src/` (the language, the
  dialect round-trip, the invocation-dialect parser, and the e2e batches in
  `mod.rs` — the file operations, `ls`, the grep/find/sed/sort/head/xargs flag sets,
  the checksums and archives, `timeout`, the builtins, the `>`/`<` process
  substitutions, the parameter forms, and the 2026-10-14 parity batches' three
  e2e groups — text tools, byte viewers, file tools — each shape pinned against
  a live Git Bash's own output) and `pty.rs`'s `shell_command`;
  `cmd_providers.rs`'s spawn-env guard; `src-tauri/crates/ggs-bash/tests/cli.rs` (the built
  binary's CLI contract — the `-l`/`-i` flags riding around `-c` in any order,
  `--login`, the positional words after the command string);
  `scripts/probes/ggs-bash-parity-diff.sh` (the byte-diff harness itself: ~80
  commands run through both a real Git Bash and the built `ggs-bash`, every
  mismatch reported — the parity batch's acceptance gate);
  `scripts/probes/ggs-bash-parity-matrix.sh` (the exhaustive matrix, 2026-10-14:
  every applet plus the builtin-shaped commands Git Bash also ships in
  `/usr/bin` — ~350 cases — each run through BOTH a real Git Bash and the built
  `ggs-bash` over one shared fixture set, byte-comparing stdout, stderr, the
  exit code AND the after-state of the working tree (both normalized: timings,
  temp names, psub paths, pids), machine-state commands (df/ps/free/mount/…)
  compared by structure only, interactive/OS-opening commands skipped by
  design — the repo root and the built sidecar derived from the script's own
  location, `bash scripts/probes/ggs-bash-parity-matrix.sh` from any checkout);
  `tests/ggsBash.test.ts` and the module self-test group

### 19. Remote Access (ggs-remote)

One PC, one link and one password: a tray-resident daemon serves every Git Graph Studio
window of this machine to a phone's or another computer's browser over HTTPS and the binary
`ggs-remote/1` WebSocket protocol; a self-hosted relay (`ggs-remote-hub`, no accounts, no
database) carries the link through NAT. The whole design lives in
`docs/ggs-remote-plan.md` — this section is the map of where its parts live.
**The 2026-10-15 client rewrite** (docs/remote-client-plan.md — its §3.3 retraction and
R0/C0 landed the same day): remote.html is ALWAYS the remote app — its own composition
root `src/remote/app/main.ts` (the command registry switched to the `remote` profile
before the workbench registers; the desktop's `main.ts` never runs in a session, so the
mirror-host hooks no longer override the session's), with the live DOM copy demoted to an
explicit `?mirror=1`. A session NEVER opens folders, files or new windows (K4):
`open_folder` / `app_new_instance` join the gate's `REFUSED_COMMANDS` beside
`settings_write` and the OS-integration commands (R0 — a session's settings stay on its
device, never written to the PC's file), the window switcher lost its "new window" row,
and the daemon's `GET /api/browse` endpoint is deleted. **The picker page keeps its typed
folder-path row** (2026-10-16, the owner's direction: keep the folder-path row above "windows on this PC"
that opens ggs): the row above the window list sends `SPAWN` — the one remote spawn door, the
`folderInput` setting hiding it when off; the remote WORKBENCH still never
spawns and the recent list's tap spawns only from the picker. The remote's folder restore rides `boot_context`'s new `roots` /
`workspaceFile` answer instead of an `open_folder` invoke. The frame codec falls back to
fflate where `CompressionStream('deflate-raw')` is missing (C0 — Safari 16.0–16.3 and
Chrome 100–102 exchange compressed frames again; the build target is the A-level floor
`chrome103/safari16.4/firefox115`, the C-floor gate redirects to `unsupported.html`),
`:has()` left the remote styles (hasFallbacks.ts maintains the classes), and the device
classification is `src/remote/app/deviceClass.ts`'s five classes (§4: size + aspect +
pointer, 150 ms debounce, keyboard freeze, 24 px hysteresis, a manual override) written to
`data-device` with the three-way `data-form-factor` derived from it. Upload and download
became the browser's alone — see module 3's transfer paragraph.
**The five layouts** (2026-10-16, A2's frame): the plan's §5 five form factors each own a
layout module — `src/remote/app/layouts/{phonePortrait,phoneLandscape,tabletPortrait,tabletLandscape,desktop}.ts`
— arranged by one persistent frame root the layout host (`layouts/host.ts`) owns. A
device-class change (rotation included — `responsive.ts`'s `onDeviceClassChange`, the
three-way factor never reports a portrait↔landscape flip) runs §4.2's switch process: the
overlays close (the drawer, the action sheet, the settings page), the navigation state is
recorded in pages.ts's ONE vocabulary (the phone's current page, the tablet's nav item, the
desktop's side view), the old arrangement unmounts, the new one ADOPTS the same part
elements (`layouts/parts.ts` collects them once — the workbench frame's own elements plus
the app bar, the bottom navigation, the rail `navRail.ts`, the editing row, the remote
indicator; parts MOVE, never rebuild, so tabs, dirty buffers and terminal sessions survive
by construction — `tests/remoteLayouts.test.ts`), and the recorded page re-applies (§5.6).
The phone chrome is the layout's: portrait is the app bar + page column + editing row +
bottom navigation, landscape swaps in the 56 px icon rail and a 40 px top bar (the height
is 360–430 px), the portrait tablet shows the same 56 px icon-only rail beside the same
page column and the landscape tablet is the workbench's own three-column frame with the
activity bar in its own icon-only shape (the tablet rails carry no titles under their
icons — the owner's 2026-10-16 direction, VS Code's activity bar shape; the labelled
72 px forms went) and the side bar a 320 px main column, and the desktop form
is VS Code's frame with the remote indicator (`>< GGS: <workspace>`, in
`statusBarItem.remoteBackground`) leading the status bar's left cluster. The page-stack
shells (both phone orientations AND the portrait tablet — §5.1–§5.3) share remote.css's
phone block through `<html data-page-stack>` (responsive.ts maintains it from the device
class; `nav.ts`'s page-stack navigation and the menus' phone gates key on it), §5.7's key
gating rides the host (the phone forms swallow page-level modifier chords — the browser's
own Ctrl keys back — while keys aimed at a focused editor keep their meaning), and
`layouts/layouts.css` carries the per-arrangement sizing. **The replica's phone-shell path
is gone the same day** (§11's deletion list): `mirror/phoneShell.ts`, `hostStub.ts`'s
`watchPhoneMode`, the mirror protocol's `own` message and `remote_mirror_fit`'s
phone-sized branch — the PC window keeps its desktop shell at every size (`fitFor` floors
every viewer at the desktop minimum, the Rust fit no longer clears the window's
`set_min_size`), and a phone always runs its own workbench rather than being mirrored.
**The desktop window's device mode** (2026-11-03, the owner's direction: the desktop build must also support switching
phone/tablet modes — for small-screen Windows game consoles): the Device Mode setting
(`workbench.deviceMode`: `auto` the default / `phone` / `tablet`, Settings → Appearance)
wears the five layouts INSIDE the desktop window — `src/remote/deviceShell.ts`, wired from
`main.ts` (the composition root the import rules let name remote/): `primeDeviceShell()`
lands the device markers and the shell CSS before the workbench chunk (a forced form never
flashes the desktop chrome), `installDeviceShell()` installs the full shell after the
first frame, and a setting change applies live both ways. It is the browser session's
layouts without the browser session: the window keeps its real Tauri seam and desktop
hooks, and `data-remote-shell` — the session truths marker (paged listings, the transfer
rows, no Reveal, the read-only edit lock) — is NEVER set. The phone-shaped behaviours key
on `data-page-stack` alone instead (nav.ts's `phoneShell`, pageBack, quickInputBack — the
features layer already spoke that marker: `editor/open.ts`, `scm/rowActions.ts`,
`imageView`); the drawer's Settings row and the files page's ＋ sheet follow the marker
(the desktop keeps its own settings dialog — the Device Mode row lives there — and no dead
upload rows), and the window controls — which remote.css hides for a browser, where they
are dead art — survive by seating into each form's own chrome (`deviceShell.css`: the app
bar on the phone forms; the rail's foot on the portrait tablet; the title bar, which
deviceShell.css un-hides as the landscape tablet's own top chrome, on the wide tablet; the
title bar again when the mode goes away). Every form names a drag surface the same way
Tauri's drag script (tauri 2.12's `window/scripts/drag.js`) reads it: the walk from the
mousedown target stops at any clickable element without the attribute, and the phone app
bar's middle is a full-width `<button>` (the page heading), so the bar AND its heading both
carry `data-tauri-drag-region="deep"` (a clickable element carrying the attribute becomes a
drag region itself; the heading's open-editors tap stays reachable through the Editor
destination), the portrait tablet's navigation rail carries it, and the landscape tablet
uses the title bar's native region — `tests/desktopDeviceMode.test.ts`.
**The files page** (2026-10-16, P1, docs/remote-client-plan.md §6.1): the page-stack
shells' Files destination is the MT-manager flat list — `src/remote/app/files/`
(`filesPage.ts` mounts it INTO the explorer's sidebar view: on a page-stack shell the tree
hides and the page shows, the wide forms keep the classic tree; the git letters ride the
SCM view's `onStatus` chained in, the opens go through the same `workbench.openFile`; the
toolbar's leading chip is the BRANCH switch (2026-10-16, the owner's direction: the phone file-management page has no branch-switch
button) — the current branch off `scm.onHead`, one tap from the shared
branch sheet below),
`pathBar.ts` (the root chip and one chip per level, horizontally scrolled to the end, a
chip long-pressed copies its path, the trailing ▸ lists the sibling folders), `fileList.ts`
(the two-line rows — the folder's item count and age, the file's size and mtime, the git
letter at the right edge, the middle-ellipsis name; `list_dir_page` 200 a page with an
IntersectionObserver sentinel; per-directory scroll memory on the way back; sort by
name/modified/size/type × asc/desc with folders always first and a hidden-files switch,
remembered per device), and `multiSelect.ts` (the 450 ms long-press starts the selection,
the count bar and the bottom action bar — download, delete behind one confirm for the whole
selection, rename inline, copy path). The listing's second line is fed by `DirEntryInfo`'s
new optional `modified`/`children` (ggs-fs's `read_dir_sorted` — same metadata call plus
one `read_dir` per folder, computed on the PC). The floating + opens the action sheet:
upload files, upload folder (hidden on iOS, the `data-cap-ios` capability stamp), new
file, new folder. **The multi-path download pack** (§6.7): a selection of two or more
downloads as ONE zip — `zip_trees` (ggs-fs, beside `zip_tree`: one root answers exactly
it, several roots each under their own name, same-named roots take a numeric suffix)
behind `ToInstance::FetchFile`'s new `paths` field (ggs-remote-proto, serde-defaulted and
absent on the wire for the single form — the shared control vectors carry both shapes),
the daemon's download-ticket body and `DownloadTicket` carry it, and the browser wire's
`downloadMany` posts it; the app's `serve_file` packs through the same headers-first
stream as a folder zip, named after the selection's parent.
**The Changes page and the terminal page** (2026-10-16, P2, §6.3/§6.6): the change rows
on the page-stack shells carry the swipe-left gesture — `platform/ui/swipe.ts`
(`swipeReveal`, in the shared kit: the action strip lives in the row's list host pinned
under the row's box, the ROW translates with the finger, the first decisive move picks
the axis so a vertical drag still scrolls, one row open closes the previous, and the
click that ends a drag is swallowed), wired in `scm/rowActions.ts` behind the
`data-page-stack` marker — the unstaged group's rows reveal Discard + Stage, the staged
Unstage, the merge group Mark Resolved, each the same handler the hover buttons and the
context menu run (a discard keeps its own confirm); the two-line row layout and the
commit box's sticky ride CSS keyed on the same marker. **The phone's own Source Control
page** (2026-10-16, the owner's direction: the phone source-control page is not touch-friendly —
redesign it —
`src/remote/app/scm/scmPage.ts`, mounted INTO the SCM sidebar view exactly the way the
files page mounts into the explorer's): on a page-stack shell the classic 22 px view
hides and a touch page shows — the branch row (tap: the shared branch sheet, ahead /
behind beside the name), the commit card (a 16 px message box over a 48 px primary
action whose label follows `commitAction`'s rule — Commit / Push n / Sync / Publish —
with the ⋮ carrying the variants: commit & push, commit & sync, staged only, amend), the
change groups as 48 px section heads with the group's own verbs (stage-all / unstage-all
/ discard-all) over 56 px rows (tap opens the change, a left swipe uncovers the row's own
verb, the ⋮ opens the row's sheet), the initialised submodules as collapsible sections
with their own commit / pull / push sheet, and 100-rows-per-group paging with a
show-more row. The page is a VIEW over the one SourceControlView — every action runs
through its own methods (run, commit, discardFiles, subRun…), every state lives on it
(message, collapsed groups, sort), so a device-class switch is seamless by construction:
both renderings refresh once on `onDeviceClassChange`. **The shared branch sheet**
(`src/remote/app/scm/branchSheet.ts`): the current branch checked, the locals, the
remotes (the backend's own checkout turns `origin/x` into a tracking `x`), and a
new-branch row (`scm_create_branch` is a checkout -b — the new branch is the one left
on); every switch ends in the SCM view's own refresh, whose `onHead`/`onStatus` chains
update the status bar, the app bar and both phone pages. The diff editors read their
orientation by form (§6.3: the page-stack shells are INLINE whatever the pane measures —
a landscape phone's 850 px pane would otherwise split into unreadable halves; the wide
forms keep the width rule) behind `open.ts`'s `diffInlineShell`. The terminal page's
output follow is module 11's `outputFollow.ts` (above), driven by
`src/remote/terminalFollow.ts` from pages.ts's watcher, and its SESSIONS are the
instance's — module 11's sessionSync (`sessionSync.ts`, above): the page adopts the PC's
terminals instead of spawning private shells beside them (the 2026-10-18 fix), and the
terminal the phone opens reaches the PC's open terminal page over the same mirror.

- **The 2026-10-13 security pass** (plan §23.6): three directed audits (daemon attack
  surface, the public Hub, app-side remote + web) and their fixes, all tested. The
  remote-session file boundary lives in the Relay (`src/remote/pathGate.ts`): path-carrying
  invokes land inside the open folders only (`remote_paths_policy` feeds the roots); the one
  exception is `ext_fs`, which may also reach the extension platform's own areas
  (`remote_ext_roots`: the installed packages' files, the extensions' storage and their logs
  — the same roots the backend's `ext_fs` contract allows, without which every activation
  that reads its own bundled files failed from a browser session — Python's `pythonrc.py`
  copy was the first seen),
  `open_folder` is refused, `relayEmit` is allowlisted and identity-stamped
  (`remote/<session>` over any client-claimed `by`/`from`), workbenchSync confines
  remote-originated opens, and the mirror copy drops foreign-origin URLs. The gate's
  comparisons are lexical, and `fs` follows symlinks and junctions — so (2026-10-15) every
  gated invoke gets a second, canonical pass (`gateInvokeCanonical`): the arguments AND the
  policy roots resolve through the backend's `remote_canonical_paths` (`canonical_display`,
  the lenient walk — a symlinked ancestor of a not-yet-created file resolves to its target
  too) and containment compares canonical against canonical, so a repository entry linking
  to `~/.ggs` (the provider key store) passes lexically and is refused on resolution. The
  relative arguments of the repo-relative rules (`read_file_at`, `file_log`, `scm_blame`,
  `git_discard`, `materialize_revision_file`, the ext-page byte services) are joined
  against the gated `repo` argument and confined the same way, lexically AND canonically
  (2026-10-16, the remote audit pass: before, a relative value passed uninspected while
  `read_file_at`'s `revision: '*'` working-tree read is a bare `fs::read` in the backend,
  so `../../../../etc/passwd` escaped the workspace; and the old `relativeAllowed`
  exemption in the canonical pass only ever fired on ABSOLUTE values, where its
  "resolved against the repo" premise is false — an in-roots symlink spelled absolutely
  skipped the re-check). The
  command answers only inside the boundary's own areas — never an existence oracle over
  the rest of the disk — a failed canonicalization refuses the invoke, and the PC's
  workbenchSync receiver re-checks its remote opens through the same command. The pass
  rides a canonical table in the Relay engine (2026-10-16, the response-latency pass: a
  hit costs no round trip, misses of one wave batch into a single flight, `startRelay`
  warms the policy and the roots' forms) and is dropped wherever the filesystem can have
  moved — the watcher's `studio://fs-changed` batch, the completion of every
  filesystem-writing gated command (`FS_WRITING`, closing the checkout-materializes-a-
  symlink race at the source), and a roots change; the policy itself serves
  stale-while-revalidate. The terminal-output coalescing (pty.rs's 8 ms window and the
  Relay's 16 ms pass) went leading-edge the same day: the first chunk after a quiet gap
  leaves at once (a key's echo never waits), busy streams still coalesce. The same day's
  full command-surface reconciliation (all `#[tauri::command]`s against PATH_GATED)
  closed two pre-existing holes: `replace_in_files` (any absolute `repo` rewrote every
  matching file) and `copy_into` (its `sources` are absolute paths from anywhere on the
  machine by desktop-drag design — copy the provider key store into the workspace, then
  read it); both are gated now, and the gate's argument check covers ARRAY members
  (`sources`' every string, one outside value refusing the whole invoke). The page-switch
  pass rode along: hasFallbacks' whole-document sweep installs ONLY on engines without
  `:has()` (the stylesheets carry both spellings), a page move runs its chrome listeners
  once (pages.ts's microtask wave merges goTo's notify and the observer trigger — they
  used to run the set twice), no switch ever awaits the wire
  (`tests/remotePageBench.test.ts`'s frozen-backend cycle), and the real-engine numbers
  live in `tests/e2e/remote/page-bench.spec.ts` (WebKit: every tab tap settles the DOM in
  ~1 ms). The daemon
  gained: an Argon2 concurrency semaphore,
  a session gate on `/sw.js`, instance-keyed asset cache, rightmost-XFF + a single tunnel
  bucket for login limiting, Register/Update field caps, control
  chars stripped from device names, and `hub.settings` behind the unlock. The Hub gained:
  link-keyed asset cache (no cross-PC poisoning), `trusted_proxies` CIDR config +
  rightmost-hop XFF + proxy-aware handshake limiting, an empty-join_key startup warning,
  header-read timeouts + a request-work ceiling, a body idle-gap timeout, and PC response
  header hygiene. Declared honestly (plan §23.7): **the Hub is a full-trust component**
  — e2e.rs is designed but unwired, so everything through a Hub is visible to it.

- **The joint login** (2026-10-16, the owner's direction: the login page must verify the password jointly by the
server and the plugin, the page served by the server so forwarded pornographic or subversive
web content is impossible; the LAN still asks for the password; after the server forwards,
one password only — plan §20.14): through a Hub, the login page and the password check are the
  SERVER's own before anything is proxied — a relay can no longer be turned into a content
  host by whoever holds the link's uuid. The daemon pushes its Argon2id verifier
  (`T_CREDENTIAL` 0x8C: hash, credential epoch, display language) right after `T_READY`
  and again on every password change (`credentials_changed` → the tunnel's `auth_changed`
  arm — the Hub drops its link sessions the same second the daemon drops its own). The
  Hub (`hub/src/login.rs`) serves the login page ITSELF (PC's language, its own card,
  posting to its own `api/hub-login`), verifies the password against the verifier with
  its own Argon2 (wrong passwords never wake the PC), then forwards the same login to the
  daemon's `/api/login`, whose own Argon2 must ALSO pass — one password entry, two
  verifications, and one answer carrying BOTH cookies (the daemon's `ggsr` verbatim plus
  the Hub's `ggsrh`, `Path=/u/<uuid>/`, expiry mirroring the daemon's). Everything else on
  a link — proxied pages, `/w/` assets, shared-cache hits, the WebSocket upgrade — is
  gated on `ggsrh` (a navigation 302s to the login page, a WS is refused its upgrade, the
  rest 401); a proxied logout's 2xx carries the `ggsrh` clear-cookie beside the daemon's.
  A tunnel that never presents a verifier (an older daemon) FAILS CLOSED: "coming online"
  for its first five seconds, then a fixed update-needed page — never the proxy. The LAN
  path is untouched: the daemon's own page, own Argon2, own cookie — the password is one
  and the same. The same day's audit fixed with it: the shared-bucket login mark moved
  from the forgeable `x-ggs-base-path` header to the PEER address only
  `hub/session.rs::synthesize` can set (a LAN peer stamping the header once both dodged
  its own lockout bucket and locked the one every relayed login shares), the Hub's
  `stamp_session` caught up with the daemon's decoder strictness (one empty binary WS
  message — or dirty reserved bytes — from anyone holding the uuid used to tear the whole
  tunnel down), a tunneled WS session idling out now frees its tunnel slot (it parked both
  sides' bookkeeping forever), the HTTP proxy path uses `reserve_conn` (the check-then-
  insert race it was written to close), the ws_bridge reader stops when its session is
  gone (a browser ignoring its close kept feeding the unbounded uplink), `/admin/status`
  answers 503 from the moment shutdown is requested (the restart's install/start pass once
  mistook the 200 ms drain for a serving daemon and left nothing running), resource tokens
  are pruned with their sessions, and the asset cache's disk read/write/trim, the 304
  revalidation's brotli inflate and the key export/import Argon2 all moved to the blocking
  pool (the current-thread runtime froze every listener for their duration).

- **The daemon** (`extensions-src/ggs-remote/daemon/`, a crate of its own workspace — the app
  binary never links it): tray, self-signed TLS, Argon2id password + sessions + epochs
  (a password change closes every socket with 4401 within a second), the window registry
  over the local control channel, frame routing to each window's hidden Relay webview,
  credit-window flow control, the 120 s resume ring, instance lifecycle (SPAWN / close /
  restart with the dirty-file check), and the Hub client (`extensions-src/ggs-remote/hub/src/`: the Ed25519 device
  key whose public half *is* the link's UUID, the outbound tunnel with challenge handshake
  and reconnect backoff, and tunneled browser sessions served through the very router the
  LAN listener uses). The one-time downloads (2026-10-13): a folder zip answers its
  headers before its tree is packed — the instance sends an empty first `FileReply`
  up front, so the browser's download bar appears at once however long the build takes
  (the daemon's 30 s first-chunk wait once failed every big folder, and the browser's
  retry against the spent one-time URL answered 404 — Chrome's "no file found"); a build
  that dies after the headers sends a mid-stream error chunk, which the daemon turns into
  an aborted body so a truncated archive never lands as a complete file. The recently
  opened folders (`extensions-src/ggs-remote/daemon/src/recent.rs`, 2026-10-12): every
  folder a window registers or updates with — most recent first, deduped, capped at 12 —
  persists as `recent.json` under the root and rides every WINDOWS frame
  (`recentFolders`), so the picker's "recent paths" list survives a daemon restart and a
  tap reopens the folder (entering the window that already shows it, SPAWNing one
  otherwise). The daemon's web pages (`web/`) are VS Code-styled (2026-10-12, the owner's
  direction): flat and compact, light and dark, phone to desktop — `style.css` mirrors
  the `--vscode-*` palette; the change-password forms are one-line rows (placeholder +
  aria-label instead of stacked labels); the login page centers its card under the logo.
  The pages' language follows the user's set language (`GET /lang.js`, guard-exempt and
  `no-store`, answers `window.ggsLang` from `~/.ggs/settings.json` — the same
  `Paths::display_language` the tray reads, the browser's language as fallback). The
  window picker (2026-10-12, the owner's direction): sign-out lives in the header row,
  the standalone "new window" button is gone, and the "open a folder by typing its path"
  row stays behind the `folderInput` config switch (`api/session` carries it; the
  extension page's Service section exposes the toggle). The install path (`client.rs`) never shuts down a running daemon of
  the same or a newer version — it asks the live one over the admin API before touching
  it, so the plugin's activation cannot drop every remote session for a byte-identical
  reinstall (2026-10-11: the fresh-home case once killed the daemon for ~20 s, and a page
  opened in that window showed nothing at all — no explorer, no file contents, no SCM).
  The extension likewise never pushes its activation-time config/hub patch to a daemon
  that answers `outcome: "current"` (2026-10-12: the boot pass activates the backend
  before any frontend has served the stored settings, and that defaults-shaped patch
  once rebound the live daemon off the port every open page was on — user-made changes
  still land through the configuration-change push; an install or upgrade starts the
  daemon fresh and takes the config there).
  The token-guarded package route (`http/assets.rs`) rewrites `ggs://localhost/`
  references AND the root-absolute `/assets/…` ones onto the token path — the extension
  host frame's document is an app asset whose build spells its hashed scripts
  root-absolute, and unrewritten they fell out of the token route and 404'd at the
  daemon's root (no frame extension ever activated remotely). Its
  `extensions-src/ggs-remote/daemon/tests/integration.rs` covers the LAN paths; `extensions-src/ggs-remote/daemon/tests/hub_link.rs` runs a real Hub
  against a real daemon — login, a WebSocket session and a password change's kick, all
  through `/u/<uuid>/`.
- **The Hub** (`extensions-src/ggs-remote/hub/`, another crate of its own — never inside the
  VSIX): standalone packaging beside the container image — `bash deploy/build-deb.sh` wraps the
  static musl binary into a deb (hardened systemd unit + the example config as a conffile
  at `/etc/ggs-hub/hub.toml`, so dpkg -i plus systemctl runs out of the box) and a plain
  tarball; `deploy/build-zip.bat` builds the Windows zip locally in the release page's
  layout (exe + `hub.toml.example` + README under a versioned folder). `release.yml`'s
  `hub-packages` job builds all of them on tags.
  `/tunnel` handshake, the uuid → tunnel table (a newer key connection replaces the
  older, `T_REPLACED`), HTTP and WebSocket proxying with session re-stamping, the offline
  page every not-online link answers, per-IP limits (handshakes, login entries, proxied
  requests, offline-probe bans), joinKey in constant time, and the cross-PC cache for the
  workbench's immutable assets only. **The joint login** (2026-10-16, plan §20.14 —
  `hub/src/login.rs`): the login page is the Hub's own (`web/login.html`, tokens replaced
  server-side with the PC's display language), `POST /u/<uuid>/api/hub-login` runs the
  Hub's own Argon2 against the `T_CREDENTIAL` verifier and then forwards the login for the
  daemon's own check (one password, both halves), the `ggsrh` link session gates everything
  else a link serves (navigations 302 to the login page, the WS upgrade is refused, the
  rest 401), and a verifier-less tunnel fails closed (coming-online, then the
  update-needed page — never the proxy). The silence gate (2026-10-12, the owner's direction:
  "if the request is not a /u/uuid visit, return nothing, as if the port were closed" +
  "a non-uuid visit must answer port-closed; only a correct link returns content" — only a well-formed link is ever
  answered, everything else is the shape of an unopened port): `gate.rs` wraps the router
  in a tower service whose `Silent` error makes hyper close the connection without one
  byte of HTTP — the public surface is exactly `/u/<uuid>/…` for a uuid segment that
  passes `identity::valid_uuid` (the lowercase v8 shape every real link spells; a
  malformed segment — wrong spelling, uppercase, percent-encoded — drops like every other
  scan path, while unknown-but-well-formed stays the identical offline page) plus
  `/tunnel` opened only as the WebSocket handshake shape the daemon's client sends;
  `/healthz` moved beside `/metrics` onto the configured `metrics_listen`, the optional
  `/` landing page and its `landing_page` config are gone, and `deploy/Caddyfile` carries
  the same rule at the TLS front (proxy `/u/*` and `/tunnel`, `abort` the rest — never a
  Caddy 502 for a dropped path; TCP SYN replies and the TLS handshake itself are physical
  facts of listening, the silence is the HTTP layer's). The abuse guards (2026-10-12, the
  open-relay problem:
  a keyless public Hub is a free hosting service waiting to happen): the per-link daily
  distinct-viewer ceiling `visitors_per_day_per_tunnel` (default 32 — a personal link has a
  handful of viewers, a link shared like a public site hundreds; the bucket hangs off the
  uuid so a reconnect cannot launder it), the per-IP request rate `http_rate`, the audit
  trail `audit_log` (one JSON line per tunnel lifecycle / browser session / proxied answer
  head — never a body, package tokens in paths masked to 6 characters) and the blocklist
  file `blocklist` (one uuid per line, re-read every 30 s and at every handshake: a listed
  PC's tunnel is taken off the air — its browsers see the plain offline page — and its next
  handshake is refused with `banned`). The HTTP proxy's session slot is owned by a
  `SessionSlot` guard freed on drop however the request leaves (before it, a request
  abandoned before the PC's answer head leaked its entry forever — eight ghosts bricked a
  default tunnel's session ceiling), the answer head waits under a 30 s timeout (a hung PC
  answers 504, never a hanging request), and `to_conn` drops a dead session's entry on its
  failed send. Deploy files and the Dockerfile sit in `hub/deploy/`.
- **The plugin package** (`extensions-src/ggs-remote/`: `extension.js`, `lib/daemon.js`
  install/upgrade/start, `lib/admin.js` the admin API client, `media/page/` the Remote
  Access page — links + QR behind the password unlock, devices, password, and the relay
  section "Reach this PC from anywhere": connect string, the `/u/<uuid>/` link, change-link,
  export/import of the sealed device key. 2026-10-12, the owner's direction: the
  set-password and unlock screens carry the relay server fields themselves — a server saved
  before any password exists is held in NoPassword and connects the moment the password
  lands (`set_password` wakes the tunnel loop) — on BOTH pages: the extension page (the
  admin API's `hubConnect`) and the tray's loopback pair page, whose server card lives on
  every screen and rides the ticket-guarded `pair/hub/connect` / `pair/hub/disconnect`
  routes (`pair/state`'s `hub.settings` prefills the form) — and while the relay is set and
  online its `/u/<uuid>/` link is the ONE QR on both the extension page and the pair page
  (2026-10-12, the owner's direction: `status_json`'s `links` is the relay link alone —
  the LAN codes hide; a configured-but-offline relay has no link to show, so the LAN codes
  stand as the fallback, and `lanLinks` always keeps the direct addresses for the CA
  anchors). Its
  `build.mjs` packs the platform's daemon binary into the VSIX.
- **The replica** (2026-10-12, the owner's direction: "the whole GGS runs on the PC, the
  remote page is only a copy"): the PC's desktop window is the one real frontend of its
  instance, and a remote page is by default a live DOM copy of it (`src/remote/mirror/`;
  the browser-side workbench below stays reachable as `?frontend=1`). The window records
  its own tree and every same-origin frame's — the extension webview pages, Claude Code's
  chat among them — as a snapshot plus mutation batches (`recorder.ts`: node ids,
  MutationObservers, polled form values / scroll / CSSOM and adopted sheets, URLs crossing
  as app / package tokens), out as the `studio://mirror-down` app event the Relay forwards;
  a viewer (`viewer.ts`, a script-less sandboxed frame scaled to fit; its base style
  hides the PC window's own minimize / maximize / close — 2026-10-12, the owner's
  direction: a remote page shows no window controls, a tap there would drive the PC's
  real window) rebuilds it, and its
  input (`viewerInput.ts`: mouse, touch taps / drag-scroll / long press, a hidden text field
  for keys, IME and the phone keyboard) comes back as `studio://mirror-up` to `main`, where
  `replay.ts` dispatches it with each frame's own event constructors and performs the
  defaults a synthetic event lacks (focus on press, scroll on wheel, editing keys).
  **The replica's focus and caret state** (2026-10-13, the owner's report "Claude's input
  shows a caret and a red border on the PC, neither in the remote copy", direction: **no
  extra visuals — the mirror resolves the state into the copy's own display**): focus and
  the caret are display state, not DOM — nothing mutates when the PC's composer takes
  focus. The focused chain (one entry per document along `activeElement`, into the watched
  frames, each carrying a `:focus-visible` bit) crosses as a `focus` op on
  `focusin`/`focusout`; the viewer marks the focused element `mirror-focus` (+`-visible`)
  and its ancestors `mirror-focus-within`, and derives, right beside every rule of the
  copy's own sheets whose selector carries a `:focus*` pseudo, the same rule with the
  pseudo exchanged for the marker class (CSSOM-adjacent insertion, order-preserving) —
  Claude's composer border is painted by Claude's own `:focus-within` CSS matched through
  the marker, never by the viewer; the markers go back on after every batch (a class
  attribute the page rewrote cannot wipe them). The caret keeps its op and painted bar,
  and **both states ride the snapshot**: they cross as ops only on change, so a viewer
  attaching later — the page opened after the PC had already selected the input — starts
  from the current state instead of nothing until the PC's next move (the bug as
  reported). A `<link>` sheet derives when it loads, and every fill re-attaches that
  load hook: the refill's `document.open()` erases a document's listeners in Chromium,
  so a webview frame reloaded inside the window copy once lost its focus border for good.
  The painted bar takes the page's own `caret-color` (its text colour only when that is
  unset or transparent; the copy's caret-hiding sheet is detached for the read): Claude's
  composer types in transparent text over a mirror layer, and a bar in the text colour
  was invisible. A flush puts a poll's earlier reads before its own — a caret read while
  it sat in a not-yet-serialized text node (the first character typed) once crossed last
  as "no caret". **The bar is pinned to the document's origin** (`top`/`left` 0; 2026-11-28,
  the owner's report: kimi 远程时候输入框看不到光标): an absolutely positioned box without
  them sits at its STATIC position, and the bar is the body's last flow child — on a page
  whose root stands in normal flow (Kimi Code's `h-screen` column) that is one viewport
  below the top-left, so every caret landed a screen too low and the composer showed no
  cursor at all; Claude's root is out of flow, which is why the same bar answered there.
  jsdom lays nothing out, so the cause was read off the real page in a standalone WebKit
  probe (the recorder, the viewer and the page under test, outside the app); the dev
  harness's `?mirrorcaret=1` surface stages the same shape for eyeballing.
  **A loopback-staged webview's stream — the mirror runs inside the frame** (2026-11-28, the
  owner's report: antigravity 远程界面是空的 — the remote page stayed on "Setting up
  Antigravity server...", the last same-origin document the workbench could see): a webview
  that embeds an agent iframe is staged on the backend's loopback origin (module 12), which
  is cross-origin to the workbench page where `WebviewShare` roots its recorder —
  `contentDocument` is null there, the copy froze on the phase before it. The recorder and
  the input replayer therefore run INSIDE that document (`frameAgent.ts`: the same
  `DomRecorder` with `{ loopback: true }` and the same `InputReplayer`, rooted at the frame's
  document, which can descend into the nested agent page because the backend serves the
  page from that server's own listener — one origin), and only postMessage crosses:
  `WebviewShare` posts the composed boot's envelope (`{ __ggsWebviewHost: true, type:
  'mirror', op }`: `start` until the agent answers `ready` — re-asked by the follow tick
  and after the frame's own `load`, since a navigation takes the agent with it; `snapshot`
  per asking viewer, answered in order; `input`, the clipboard answered back as `clip` to
  the asking viewer; `stop` with the last viewer), into the document's origin alone, and
  the agent's `{ __ggsWebview: true, kind: 'mirror' }` messages — `ready`, `ops`, `snap`,
  `clip`, and `localInput` (the PC user's own trusted wheel / pointer / key, §9.2's
  ownership, which the page can no longer observe from outside) — arrive on one window
  listener and are matched to the share by the frame's window. The staged frame element
  carries `allow="focus-without-user-activation; clipboard-read; clipboard-write"`
  (`STAGED_FRAME_POLICY`): Chromium — WebView2 — bars a frame cross-origin to its parent
  from moving focus by script until a real click lands in it, and the replayed press into
  the nested agent page is exactly that (the standalone probe reproduced the refusal in
  Chrome and its lift under the policy). The copy reads like any
  other: the viewer is untouched, the nested page is a nested document of the stream. Every
  loopback URL of that page (its package files, the agent page's own) crosses as
  `GGS_TOKEN` + `__loopback__/<port>/<path>` (`LOOPBACK_ASSET`; the app root itself is a
  loopback one there, so the rule comes first) and the remote page's existing package route
  fetches it — the daemon asks the instance, `remote_host::ext_asset` answers off the
  staged listener (`ggs-ext`'s `loopback_asset`, never another loopback port). A fluid
  copy no longer sets `scrolling="no"` on its nested frames: a staged agent page fills its
  frame with its own document scroll. Limit: the whole-WINDOW copy (a desktop-class viewer)
  still shows such a frame empty — its recorder is the workbench page's own. Tests: three
  cases under "a loopback-staged webview" in `tests/remoteMirror.test.ts` (the share's
  contract with the agent; the srcdoc return; the REAL agent bundle evaluated in a frame's
  window, copying the nested page and replaying a tap and typing into it), the staged
  document's two scripts and the boot's parent-only door in `tests/extensions.test.ts`, and
  ggs-ext `webview`'s same-origin staging and the asset route's port gate.
  **The replica's wire economy** (2026-10-13, the owner's direction: 1/10 of the mirror
  traffic — "animations the page itself draws need no syncing; sync the core data and
  operations"; plan §22.8): the copy is a picture, not a renderer, so intermediate states
  are not information. Four levers in `recorder.ts` (each disableable as `{ legacy: true }`
  for the A/B tests): **string deltas** — `text`/`attr`/`val`/`css`/`adopted` ops carry the
  edit against the value the viewers hold (`stringDelta` in `protocol.ts`; the recorder
  keeps per-node/attr/control bases seeded by the snapshot, the viewer mirrors them, and a
  delta without its base throws into a resnap — never a silent divergence), so a streamed
  chat token crosses as the token; **animation sampling** — an attribute a script rewrites
  per frame (two changes < 100 ms apart starts a run, timed in the observer callback) is
  sampled at ~1 Hz while it runs and its settled value always lands (settle timer); a
  change-and-change-back inside one batch crosses nothing; **storm folding** — pending
  churn (childList nodes added+removed; one innerHTML window swap is a single record) ≥ 24
  holds the intermediate renders up to 600 ms so a virtualized list's scroll (git-graph-rs)
  collapses into settled batches, the rows that lived and died inside the hold never
  serialized at all; **cadence tiers** — a quiet period's first change leaves at 50 ms,
  continuous background traffic (previous batch non-empty) coalesces at 500 ms, and
  replayed input still flushes immediately (`host.ts`), so interactivity keeps the fast
  floor. The frame compression threshold dropped 1024 → 256 on both sides (`frame.ts`,
  daemon `ws/frame.rs`). `tests/remoteTraffic.test.ts` measures the modelled wire against
  the legacy recorder: streaming chat 11×, virtualized scroll 12.7×, JS animation 28.8×,
  combined 19.6× — each scenario ends with the copy's DOM equal to the PC's.
  **The workbench link's traffic accounting and wire economy** (2026-11-18, the owner's
  direction: add a frontend-to-Rust-backend traffic statistic shown on the remote page, and
optimize the traffic toward the minimum —
  plan §10.5 landed): the Transport keeps the session's wire ledger (`src/remote/traffic.ts`
  — totals, per-frame-type bytes both directions, the compression's plain-vs-wire pair,
  and per-subject buckets where the frame names its subject: `invoke <cmd>` pairs each
  call with its RESULT, `event <name>` rides the subscription, channel data its own
  bucket), and the **Traffic page** (`trafficPage.ts`, reusing the settings page's shell)
  renders it live — the rate row diffed once a second, the type table, the top-14
  subjects folding into Other, a reset that zeroes the Transport's fields in place —
  reached from the drawer's Preferences row and its tappable footer, and the
  `remote.traffic` command (`tests/remoteTrafficPage.test.ts`). The economy half pulls
  every lever the codec already had: **uplink compression** (§10.5's other half — only
  the daemon's downlink compressed before): every uplink frame above the 256-byte
  threshold deflates through an ordered promise chain (JSON, MessagePack AND raw — a
  payload deflate cannot shrink keeps its bytes, so saving a file from a phone ships the
  source, not the source times four), the Relay inflating every inbound frame as it
  already did; **downlink raw compression** (daemon `conn.rs`): `emit` attempts deflate
  on Enc::Raw too — the file bytes a remote session reads are mostly text that collapses
  like JSON — probes advertising `deflate: false` are untouched; **the watcher merge**
  (§10.3, previously specced and unimplemented): the Relay coalesces each subscription's
  `studio://fs-changed` batches for 100 ms into one frame — same root unions its paths,
  the flags OR, a batch of another root flushes the pending one, a payload that is not
  the watcher's shape crosses untouched rather than lossy; **the saver tier**
  (`LISTEN`'s `saver` flag, the Transport stamping `dataSaverPreferred()` on every
  subscription): a data-saver session's watcher batches wait one second and its
  terminals coalesce at 50 ms instead of 16; and **the slim event envelope**: a LISTEN
  carrying `saver` (present, true or false — the new-browser marker) makes the Relay
  forward `{id, payload}` without the event name the browser reconstructs from its own
  subscription table (dispatch fills `spec.event`), while a legacy browser keeps the
  full `{event, id, payload}` — old daemons forward the field unparsed, old relays
  ignore it, so every mixed pairing degrades to today's bytes, never to breakage.
  `tests/remote.test.ts` pins the accounting, the compression, the merge and the slim
  envelope; the daemon's `conn.rs` tests pin raw compression with and without the
  client's cap.
  **The relay-restart subscription resync** (2026-11-18, the owner's report: the web page and the
  desktop app's state drift apart, so an opened file disappears again): the relay's per-session state — every
  event subscription a browser page established with LISTEN frames — lives only in the
  relay webview, while the browser's socket and the stateless invoke path survive a relay
  restart, so a restarted relay left the page looking healthy while it received no events
  at all: the PC's opens, closes and presence announcements died at the fresh relay (the
  workbench sync turned one-way), the phone's presence table then expired the PC and shut
  K11's gate besides, and the deferred closes the phone formed while alone flushed late —
  closing files the PC had re-opened in the deaf window. The Transport now rebuilds the
  subscriptions on the daemon's `relay-restarted` notice: one ATTACH crosses first as a
  READINESS BARRIER (the daemon's attach waits for the relay to be ready; relay-bound
  frames sent before that are silently dropped — only invokes answer with an error), and
  the round's ATTACHED replays every live LISTEN with its own stream id, so events route
  to the handlers already registered. Replays are strictly serialized (one round at a
  time — duplicate LISTENs on a live relay would double its events), attach-failed or a
  timed-out round retries on a bounded ladder, and a notice landing mid-round queues
  exactly one more; the relay replaces a same-stream replayed LISTEN by unhooking the
  previous backend listener first (`tests/remote.test.ts`).
  **The replica's file transfers** (2026-10-13): the mirrored Explorer's context menu is the
  PC's own — and since the desktop gained its own transfer rows (module 3's rewrite), the
  PC hides them while a viewer watches (`transferMenuShown` over the hostStub's cached
  viewer answer: a PC-run row would open a native dialog the phone cannot see), so the
  device's transfers are the viewer's to serve. A right click (or long
  press) that `explorerSpotAt` reads as an Explorer row, or the list's blank area (the
  workspace root, derived from the top-level rows: one shared parent is the single root,
  unrelated parents the multi-root virtual level), arms `explorerTransfer.ts`, which waits
  for the menu the PC builds — the desktop `.context-menu`, the phone shell's action sheet —
  and appends this page's own Download / Download as Zip / Upload Here entries to it. The
  appended rows carry `data-ggs-local` (input never forwards them; the entries shift nothing
  above, so the PC items' replay rects stay exact), their click closes the mirrored surface
  (an Escape for menus, a press on the sheet's backdrop — its Escape listener sits where a
  replayed key never lands) and rides `src/features/explorer/transfer.ts` (the shared layer) over this page's
  own transport, whose
  progress / notices report through `setTransferSink` — the replica installs
  `mirror/transferSink.ts` (a small toast; the workbench's `#notifications` never exists
  here), the own-UI workbench keeps ui.ts's toasts.
  `host.ts` keeps the viewers (hello every 10 s, forgotten after 35 s silent, the recorder
  stopped with the last one) and `hostStub.ts` loads it on the first hello, so a desktop
  nobody watches pays nothing. **Webview streams** (2026-10-12, §22.6): a page that runs
  its own workbench still shows the PC's one live page of each backend extension's
  webviews — Claude Code's chat view or tab — as a copy: `webviewCopy.ts` mounts a fluid
  viewer (laid out at the pane's own size, scrolled locally, following a scroller's end)
  in the pane, its up messages carry the stream (`view:<id>` / `panel:<ext>#<id>`), and
  `webviewShare.ts` on the PC records that one frame's document and replays the copy's
  taps and keys into it — or, for a frame staged on the loopback origin (a webview that
  embeds an agent iframe, module 12), drives the recorder that runs inside it
  (`frameAgent.ts`, postMessage both ways; the replica paragraph above tells it);
  `webviewFrames.ts` is the lookup the desktop's extension host
  registers (and the resolve of a view nobody showed yet) — so a question asked on
  either side streams on both. **The copy IS the chat UI** (2026-10-16, the owner's
  fifth-round direction, superseding the S2 session bridge of the same day: the remote Claude
  must not hand-write its own UI — use Claude's original UI — the hand-written native composer, cards
  and `chat/chatAck/chatState` bridge are withdrawn, whole): the remote types and clicks
  Claude's own composer and cards straight in the copy, every keystroke and tap replaying
  into the PC's page the way any copy input does, and the recorder has no skipped subtree —
  the composer's DOM, values, focus and caret cross like the rest of the page (K7's
  composer carve-out with them). **Scroll ownership** (2026-10-16, S3 —
  docs/remote-client-plan.md §9.2): a stream's scrolling has ONE owner at a time — the
  end that last interacted with the page, holding a 3-second lease its own further input
  renews. Only the owner's `scroll`/`wheel` replays execute (`webviewShare.ts`'s
  `gateScroll`); another end's scroll attempt is dropped — nothing transfers while the
  lease holds — and its author is told who holds (the `own` message, addressed to it),
  so its copy's pill names the holder ("Scrolling follows the PC" — `mountScrollHint` in
  webviewCopy.ts; a viewer's hello now carries its device label). The PC user's own
  wheel, touch or key on the frame takes `main` the ownership outright (trusted events
  only — the ones the replayer dispatches are not), so a remote never yanks the PC's
  view while they read; pointer, key and text from a non-owner still replay (clicking a
  commit row or typing is not scrolling) but take ownership only once the lease has
  lapsed. A lone viewer is always the owner — the pre-S3 behavior unchanged. A mirrored `webview.create` / `webview.reveal` opens the
  copy tab in the FOREGROUND whichever side clicked (2026-10-12, the owner's direction:
  a Claude chat or Git Graph page opened on one side must open on the other — the old
  background-unless-asked policy hid the copy behind the other side's current page), and
  closing an extension page closes it everywhere: the panel's tab id
  (`webview:<extId>:<panelId>`) is the same on every frontend, so the operation sync's
  `closeTab` message turns a copy's close on a phone into the PC panel's close (which
  reaches the extension, the backend's dispose mirror then clearing every remaining
  copy) — before, a closed copy left the PC's page open (the owner's report, same day).
  **Per-frontend webview instances** (2026-10-18, the owner's direction: the remote and the PC are
  different sizes — the git graph can be a phone page on the remote and a PC page on the
  desktop, no scrollbar sync needed —
  plan §22.9): the extensions the backend's curated set names (Git Graph alone; the ids
  live in Rust `ext_routing::per_frontend_webviews`, crossing to `src/` only as
  `ExtInfo.perFrontendWebviews`) get their OWN page in every frontend instead of a copy —
  the phone's pane mounts the extension's real document at the phone's size (the
  `sharesWebviews` gate turns false, so `mountWebviewView` / `mountWebview` take their own
  iframe path; `localizeAssetRoots` + the session's `assetUrl` serve the package's assets
  through the session's own authorized route), scrolled natively, keyboard and input
  native, no lease and no replay — while the PC keeps its own page. The plumbing: a remote
  frontend registers each mounted page with the backend (`ext_webview_hosted`, streams
  `view:<id>` / `panel:<ext>#<id>`, swept by `remote_host_frontend_gone`), and the
  backend's webview traffic (`webview.postMessage` / `webviewView.postMessage`, a panel's
  `setHtml`) mirrors to exactly those frontends — one addressed `ext-host-state` per
  target (`frontend` field), carried by that session's link alone (relay.ts filters it;
  the host matches its own frontend id exactly), so a copy-mode watcher (the chat) never
  carries another page's traffic. A remote page never re-resolves a view whose html the
  journal or a mirror already carried (a second resolve would reload every frontend's
  live page — the desktop's included), never reports webview-view visibility (the
  backend's one visible flag stays the desktop's truth), and drops mirrored traffic for
  streams it is not hosting (never queues it); the desktop's no-frame delivery queue is
  capped (8, drop-oldest) so a phone-driven stream cannot grow it without bound on a
  surface that never opens. A panel's html rides the journal behind its create, so a late
  frontend's own page of the config sheet boots. Panel lifetime stays shared (a close
  anywhere closes everywhere, like the tab sync); what is per-frontend is the page.
  **Cross-frontend operation sync** (2026-10-12, §22.7): two
  frontends running different UIs (the PC's desktop UI, a phone's own workbench) mirror
  each other's OPERATIONS, not pixels — every file open (with its line anchor), tab close,
  active-tab switch (an extension page's tab too — Git Graph or Claude Code's chat focused
  on one side comes forward on the other, a panel's own create never echoing as a switch),
  a diff or file-history tab (a Source Control change clicked, a history entry — its input
  crossing whole, revisions and paths only, so its tab id is the same on both sides and its
  focus and close key like an extension page's; a diff of an extension's provider text
  stays local — and so does the tab a side bar webview view moved into, "Open in New Tab":
  its page exists on one frontend alone, so no close or switch of it crosses)
  — each as one `studio://workbench-sync` message (paths only, well under 200 bytes; a
  mirror-mode page subscribes to nothing and pays nothing) landing on the other side's own
  workbench through `src/remote/workbenchSync.ts`: the open facade and the change hooks
  are wrapped for local
  operations, remote operations run raw and pre-mark an `announced` set (an echo can never
  re-announce; a local change mid-apply still crosses), a refused close settles both sides
  on "kept open", and the sync is silent until boot is through and local-only while a
  session restore rebuilds that frontend's own tabs. Sidebar view switches and side bar
  hides NO LONGER cross (2026-10-16, S1/G8: each frontend's layout is its own — K7's
  "only what opened" leaves the side bar out); `open`/`openTab` gained an `inactive` flag
  for the catch-up's background opens. **The phone's page is never dragged by a remote
  act** (2026-10-16, the owner's direction: the files page gets pushed to the front by other pages): the navigation
  policy (`platform/hooks.ts` `NavigationPolicy`) gained `holdPage` — while a hold is
  live, `revealEditorPage` is a no-op (the editor tab still opens; the page showing keeps
  its place), `nav.ts`'s `holdPhonePage` the remote implementation and the desktop default
  a no-op release. The sync pairs the hold with its `applying` depth (a remote open /
  active / close never pulls) and with `localOnly(true)`'s window (a session restore's
  active-tab activation lands in the background); the extension host holds one around a
  mirrored panel create / reveal (`frames.ts`'s `applyMirroredState` — another frontend's
  act, K7). What a phone's own user opens runs outside the walls and still navigates.
  **The presence gate and the catch-up** (2026-10-16, S1 — docs/remote-client-plan.md
  §7.0): `src/remote/presence.ts` keeps the table of which frontends are ACTIVE (the PC
  window while not hidden, a remote page while in the foreground) — every frontend
  announces `{k:'presence',by,active,device}` on the sync channel with a 60 s heartbeat
  and a 150 s TTL, the daemon's WINDOWS `visible` word (fed by the remote boot's
  `noteExternal`) is the PC's authoritative state, and one active frontend sends NO intent
  messages at all (K11 — the PC closed with a lone remote working pays nothing for its own
  operations). A frontend becoming active CATCHES UP (K14): it sends `stateRequest`, the
  most recently active other frontend answers `stateSnapshot` (open tab ids — paths and
  inputs, never contents), and the joiner merges by UNION (missing tabs open in the
  background, its own cross back as `inactive` opens, nothing ever closes, unsaved
  buffers survive) and takes the answerer's active tab — the PC reopening follows the
  remote's state. The catch-up's fresh-connect race is closed (2026-10-16, the owner's
  the remote editor does not sync-open the pages the PC has open"): a remote that just connected holds an EMPTY
  roster — the PC's heartbeat has not arrived and the connect's WINDOWS word landed before
  the table existed — so its start's own catch-up skipped ("no other active frontend")
  and nothing ever retried; now the WINDOWS external words are REMEMBERED
  (`noteExternalPresence`) and replay into the table at registration, and a roster that
  first names an active other (`onRosterChange`) triggers the catch-up too. Its hardening round (2026-10-12, the
  sync-bugs pass, `tests/remoteWorkbenchSync.test.ts` pins each): an applied open is
  verified LANDED (the editor reports a failed open as a notification, not a rejection — an
  unverified pre-mark rebounded at the next tabs diff as a close of the other side's
  healthy tab), a close arriving while its open is still in flight queues and applies when
  it lands (a lost close re-opened the sender's just-closed tab), the bookkeeping keys
  paths slash- and drive-case-insensitively like the editor's `samePath` (one file's two
  spellings oscillated close/open until both sides' tabs closed), a superseded open's
  pending activation never swallows a later real switch and a background open never pends
  one, a remote close of the ACTIVE tab holds the applying guard until the tab is really
  gone (a dirty tab's save dialog settles whenever the user answers, and the successor
  activation it then fires is the close's consequence, not a switch), and the side-bar
  hide rule keys on the session (a real phone's own UI), not the window's live phone-shell
  marker — the PC wearing it for a mirror viewer keeps crossing. `editorArea.ts`'s `closeFilePath` /
  `revealFilePath` (and `EditorGroup.editorForPath`) are the path-keyed landings. A fluid copy of a page that renders its content around
  the scroll position needs the copy's own scroll on the PC too (2026-10-12, the phone's
  git-graph-rs showed blank below its header): the copy reports each scroller's position
  as a fraction of its range (`k:'scroll'`, its pixels being another layout's), the
  replayer puts the PC's same scroller there and the virtualized list renders the window
  the viewer looks at; and the end-following pins only a scroller already at its end —
  the old scan dragged every scrollable element (git-graph-rs's list, restored at the
  PC's offset) into the unrendered space its spacer rows stand in for. A reload is a new hello and a new snapshot: nothing on the
  PC restarts, and a Claude turn keeps running whether any browser is open. While viewers
  watch, the window's page keeps the focus (`remote_mirror_focus` — WebView2's
  `Emulation.setFocusEmulationEnabled`), a hidden window is sized to the viewer
  (`remote_mirror_fit`, the desktop size restored on Show), closing the window only hides
  it (`remote_host_hide_main`).
  **The PC window lifecycle** (2026-10-16, L1 — docs/remote-client-plan.md §17, the G13
  fix): the close-to-hide decision asks the DAEMON's session count, not only the mirror
  viewers — the daemon pushes `ToInstance::Sessions { count }` whenever a session attaches
  or detaches (riding ahead of the Relay token on attach, and down to zero on the last
  detach), `remote_host_status` reports it as `remoteSessions`, and `closeHidesWindow`
  (boot.ts's pure half, `tests/remoteLifecycle.test.ts`) hides while a viewer watches, a
  `--remote-host` runs, or ANY session is attached — a remote on its own workbench used to
  lose the whole instance (backends, a streaming Claude reply) to the PC user's ×. The
  hide raises one OS notification (K15, `tauri-plugin-notification`; suppressed by the
  PC-level `remoteHideNotice` setting, and silently skipped wherever the OS refuses) and
  tells the presence table at once (`noteWindowHidden` — the gate closes before the
  page's own visibility event lands). The remotes' side of the lifecycle: the browser's
  `INSTANCE_DISPLAY` frame becomes
  `ToInstance::Hide` / `Show` on the control channel — "close the window on the PC" hides
  it, the session stays attached; the window switcher and the daemon's picker page badge
  minimized (`FromInstance::Update.minimized`, `main_minimized` + a Resized-event
  `note_main_resized` that pushes only on a real change) beside shown/hidden, and count
  their sessions. A hidden window keeps rendering on its own — hiding a
  Tauri window never tells WebView2 it is invisible (measured 2026-10-12: rAF and 10 ms
  timers at full rate, `visibilityState` "visible"); custom `additionalBrowserArgs` are
  ruled out, since every instance of the app shares one WebView2 browser process per
  user-data folder and an instance whose arguments differ from a running one's gets no
  webview at all (macOS: `backgroundThrottling: "disabled"`); a `--remote-host` instance builds its window hidden instead of not at all,
  and declines the daemon's idle exit (`Quit { idle: true }`). A phone viewer makes the
  hidden window phone-sized, and below 600 px the window wears the phone shell itself
  (`phoneShell.ts` — the shell below, its stylesheet, the pointer counted as coarse), so
  the phone sees the phone app 1:1; the drawer's browser-only rows (windows, transfers,
  Data Saver) stay out there. One window wears one UI at a time, so a page whose UI cannot be the window's
  runs its own workbench instead (`uiMode.ts`, 2026-10-12, the owner's direction: the PC
  keeps the PC UI while a phone uses the phone UI): a phone attaching to a window the PC
  user has on screen (WINDOWS' `visible`), or flipping to one when the tray shows it; the
  first viewer owning the window's fit, a viewer of the other form factor told `own` by
  the host; the viewer bar's Own UI button and `?frontend=1` on request, the
  `remote.liveView` command (the drawer's row) and `?mirror=1` back to the copy. The tray
  lists every window of this PC — its Windows submenu, hidden ones marked, a click the
  daemon's `Show` (`tray/mod.rs`'s `window_entries`). The viewer's stylesheets come from the desktop build through
  the daemon's `main/…` app-asset route (`remote_host::app_asset` — css, fonts, images
  only, never scripts or pages).
- **`ggs-config`** (2026-10-13, the owner's direction): Remote Access configured from a
  command line — an SSH session on a fresh machine sets the password and the relay and
  reads the links, no window ever opening. `src-tauri/crates/ggs-config/src/lib.rs` (ungated — the
  `ggs-node` sidecar pass compiles the whole lib without `desktop`, so the module is std +
  `serde_json` + `rpassword` only, its VSIX extraction over GGS Bash's pure-Rust zip
  layer, `archive.rs`'s `zip_entry`) drives the tray daemon's own CLI end to end: it finds
  the binary (the installed running copy under the remote root, an installed extension's
  package, or the daemon packed inside the bundled `ggs-remote.vsix` beside the app —
  extracted once into the root's `bin-incoming` staging dir, never the running `bin`),
  installs and starts it (`install --ggs-exe`), sets the access password through the
  loopback admin API (the value on a stdin pipe, never an argv a process listing could
  show; the prompt does not echo), sets the LAN listener's fixed port and protocol
  (2026-10-23, the owner's direction: LAN mode must support a custom port / `ggs-config` can
  pin a fixed port / can choose http or https — one `admin/config` patch, then a wait for the rebind
  that reports a port another program holds), optionally connects
  a relay (`hub/connect`), and prints the links (`print-link`; flags `--password` /
  `--port` / `--scheme` / `--bind` / `--server` / `--join-key` answer the prompts
  non-interactively, an empty answer keeping the current value, `--server ""` skipping
  the relay without asking; `--bind` never asks — an absent flag keeps the address, so a
  watchdog re-running the command never hangs on a new question). 2026-10-24, the
  owner's direction (run the remote right after install, no UI launch needed / start at boot /
  plain http may bind
  0.0.0.0): the configurator first runs the bundled-extension install the GUI
  boot pass performs, headless — `ggs --install-bundled` (lib.rs's run dispatch, over
  `cmd_ext::install_missing_bundled_headless` — no
  AppHandle, the store `~/.ggs/extensions`, the bundled roots resolved beside the
  executable the same way this crate finds the VSIX), which the `ggs-config` binary
  drives beside itself before configuring, so a fresh machine or a container
  never opens a desktop once for the `ggs-remote` VSIX to exist: the daemon installs,
  starts and registers its login autostart inside the same command (no app binary
  beside this one, or a failed install, keeps the extract-from-VSIX path — the store
  install is best-effort, never blocking the configuration); the login start itself names the stable copy in `~/.ggs/remote/bin`
  (`autostart.rs`'s `login_start_binary`, 2026-11-19), never the extension directory the
  CLI was spawned from — a login-started daemon holding a version's extension directory
  blocked every bundled upgrade of it on Windows (the boot-console report of that day);
  `find_daemon` carries the installed extension's directory alongside the
  running copy too, so every `ggs-config` re-run re-records it and the daemon's retirement
  check never goes stale on a box where no window's activation refreshes the path; and
  `bind` is honoured in every TLS mode — the daemon's `effective_bind` no longer narrows
  `tls: none` to 127.0.0.1 (a container's `-p` publishing and a cleartext LAN bind work
  directly; the cookie's `Secure` already follows the browser's actual protocol, so
  plain-HTTP sign-in sticks — the cost is the cleartext, stated where it lives). The
  same port is the Remote Access page's Service-section field, and port and
  protocol both are the tray pair page's LAN card (the web sets it too — `pair/listener`: the
  ticket alone before any password exists, the unlock after; the patch is
  `Config::listener_patch`, applied through the admin API's own `apply_config`); the status's
  `listenError` names a bind failure, every link builder names only the hosts the
  effective bind accepts on (`tls::link_hosts`), and the extension pushes only the
  `ggsRemote.*` settings the user set (a change event: the keys it changed) — a declared
  default never resets a port fixed from the CLI or the page. Reached as the `ggs-config` binary the installer carries
  beside `ggs` (`src-tauri/crates/ggs-config/src/main.rs`; 2026-12-08, the owner's
  direction: the `ggs config` subcommand spelling retired — the bare word read as the
  folder a plain `ggs <path>` launch opens, and the branch pre-empted that launch for
  every folder named `config`; the app's Cargo.toml dependency on the crate's lib went
  with it). This one module is the sanctioned exception
  to the module's naming seam (below): it names the daemon it drives.
- **The app side** (`src/remote/` + `remote.html` + `relay.html` + `vite.remote.config.ts` +
  `src-tauri/src/remote_host.rs` + `capabilities/remote-relay.json`): the same frontend with
  its `@tauri-apps/api` seam aliased onto the WebSocket shims (`tauriShim/`), the responsive
  shell (the five layouts above rotate the frame; `shell.ts` installs the host after the
  workbench's first frame), and the hidden Relay webview that executes a remote browser's
  invoke/Channel/listen calls with the real Tauri API. The Relay webview is built
  `background_throttling(Disabled)` and holds an `NSProcessInfo` activity assertion for
  its lifetime (`window.rs`'s `remote_sessions_awake`, macOS, release too): a permanently
  hidden WKWebView gets its DOM timers throttled to ~1 s and a fully hidden instance is
  App Nap's favourite target — either one alone turns the remote's terminal and mirror
  streams into second-long lurches (2026-10-16, "the macOS remote is very laggy"; the main window
  carries the same switch in tauri.conf.json since the §22 mirror). Terminal output also
  batches before its broadcast emit (`pty.rs`'s coalescer, 8 ms / 32 KiB): on macOS every
  emit evaluates JavaScript in every webview on the main thread, and a per-read emit let
  one chatty command drown the UI. The phone form factor is an app,
  not a shrunken desktop (redesigned 2026-10-12): one column of full-screen pages over
  one page model (`pages.ts` — the page showing is read off the workbench's own DOM, and
  going to a page always shows it, never toggles it away; the extensions' pages are found
  generically: views containers mirrored off the hidden activity bar, `scm/title`
  navigation launchers such as Git Graph — no plugin id), the app bar (`appBar.ts`: ☰,
  the page's title and subtitle — the open file and its folder, the branch and its
  changes — and the page's own action sheets: the editor's, the repository's git set,
  the terminal's), the bottom navigation (`bottomTabs.ts`: Files · Editor · Changes ·
  each extension's page, five at most, with the open-editors and pending-changes badges;
  a second tap reselects a list page to its top, and EVERY tap of the Editor opens the
  open editors list — §6.2's phone tab strip, the chooser between the pages the PC and
  this device have open (2026-10-16, the owner's "clicking edit never offers the choice of which page":
  the first tap used to only show the page; with nothing open the page's empty state
  answers instead of an empty chooser; the rail `navRail.ts` answers the same way — the
  portrait tablet has no app bar, its Editor item is the only switcher), and the rail
  carries the portrait tablet's page actions too (2026-10-18, the owner's direction:
  tablet mode was missing content some pages show in phone mode — the phone app bar's trailing cluster had no
  entry on the app-bar-less form): the ⋯ pinned in the rail's foot above the ‹ opens the
  current page's own sheet — the editor's actions, the git commands, the terminal's
  new/kill, the files ＋ sheet — and hides on the pages whose app bar carries none
  (Search); the landscape phone's rail hides it in CSS, its app bar owns the actions), the drawer
  (`navDrawer.ts`: every page, Go to File, the palette, this PC's windows, transfers,
  the full menus as sheets, Data Saver and Settings), the editor page's chrome
  (`editorSwitcher.ts`: the tab strip hidden, the open editors and the editor's actions
  as sheets, an empty state that is never a dead end), the editing row above the
  keyboard (`editorAccessory.ts`: Tab, arrows, undo/redo, comment, find, save — the
  arrows and Tab are the editor's own key events), the sheets every touch menu shares
  (`actionSheet.ts`: grabber, header, back step, drag to dismiss) — installed as `ui.ts`'s
  menu presenter, which answers before BOTH menu entry points (`showContextMenu` and
  `showMenuBelow`, 2026-10-13: the SCM pane's "More Actions…", a tree view's "…" overflow
  and the tab strip's overflow dropped desktop floating panels whose submenus cascaded
  left and right of them on a phone; on the phone every menu is the sheet, its submenus
  drilling in with a back step) — and the phone's back
  button closing the overlay on screen (`backStack.ts`: the closers STACK — a sheet over a
  full-screen page peels one layer per back, one entry re-armed while layers remain — with
  the stay guard at the stack's bottom, 2026-10-18: a back that peels every layer shows
  the "press back again to leave" hint instead of exiting, the entry deliberately left
  un-armed for the window so a second back leaves, silence re-arming — a phone browser's
  edge-swipe back never drops the session by accident); the
  page-stack shells' page-back entry is `pageBack.ts` — while a page covers the editor the
  app bar leads with ‹ (`appBar.ts`), the portrait tablet's rail carries ‹ at its head
  (`navRail.ts` — the form draws no app bar), and the system back key rides backStack as
  the page's bottom closer; `responsive.ts` marks a raised
  keyboard (`data-keyboard`) and the body follows the visual viewport, so the bars step
  aside or lift with the content. A horizontal drag over the page column pages the bottom
  navigation's ring (`swipeNav.ts`, wired in `shell.ts`, 2026-10-18 — the owner's
  direction: on a phone remote, browser gestures exit the page — left/right swipes now switch
the bottom buttons): leftward to the
  next destination, rightward to the previous, rubber-banded at the ends; the page follows
  the finger (translate + edge glow) and the commit is a two-phase slide — the page out in
  the swipe direction, the destination in from the other side, reduced motion collapsing
  it to a jump. The claim yields to the gestures that own their drag (a swipe-reveal row,
  a horizontally scrollable strip, a slider, a surface marked `data-owns-gestures` — the
  image viewer's pinch, pan and gallery swipe) and the click that ends a drag never
  activates the row under it; the old left-edge `swipeBack` is gone — the bezel's own
  back keeps its native meaning and the stay guard turns it into the in-app back. The
  touch polish rides the same pass: the workbench's list rows answer `:active` on coarse
  pointers and the bottom bar's pill presses down as it darkens. The quick input (palette, quick
  picks) becomes a full-screen page (`remote.css`) that carries its own ‹ back row —
  `quickInput.ts` builds the row on every form (the desktop card hides it: Esc and the
  outside click serve there) and answers `dismissQuickInput()`, and `quickInputBack.ts`
  rides that close on the system back key as backStack's TOP closer while the input is
  open on a page-stack shell (2026-10-16, the owner's direction: the full-screen form
  left no way down — no outside to click, no Esc key, and the back key left the
  workbench) — and every file opens read-only with a
  lock button in the app bar — one tap reconfigures that editor editable in place, the
  next locks it again (`editLock.ts`, the button in `appBar.ts`; 2026-10-12 it replaced
  the unlock bar that took a row above the editor; the compartment leads the extension list because CodeMirror's
  `readOnly` facet combine honours the first value — `editor.ts` and `docEditView.ts`
  each reconfigure their own). Settings is the phone's own page (`settingsPage.ts`,
  2026-10-12: the desktop dialog's 720 px two panes leave a 390 px screen a 130 px strip,
  unreadable): one column of categories as drill-in rows, each level sliding in from the
  right with a back step, the phone's back popping one level at a time before it closes
  the page; booleans are row switches, choices (theme, language, enums) pick from an
  action sheet, numbers step in a − value + sheet snapped to the setting's own step, the
  File Associations catalogue and text/JSON extension settings edit in their own level or
  sheet, the root's search spans every category and the extension declarations, and Data
  Saver sits under a Remote Access category — all driving the same registry the desktop
  dialog drives (`SETTING_DEFS` + `updateSetting`, extensions through `saveExtSetting`,
  enum writes unified in `applyEnumSetting`); `installPhoneSettingsEntry` routes the
  drawer's row and the `workbench.openSettings` command (the palette, an extension's
  `workbench.action.openSettings`) to the page on the phone and restores the desktop
  command verbatim off it. The shell's own small widgets — the aria-hidden codicon glyph
  and the `.ggs-switch` toggle both the drawer and the settings page draw — live in one
  place (`widgets.ts`, on platform/ui's icon). The pages are page-stack navigation (`nav.ts`): an editor
  activating (`editor.ts`'s activate) closes the side view and the Terminal page above
  it, the panel showing (`panel.ts`'s show; a covered panel's toggle reveals it instead
  of hiding it unseen) closes the side view — over the `workbench.toggleSidebar` /
  `workbench.togglePanel` commands; before this, a file tapped in the explorer and a
  Terminal tab tap both opened beneath the overlay and looked dead. The phone chrome has
  a preview over the scripted backend (`dev/remote-phone.html`) and a screenshot pass
  (`scripts/probes/remote-phone-shots.mjs`).
  Traffic stays on demand: the Explorer pages huge
  directories over `list_dir_page` behind a "load more" row (`explorer.ts`, remote shell
  only), and the windowed-open threshold (`openThreshold.ts`) routes big files to the
  windowed editor at a sixteenth of the desktop cut. The remote hardening round
  (2026-10-12, browser-tested to a green live check): the Service Worker's cache lookups
  are bounded (`sw.ts` — a CacheStorage op wedged behind a large concurrent `put` once
  held a webview's parser-blocking stylesheet forever, and no frame extension's page
  ever finished loading; a lost race falls through to the network and refills), the
  editor area's overlay sync runs on a timer as well as rAF (`editorArea.ts` — a page
  the compositor never paints starves rAF, and a webview panel opened there stayed
  invisible), `ensure_relay` waits out the asynchronous window destroy before rebuilding
  (a rebuild racing it failed "already exists" and no relay ever came back), a backend's
  start settles are announced (`ext_process.rs`'s `ext-backend-state` — the Extensions
  view's "not running" no longer outlives the backend it described), a re-attached
  frontend recovers what it lost (`ext_routing`: a `webview.reveal` for a panel whose
  frontend died moves it to the asker, `webviewView.setHtml` joins the replay journal —
  before this a page reload left every extension panel unopenable and the sidebar's
  webview views blank), and the explorer's context menu hides the desktop-only
  "Reveal in File Explorer" on the remote shell — its transfer entries (2026-10-12; since
  2026-10-13's rewrite one vocabulary in every environment, module 3's `src/features/explorer/transfer.ts`:
  a file's Download, a folder's Download as Zip and Upload Files / Folder Here, riding
  `downloadTo` / `uploadInto` — progress toast, per-file failures collected and notified,
  never a silent hang; the wire transport loads on first use, so the desktop bundle never
  carries it). Uploads stay confined to the open
  folders server-side (`cmd_fs`'s `fs_write_chunk` / `fs_upload_offset` canonicalize the
  target, missing tail included, and refuse outside them — the download side's §7.8 rule;
  one process lock serializes chunks), and a download's Content-Disposition carries the
  RFC 5987 `filename*` beside the ASCII fallback, so a Chinese name no longer downloads as
  mojibake (the daemon's `content_disposition`). The menus a browser session cannot use
  drop at the source (`workbench.ts`'s `menus()`: New Window and Open Developer Tools for
  any remote session — both would open on the PC, invisible to the browser — and Keyboard
  Shortcuts plus the Editor Layout submenu on the phone form factor; Paste runs through the
  clipboard plugin there, a browser forbidding `execCommand('paste')`). `GGS_HOME` now relocates the extension
  store, the symbol index, the settings and the locale (the hermetic probes relied on
  it; before, the real `~/.ggs` leaked into every probe run).
  The module's seams are enforced:
  `scripts/check-seams.mjs` keeps `__TAURI_INTERNALS__` inside `src/remote/tauriShim/` and
  the plugin id out of the app tree — `remote_config.rs` (the `ggs-config` CLI above)
  alone excepted: its job is to find and drive the daemon by name.
- Tests: `tests/remoteMirror.test.ts` (the replica: snapshot and every mutation kind into
  the copy, URL tokens, the CSP drop, the sequence-gap resnap, the input replay, the host's
  viewer lifecycle, the transfer entries joining the mirrored
  menu and sheet with locally-run clicks, and §9.2's scroll ownership — the lone viewer's
  replay, the drop under another's lease with the holder told, the transfer once the
  3-second lease lapses, the non-owner's click still replaying, the PC's wheel taking
  the panel back, and the follow-hint pill's name and clear), `tests/remoteLayouts.test.ts` (the five layouts:
  each device class's arrangement, the §4.2 switch — parts move, never rebuild, so the
  tabs, the dirty marks and the terminal session are the same DOM across all five — the
  overlays closing and the navigation state carrying across a switch, and §5.7's phone key
  gating), `tests/remoteFiles.test.ts` (the files page's §6.1 acceptance: the row layout,
  enter-and-back with the scroll restored, the sentinel's paging, the sort rules, the
  long-press multi-select — its count bar, its one-zip multi download, the confirmed
  delete — and the path bar's chips and sibling sheet), `tests/remoteScm.test.ts` (the
  phone Source Control page: the branch row and the shared branch sheet's switch /
  new-branch flows through the backend, the commit card's state-following label and its
  stage-all-and-commit, the group verbs, the row tap's diff and the ⋮ sheet, and the
  message kept across a device-class switch), `tests/remotePages.test.ts` (P2's
  §6.3/§6.6: the swipe gesture's mechanics over a stand-in row, the change rows carrying
  the strip through a real SourceControlView on the page-stack marker — and none without
  it — and the output-follow state machine's grace, drop, catch-up and timer stacking),
  `tests/remote.test.ts` +
  `tests/remoteResponsive.test.ts` (the shims, transport,
  relay engine; the phone's page model, app bar, navigation, drawer, sheets, editing row
  and settings page; the transfer layer — chunked resumable uploads with per-file failure
  collection, the download ticket flow and its refusal; M10's end-to-end crypto — the
  browser twin of the tray service's e2e core against the committed cross-implementation
  vectors), `tests/remoteWorkbenchSync.test.ts`
  (the cross-frontend operation sync: the shared-bus core, a real EditorArea under the sync,
  the wired workbench, the extension pages across frontends, and the hardening round's
  regression cases), the daemon and hub crates' `cargo test`,
  `tests/e2e/remote/` (the Playwright browser specs — `npm run test:e2e-remote`, the
  Chromium/Firefox/WebKit matrix against TLS daemons: WebKit grants plain-HTTP localhost no
  Secure-cookie exemption, so the specs ride the shipping self-signed shape; the workbench
  pair behind `GGS_REMOTE_E2E_FULL=1` and a build that bundles claude-code; and
  `mirror.spec.ts`, the DOM replica's input layer in a real engine over the dev server
  alone — no daemon — whose WebKit run is the regression guard for 2026-10-17's Safari
  fix: WebKit silently drops every listener the page registers on a sandboxed document
  without `allow-scripts`, which left the mirrored Claude chat unable to take a tap or a
  keystroke in Safari while Chrome worked),
  `scripts/probes/remote-live-check.mjs` (the live LAN end-to-end probe),
  `scripts/probes/remote-lifecycle-check.mjs` (§18's lifecycle probe, L2: the app under
  `GGS_TEST_HOOKS=1`, the §18.1 `remote_debug_snapshot` command as ground truth over the
  session's invoke path, every scenario a walk of §18.2's events with the invariants
  re-checked per step; carries T4's core — the remote closing and opening the PC window,
  I1/I5/I7/I9 — with the T1–T18 matrix, the random sequences and the long run to grow on
  it; `LIFECYCLE_TRACE=1` dumps every frame), and `src-tauri/src/remote_debug.rs` (the
  test-only snapshot command itself: refused unless `GGS_TEST_HOOKS=1`, listed in
  check-ipc's TEST_ONLY_COMMANDS; the main window's created/pageLoads counters and
  routing's served-frontends set live with it),
  `tests/remoteRound.ts` (§17.3's remote round: the sweeps re-run with every invoke
  crossing the real shim chain — tauriShim → Transport → frames → RelayEngine — against the
  same scripted handlers; the mock Channel carries the `__GGS_CHAN__:` stream marker),
  `scripts/probes/remote-hub-multi-check.mjs` (the multi-PC live probe: one Hub, two
  daemons in hermetic homes, two `--remote-host` instances, one browser user on both
  `/u/<uuid>/` links — session/Cookie/Storage isolation, the kick reaching only one PC,
  rate-limit isolation, the front-door guards; both link shapes `/u/<uuid>/` and
  `/u/<uuid>` serve the PC, never a router 404) and
  `scripts/probes/hub-load.mjs` (the Hub load probe: N fake PCs with real Ed25519
  handshakes, M browser sessions, Hub RSS/CPU to `metrics.json` under `remote.hubLoad`;
  its config sets `handshake_rate = 0`, the knob that lifts the default 10 handshakes
  per minute per IP). CI:
  `remote-daemon-test` (three OSes) and `remote-hub-test` in `studio.yml`.

### 20. Data Table

A `.csv` / `.tsv` measurement export opens as CANoe's data table: the backend sniffs the
file's shape from the first kilobytes — the delimiter (`,` `;` tab `|`), whether the first
record is a header (a record carrying any number is data), every column's name and whether
it is predominantly numeric — and keeps streaming the records into a document in the
background; the table browses what has landed, the way the CAN raw trace does.

- Frontend: `src/features/data/csvView.ts` (the view: the toolbar's Table / Plot mode
  chips, the virtual-scroll table — a natively horizontally scrolling column space under a
  synced header, the No. gutter sticking left, one row height under a coarse pointer with
  a finger's momentum over `src/scroll/touch.ts` — the header click that sorts, and the
  live chip over the walk), `src/features/data/csvPlot.ts` (the plot: every selected
  numeric column as a line over one shared x axis — a column, or the row's own position —
  drawn with the CAN charts' SVG vocabulary and palette; the wheel zooms the x window
  about the cursor, a drag pans, double-click resets, and every window change refetches
  that range at full resolution with the y axis rescaled to it), `src/features/data/{index,types}.ts`
  (the facade), `src/platform/ipc/csv.ts` (the typed seam)
- Backend: the `ggs-csv` crate (`src-tauri/crates/ggs-csv/`): the RFC-4180 record reader
  (quoted delimiters, escapes and newlines carry across chunk boundaries), the sniff, the
  walk that lands rows in batches and keeps per-column numeric tallies (a `nan` cell is a
  number for the tally and a gap for the plot), the windowed `rows_of` over a memoized
  sort (numbers first, then text case-insensitively, empties last — descending reverses
  the values, never the groups), and `series_of` — one pass per selected column under one
  lock, min/max-bucket decimation to ≤ 4096 points per series (a one-sample spike inside a
  million-row range still draws) with the range's stats — behind the
  `src-tauri/src/csv_commands.rs` adapters (`csv_open` / `csv_count` / `csv_rows` /
  `csv_series` / `csv_close`, the raw CAN log's document shape carrying cells instead of
  frames; `src/scroll/touch.ts` holds the touch scroll and coarse-pointer vocabulary the
  CAN pages re-export)
- Tests: `tests/csvView.test.ts` (the routing, the table's window and its sort cycle, the
  walk's live chip, the plot's auto-selection, the y chips and the x select), the
  `ggs-csv` crate's in-crate tests (the reader's chunk boundaries, the sniff, the sort's
  three groups, the decimation's spike), the dev harness's `?scroll=1` Data table surface
  (the wheel's rows, the sort, the plot's draw and its zoom refetch)

### 21. Memory Dump Viewer

A Windows user-mode minidump (`.dmp` / `.mdmp` — Task Manager's "Create dump file", a
crash handler's save) opens as a carver's workflow over process memory: the backend
parses the `MDMP` header and its stream table in one pass (modules, the memory map, the
system row, the process row — the parser tolerates the quirks the live 456 MiB msedge dump
taught us: a `Version` field that is not the spec constant, the newer `Header64` wide
directory, and the newer dumper's self-describing stream heads), then carves the dumped
memory regions for embedded files by magic signature while the list browses.

- Frontend: `src/features/dump/dumpView.ts` (the view: the overview strip — arch, OS, PID,
  threads, modules, memory, streams, crash/live — the Files / Modules tab chips over the
  carve scan's streamed results, the family / per-format / verification / query / min-size filters
  hiding everything off-target (client-side over the delivered entries, each chip naming
  its own count), a header row with a select-all checkbox over column labels, per-row
  checkboxes with click / ctrl+click / shift+range selection and Ctrl+A over the filtered
  set, image previews in place over a hex head for the rest with the module rebuild
  cards, the extract row's output folder with the selection's running total and Extract
  Selected / Extract Filtered, and a preview's two opens — extract-and-open in the app's
  own viewer through the caller's routing, or extract-and-hand-to the system's default
  application),
  `src/features/dump/dumpModel.ts` (the list's pure model: carve names, byte formatting,
  the filter, the hex head), `src/features/dump/{index,types}.ts` (the facade),
  `src/platform/ipc/dump.ts` (the typed seam), `src/platform/fileIcons.ts`'s
  `isDumpFile` (the routing predicate the Explorer shares)
- Backend: the `ggs-dmp` crate (`src-tauri/crates/ggs-dmp/`): the header + stream
  directory (classic u32 and wide u64 layouts, the row-count heuristic picking the stride
  that recovers more valid rows), the ModuleList / Memory64List / MemoryList readers
  (self-describing entry sizes stepped, never hardcoded), `carve.rs` — the classic
  carver's format table (header magic + per-format structural validator) over a single
  in-memory read of the dump — every validator slice reads the buffer, memchr drives every
  magic and trailer pass — with VA attribution and module containment per hit. The
  validator set is fitted byte-for-byte against the reference carver's extraction of a
  real 332 MB SumatraPDF minidump (2026-11-15, the owner's direction: extract only
  these files, and ggs must behave the same — 905 entries at identical offsets and sizes, the cross-carver
  diff riding `real_dump --entries`): PNG ends at the CRC-stamped IEND with no minimum
  size, JPEG walks the APP0-led marker chain to the SOS, cursors and icons carve per
  directory entry (a 32bpp BITMAPINFOHEADER bitmap whose XOR + AND planes add up to the
  entry's declared length, or an embedded PNG), TrueType requires a sorted directory of
  known sfnt tags, a collection's v2 DSIG trailer extends it, AVI needs its hdrl LIST,
  PDF stops at the first %%EOF plus its newline, MP3 hides behind an ID3 tag, and the
  loose shapes (BMP/GIF/WMF/TGA/ZIP/RAR) are validated structurally — `verify.rs`,
  the structural second pass each entry carries as its `verified` flag (PNG's chunk chain
  with per-chunk CRCs, JPEG's marker walk with the EOI at the end, the declared-length
  containers re-added up, SQLite's page arithmetic, the sfnt directory) that the view
  filters out by default — and `pe.rs`, the module
  rebuild that maps a loaded image's sections back to their `PointerToRawData` slots into
  a disk-layout PE (pages the dumper skipped land as zeros, honestly) — behind the
  `src-tauri/src/dump_commands.rs` adapters (`dump_open` / `dump_scan` streamed over a
  Channel with `Generation` cancellation / `dump_preview` base64 / `dump_extract` per-item
  progress / `dump_cancel`)
- Tests: `tests/dumpViewer.test.ts` (the routing, the streamed list, the filters — family
  and per-format — the image preview, the checkbox / ctrl / shift / Ctrl+A multi-select,
  the extract's coordinates, the preview's two opens, the modules tab, the mid-scan
  cancel), the
  `ggs-dmp` crate's in-crate tests (synthetic minidumps built in a tempdir: the wide
  variant, the MemoryList fallback, the carve's hit/validation/dedup, the PE rebuild over
  a region hole, and the every-format guarantee — one dump carrying a crafted sample of
  each of the catalogue's 33 formats, every one carved at its offset with its exact size
  and extracted byte-identical), the dev harness's `Memory dump viewer` surface (mocked
  backend: the overview strip, the streamed list, the type chip, the image preview, the
  modules tab), and `real_dump <file> --scan` — the crate's example that parses and
  carves a real dump from the command line

## Development workflow

### 22. ELF Inspector

An ELF image (`.elf` / `.axf` — the embedded toolchains' output) opens as an inspector over
the bytes: the summary card (class, endianness, type, machine, entry, the rough ROM/RAM
split — allocated non-writable sections are the flash-ish footprint, the writable ones the
RAM), the program headers, the section table, and the symbol table — the kept functions and
objects (sized ones only) sorted largest first and windowed through the backend, with a
case-insensitive filter the backend applies. The reader is hand-written in the `ggs-elf`
crate (ELF32 and ELF64, both endiannesses, no `object`/`goblin` dependency); `elf_open` /
`elf_symbols` / `elf_close` are the commands, the parsed images held in `ggs_elf::ElfState`.

- Frontend: `src/features/elf/elfView.ts` (the view: the summary card, the mode chips —
  Sections / Symbols — over one body, the virtual-scrolled symbol table on the scroll
  model), `src/features/elf/{index,types}.ts` (the facade), `src/platform/ipc/elf.ts` (the
  typed seam), `src/platform/fileIcons.ts`'s `isElfImage` (the routing predicate)
- Backend: the `ggs-elf` crate (`src-tauri/crates/ggs-elf/`) behind the
  `src-tauri/src/cmd_elf.rs` adapters
- Tests: `tests/elfView.test.ts` (the routing, the summary, the sections, the symbol
  windows and their filter, dispose releasing the document), the crate's own parse tests
  (a hand-built ELF64 fixture asserted section by section)
- Dev probe: `dev/dev-harness.html`'s ELF inspector surface

### 23. Device Tree

A device tree opens as one tree whichever form it came in: a `.dtb` blob read off its FDT
magic (the big-endian header, the token-stream structure block, the string table, the
memory-reservation pairs) or `.dts` / `.dtsi` source parsed through a tolerant tokenizer
(`` /dts-v1/ `` directives, `/memreserve/` pairs, labels, `&label` overlays as named nodes,
`/delete-node/` and `/delete-property/` honoured, preprocessor lines skipped to their line's
end). Every property value keeps its own reading — strings, hex cells, raw bytes, `&phandle`
references — and the view spells it back the way the source wrote it, with collapsible nodes,
a search box pruning to the matching nodes and their ancestors, and the Text button (source
files only) making the same one-button journey to the editable text.

- Frontend: `src/features/devtree/devTreeView.ts` (the tree, the prune, the reservations
  line), `src/features/devtree/{index,types}.ts` (the facade), `src/platform/ipc/devtree.ts`
  (the typed seam), `src/platform/fileIcons.ts`'s `isDevTreeFile` (the routing predicate)
- Backend: the `ggs-dts` crate (`src-tauri/crates/ggs-dts/` — the blob walk and the source
  parser answering one `DtsDocument`) behind the `src-tauri/src/cmd_dts.rs` adapter
  (`devtree_open`, one shot, no state)
- Tests: `tests/devTree.test.ts` (the routing, the tree render, the toggle, the prune, the
  failure banner, the Text swap), the crate's own parse tests (a hand-built blob asserted
  node by node beside the source spellings)
- Dev probe: `dev/dev-harness.html`'s device tree surface

### Before you change anything

1. Identify the module(s) the change belongs to from the map above. A change that needs
   three or more modules usually means a missing command or backend service — design that
   first.
2. Read the module's existing files and its test file; match their structure and naming.
3. Check `docs/ggs-development-plan.md` §3 for a principle that constrains the approach, and
   §5 for a milestone that already scopes the work.

### While changing

- Keep each change inside its module. Cross-module interaction goes through the command
  registry (`commands.ts`), workbench events, or a backend command — never by reaching into
  another module's DOM or state.
- Prefer extending an existing command, setting or backend service over adding a parallel
  one. Search for the existing implementation before writing a new one.
- New user-visible behaviour needs a command (with title and enablement), an i18n key for
  every string, and — if configurable — a `SETTING_DEFS` entry so it appears in Settings.
- Streaming backend work must be cancellable and deliver a first batch quickly; check how
  the search does it (the `ggs-index` crate's `search`, behind `cmd_search.rs`) before
  inventing a new pattern.

### The per-change method (the open-source skill packs)

What to touch is above; how to work is standardized here, adapted from the open-source
skill packs that set the 2026 professional baseline for agent-driven development — all
MIT, all plain `SKILL.md` markdown under the Agent Skills spec GitHub Copilot has spoken
natively since 2025-12. Install the packs where the harness hosts them
(`npx skills add addyosmani/agent-skills` serves 70+ agents; Claude Code:
`/plugin install superpowers@claude-plugins-official`); where it cannot, this section
carries the standard itself:

| Pack | What it standardizes | Adoption |
| ---- | -------------------- | -------- |
| `obra/superpowers` | The development method — brainstorm → write plan → execute → test-first → systematic debugging → review, as mandatory auto-triggering workflows | the most-adopted development-methodology pack (≈293k ★, 2026-09) |
| `addyosmani/agent-skills` | The engineering depth — spec-driven development, five-axis code review, OWASP hardening, measure-first performance, ADRs | ≈100k ★ |
| `anthropics/skills` | The format itself — the Agent Skills spec, the skill template, the document and webapp-testing skills | ≈179k ★ |

Bound on every change:

1. **Design before code.** A non-trivial change opens with one screen of design notes:
   the module it belongs to, the existing command / setting / backend service it
   extends, and the test that will prove it. If the shape is unclear, brainstorm it to
   a decision first — the module map decides where a file goes, not the cursor's
   position.
2. **Plan in verifiable steps.** Break the change into steps that each end green
   (`npm run typecheck`, `npm test`, `cargo test`); the steps are the session's todo
   list, and a step that cannot be verified is not a step.
3. **Red-green where it bites.** A bug fix begins with the failing test — the module's
   `tests/<module>.test.ts` or the Rust test beside the command — red, then the fix,
   then green. A refactor keeps the tests green throughout; behaviour never moves
   without a test that pins it.
4. **Debug systematically, never by trial.** Reproduce → isolate (the smallest failing
   case; `dev/dev-harness.html` scenarios and `scripts/probes/` exist for this) → root
   cause → fix → keep the reproducing test. No fix ships without a check that fails
   without it.
5. **Review before declaring done.** Walk [Definition of done](#definition-of-done)
   plus the seam rules, the i18n keys and the module map. Security-relevant surfaces
   (IPC commands, the extension host, `ext_fs` confinement, `cmd_assoc`'s registry and
   PATH writes) get an extra OWASP pass; perf-relevant changes cite the measured
   number — module 14 measures, numbers not adjectives.
6. **Verify, then report honestly.** Claim done only what the checks prove; anything
   skipped or unverified is named in the commit body, never implied away.

### Definition of done

A change is complete only when every line below holds. Report anything you could not verify.

- [ ] `npm run typecheck` passes.
- [ ] `npm test` passes, including the seam check it runs as global setup.
- [ ] Backend changed → `cargo test --all-features` and
      `cargo clippy --all-targets --all-features -- -D warnings` pass in `src-tauri/`.
- [ ] Changed behaviour is covered: the module's `tests/<module>.test.ts` extended, Rust
      tests added beside the command, harness scenario added where jsdom cannot reach.
- [ ] Every new or moved source file is listed in the [Module map](#module-map) under its
      module.
- [ ] No new user-visible string bypasses `t(key)`.
- [ ] No generated file or `target/` output is staged.
- [ ] Version bump (if any) touched `package.json`, `src-tauri/tauri.conf.json` and
      `src-tauri/Cargo.toml` together.
- [ ] A packaged regression was ruled out by running under `npx tauri dev` when the change
      touches boot, assets, the seams, IPC, or anything `prepare.mjs` produces.

## Invariants

These are the rules that keep the codebase navigable and the coupling to the engine
contained. The build enforces the first two; reviewers enforce the rest.

**Seam rule — TypeScript and CSS (enforced by `scripts/check-seams.mjs`).**
The app names nothing of any extension: the patterns `graph_request`, `gitgraph/`,
`GitGraphStudioConfig`, `out.min` and `web/styles` may not appear anywhere under
`src/` or `static/` (moved 2026-09-23: the two seam files were deleted with the native
graph host). The Git Graph view is the plugin's own page, served over `ggs://` and hosted by
the generic extension platform; the app's only interface is the page/commands surface of
`extHost.ts`. The check runs on every `prepare.mjs`, every Vite build and dev-server
start, and as vitest's global setup.

**Seam rule — Rust (enforced by `src-tauri/build.rs`).**
Nothing under `src-tauri/src/` may name the `git-graph-core` crate — `build.rs` scans
everything under `src/` and fails the build on any reference. The engine lives only inside
the package as its `.node`; no module of this tree links or loads it directly (the
extension-host sidecars load it: ggs-node's N-API host by default, a real Node runtime
under the opt-in).

**Extensions run like VS Code: one extension-host process per package.**
Every `node` backend hosts on the bundled pretend Node runtime (`ggs-node`, the
`node-runtime` feature) — the app never depends on, or spawns, a system Node, and ggs-node
is itself the N-API host a package's `.node` addon (the engine `git-graph.node`) loads
through. The real-Node extension host (`node node-host.cjs`, `src/hosts/nodeHost.ts` — `.node`,
ESM, workers and `node_modules` behave natively, the `vscode` API crossing ggs-ext/1 as
`ggs.hostRequest`s the workbench serves) is the explicit `GGS_REAL_NODE=1` opt-in; the
sandboxed frames host main-only packages with no backend, and the deleted C-ABI hosts
(`git-graph-backend`) are gone.
Nothing links an engine crate (`cargo tree -e normal` finds `git-graph-core` nowhere).
Reads still never
spawn a process per call — the backend is a long-lived, warm sibling process
(`ext_process.rs` keeps every declared backend running; `ext_protocol.rs`'s `ggs-ext/1`,
thread-per-request), reached over a pipe, not launched fresh each time. Writes still never
spawn `git` anywhere except `src-tauri/crates/ggs-git/src/runner.rs`; the panel's Git channel is fed from that
single runner, and the write path stays entirely in the app process.

**One module, one responsibility.**
A source file belongs to exactly one module and the map is the contract. If a file does not
fit any module, the module map is wrong — fix it explicitly, do not leave the file orphaned.

**Product-grade naming.**
User-facing modules, views, commands and settings carry commercial names (File Explorer,
Source Control, CAN Trace Analyzer), consistent with the README and the Extensions view.
Internal identifiers stay technical (`cmd_fs.rs`, `ext_process.rs`).

**User data lives under `~/.ggs/`.**
Settings, keybindings, snippets, extensions, indexes and logs go there (layout: plan
Appendix B). Nothing user-specific is written into the repository or the install directory.

**Three-file version bump.**
`package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml` carry the same
version and change together.

**i18n for every user-visible string.**
Key strings in `src/platform/i18n.ts`, resolve with `t(key)`. Missing translations fall back to
English, never to an empty string.

**Nothing generated in the source tree.**
`prepare.mjs` writes only to `target/studio/`; `vite build` bundles `index.html`,
`ext-host.html` and `relay.html`, and the remote workbench build
(`vite.remote.config.ts`) writes under `target/studio/dist/remote/`; `dev/` pages never
ship.

## Testing

Tests mirror the modules.

| Layer | Location | Harness |
| ----- | -------- | ------- |
| Frontend unit / view | `tests/<module>.test.ts` (e.g. `scm.test.ts`, `explorer.test.ts`, `canLog.test.ts`) | vitest + jsdom; `tests/tauriMock.ts` scripts every Tauri `invoke`, records calls, and replays backend events; most files share the `vmThreads` pool, whose snapshot environment is named explicitly in `tests/vmSnapshotEnvironment.ts` — vitest's default resolution is a bare dynamic `import()` inside the vm context that dies with `ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING` on the Node 20 line |
| Frontend scenario | `tests/scenarioHarness.test.ts`, `tests/scenarioFixtures.ts`, `tests/helpers.ts` | Multi-view flows over the same mock |
| Frontend sweeps | `tests/commandSweep.test.ts`, `tests/uiSweep.test.ts`, `tests/themeContrast.themes.test.ts` | Every command executes; layout and WCAG invariants hold for every theme |
| Backend unit | `#[cfg(test)]` beside each command; `src-tauri/src/test_git_helpers.rs` | Scratch repositories with an isolated git config |
| Backend integration / perf | `src-tauri/tests/it/perf.rs` | Synthetic repository, `GGS_PERF_FILES` |
| Manual / visual | `dev/dev-harness.html`, `dev/hex-probe.html` | Real Tauri IPC or the scripted fake backend |

Conventions:

- A new module adds `tests/<module>.test.ts`; a changed module extends its existing file.
- The extension's page-bundle stubs (`vscode` / Node / `fs` shims) live with its packer,
  in the extension repository's `studio/stubs/`.
- Backend tests must not depend on the developer's global git configuration or on network
  access; use `src-tauri/src/test_git_helpers.rs`.
- Do not weaken a sweep or budget test to make a change pass. If a `src-tauri/tests/it/perf.rs` budget
  must move, change it deliberately there and say why in the commit.

## Code style

- **Indentation**: tabs in TypeScript (semicolons, double quotes); Rust follows `cargo fmt`'s
  default style (4-space indent, reordered modules and imports) - the tree was reformatted to
  it once, 2026-09-17, and stays on it.
- **Formatting and lint**: Rust is `rustfmt`-clean and `clippy -D warnings`-clean.
  TypeScript is `tsc --strict`-clean; there is no separate linter, so keep to the surrounding
  idiom.
- **Comments** state what the code cannot show: why a path exists, what a seam may touch,
  which invariant a branch protects. Every source file opens with a module doc comment
  (`//!` in Rust, a `//` comment block in TypeScript) stating its mission — match the existing
  ones.
- **Frontend idiom**: `el()` for DOM construction, `ui.ts` primitives for quick input,
  menus and notifications, codicons for icons, CSS variables from the theme files for
  colour. No inline styles for theme-dependent colours.
- **Backend idiom**: one `cmd_<domain>.rs` per domain; commands return `Result<T, String>`
  with user-readable errors; long operations stream over a `Channel` and stop on a
  cancellation generation (the `ggs-index` search pattern, `cmd_search.rs` the adapter).
- **Naming**: camelCase TypeScript, snake_case Rust, kebab-case files under `scripts/` and
  `dev/`, `cmd_<domain>.rs` for backend command modules.
- **Language**: all documentation and code comments are written in English — never Chinese
  (or any other language) in docs, comments, or written prose in the tree. User-facing
  strings are exempt: the i18n tables (`src/platform/i18n/{en,zh-cn}.ts`) carry the
  Chinese translations on purpose.

## Commits and pull requests

- **Conventional Commits**: `feat:`, `fix:`, `docs:`, `test:`, `build:`, `perf:`,
  `refactor:`, `chore:`; optional scopes name the module or layer (`feat(scm): …`,
  `fix(tauri): …`, `build(ci): …`).
- **Commit message format — title plus bullets, English only** (never Chinese):
  - **Title** (the first line): `<type>(<scope>): <what changed>` — imperative mood,
    ≤ 72 characters, no trailing period, it says what changed for the user or the build.
  - **Body**: one blank line after the title, then a bullet list — one `- ` item per
    distinct change or behavior. Each bullet is a complete English sentence: what changed,
    in which file or function, and why (the invariant, the plan section or the report that
    motivated it). Put the most important fact in the first bullet.
  - Example:

    ```text
    feat(scm): the commit input keeps its draft across a refresh

    - `commitInput.ts` moves the draft message into the view state, so a background
      refresh no longer clears text the user is still typing.
    - The draft is restored only when the refresh did not complete a commit; a finished
      commit still empties the box.
    - Tests: `tests/scm.test.ts` pins the draft's survival and the commit's clear.
    ```

- One logical change per commit — if the bullets would describe two unrelated changes,
  split the commit.
- **Never commit**: `target/`, `out/`, anything `prepare.mjs` regenerates, `metrics.json`.
- Branch model (plan §9): `main` is always releasable; milestone branches are `ggs/mN-*`;
  one PR per task. A PR is mergeable when the checks in
  [Definition of done](#definition-of-done) pass and CI is green.
- Releases are cut by pushing a `v*` tag after the three-file version bump;
  `release.yml` builds and publishes the installers.

## Reference

| Topic | Where |
| ----- | ----- |
| Architecture principles | `docs/ggs-development-plan.md` §3 |
| Hard acceptance targets for 1.0 | `docs/ggs-development-plan.md` §4 |
| Milestones and task breakdown | `docs/ggs-development-plan.md` §5 |
| Size playbook / performance budgets | `docs/ggs-development-plan.md` §6–7, `scripts/measure.mjs` |
| VSIX package format and extension host | `README.md` → *Extensions* |
| Quality and release process | `docs/ggs-development-plan.md` §9 |
| Agent skill packs (the per-change method) | [obra/superpowers](https://github.com/obra/superpowers), [addyosmani/agent-skills](https://github.com/addyosmani/agent-skills); the format itself — [anthropics/skills](https://github.com/anthropics/skills) |
| `~/.ggs/` layout | `docs/ggs-development-plan.md` Appendix B |
| Repository layout | `README.md` → *Layout* |
| Seam rules, as code | `scripts/check-seams.mjs`, `src-tauri/build.rs` |
| Extension Platform feature surface | `docs/extension-platform-features.md` |
| Engine API contract | the extension repository's `native/core/src/api.rs` (`git_graph_core::Engine`) |
