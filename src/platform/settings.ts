// The application settings (theme, display language, viewer outline), persisted through the
// same localStorage store as the rest of the state. Theme changes swap the workbench's theme
// stylesheet and re-apply the vscode-* body classes; every change dispatches an event so the
// parts that cache derived values (menus, terminals, the viewer's colors) can refresh.

import { providersShellRefresh } from '../platform/ipc/providers';
import { assocApply, contextMenuApply } from '../platform/ipc/assoc';
import { settingsRead, settingsWrite } from '../platform/ipc/settings';

import { hook } from './hooks';
import { load, save, syncJumpList } from './state';
import { setLocale, t } from './i18n';
import { el, notify } from './ui';

/** Whether this frontend is a remote session: its settings are the device's own (R0,
 *  docs/remote-client-plan.md §3.3) — they live in the session's scoped storage and never
 *  write the PC's `~/.ggs/settings.json`, and the PC's machine-level integrations (the
 *  OS associations, the PATH entry, the bridged shell refresh) are not its to touch. The
 *  gate refuses those commands for relayed traffic anyway; this keeps the session from
 *  asking. */
function remoteSession(): boolean {
	return hook('session').remote();
}

export type AutoSave = 'off' | 'afterDelay' | 'onFocusChange' | 'onWindowChange';
export type LinuxDmabuf = 'auto' | 'disable' | 'keep';
/** The shell a new integrated terminal opens (module 18) — a Windows-only concern:
 *  off Windows the terminal opens the system's own shell and this setting is not
 *  even shown. On Windows: Git for Windows' own Git Bash — the default since
 *  2026-10-13, its path found automatically (the registry, the standard install
 *  folders, or the git.exe on the PATH), with the bundled GGS Bash standing in
 *  wherever none is installed — GGS Bash itself (the pure-Rust bash-like shell that
 *  also backs Claude Code's tool calls, where no bash exists for them to find), or
 *  PowerShell. */
export type TerminalShell = 'powershell' | 'ggsBash' | 'gitBash';
/** What the right mouse button does inside the integrated terminal (module 11) —
 *  VS Code's `terminal.integrated.rightClickBehavior`: open the context menu, act as
 *  smart copy/paste, always paste, or nothing. */
export type TerminalRightClickBehavior = 'menu' | 'copyPaste' | 'paste' | 'nothing';
export type WorkbenchDensity = 'comfortable' | 'compact';
/** The window's device mode: the desktop workbench, or one of the remote app's touch
 * layouts (module 19's deviceShell) worn in this window — the small-screen Windows
 * handhelds' shape. `auto` keeps the desktop shell at every size. */
export type DeviceMode = 'auto' | 'phone' | 'tablet';
/** The extension host log's threshold (`extLog.ts`): what reaches the Output channel and
 *  `~/.ggs/logs/ext-host.log`. */
export type ExtensionLogLevel = 'trace' | 'debug' | 'info' | 'warn' | 'error';
/** The runtime a `node`-kind extension backend runs on (module 12): the bundled pure-Rust
 *  `ggs-node` (Boa) sidecar — the default, no system Node required — or a real system
 *  Node.js runtime (`node-host.cjs`, VS Code's own shape). A streaming AI backend (the
 *  chat extensions) interprets its own megabyte-scale bundle per send; on the bundled
 *  interpreter that is seconds where a real Node takes fractions of one. The spawn path
 *  reads the persisted `~/.ggs/settings.json` (the same file `terminalShell` rides), and
 *  falls back to the bundled sidecar wherever no usable `node` answers. */
export type ExtensionHostRuntime = 'bundled' | 'node';

export interface AppSettings {
	theme: string;
	locale: string;
	showOutline: boolean;
	/** VS Code's `files.autoSave`: never, a delay after the last edit, when the editor loses
	 *  focus (another tab, the sidebar, the terminal), or when the window does. */
	autoSave: AutoSave;
	/** `files.autoSaveDelay`, in milliseconds. */
	autoSaveDelay: number;
	/** `editor.minimap.enabled`: the scaled code overview beside the scroller. */
	minimap: boolean;
	/** `editor.stickyScroll.enabled`: the enclosing blocks pinned over the code. */
	stickyScroll: boolean;
	/** Zed's `scroll_sensitivity`: a multiplier on the wheel's distance. At 1 a mouse notch
	 *  is the system's lines per notch (three on Windows) — the wheel model is Zed's
	 *  (scroll/wheel.ts), on every viewer and editor, and nothing eases. */
	mouseWheelScrollSensitivity: number;
	/** Zed's `fast_scroll_sensitivity`: the multiplier Alt holds over the wheel's distance. */
	fastScrollSensitivity: number;
	/** `editor.bracketPairColorization.enabled`: brackets coloured by nesting depth. */
	bracketColors: boolean;
	/** `editor.fontSize`, in pixels - the code editors follow a CSS variable. */
	fontSize: number;
	/** `editor.tabSize`: how many spaces a level of indentation is (and Tab inserts). */
	tabSize: number;
	/** `editor.wordWrap`: break long lines at the viewport edge. */
	wordWrap: boolean;
	/** Whether the pointer resting on a symbol raises the quick-info card (module 6's
	 * hover — macro definition text, a struct or function body, otherwise the
	 * declaration). `editor.toggleSymbolHover` flips it. */
	symbolHover: boolean;
	/** `editor.snippetSuggestions`: offer snippets in the completion list. */
	snippetSuggestions: boolean;
	/** Offer workspace paths in the completion list when a fragment looks like one. */
	pathCompletion: boolean;
	/** The file extensions (no dot) GGS registers itself to open at the OS level - the
	 *  File Associations row in Settings; changing it re-registers via `assoc_apply`. */
	fileAssociations: string[];
	/** Whether the Explorer's right-click menu offers "Open with Git Graph Studio" on a
	 *  file, a folder, a folder background and a drive root (Windows; the static shell
	 *  verb Zed's installer writes, per-user HKCU). Re-applied at every boot, so the verb
	 *  always names the executable's current path. */
	explorerContextMenu: boolean;
	/** How the webview renders on Linux (`auto` disables the DMABUF renderer only when the
	 *  NVIDIA proprietary driver is detected). Read by the backend before the webview
	 *  starts, so a change takes effect on the next launch. */
	linuxDmabuf: LinuxDmabuf;
	/** `workbench.density`: how tightly rows, tabs and bars are packed (M7 7.3). */
	density: WorkbenchDensity;
	/** The integrated terminal's shell — read by `pty_create` per terminal, and by the
	 *  backend when it spawns the bridged claude-code backend (the persisted
	 *  `~/.ggs/settings.json` is the file that spawn path reads). */
	terminalShell: TerminalShell;
	/** The terminal surface's right-click behavior — read at click time, so a change
	 *  reaches every open terminal without a restart. */
	terminalRightClickBehavior: TerminalRightClickBehavior;
	/** How many lines of output a terminal keeps above the viewport
	 *  (`terminal.integrated.scrollback`). Applies to newly opened terminals. */
	terminalScrollback: number;
	/** `terminal.integrated.copyOnSelect`: the selection lands on the clipboard the moment
	 *  it is made (then a plain right-click paste or Shift+Insert completes the flow). */
	terminalCopyOnSelect: boolean;
	/** The terminal's font size, in pixels. Applies to newly opened terminals. */
	terminalFontSize: number;
	/** Zed's `use_smartcase_search`: a query containing an uppercase letter matches case
	 *  exactly, an all-lowercase query ignores case. The Match Case toggle shows the state
	 *  the query's case picked — and can still override it — in every search field. */
	searchSmartCase: boolean;
	/** The extension host log's level: warnings and errors (activation failures, handler
	 *  exceptions, unsupported API use) always reach the log at `info`; `debug` adds every
	 *  host request an extension makes, `trace` their answers. */
	extensionLogLevel: ExtensionLogLevel;
	/** Which runtime hosts a `node` extension backend (`bundled` = the Boa sidecar, the
	 *  default; `node` = a system Node.js through `node-host.cjs`). Read by the backend's
	 *  spawn path per start — a change reaches newly started backends, the Extensions
	 *  view's Restart picks it up at once. */
	extensionHost: ExtensionHostRuntime;
	/** Whether extensions may read the Claude Code conversations' live traffic (the
	 *  `ggs.claudeTap` relay): `ask` prompts once per extension and remembers the grant,
	 *  `deny` refuses every subscription (the revocation path: flip it and every tap
	 *  stops; flip back and extensions re-ask). */
	claudeTapAccess: 'ask' | 'deny';
	/** Whether closing the PC window while remote sessions keep the instance running
	also raises the OS notification that says so (§17.2, K15) — the "don't tell me
	again" of that notice, as a setting. PC device-level; never crosses to a remote. */
	remoteHideNotice: boolean;
	/** The window's device mode (`deviceShell.ts` reads it): `auto` keeps the desktop
	 * workbench; `phone` / `tablet` wear the remote app's touch layouts in this window —
	 * the portrait/landscape spelling follows the window's aspect, live without a restart. */
	deviceMode: DeviceMode;
	/** The download mirror for GitHub-hosted marketplace packages (2026-11-10, the
	 * owner's direction — the free-CDN acceleration question): the ghproxy URL-prefix
	 * convention, `https://mirror.example/https://github.com/...`. Empty downloads
	 * straight from github.com. */
	githubMirror: string;
}

export const DEFAULT_SETTINGS: AppSettings = {
	theme: 'dark-modern', locale: 'en', showOutline: false, autoSave: 'off', autoSaveDelay: 1000,
	minimap: true, stickyScroll: false, bracketColors: true,
	mouseWheelScrollSensitivity: 1, fastScrollSensitivity: 4,
	fontSize: 14, tabSize: 4, wordWrap: false, snippetSuggestions: true, pathCompletion: true, symbolHover: false,
	// dmp/mdmp joined the default 2026-11-18, dbc joined 2026-11-26, and the embedded
	// formats (elf/axf/map/dts*/dtb/srec/uf2/svd/fit/mdf/a2l/pcap*) joined 2026-12-03 —
	// formats which usually have no other handler; an install that predates this keeps
	// its stored list and picks them up through the row's reset button.
	fileAssociations: [
		'blf', 'asc', 'dbc', 'bin', 'hex', 'dmp', 'mdmp',
		'elf', 'axf', 'map', 'dts', 'dtsi', 'dtb',
		'ihex', 'srec', 's19', 's28', 's37', 'mot', 'uf2',
		'svd', 'config', 'kconfig', 'defconfig',
		'itb', 'its', 'mf4', 'mdf', 'a2l',
	],
	explorerContextMenu: true,
	linuxDmabuf: 'auto',
	terminalShell: 'gitBash',
	terminalRightClickBehavior: 'menu',
	terminalScrollback: 5000,
	terminalCopyOnSelect: false,
	terminalFontSize: 14,
	density: 'comfortable',
	searchSmartCase: true,
	extensionLogLevel: 'info',
	extensionHost: 'bundled',
	claudeTapAccess: 'ask',
	remoteHideNotice: true,
	deviceMode: 'auto',
	githubMirror: ''
};

/** The migration version stamped into every payload this release persists — the
 *  `appSettings` store in localStorage and `~/.ggs/settings.json` alike. The legacy-default
 *  migrations below cannot tell "an older release's shipped default" from "the same value
 *  re-picked in today's Settings dialog" (sticky scroll on, a sensitivity of 1, the fast
 *  scroll of 5 and GGS Bash are all selectable), so they may run only over a payload that
 *  predates them: one without this stamp. A stamped store skips the pass, which is what
 *  keeps a re-selected old default from being wiped again at every boot. */
export const SETTINGS_VERSION = 2;

/** A persisted payload's shape: the settings of its release plus the migration stamp. */
export type StoredSettings = Partial<AppSettings> & { settingsVersion?: number };

/** Any settings write persists the whole object, so a store from an older release pins the
 *  *default* of the day rather than a choice. The wheel sensitivities changed meaning with
 *  the Zed scroll model (a notch is the system's lines, not VS Code's 50 px): a value equal
 *  to any previously shipped default (1, 2 and 3 for the wheel, 5 for the fast one) is
 *  treated as "never picked" and follows the current default; any other value is the
 *  user's own and stands. Sticky scroll shipped defaulting to on and now defaults to off
 *  (2026-09-17): a stored `true` is that shipped default, not a pick, and follows. The
 *  glide setting is gone — nothing eases any more — and a stored one is dropped. The
 *  Terminal Shell default moved from GGS Bash to Git Bash (2026-10-13, the owner's
 *  direction — GGS Bash stands in where no Git Bash is installed): a stored `ggsBash`
 *  equal to the old shipped default follows, the same rule. Symbol hover shipped defaulting
 *  to on and now defaults to off (2026-11-26): a stored `true` from version < 2 follows.
 *
 *  The pass is one-shot per version (SETTINGS_VERSION above): a stamped payload — anything
 *  this release wrote — has already been through it and skips it; only a store from an
 *  older version goes through the corresponding pass. */
export function migrateStoredSettings(stored: StoredSettings): Partial<AppSettings> {
	const { smoothScrolling: _glide, settingsVersion: _stamp, ...rest } = stored as StoredSettings & { smoothScrolling?: boolean };
	const version = _stamp ?? 0;
	if (version >= SETTINGS_VERSION) return rest;
	const next: Partial<AppSettings> = { ...rest };
	if (version < 1) {
		if ([1, 2, 3].includes(next.mouseWheelScrollSensitivity as number)) next.mouseWheelScrollSensitivity = DEFAULT_SETTINGS.mouseWheelScrollSensitivity;
		if (next.fastScrollSensitivity === 5) next.fastScrollSensitivity = DEFAULT_SETTINGS.fastScrollSensitivity;
		if (next.stickyScroll === true) next.stickyScroll = DEFAULT_SETTINGS.stickyScroll;
		if (next.terminalShell === 'ggsBash') next.terminalShell = DEFAULT_SETTINGS.terminalShell;
	}
	if (version < 2) {
		if (next.symbolHover === true) next.symbolHover = DEFAULT_SETTINGS.symbolHover;
	}
	return next;
}

/** What a modern write persists: the settings plus the migration stamp, in localStorage
 *  (`updateSetting`, the boot pass) and `~/.ggs/settings.json` (the file persist) alike —
 *  the stamp is what keeps `migrateStoredSettings` to its single run. */
function persisted(): StoredSettings {
	return { ...settings, settingsVersion: SETTINGS_VERSION };
}

const storedSettings = load<StoredSettings>('appSettings', {});
const migratedSettings = migrateStoredSettings(storedSettings);
export const settings: AppSettings = { ...DEFAULT_SETTINGS, ...migratedSettings };
// A payload the pass rewrote is written back with its stamp, so the pass never runs over
// it again — only the stamp tells the next boot a `stickyScroll: true` apart from the old
// shipped default it once was. A pass that changed nothing writes nothing: a fresh store
// stays unwritten (a remote session's first-run device seeding must see it empty, §5.5),
// and values the pass left alone are not old defaults — they survive unstamped, since a
// no-op pass never erases anything.
if (storedSettings.settingsVersion !== SETTINGS_VERSION) {
	const { smoothScrolling: _glide, settingsVersion: _stamp, ...storedValues } = storedSettings as StoredSettings & { smoothScrolling?: boolean };
	if (JSON.stringify(migratedSettings) !== JSON.stringify(storedValues)) save('appSettings', persisted());
}
// A migrated shell default must reach the backend file too: the spawn path reads
// `~/.ggs/settings.json` (written only on setting changes), and a file still pinning
// the old default would keep spawning the old shell. Fires once, at boot.
if (migratedSettings.terminalShell !== storedSettings.terminalShell) persistSettingsFile();

/* ---------- The setting registry (M3 3.9): one row per setting, schema-driven ---------- */

export type SettingCategory = 'general' | 'appearance' | 'editor' | 'search';

/** How the generated Settings dialog renders one setting. `theme` and `locale` pick from
 *  THEMES / LOCALES; `enum` from its own options; a number gets bounds; a boolean a checkbox;
 *  `extensionList` renders the File Associations checkbox grid over the backend catalogue.
 *  `windowsOnly` hides the row off Windows — the Terminal Shell setting names shells that
 *  exist only there (elsewhere the terminal opens the system's own shell, and the row
 *  would be a dead control). */
export interface SettingDef {
	key: keyof AppSettings;
	category: SettingCategory;
	kind: 'boolean' | 'number' | 'enum' | 'theme' | 'locale' | 'extensionList' | 'string';
	options?: { value: string; label: string }[];
	min?: number;
	max?: number;
	step?: number;
	windowsOnly?: boolean;
	/** A `string` row's placeholder (the input hints at the expected shape). */
	placeholder?: string;
}

/** Every setting the workbench owns, in the order the Settings dialog lists them. The label
 *  and description come from the i18n tables (`settings.<key>` / `settings.<key>.description`).
 */
export const SETTING_DEFS: SettingDef[] = [
	{ key: 'locale', category: 'general', kind: 'locale' },
	{ key: 'fileAssociations', category: 'general', kind: 'extensionList' },
	{ key: 'explorerContextMenu', category: 'general', kind: 'boolean' },
	{ key: 'linuxDmabuf', category: 'general', kind: 'enum', options: [
		{ value: 'auto', label: 'settings.linuxDmabuf.auto' },
		{ value: 'disable', label: 'settings.linuxDmabuf.disable' },
		{ value: 'keep', label: 'settings.linuxDmabuf.keep' }
	] },
	{ key: 'extensionLogLevel', category: 'general', kind: 'enum', options: (['trace', 'debug', 'info', 'warn', 'error'] as const).map((value) => ({ value, label: `settings.extensionLogLevel.${value}` })) },
	{ key: 'extensionHost', category: 'general', kind: 'enum', options: [
		{ value: 'bundled', label: 'settings.extensionHost.bundled' },
		{ value: 'node', label: 'settings.extensionHost.node' }
	] },
	{ key: 'claudeTapAccess', category: 'general', kind: 'enum', options: [
		{ value: 'ask', label: 'settings.claudeTapAccess.ask' },
		{ value: 'deny', label: 'settings.claudeTapAccess.deny' }
	] },
	{ key: 'remoteHideNotice', category: 'general', kind: 'boolean' },
	{ key: 'githubMirror', category: 'general', kind: 'string', placeholder: 'https://your-mirror.example' },
	{ key: 'terminalShell', category: 'general', kind: 'enum', windowsOnly: true, options: [
		{ value: 'powershell', label: 'settings.terminalShell.powershell' },
		{ value: 'ggsBash', label: 'settings.terminalShell.ggsBash' },
		{ value: 'gitBash', label: 'settings.terminalShell.gitBash' }
	] },
	{ key: 'terminalRightClickBehavior', category: 'general', kind: 'enum', options: [
		{ value: 'menu', label: 'settings.terminalRightClickBehavior.menu' },
		{ value: 'copyPaste', label: 'settings.terminalRightClickBehavior.copyPaste' },
		{ value: 'paste', label: 'settings.terminalRightClickBehavior.paste' },
		{ value: 'nothing', label: 'settings.terminalRightClickBehavior.nothing' }
	] },
	{ key: 'terminalScrollback', category: 'general', kind: 'number', min: 100, max: 100000, step: 500 },
	{ key: 'terminalCopyOnSelect', category: 'general', kind: 'boolean' },
	{ key: 'terminalFontSize', category: 'general', kind: 'number', min: 6, max: 32, step: 1 },
	{ key: 'theme', category: 'appearance', kind: 'theme' },
	{ key: 'density', category: 'appearance', kind: 'enum', options: [
		{ value: 'comfortable', label: 'settings.density.comfortable' },
		{ value: 'compact', label: 'settings.density.compact' }
	] },
	{ key: 'deviceMode', category: 'appearance', kind: 'enum', options: [
		{ value: 'auto', label: 'settings.deviceMode.auto' },
		{ value: 'phone', label: 'settings.deviceMode.phone' },
		{ value: 'tablet', label: 'settings.deviceMode.tablet' }
	] },
	{ key: 'autoSave', category: 'editor', kind: 'enum', options: [
		{ value: 'off', label: 'settings.autoSave.off' },
		{ value: 'afterDelay', label: 'settings.autoSave.afterDelay' },
		{ value: 'onFocusChange', label: 'settings.autoSave.onFocusChange' },
		{ value: 'onWindowChange', label: 'settings.autoSave.onWindowChange' }
	] },
	{ key: 'autoSaveDelay', category: 'editor', kind: 'number', min: 100, max: 10000, step: 100 },
	{ key: 'fontSize', category: 'editor', kind: 'enum', options: [12, 13, 14, 16, 18, 20, 24].map((size) => ({ value: String(size), label: `${size} px` })) },
	{ key: 'tabSize', category: 'editor', kind: 'enum', options: [2, 4, 8].map((size) => ({ value: String(size), label: String(size) })) },
	{ key: 'wordWrap', category: 'editor', kind: 'boolean' },
	{ key: 'symbolHover', category: 'editor', kind: 'boolean' },
	{ key: 'showOutline', category: 'editor', kind: 'boolean' },
	{ key: 'minimap', category: 'editor', kind: 'boolean' },
	{ key: 'stickyScroll', category: 'editor', kind: 'boolean' },
	{ key: 'mouseWheelScrollSensitivity', category: 'editor', kind: 'number', min: 0.1, max: 10, step: 0.1 },
	{ key: 'fastScrollSensitivity', category: 'editor', kind: 'number', min: 1, max: 20, step: 1 },
	{ key: 'bracketColors', category: 'editor', kind: 'boolean' },
	{ key: 'snippetSuggestions', category: 'editor', kind: 'boolean' },
	{ key: 'pathCompletion', category: 'editor', kind: 'boolean' },
	{ key: 'searchSmartCase', category: 'search', kind: 'boolean' }
];

/** A setting's value differs from its default (the dialog's "modified" marker). The JSON
 *  comparison is for `fileAssociations` - array identity never matches a default literal. */
export function isSettingModified(key: keyof AppSettings): boolean {
	return JSON.stringify(settings[key]) !== JSON.stringify(DEFAULT_SETTINGS[key]);
}

/** Write an enum control's pick: numeric enums (fontSize, tabSize) store numbers; string
 *  enums (autoSave, terminalShell, …) keep the option text. Both Settings UIs write through
 *  this, so a pick stores the same shape whichever surface made it. */
export function applyEnumSetting(def: SettingDef, value: string): void {
	if (/^-?\d+$/.test(value)) updateSetting(def.key, Number(value) as never);
	else updateSetting(def.key, value as never);
}

/** Parsed Settings search query: VS Code's `@ext:<extensionId>` filter plus free-text terms. */
export interface ParsedSettingsQuery {
	extId: string | null;
	text: string;
}

/** Parse a Settings search string, extracting any `@ext:<id>` filter token (case-insensitive). */
export function parseSettingsQuery(raw: string): ParsedSettingsQuery {
	let extId: string | null = null;
	const text = raw
		.replace(/(?:^|\s)@ext:([^\s]+)/gi, (_match, id: string) => {
			extId = id.toLowerCase();
			return ' ';
		})
		.trim()
		.toLowerCase();
	return { extId, text };
}

/** Match an extension-declared setting against a parsed Settings query (`@ext:<id>` and/or text). */
export function matchesExtensionSetting(def: { extId: string; id: string; description: string }, parsed: ParsedSettingsQuery): boolean {
	if (parsed.extId !== null) {
		const idLower = def.extId.toLowerCase();
		if (idLower !== parsed.extId && !idLower.endsWith(`.${parsed.extId}`)) return false;
	}
	if (parsed.text !== '') {
		if (!`${def.extId} ${def.id} ${def.description}`.toLowerCase().includes(parsed.text)) return false;
	}
	return true;
}

/** Dispatched on document whenever a setting changes (`detail.key` is the one that changed). */
export const SETTINGS_EVENT = 'app:settings-changed';
/** Dispatched after the theme stylesheet finished loading - derived colors can be re-read. */
export const THEME_EVENT = 'app:theme-applied';

export interface ThemeDef {
	id: string;
	label: string;
	kind: 'vscode-dark' | 'vscode-light';
	/** The vscode-* class pair the theme's surfaces expect on html/body. */
	css: string;
	/** An extension theme's generated variables, applied as a `:root` overlay on top of the
	 *  base stylesheet of its `kind` (`contributes.themes`, module 12). */
	overlay?: Record<string, string>;
}

/** The theme the system's colour scheme picks for `auto` (dark first, VS Code's tie-break). */
function systemTheme(): ThemeDef {
	const dark = typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches;
	return themeById(dark ? 'dark-modern' : 'light-modern');
}

/** The public directory's URL prefix: `/` in the app, `./` in the remote build, whose pages
 *  live under the daemon's `/w/<inst>/v/<ver>/` (docs/ggs-remote-plan.md §9.1). */
const PUBLIC = import.meta.env.BASE_URL;

export const THEMES: ThemeDef[] = [
	{ id: 'auto', label: 'Auto (System)', kind: 'vscode-dark', css: PUBLIC + 'theme/dark-modern.css' },
	{ id: 'dark-modern', label: 'Dark Modern', kind: 'vscode-dark', css: PUBLIC + 'theme/dark-modern.css' },
	{ id: 'light-modern', label: 'Light Modern', kind: 'vscode-light', css: PUBLIC + 'theme/light-modern.css' },
	{ id: 'dark-plus', label: 'Default Dark+', kind: 'vscode-dark', css: PUBLIC + 'theme/dark-plus.css' },
	{ id: 'hc-black', label: 'Dark High Contrast', kind: 'vscode-dark', css: PUBLIC + 'theme/hc-black.css' },
	{ id: 'monokai', label: 'Monokai', kind: 'vscode-dark', css: PUBLIC + 'theme/monokai.css' },
	{ id: 'nord', label: 'Nord', kind: 'vscode-dark', css: PUBLIC + 'theme/nord.css' }
];

/* ---------- Extension themes (`contributes.themes`) ---------- */

/** VS Code theme JSON workbench colors → CSS variables (`editor.background` →
 *  `--vscode-editor-background`, dots become dashes), plus the `--syntax-*` buckets the
 *  editor and the Fast Viewer color from, mapped from `tokenColors` by the scope needles
 *  both share (fastView.ts's SCOPE_COLORS list, most-specific first). */
export function themeOverlayVars(theme: { colors: Record<string, string>; tokenColors: { scope: string | string[]; settings: { foreground?: string } }[] }): Record<string, string> {
	const vars: Record<string, string> = {};
	for (const [key, value] of Object.entries(theme.colors ?? {})) {
		if (typeof value === 'string' && value !== '') vars[`--vscode-${key.replace(/\./g, '-')}`] = value;
	}
	const buckets: [string, string][] = [
		['comment', '--syntax-comment'], ['string', '--syntax-string'], ['constant.numeric', '--syntax-number'],
		['entity.name.function', '--syntax-function'], ['support.function', '--syntax-function'],
		['entity.name.type', '--syntax-type'], ['support.class', '--syntax-type'], ['support.type', '--syntax-type'],
		['storage.type', '--syntax-keyword'], ['keyword', '--syntax-keyword'], ['storage', '--syntax-keyword'],
		['constant.language', '--syntax-keyword'], ['constant.character', '--syntax-char'],
		['variable.language', '--syntax-keyword'], ['variable.parameter', '--syntax-parameter'],
		['entity.other.attribute-name', '--syntax-parameter'], ['tag', '--syntax-keyword'], ['punctuation', '--syntax-punctuation']
	];
	for (const token of theme.tokenColors ?? []) {
		const color = token.settings?.foreground;
		if (!color) continue;
		const scopes = (Array.isArray(token.scope) ? token.scope : String(token.scope ?? '').split(',')).map((scope) => scope.trim());
		for (const scope of scopes) {
			for (const [needle, variable] of buckets) {
				if (scope.includes(needle) && !vars[variable]) vars[variable] = color;
			}
		}
	}
	return vars;
}

/** Replace the picker's extension-theme entries from the module-12 registry (the host calls
 *  this after every install / uninstall). An extension theme rides the base stylesheet of
 *  its `uiTheme` kind with its generated overlay on top. */
export function syncExtensionThemes(themes: { extId: string; label: string; kind: 'vscode-dark' | 'vscode-light'; colors: Record<string, string>; tokenColors: { scope: string | string[]; settings: { foreground?: string } }[] }[]): void {
	for (let at = THEMES.length - 1; at >= 0; at--) {
		if (THEMES[at]!.id.startsWith('ext-theme:')) THEMES.splice(at, 1);
	}
	const perExt = new Map<string, number>();
	for (const theme of themes) {
		// The index is per extension: a global one renumbers every later extension's themes
		// whenever any extension's set changes, and the user's stored id would silently fall
		// back to the default theme at the next apply.
		const index = perExt.get(theme.extId) ?? 0;
		perExt.set(theme.extId, index + 1);
		THEMES.push({
			id: `ext-theme:${theme.extId}:${index}`,
			label: theme.label,
			kind: theme.kind,
			css: theme.kind === 'vscode-light' ? PUBLIC + 'theme/light-modern.css' : PUBLIC + 'theme/dark-modern.css',
			overlay: themeOverlayVars(theme)
		});
	}
	// A selected theme that just went away falls back to the default at the next apply.
	applyTheme();
}

export function themeById(id: string = settings.theme): ThemeDef {
	if (id === 'auto') return systemTheme();
	// The fallback is the shipped default, not THEMES[0] - that is the `auto` placeholder.
	return THEMES.find((theme) => theme.id === id) ?? THEMES.find((theme) => theme.id === 'dark-modern')!;
}

function dispatch(name: string, detail?: unknown): void {
	// Bubbling: the listeners live on document (the minimap, the theme metrics) and on window
	// (the graph view host, the terminal) — a bubbling event reaches both from either target.
	document.dispatchEvent(new CustomEvent(name, { detail, bubbles: true }));
}

/** The theme id applied last (the resolved one — `auto` resolves to its system pick).
 *  THEME_EVENT rides the effective id's change, not only the stylesheet link's: a
 *  same-href switch (an extension overlay theme to its base builtin, an overlay swap)
 *  removes or rewrites variables the colour-reading consumers cached. */
let appliedThemeId: string | null = null;

/** Swap the theme stylesheet and the vscode-* classes on html/body. Fires THEME_EVENT once the
 *  new stylesheet has loaded, so anything that read computed colors can re-read them. */
export function applyTheme(id: string = settings.theme): void {
	const theme = themeById(id);
	if (id === 'auto') {
		// The pick is re-evaluated on every system switch (the listener below), so the
		// placeholder entry in the select never names a stylesheet itself.
		installSystemThemeListener();
	}
	const link = document.querySelector<HTMLLinkElement>('link#theme-css');
	for (const element of [document.documentElement, document.body]) {
		if (!element) continue;
		element.classList.remove('vscode-dark', 'vscode-light');
		element.classList.add(theme.kind);
		element.dataset['vscodeThemeKind'] = theme.kind;
		element.dataset['vscodeThemeName'] = theme.label;
	}
	// An extension theme's overlay: a `:root` style on top of the base stylesheet (the
	// generated variables from its workbench colors and tokenColors).
	const overlay = document.getElementById('ext-theme-overlay');
	if (theme.overlay && Object.keys(theme.overlay).length > 0) {
		const style = overlay ?? document.head.appendChild(el('style'));
		style.id = 'ext-theme-overlay';
		style.textContent = `:root{${Object.entries(theme.overlay).map(([name, value]) => `${name}:${value};`).join('')}}`;
	} else {
		overlay?.remove();
	}
	if (!link || link.getAttribute('href') === theme.css) {
		// Same base stylesheet: the overlay alone changed, or the effective theme did —
		// either way the color-reading consumers need their re-read pass, overlay or not.
		if (theme.overlay || appliedThemeId !== theme.id) dispatch(THEME_EVENT, theme.id);
		appliedThemeId = theme.id;
		return;
	}
	link.addEventListener('load', () => dispatch(THEME_EVENT, theme.id), { once: true });
	link.href = theme.css;
	appliedThemeId = theme.id;
}

/** Change one setting: store it, apply its side effects, and notify the workbench. */
export function updateSetting<K extends keyof AppSettings>(key: K, value: AppSettings[K]): void {
	// Deep compare: the File Associations row rebuilds its array on every toggle, and a
	// no-op re-registration at the OS level (a click that lands on a re-rendered row)
	// must not fire the backend command.
	if (JSON.stringify(settings[key]) === JSON.stringify(value)) return;
	settings[key] = value;
	save('appSettings', persisted());
	if (key === 'theme') applyTheme();
	if (key === 'locale') {
		setLocale(String(value));
		// The shell's own New Window label follows the display language: the taskbar jump
		// list re-renders in it (the recents themselves are language-free), and the OS
		// context menu / Finder Quick Action re-titles to match.
		syncJumpList();
		applyExplorerContextMenu(false);
	}
	if (key === 'fontSize') applyFontSize();
	if (key === 'density') applyDensity();
	if (key === 'fileAssociations') applyFileAssociations();
	if (key === 'explorerContextMenu') applyExplorerContextMenu(true);
	if (key === 'terminalShell') applyTerminalShell();
	persistSettingsFile();
	dispatch(SETTINGS_EVENT, key);
}

/** The Terminal Shell choice changed: the new choice must be on disk BEFORE the
 *  backend re-applies the bridged claude-code environment — the restart the refresh
 *  triggers re-reads `~/.ggs/settings.json` on its own thread to compute the spawn
 *  environment, and a refresh racing the write would respawn the backend under the
 *  OLD shell (the bug a PowerShell switch kept serving Git Bash, 2026-10-13). So the
 *  write is awaited first, then the refresh fires: the shell keys land as the setting
 *  says — Git Bash points `CLAUDE_CODE_GIT_BASH_PATH` at the found Git for Windows
 *  bash with the bundled copy standing in where none is installed, GGS Bash at the
 *  copy outright, and both turn Claude Code's PowerShell tool off; PowerShell turns
 *  that tool on — and the running backend restarts onto it, a backend in flight
 *  having applied its environment at its own start. New terminals pick the setting
 *  up on their own; they read it at creation. */
function applyTerminalShell(): void {
	if (remoteSession()) return;
	void settingsWrite(JSON.stringify(persisted(), null, '\t'))
		.catch(() => undefined)
		.then(() => providersShellRefresh())
		.catch(() => undefined);
}

/** Re-register the OS-level "open with" associations for the current selection. The
 *  backend reports per-platform; on Windows the result explains that Default Apps
 *  needs one confirmation (Win10/11 will not let an app set the default silently). */
function applyFileAssociations(): void {
	if (remoteSession()) return;
	void assocApply(settings.fileAssociations)
		.then((result) => notify('info', t(result.messageKey as 'assoc.applied.windows') + (result.detail ? ` (${result.detail})` : '')))
		.catch((error: unknown) => notify('error', t('assoc.failed') + String(error)));
}

/** Register or remove the Explorer's "Open with Git Graph Studio" right-click entry via
 *  `context_menu_apply`. The label is resolved here, so the menu shows the current display
 *  language; boot re-applies it quietly (a repaired verb after a move or an upgrade needs
 *  no toast), a Settings change notifies like the associations do. A `null` answer is the
 *  scripted backend's "write succeeded" - nothing to report, no toast. */
function applyExplorerContextMenu(notifyUser: boolean): void {
	if (remoteSession()) return;
	void contextMenuApply(settings.explorerContextMenu, t('contextmenu.title'))
		.then((result) => {
			const key = result?.messageKey;
			if (notifyUser && key) notify('info', t(key as 'contextmenu.applied.on'));
		})
		.catch((error: unknown) => {
			if (notifyUser) notify('error', t('contextmenu.failed') + String(error));
		});
}

/* ---------- The user-level settings.json (M3 3.9): the file wins on the next launch ---------- */

/** §5.5's device-scope keys (docs/remote-linkage-and-settings-plan.md): the display
 *  preferences each frontend owns on its own. A remote session seeds these from the PC's
 *  `settings.json` once — on its first run, before anything of its own is stored — and
 *  afterwards keeps its own picks, so a PC-side language or theme never re-clobbers this
 *  browser's choices on every reload (the bug behind "set Chinese, the menus stay
 *  English"). The desktop keeps reading its own file every launch. */
const DEVICE_SCOPED_KEYS = new Set<keyof AppSettings>([
	'theme', 'locale', 'fontSize', 'density', 'minimap', 'stickyScroll', 'showOutline',
	'bracketColors', 'wordWrap', 'mouseWheelScrollSensitivity', 'fastScrollSensitivity',
	'terminalRightClickBehavior', 'terminalFontSize', 'terminalScrollback', 'terminalCopyOnSelect'
]);

/** Apply `~/.ggs/settings.json` over the stored settings, if the file exists: a hand edit is
 *  the other direction of the "edited both ways" contract (picked up on the next launch,
 *  like VS Code's own reload semantics). */
export async function loadSettingsFile(): Promise<void> {
	try {
		const text = await settingsRead();
		if (!text) return;
		// The file is a store from an older release as much as localStorage is: the same
		// migration applies (a wheel sensitivity that was only ever a shipped default).
		const parsed = migrateStoredSettings(JSON.parse(text) as StoredSettings);
		// What this browser already picked for itself (R0): a remote session's device-scope
		// keys stand — the file seeded them on the first run, and every later read would
		// otherwise undo the device's own choices (a zh-cn pick reverted by an en PC file).
		const own = remoteSession() ? load<Partial<AppSettings>>('appSettings', {}) : {};
		for (const def of SETTING_DEFS) {
			if (parsed[def.key] === undefined) continue;
			// A device-scope key this browser has picked for itself is restored from its own
			// store — never re-clobbered by the PC's file (the seeded first run aside).
			if (DEVICE_SCOPED_KEYS.has(def.key)) {
				if (own[def.key] !== undefined) {
					(settings as unknown as Record<string, unknown>)[def.key] = own[def.key];
					continue;
				}
			}
			(settings as unknown as Record<string, unknown>)[def.key] = parsed[def.key];
		}
		save('appSettings', persisted());
	} catch {
		// No file, or one that does not parse: the stored settings stand.
	}
}

/** Write the current settings to the file (fire and forget - the form's direction). A
 *  remote session writes nothing: its settings are the device's own (R0) and stay in the
 *  session's scoped storage — `settings_write` is refused at the gate besides. */
export function persistSettingsFile(): void {
	if (remoteSession()) return;
	void settingsWrite(JSON.stringify(persisted(), null, '\t')).catch(() => undefined);
}

/** The code editors' font size travels on a CSS variable, so a change is live everywhere. */
export function applyFontSize(size: number = settings.fontSize): void {
	document.documentElement.style.setProperty('--editor-font-size', `${size}px`);
}

/** The workbench density travels as the row/tab/bar height variables (M7 7.3): every strip
 *  that hardcoded its height reads one of these, so one setting re-packs the whole shell. */
export function applyDensity(density: WorkbenchDensity = settings.density): void {
	const values = density === 'compact'
		? { row: '20px', tab: '30px', status: '20px', activity: '44px', panelTab: '26px' }
		: { row: '22px', tab: '35px', status: '22px', activity: '48px', panelTab: '30px' };
	const root = document.documentElement.style;
	root.setProperty('--row-height', values.row);
	root.setProperty('--tab-height', values.tab);
	root.setProperty('--status-height', values.status);
	root.setProperty('--activity-size', values.activity);
	root.setProperty('--panel-tab-height', values.panelTab);
}

/** `prefers-color-scheme` listener for the `auto` theme: a system switch re-applies while the
 *  setting says auto. Installed at most once, and only when auto is in play at all. */
let systemThemeListenerInstalled = false;
function installSystemThemeListener(): void {
	if (systemThemeListenerInstalled || typeof matchMedia !== 'function') return;
	systemThemeListenerInstalled = true;
	matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
		if (settings.theme === 'auto') applyTheme('auto');
	});
}

/** Boot-time initialisation: the persisted theme and locale take effect before the shell. */
export function initSettings(): void {
	setLocale(settings.locale);
	applyTheme();
	applyFontSize();
	applyDensity();
	// The Explorer context-menu verb is re-registered on every boot (quietly): it is
	// idempotent, and this keeps it naming the executable's current path after a move or
	// an upgrade - and withdrawn when the setting was turned off.
	applyExplorerContextMenu(false);
}
