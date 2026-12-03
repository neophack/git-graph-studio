// Git Graph Studio's workbench: the title bar (menus, command center, window controls), the
// activity bar, the side bar views (Explorer, Source Control), the editor group, the panel
// (terminal, output) and the status bar, wired together through the command registry - and
// the folder lifecycle (open / reopen last / close) that feeds them all.

import { Channel } from '../platform/ipc/core';
import { bootReady, bootStage } from '../platform/ipc/app';
import { encodings, listFiles, readFile, type WatcherReport } from '../platform/ipc/fs';
import { workspaceSymbols } from '../platform/ipc/search';
import { analysisClearCache } from '../platform/ipc/analysis';
import { symbolLookup, symbolMemberLookup, symbolScopeLookup, symbolsRebuild, type SymbolIndexEvent } from '../platform/ipc/symbols';
import { viewerClose, viewerOpen } from '../platform/ipc/viewer';
import { open as openDialog } from '@tauri-apps/plugin-dialog';

import { AnalysisView } from '../features/analysis';
import { commandForBinding, commands, effectiveBinding, setKeybindingResolver, UNSHIFTED_GLYPHS } from '../platform/commands';
import { registerDecorationType } from '../features/editor';
import { setExtensionCompletionProvider } from '../features/editor';
import { setExtensionDefinitionOpener, setExtensionDefinitionProvider, setExtensionHoverProvider } from '../features/editor';
import { languageIdFor } from '../features/extensions';
import { EditorArea } from '../features/editor';
import { ENCODING_LABELS } from '../features/editor';
import type { EditorPlacement } from '../features/editor/types';
import { Explorer } from '../features/explorer';
import { ExtensionHost, extTitle, type ExtInfo, type PageDiffRequest } from '../features/extensions';
import { ExtensionsPanel } from '../features/extensions';
import { clearBookmarks, listBookmarks, toggleBookmark } from '../features/editor';
import { loadUserKeybindings, renderKeybindingsEditor, userKeybindingFor } from '../platform/keybindings';
import { Panel } from './panel';
import type { SandboxView } from '../features/sandbox';
import { SearchView, SymbolWindowView } from '../features/search';
import { SourceControlView } from '../features/scm';
import { t } from '../platform/i18n';
import { hook } from '../platform/hooks';
import { SETTINGS_EVENT, settings, THEME_EVENT, updateSetting } from '../platform/settings';
import * as state from '../platform/state';
import { StatusBar } from './statusbar';
import { TitleBar } from './titlebar';
import { basename, busy, el, icon, notify, quickInput, quickPick, relativeTo, type QuickPickItem, type QuickPickSource } from '../platform/ui/index';
import { FilePickSource, pickedFilePosition, scoreSequence } from '../features/quickOpen';
import { ExtensionTreeView } from '../features/extensions';
import { extFileDataUrl } from '../platform/extAssets';
import { imageMime, mediaMime } from '../platform/markdown';
import { isCanLog, isDumpFile, isElfImage } from '../platform/fileIcons';
import { isCommentOrStringAt } from '../platform/highlight';

import type { MenuDefinition } from './titlebar';

export type ViewId = 'explorer' | 'search' | 'scm' | 'extensions' | 'analysis' | 'symbolWindow' | 'sandbox';

/** One debounced burst of external file changes, as the backend watcher reports it. */
export interface FsChange {
	/** The watched folder the batch came from (a batch from a just-closed folder is stale). */
	root: string;
	/** Changed working-tree paths, repo-relative with forward slashes. */
	paths: string[];
	/** More changed than `paths` lists. */
	truncated: boolean;
	/** Something under `.git/` changed. */
	gitChanged: boolean;
	/** The git index was rewritten though no working-tree path moved — a stash apply's
	 *  completing write, `stash push --staged`, a terminal `git add`/`git reset`. Older
	 *  backends never set it; the batch's shape (no paths) routes it either way. */
	gitIndexChanged?: boolean;
}

/** The backend watcher's event (main.rs `FS_CHANGED_EVENT`). */
export const FS_CHANGED_EVENT = 'studio://fs-changed';

/** The Finder "Open With" handoff's event (lib.rs `handle_opened`): folders and files macOS
 * asked the running app to open — the bundle's folder declaration and the file
 * associations. Only a booted workbench receives it; a handoff that wins the boot race
 * seeds the launch context instead and never crosses here. */
export const OPEN_PATHS_EVENT = 'studio://open-paths';

/** What [`OPEN_PATHS_EVENT`] carries. */
export interface OpenedPaths { folders: string[]; files: string[] }

/** The symbol index's progress event (cmd_symbols `SYMBOL_INDEX_EVENT`): what the status
 *  bar's "Indexing symbols n/m" item follows. */
export type { SymbolIndexEvent, SymbolIndexStatus } from '../platform/ipc/symbols';

/** How long after a refresh a git-only change batch is taken for that refresh's own echo. */
export const REFRESH_ECHO_MS = 1500;

/** The watcher dot's retry backoff for a starting report nothing answers (the install
 *  that never landed): 1 s, 2 s, 4 s, 8 s, 16 s — five tries, then the state stands as
 *  the backend reports it. Each try re-queries, so a landed install's push or answer
 *  stops the ladder long before the cap. */
export const WATCHER_RETRY_BASE_MS = 1000;
export const WATCHER_RETRY_LIMIT = 5;


/** Where the Workbench mounts its parts (docs/remote-client-plan.md §3.1): the desktop
 *  frame's own ids by default; the remote shell passes its own containers so the same
 *  services and widgets can live in its layouts without a desktop frame around them. */
export interface WorkbenchMounts {
	titlebar: HTMLElement;
	activitybar: HTMLElement;
	sidebar: HTMLElement;
	sidebarSash: HTMLElement;
	editorGroup: HTMLElement;
	panelSash: HTMLElement;
	panel: HTMLElement;
	statusbar: HTMLElement;
}

/** The desktop frame's mount points — the ids index.html (and remote.html's interim
 *  skeleton) carry. */
/** An editor tab's input as the extensions' `window.tabGroups` reports it: a file, a diff's
 *  two files (a repository-relative side joined to its repository), or an extension's
 *  webview panel; every other tab kind has no VS Code input shape and reports none. */
function tabApiInput(input: ReturnType<EditorArea['tabSummary']>[number]['tabs'][number]['input']): { kind: 'file'; path: string } | { kind: 'diff'; original: string; modified: string } | { kind: 'webview'; extId: string } | null {
	switch (input.kind) {
		case 'file':
			return { kind: 'file', path: input.path };
		case 'diff': {
			const sidePath = (side: { path: string; local?: boolean }) => (side.local === true || !input.repo ? side.path : `${input.repo.replace(/[\\/]+$/, '')}/${side.path}`);
			return { kind: 'diff', original: sidePath(input.left), modified: sidePath(input.right) };
		}
		case 'extpage':
			return input.pageId === 'webview' ? { kind: 'webview', extId: input.extId } : null;
		default:
			return null;
	}
}

function desktopMounts(): WorkbenchMounts {
	return {
		titlebar: document.getElementById('titlebar')!,
		activitybar: document.getElementById('activitybar')!,
		sidebar: document.getElementById('sidebar')!,
		sidebarSash: document.getElementById('sidebarSash')!,
		editorGroup: document.getElementById('editorGroup')!,
		panelSash: document.getElementById('panelSash')!,
		panel: document.getElementById('panel')!,
		statusbar: document.getElementById('statusbar')!
	};
}

/** A webview view's home (layout.ts's `applyExtensionViews` fills `extWebviewViewHomes`
 *  with them): its side bar section, and the pane that hosts the page. The pane is the
 *  page's home in both of the view's places — in the section, or moved into the editor tab
 *  hosting the page ("Open in New Tab", `extWebviewViewTabs`) — so whatever the host built
 *  around the page stays with it. `dispose` releases the live mount (null while the tab
 *  hosts the page); `moved` is the note standing in the section meanwhile. */
export interface WebviewViewHome {
	extId: string;
	/** The view's manifest name — the tab's label until a runtime title lands. */
	name: string;
	section: HTMLElement;
	pane: HTMLElement;
	dispose: (() => void) | null;
	moved: HTMLElement | null;
}

export class Workbench {
	public openFolders(): string[] {
		return this.explorer.roots();
	}

	static extPageSerial = 0;

	readonly extPageTabs = new Map<string, string>();

	readonly activityBar: HTMLElement;

	readonly sidebar: HTMLElement;

	readonly sidebarSash: HTMLElement;

	readonly editorPart: HTMLElement;

	readonly panelElement: HTMLElement;

	readonly panelSash: HTMLElement;

	readonly views: Record<ViewId, HTMLElement> = { explorer: el('div', 'view'), search: el('div', 'view'), scm: el('div', 'view'), extensions: el('div', 'view'), analysis: el('div', 'view'), symbolWindow: el('div', 'view'), sandbox: el('div', 'view') };

	readonly activityItems: Record<string, HTMLElement> = {};

	activitySpacer: HTMLElement | null = null;

	readonly extContainers = new Map<string, { element: HTMLElement; viewIds: string[] }>();

	extViewsShown = '';

	readonly extTreeViews = new Map<string, ExtensionTreeView>();

	readonly extBuiltinSections: HTMLElement[] = [];

	readonly extWebviewViewDisposers: (() => void)[] = [];

	/** The side bar sections hosting webview views, by view id — each view's page lives in
	 *  its section, or in the editor tab `extWebviewViewTabs` names. */
	readonly extWebviewViewHomes = new Map<string, WebviewViewHome>();

	/** The webview views opened in an editor tab ("Open in New Tab", the title-bar button
	 *  every webview view carries): the tab hosting each. A view has ONE page — VS Code's
	 *  view moved to the editor area, never a second instance: while the tab stands it hosts
	 *  the page, the section says where the page went, and closing the tab moves it back. */
	readonly extWebviewViewTabs = new Map<string, string>();

	/** Their title-bar buttons, by view id: "Open in New Tab" while the view sits in its
	 *  section, "Move to Side Bar" while the tab hosts it. */
	readonly extWebviewViewTabButtons = new Map<string, HTMLButtonElement>();

	readonly titleBar: TitleBar;

	readonly explorer: Explorer;

	readonly search: SearchView;

	readonly scm: SourceControlView;

	readonly extensions: ExtensionsPanel;

	readonly analysis: AnalysisView;

	readonly symbolWindow: SymbolWindowView;

	sandboxView: SandboxView | null = null;

	sandboxViewPromise: Promise<SandboxView> | null = null;

	readonly extensionHost: ExtensionHost;

	readonly editors: EditorArea;

	readonly panel: Panel;

	readonly statusBar: StatusBar;

	repoPath: string | null = null;

	isRepo = false;

	/** The open repository's current HEAD commit hash (full 40-char oid), kept in sync
	 *  with Source Control's `repo_head` so a Git diff whose right side is HEAD can be
	 *  recognised as latest code for the symbol/relation/reference/definition windows. */
	headHash: string | null = null;

	singleFile: string | null = null;

	folderShownStamped = false;

	repoPaths: string[] = [];

	workspaceFile: string | null = null;

	activeView: string = state.layout.activeView;

	refreshTimer: number | null = null;

	/** The watcher dot's retry (lifecycle's noteWatcherStatus): the backoff timer while a
	 *  starting report has no install answering it, and how many attempts have gone out. */
	watcherRetryTimer: number | null = null;

	watcherRetryAttempts: number = 0;

	constructor(mounts: Partial<WorkbenchMounts> = {}) {
		const host: WorkbenchMounts = { ...desktopMounts(), ...mounts };
		this.activityBar = host.activitybar;
		this.sidebar = host.sidebar;
		this.sidebarSash = host.sidebarSash;
		this.editorPart = host.editorGroup.parentElement ?? document.getElementById('editorPart')!;
		this.panelElement = host.panel;
		this.panelSash = host.panelSash;
		for (const view of Object.values(this.views)) {
			view.style.display = 'none';
			view.style.flex = '1';
			view.style.minHeight = '0';
			view.style.flexDirection = 'column';
			this.sidebar.appendChild(view);
		}
		this.titleBar = new TitleBar(host.titlebar);
		this.explorer = new Explorer(this.views.explorer);
		this.search = new SearchView(this.views.search);
		this.scm = new SourceControlView(this.views.scm, commands);
		this.analysis = new AnalysisView(this.views.analysis);
		this.symbolWindow = new SymbolWindowView(this.views.symbolWindow);
		this.extensionHost = new ExtensionHost();
		// The SCM view's contributed entries (the graph button and the Gerrit actions) run
		// through the host like the palette's — with their menu arguments (the repository a
		// title button stands for, the right-clicked file a history filter names).
		this.scm.onExtensionCommand = (command, args) => void this.extensionHost.executeCommand(command, args ?? []);
				
		this.extensionHost.onContributionsApplied = () => {
			// Late (installed-at-runtime) contributions: the SCM title bar had already rendered
			// its manifest-declared buttons, so it renders again to pick them up. The context
			// menus build lazily at open time and the palette reads the registry on open.
			void this.scm.refresh();
		};
		// A theme switch re-reaches every open extension page (each re-reads its stylesheet).
		document.addEventListener(THEME_EVENT, this.onThemeChangedBound);
		this.extensions = new ExtensionsPanel(this.views.extensions, this.extensionHost);
		// A row's click opens the extension's detail page (VS Code's extension editor) in an
		// editor tab — the panel owns the page's content, the workbench owns the tab.
		this.extensions.onOpenDetail = (ext) => this.openExtensionDetail(ext);
		this.editors = new EditorArea(host.editorGroup);
		this.panel = new Panel(this.panelElement);
		this.statusBar = new StatusBar(host.statusbar);
		// The extension host's webview panels (`window.createWebviewPanel`) ride the same
		// editor-tab path the extension pages do; the status bar and Output view host its items
		// and channels. All wired here: the host owns the data, the views own the DOM.
		this.extensionHost.onOpenWebview = (panelId, title, extId, placement, focus) => this.openWebviewPanel(panelId, title, extId, placement, focus);
		this.extensionHost.onCloseWebviewTab = (tabId) => this.editors.closeById(tabId);
		this.extensionHost.onRevealWebviewTab = (tabId, placement, preserveFocus) => {
			// `panel.reveal(viewColumn?, preserveFocus?)`: preserveFocus reveals the tab
			// without stealing the current editor's focus — it activates in its group
			// alone. A living tab reveals in place (the editor area cannot move an open
			// tab between groups; the placement governs the host's re-open path instead).
			if (preserveFocus !== true) return this.editors.revealById(tabId);
			const group = this.editors.groups().find((candidate) => candidate.hasEditor(tabId));
			if (!group) return false;
			group.activateById(tabId);
			return true;
		};
		// `window.tabGroups`: the frames read the editor area's strips and close tabs by id.
		this.extensionHost.tabGroupsSource = () => this.editors.tabSummary().map((group) => ({
			...group,
			tabs: group.tabs.map((tab) => ({ id: tab.id, label: tab.label, dirty: tab.dirty, input: tabApiInput(tab.input) }))
		}));
		this.extensionHost.onCloseTab = (tabId) => this.editors.closeById(tabId);
		this.extensionHost.onRenameWebviewTab = (tabId, title) => this.editors.renameById(tabId, title);
		// A webview view's runtime title lands on its editor tab while the tab hosts the view
		// ("Open in New Tab"); in its section the header shows it, and the tab is gone.
		this.extensionHost.onRenameWebviewViewTab = (viewId, title) => {
			const tabId = this.extWebviewViewTabs.get(viewId);
			if (tabId !== undefined) this.editors.renameById(tabId, title);
		};
		this.extensionHost.onStatusBarItems = (items) => this.statusBar.setExtensionItems(items);
		this.statusBar.onExtensionCommand = (command, args) => void this.extensionHost.executeCommand(command, args ?? []);
		this.extensionHost.onOutputChannels = (channels) => this.panel.output.setExtensionChannels(channels);
		this.extensionHost.onOutputAppend = (extId, name, line) => this.panel.output.appendLine(name, line);
		this.extensionHost.onOutputClearChannel = (_extId, name) => this.panel.output.clearChannel(name);
		this.extensionHost.onOutputReveal = (_extId, name) => {
			this.panel.show('output');
			this.panel.output.showChannel(name);
		};
		// The extension-contributed sidebar surface: containers / views rebuild on every
		// install / uninstall, and a view's `onDidChangeTreeData` re-fetches just that tree.
		this.extensionHost.onViewsChanged = () => this.applyExtensionViews();
		this.extensionHost.onContextChanged = () => {
			if (this.visibleExtensionViews() !== this.extViewsShown) this.applyExtensionViews();
		};
		this.extensionHost.onTreeRefresh = (viewId) => this.extTreeViews.get(viewId)?.refresh();
		// The editor-facing vscode API: text edits land in an open CodeMirror editor, opens
		// go through the editor area, and the host pushes active-editor and save events.
		this.extensionHost.onApplyEdits = (path, edits) => this.editors.applyTextEdits(path, edits);
		// GGS-patch: extension decorations (editorDecorations.ts) — types register their
		// render options, setDecorations routes per document (null = the active editor).
		this.extensionHost.onDecorateType = (key, options) => registerDecorationType(key, options);
		this.extensionHost.onSetDecorations = (path, key, ranges) => this.editors.setExtensionDecorations(path, key, ranges);
		// GGS-patch: the extensions' completion providers feed the editor's completion UI
		// through the module bridge (see editorCompletions.ts).
		setExtensionCompletionProvider((path, languageId, text, line, character, triggerCharacter) => this.extensionHost.extensionCompletions(path, languageId, text, line, character, triggerCharacter));
		// GGS-patch: the extensions' hover and definition providers feed the editor's
		// hover tooltip and Go-to-Definition through the module bridge (editorHovers.ts).
		setExtensionHoverProvider((path, languageId, text, line, character) => this.extensionHost.extensionHover(path, languageId, text, line, character));
		setExtensionDefinitionProvider((path, languageId, text, line, character) => this.extensionHost.extensionDefinition(path, languageId, text, line, character));
		setExtensionDefinitionOpener({
			open: (path, line, character) => {
				// The same convention the frame host's onOpenFile uses (line 222): the
				// providers' VS Code 0-based position passes through as the tab's anchor.
				void this.editors.openFile(path, line !== undefined ? { line, column: character } : undefined);
			}
		});
		this.editors.onOpenCustomEditor = (viewType, path) => this.extensionHost.openCustomEditor(viewType, { scheme: 'file', path, fsPath: path, query: '', fragment: '' });
		this.extensionHost.onOpenFile = (path, line, column, placement, extId, forceDefault) => {
			const claudeId = this.extensionHost.claudeExtId();
			if (claudeId !== null && extId === claudeId && !forceDefault && !this.shouldOpenInEditorDirectly(path)) {
				this.previewExtensionFileInDefinition(path, line);
				return;
			}
			void this.editors.openFile(path, { ...(line !== undefined ? { line, column } : {}), ...(forceDefault ? { forceDefault: true } : {}) }, placement);
		};
		this.extensionHost.activeText = () => this.editors.activeText();
		// `openTextDocument` reads an open editor's buffer, `TextDocument.save()` saves it,
		// and edits / closes reach the extensions as document events.
		this.extensionHost.documentText = (path) => this.editors.documentText(path);
		this.extensionHost.onSaveFile = (path) => this.editors.saveFile(path);
		this.editors.onDocumentEdited = (path, text) => this.extensionHost.noteDocumentChanged(path, text);
		this.editors.onDocumentClosed = (path) => this.extensionHost.noteDocumentClosed(path);
		this.extensionHost.onTreeMeta = (viewId, meta) => this.extTreeViews.get(viewId)?.setMeta(meta);
		// The page services a self-contained extension page acts through (the graph view's bridge
		// opens diffs and revisions, shows the SCM view, runs the terminal, and nudges the
		// workbench after its own writes — the delegate the graph page acts through).
		this.extensionHost.onOpenDiff = (diff: PageDiffRequest, placement) => void this.editors.openDiff({ kind: 'diff', ...diff }, placement);
		// The tab's id keys the DOCUMENT, not its label: the chat's read-only outputs and code
		// blocks are provider documents whose paths differ while their titles (basenames)
		// collide — an id keyed on the title would reveal the first tab for the second
		// document, showing the wrong content.
		this.extensionHost.onOpenContent = (title, path, text, placement) => void this.editors.openContent({ kind: 'content', id: `ext-content:${path || title}`, title, path, text }, placement);
		this.extensionHost.onOpenFileAtRevision = (revision, path, title, repo) => void this.editors.openRevision(revision, path, title, repo);
		this.extensionHost.onShowView = (id) => this.showView(id as never);
		this.extensionHost.onRevealInExplorer = (path) => {
			this.showView('explorer');
			void this.explorer.reveal(path);
		};
		this.extensionHost.onOpenFolder = (path) => void this.openFolder(path);
		this.extensionHost.onRevealTerminal = () => this.panel.show('terminal');
		this.extensionHost.onRunInTerminal = (command, pressEnter) => void this.panel.runInTerminal(command, pressEnter !== false);
		this.extensionHost.onCreateTerminal = (options) => this.panel.createExtensionTerminal(options);
		this.extensionHost.onWriteTerminal = (id, text, pressEnter) => this.panel.writeToTerminal(id, text, pressEnter);
		this.extensionHost.onKillTerminal = (id) => this.panel.killTerminal(id);
		this.panel.terminal.provideEnv = () => this.extensionHost.terminalEnvMutators();
		this.extensionHost.onRepoChanged = () => this.scheduleRefresh(0);
		this.extensionHost.onForwardKey = (key) => document.dispatchEvent(new KeyboardEvent('keydown', key));

		// The user's keybindings (~/.ggs/keybindings.json) override the registry's defaults
		// everywhere a binding is matched or shown (M3 3.10). The resolver answers the USER
		// rule only (undefined when none) — its contract makes "user" distinct from
		// "default", which is what lets a user rule beat another command's default key.
		setKeybindingResolver((id) => userKeybindingFor(id));
		void loadUserKeybindings();
		this.registerCommands();
		this.buildActivityBar();
		this.titleBar.setMenus(this.menus());
		// A language switch relabels the menus (and the settings dialog relabels itself); the Git
		// Graph view reloads so its "auto" interface language follows the new workbench locale.
		document.addEventListener(SETTINGS_EVENT, this.onSettingsChangedBound);
		// The platform class the styles key on (M7 7.1): macOS draws its own traffic lights
		// over the title bar and needs the left padding for them; its window buttons are
		// ours to hide. Linux and Windows keep the custom-drawn controls.
		if (/Mac/i.test(navigator.userAgent)) document.body.classList.add('mac');
		this.wire();
		this.applyLayout();
		// Cross-frontend operation sync (module 19, §22.7): once booted, every file this
		// workbench opens, closes or switches to — and every view it shows — crosses to the
		// other frontends of this instance (a phone running its own phone workbench while the
		// PC keeps the desktop UI) as one tiny message, and theirs land here. Silent until
		// boot() is through: the boot's own wiring is housekeeping, not a user operation.
		this.workbenchSync = hook('workbenchSync')(this);
		// The shell is up: remove any remote-page HTML splash and dismiss the native
		// startup splash overlay immediately. Do NOT gate `bootReady()` on
		// `requestAnimationFrame`: the main window starts hidden (`visible: false`)
		// while the native splash is up, and WKWebView / Chromium suspend rAF on
		// hidden/occluded windows, which stalled startup until the 10 s watchdog.
		document.getElementById('boot-splash')?.remove();
		if (commands.activeProfile() !== 'remote') {
			void bootReady().catch(() => undefined);
		}
		// The title bar and menus are on screen: boot timing's last stamp.
		void bootStage('title bar + menus', performance.now()).catch(() => undefined);
	}

	get currentRepo(): string | null {
		return this.repoPath;
	}

	declare registerCommands: () => void ;

	declare menus: () => MenuDefinition[];

	async quickOpen(initial: string): Promise<void> {
		const chosen = await quickInput({
			value: initial,
			placeholder: t('quickopen.placeholder'),
			items: quickOpenItems(this.fileSource(), () => this.editors.lineInfo(), this.symbolSources(), () => this.recentPickPaths())
		});
		if (!chosen) return;
		if (chosen.startsWith('command:')) await commands.execute(chosen.slice('command:'.length));
		else if (chosen.startsWith('mode:')) {
			// The "?" help mode's rows: picking one switches the picker to that prefix, the
			// way VS Code's quick access help does.
			const target = chosen.slice('mode:'.length);
			await this.quickOpen(target === 'files' ? '' : target);
		} else if (chosen.startsWith('line:')) {
			const [line, column] = chosen.slice('line:'.length).split(':').map(Number);
			this.editors.gotoLine(line!, column || 1);
		} else if (chosen.startsWith('sym:')) {
			// Quick Open's "#" mode: a workspace symbol, its path relative to its own root.
			const [path, line] = chosen.slice('sym:'.length).split('\u0000');
			const picked = path!;
			await this.editors.openFile(/^([a-zA-Z]:[\\/]|\\|\/)/.test(picked) || !this.repoPath ? picked : joinRepo(this.repoPath, picked), { line: Number(line) + 1 });
		} else if (chosen.startsWith('file:') && this.repoPath) {
			// Multi-root Quick Open hands out absolute paths; a plain folder's are repo-relative.
			// A query that carried a `:line[:column]` suffix folds the position into the value:
			// the pick opens the file exactly like the goto-line mode's jump would.
			const { path: picked, line, column } = pickedFilePosition(chosen);
			await this.editors.openFile(/^([a-zA-Z]:[\\/]|\\|\/)/.test(picked) || !this.repoPath ? picked : joinRepo(this.repoPath, picked), line !== null ? { line, column: column ?? 1 } : {});
		}
	}

	filePicks: FilePickSource | null = null;

	/** The recently opened files, most recent first — the picker's empty-query section
	 *  (VS Code's anythingQuickAccess opening rows) and the Explorer's deferred reveal
	 *  (`pendingReveal`) are its only readers. */
	recentFiles: string[] = [];
	/** A file that became the active editor while the Explorer was elsewhere: the reveal it
	 *  is owed runs when the view returns (explorer.autoReveal). */
	pendingReveal: string | null = null;

	/** VS Code's Ctrl+P opening section: the file joins the front of the recents, each file
	 *  once, the oldest dropped past nine. */
	noteRecentFile(path: string): void {
		if (!path) return;
		this.recentFiles = [path, ...this.recentFiles.filter((p) => p !== path)].slice(0, QUICK_RECENTS);
	}

	/** The recents spelled the way the picker's walked rows spell their files: a plain
	 *  folder's are repo-relative (the dispatch absolutises them), a multi-root's stay
	 *  absolute — and a file outside the roots keeps its absolute path either way. */
	recentPickPaths(): string[] {
		const single = this.repoPaths.length <= 1 ? this.repoPath : null;
		const seen = new Set<string>();
		const paths: string[] = [];
		for (const path of this.recentFiles) {
			const spelled = single ? relativeTo(single, path) : path;
			if (seen.has(spelled)) continue;
			seen.add(spelled);
			paths.push(spelled);
		}
		return paths;
	}

	fileSource(): FilePickSource {
		if (!this.filePicks) {
			// Both single-root and multi-root workspaces score in Rust (`fuzzy_files` in
			// cmd_fuzzy.rs) so the walked file trees never occupy hundreds of MB in the
			// webview JS heap. The TS list loader remains only as the offline/test fallback.
			const multiRoot = this.repoPaths.length > 1;
			this.filePicks = new FilePickSource(async () => {
				if (multiRoot) {
					const lists = await Promise.all(this.repoPaths.map((root) => listFiles(root).catch(() => [] as string[])));
					return lists.flatMap((files, index) => files.map((file) => joinRepo(this.repoPaths[index]!, file)));
				}
				return listFiles().catch(() => [] as string[]);
			}, { backend: true });
		}
		this.filePicks.prefetch();
		return this.filePicks;
	}

	fileSymbolsCache: { path: string; at: number; symbols: { name: string; kind: string; line: number }[] } | null = null;

	workspaceSymbolsCache: { at: number; symbols: { name: string; kind: string; path: string; line: number }[] } | null = null;

	headHashFor(repo?: string): string | null {
		const norm = (p: string) => p.replaceAll('\\', '/').replace(/\/+$/, '').toLowerCase();
		if (repo && this.repoPath && norm(repo) !== norm(this.repoPath)) {
			const target = norm(repo);
			const sub = this.scm.subRepos.find((s) => norm(s.repoPath) === target);
			return sub?.hash || null;
		}
		return this.headHash;
	}

	/** The file path the Symbol/Relation/Reference/Definition/Context windows follow for
	 *  an editor input: plain files always, Git diffs only when the right side is the
	 *  latest code (`*`, `:index`, `HEAD`, or the current HEAD commit hash), and never
	 *  for local file-to-file compares or historical commits. */
	symbolFilePathForInput(input: import('../features/editor/inputs').EditorInput | null): string | null {
		if (!input) return null;
		if (input.kind === 'file') return input.path;
		if (input.kind === 'diff') return resolveLatestGitDiffPath(input, this.repoPath, this.headHashFor(input.repo));
		return null;
	}

	symbolSources() {
		return {
			fileSymbols: async () => {
				const path = this.symbolFilePathForInput(this.editors.activeInput);
				if (!path) return [];
				if (this.fileSymbolsCache && this.fileSymbolsCache.path === path && Date.now() - this.fileSymbolsCache.at < 5000) {
					return this.fileSymbolsCache.symbols;
				}
				let symbols: { name: string; kind: string; line: number }[] = [];
				try {
					const info = await viewerOpen(path);
					symbols = info.symbols ?? [];
					await viewerClose(info.docId).catch(() => undefined);
				} catch {
					symbols = [];
				}
				this.fileSymbolsCache = { path, at: Date.now(), symbols };
				return symbols;
			},
			workspaceSymbols: async (query = '') => {
				// Query Rust's persistent symbol index on demand (top 60 per root) instead of
				// pulling 10,000 symbols per root into the webview JS heap and filtering in JS.
				const trimmed = query.trim();
				if (trimmed === '' && this.workspaceSymbolsCache && Date.now() - this.workspaceSymbolsCache.at < 30000) {
					return this.workspaceSymbolsCache.symbols;
				}
				let symbols: { name: string; kind: string; path: string; line: number }[] = [];
				try {
					const roots = this.repoPaths.length > 1 ? this.repoPaths : [null];
					const perRoot = await Promise.all(roots.map((root) => workspaceSymbols(trimmed, 60, root)));
					symbols = perRoot.flatMap((list, index) => (list ?? []).map((symbol) => ({ ...symbol, path: roots[index] ? joinRepo(roots[index]!, symbol.path) : symbol.path })));
				} catch {
					symbols = [];
				}
				if (trimmed === '') this.workspaceSymbolsCache = { at: Date.now(), symbols };
				return symbols;
			}
		};
	}

	async rebuildSymbolIndex(): Promise<void> {
		busy(true);
		try {
			const onEvent = new Channel<SymbolIndexEvent>();
			onEvent.onmessage = (event) => {
				if (event.kind === 'progress') this.statusBar.setSymbols({ state: 'building', done: event.done, total: event.total, files: 0, symbols: 0 });
			};
			// The rebuild's resolved status is the answer — take it over the last progress
			// event: the channel's events carry done/total only, so leaving the item at
			// its last "building N/N" stranded the counter until some later event happened
			// to repaint it.
			const status = await symbolsRebuild(onEvent);
			if (status) this.statusBar.setSymbols(status);
			notify('info', t('symbols.rebuildDone'));
		} catch (error) {
			notify('error', String(error));
		} finally {
			busy(false);
		}
	}

	async clearAnalysisCache(): Promise<void> {
		busy(true);
		try {
			const status = await analysisClearCache();
			if (status) this.analysis.noteStatus(status);
			this.statusBar.setSymbols({ state: 'empty', done: 0, total: 0, files: 0, symbols: 0 });
			notify('info', t('analysis.clearCacheDone'));
		} catch (error) {
			notify('error', String(error));
		} finally {
			busy(false);
		}
	}

	scmChangeCount = 0;

	setScmBadge(count: number): void {
		this.scmChangeCount = count;
		const item = this.activityItems['scm'];
		if (!item) return;
		item.querySelector('.badge')?.remove();
		if (count > 0) item.appendChild(el('span', 'badge', [count > 999 ? '999+' : String(count)]));
	}

	declare buildActivityBar: () => void ;

	declare applyLayout: () => void ;

	declare installSash: (sash: HTMLElement, axis: 'horizontal' | 'vertical', onMove: (delta: number, start: number) => void, startValue: () => number) => void ;

	declare isExtensionView: (view: string) => boolean ;

	declare showView: (view: ViewId | string, focus?: boolean) => void;

	/** The extension views of the side bar view that shows — its container's view ids, as
	 *  `showView` finds them. `syncExtViewVisibility` reads them and leaves out the ones an
	 *  editor tab hosts: their showing is the tab's own. */
	sideBarExtViews: string[] = [];

	lastVisibleExtViews: string[] = [];

	/** Which extension views are on screen, and the notes their change sends the host —
	 *  VS Code's `view.visible` (`syncExtViewVisibility`). `again` names views whose notes
	 *  are re-sent although their showing state did not change: a rebuilt section is a new
	 *  mount whose provider must resolve again, as a view moved into or out of its tab is. */
	declare syncExtViewVisibility: (again?: ReadonlySet<string>) => void ;

	/** The title-bar button moving a webview view between its side bar section and an
	 *  editor tab (layout.ts), and the face it wears for the view's current home. */
	declare webviewViewTabButton: (viewId: string) => HTMLButtonElement ;

	declare setWebviewViewTabButton: (viewId: string) => HTMLButtonElement | null ;

	/** A webview view's section while an editor tab hosts its page — the pane carries the
	 *  note saying so (layout.ts). */
	declare showWebviewViewMoved: (viewId: string) => void ;

	/** "Open in New Tab": the view's page leaves its section for an editor tab, or the
	 *  open tab is revealed when it already left. */
	declare openWebviewViewInTab: (viewId: string) => void ;

	/** The tab hosting a webview view closed: the page returns to its section. */
	declare webviewViewTabClosed: (viewId: string, tabId: string) => void ;

	/** Mount a webview view's page into its side bar section — on the section's build, and
	 *  when the tab that hosted it closed. */
	declare mountWebviewViewSection: (viewId: string) => void ;

	seedSearchQuery(): void {
		const view = this.editors.seedableView;
		if (!view) return;
		const selection = view.state.selection.main;
		if (!selection.empty && view.state.doc.lineAt(selection.from).number === view.state.doc.lineAt(selection.to).number) {
			this.search.seedQuery(view.state.sliceDoc(selection.from, selection.to));
			return;
		}
		const word = view.state.wordAt(selection.head);
		if (word) this.search.seedQuery(view.state.sliceDoc(word.from, word.to));
	}

	get sidebarShown(): boolean {
		return state.layout.sidebarVisible;
	}

	get activeSidebarView(): string {
		return this.activeView;
	}

	declare toggleView: (view: ViewId | string) => void ;

	declare toggleSidebar: () => void ;

	// The window/view modes (layout.ts): the Appearance menu's commands and zen mode.
	declare toggleFullScreen: () => void ;

	declare zoomWorkbench: (direction: 'in' | 'out' | 'reset') => void ;

	declare toggleZenMode: () => void ;

	declare enterZenMode: () => void ;

	declare exitZenMode: () => void ;

	declare disposeZenMode: () => void ;

	declare visibleExtensionViews: () => string ;

	declare applyExtensionViews: () => void ;

	async formatActiveDocument(): Promise<void> {
		const input = this.editors.activeInput;
		if (input?.kind !== 'file') return;
		const path = input.path;
		const text = this.editors.activeText();
		if (text === null) return;
		const languageId = languageIdFor(path) ?? 'plaintext';
		const formatted = await this.extensionHost.formatDocument(path, languageId, text, 4, true);
		if (!formatted) notify('info', t('editor.noFormatter'));
	}

	async runPythonFile(path: string): Promise<void> {
		this.panel.show('terminal');
		const python = /^win/i.test(navigator.platform ?? '') ? 'python' : 'python3';
		await this.panel.terminal.run(`${python} "${path.replace(/"/g, '\\"')}"`);
	}

	openWebviewPanel(panelId: number, title: string, extId: string, placement?: EditorPlacement, focus?: boolean): void {
		// The tab opens at once — the open must not wait on the package icon's read: the
		// extension may act on the group the panel lands in the moment the create returns
		// (claude-code locks the column its chat just opened in), and a delayed open would
		// leave that act aiming at whatever group was focused before. The icon joins the
		// existing tab when its data URL arrives; until then the tab wears the globe.
		this.editors.openExtPage(
			{ kind: 'extpage', id: this.extensionHost.webviewTabId(extId, panelId), title, extId, pageId: 'webview' },
			(pane) => this.extensionHost.mountWebview(extId, panelId, pane),
			null,
			placement,
			focus
		);
		const iconPath = this.extensionHost.packageIcon(extId);
		if (iconPath) {
			void extFileDataUrl(extId, iconPath)
				.catch(() => null)
				.then((iconSrc) => {
					if (iconSrc) this.editors.setIconSrc(this.extensionHost.webviewTabId(extId, panelId), iconSrc);
				});
		}
	}

	openExtensionDetail(ext: ExtInfo): void {
		this.editors.openExtDetail(
			{ kind: 'extdetail', id: `extdetail:${ext.id}`, title: extTitle(ext), extId: ext.id },
			(pane) => this.extensions.mountDetail(ext, pane)
		);
	}

	/** The detail page by the installed package's id — Remote Access's cross-frontend tab
	 *  sync (a detail tab that crossed whole carries the id alone; this instance's own
	 *  installed list mounts the page). Answers whether the id resolved. */
	openExtensionDetailById(extId: string): boolean {
		const ext = this.extensionHost.installedExts.find((candidate) => candidate.id === extId);
		if (!ext) return false;
		this.openExtensionDetail(ext);
		return true;
	}

	async compareFolders(): Promise<void> {
		const left = await openDialog({ directory: true, multiple: false, title: t('dialog.chooseLeftFolder') });
		if (!left) return;
		const right = await openDialog({ directory: true, multiple: false, title: t('dialog.chooseRightFolder') });
		if (!right) return;
		const leftPath = Array.isArray(left) ? left[0]! : left;
		const rightPath = Array.isArray(right) ? right[0]! : right;
		this.editors.openFolderCompare({
			kind: 'folders',
			id: `${leftPath}::${rightPath}`,
			left: leftPath,
			right: rightPath
		});
	}

	async gotoWorkspaceSymbol(): Promise<void> {
		if (!this.repoPath) return;
		const roots = this.repoPaths.length > 1 ? this.repoPaths : [null];
		const queryBackend = async (query: string) => {
			const perRoot = await Promise.all(roots.map((root) => workspaceSymbols(query.trim(), 60, root)));
			return perRoot
				.flatMap((list, index) => (list ?? []).map((symbol) => ({ ...symbol, path: roots[index] ? joinRepo(roots[index]!, symbol.path) : symbol.path })))
				.slice(0, 60);
		};
		let initial: { kind: string; name: string; path: string; line: number }[];
		try {
			initial = await queryBackend('');
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (initial.length === 0) {
			notify('info', 'The workspace symbol index is empty for this folder.');
			return;
		}
		const chosen = await quickInput({
			placeholder: 'Go to symbol in workspace',
			items: {
				query: async (query, _onPartial, isCancelled) => {
					const list = query.trim() === '' ? initial : await queryBackend(query).catch(() => []);
					if (isCancelled()) return [];
					return list.map((s) => ({ label: s.name, description: s.path, detail: `${s.kind} — line ${s.line + 1}`, icon: 'symbol-method', value: `${s.path}\u0000${s.line}` }));
				}
			}
		});
		if (!chosen) return;
		const [path, line] = chosen.split('\u0000');
		const picked = path!;
		void this.editors.openFile(/^([a-zA-Z]:[\\/]|\\|\/)/.test(picked) || !this.repoPath ? picked : joinRepo(this.repoPath, picked), { line: Number(line) + 1 });
	}

	toggleBookmark(): void {
		const input = this.editors.activeInput;
		if (input?.kind !== 'file') return;
		const view = this.editors.activeView;
		if (!view) return;
		const line = view.state.doc.lineAt(view.state.selection.main.head).number;
		toggleBookmark(input.path, line);
		// A selection-only update re-runs the gutter markers.
		view.dispatch({ selection: { anchor: view.state.selection.main.head } });
	}

	async listBookmarks(): Promise<void> {
		const bookmarks = listBookmarks();
		if (bookmarks.length === 0) {
			notify('info', 'No bookmarks yet. Right-click a line (or Ctrl+Alt+B) to add one.');
			return;
		}
		const chosen = await quickPick(
			[
				...bookmarks.map((mark) => ({ label: `${basename(mark.path)}:${mark.line}`, description: mark.path, icon: 'bookmark', value: `${mark.path}\u0000${mark.line}` })),
				{ label: 'Clear All Bookmarks', icon: 'clear-all', value: '\u0000clear' }
			],
			'Jump to a bookmark',
			'Bookmarks'
		);
		if (!chosen) return;
		const [path, line] = chosen.split('\u0000');
		if (line === 'clear') {
			clearBookmarks();
			notify('info', 'All bookmarks were cleared.');
			return;
		}
		void this.editors.openFile(path!, { line: Number(line) });
	}

	declare wire: () => void ;

	declare keepRunningHidden: () => Promise<boolean> ;

	contextTimer: number | null = null;

	/** Pending coalesced Definition preview for Claude Code file link clicks: `showTextDocument`
	 *  arrives without a line number first, immediately followed by `revealRange` with the target
	 *  line — deferring a line-less open briefly lets the line-carrying call land directly. */
	claudeDefTimer: number | null = null;

	claudeDefPendingPath: string | null = null;

	shouldOpenInEditorDirectly(path: string): boolean {
		const name = basename(path);
		return Boolean(imageMime(name) || mediaMime(name) || isCanLog(name) || isDumpFile(name) || isElfImage(name));
	}

	previewExtensionFileInDefinition(path: string, line?: number): void {
		const show = (targetLine?: number): void => {
			const rel = this.repoPath ? relativeTo(this.repoPath, path).replaceAll('\\', '/') : path;
			const displayPath = rel && !rel.startsWith('..') ? rel : path;
			this.panel.definition.setPinned(true);
			this.panel.show('definition');
			this.panel.definition.setDefinition({
				kind: 'file',
				name: basename(path),
				path: displayPath,
				line: targetLine !== undefined ? Math.max(0, targetLine - 1) : 0
			});
		};
		if (line !== undefined) {
			if (this.claudeDefTimer !== null) {
				window.clearTimeout(this.claudeDefTimer);
				this.claudeDefTimer = null;
				this.claudeDefPendingPath = null;
			}
			show(line);
			return;
		}
		if (this.claudeDefTimer !== null) window.clearTimeout(this.claudeDefTimer);
		this.claudeDefPendingPath = path;
		this.claudeDefTimer = window.setTimeout(() => {
			this.claudeDefTimer = null;
			this.claudeDefPendingPath = null;
			show(undefined);
		}, 50);
	}

	/** The Definition page's follow: the same debounce/generation discipline the Context
	 *  Window keeps, over its own subject (never the context view's). */
	definitionTimer: number | null = null;

	/** Source Insight-style Relation Window cursor follow: resolves the identifier under
	 *  the cursor (member, local variable, global variable, function, struct, macro) when
	 *  the Relation pane is visible and unpinned, falling back to the covering symbol. */
	relationTimer: number | null = null;

	readonly onThemeChangedBound = () => this.extensionHost.noteThemeChanged();

	contextGeneration = 0;

	definitionGeneration = 0;

	relationGeneration = 0;

	/** Lazy-load SandboxView on first visit so cold startup never parses its 28 KB module. */
	ensureSandboxView(): Promise<SandboxView> {
		if (this.sandboxView) return Promise.resolve(this.sandboxView);
		if (!this.sandboxViewPromise) {
			this.sandboxViewPromise = import('../features/sandbox').then(({ SandboxView }) => {
				const view = new SandboxView(this.views.sandbox, {
					onOpenFolder: (dir) => void this.openFolder(dir),
					onOpenExtensions: () => this.showView('extensions')
				});
				this.sandboxView = view;
				return view;
			});
		}
		return this.sandboxViewPromise;
	}

	refreshSandboxView(onlyIfLoaded = false): void {
		if (onlyIfLoaded) {
			if (this.sandboxView) void this.sandboxView.refresh();
			return;
		}
		void this.ensureSandboxView().then((view) => view.refresh());
	}

	/** Short-lived in-flight deduplication for symbol-click IPCs shared across the
	 *  Context, Definition, References and Relation panes so clicking one identifier
	 *  serializes the document and invokes `symbolScopeLookup` / `symbolLookup` once. */
	scopeLookupCache: { doc: object; key: string; at: number; promise: Promise<{ kind: string; name: string; line: number }[]> } | null = null;

	symbolLookupCache: { name: string; at: number; promise: Promise<{ kind: string; name: string; path: string; line: number; endLine?: number }[]> } | null = null;

	cachedScopeLookup(doc: { toString(): string }, name: string, line0: number, ext: string): Promise<{ kind: string; name: string; line: number }[]> {
		const key = `${name}\u0000${line0}\u0000${ext}`;
		const now = Date.now();
		if (this.scopeLookupCache && this.scopeLookupCache.doc === doc && this.scopeLookupCache.key === key && now - this.scopeLookupCache.at < 2000) {
			return this.scopeLookupCache.promise;
		}
		const promise = symbolScopeLookup(name, line0, docTextCached(doc), ext).then((res) => res ?? []);
		this.scopeLookupCache = { doc, key, at: now, promise };
		return promise;
	}

	cachedSymbolLookup(name: string): Promise<{ kind: string; name: string; path: string; line: number; endLine?: number }[]> {
		const now = Date.now();
		if (this.symbolLookupCache && this.symbolLookupCache.name === name && now - this.symbolLookupCache.at < 2000) {
			return this.symbolLookupCache.promise;
		}
		const promise = symbolLookup(name).then((res) => res ?? []);
		this.symbolLookupCache = { name, at: now, promise };
		return promise;
	}

	followContextSymbol(editor: { kind: string; path?: string; line: number; column: number } | null): void {
		// The view only follows while it is the one being looked at and not pinned;
		// anything else leaves it as it is - never a background query per keystroke.
		if (this.panel.context.isPinned() || !this.panel.isVisible() || this.panel.activeView() !== 'context') return;
		if (this.contextTimer !== null) window.clearTimeout(this.contextTimer);
		const generation = ++this.contextGeneration;
		this.contextTimer = window.setTimeout(() => {
			this.contextTimer = null;
			if (generation !== this.contextGeneration) return;
			void this.resolveContextSymbol(editor);
		}, 150);
	}

	async resolveContextSymbol(editor: { kind: string; path?: string; line: number; column: number } | null): Promise<void> {
		const view = this.editors.activeView;
		if (!editor || (editor.kind !== 'file' && editor.kind !== 'diff') || !editor.path || !view || !this.repoPath) {
			this.panel.context.show(null);
			return;
		}
		const line = view.state.doc.line(Math.min(Math.max(1, editor.line), view.state.doc.lines));
		const at = Math.min(Math.max(line.from, line.from + editor.column - 1), line.to);
		const word = view.state.wordAt(at);
		const ext = editor.path ? (editor.path.split('.').pop() ?? '') : '';
		if (!word || isCommentOrStringAt(docTextCached(view.state.doc), word.from, ext)) {
			this.panel.context.show(null);
			return;
		}
		const name = view.state.sliceDoc(word.from, word.to);
		const line0 = Math.max(0, editor.line - 1);
		if (editor.path && ext) {
			try {
				const locals = await this.cachedScopeLookup(view.state.doc, name, line0, ext);
				const local = locals[0];
				if (local) {
					const lines = docTextCached(view.state.doc).split('\n');
					const from = Math.max(0, local.line - 2);
					const to = Math.min(lines.length, local.line + 25);
					const fragment = lines.slice(from, to).join('\n');
					this.panel.context.show({ kind: local.kind, name: local.name, path: editor.path, line: local.line, endLine: local.line, fragment });
					return;
				}
			} catch {
				// Scope lookup is opportunistic; fall back to the workspace index.
			}
		}
		let defs: { kind: string; name: string; path: string; line: number; endLine?: number }[] = [];
		try {
			defs = await this.cachedSymbolLookup(name);
		} catch {
			defs = [];
		}
		const wanted = editor.path ? editor.path.replaceAll('\\', '/').toLowerCase() : '';
		const picked = pickDefinition(defs, (path) => joinRepo(this.repoPath!, path).replaceAll('\\', '/').toLowerCase() === wanted, line0);
		if (!picked) {
			this.panel.context.show(null);
			return;
		}
		const def = picked;
		const absolute = /^([a-zA-Z]:[\\/]|\\|\/)/.test(def.path) ? def.path : joinRepo(this.repoPath, def.path);
		let fragment = '';
		try {
			const file = await readFile(absolute);
			const lines = (file?.contents ?? '').split('\n');
			const from = Math.max(0, def.line - 2);
			// The declaration and what follows it, until the column-0 brace that closes it.
			let to = Math.min(lines.length, def.line + 80);
			for (let i = def.line + 1; i < Math.min(lines.length, def.line + 80); i++) {
				if (lines[i] === '}') { to = i + 1; break; }
			}
			fragment = lines.slice(from, to).join('\n');
		} catch {
			fragment = '';
		}

		this.panel.context.show({ kind: def.kind, name: def.name, path: absolute, line: def.line, endLine: def.endLine, fragment });

	}

	followDefinitionSymbol(editor: { kind: string; path?: string; line: number; column: number } | null): void {
		// The Definition and References pages follow the cursor only while the panel is up,
		// the page being looked at is one of them and its content is not pinned - never a
		// background query per keystroke.
		if (!this.panel.isVisible()) return;
		const page = this.panel.activeView();
		if (page !== 'definition' && page !== 'references') return;
		if (page === 'definition' ? this.panel.definition.isPinned() : this.panel.references.isPinned()) return;
		if (this.definitionTimer !== null) window.clearTimeout(this.definitionTimer);
		const generation = ++this.definitionGeneration;
		this.definitionTimer = window.setTimeout(() => {
			this.definitionTimer = null;
			if (generation !== this.definitionGeneration) return;
			void this.resolveDefinitionSymbol(editor);
		}, 150);
	}

	async resolveDefinitionSymbol(editor: { kind: string; path?: string; line: number; column: number } | null): Promise<void> {
		const view = this.editors.activeView;
		const page = this.panel.activeView();
		const clears = (): void => {
			if (page === 'references') this.panel.references.setSubject(null);
			else this.panel.definition.setDefinition(null);
		};
		if (!editor || (editor.kind !== 'file' && editor.kind !== 'diff') || !editor.path || !view || !this.repoPath) {
			clears();
			return;
		}
		const line = view.state.doc.line(Math.min(Math.max(1, editor.line), view.state.doc.lines));
		const at = Math.min(Math.max(line.from, line.from + editor.column - 1), line.to);
		const word = view.state.wordAt(at);
		const ext = editor.path ? (editor.path.split('.').pop() ?? '') : '';
		if (!word || isCommentOrStringAt(docTextCached(view.state.doc), word.from, ext)) {
			clears();
			return;
		}
		const name = view.state.sliceDoc(word.from, word.to);
		const line0 = Math.max(0, editor.line - 1);
		if (page !== 'references' && editor.path && ext) {
			try {
				const locals = await this.cachedScopeLookup(view.state.doc, name, line0, ext);
				const local = locals[0];
				if (local) {
					const relPath = relativeTo(this.repoPath, editor.path).replaceAll('\\', '/');
					this.panel.definition.setDefinition({ kind: local.kind, name: local.name, path: relPath, line: local.line, endLine: local.line });
					return;
				}
			} catch {
				// Scope lookup is opportunistic; fall back to the workspace index.
			}
		}
		let defs: { kind: string; name: string; path: string; line: number; endLine?: number }[] = [];
		try {
			defs = await this.cachedSymbolLookup(name);
		} catch {
			defs = [];
		}
		if (defs.length === 0) {
			clears();
			return;
		}
		// A same-file definition outranks cross-file hits (preferring one covering the cursor,
		// then one with a body, then the nearest line); across files a definition with a body
		// outranks a bare prototype. The index speaks repo-relative paths and the definition
		// backend expects them, so the row crosses as reported.
		const wanted = editor.path ? editor.path.replaceAll('\\', '/').toLowerCase() : '';
		const def = pickDefinition(defs, (path) => joinRepo(this.repoPath!, path).replaceAll('\\', '/').toLowerCase() === wanted, line0)!;
		if (page === 'references') this.panel.references.setSubject({ kind: def.kind, name: def.name, path: def.path, line: def.line });
		else this.panel.definition.setDefinition({ kind: def.kind, name: def.name, path: def.path, line: def.line, endLine: def.endLine });
	}

	followRelationSymbol(editor: { kind: string; path?: string; line: number; column: number } | null): void {
		if (!this.symbolWindow.isRelationLive()) return;
		if (this.relationTimer !== null) window.clearTimeout(this.relationTimer);
		const generation = ++this.relationGeneration;
		this.relationTimer = window.setTimeout(() => {
			this.relationTimer = null;
			if (generation !== this.relationGeneration) return;
			void this.resolveRelationSymbol(editor, generation);
		}, 60);
	}

	async resolveRelationSymbol(editor: { kind: string; path?: string; line: number; column: number } | null, generation: number): Promise<void> {
		if (!this.symbolWindow.isRelationLive()) return;
		const view = this.editors.activeView;
		if (!editor || (editor.kind !== 'file' && editor.kind !== 'diff') || !editor.path || !view || !this.repoPath) {
			this.symbolWindow.setLiveRoot(null);
			return;
		}
		const line = view.state.doc.line(Math.min(Math.max(1, editor.line), view.state.doc.lines));
		const at = Math.min(Math.max(line.from, line.from + editor.column - 1), line.to);
		const word = view.state.wordAt(at);
		if (!word) {
			this.symbolWindow.setLiveRoot(null);
			return;
		}
		const ext = editor.path.split('.').pop() ?? '';
		if (isCommentOrStringAt(docTextCached(view.state.doc), word.from, ext)) {
			this.symbolWindow.clearLiveRoot();
			return;
		}
		const name = view.state.sliceDoc(word.from, word.to);
		if (!name || /^\d/.test(name) || RELATION_KEYWORDS.has(name)) {
			this.symbolWindow.setLiveRoot(null);
			return;
		}
		const line0 = Math.max(0, editor.line - 1);
		const col0 = Math.max(0, word.from - line.from);
		const before = line.text.slice(0, col0).trimEnd();
		const isMember = before.endsWith('.') || before.endsWith('->') || before.endsWith('::');
		const relPath = relativeTo(this.repoPath, editor.path).replaceAll('\\', '/');
		if (ext && isMember) {
			try {
				const members = (await symbolMemberLookup(name, line0, col0, docTextCached(view.state.doc), ext)) ?? [];
				if (generation !== this.relationGeneration || !this.symbolWindow.isRelationLive()) return;
				const member = members[0];
				if (member) {
					this.symbolWindow.setLiveRoot({ kind: member.kind, name: member.name, path: member.path, line: member.line });
					return;
				}
			} catch {
				// Member lookup is opportunistic; continue to scope / global lookup.
			}
		}
		if (ext && !isMember) {
			try {
				const locals = await this.cachedScopeLookup(view.state.doc, name, line0, ext);
				if (generation !== this.relationGeneration || !this.symbolWindow.isRelationLive()) return;
				const local = locals[0];
				if (local) {
					this.symbolWindow.setLiveRoot({ kind: local.kind, name: local.name, path: relPath, line: local.line });
					return;
				}
			} catch {
				// Scope lookup is opportunistic; fall back to the workspace index.
			}
		}
		let defs: { kind: string; name: string; path: string; line: number; endLine?: number }[] = [];
		try {
			defs = await this.cachedSymbolLookup(name);
		} catch {
			defs = [];
		}
		if (generation !== this.relationGeneration || !this.symbolWindow.isRelationLive()) return;
		if (defs.length === 0) {
			// Source Insight behavior: even if a variable, field, or external macro is not
			// in the declaration table, still query its referencing functions by name.
			this.symbolWindow.setLiveRoot({ kind: 'variable', name, path: relPath, line: line0 });
			return;
		}
		const after = line.text.slice(word.to - line.from);
		const callLike = /^\s*\(/.test(after);
		const valueLike = !callLike && /^\s*([+\-*/%&|^=<>!?:;,)\].])/.test(after);
		const wanted = editor.path.replaceAll('\\', '/').toLowerCase();
		const ranked = defs.slice().sort((a, b) => {
			const score = (d: { kind: string; path: string; line: number; endLine?: number }): number => {
				let s = 0;
				const inFile = joinRepo(this.repoPath!, d.path).replaceAll('\\', '/').toLowerCase() === wanted;
				if (inFile) s += 2;
				if (inFile && d.line <= line0 && line0 <= (d.endLine ?? d.line)) s += 4;
				if (callLike && (d.kind === 'function' || d.kind === 'method' || d.kind === 'constructor')) s += 4;
				if (valueLike && (d.kind === 'variable' || d.kind === 'constant' || d.kind === 'field' || d.kind === 'property' || d.kind === 'macro')) s += 4;
				if ((d.endLine ?? d.line) > d.line) s += 1;
				return s;
			};
			return score(b) - score(a);
		});
		const def = ranked[0]!;
		this.symbolWindow.setLiveRoot({ kind: def.kind, name: def.name, path: def.path, line: def.line });
	}

	/** F6 (M7 7.4): cycle the keyboard through the workbench's parts - activity bar, side
	 *  bar, editor, panel - starting from the one that holds the focus. */
	focusNextPart(): void {

		const parts: (() => boolean)[] = [
			() => {
				const first = this.activityBar.querySelector<HTMLElement>('.activity-item');
				first?.focus();
				return document.activeElement === first;
			},

			() => {
				this.showView(this.activeView);
				const body = this.sidebar.querySelector<HTMLElement>('.view-pane:not([hidden]) [tabindex]');
				body?.focus();
				return !!body && document.activeElement === body;
			},

			() => {
				this.editors.focusActiveEditor();
				return this.editors.activeView !== null;
			},

			() => {
				if (!this.panel.isVisible()) this.panel.show('terminal');
				this.panel.terminal.focus();
				return true;
			}

		];
		const holds = (element: HTMLElement | null): boolean => !!element && (this.activityBar.contains(element) || this.sidebar.contains(element) || this.editorPart.contains(element) || this.panelElement.contains(element));
		const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
		let start = 0;
		if (active && holds(active)) {
			if (this.editorPart.contains(active) && !this.panelElement.contains(active)) start = 2;
			else if (this.panelElement.contains(active)) start = 3;
			else if (this.sidebar.contains(active)) start = 1;
			else start = 0;
		}

		for (let step = 1; step <= parts.length; step++) {
			if (parts[(start + step) % parts.length]!()) return;
		}

	}

	/** Keybindings: the registry's, except the editing ones CodeMirror handles themselves. */
	chordPending: string | null = null;

	readonly onKeyDownBound = (event: KeyboardEvent): void => this.onKeyDown(event);

	readonly onWindowFocusBound = (): void => this.scheduleRefresh(0);

	readonly onWindowBlurBound = (): void => this.editors.onWindowBlur();

	readonly onSettingsChangedBound = (event: Event): void => {
		this.titleBar.setMenus(this.menus());
	};

	unlisteners: (() => void)[] = [];

	disposed = false;

	workbenchSync: { start(): void; localOnly(local: boolean): void; noteWindowHidden(): void; detach(): void } | null = null;

	trackUnlisten(unlisten: () => void): void {
		if (this.disposed) unlisten();
		else this.unlisteners.push(unlisten);
	}

	declare dispose: () => void ;

	onKeyDown(event: KeyboardEvent): void {
		const target = event.target instanceof HTMLElement ? event.target : null;
		const inTerminal = target !== null && target.closest('.terminal-host, .xterm') !== null;
		const lowerKey = event.key.toLowerCase();
		// When focus is inside the integrated terminal (including Claude Code CLI / shells),
		// pass plain Ctrl+<control-key> (without Cmd/Meta, Shift, or Alt) straight to the
		// PTY so Ctrl+B/C/D/G/J/K/N/O/P/R/T/W/etc. never get hijacked by workbench bindings.
		// Ctrl+` still toggles the terminal, and Cmd+<key> (macOS) / Ctrl+Shift+<key> stay
		// available for workbench commands.
		if (
			inTerminal &&
			!this.chordPending &&
			event.ctrlKey &&
			!event.metaKey &&
			!event.shiftKey &&
			!event.altKey &&
			lowerKey !== '`' &&
			(/^[a-z]$/.test(lowerKey) || lowerKey === '[' || lowerKey === ']' || lowerKey === '\\' || lowerKey === '/' || lowerKey === ' ')
		) {
			return;
		}
		// A chord pending when focus reaches the terminal (Ctrl+K pressed outside, then a
		// click into the shell) dies here: the next keypress is the shell's, never the
		// chord's second stroke, and the chord may not swallow it.
		if (this.chordPending && inTerminal) {
			this.chordPending = null;
			return;
		}
		const spellStroke = (e: KeyboardEvent): string => {
			const key = e.shiftKey ? (UNSHIFTED_GLYPHS[e.key] ?? e.key) : e.key;
			const named = key.replace(/^Arrow/, '');
			const spelled = named === ' ' ? 'Space' : named.length === 1 ? named.toUpperCase() : named;
			return `${e.ctrlKey || e.metaKey ? 'Ctrl+' : ''}${e.shiftKey ? 'Shift+' : ''}${e.altKey ? 'Alt+' : ''}${spelled}`;
		};
		if (this.chordPending) {
			// A modifier going down on its own (the Ctrl of "Ctrl+K Ctrl+S") is not the
			// chord's second key yet.
			if (['Control', 'Shift', 'Alt', 'Meta'].includes(event.key)) return;
			const chord = this.chordPending;
			this.chordPending = null;
			// Escape cancels the chord outright (VS Code's behaviour), not "Ctrl+K Escape".
			if (event.key === 'Escape') return;
			const full = `${chord} ${spellStroke(event)}`;
			const command = commandForBinding(full);
			if (command) {
				event.preventDefault();
				void commands.execute(command.id);
			}
			return;
		}
		if (!['Control', 'Shift', 'Alt', 'Meta'].includes(event.key) && (event.ctrlKey || event.metaKey || event.altKey)) {
			const stroke = spellStroke(event);
			if (stroke === 'Ctrl+K' || (!commands.forKeyEvent(event) && commands.hasChordPrefix(stroke))) {
				event.preventDefault();
				this.chordPending = stroke;
				return;
			}
		}
		// A keydown can arrive with `document` itself as the target (no focused element): it has
		// no `closest` - and no editor focus either, so a null target is not "in an editor".
		const inEditor = target !== null && target.closest('.cm-editor, input, textarea') !== null;
		const command = commands.forKeyEvent(event);
		if (!command) return;
		// Ctrl+C / Ctrl+X are the browser's own wherever they land: the native copy reaches
		// CodeMirror, an input, a view's own copy handler, or whatever text is selected
		// anywhere else (a preview, the Output view, a report). Claiming the key ran
		// `editor.copy`, enabled only while a text editor is open — with none open the key
		// was swallowed and nothing reached the clipboard.
		if ((command.id === 'editor.copy' || command.id === 'editor.cut') && isNativeClipboardKey(event)) return;
		// Text editing keys stay with the focused editor / input.
		if (inEditor && ['editor.undo', 'editor.redo', 'editor.paste', 'editor.selectAll'].includes(command.id)) return;
		// Find / replace while a field already holds the focus (the widget's input, the panel,
		// any view's search box): the key is claimed but nobody re-opens the widget from here,
		// so it must still be suppressed — a keydown left unprevented reaches the webview's
		// own find bar, which pops over the widget (the white Edge box).
		if (inEditor && (command.id === 'editor.find' || command.id === 'editor.replace')) {
			event.preventDefault();
			return;
		}
		event.preventDefault();
		void commands.execute(command.id);
	}

	async pickEncoding(): Promise<void> {
		const input = this.editors.activeInput;
		if (input?.kind !== 'file') return;
		const action = await quickPick([
			{ label: 'Reopen with Encoding', description: 'Reopen the file decoding it differently', value: 'reopen' },
			{ label: 'Save with Encoding', description: 'Write the file in another encoding from now on', value: 'save' }
		], 'Select Action', basename(input.path));
		if (!action) return;
		const list = await encodings().catch(() => Object.entries(ENCODING_LABELS));
		const encoding = await quickPick(list.map(([id, label]) => ({ label, value: id })), action === 'reopen' ? t('workbench.encoding.pickReopen') : t('workbench.encoding.pickSave'));
		if (!encoding) return;
		if (action === 'reopen') await this.editors.reopenWithEncoding(encoding);
		else await this.editors.saveWithEncoding(encoding);
	}

	async pickIndent(): Promise<void> {
		// The app indents with spaces only (the status bar's item reads them, and the only
		// indent setting is tabSize): VS Code's Spaces/Tabs fork has nothing to switch, so
		// the picker offers the sizes directly.
		const chosen = await quickPick(
			[2, 4, 8].map((size) => ({ label: String(size), description: settings.tabSize === size ? 'current' : undefined, value: String(size) })),
			'Select Indentation', 'Indentation'
		);
		if (chosen === '2' || chosen === '4' || chosen === '8') updateSetting('tabSize', Number(chosen));
	}

	async pickEol(): Promise<void> {
		if (this.editors.activeInput?.kind !== 'file') return;
		const eol = await quickPick([{ label: 'LF', description: 'Unix', value: 'lf' }, { label: 'CRLF', description: 'Windows', value: 'crlf' }], 'Select End of Line Sequence');
		if (eol === 'lf' || eol === 'crlf') this.editors.setEol(eol);
	}

	snapshotTimer: number | null = null;

	restoring = false;

	declare scheduleSnapshot: () => void ;

	declare saveSnapshot: () => void ;

	declare restoreSnapshot: (root: string, snapshot: state.WorkspaceSnapshot) => Promise<void> ;

	declare onFsChanged: (change: FsChange) => void ;

	lastRefreshAt = -Infinity;

	recheckInFlight = false;

	/** A batch landed while a re-check ran: one follow-up re-check is owed. */
	recheckPending = false;

	declare recheckSwallowedBatch: () => void ;

	declare refreshWatcherStatus: () => Promise<void> ;

	declare noteWatcherStatus: (reports: WatcherReport[] | null) => void;

	hiddenRefreshQueued = false;

	declare scheduleRefresh: (delay: number) => void ;

	declare runScheduledRefresh: () => void ;

	declare openFolder: (path: string) => Promise<void> ;

	declare openFolderSettled: (path: string) => Promise<void> ;

	declare settleOutgoing: () => Promise<boolean> ;

	declare openRecent: (path: string) => Promise<void> ;
	declare openElsewhere: (path: string) => Promise<void>;

	declare onOpenPaths: (payload: OpenedPaths) => Promise<void> ;

	declare pickFolder: () => Promise<void> ;

	declare pickWorkspace: () => Promise<void> ;

	declare pickSingleFile: () => Promise<void> ;

	declare openFileStandalone: (path: string) => Promise<void> ;

	declare openWorkspace: (path: string) => Promise<void> ;

	declare applyRoots: (roots: string[], anyRepo: boolean, workspaceFile: string | null) => Promise<void> ;

	declare initializeRepository: () => Promise<void> ;

	declare closeFolder: () => Promise<void> ;

	renderWelcome(container: HTMLElement): void {
		const inner = el('div', 'welcome-inner');
		const logo = el('img');
		logo.src = import.meta.env.BASE_URL + 'icons/icon.png';
		logo.alt = '';
		inner.appendChild(el('div', 'welcome-header', [
			logo,
			el('div', '', [el('h1', '', ['Git Graph Studio']), el('p', '', ['View a Git repository as a graph, browse and edit its files, stage and commit - in one window.'])])
		]));

		const link = (iconName: string, label: string, description: string | null, run: () => void) => {
			const anchor = el('a', 'link', [icon(iconName), el('span', '', [label]), description ? el('span', 'description', [description]) : null]);
			anchor.addEventListener('click', run);
			return anchor;
		};
		const start = el('div', '', [el('h2', '', ['Start'])]);
		// The machine-level opens are desktop-profile affordances (K4, docs/remote-client-plan.md
		// §3.2): over the remote wire they are refused commands, so the links never render there.
		const remote = commands.activeProfile() === 'remote';
		if (!remote) {
			start.appendChild(link('folder-opened', 'Open Folder...', null, () => void this.pickFolder()));
			start.appendChild(link('repo-clone', 'Clone Git Repository...', null, () => void commands.execute('git.clone')));
		}
		if (this.repoPath) {
			start.appendChild(link('source-control', 'Source Control', null, () => this.showView('scm')));
			start.appendChild(link('terminal', 'New Terminal', null, () => this.panel.show('terminal')));
			if (!remote) start.appendChild(link('close', 'Close Folder', null, () => void this.closeFolder()));
		}
		inner.appendChild(start);

		// Recent folders are the same refused open — a remote window follows the PC's folder,
		// it never picks one of its own.
		if (!remote) {
			const recent = el('div', '', [el('h2', '', ['Recent'])]);
			const folders = state.recentFolders().filter((f) => f !== this.repoPath);
			if (folders.length === 0) {
				recent.appendChild(el('p', 'empty', ['No recent folders']));
			} else {
				for (const folder of folders) recent.appendChild(link('folder', basename(folder), folder, () => void this.openRecent(folder)));
			}
			inner.appendChild(recent);
		}

		const help = el('div', '', [el('h2', '', ['Keyboard Shortcuts'])]);
		for (const id of ['workbench.quickOpen', 'workbench.commandPalette', 'workbench.openFolder', 'workbench.toggleSidebar', 'workbench.showExplorer', 'workbench.showScm', 'terminal.toggle', 'workbench.save', 'workbench.closeEditor', 'editor.find']) {
			const command = commands.get(id);
			// A desktop-only command has no row in this shell's table either.
			if (!command || !commands.visible(id)) continue;
			help.appendChild(el('div', 'shortcut', [el('span', '', [command.title]), el('kbd', '', [effectiveBinding(id, command.keybinding) ?? ''])]));
		}
		inner.appendChild(help);
		container.appendChild(inner);
	}

	renderShortcuts(container: HTMLElement): void {
		// The pane takes the keyboard focus itself, so the recorder's keydown listener (on the
		// container) hears the keystroke that becomes the new binding.
		container.tabIndex = 0;
		renderKeybindingsEditor(container);
		container.focus();
	}

	declare boot: () => Promise<void> ;

	declare bootInner: () => Promise<void> ;

	declare recoverBackups: () => Promise<void> ;

}

const DOC_TEXT_CACHE = new WeakMap<object, string>();

export function docTextCached(doc: { toString(): string }): string {
	let cached = DOC_TEXT_CACHE.get(doc);
	if (cached === undefined) {
		cached = doc.toString();
		DOC_TEXT_CACHE.set(doc, cached);
	}
	return cached;
}

const RELATION_KEYWORDS = new Set([
	'if', 'else', 'for', 'while', 'do', 'switch', 'case', 'default', 'break', 'continue', 'return', 'goto',
	'int', 'long', 'short', 'char', 'float', 'double', 'void', 'bool', 'signed', 'unsigned', 'const', 'static',
	'extern', 'volatile', 'register', 'inline', 'struct', 'union', 'enum', 'typedef', 'sizeof', 'auto',
	'class', 'public', 'private', 'protected', 'virtual', 'override', 'template', 'typename', 'namespace',
	'using', 'new', 'delete', 'this', 'nullptr', 'true', 'false', 'try', 'catch', 'throw',
	'fn', 'let', 'mut', 'pub', 'impl', 'trait', 'match', 'loop', 'mod', 'use', 'crate', 'self', 'Self', 'async', 'await',
	'function', 'var', 'import', 'export', 'from', 'as', 'interface', 'type', 'extends', 'implements', 'null', 'undefined',
	'def', 'elif', 'pass', 'None', 'True', 'False', 'and', 'or', 'not', 'in', 'is', 'with', 'yield', 'lambda',
	'func', 'package', 'range', 'defer', 'go', 'chan', 'select', 'map', 'nil'
]);

export function whenIdle(work: () => void, timeoutMs = 2000): void {
	if (typeof requestIdleCallback === 'function') requestIdleCallback(() => work(), { timeout: timeoutMs });
	else work();
}

export function joinRepo(root: string, relative: string): string {
	const separator = root.includes('\\') ? '\\' : '/';
	return root.replace(/[\\/]+$/, '') + separator + relative.replaceAll('/', separator);
}

/** Whether a diff tab's right side is the repository's latest code and therefore eligible
 *  for the Symbol, Relation, References, Definition and Context windows. File-to-file
 *  compares (`local`), in-memory content compares (`content`), binary placeholders,
 *  deleted right sides and historical commits return null; Working Tree (`*`), Staged
 *  (`:index`), `HEAD`, or a commit hash matching the repository's current `HEAD` resolve
 *  to the right-side file's absolute path. */
export function resolveLatestGitDiffPath(
	input: Extract<import('../features/editor/inputs').EditorInput, { kind: 'diff' }>,
	repoPath: string | null,
	headHash: string | null
): string | null {
	if (input.binaryNotice === true) return null;
	if (input.left.local === true || input.right.local === true) return null;
	if (input.left.content !== undefined || input.right.content !== undefined) return null;
	if (!input.right.exists || !input.right.path) return null;
	const rev = input.right.revision.trim();
	const isLatest =
		rev === '*' ||
		rev === ':index' ||
		rev === 'HEAD' ||
		(headHash !== null && headHash.length >= 7 && /^[0-9a-f]{7,40}$/i.test(rev) && headHash.toLowerCase().startsWith(rev.toLowerCase()));
	if (!isLatest) return null;
	const root = input.repo ?? repoPath;
	if (!root) return null;
	return /^([a-zA-Z]:[\\/]|\\|\/)/.test(input.right.path) ? input.right.path : joinRepo(root, input.right.path);
}

/** The one definition preference every symbol surface shares: a same-file entry covering
 *  the line, then a same-file one with a body, then the nearest same-file line; across
 *  files an implementation with a body outranks a bare prototype. */
export function pickDefinition<T extends { line: number; endLine?: number }>(defs: T[], inFile: (path: string) => boolean, line0: number, pathOf: (def: T) => string = (def) => (def as unknown as { path: string }).path): T | undefined {
	const sameFile = defs.filter((def) => inFile(pathOf(def)));
	if (sameFile.length > 0) {
		return sameFile.find((def) => def.line <= line0 && line0 <= (def.endLine ?? def.line))
			?? sameFile.find((def) => (def.endLine ?? def.line) > def.line)
			?? sameFile.reduce((best, def) => (Math.abs(def.line - line0) < Math.abs(best.line - line0) ? def : best), sameFile[0]!);
	}
	return defs.find((def) => (def.endLine ?? def.line) > def.line) ?? defs[0];
}

/** Quick Open's modes in one source, as VS Code switches them: a leading "?" is the help
 *  list (every prefix, one row each, picking one switches the mode), a leading ">" filters the
 *  command palette (recently-run first, then fuzzy-scored), a leading ":" is Go to Line/Column
 *  (the picker's one row narrates the jump), "@" is Go to Symbol in File and "#" Go to
 *  Symbol in Workspace (M4 4.9); anything else goes to the chunked file scan, including
 *  mid-session - backspacing out of a prefix returns to files. A file query may carry a
 *  trailing `:line[:column]` goto suffix, which the file source parses off before scoring. */
export interface SymbolSources {
	fileSymbols(): Promise<{ name: string; kind: string; line: number }[]>;
	workspaceSymbols(query?: string): Promise<{ name: string; kind: string; path: string; line: number }[]>;
}

/** Ctrl/Cmd+C or +X without Alt: a key the browser itself turns into copy / cut. A user
 *  binding that moved `editor.copy` elsewhere still runs through the registry. */
export function isNativeClipboardKey(event: KeyboardEvent): boolean {
	const key = event.key.toLowerCase();
	return (event.ctrlKey || event.metaKey) && !event.altKey && (key === 'c' || key === 'x');
}

export function quickOpenItems(files: FilePickSource, lineInfo: () => { line: number; column: number; lines: number } | null, symbols: SymbolSources, recents: () => string[]): QuickPickSource {
	return {
		query: async (query, onPartial, isCancelled) => {
			if (query.startsWith('?')) return quickOpenHelpItems();
			if (query.startsWith(':')) return gotoLineItems(query.slice(1), lineInfo());
			if (query.startsWith('@')) return fileSymbolItems(query.slice(1), await symbols.fileSymbols());
			if (query.startsWith('#')) return workspaceSymbolItems(query.slice(1), await symbols.workspaceSymbols(query.slice(1)));
			if (!query.startsWith('>')) {
				// VS Code's anythingQuickAccess opening section: with nothing typed, the
				// recently opened files lead and the walked list fills the rest (each recent
				// listed once). Any other query goes straight to the fuzzy scorer.
				const recent = query === '' ? recents() : [];
				if (recent.length === 0) return files.query(query, onPartial, isCancelled);
				const rest = await files.query('', onPartial, isCancelled);
				const picked = new Set(recent.map((path) => 'file:' + path));
				return [...recentFileItems(recent), ...rest.filter((item) => !picked.has(item.value))];
			}
			const q = query.slice(1).trim();
			return commandPaletteItems(commands.paletteItems(), q, state.commandRecents());
		}
	};
}

/** How many recently-opened files the picker's empty-query section leads with. */
const QUICK_RECENTS = 9;

/** The '>' mode's palette row vocabulary, before the `command:` prefix goes on. */
interface PaletteEntry {
	label: string;
	description?: string;
	value: string;
}

/** Any exact substring of the command's label outranks every fuzzy-only match, whatever
 *  alignment bonuses a scattered match piles up — the tier gap the palette ordering leans
 *  on (the fuzzy scorer's own tiers are path tiers, which a command label never has). */
const PALETTE_SUBSTRING_SCORE = 1 << 14;

/** A '>' row with its match score (0 when nothing is typed). */
interface ScoredPaletteEntry { entry: PaletteEntry; score: number }

/** The '>' mode's rows, VS Code's command palette: the recently-run commands lead (the MRU
 *  the registry records, most recent first), then the fuzzy scorer ranks the rest — an
 *  exact substring of the label above a scattered-letter match — and the alphabetical
 *  order `paletteItems` built breaks the ties. The empty query is the same order with no
 *  score to separate anyone. */
export function commandPaletteItems(items: PaletteEntry[], query: string, recents: string[]): QuickPickItem[] {
	const rank = new Map(recents.map((id, index) => [id, index]));
	const queryLower = query.toLowerCase();
	const scored = items
		.map((entry): ScoredPaletteEntry | null => {
			if (query === '') return { entry, score: 0 };
			const labelLower = entry.label.toLowerCase();
			const match = scoreSequence(entry.label, labelLower, query, queryLower);
			if (!match) return null;
			// `includes` stays the base: a substring match carries the tier boost on top of
			// its fuzzy score, so typing a whole word always beats typing it scattered.
			return { entry, score: (labelLower.includes(queryLower) ? PALETTE_SUBSTRING_SCORE : 0) + match.score };
		})
		.filter((scored): scored is ScoredPaletteEntry => scored !== null)
		.sort((a, b) => {
			const ra = rank.get(a.entry.value) ?? Number.MAX_SAFE_INTEGER;
			const rb = rank.get(b.entry.value) ?? Number.MAX_SAFE_INTEGER;
			if (ra !== rb) return ra - rb;
			if (a.score !== b.score) return b.score - a.score;
			return a.entry.label.localeCompare(b.entry.label);
		})
		.slice(0, 60);
	return scored.map(({ entry }) => ({ label: entry.label, description: entry.description, value: 'command:' + entry.value }));
}

/** The recently-opened rows, VS Code's Ctrl+P opening section: the file's basename as the
 *  label, its folder as the second line, and the same `file:` value a walked row carries, so
 *  the pick opens (and lands at a goto position) exactly like any other file row. */
export function recentFileItems(paths: string[]): QuickPickItem[] {
	return paths.map((path) => {
		const cut = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
		return {
			label: path.slice(cut + 1),
			description: cut === -1 ? undefined : path.slice(0, cut),
			icon: 'file',
			value: 'file:' + path
		};
	});
}

/** The "?" mode's rows, VS Code's quick access help: every prefix with its wording and one
 *  example spelling. Picking a row switches the picker to that mode (`mode:` dispatches back
 *  into quickOpen with the prefix typed), so the help is a door, not a dead end. */
export function quickOpenHelpItems(): QuickPickItem[] {
	return [
		{ label: t('quickopen.help.files'), description: t('quickopen.help.filesHint'), icon: 'file', value: 'mode:files' },
		{ label: t('quickopen.help.gotoLine'), description: t('quickopen.help.gotoLineHint'), icon: 'symbol-numeric', value: 'mode::' },
		{ label: t('quickopen.help.symbolInFile'), description: t('quickopen.help.symbolInFileHint'), icon: 'symbol-method', value: 'mode:@' },
		{ label: t('quickopen.help.symbolInWorkspace'), description: t('quickopen.help.symbolInWorkspaceHint'), icon: 'symbol-method', value: 'mode:#' },
		{ label: t('quickopen.help.commands'), description: t('quickopen.help.commandsHint'), icon: 'tools', value: 'mode:>' }
	];
}

/** The "@" mode's rows: the file's outline filtered by name; a pick jumps by line (the
 *  picker's `line:` dispatch already lands in the active editor). */
export function fileSymbolItems(typed: string, symbols: { name: string; kind: string; line: number }[]): QuickPickItem[] {
	if (symbols.length === 0) return [{ label: t('quickopen.noSymbols'), value: '' }];
	const q = typed.trim().toLowerCase();
	return symbols
		.filter((symbol) => symbol.name.toLowerCase().includes(q))
		.slice(0, 60)
		.map((symbol) => ({ label: symbol.name, description: symbol.kind, icon: 'symbol-method', value: `line:${symbol.line + 1}` }));
}

/** The "#" mode's rows: the whole workspace's declarations; a pick opens the file at the
 *  declaration (the `sym:` dispatch absolutises the path like Ctrl+T does). */
export function workspaceSymbolItems(typed: string, symbols: { name: string; kind: string; path: string; line: number }[]): QuickPickItem[] {
	if (symbols.length === 0) return [{ label: t('quickopen.noWorkspaceSymbols'), value: '' }];
	const q = typed.trim().toLowerCase();
	return symbols
		.filter((symbol) => symbol.name.toLowerCase().includes(q))
		.slice(0, 60)
		.map((symbol) => ({ label: symbol.name, description: symbol.path, icon: 'symbol-method', value: `sym:${symbol.path}\u0000${symbol.line}` }));
}

/** The single row of Go to Line/Column, worded as VS Code words it: the cursor position and
 *  the valid range until a number is typed, then the jump the typed "line[:column]" makes. */
export function gotoLineItems(typed: string, info: { line: number; column: number; lines: number } | null): QuickPickItem[] {
	if (!info) return [{ label: 'Open a text editor first to go to a line.', value: '' }];
	const match = /^\s*(\d+)?(?:[:,](\d+)?)?\s*$/.exec(typed);
	const line = match?.[1] ? Number(match[1]) : null;
	const column = match?.[2] ? Number(match[2]) : null;
	if (line === null || !match) {
		return [{ label: `Current Line: ${info.line}, Character: ${info.column}. Type a line number between 1 and ${info.lines} to navigate to.`, value: '' }];
	}
	const target = Math.max(1, Math.min(info.lines, line));
	const label = column !== null
		? `Go to line ${target} and character ${column}.`
		: `Go to line ${target}.`;
	return [{ label, value: `line:${target}:${column ?? 1}` }];
}

/** The booted instance — the dev harness reaches the self-test suites through it
 *  (`registerSelfTestSuites` wants the live workbench; a second boot is not one). */
export let currentWorkbench: Workbench | null = null;

export function bootWorkbench(): Promise<void> {
	const workbench = new Workbench();
	currentWorkbench = workbench;
	return workbench.boot();
}
