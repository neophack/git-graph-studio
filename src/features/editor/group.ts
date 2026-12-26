// The EditorGroup class shell: fields, constructor and the group-lifetime methods
// stay here; every other method body lives in the concern files (open/tabs/
// breadcrumbs/navigate/dirty), typed against this class through ThisType and
// assigned onto the prototype by the module facade (index.ts) — one class, unchanged.

import type { EditorView } from '@codemirror/view';
import { loadMergeEditor, loadSnippetRegistry } from '../../platform/lazy';
import type { DefinitionSubject } from '../search';
import type { RelationRoot, WsSymbol } from '../search/types';
import type { RelationKind } from '../../platform/ipc/symbols';
import { SETTINGS_EVENT } from '../../platform/settings';
import { el, ViewProgressBar, type MenuEntry } from '../../platform/ui/index';
import { editorState } from './editorState';
import type { Editor, EditorInput, NavEntry } from './inputs';

export class EditorGroup {
	static nextId = 1;

	readonly groupId = EditorGroup.nextId++;

	readonly container: HTMLElement;

	readonly tabs: HTMLElement;

	readonly breadcrumbs: HTMLElement;

	readonly loading: ViewProgressBar;

	readonly editors: HTMLElement;

	readonly welcome: HTMLElement;

	readonly open: Editor[] = [];

	active: Editor | null = null;

	readonly mru: Editor[] = [];

	rootPath: string | null = null;

	readonly navHistory: NavEntry[] = [];

	navIndex = -1;

	navigating = false;

	openIntent = 0;

	showWelcome = true;

	locked = false;

	onToggleGroupLock: (() => void) | null = null;

	/** The tab menu's Split Up/Down/Left/Right: the area splits THIS group (the tab's own,
	 *  not the focused one) in the direction and takes the right-clicked editor with it. */
	onSplit: ((editor: Editor, direction: 'left' | 'right' | 'up' | 'down') => void) | null = null;

	onActiveChange: ((editor: { kind: EditorInput['kind']; id?: string; path?: string; languageName?: string; encoding?: string; eol?: 'lf' | 'crlf'; line: number; column: number; selected?: number; selections?: number } | null) => void) | null = null;

	onNavigationChange: (() => void) | null = null;

	onTabsChange: (() => void) | null = null;

	onFileSaved: ((path: string) => void) | null = null;

	onWillSaveFile: ((path: string, text: string) => Promise<{ startLine: number; startCharacter: number; endLine: number; endCharacter: number; newText: string }[]>) | null = null;

	onDocumentEdited: ((path: string, text: () => string) => void) | null = null;

	onDocumentClosed: ((path: string) => void) | null = null;

	onSaveProgress: ((progress: { written: number; total: number } | null) => void) | null = null;

	readonly autoSaveTimers = new Map<string, number>();

	readonly backupTimers = new Map<string, number>();

	onMergeResolved: (() => void) | null = null;

	onExternalFileChange: (() => void) | null = null;

	welcomeRenderer: ((container: HTMLElement) => void) | null = null;

	set renderWelcome(renderer: ((container: HTMLElement) => void) | null) {
		this.welcomeRenderer = renderer;
		if (this.active === null) this.update();
	}

	get renderWelcome(): ((container: HTMLElement) => void) | null {
		return this.welcomeRenderer;
	}

	renderHelp: ((help: 'welcome' | 'shortcuts', container: HTMLElement) => void) | null = null;

	renderSelfTest: ((container: HTMLElement) => void) | null = null;

	renderProviders: ((container: HTMLElement) => void | (() => void)) | null = null;

	extOverlayHost: ((placeholder: HTMLElement) => { host: HTMLElement; dispose: () => void }) | null = null;

	onFocus: (() => void) | null = null;

	onEditorClosed: ((editor: Editor) => void) | null = null;

	onOpenPreviewToSide: ((path: string) => void) | null = null;

	onOpenCustomEditor: ((viewType: string, path: string) => Promise<boolean>) | null = null;

	onRunInTerminal: ((path: string) => void) | null = null;

	onShowDefinition: ((subject: DefinitionSubject) => void) | null = null;

	readonly onSettingsChange = (event: Event): void => {
		this.refreshOutlines();
		// The event's detail is the changed setting's key (a string).
		const key = (event as CustomEvent).detail;
		if (key !== 'tabSize' && key !== 'wordWrap' || !editorState.cm) return;
		for (const editor of this.open) {
			if (editor.view) editorState.cm.reconfigureEditorSettings(editor.view);
			if (editor.merge?.a && editor.merge.b) {
				editorState.cm.reconfigureEditorSettings(editor.merge.a);
				editorState.cm.reconfigureEditorSettings(editor.merge.b);
			}
		}
	};

	constructor(container: HTMLElement) {
		this.container = container;
		container.classList.add('editor-group-container');
		// Any click inside the group makes it the focused one, before the click's own handling.
		container.addEventListener('mousedown', () => this.onFocus?.(), true);
		this.tabs = el('div', 'tabs-container');
		this.tabs.setAttribute('role', 'tablist');
		this.loading = new ViewProgressBar('overlay');
		this.breadcrumbs = el('div', 'breadcrumbs');
		this.editors = el('div', 'editors');
		this.welcome = el('div', 'welcome');
		container.append(this.tabs, this.loading.el, this.breadcrumbs, this.editors);
		this.editors.appendChild(this.welcome);
		this.tabs.addEventListener('wheel', (event) => {
			// A vertical wheel scrolls the strip horizontally, like VS Code.
			if (Math.abs(event.deltaY) > Math.abs(event.deltaX)) {
				this.tabs.scrollLeft += event.deltaY;
				event.preventDefault();
			}
		}, { passive: false });
		document.addEventListener(SETTINGS_EVENT, this.onSettingsChange);
		this.update();
	}

	dispose(): void {
		document.removeEventListener(SETTINGS_EVENT, this.onSettingsChange);
	}

	setRoot(rootPath: string | null): void {
		this.rootPath = rootPath;
		this.navHistory.length = 0;
		this.navIndex = -1;
		// The workspace's `*.code-snippets` join the completion's snippet set.
		void loadSnippetRegistry().then((snippets) => snippets.loadWorkspaceSnippets(rootPath));
		this.onNavigationChange?.();
		this.update();
	}

	get activeInput(): EditorInput | null {
		return this.active?.input ?? null;
	}

	get activeEditor(): Editor | null {
		return this.active;
	}

	get activeView(): EditorView | null {
		// A merge (diff) view exposes its modified pane as the working view, so the palette's
		// find/undo family and the status bar speak for the side the user edits — VS Code's
		// own diff editor behaves the same.
		return this.active?.view ?? this.active?.merge?.b ?? null;
	}

	get seedableView(): EditorView | null {
		return this.active?.view ?? this.active?.doc?.editorView ?? null;
	}

	openEditorIds(): string[] {
		return this.open.map((e) => e.id);
	}

	openIdsOfKind(kind: EditorInput['kind']): string[] {
		return this.open.filter((e) => e.input.kind === kind).map((e) => e.id);
	}

	openTabInputs(): { id: string; input: EditorInput }[] {
		return this.open.map((e) => ({ id: e.id, input: e.input }));
	}

	/** The tab strip as the extension host's Tabs API reports it (`window.tabGroups`). */
	tabSummary(): { activeId: string | null; tabs: { id: string; label: string; dirty: boolean; input: EditorInput }[] } {
		return { activeId: this.active?.id ?? null, tabs: this.open.map((e) => ({ id: e.id, label: e.label, dirty: e.dirty, input: e.input })) };
	}

	openFilePaths(): string[] {
		return this.open.flatMap((e) => (e.input.kind === 'file' ? [e.input.path] : []));
	}

	/** The working files behind this group's open diff tabs (the truncated watcher batch's
	 *  prefix pass over them — a diff follows its file like the file tabs do). */
	diffSavePaths(): string[] {
		return this.open.flatMap((e) => (e.input.kind === 'diff' && e.diffSavePath ? [e.diffSavePath] : []));
	}

	declare saveAll: () => Promise<void> ;

	declare hasDirtyEditors: () => boolean ;

	contentSummary(): { path: string; dirty: boolean; active: boolean }[] {
		const out: { path: string; dirty: boolean; active: boolean }[] = [];
		for (const editor of this.open) {
			const input = editor.input;
			const path = input.kind === 'file' || input.kind === 'markdown' || input.kind === 'history' ? input.path : null;
			if (path) out.push({ path, dirty: editor.dirty, active: editor === this.active });
		}
		return out;
	}

	declare openContent: (input: Extract<EditorInput, { kind: 'content' }>) => Promise<void> ;

	declare openFile: (path: string, options?: { line?: number; column?: number; inactive?: boolean; restore?: boolean; forceDefault?: boolean }) => Promise<void> ;

	declare tryMountFastView: (editor: Editor, parent?: HTMLElement, indexed?: boolean, onEdit?: () => void) => Promise<boolean>;

	declare tryMountDocEdit: (editor: Editor, parent?: HTMLElement) => Promise<boolean> ;

	declare swapFastToWholeEditor: (editor: Editor) => Promise<void> ;

	declare swapCanRawToText: (editor: Editor) => Promise<void> ;

	declare mountCanTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToCanRaw: (editor: Editor) => Promise<void> ;

	declare swapCsvToText: (editor: Editor) => Promise<void> ;

	declare mountCsvTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToCsv: (editor: Editor) => Promise<void> ;

	declare swapDbcToText: (editor: Editor) => Promise<void> ;

	declare mountDbcTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToDbc: (editor: Editor) => Promise<void> ;

	declare swapDevTreeToText: (editor: Editor) => Promise<void> ;

	declare mountDevTreeTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToDevTree: (editor: Editor) => Promise<void> ;

	declare swapPlistToText: (editor: Editor) => Promise<void> ;

	declare mountPlistTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToPlist: (editor: Editor) => Promise<void> ;

	declare swapEmbeddedToText: (editor: Editor) => Promise<void> ;

	declare mountEmbeddedTextForm: (editor: Editor) => Promise<void> ;

	declare swapTextToEmbedded: (editor: Editor) => Promise<void> ;

	declare mountStructuredTextForm: (editor: Editor, backButton: () => HTMLButtonElement, onBack: () => void, paneClass: string) => Promise<void> ;

	declare teardownForStructuredSwap: (editor: Editor) => Promise<void> ;

	declare openHex: (path?: string) => Promise<void>;

	declare openCanStats: (path: string) => void ;

	declare mountHexView: (editor: Editor, parent?: HTMLElement) => Promise<void> ;

	declare mountImagePreview: (editor: Editor) => Promise<void> ;

	declare mountMediaView: (editor: Editor) => Promise<void> ;

	declare openMarkdownPreview: (path?: string) => Promise<void>;

	/** The analysis index's status push: every open analysis page's build-progress line. */
	declare noteAnalysisStatus: (status: import('../../platform/ipc/analysis').AnalysisStatus | null) => void;

	declare openFileHistory: (path?: string) => Promise<void>;

	declare toggleBlame: () => Promise<void> ;

	declare toggleBlameInner: () => Promise<void> ;

	declare openDiffInner: (input: Extract<EditorInput, { kind: 'diff' }>) => Promise<void> ;

	declare openRevisionInner: (revision: string, path: string, title: string, repo?: string) => Promise<void> ;

	declare refreshPreviews: (path: string) => void ;

	readonly previewTimers = new Map<string, number>();

	declare refreshOutlines: () => void ;

	declare updateOutline: (editor: Editor) => void ;

	declare revealIn: (editor: Editor, line: number, column: number) => void ;

	declare onEdited: (editor: Editor) => void ;

	declare onWindowBlur: () => void ;

	declare onEditorBlur: (editor: Editor) => void ;

	declare restoreBackup: (path: string, contents: string) => Promise<boolean> ;

	declare reopenWithEncoding: (encoding: string) => Promise<void> ;

	declare saveWithEncoding: (encoding: string) => Promise<void> ;

	declare setEol: (eol: 'lf' | 'crlf') => void ;

	declare runEditorCommand: (command: import('./types').EditorCommandName) => void ;

	declare bufferAtSavedState: (editor: Editor) => boolean ;

	declare mountTextEditor: (editor: Editor, contents: string, parent?: HTMLElement) => Promise<void> ;

	declare openBinaryNoticeDiff: (input: Extract<EditorInput, { kind: 'diff' }>, intent?: number) => void ;

	declare openDiff: (input: Extract<EditorInput, { kind: 'diff' }>) => Promise<void> ;

	declare openLocalHexCompare: (left: string, right: string) => Promise<void> ;

	declare openHexCompare: (input: Extract<EditorInput, { kind: 'diff' }>, paths?: { left: string; right: string }, intent?: number) => Promise<void> ;

	declare openRevision: (revision: string, path: string, title: string, repo?: string) => Promise<void> ;

	declare openHelp: (help: 'welcome' | 'shortcuts') => void ;

	declare openSelfTest: () => void ;

	declare openProviders: () => void ;

	beginOpen(): number {
		return ++this.openIntent;
	}

	holdsIntent(intent: number | undefined): boolean {
		return intent === undefined || intent === this.openIntent;
	}

	declare add: (editor: Editor, activate?: boolean, intent?: number) => void;

	declare activateLast: () => void ;

	async attachMergeSupport(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.view) return;
		const { MergeToolbar } = await loadMergeEditor();
		const bar = el('div');
		editor.pane.prepend(bar);
		const toolbar = new MergeToolbar(bar);
		toolbar.onResolved = () => this.onMergeResolved?.();
		// Mark Resolved's own write bypassed the editor's save; the group's save settles the
		// dirty flag, the tab dot and the hot-exit backup afterwards (a byte-identical write).
		toolbar.onSave = () => void this.save(editor);
		toolbar.attach(editor.view, editor.input.path);
		editor.mergeToolbar = toolbar;
		// The toolbar's conflict ruler observes the pane; release it with the tab.
		const previousOnClose = editor.onClose;
		editor.onClose = () => {
			previousOnClose?.();
			toolbar.dispose();
		};
	}

	declare openFolderCompare: (input: Extract<EditorInput, { kind: 'folders' }>) => Promise<void> ;

	declare openSymbolDatabase: () => Promise<void> ;

	declare openAnalysisPage: (
		tool: import('../analysis').AnalysisToolId,
		folders?: string[]
	) => Promise<void> ;

	declare openCallTree: (symbol: WsSymbol) => Promise<void> ;

	declare openRelationTab: (root?: RelationRoot | null, relationKind?: RelationKind, tabKey?: string) => Promise<void> ;

	declare openExtPage: (
		input: Extract<EditorInput, { kind: 'extpage' }>,
		mount: (pane: HTMLElement) => (() => void) | void,
		iconSrc?: string | null
	) => Promise<void> ;

	declare openExtDetail: (
		input: Extract<EditorInput, { kind: 'extdetail' }>,
		mount: (pane: HTMLElement) => (() => void) | void
	) => void ;

	declare activate: (editor: Editor) => void ;

	declare canGoBack: () => boolean ;

	declare canGoForward: () => boolean ;

	declare goBack: () => void ;

	declare goForward: () => void ;

	declare navEntryOf: (editor: Editor) => NavEntry ;

	declare pushNav: (editor: Editor) => void ;

	declare navigate: (entry: NavEntry) => Promise<void> ;

	declare revealPosition: (view: EditorView, line: number, column: number) => void ;

	declare activateNext: (direction: 1 | -1) => void ;

	/** Ctrl+Tab / Ctrl+Shift+Tab: the most-recently-used editor walk (tabs.ts). */
	declare cycleMru: (direction: 1 | -1) => void ;

	declare moveOut: (editor: Editor) => Editor | null ;

	declare forget: (editor: Editor) => void ;

	declare activateSuccessor: (editor: Editor, index: number) => void ;

	declare moveIn: (editor: Editor) => void ;

	declare findEditor: (id: string) => Editor | null ;

	declare activateById: (id: string) => void ;

	declare renameById: (id: string, title: string) => boolean ;

	declare setIconSrc: (id: string, iconSrc: string) => boolean ;

	declare hasEditor: (id: string) => boolean ;

	declare editorForPath: (path: string) => Editor | null ;

	declare fileViewFor: (path: string) => EditorView | null ;

	declare saveByPath: (path: string) => Promise<boolean> ;

	declare closeById: (id: string) => boolean ;

	declare close: (editor?: Editor) => Promise<void>;

	declare dirtyLabels: () => string[] ;

	declare settleDirty: (choice: 'save' | 'discard') => Promise<boolean> ;

	declare closeAll: () => Promise<boolean> ;

	declare closeOthers: (keep: Editor) => Promise<void> ;

	declare closeToTheRight: (from: Editor) => Promise<void> ;

	declare closeSaved: () => Promise<void> ;

	declare save: (editor?: Editor | null) => Promise<void>;

	/** VS Code's Save As: a dialog picks the target, the buffer is written there and the
	 *  tab becomes the new file, clean (dirty.ts). */
	declare saveAs: (editor?: Editor | null) => Promise<void>;

	declare flashSavedTab: (editor: Editor) => void ;

	declare forgetBackup: (editor: Editor) => void ;

	declare reloadIfClean: (path: string) => Promise<void> ;

	/** The §7.3 save conflict: the disk moved under this tab's unsaved changes — the bar
	 *  (compare / use disk / keep mine) shows until one of the three settles it. */
	declare markSaveConflict: (path: string) => Promise<void> ;
	declare renderSaveConflictBar: (editor: Editor, file: import('../../platform/ipc/fs').FileContents) => void ;
	declare clearSaveConflict: (editor: Editor) => void ;
	declare flashReloadedTab: (editor: Editor) => void ;

	declare pathRenamed: (from: string, to: string) => void ;

	declare pathDeleted: (path: string) => Promise<void> ;

	declare toggleBookmarkAt: (editor: Editor, line: number) => void ;

	update(): void {
		this.onTabsChange?.();
		this.renderTabs();
		this.renderBreadcrumbs();
		this.welcome.hidden = this.active !== null || !this.showWelcome;
		if (this.active === null && this.showWelcome) {
			this.welcome.innerHTML = '';
			this.renderWelcome?.(this.welcome);
		} else if (this.active === null) {
			this.welcome.innerHTML = '';
		}
		this.emitActive();
	}

	emitActive(): void {
		if (!this.onActiveChange) return;
		if (!this.active) {
			this.onActiveChange(null);
			return;
		}
		let line = 1, column = 1, selected = 0, selections = 0;
		const view = this.active.view ?? this.active.merge?.b ?? null;
		if (this.active.doc) {
			// A windowed editor: the line number is offset by the window's first line.
			({ line, column, selected, selections } = this.active.doc.status());
		} else if (view) {
			const selection = view.state.selection;
			const head = selection.main.head;
			const lineInfo = view.state.doc.lineAt(head);
			line = lineInfo.number;
			column = head - lineInfo.from + 1;
			// The status bar's "(N selected)" / "N selections", as VS Code reports them.
			selections = selection.ranges.length;
			selected = selection.ranges.reduce((total, range) => total + (range.to - range.from), 0);
		}
		this.onActiveChange({
			kind: this.active.input.kind,
			id: this.active.id,
			path: this.active.input.kind === 'file' ? this.active.input.path : undefined,
			languageName: this.active.languageName,
			encoding: this.active.encoding,
			eol: this.active.eol,
			line,
			column,
			selected,
			selections
		});
	}

	declare tabMenu: (editor: Editor) => MenuEntry[] ;

	/** The tab's pin toggle (tabs.ts): the pinned tab renders the pin marker instead of the
	 *  close button, sorts ahead of the unpinned tabs, and every bulk close skips it. */
	declare togglePin: (editor: Editor) => void ;

	/** VS Code's Move into New Window: save, spawn a sibling instance with the file, close
	 *  the tab here (tabs.ts). */
	declare moveToNewWindow: (editor: Editor) => void ;

	declare attachTextServices: (editor: Editor) => void ;

	declare textMenu: (editor: Editor, pos: number | null, pane: EditorView | null) => MenuEntry[] ;

	declare goToDefinition: (editor?: Editor | null, pos?: number | null) => Promise<void>;

	declare peekDefinition: (editor?: Editor | null, pos?: number | null) => Promise<void> ;

	declare goToIndexedDefinition: (name: string, currentPath: string | null, view: EditorView) => Promise<boolean> ;

	/** The scope half of Go-to-Definition (navigate.ts): the enclosing function's own
	 *  parameter or local for the name at the cursor, over the live buffer. */
	declare goToScopeDefinition: (name: string, currentPath: string | null, view: EditorView, at: number) => Promise<boolean> ;

	declare pickDefinition: (defs: WsSymbol[], currentPath: string | null, view: EditorView) => Promise<boolean> ;

	declare jumpToDefinition: (target: WsSymbol, currentPath: string | null, view: EditorView) => Promise<boolean> ;

	declare findReferences: (editor?: Editor | null, pos?: number | null) => Promise<void>;

	declare openCallTreeAtCursor: (editor?: Editor | null, pos?: number | null) => Promise<void> ;

	declare gotoSymbolInFile: () => Promise<void> ;

	declare lineInfo: () => { line: number; column: number; lines: number } | null ;

	declare gotoLine: (line: number, column?: number) => void;

	declare cachedRead: (path: string) => Promise<string | null> ;

	declare renderTabs: () => void ;

	declare renderBreadcrumbs: () => void ;
}
