# Git Graph Studio

**Git Graph Studio (`ggs`)** is a cross-platform desktop engineering workbench built with **Tauri 2, Rust, TypeScript, Vite, and CodeMirror 6**. It combines a VS Code-style shell and Git workflow with persistent symbol navigation, static code analysis, embedded/automotive/binary file inspectors, an OS sandbox, remote browser access, a pure-Rust extension host, and a **45-tool Model Context Protocol (MCP) server** for AI coding assistants.

## Contents

- [Core Capabilities](#core-capabilities)
  - [Workbench, Editor & Version Control](#workbench-editor--version-control)
  - [Persistent Code Intelligence & Navigation](#persistent-code-intelligence--navigation)
  - [Static Code Analysis](#static-code-analysis)
  - [Embedded, Automotive & Binary Inspectors](#embedded-automotive--binary-inspectors)
  - [Extension Platform & AI Providers](#extension-platform--ai-providers)
  - [OS Sandbox & Security Isolation](#os-sandbox--security-isolation)
  - [Remote Access](#remote-access)
- [Architecture & Module Map](#architecture--module-map)
- [MCP Server & Claude Code Plugin](#mcp-server--claude-code-plugin)
- [Command Line Interface (`ggs`)](#command-line-interface-ggs)
- [Remote Access CLI & Docker Setup](#remote-access-cli--docker-setup)
- [Installation & Building from Source](#installation--building-from-source)
- [CI, Code Signing & Releases](#ci-code-signing--releases)
- [License & Third-Party Notices](#license--third-party-notices)

---

## Core Capabilities

### Workbench, Editor & Version Control

- **Workbench Shell**: VS Code-style Explorer file tree with Git status coloring, Command Palette, customizable keybindings, i18n, theme system (`Auto (System)` follows OS), Compact/Comfortable density, `prefers-reduced-motion` support, and `F6` region focus cycling.
- **Split Editor Groups**: Full VS Code-style editor splits (`Ctrl+\` family, orthogonal cuts, spatial/sequential group focus, maximize/join/reset, and drag-and-drop tab edge docking with proportional space reclamation).
- **Text & Large-File Editing**: CodeMirror 6 editing with syntax highlighting, autocomplete, find/replace, and a Rust rope-backed fast viewer for million-line files plus an address-aligned **Hex Viewer** and **Hex Compare**.
- **Diff, Merge & Folder Compare**: Side-by-side Git diff editor (word-level highlights, collapsed unchanged regions, `F7` accessible change navigation, revert-chunk arrows, in-place `Ctrl+S` saving on the modified pane), three-way Merge Editor, and recursive Folder Compare.
- **Source Control & Integrated Terminal**: Stage, unstage, discard, commit, and file history backed by the `git` CLI (`ggs-git`), alongside an xterm.js + ConPTY/PTY terminal. On Windows, the default shell is **GGS Bash** (`ggs-bash`), a bundled pure-Rust bash-compatible shell supporting Git Bash idioms (`/c/...`, `/dev/null`, built-in `awk`, `uname MINGW64`) with PowerShell available as an alternative.

### Persistent Code Intelligence & Navigation

Powered by a nine-volume persistent symbol index (`~/.ggs/index/`) and **Tree-sitter** grammars for **9 languages** (Rust, Python, Go, JavaScript, TypeScript, Java, C, C++, and C#, each gated by a Cargo feature):

- **Navigation & Search**: Go-to-Definition (with disambiguation lists), occurrence-narrowed Find References, Quick Open (`@` file symbols, `#` workspace symbols), Call Tree, and PCRE/literal Workspace Search with comment/string filtering.
- **Symbol Tool Windows**:
  - **Symbol Window & Relation Graph**: Active file imports, symbol outline, enclosing function locals/parameters, and an interactive box-and-arrow **Relation Graph** canvas supporting 13 relation directions (callers, callees, references, inheritance, members, containment) with drag, pan, zoom, ring expansion (`+`), and double-click re-rooting.
  - **Definition & References Panels**: Click-driven definition preview (full function/struct/enum/macro spans with pin support) and file-grouped reference inspector with collapsible function-body context folding.
  - **Symbol Hover**: Optional inline documentation popups (toggled via **Settings → Editor → Symbol Hover** or **View → Toggle Symbol Hover**).
- **Safe Semantic Refactoring**: Conflict-checked workspace **Rename Symbol** with grouped preview, all-or-nothing conflict rejection, word-boundary rewriting, and full encoding/BOM/line-ending preservation with automatic rollback on verification failure.
- **C/C++ Compile Context**: Active preprocessor macro resolution from `.ggs/conditions.json` and `compile_commands.json`, inactive `#ifdef` dimming, and `#define` macro expansion.

### Static Code Analysis

Open via `Ctrl+Shift+A` (Module 17) to run five streamed analysis views in the editor area:

| Analysis Tool | Description |
| --- | --- |
| **Module Analysis** | Interactive SVG architecture diagram built directly from the symbol store: module/file cards, fan-in/fan-out, instability, Tarjan SCC cycle detection (dashed red), topological layers, scoped drill-down with breadcrumbs, edge import/call-site inspector, and one-click **Copy Mermaid** (`flowchart TD`). |
| **Complexity & Hotspots** | Per-function cyclomatic complexity, cognitive complexity, Halstead metrics, Maintainability Index (MI), line count, nesting depth, and hotspot ranking (`complexity × references`). |
| **Dead Code** | Uncalled declarations across the workspace (exported symbols excluded by default). |
| **Security Scan** | Rule-based detection of hardcoded secrets, dangerous APIs, and weak cryptography, tagged with severity and CWE IDs. |
| **Import Graph** | Resolved file-to-file dependency graph and strongly connected import cycle chains. |

### Embedded, Automotive & Binary Inspectors

Git Graph Studio ships pure-Rust parsers and interactive viewers for systems, firmware, and automotive engineering files (most registered as default GGS file associations):

| Inspector | Supported Formats | Capabilities |
| --- | --- | --- |
| **CAN Trace & DBC** | `.blf`, `.asc`, `.dbc` | CANoe-style trace browsing, bus load & error frame stats, periodic jitter analysis, DBC node/message/signal bit-layout browser, and physical signal decoding (`VAL_` enums, scale/offset). |
| **ELF Inspector** | `.elf`, `.axf`, `.o`, `.so` | ELF32/64 KPI summary, stacked ROM/RAM footprint bar, collapsible program headers, filterable/sortable sections, dynamic libraries, virtualized symbol table, and binary size diffing. |
| **Linker Map** | `.map` | Multi-toolchain parser & diff engine (GNU ld, LLVM LLD, `armlink`, IAR ILINK): memory region usage bars, object/archive breakdown, sections, symbols, and discarded sections. |
| **Firmware Images** | `.hex`, `.ihex`, `.srec`, `.s19`, `.s28`, `.s37`, `.mot`, `.uf2` | Intel HEX (I8/I16/I32), Motorola S-Record (S0–S9), and Microsoft UF2 metadata, contiguous segments, checksum/CRC32 verification, hex preview, and firmware diffing. |
| **CMSIS-SVD** | `.svd` | ARM CMSIS-SVD (1.0–1.3) peripheral and register tree, address/reset/access metadata, bitfield layout, and live hex register value decoder. |
| **Kconfig** | `.config`, `defconfig`, `Kconfig`, `.kconfig` | Symbol state badges (`y` / `m` / `n`), section filtering, dependency/select tracking, and semantic Kconfig diffing. |
| **U-Boot FIT** | `.itb`, `.its` | Flattened Image Tree inspection (via `ggs-dts`): embedded images, load/entry addresses, compression, hashes, signatures, and boot configurations. |
| **Device Tree** | `.dts`, `.dtsi`, `.dtb` | Unified source and compiled blob node tree, reserved memory regions, labels, `compatible` strings, and properties. |
| **ASAM MDF** | `.mf4`, `.mdf` | ASAM MDF 3.x / 4.x channel groups, min/max/avg statistics, and inline SVG channel sparklines. |
| **ASAM ASAP2** | `.a2l` | ASAP2 (1.5–1.7) ECU calibration viewer for measurements, characteristics, axis points, and `COMPU_METHOD` conversions. |
| **Packet Capture** | `.pcap`, `.pcapng`, `.cap` | Classic PCAP and PCAPNG protocol distribution bars and packet dissection (including SOME/IP, DoIP, gPTP, and SocketCAN). |
| **Memory Dump Viewer** | `.dmp`, `.mdmp` | Windows minidump stream/module/memory-map inspection, VA-to-module resolution, streamed embedded-file carving with inline preview, and PE module reconstruction. |
| **Data Table** | `.csv`, `.tsv` | High-speed virtualized table browsing, column profiling (min/max/avg), sorting, and multi-column signal plotting. |

### Extension Platform & AI Providers

- **VS Code-Compatible `.vsix` Platform**: Install extensions from **Open VSX** or local `.vsix` files via the Extensions view. Core shell code maintains strict seam isolation (`scripts/check-seams.mjs`): the shell never hardcodes plugin internals.
- **Bundled Extensions**: Installers ship platform-specific Open VSX builds of **`neophack.git-graph-rs`** (the Git Graph engine and views) and **`Anthropic.claude-code`** (opt-out via `GGS_BUNDLE_CLAUDE_CODE=0` or CI checkbox, still installable on demand), alongside first-party **`ggs-remote`** and **`ggs-sandbox`** extensions.
- **Pure-Rust Extension Host (`ggs-node`)**: Extensions run in warm sibling processes backed by a bundled pure-Rust **Boa** JavaScript runtime (`ggs-node`) with N-API `.node` addon support over the `ggs-ext/1` stdio protocol. System Node.js is opt-in only (`GGS_REAL_NODE=1`).
- **AI Provider Switcher**: Switch between official Claude accounts (isolated under `~/.ggs/claude` and `~/.ggs/claude-accounts/<id>`, never touching `~/.claude`) and Anthropic-compatible gateways (DeepSeek, Zhipu GLM, Moonshot Kimi, NewAPI/OneAPI, custom endpoints). API keys are sealed at rest with **AES-256-GCM** under `~/.ggs/` and injected only into the backend process environment. Supports connection testing, `/v1/models` discovery, and `cc-switch` config import.

### OS Sandbox & Security Isolation

- **License-Separated Architecture**: The MIT-licensed host crate (`src-tauri/crates/ggs-sandbox`) handles policy configuration, command/PATH resolution, and subprocess wrapping, while the standalone **GPL-3.0** extension (`extensions-src/ggs-sandbox`) wraps `hanafubuki-agent-sandbox` as an independent `.vsix` package.
- **Granular Controls**:
  - **Filesystem Policies**: `plugin` (strict allowlist), `workspace-write`, `read-only`, or `off`, plus **Global Sandbox** mode to confine GGS itself to explicitly allowed directories.
  - **Network Policies**: `all` (internet + LAN), `external` (internet only), `internal` (LAN/localhost only), or `none` (offline).
- **Strictly Local-Only Settings**: Sandbox configuration is blocked from Remote Access at both frontend and backend layers; only the local desktop window can view or modify sandbox policies.

### Remote Access

Use Git Graph Studio from a phone, tablet, or another computer via the **`ggs-remote`** extension (`extensions-src/ggs-remote`):

- Low-memory background tray daemon speaking HTTPS + binary WebSocket (`ggs-remote/1`), with login autostart and mDNS discovery.
- Supports self-signed local CA, custom PEM certificates, plain HTTP behind a loopback reverse proxy/tunnel, or remote traversal via a self-hosted `ggs-remote-hub` relay.
- Headless CLI configuration via `ggs-config` (see [Remote Access CLI & Docker Setup](#remote-access-cli--docker-setup)).

---

## Architecture & Module Map

### Layered Rust Workspace (`src-tauri/`)

Crate dependencies follow a strict four-layer hierarchy enforced at build/test time by `scripts/check-crate-graph.mjs` and `scripts/crate-graph.json`:

```text
Layer 3 (Desktop App)     git-graph-studio (Tauri 2 shell, IPC commands, PTY, watcher, remote host)
                              │
Layer 2 (Sidecars & CLI)  ggs-node (Boa JS host) · ggs-bash (Windows shell) · ggs-config (Remote CLI)
                              │
Layer 1 (Domain Engines)  ggs-fs · ggs-text · ggs-git · ggs-index · ggs-analysis · ggs-mcp
                          ggs-ext · ggs-providers · ggs-sandbox · ggs-shellenv · ggs-testkit
                          ggs-can · ggs-dbc · ggs-csv · ggs-dmp · ggs-elf · ggs-dts · ggs-embedded
                              │
Layer 0 (Foundation)      ggs-base · ggs-proto · ggs-remote-proto · ggs-codec
```

### 25-Module System (`modules.json`)

Every TypeScript and Rust source file belongs to exactly one module (verified by `scripts/check-modules.mjs`):

| # | Module | Frontend (`src/`) | Backend (`src-tauri/`) |
| --- | --- | --- | --- |
| 1 | **Workbench Shell** | `src/workbench/`, `src/platform/` | `src-tauri/src/{main,lib,boot,cli,window,state,events,cmd_app,app_update}.rs`, `ggs-base`, `ggs-codec`, `ggs-shellenv` |
| 2 | **Command System** | `src/platform/{commands,keybindings,settings,i18n}.ts` | `src-tauri/src/cmd_assoc.rs` |
| 3 | **File Explorer** | `src/features/explorer/` | `ggs-fs`, `cmd_fs.rs`, `watcher.rs`, `cmd_media.rs` |
| 4 | **Quick Open** | `src/features/quickOpen/` | `src-tauri/src/cmd_fuzzy.rs` |
| 5 | **Workspace Search** | `src/features/search/` | `ggs-index`, `cmd_search.rs`, `cmd_symbols.rs`, `index_lease.rs` |
| 6 | **Editor Suite** | `src/features/editor/`, `src/platform/find/` | `ggs-text`, `viewer_commands.rs` |
| 7 | **Large-File Viewers** | `src/features/viewers/`, `src/scroll/` | *(uses `ggs-text` / `viewer_commands.rs`)* |
| 8 | **Compare & Merge** | `src/features/compare/` | *(uses `ggs-git` / `ggs-text`)* |
| 9 | **Source Control** | `src/features/scm/` | `ggs-git`, `cmd_scm.rs` |
| 10 | **Git Graph Engine** | *(external VSIX: `neophack.git-graph-rs`)* | *(external native engine over C ABI)* |
| 11 | **Integrated Terminal** | `src/features/terminal/` | `src-tauri/src/pty.rs` |
| 12 | **Extension Platform** | `src/features/{extensions,providers}/`, `src/hosts/` | `ggs-ext`, `ggs-proto`, `ggs-providers`, `ggs-node`, `cmd_ext.rs`, `ext_*.rs`, `cmd_providers.rs` |
| 13 | **CAN Trace Analyzer** | `src/features/{can,dbc}/` | `ggs-can`, `ggs-dbc`, `can_commands.rs`, `cmd_dbc.rs` |
| 14 | **Performance Lab** | `src/features/selftest/` | `measure.rs`, `stage_bench.rs`, `ggs-testkit` |
| 15 | **Build & Release** | *(pipeline in `scripts/` & `.github/workflows/`)* | — |
| 16 | **Symbol MCP Server** | `src/features/mcp/` | `ggs-mcp`, `mcp.rs` |
| 17 | **Code Analysis** | `src/features/analysis/` | `ggs-analysis`, `cmd_analysis.rs` |
| 18 | **GGS Bash** | — | `ggs-bash` (Windows bundled shell) |
| 19 | **Remote Access** | `src/remote/` | `remote_host.rs`, `remote_debug.rs`, `ggs-remote-proto`, `ggs-config` |
| 20 | **Data Table** | `src/features/data/` | `ggs-csv`, `csv_commands.rs` |
| 21 | **Memory Dump Viewer** | `src/features/dump/` | `ggs-dmp`, `dump_commands.rs` |
| 22 | **ELF Inspector** | `src/features/elf/` | `ggs-elf`, `cmd_elf.rs` |
| 23 | **Device Tree** | `src/features/devtree/` | `ggs-dts`, `cmd_dts.rs` |
| 24 | **Sandbox** | `src/features/sandbox/` | `ggs-sandbox`, `cmd_sandbox.rs` |
| 25 | **Embedded Formats** | `src/features/embedded/` | `ggs-embedded`, `cmd_embedded.rs` |

### Repository Layout

```text
git-graph-studio/
├── index.html                   Desktop workbench Vite entry (loads src/main.ts)
├── remote.html                  Browser Remote Access client entry
├── modules.json                 Machine-readable 25-module ownership map
├── package.json                 Frontend dependencies & npm scripts
├── vite.config.ts               Workbench Vite build & chunking config
├── vite.remote.config.ts        Remote client Vite build config
├── vitest.config.ts             Unit test config (jsdom + seam checks)
├── src/                         TypeScript workbench frontend (features, platform, workbench, hosts, remote)
├── static/                      Static assets & VS Code-compatible color themes (static/theme/)
├── src-tauri/                   Tauri 2 Rust backend & 25-crate Cargo workspace
│   ├── src/                     Tauri commands, IPC glue, PTY, file watcher, window & CLI boot
│   ├── crates/                  Internal L0–L2 Rust crates (ggs-*)
│   ├── vendor/                  Patched upstream crates (boa_*, wry)
│   └── .cargo/config.toml       Redirects Cargo build artifacts to target/studio/cargo
├── extensions-src/              First-party bundled extensions (ggs-remote, ggs-sandbox)
├── claude-plugin/               Claude Code plugin (.mcp.json, hooks, 6 slash commands, skill)
├── scripts/                     Build, seam/crate/doc/IPC checks, Open VSX fetcher, signing & probes
├── tests/                       Vitest suite with scripted Tauri backend (tests/tauriMock.ts)
├── dev/                         Dev-only harnesses (dev/dev-harness.html, dev/hex-probe.html)
├── docs/                        Architecture, module, remote, and CI design plans
└── .github/workflows/           CI (studio.yml) & tagged releases (release.yml)
```

---

## MCP Server & Claude Code Plugin

`ggs --mcp <repository>` (or the standalone `ggs-mcp <repository>` binary) runs a headless **Model Context Protocol** server over stdio backed by the shared nine-volume symbol index (`~/.ggs/index/`). It is designed for **token economy** via progressive disclosure (`project_overview` → `file_skeleton` → `code_slice` → `read_symbols`).

### Tool Catalogue (45 Tools · 6 Prompts · 3 Resources)

| Category | Count | Tools |
| --- | --- | --- |
| **Progressive Navigation & Reading** | 15 | `project_overview`, `directory_tree`, `file_skeleton`, `code_slice`, `read_symbols`, `file_outline`, `symbol_lookup`, `symbol_references`, `search_symbols`, `read_file`, `search_text`, `index_status`, `symbol_context`, `symbol_relations`, `file_dependencies` |
| **Static Code Analysis** | 9 | `analysis_call_graph`, `analysis_call_path`, `analysis_module_graph`, `analysis_module_edge_detail`, `analysis_metrics`, `analysis_dead_code`, `analysis_security`, `analysis_import_graph`, `analysis_import_cycles` |
| **Refactoring, Build & Git** | 8 | `index_refresh`, `symbol_rename`, `compile_context`, `git_status`, `git_log`, `git_diff_impact`, `git_blame_symbol`, `git_commit_detail` |
| **Binary & Embedded Senses** | 10 | `can_log_summary`, `can_signal_query`, `dbc_lookup`, `elf_inspect`, `elf_diff`, `dts_inspect`, `embedded_inspect`, `embedded_diff`, `dmp_summary`, `csv_profile` |
| **Desktop UI Handoff** | 3 | `ui_open_location`, `ui_show_relation_graph`, `ui_open_diff` |

- **6 MCP Prompts**: `blast-radius`, `arch-audit`, `safe-rename`, `can-triage`, `firmware-bloat`, `crash-triage`.
- **3 MCP Resources**: `ggs://workspace/overview`, `ggs://workspace/status`, `ggs://ui/active-editor`.

### Connecting AI Clients

- **Built-in Claude Code Extension**: Zero configuration required. Git Graph Studio automatically registers the `ggs` MCP server for the currently open workspace in `~/.ggs/claude/.claude.json` (or the active official account's state) and cleans it up when no folder is open. The sidebar's **MCP Server** page displays connection snippets, the tool catalogue, and recent call logs (`~/.ggs/logs/mcp.log`).
- **Claude Code CLI Plugin**: Load the complete plugin in [`claude-plugin/`](claude-plugin/) (includes PostToolUse index-sync hooks, 6 slash commands, and the `ggs-engineering-brain` skill):

```sh
claude --plugin-dir ./claude-plugin
```

- **Generic MCP Clients** (Claude Desktop, Cursor, Cline, etc.):

```json
{
  "mcpServers": {
    "ggs": {
      "command": "ggs",
      "args": ["--mcp", "/path/to/your/repo"]
    }
  }
}
```

---

## Command Line Interface (`ggs`)

The installers place `ggs` on `PATH` (NSIS hooks on Windows via `src-tauri/nsis-hooks.nsh`; `/usr/bin/ggs` on Linux `.deb`/`.rpm`).

```sh
ggs                                   # Open app (restores last folder)
ggs --new-window                      # Open a blank window without restoring last folder
ggs .                                 # Open the current directory
ggs <path>                            # Open folder, single file, or .ggs-workspace file
ggs --compare <left> <right>          # Open text diff (or hex compare for binary pairs)
ggs --hex <file>                      # Open file in the Hex Viewer
ggs --hex-compare <left> <right>      # Open address-aligned Hex Comparison
ggs --folder-compare <left> <right>   # Open two folders in Folder Compare
ggs-config [flags]                    # Configure Remote Access headlessly (the binary beside ggs)
ggs --install-bundled                 # Install bundled extension packages headless (no window)
ggs --mcp [path]                      # Serve repository over MCP (stdio)
ggs --measure <path>                  # Run headless performance probes (JSON on stdout)
ggs --help, ggs -h                    # Print all launch forms
```

### Multi-Instance & OS Integration

- Every `ggs` invocation launches an independent window and process with its own extension backends; shared state under `~/.ggs/` is written atomically.
- **File → New Window** (`Ctrl/Cmd+Shift+N`) opens a blank instance; **File → Open Folder / Open Recent** opens in a new window when the current window already has content.
- **Windows**: Taskbar right-click Jump List exposes recent folders and **New Window**.
- **macOS**: Dock right-click menu provides **New Window**; Finder **Open With** supports folders (`public.folder`), associated file types, and `ggs://` URI callbacks.

---

## Remote Access CLI & Docker Setup

### Headless Configuration (`ggs-config`)

Configure Remote Access from SSH or a container without opening a GUI window. `ggs-config` automatically installs bundled extensions (including `ggs-remote`), starts the background daemon, and registers login autostart:

```sh
ggs-config                                                      # Interactive setup
ggs-config --password pw --server https://hub.example.com       # Password + relay
ggs-config --port 8090 --scheme http --bind 0.0.0.0 --server "" # LAN HTTP, no relay
```

| Flag | Description |
| --- | --- |
| `--password <pw>` | Access password (8+ characters). Empty keeps the existing password. |
| `--port <n>` | Fixed LAN port `1–65535` (default `47615`). |
| `--scheme https\|http` | `https` (default) uses TLS (self-signed CA or custom cert); `http` disables TLS. |
| `--bind <addr>` | Bind address (default `0.0.0.0`; use `127.0.0.1` behind a same-host reverse proxy). Never prompts when omitted. |
| `--server <url>` / `--join-key <key>` | Optional `ggs-remote-hub` relay URL and join key (`--server ""` skips relay). |

> **Security Note**: Prefer `https` on untrusted networks. With `http`, credentials, session cookies, and file payloads travel in cleartext unless terminated by a reverse proxy or tunnel (set `"trustProxy": true` in `~/.ggs/remote/config.json` when fronting loopback HTTP with TLS).

Daemon configuration lives in `~/.ggs/remote/config.json` (or `$GGS_HOME/remote/config.json`):

```json
{ "port": 50000, "bind": "0.0.0.0", "tls": { "mode": "self-signed" } }
```

### Running Headless in Docker

An adaptable starting point for headless Linux containers (remote windows still require a virtual display such as `Xvfb` started before `ggs-config`):

```dockerfile
FROM ubuntu:22.04
COPY git-graph-studio_*_amd64.deb /tmp/ggs.deb
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git xvfb xauth /tmp/ggs.deb \
 && rm -rf /var/lib/apt/lists/* /tmp/ggs.deb \
 && useradd -m ggs
USER ggs
ENV GGS_HOME=/home/ggs/.ggs
ARG GGS_PORT=50000
ARG GGS_SCHEME=https
RUN mkdir -p "$GGS_HOME/remote" \
 && printf '{"port": %s, "bind": "0.0.0.0", "tls": {"mode": "%s"}}\n' "$GGS_PORT" \
      "$( [ "$GGS_SCHEME" = http ] && echo none || echo self-signed )" \
      > "$GGS_HOME/remote/config.json"
COPY --chown=ggs entrypoint.sh /entrypoint.sh
ENTRYPOINT ["bash", "/entrypoint.sh"]
```

```bash
# entrypoint.sh
set -e
Xvfb :99 -screen 0 1280x900x24 &
export DISPLAY=:99
ggs-config --password "${GGS_PASSWORD:-}" --port "" --scheme "" \
  --server "${GGS_HUB:-}" --join-key "${GGS_JOIN_KEY:-}"
while sleep 20; do
  "$GGS_HOME/remote/bin/ggs-remote" status >/dev/null 2>&1 \
    || ggs-config --password "" --port "" --scheme "" --server "" --join-key ""
done
```

```sh
docker build --build-arg GGS_PORT=8090 --build-arg GGS_SCHEME=http -t ggs-image .
docker run -d -p 8090:8090 -v ggs-data:/home/ggs/.ggs -e GGS_PASSWORD='your-password' ggs-image
```

- Persist `~/.ggs` on a named volume to retain the password, local CA certificate, and relay identity across rebuilds.
- Use `--network host` on Linux when running `https` so the daemon's self-signed certificate and printed LAN URLs match the host's reachable IP.
- To avoid passing secrets via argv, pipe passwords directly: `printf %s "$pw" | "$GGS_HOME/remote/bin/ggs-remote" set-password`.

---

## Installation & Building from Source

### Installing a macOS Release

Releases built without Apple Developer ID signing carry an ad-hoc seal. Browser-downloaded `.dmg` files receive macOS Gatekeeper quarantine, which Sequoia flags as damaged. Install via `curl` (which avoids quarantine and automatically clears any quarantine attribute after verifying `SHA256SUMS`):

```sh
curl -fsSL https://raw.githubusercontent.com/neophack/git-graph-studio/main/scripts/install-macos.sh | sh
```

Pass a specific version (`bash scripts/install-macos.sh 0.1.24`) or set `GGS_INSTALL_DIR` to customize the destination. If you already installed a browser-downloaded `.dmg`, clear quarantine manually:

```sh
xattr -dr com.apple.quarantine "/Applications/Git Graph Studio.app"
```

### Building from Source

**Prerequisites**: Rust **1.94+** (`rust-toolchain.toml`) and Node.js **20+**.

```sh
npm install
npx tauri dev           # Run in development mode
npx tauri build         # Build platform installers
```

One-command build scripts run asset preparation, IPC/seam checks, Vite builds, and Tauri bundling:

- **macOS / Linux**: `bash scripts/build-studio.sh`
- **Windows**: `scripts\build-studio.bat`
- **Linux installers from Windows (Docker)**: `scripts\build-studio-linux.bat` (`.deb`) or `scripts\build-studio-linux.bat rpm` (`.rpm`)

### Build Artifacts & Disk Reclamation

All generated files (Cargo target, Vite dist, installers, coverage, `metrics.json`) live under `target/studio/` (gitignored), keeping the source tree clean:

- `src-tauri/.cargo/config.toml` points Cargo to `target/studio/cargo`. Configure your IDE's `rust-analyzer` target dir to `target/studio/ra` so it does not create a duplicate `src-tauri/target/`.
- Installers output to `target/studio/cargo/release/bundle/`.
- Reclaim incremental dev caches periodically from `src-tauri/`:

```sh
cargo sweep --time 30   # Drop incremental state unused for 30 days
cargo clean             # Full clean
```

### Testing & Dev Harness

```sh
npm test                # Vitest unit suite (jsdom + seam/crate/doc/module checks)
npm run typecheck       # TypeScript checks (app + E2E)
npm run measure         # Binary/installer size & backend probes
```

- `dev/dev-harness.html` runs the real workbench against the live Tauri IPC bridge under `npm run dev` (`http://localhost:5173/dev/dev-harness.html`) or against a scripted mock backend under `npm run dev:vite`. It is never bundled into release builds.

---

## CI, Code Signing & Releases

### Platform Build Matrix (`.github/workflows/studio.yml`)

PRs run tests and static checks; pushes to `main` and tagged releases build installers across all targets:

| Artifact | Build Environment | Compatibility |
| --- | --- | --- |
| `*_x64-setup.exe` (NSIS) | `windows-latest` | Windows 10/11 x64 |
| `*_amd64.deb` | `ubuntu:22.04` container | Ubuntu 22.04–26.04, Debian 12/13, Mint 21+, Pop!_OS 22.04+ |
| `*_arm64.deb` | `ubuntu:22.04` container (arm64) | Ubuntu 22.04–26.04, Debian 12/13 (arm64) |
| `*.x86_64.rpm` | `fedora:38` container | Fedora 38+, openSUSE Leap 15.6+/Tumbleweed |
| `*_aarch64.dmg` | `macos-latest` (arm64) | macOS 14+ arm64 (`full` workflow adds x64 dmg) |

Linux packages compile inside pinned floor containers matching **WebKitGTK 4.1** (Tauri 2's runtime requirement) and fail if binary glibc requirements exceed the container floor.

### Code Signing

Signing is controlled strictly via repository secrets through `scripts/signing.mjs` (builds gracefully degrade to ad-hoc/unsigned when secrets are absent). Generate and upload secrets with `scripts/gen-signing-secrets.mjs`:

```sh
node scripts/gen-signing-secrets.mjs \
  --p12 ~/certs/DeveloperID.p12 --p12-password … \
  --p8 ~/certs/AuthKey_XYZ.p8 --issuer <uuid> \
  --pfx ~/certs/codesign.pfx --pfx-password … \
  --gpg you@example.com --apply
```

| Secret(s) | Effect |
| --- | --- |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY` | Signs macOS `.app`/`.dmg` with Developer ID |
| `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`, `APPLE_API_KEY` | Notarizes and staples macOS releases |
| `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD` | Authenticode-signs Windows NSIS installer (SHA-256 + RFC 3161) |
| `GPG_PRIVATE_KEY` (+ optional `GPG_PASSPHRASE`) | Signs `SHA256SUMS.asc` for release verification |

### Publishing a Release (`.github/workflows/release.yml`)

To bump the version manually between releases, update `package.json`, `src-tauri/tauri.conf.json`, and `src-tauri/Cargo.toml` together. Pushing a version tag stamps the version across all targets and publishes a GitHub Release with installers and `SHA256SUMS`:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

---

## License & Third-Party Notices

- **Git Graph Studio Core**: [MIT License](LICENSE).
- **Standalone `ggs-sandbox` Extension** (`extensions-src/ggs-sandbox`): **GPL-3.0-only**, packaged and distributed as an independent `.vsix` wrapping `hanafubuki-agent-sandbox`.
- **Bundled Extensions & Third-Party Components**: Third-party libraries and Open VSX extension packages (`git-graph-rs`, `claude-code`, etc.) remain governed by their own licenses; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
