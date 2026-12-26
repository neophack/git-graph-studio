import type { Extension } from '@codemirror/state';
import type { EditorView } from '@codemirror/view';
import { mountAccessibleDiffViewer, PREVIEW_CAP as VIEWER_PREVIEW_CAP, type DiffViewerChange, type DiffViewerHandle } from './diffViewer';
import type { OverviewMark } from './editorExtras';
import type { TextDiffView } from './diffView';
import { type FileContents, type FileProbe, fileProbe, readFileBase64 } from '../../platform/ipc/fs';
import { discardTempBlob, materializeRevisionFile, readFileAt } from '../../platform/ipc/revision';
import { scmBlame, scmDiff, scmOpenDiff, type DiffHunkData, type LineDiffData } from '../../platform/ipc/scm';
import { symbolLookup, symbolMemberLookup, symbolScopeLookup } from '../../platform/ipc/symbols';
import { hasBookmark } from './bookmarks';
import { samePath, contextUri, defaultCustomEditorForFile, menuSection, resourceContext } from '../extensions';
import { loadAnalysisPages, loadCanViews, loadCallTree, loadDataViews, loadDbcView, loadDevTreeView, loadDumpViews, loadElfView, loadEmbeddedView, loadFileHistory, loadFolderCompare, loadHexCompare, loadDiffView, loadPlistView, loadRelationPage, loadSymbolDbView, loadTextEditor } from '../../platform/lazy';
import { imageMime, mediaMime, renderMarkdown } from '../../platform/markdown';
import type { BlameLine } from '../scm/types';
import type { RelationRoot, WsSymbol } from '../search/types';
import type { RelationKind } from '../../platform/ipc/symbols';
import { commands } from '../../platform/commands';
import { t, trText } from '../../platform/i18n';
import { basename, el, icon, joinPath, notify, relativeTo, type MenuEntry } from '../../platform/ui/index';
import { fileIcon, isCanLog, isCsvData, isDbcFile, isDevTreeFile, isDumpFile, isElfImage, isEmbeddedFile, isEmbeddedTextFile, isPlistFile } from '../../platform/fileIcons';
import { hook } from '../../platform/hooks';
import type { DiffSide } from './types';
import type { EditorCommandName } from './types';
import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import type { EditorGroup } from './group';
import { editorState } from './editorState';
import { attachScrollSync, notice, readFileRaw } from './shared';
import type { Editor, EditorInput } from './inputs';
import { ANALYSIS_PAGE_ICONS, ANALYSIS_PAGE_LABELS } from './inputs';
import type * as TextEditor from './textEditor';



export async function textEditor(): Promise<typeof TextEditor> {
	return (editorState.cm ??= await loadTextEditor());
}


export async function loadDocEdit(): Promise<typeof import('./docEditView')> {
	return (editorState.docEditModule ??= await import('./docEditView'));
}


/** Files past this size open in the windowed editable editor (`docEditView.ts`): the
 *  document lives in the backend's rope and the webview holds a window of lines, so editing
 *  a 100 MB log costs the same as editing a 10 KB one — with no upper size wall. Below it
 *  the full editor is snappier (its extras — minimap, folding, completion — all work).
 *  Minified files (few enormous lines) defeat the line window: a small one takes the full
 *  editor, a large one the read-only indexed view with its Edit button into the full
 *  editor. */
export const WINDOWED_EDIT_BYTES = 8 * 1024 * 1024;


/** Past this the fast viewer's Edit button refuses the swap to the whole-file editor: that
 *  editor holds the file as one JavaScript string, and V8 strings cap at 2²⁹ − 24
 *  characters — a byte past this margin would make the decode throw instead of edit. */
export const WHOLE_FILE_EDITOR_BYTES = 480 * 1024 * 1024;

/** How long after the last keystroke a Markdown preview follows its source. */
const PREVIEW_DELAY_MS = 300;




/** Below this width (px) a diff drops the side-by-side layout for a single-column inline view. */
const DIFF_SPLIT_MIN_WIDTH = 720;

/** The page-stack shells (the phone orientations and the portrait tablet,
 *  docs/remote-client-plan.md §6.3) read their diffs INLINE whatever the pane measures — a
 *  landscape phone's 850 px pane would otherwise split into two 400 px halves no one can
 *  read. The tablet landscape and the desktop browser keep the width rule. */
function diffInlineShell(): boolean {
	return typeof document !== 'undefined' && document.documentElement.hasAttribute('data-page-stack');
}

/** The writable file behind a diff side, if one backs it: an absolute local path stands as
 *  it is; a working-tree revision (`*`, repo-relative) resolves under the diff's repository
 *  — the same resolution `read_file_at` performs — falling back to the group's root for the
 *  open repository, which the requests name only when they mean another one. Revision and
 *  supplied-content sides have no writable file. */
function resolveDiffSavePath(side: DiffSide, repo: string | undefined, rootPath: string | null): string | null {
	if (side.content !== undefined || !side.exists) return null;
	if (side.local) return side.path;
	if (side.revision !== '*') return null;
	const root = repo ?? rootPath;
	return root ? joinPath(root, side.path) : null;
}


/** Every open Markdown preview, across groups: a source's edits refresh its preview wherever
 *  the preview tab lives, and the scroll sync finds its pair without caring which group
 *  holds either side. */
const markdownPreviews = new Set<Editor>();

/** Resolves a file's open editor across every group; the editor area, which owns them, sets
 *  itself as the resolver - a preview split to its own group still follows edits to the
 *  source that stayed behind in the original one. */
export const fileEditorResolver: { find: ((path: string) => Editor | null) | null } = { find: null };

/** While one side of a preview pair is scrolled programmatically (until this timestamp), the
 *  other side ignores the scroll events that causes - without the lock, the two scroll
 *  listeners would bounce each other forever. */
const syncLocks = new Map<string, number>();


/** The px offset from a scroller's top a synced scroll lands its target line at. */
const SYNC_TOP_OFFSET = 4;


/** The open concern of EditorGroup — assigned onto the prototype by the module facade. */
export const openMethods: ThisType<EditorGroup> = {
	async openContent(input: Extract<EditorInput, { kind: 'content' }>): Promise<void> {
		const intent = this.beginOpen();
		const existing = this.open.find((e) => e.input.kind === 'content' && e.input.id === input.id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input,
			id: 'content:' + input.id,
			label: input.title,
			iconClass: fileIcon(input.path || input.title),
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		const { EditorView, EditorState, baseExtensions, languageSlot, loadLanguage } = await textEditor();
		editor.languageName = 'Plain Text';
		editor.view = new EditorView({
			state: EditorState.create({
				doc: input.text,
				extensions: [baseExtensions(true, input.path || input.title), languageSlot.of([])]
			}),
			parent: editor.pane
		});
		const view = editor.view;
		void loadLanguage(input.path || input.title).then((language) => {
			if (editor.view !== view || !language) return;
			editor.languageName = language.name;
			view.dispatch({ effects: languageSlot.reconfigure(language.support) });
		});
		this.add(editor, true, intent);
	},

	async openFile(path: string, options: { line?: number; column?: number; inactive?: boolean; restore?: boolean; forceDefault?: boolean } = {}): Promise<void> {
		const endLoad = options.inactive ? () => undefined : this.loading.begin();
		try {
			const intent = this.beginOpen();
		// Any spelling of an open file reveals its tab (an extension's backslashed path is
		// the Explorer's forward-slashed one).
		const existing = this.open.find((e) => e.input.kind === 'file' && samePath(e.input.path, path));
		if (existing) {
			// `{inactive: true}` only asks that the tab exist — an already-open file takes it
			// without stealing the view (the remote mirror's sync opens this way), exactly
			// like `show()` gates the new-tab path below.
			if (!options.inactive) {
				this.activate(existing);
				if (options.line !== undefined) {
					// A jump into a line of a CAN log (a search hit) lands in the text form — the
					// raw frame view has no text lines to reveal.
					if (existing.canraw) void this.swapCanRawToText(existing).then(() => this.revealIn(existing, options.line!, options.column ?? 1));
					else this.revealIn(existing, options.line, options.column ?? 1);
				}
			}
			return;
		}
		const name = basename(path);
		// An installed extension declaring a default-priority custom editor for this file
		// (e.g. Office Viewer for .docx/.xlsx/.pptx/.pdf/.md) claims the open unless the
		// caller explicitly asked for the default editor, a specific line jump, or a
		// specialized built-in engineering viewer.
		if (!options.forceDefault && options.line === undefined && !options.inactive && !options.restore && this.onOpenCustomEditor && !isCanLog(name) && !isDumpFile(name) && !isDbcFile(name) && !isElfImage(name) && !isDevTreeFile(name) && !isEmbeddedFile(name) && !isPlistFile(name)) {
			const custom = defaultCustomEditorForFile(path);
			if (custom && (await this.onOpenCustomEditor(custom.viewType, path))) return;
		}
		const editor: Editor = {
			input: { kind: 'file', path },
			id: 'file:' + path,
			label: name,
			iconClass: fileIcon(name),
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		// `show` folds the ticket in: a stale open still adds its tab, but neither shows nor
		// reveals it — the user's last pick keeps the view.
		const show = () => !options.inactive && this.holdsIntent(intent);
		// An image opens in the image preview rather than as bytes in a text editor.
		if (imageMime(name)) {
			await this.mountImagePreview(editor);
			this.add(editor, show(), intent);
			return;
		}
		// A video/audio file opens in the media viewer (the player + the container-facts
		// panel) rather than a hex dump — the classification runs before the binary probe.
		if (mediaMime(name)) {
			await this.mountMediaView(editor);
			this.add(editor, show(), intent);
			return;
		}
		// A CAN trace (.blf / .asc) opens in the raw frame view: the backend parses in the
		// background while the viewport browses frames as they arrive. The statistics
		// analysis is a separate tab, opened from that view's Statistics button. A jump to a
		// text position (a search hit) opens the log's text form instead — that is where the
		// line exists.
		if (isCanLog(name)) {
			if (options.line !== undefined) {
				editor.languageName = 'Plain Text';
				editor.pane.classList.add('can-log');
				await this.mountCanTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				// The activation recorded the new editor at 1:1; note where it actually landed.
				if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
					this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
				}
				return;
			}
			editor.languageName = 'CAN Log';
			editor.iconClass = 'pulse';
			const { CanRawView } = await loadCanViews();
			editor.canraw = new CanRawView(path, {
				onAnalyze: () => this.openCanStats(path),
				onEditText: () => void this.swapCanRawToText(editor)
			});
			editor.pane.classList.add('can-log');
			editor.pane.appendChild(editor.canraw.root);
			editor.onClose = () => editor.canraw?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// A data file (.csv / .tsv) opens in the data table view: the backend sniffs the
		// shape and streams the rows in the background while the table browses, and the
		// plot reads the numeric columns back as series. A jump to a text position (a
		// search hit) opens the file's text form instead — that is where the line exists.
		if (isCsvData(name)) {
			if (options.line !== undefined) {
				editor.languageName = 'Plain Text';
				editor.pane.classList.add('csv-log');
				await this.mountCsvTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				// The activation recorded the new editor at 1:1; note where it actually landed.
				if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
					this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
				}
				return;
			}
			editor.languageName = 'CSV';
			const { CsvView } = await loadDataViews();
			editor.csv = new CsvView(path, {
				onEditText: () => void this.swapCsvToText(editor)
			});
			editor.pane.appendChild(editor.csv.root);
			editor.onClose = () => editor.csv?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// A Windows memory dump (.dmp / .mdmp) opens in the dump viewer: the backend
		// parses the minidump (streams, modules, memory map) at once and carves the dumped
		// memory for embedded files in the background while the list browses. A jump to a
		// text position has no meaning over carved bytes, so it keeps the dump form.
		if (isDumpFile(name)) {
			editor.languageName = 'Memory Dump';
			editor.iconClass = 'file-binary';
			const { DumpView } = await loadDumpViews();
			editor.dump = new DumpView(path, { onOpenPath: (extracted) => void this.openFile(extracted) });
			editor.pane.classList.add('can-log');
			editor.pane.appendChild(editor.dump.root);
			editor.onClose = () => editor.dump?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// A CAN database (.dbc) opens in the database view: the message list, the
		// signals of the picked frame and the decode panel. A jump to a text position
		// (a search hit) opens the file's text form instead.
		if (isDbcFile(name)) {
			if (options.line !== undefined) {
				editor.languageName = 'Plain Text';
				await this.mountDbcTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
					this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
				}
				return;
			}
			editor.languageName = 'DBC';
			const { DbcView } = await loadDbcView();
			editor.dbc = new DbcView(path, { onEditText: () => void this.swapDbcToText(editor) });
			editor.pane.appendChild(editor.dbc.root);
			editor.onClose = () => editor.dbc?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// An ELF image (.elf / .axf) opens in the inspector: the summary card, the
		// sections and the symbol table. A jump to a line has no meaning in a binary —
		// the ordinary binary path below serves it (the hex viewer).
		if (isElfImage(name) && options.line === undefined) {
			editor.languageName = 'ELF';
			const { ElfView } = await loadElfView();
			editor.elf = new ElfView(path);
			editor.pane.appendChild(editor.elf.root);
			editor.onClose = () => editor.elf?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// A device tree (.dts / .dtsi / .dtb) opens in the tree view — the source too,
		// with the Text button a click away; a jump to a text position opens the text
		// form (a .dtb's jump falls through to the binary path below).
		if (isDevTreeFile(name)) {
			if (options.line !== undefined) {
				if (name.toLowerCase().endsWith('.dtb')) {
					editor.languageName = 'Plain Text';
					await this.mountDevTreeTextForm(editor);
					const showNow = show();
					this.add(editor, showNow, intent);
					if (!showNow) return;
					this.revealIn(editor, options.line, options.column ?? 1);
					return;
				}
				editor.languageName = 'Plain Text';
				await this.mountDevTreeTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
					this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
				}
				return;
			}
			editor.languageName = 'Device Tree';
			const { DevTreeView } = await loadDevTreeView();
			const isBlob = name.toLowerCase().endsWith('.dtb');
			editor.devtree = new DevTreeView(path, isBlob ? {} : { onEditText: () => void this.swapDevTreeToText(editor) });
			editor.pane.appendChild(editor.devtree.root);
			editor.onClose = () => editor.devtree?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// An Apple Property List (.plist — XML or binary bplist00) opens in the Xcode-style
		// Plist Editor, with one-click swaps to Text or Hex; a jump to a specific line opens
		// the text form directly.
		if (isPlistFile(name)) {
			if (options.line !== undefined) {
				editor.languageName = 'XML';
				await this.mountPlistTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
					this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
				}
				return;
			}
			editor.languageName = 'Property List';
			const { PlistView } = await loadPlistView();
			editor.plist = new PlistView(path, {
				onDirtyChange: (dirty) => {
					editor.dirty = dirty;
					this.renderTabs();
				},
				onEditText: () => void this.swapPlistToText(editor),
				onOpenHex: () => void this.openHex(path)
			});
			editor.pane.classList.add('plist');
			editor.pane.appendChild(editor.plist.root);
			editor.onClose = () => editor.plist?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// Embedded engineering formats (.map, .hex/.srec/.uf2, .svd, .config/defconfig/Kconfig,
		// .itb/.its, .mf4/.mdf, .a2l, .pcap/.pcapng) open in the structured EmbeddedView.
		if (isEmbeddedFile(name)) {
			const hasText = isEmbeddedTextFile(name);
			if (options.line !== undefined && hasText) {
				editor.languageName = 'Plain Text';
				await this.mountEmbeddedTextForm(editor);
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				this.revealIn(editor, options.line, options.column ?? 1);
				return;
			}
			editor.languageName = 'Embedded';
			const { EmbeddedView } = await loadEmbeddedView();
			editor.embedded = new EmbeddedView(path, hasText ? { onEditText: () => void this.swapEmbeddedToText(editor) } : {});
			editor.pane.appendChild(editor.embedded.root);
			editor.onClose = () => editor.embedded?.dispose();
			this.add(editor, show(), intent);
			return;
		}
		// One small probe (the size and a binary sniff of the first bytes) routes the open
		// before any byte of the body is read: a binary file goes straight to the hex viewer,
		// and only an enormous text file (past what an editable document can hold) to the
		// fast viewer - neither is ever read whole here.
		let probe: FileProbe | null = null;
		try {
			probe = await fileProbe(path);
		} catch {
			probe = null; // `read_file` below reports the real error
		}
		if (probe?.binary) {
			await this.mountHexView(editor);
			this.add(editor, show(), intent);
			return;
		}
		// A large text file edits in the windowed editor — no size wall: the document lives
		// in the backend's rope (built in parallel chunks however big the file is) and the
		// webview holds one window of lines. A minified file (few enormous lines that defeat
		// line windows) opens in the read-only fast viewer instead, as does any document the
		// rope backend refuses — both still offer the whole-file editor through the view's
		// Edit button, and only when every editable surface refuses does the plain
		// read-and-mount path below take over.
		if (probe !== null && probe.size > hook('openThreshold')(WINDOWED_EDIT_BYTES)) {
			const offerWholeEditor = () => void this.swapFastToWholeEditor(editor);
			if (!probe.longLines && (await this.tryMountDocEdit(editor))) {
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				if (options.line !== undefined) {
					this.revealIn(editor, options.line, options.column ?? 1);
					// The activation recorded the new editor at 1:1; note where it actually landed.
					if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
						this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
					}
				}
				return;
			}
			if (await this.tryMountFastView(editor, editor.pane, true, offerWholeEditor)) {
				if (!probe.longLines) notify('info', t('viewer.readOnlyFallback') + basename(path));
				const showNow = show();
				this.add(editor, showNow, intent);
				if (!showNow) return;
				if (options.line !== undefined) this.revealIn(editor, options.line, options.column ?? 1);
				return;
			}
		}
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch (error) {
			// A session restore naming a file the disk lost (deleted, moved, an unmounted
			// drive) skips quietly: the restore prunes the path from the snapshot, and one
			// boot must not raise a sticky toast per vanished file.
			if (!options.restore) notify('error', String(error));
			return;
		}
		if (file.binary || file.contents === null) {
			// A binary file opens in the hex viewer (M3 3.7) rather than only a notice.
			await this.mountHexView(editor);
		} else {
			editor.encoding = file.encoding ?? 'utf8';
			editor.eol = file.eol ?? 'lf';
			await this.mountTextEditor(editor, file.contents);
			this.attachMergeSupport(editor);
			this.updateOutline(editor);
		}
		const showNow = show();
		this.add(editor, showNow, intent);
		if (!showNow) return;
		if (options.line !== undefined) {
			this.revealIn(editor, options.line, options.column ?? 1);
			// The activation recorded the new editor at 1:1; note where it actually landed.
			if (this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === editor.input) {
				this.navHistory[this.navIndex] = { input: editor.input, line: options.line, column: options.column ?? 1 };
			}
		}
		} finally {
			endLoad();
		}
	},







	async openHex(path?: string): Promise<void> {
		if (path === undefined) path = this.activeInput?.kind === 'file' ? this.activeInput.path : '';
		if (!path) return;
		const id = 'hex:' + path;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const editor: Editor = {
			input: { kind: 'hex', path },
			id,
			label: `Hex ${basename(path)}`,
			iconClass: 'file-binary',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		await this.mountHexView(editor);
		this.add(editor, true, intent);
	},

	openCanStats(path: string): void {
		const id = 'canlog:' + path;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input: { kind: 'canlog', path },
			id,
			label: `Stats ${basename(path)}`,
			iconClass: 'pulse',
			pane: el('div', 'editor-pane can-log'),
			dirty: false
		};
		editor.pane.appendChild(el('div', 'can-loading', ['Loading…']));
		this.add(editor);
		// The view's chunk lands after the tab is up; a tab closed meanwhile gets no view.
		void loadCanViews().then(({ CanLogView }) => {
			if (!this.open.includes(editor)) return;
			editor.canlog = new CanLogView(path);
			editor.onClose = () => editor.canlog?.dispose();
			editor.pane.replaceChildren(editor.canlog.root);
		});
	},



	async openMarkdownPreview(path?: string): Promise<void> {
		if (path === undefined) path = this.activeInput?.kind === 'file' ? this.activeInput.path : '';
		if (!path) return;
		const id = 'markdown:' + path;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const editor: Editor = {
			input: { kind: 'markdown', path },
			id,
			label: `Preview ${basename(path)}`,
			iconClass: 'open-preview',
			pane: el('div', 'editor-pane markdown-preview'),
			dirty: false
		};
		editor.languageName = 'Markdown';
		const pane = editor.pane;
		const article = el('article', 'extension-doc markdown-preview-body');
		pane.appendChild(article);
		const lock = () => syncLocks.set(path, Date.now() + 120);
		const locked = () => (syncLocks.get(path) ?? 0) > Date.now();
		// The preview's own path, read live: a rename of the file retargets this tab.
		const currentPath = () => (editor.input.kind === 'markdown' ? editor.input.path : path);
		const findSource = () => fileEditorResolver.find?.(currentPath())
			?? this.open.find((e) => e.input.kind === 'file' && e.input.path === currentPath())
			?? null;
		const blocks = () => Array.from(article.querySelectorAll<HTMLElement>('[data-line]'));
		// Preview → source: the last rendered block at (or above) the pane's top edge names
		// the source line to bring up.
		pane.addEventListener('scroll', () => {
			if (locked()) return;
			const view = findSource()?.view;
			if (!view) return;
			const paneTop = pane.getBoundingClientRect().top;
			let line: number | null = null;
			for (const block of blocks()) {
				if (block.getBoundingClientRect().top - paneTop > SYNC_TOP_OFFSET) break;
				line = Number(block.dataset.line);
			}
			if (line === null || Number.isNaN(line)) return;
			// The rendered lines are the doc at the last render: edits since then (the
			// re-render is debounced) may have shortened it - clamp to what exists.
			const coords = view.coordsAtPos(view.state.doc.line(Math.min(line + 1, view.state.doc.lines)).from);
			if (!coords) return;
			lock();
			view.scrollDOM.scrollTop += coords.top - view.scrollDOM.getBoundingClientRect().top - SYNC_TOP_OFFSET;
		});
		// Source → preview: attached to whichever editor currently holds the file, so a source
		// opened after the preview (or re-opened after a close) is picked up on the next render.
		let detachSourceScroll: (() => void) | null = null;
		let attachedScroller: HTMLElement | null = null;
		const attachSource = (source: Editor) => {
			const view = source.view;
			if (!view || view.scrollDOM === attachedScroller) return;
			detachSourceScroll?.();
			const handler = () => {
				if (locked() || !article.isConnected) return;
				const block = view.lineBlockAtHeight(view.scrollDOM.scrollTop + SYNC_TOP_OFFSET);
				const line = view.state.doc.lineAt(block.from).number - 1;
				let target: HTMLElement | null = null;
				for (const candidate of blocks()) {
					if (Number(candidate.dataset.line) > line) break;
					target = candidate;
				}
				if (!target) return;
				lock();
				pane.scrollTop += target.getBoundingClientRect().top - pane.getBoundingClientRect().top - SYNC_TOP_OFFSET;
			};
			view.scrollDOM.addEventListener('scroll', handler);
			attachedScroller = view.scrollDOM;
			detachSourceScroll = () => {
				view.scrollDOM.removeEventListener('scroll', handler);
				attachedScroller = null;
				detachSourceScroll = null;
			};
		};
		editor.onClose = () => {
			detachSourceScroll?.();
			markdownPreviews.delete(editor);
			syncLocks.delete(path);
		};
		editor.render = async () => {
			const source = findSource();
			if (source) attachSource(source);
			let text: string;
			if (source?.view) {
				text = source.view.state.doc.toString();
			} else {
				try {
					const file = await readFileRaw(currentPath());
					text = file.contents ?? '';
				} catch (error) {
					article.textContent = String(error);
					return;
				}
			}
			const folder = currentPath().slice(0, Math.max(0, currentPath().length - basename(currentPath()).length - 1));
			const rendered = await renderMarkdown(text, article, async (relative) => {
				const mime = imageMime(relative);
				if (!mime) return null;
				// A markdown link is spelled with forward slashes; the file system path is the folder's.
				const full = joinPath(folder, folder.includes('\\') ? relative.replaceAll('/', '\\') : relative);
				return readFileBase64(full).then((data) => `data:${mime};base64,${data}`, () => null);
			}, {
				// A relative link opens its file in the editor, resolved against this file's
				// folder; `#L<n>` (GitHub's line spelling) rides along as the target line.
				openRelative: (href) => {
					const hashAt = href.indexOf('#');
					const target = hashAt === -1 ? href : href.slice(0, hashAt);
					const hash = hashAt === -1 ? '' : href.slice(hashAt + 1);
					let clean = target;
					try {
						clean = decodeURIComponent(target);
					} catch {
						// A malformed %-escape keeps the raw form.
					}
					const segments: string[] = [];
					for (const segment of clean.split('/')) {
						if (segment === '' || segment === '.') continue;
						if (segment === '..') segments.pop();
						else segments.push(segment);
					}
					if (segments.length === 0) return;
					const full = joinPath(folder, segments.join(folder.includes('\\') ? '\\' : '/'));
					const line = /^L(\d+)$/.exec(hash);
					void this.openFile(full, line ? { line: Number(line[1]) } : undefined);
				}
			});
			if (!rendered) article.textContent = text;
		};
		await editor.render();
		markdownPreviews.add(editor);
		this.add(editor, true, intent);
	},

	async openFileHistory(path?: string): Promise<void> {
		if (path === undefined) path = this.activeInput?.kind === 'file' ? this.activeInput.path : '';
		if (!path || !this.rootPath) return;
		const id = 'history:' + path;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const { FileHistoryView } = await loadFileHistory();
		const editor: Editor = {
			input: { kind: 'history', path },
			id,
			label: `History ${basename(path)}`,
			iconClass: 'history',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		editor.history = new FileHistoryView(editor.pane, this.rootPath, relativeTo(this.rootPath, path));
		editor.history.onOpenDiff = (diff) => void this.openDiff({ kind: 'diff', ...diff });
		editor.history.onOpenRevision = (revision, relative, title) => void this.openRevision(revision, relative, title);
		this.add(editor, true, intent);
	},

	async toggleBlame(): Promise<void> {
		return this.loading.track(() => this.toggleBlameInner());
	},

	async toggleBlameInner(): Promise<void> {
		const editor = this.active;
		if (!editor || editor.input.kind !== 'file' || !editor.view || !this.rootPath || !editorState.cm) return;
		if (editor.blame) {
			editor.view.dispatch({ effects: editorState.cm.blameSlot.reconfigure([]) });
			editor.blame = false;
			return;
		}
		let lines: BlameLine[];
		try {
			lines = await scmBlame(relativeTo(this.rootPath, editor.input.path));
		} catch (error) {
			notify('error', `Blame failed: ${String(error)}`);
			return;
		}
		if (!editor.view || !Array.isArray(lines)) return;
		const { blameLabel } = await loadFileHistory();
		const now = Date.now();
		editor.view.dispatch({ effects: editorState.cm.blameSlot.reconfigure(editorState.cm.blameGutter(lines.map((line) => ({ label: blameLabel(line, now), title: `${line.hash.slice(0, 8)} ${line.summary}` })))) });
		editor.blame = true;
	},

	refreshPreviews(path: string): void {
		for (const editor of markdownPreviews) {
			if (editor.input.kind !== 'markdown' || editor.input.path !== path) continue;
			const timer = this.previewTimers.get(editor.id);
			if (timer !== undefined) window.clearTimeout(timer);
			this.previewTimers.set(editor.id, window.setTimeout(() => {
				this.previewTimers.delete(editor.id);
				void editor.render?.();
			}, PREVIEW_DELAY_MS));
		}
	},


	openBinaryNoticeDiff(input: Extract<EditorInput, { kind: 'diff' }>, intent?: number): void {
		const existing = this.open.find((e) => e.input.kind === 'diff' && e.input.id === input.id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input,
			id: 'diff:' + input.id,
			label: input.title,
			iconClass: 'diff',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		editor.pane.appendChild(el('div', 'diff-binary-notice', [t('diff.binaryNotice')]));
		this.add(editor, true, intent);
	},

	async openDiff(input: Extract<EditorInput, { kind: 'diff' }>): Promise<void> {
		return this.loading.track(() => this.openDiffInner(input));
	},

	async openDiffInner(input: Extract<EditorInput, { kind: 'diff' }>): Promise<void> {
		const intent = this.beginOpen();
		const existing = this.open.find((e) => e.input.kind === 'diff' && e.input.id === input.id);
		if (existing) {
			// Activate immediately so switching back to an open diff tab has zero wait,
			// then re-read clean sides in place if the disk changed.
			this.activate(existing);
			if (!existing.dirty) await existing.diffReload?.();
			return;
		}
		// Kick off async UI chunks and language loading immediately in parallel with
		// backend file/diff reads instead of waiting sequentially after reads finish.
		const name = basename(input.right.path || input.left.path);
		const modulesPromise = Promise.all([textEditor(), loadDiffView(), import('./editorProviderViews'), import('./editorExtras')]);
		const languagePromise = modulesPromise.then(([cm]) => cm.loadLanguage(name)).catch(() => null);
		// Explicit hex comparison (openLocalHexCompare synced across frontends) skips probing.
		if (input.hex) {
			await this.openHexCompare(input, undefined, intent);
			return;
		}
		// Two files on disk route through a cheap probe first: a binary on either side opens
		// the hex comparison, so a multi-gigabyte pair is never read whole only to be
		// refused as text.
		if (input.left.local && input.right.local) {
			const binary = (path: string) => fileProbe(path).then((probe) => probe.binary).catch(() => false);
			const [leftBinary, rightBinary] = await Promise.all([binary(input.left.path), binary(input.right.path)]);
			if (leftBinary || rightBinary) {
				await this.openHexCompare(input, undefined, intent);
				return;
			}
		}
		const read = async (side: DiffSide): Promise<FileContents> => {
			if (!side.exists) return { contents: '', binary: false, size: 0 };
			if (side.content !== undefined) return { contents: side.content, binary: false, size: side.content.length };
			if (side.local) return readFileRaw(side.path);
			try {
				return await readFileAt(side.revision, side.path, input.repo);
			} catch (error) {
				// A file missing on one side (deleted / added between the revisions) shows empty —
				// and only the backend's own absence wording ("does not exist in <revision>")
				// means that. Any other failure (a repository not found, a refused spawn) surfaces
				// as an error instead of passing as an empty side.
				if (String(error).includes('does not exist in')) return { contents: '', binary: false, size: 0 };
				throw error;
			}
		};
		const canSingleShot =
			!input.left.local &&
			!input.right.local &&
			input.left.content === undefined &&
			input.right.content === undefined;
		let left: FileContents, right: FileContents;
		let initialDiff: LineDiffData | null = null;
		let opened: Awaited<ReturnType<typeof scmOpenDiff>> = null;
		try {
			if (canSingleShot) {
				try {
					opened = await scmOpenDiff({
						repo: input.repo,
						left: { revision: input.left.revision, path: input.left.path, exists: input.left.exists },
						right: { revision: input.right.revision, path: input.right.path, exists: input.right.exists }
					});
				} catch (error) {
					// Fall back to read_file_at + scm_diff when the backend/mock does not expose scm_open_diff.
					if (!String(error).includes('unhandled invoke')) throw error;
				}
			}
			if (opened) {
				left = opened.left;
				right = opened.right;
				initialDiff = opened.diff;
			} else {
				[left, right] = await Promise.all([read(input.left), read(input.right)]);
			}
		} catch (error) {
			notify('error', String(error));
			return;
		}
		// A binary side that reached here was not a local-local pair (the probe above would
		// have routed it to the hex comparison already), so at least one side is a revision.
		// A Git Graph request opens the diff editor with the binary placeholder notice - the
		// extension opens the native diff editor, and that is what VS Code shows for binary
		// sides; the shell's own surfaces (Source Control, file history) open the hex
		// comparison, the bytes materialized to temp files it can stream.
		if (left.binary || right.binary) {
			if (input.binaryNotice === true) {
				this.openBinaryNoticeDiff(input, intent);
				return;
			}
			const resolve = (side: DiffSide): Promise<string> =>
				side.local ? Promise.resolve(side.path) : materializeRevisionFile(input.repo, side.exists ? side.revision : '', side.path);
			try {
				const [leftPath, rightPath] = await Promise.all([resolve(input.left), resolve(input.right)]);
				await this.openHexCompare(input, { left: leftPath, right: rightPath }, intent);
			} catch (error) {
				notify('error', String(error));
			}
			return;
		}
		// `name` already resolved above to kick off language loading in parallel.
		// VS Code's rule: the diff editor is editable when the modified side is a real file —
		// the working tree (a `*` revision resolved under the diff's repository) or a plain
		// local file — and read-only when both sides are revisions or supplied text (a staged
		// or committed compare edits nothing), or when either side is a gitlink submodule.
		const isSubmodule = Boolean(opened?.left.submodule || opened?.right.submodule);
		const savePath = (input.readOnly || isSubmodule) ? null : resolveDiffSavePath(input.right, input.repo, this.rootPath);
		const editor: Editor = {
			input,
			id: 'diff:' + input.id,
			label: input.title,
			iconClass: isSubmodule ? 'file-submodule' : 'diff',
			pane: el('div', 'editor-pane'),
			dirty: false,
			diffSavePath: savePath ?? undefined
		};
		// A writable right side carries the file's encoding and line endings, so the save
		// writes back exactly the shape the file was read with.
		editor.encoding = right.encoding ?? 'utf8';
		editor.eol = right.eol ?? 'lf';
		// The diff's ignore options: both texts are normalised before they reach the merge
		// view, and a toggle rebuilds it (the views are cheap to rebuild). An ignored
		// whitespace or case would make the shown text a rewrite of the file's own, so an
		// editable pane refuses them (the toggle below guards a dirty buffer).
		const ignore = { whitespace: false, case: false };
		const toolbar = el('div', 'diff-toolbar');
		let lastSplit = true;
		let rebuild: ((split: boolean) => void) | null = null;
		/** VS Code's diff editor keeps its actions in its title bar, in its order: the layout
		 *  toggle, the prev/next change arrows, the accessible viewer, Open File — then this
		 *  editor's extra ignore options. `manualSplit` (undefined = follow the pane width)
		 *  persists per tab for the diff's lifetime. */
		let manualSplit: boolean | undefined;
		/** The split view's base-side share in percent, dragged on the pane divider; null
		 *  until the first drag keeps the package's 50/50 flex. It rides the tab's rebuilds
		 *  (layout switch, ignore toggles, the width flip) and dies with the tab — the same
		 *  lifetime manualSplit has. */
		let splitRatio: number | null = null;
		/** The unchanged stretches between changes: shown whole by default (the toolbar
		 *  button folds them), the choice persisting per tab through the rebuilds a layout
		 *  switch or an ignore toggle makes. */
		let collapsedUnchanged = false;
		const counter = el('span', 'diff-count');
		/** Set once the diff's views exist (the text-diff branch below). */
		let stepChange: (direction: 1 | -1) => void = () => undefined;
		/** Set once the viewer can open (the text-diff branch below). */
		let toggleViewer: () => void = () => undefined;
		const stats = el('span', 'diff-stats');
		const layoutButton = el('button', 'action-btn toggle', [icon('arrow-both')]);
		layoutButton.title = 'Switch between side-by-side and inline view (follows the pane width until set)';
		layoutButton.addEventListener('click', () => {
			manualSplit = !lastSplit;
			rebuild?.(manualSplit);
		});
		toolbar.appendChild(layoutButton);
		const navButton = (iconName: string, title: string, direction: 1 | -1) => {
			const button = el('button', 'action-btn', [icon(iconName)]);
			button.title = title;
			button.addEventListener('click', () => stepChange(direction));
			toolbar.appendChild(button);
			return button;
		};
		navButton('arrow-up', 'Previous Change', -1);
		navButton('arrow-down', 'Next Change', 1);
		toolbar.appendChild(counter);
		const viewerButton = el('button', 'action-btn', [icon('list-flat')]);
		viewerButton.title = t('diff.action.accessibleViewer');
		viewerButton.addEventListener('click', () => toggleViewer());
		toolbar.appendChild(viewerButton);
		// VS Code's Open File action, present only where it has a file to open: the working
		// file behind the modified side. A committed/staged compare edits nothing and has none.
		if (savePath) {
			const openFileButton = el('button', 'action-btn', [icon('go-to-file')]);
			openFileButton.title = t('diff.action.openFile');
			openFileButton.addEventListener('click', () => void this.openFile(savePath));
			toolbar.appendChild(openFileButton);
		}
		// The unchanged-regions toggle: off, every line of both sides shows; on, the diff
		// view folds the long unchanged stretches between changes into "… N lines" bars.
		const collapseButton = el('button', 'action-btn toggle', [icon('collapse-all')]);
		collapseButton.title = t('diff.action.collapseUnchanged');
		collapseButton.addEventListener('click', () => {
			collapsedUnchanged = !collapsedUnchanged;
			collapseButton.classList.toggle('active', collapsedUnchanged);
			diffHandle?.setCollapse(collapsedUnchanged);
		});
		toolbar.appendChild(collapseButton);
		const toggle = (label: string, key: 'whitespace' | 'case') => {
			const button = el('button', 'action-btn toggle' + (ignore[key] ? ' active' : ''), [label]);
			button.title = label === 'Aa' ? 'Ignore case' : 'Ignore whitespace';
			button.addEventListener('click', () => {
				// Turning an ignore option on goes read-only (VS Code's own rule for its
				// inline ignores), which an unsaved buffer may not be discarded for — the
				// toggle waits for the save. The rebuild applies the read-only state, and
				// the backend answers the folded comparison with the new options.
				if (!ignore[key] && savePath && editor.dirty) {
					notify('info', t('diff.saveBeforeIgnore'));
					return;
				}
				ignore[key] = !ignore[key];
				button.classList.toggle('active', ignore[key]);
				rebuild?.(lastSplit);
				void requestHunks();
			});
			toolbar.appendChild(button);
		};
		toggle('Wh', 'whitespace');
		toggle('Aa', 'case');
		// VS Code's side headers: each pane carries its own slim label — `path (revision)` —
		// above it, injected into the merge view's pane wrappers on every render. A
		// local-file compare whose label equals the path shows the path alone; the label
		// word (Working Tree, Staged, Clipboard) resolves through the display table.
		const sideText = (side: DiffSide): string => side.label === side.path ? side.path : `${side.path} (${trText(side.label)})`;
		const sideHeader = (side: DiffSide): HTMLElement => el('div', 'diff-side-header', [sideText(side)]);
		editor.pane.appendChild(el('div', 'diff-header', [toolbar, stats]));
		editor.languageName = 'Plain Text';
		// Space-separated: shell.css bounds the diff host through the `.cm-merge-view`
		// class (flex sizing and the merge view's height bound) — a dotted single class
		// would leave the diff growing unbounded over the status bar.
		const host = el('div', 'editorState cm-merge-view');
		editor.pane.appendChild(host);
		// The text editor and the diff view are async chunks, loaded with the first diff —
		// with the workbench's quick-info hover beside them: a hovered #define shows its
		// value in the diff panes exactly as a text editor's does, and any other indexed
		// symbol its declaration — the group supplies root and the cached read; no open
		// root or unindexed name answers nothing, so the mount is unconditional. A clicked
		// location always opens a tab: a diff tab holds no file of its own.
		const [{ EditorView, baseExtensions, keymap, languageSlot }, { mountTextDiffView }, { symbolHoverExtension }, { attachOverviewRuler, chunkOverviewMarks, freezeEditorSupplements, positionRevertArrows }] = await modulesPromise;
		const diffPath = input.right.path || input.left.path;
		const diffExt = diffPath.split('.').pop() ?? '';
		const symbolHover = symbolHoverExtension({
			root: () => this.rootPath,
			lookup: (name) => symbolLookup(name),
			scopeLookup: diffExt ? (name, line, text) => symbolScopeLookup(name, line, text, diffExt) : undefined,
			memberLookup: diffExt ? (name, line, column, text) => symbolMemberLookup(name, line, column, text, diffExt) : undefined,
			read: (path) => this.cachedRead(path),
			open: (path, line) => void this.openFile(path, { line: line + 1, column: 1 })
		});
		// The language support, once loaded, so that a layout switch rebuilds an already
		// highlighted view instead of dropping back to Plain Text until the next open.
		let languageSupport: Extension | null = null;
		/** The change navigation's state: the hunks — the backend's git-computed changes
		 *  (`scm_open_diff` / `scm_diff`, the gix engine; the frontend never diffs) — which
		 *  one the cursor is in, and the +added/−deleted line statistics the header badge shows. */
		let hunks: readonly DiffHunkData[] = initialDiff?.hunks ?? [];
		let hunkStats: LineDiffData = initialDiff ?? { binary: false, hunks: [], additions: 0, deletions: 0 };
		let diffHandle: TextDiffView | null = null;
		/** The reader's place in the panes, remembered across the hidden spells a tab
		 *  switch puts the pane through: a display:none pane reads its scrollTop as 0
		 *  and clamps every write to the top, so the live values cannot carry a hidden
		 *  span — the panes' scroll events keep these current while visible, and the
		 *  show-again pass (the diff observer below) restores them. */
		let memTopA: number | null = null;
		let memTopB: number | null = null;
		/** The in-flight hunks request's sequence: only the newest answer applies (an
		 *  edit's debounced recompute supersedes the one before it). */
		let hunksSeq = 0;
		let hunksTimer: number | null = null;
		const rangesNow = (): { fromA: number; toA: number; fromB: number; toB: number }[] => diffHandle?.ranges() ?? [];
		/** The position the reader is looking at: the cursor while it stands inside the
		 *  viewport (a jump, a click or the landing put it there), the first visible line
		 *  once the reader scrolled away from it — the counter names the change being
		 *  looked at, not the one a cursor parked pages away still remembers. */
		const viewedPos = (view: EditorView): number => {
			const head = view.state.selection.main.head;
			const top = view.visibleRanges.length > 0 ? view.visibleRanges[0]!.from : view.viewport.from;
			return head >= top && head <= view.viewport.to ? head : top;
		};
		const at = (): number => {
			const view = editor.view ?? editor.merge?.b ?? null;
			if (!view) return 0;
			const probe = viewedPos(view);
			let index = 0;
			// The changes strictly at or before the probe: a probe ON a change's first line
			// is "in" that change (1/N for the first), not the next one.
			for (const range of rangesNow()) {
				if (range.toB <= probe) index++;
				else break;
			}
			return Math.min(index, hunks.length);
		};
		/** Applies a backend answer: the views repaint, the badge and the counter follow,
		 *  and the context menu's change ranges mirror for the concerns outside this
		 *  closure. */
		let answered = initialDiff !== null;
		const applyDiff = (answer: LineDiffData): void => {
			answered = true;
			hunkStats = answer;
			hunks = answer.hunks;
			diffHandle?.setDiff(hunks);
			refreshChangeInfo();
			jumpToFirstChange();
		};
		/** The open's landing (VS Code's diff editor opens at its first change): once, on
		 *  the first answer that finds the panes standing, the modified pane moves its
		 *  cursor to the first change and scrolls it in. Every later answer — an edit's
		 *  re-diff, the ignore toggles' re-ask, the watcher's re-read — keeps the reader's
		 *  place, and a comparison with no changes consumes the landing silently. An
		 *  answer that beat the first render waits: the render's own landing call below
		 *  finishes it the moment the panes stand. */
		let jumpPending = true;
		const jumpToFirstChange = (): void => {
			if (!jumpPending || !answered) return;
			const pane = editor.view ?? editor.merge?.b ?? null;
			if (!pane) return;
			jumpPending = false;
			if (hunks.length === 0) return;
			const first = rangesNow()[0];
			if (!first) return;
			const anchor = Math.min(first.fromB, pane.state.doc.length);
			// The scroll rides only where a real viewport stands (a hidden or unmeasured
			// pane has none — jsdom among them, where the effect's scroll machinery would
			// also poison the pane's own posAtCoords heuristic that the context menu reads).
			const effects = pane.scrollDOM.clientHeight > 0 ? [EditorView.scrollIntoView(anchor, { y: 'start', yMargin: 5 })] : [];
			pane.dispatch({ selection: { anchor }, effects });
			updateCounter();
		};
		/** Asks the backend for the diff of the two sides as they stand — the sides'
		 *  resolved texts ride along (they are what the panes show, and a revision read
		 *  re-run could answer bytes the panes never displayed), the ignore options with
		 *  them. The modified pane's own text is the right side: an unsaved buffer re-diffs
		 *  against its live edits without touching the disk, a clean one sends what it read. */
		const requestHunks = async (): Promise<void> => {
			const seq = ++hunksSeq;
			const buffer = editor.view?.state.doc.toString() ?? editor.merge?.b?.state.doc.toString();
			try {
				const answer = await scmDiff({
					repo: input.repo,
					left: { revision: input.left.revision, path: input.left.path, text: left.contents ?? '' },
					right: { revision: input.right.revision, path: input.right.path, text: buffer ?? right.contents ?? '' },
					ignoreWhitespace: ignore.whitespace || undefined,
					ignoreCase: ignore.case || undefined
				});
				if (seq !== hunksSeq || !this.open.includes(editor)) return;
				applyDiff(answer);
			} catch {
				// The sides still stand; the previous drawing stays until the next answer.
			}
		};
		/** The edits' re-diff: coalesced, so a burst of keystrokes asks the backend once. */
		const scheduleHunks = (): void => {
			if (hunksTimer !== null) return;
			hunksTimer = window.setTimeout(() => {
				hunksTimer = null;
				void requestHunks();
			}, 250);
		};
		const refreshChangeInfo = (): void => {
			editor.diffRanges = rangesNow();
			stats.innerHTML = '';
			if (hunks.length > 0) {
				const added = el('span', 'added', [`+${hunkStats.additions}`]);
				const removed = el('span', 'deleted', [`\u2212${hunkStats.deletions}`]);
				stats.append(added, removed, `${hunks.length} change${hunks.length === 1 ? '' : 's'}`);
				stats.title = `${hunkStats.additions} added, ${hunkStats.deletions} deleted lines across ${hunks.length} changes`;
			} else {
				stats.textContent = 'No changes';
				stats.title = 'The two sides are identical';
			}
			updateCounter();
			refreshOverviews();
			scheduleRevertArrows();
		};
		const updateCounter = (): void => {
			if (hunks.length === 0) {
				counter.textContent = '';
				return;
			}
			counter.textContent = `${Math.min(at() + 1, hunks.length)} / ${hunks.length}`;
		};
		/** Jump to the previous/next change (Xcode's version editor arrows): the modified
		 *  pane's selection moves to the change's first line and the pane scrolls it in. */
		stepChange = (direction: 1 | -1): void => {
			const view = editor.view ?? editor.merge?.b ?? null;
			const ranges = rangesNow();
			if (!view || ranges.length === 0) return;
			// The arrows step from what the reader is looking at — a view scrolled away
			// from the parked cursor steps from the view, the same anchor the counter reads.
			const probe = viewedPos(view);
			const next = ranges.find((range) => range.fromB > probe);
			const index = direction === 1
				? ranges.indexOf(next!) === -1 ? ranges.length - 1 : ranges.indexOf(next!)
				: (() => {
					let at = ranges.length - 1;
					while (at >= 0 && ranges[at]!.fromB >= probe) at--;
					return Math.max(at, 0);
				})();
			const anchor = Math.min(ranges[index]!.fromB, view.state.doc.length);
			view.dispatch({ selection: { anchor }, effects: EditorView.scrollIntoView(anchor, { y: 'center' }) });
			updateCounter();
		};
		// The accessible diff viewer (module 6's diffViewer, VS Code's F7 surface): the
		// change list as an overlay, each row jumping to its change. F7 opens it and walks
		// it while it is open; Escape closes; Enter jumps and closes.
		let viewer: DiffViewerHandle | null = null;
		const jumpToChunk = (index: number): void => {
			const view = editor.view ?? editor.merge?.b ?? null;
			if (!view || index >= hunks.length) return;
			const anchor = Math.min(rangesNow()[index]?.fromB ?? 0, view.state.doc.length);
			view.dispatch({ selection: { anchor }, effects: EditorView.scrollIntoView(anchor, { y: 'center' }) });
			updateCounter();
		};
		const viewerChanges = (): DiffViewerChange[] => {
			// The hunks carry their own lines, so the rows read straight off the backend's
			// answer — no document walk here.
			return hunks.map((hunk) => {
				const deletedLines = hunk.lines.filter((line) => line.kind === 'deleted').map((line) => line.text);
				const addedLines = hunk.lines.filter((line) => line.kind === 'added').map((line) => line.text);
				const preview = [
					...deletedLines.slice(0, VIEWER_PREVIEW_CAP).map((text) => ({ text, kind: 'del' as const })),
					...addedLines.slice(0, VIEWER_PREVIEW_CAP).map((text) => ({ text, kind: 'add' as const })),
				];
				return {
					added: hunk.newLines,
					deleted: hunk.oldLines,
					preview,
					hidden: Math.max(deletedLines.length - VIEWER_PREVIEW_CAP, 0) + Math.max(addedLines.length - VIEWER_PREVIEW_CAP, 0),
				};
			});
		};
		const openViewer = (): void => {
			if (viewer) return;
			viewer = mountAccessibleDiffViewer(host, viewerChanges, {
				initial: Math.min(at(), Math.max(hunks.length - 1, 0)),
				jump: jumpToChunk,
				onClose: () => {
					viewer = null;
					(editor.view ?? editor.merge?.b)?.focus();
				},
			});
		};
		toggleViewer = () => {
			if (viewer) viewer.close();
			else openViewer();
		};
		// VS Code's diff-editor keys: F7 / Shift+F7 open and walk the accessible viewer.
		const diffKeys = keymap.of([{
			key: 'F7',
			run: () => {
				if (viewer) viewer.navigate(1);
				else openViewer();
				return true;
			},
			shift: () => {
				if (viewer) viewer.navigate(-1);
				else openViewer();
				return true;
			},
		}]);
		// The side-by-side panes' scroll coupling (attachScrollSync), torn down with each
		// rebuild so no mirror survives onto destroyed views.
		let detachScrollSync: (() => void) | null = null;
		// The overview rulers (the green/red scrollbar change map), likewise rebuilt per
		// layout and refreshed whenever a pane's edits move the changes.
		let overviews: { refresh: () => void; detach: () => void }[] = [];
		const refreshOverviews = (): void => {
			for (const overview of overviews) overview.refresh();
		};
		const detachOverviews = (): void => {
			for (const overview of overviews) overview.detach();
			overviews = [];
		};
		// The split view's revert arrows follow the panes' scroll (positionRevertArrows):
		// one rAF-deduped pass per scroll and per edit, detached with each rebuild.
		let detachRevertArrows: (() => void) | null = null;
		let arrowsQueued = false;
		const scheduleRevertArrows = (): void => {
			if (arrowsQueued) return;
			arrowsQueued = true;
			requestAnimationFrame(() => {
				arrowsQueued = false;
				const column = host.querySelector<HTMLElement>('.cm-merge-revert');
				if (column && editor.merge?.a) positionRevertArrows(column, editor.merge.a, editor.merge.ranges());
			});
		};
		// Wide panes get the classic side-by-side view; narrow ones a single-column inline
		// view - unless the layout button pinned one. A ResizeObserver rebuilds the editors
		// whenever the pane crosses the threshold. The right side is the editable one (VS
		// Code's rule); the rebuilds a layout switch triggers carry an unsaved buffer over,
		// so a toggle never wipes what the user typed.
		const render = (split: boolean) => {
			lastSplit = split;
			// The viewer overlays the panes this render replaces — it leaves first, so no
			// stale panel survives a layout switch or a follow-the-file rebuild.
			viewer?.close();
			// The reader's place across a rebuild: the watcher's re-read, the layout switch
			// and the ignore toggles re-mount the panes wholesale, and a bare rebuild parks
			// them at the file head. The live offsets carry over while the pane stands
			// measurable; the memory serves the rebuilds that start while it is hidden — a
			// display:none pane reads every scrollTop as 0 — so a zero live read defers to
			// whatever the panes' scroll events last remembered (null before any scroll,
			// which is the top and needs no restore either).
			const pickTop = (live: number | null, mem: number | null): number | null =>
				live === null || live === 0 ? mem ?? live : live;
			const keepTopA = pickTop(editor.merge?.a?.scrollDOM.scrollTop ?? null, memTopA);
			const keepTopB = pickTop(
				editor.merge?.b?.scrollDOM.scrollTop ?? editor.view?.scrollDOM.scrollTop ?? null,
				memTopB,
			);
			const buffer = editor.dirty ? editor.view?.state.doc.toString() ?? editor.merge?.b?.state.doc.toString() : undefined;
			detachScrollSync?.();
			detachScrollSync = null;
			detachRevertArrows?.();
			detachRevertArrows = null;
			detachOverviews();
			// The split's handle owns both panes; the unified layout's lone editor is
			// `editor.view` and its handle stays merge-less, so exactly one branch destroys.
			editor.merge?.destroy();
			editor.merge = undefined;
			editor.view?.destroy();
			editor.view = undefined;
			diffHandle = null;
			if (hunksTimer !== null) {
				window.clearTimeout(hunksTimer);
				hunksTimer = null;
			}
			host.textContent = '';
			editor.pane.classList.toggle('diff-inline', !split);
			// Ignoring whitespace or case no longer rewrites the shown text — the backend
			// folds the comparison instead — but the editable rule stays (the toggle guards
			// a dirty buffer, and a clean pane loses nothing by going read-only).
			const editable = savePath !== null && !ignore.whitespace && !ignore.case;
			// The modified pane's extensions: the counter rides every layout; an editable
			// pane tracks the dirty mark against its saved baseline and takes Ctrl+S. No
			// minimap on either diff pane — the plain scrollbar with the change map over
			// its inner edge is VS Code's diff shape (file compare and git compare alike).
			const bExtensions = [
				...baseExtensions(!editable, '', { minimap: false }),
				languageSlot.of(languageSupport ?? []),
				diffKeys,
				// Both panes hover macros: the base side is read-only but a hover is a read,
				// and the inline layout's single editor reuses this list.
				symbolHover,
				EditorView.updateListener.of((update) => {
					// An edit moves the changes: the decorations map through it at once, and
					// the debounced backend answer replaces them wholesale when it lands.
					if (update.docChanged) scheduleHunks();
					if (update.selectionSet || update.viewportChanged || update.docChanged) updateCounter();
					if (update.docChanged || update.geometryChanged) refreshOverviews();
					if (update.docChanged || update.geometryChanged || update.viewportChanged) scheduleRevertArrows();
					if (editable && update.docChanged) {
						const dirty = !this.bufferAtSavedState(editor);
						if (dirty !== editor.dirty) {
							editor.dirty = dirty;
							this.renderTabs();
						}
					}
					if (update.selectionSet || update.docChanged) this.emitActive();
				}),
				...(editable ? [keymap.of([{ key: 'Mod-s', run: () => (void this.save(editor), true) }])] : [])
			];
			// VS Code's per-change revert: the modified pane's change rewrites with the
			// base side's lines (a side that never edits has nothing to revert).
			const revertHunk = (index: number): void => {
				const view = diffHandle?.b ?? null;
				const range = rangesNow()[index];
				const hunk = hunks[index];
				if (!view || !range || !hunk) return;
				const deleted = hunk.lines.filter((line) => line.kind === 'deleted').map((line) => line.text);
				// The span's own trailing break rides along, so the replacement keeps the
				// line count the base side had exactly. The hunk can be the previous answer
				// while the base pane already shows a re-read (shorter) document — clamp the
				// line the way hunkSpan does; an out-of-range doc.line throws a RangeError.
				const aDoc = diffHandle?.a?.state.doc;
				const lastOldLine = aDoc === undefined ? 0 : Math.min(hunk.oldStart + hunk.oldLines - 1, aDoc.lines);
				const trailingBreak = aDoc !== undefined && hunk.oldLines > 0 && range.toA > aDoc.line(lastOldLine).to;
				view.dispatch({ changes: { from: range.fromB, to: range.toB, insert: deleted.join('\n') + (deleted.length > 0 && trailingBreak ? '\n' : '') } });
			};
			if (split) {
				diffHandle = editor.merge = mountTextDiffView(host, {
					split: true,
					leftDoc: left.contents ?? '',
					rightDoc: buffer ?? right.contents ?? '',
					hunks,
					collapse: collapsedUnchanged,
					aExtensions: [...baseExtensions(true), languageSlot.of(languageSupport ?? []), diffKeys, symbolHover, EditorView.updateListener.of((update) => { if (update.selectionSet || update.viewportChanged || update.docChanged) updateCounter(); if (update.geometryChanged || update.viewportChanged || update.docChanged) scheduleRevertArrows(); })],
					bExtensions,
					revert: editable ? { onRevert: revertHunk } : undefined
				});
				// VS Code's side headers, one over each pane (the pane wrappers take the
				// label above their editor).
				const wraps = host.querySelectorAll('.cm-mergeViewEditor');
				wraps[0]?.insertBefore(sideHeader(input.left), wraps[0].firstChild);
				wraps[1]?.insertBefore(sideHeader(input.right), wraps[1].firstChild);
				detachScrollSync = attachScrollSync(editor.merge.a!, editor.merge.b!);
				// The arrows ride the panes' scroll: the column repositions them only in
				// document coordinates, which this layout's standing column needs translated.
				editor.merge.a!.scrollDOM.addEventListener('scroll', scheduleRevertArrows);
				editor.merge.b!.scrollDOM.addEventListener('scroll', scheduleRevertArrows);
				detachRevertArrows = () => {
					editor.merge?.a?.scrollDOM.removeEventListener('scroll', scheduleRevertArrows);
					editor.merge?.b?.scrollDOM.removeEventListener('scroll', scheduleRevertArrows);
				};
				scheduleRevertArrows();
				// VS Code's draggable divider: a sash between the panes whose drag sets the
				// base side's flex-basis percent (splitRatio, above — the wrapper's inline flex
				// is rewritten on every rebuild that carries a dragged ratio; until the first
				// drag the package's 50/50 grow stands). Moves are coalesced to one layout per
				// frame, like the workbench's own sashes; the per-frame supplements (minimap,
				// sticky stack, overview rulers — each a reflow-forcing redraw per resize) are
				// frozen for the drag and redrawn once on release, and pointer capture keeps
				// the editors' own mousemove measuring (hover positioning) out of the drag.
				const wrapA = editor.merge.a!.dom.parentElement;
				const wrapB = editor.merge.b!.dom.parentElement;
				const row = wrapB?.parentElement ?? null;
				if (wrapA && row) {
					const sash = el('div', 'cm-diff-sash');
					sash.addEventListener('mousedown', (event) => {
						event.preventDefault();
						if (typeof PointerEvent !== 'undefined' && typeof sash.setPointerCapture === 'function') {
							try { sash.setPointerCapture((event as PointerEvent).pointerId); } catch { /* a plain mouse, or jsdom */ }
						}
						const bounds = row.getBoundingClientRect();
						const ratioAt = (x: number): number => Math.min(85, Math.max(15, ((x - bounds.left) / bounds.width) * 100));
						const apply = (x: number): void => {
							splitRatio = ratioAt(x);
							wrapA.style.flex = `0 0 ${splitRatio}%`;
						};
						sash.classList.add('dragging');
						document.body.classList.add('resizing');
						document.body.style.cursor = 'ew-resize';
						freezeEditorSupplements(true);
						let latest = event.clientX;
						let pending = 0;
						const raf = window.requestAnimationFrame?.bind(window) ?? ((callback: () => void) => window.setTimeout(callback, 16));
						const move = (e: MouseEvent): void => {
							latest = e.clientX;
							if (pending) return;
							pending = raf(() => {
								// The reset is the coalescing: a truthy pending would drop every later
								// move, and the panes would freeze after the first frame — resizing
								// once per drag, jumping to the pointer only on release.
								pending = 0;
								apply(latest);
							});
						};
						const up = (): void => {
							if (pending) { window.cancelAnimationFrame?.(pending); pending = 0; }
							apply(latest);
							document.removeEventListener('mousemove', move);
							document.removeEventListener('mouseup', up);
							freezeEditorSupplements(false);
							sash.classList.remove('dragging');
							document.body.classList.remove('resizing');
							document.body.style.cursor = '';
						};
						document.addEventListener('mousemove', move);
						document.addEventListener('mouseup', up);
					});
					row.insertBefore(sash, wrapB);
					if (splitRatio !== null) wrapA.style.flex = `0 0 ${splitRatio}%`;
				}
					const chunks = (): { fromA: number; toA: number; fromB: number; toB: number }[] => editor.merge!.ranges();
					overviews.push(
						attachOverviewRuler(editor.merge.a!, () => chunkOverviewMarks(chunks(), 'a', editor.merge!.a!.state.doc)),
						attachOverviewRuler(editor.merge.b!, () => chunkOverviewMarks(chunks(), 'b', editor.merge!.b!.state.doc))
					);
			} else {
				// The unified layout: one editor over the modified text, the backend hunks'
				// deleted lines riding the view's block widgets above their new positions.
				// `editor.merge` stays unset — the lone editor is `editor.view` (which the
				// generic teardown destroys), and the closures reach the handle directly.
				diffHandle = mountTextDiffView(host, {
					split: false,
					leftDoc: left.contents ?? '',
					rightDoc: buffer ?? right.contents ?? '',
					hunks,
					collapse: collapsedUnchanged,
					aExtensions: [],
					bExtensions
				});
				editor.view = diffHandle.b ?? undefined;
				if (!editor.view) return;
				// The inline view's one side header sits over the single editor (VS Code's
				// unified diff keeps the modified file's label above it).
				host.insertBefore(sideHeader(input.right), editor.view!.dom);
				// The inline view's ruler: green at the insertions, red at each deletion's
				// landing point, read off the backend's hunks on every refresh.
				const inlineMarks = (): OverviewMark[] => {
					const doc = editor.view!.state.doc;
					const marks: OverviewMark[] = [];
					const added = 'var(--vscode-editorGutter-addedBackground)';
					const deleted = 'var(--vscode-editorGutter-deletedBackground)';
					for (const range of rangesNow()) {
						if (range.toB > range.fromB) {
							marks.push({
								from: doc.lineAt(range.fromB).number,
								to: doc.lineAt(Math.max(range.toB - 1, range.fromB)).number,
								color: added,
							});
						}
						// A deletion's base-side span is empty: its anchor names the line the
						// deleted block sits above, and the ruler paints it red there.
						if (range.toA === range.fromA) {
							const line = doc.lineAt(Math.min(range.fromB, doc.length)).number;
							marks.push({ from: line, to: line, color: deleted });
						}
					}
					return marks;
				};
				overviews.push(attachOverviewRuler(editor.view, inlineMarks));
			}
			refreshOverviews();
			// The place carries over (see the capture above): the write runs after the new
			// views' first flush, so CodeMirror's measure pass never reads a half-restored
			// scroller. First render has no previous panes — nothing to carry.
			const restoreTop = (view: EditorView | null | undefined, top: number | null): void => {
				if (!view || top === null) return;
				view.requestMeasure({ read: () => null, write: () => { view.scrollDOM.scrollTop = top; } });
			};
			restoreTop(editor.merge?.a, keepTopA);
			restoreTop(editor.merge?.b ?? editor.view, keepTopB);
			// The panes' scroll events feed the place memory (memTopA/B above) and re-read
			// the counter: a scroll names new content being viewed that a cursor parked
			// elsewhere never moves to. Pane A drives pane B through the scroll sync,
			// whose write lands as pane B's own scroll event — this one listener on the
			// counter's reference pane covers both.
			const followPane = editor.view ?? editor.merge?.b ?? null;
			followPane?.scrollDOM.addEventListener('scroll', () => {
				if (editor.merge?.a) memTopA = editor.merge.a.scrollDOM.scrollTop;
				if (followPane) memTopB = followPane.scrollDOM.scrollTop;
				updateCounter();
			});
			jumpToFirstChange();
			if (editable) {
				// The saved baseline is the loaded text — kept across a rebuild (an unsaved
				// buffer must stay dirty against it), replaced by the buffer itself when clean.
				const pane = editor.view ?? editor.merge?.b;
				if (pane && (!editor.dirty || editor.savedDoc === undefined)) {
					editor.savedDoc = pane.state.doc;
					editor.savedEol = editor.eol;
					editor.savedEncoding = editor.encoding;
				}
				editor.dirty = !this.bufferAtSavedState(editor);
				this.renderTabs();
			}
			refreshChangeInfo();
			if (this.active === editor) this.emitActive();
		};
		rebuild = render;
		// The diff follows its file, the way VS Code's diff editor does: a watcher batch
		// naming the working file (or the row's second click on this tab) re-reads both
		// sides and rebuilds. A dirty buffer is never touched, and an unchanged re-read —
		// this save's own watcher echo among them — skips the rebuild, keeping the cursor.
		editor.diffReload = async (): Promise<boolean> => {
			if (editor.dirty || !this.open.includes(editor)) return false;
			let newLeft: FileContents, newRight: FileContents;
			try {
				[newLeft, newRight] = await Promise.all([read(input.left), read(input.right)]);
			} catch {
				return false; // a side vanished mid-read — the shown contents stay
			}
			// The reads were async: the tab may have closed or dirtied meanwhile.
			if (editor.dirty || !this.open.includes(editor)) return false;
			if (newLeft.contents === left.contents && newRight.contents === right.contents) return false;
			left = newLeft;
			right = newRight;
			editor.encoding = right.encoding ?? editor.encoding;
			editor.eol = right.eol ?? editor.eol;
			render(lastSplit);
			void requestHunks();
			return true;
		};
		// Attach services and mount the pane first so `host.clientWidth` is measurable
		// immediately on real layouts (avoiding an extra 16ms rAF delay before first paint).
		this.attachTextServices(editor);
		this.add(editor, true, intent);
		let split: boolean | undefined;
		if (this.open.includes(editor) && host.clientWidth > 0) {
			split = manualSplit ?? (!diffInlineShell() && host.clientWidth >= DIFF_SPLIT_MIN_WIDTH);
			lastSplit = split;
			render(split);
		} else {
			// Hidden pane or layout-less test DOM (jsdom): wait one frame to mount.
			requestAnimationFrame(() => {
				if (!this.open.includes(editor) || editor.view !== undefined || editor.merge !== undefined) return;
				split = manualSplit ?? (!diffInlineShell() && (host.clientWidth === 0 || host.clientWidth >= DIFF_SPLIT_MIN_WIDTH));
				lastSplit = split;
				render(split);
			});
		}
		/** A hidden pane (its tab switched away) reads zero wide — no layout opinion. The
		 *  flag carries the hidden spell so the return pass puts the reader's place back
		 *  before any width-driven flip rebuilds the panes under it: the flip the old
		 *  zero-width reading forced here rebuilt the views while unmeasurable, and a
		 *  hidden pane clamps every scroll write to the top — the tab came back parked on
		 *  the first change, wherever the reader had scrolled. */
		let hiddenPane = false;
		editor.diffObserver = new ResizeObserver(() => {
			if (host.clientWidth === 0) {
				hiddenPane = true;
				return;
			}
			if (hiddenPane) {
				hiddenPane = false;
				// The panes stood through the hide: put the remembered place back — a
				// display:none pane may have lost its scroll — and re-read the counter
				// against the view the reader returns to.
				const restore = (view: EditorView | null, top: number | null): void => {
					if (!view || top === null) return;
					view.requestMeasure({ read: () => null, write: () => { view.scrollDOM.scrollTop = top; } });
				};
				restore(editor.merge?.a ?? null, memTopA);
				restore(editor.view ?? editor.merge?.b ?? null, memTopB);
				updateCounter();
			}
			// A pinned layout stays; the pane width only rules until the user chooses.
			if (manualSplit !== undefined) return;
			const want = !diffInlineShell() && host.clientWidth >= DIFF_SPLIT_MIN_WIDTH;
			if (want !== split) {
				split = want;
				lastSplit = want;
				render(want);
			}
		});
		editor.diffObserver.observe(host);
		// Only fetch hunks separately if the single-shot `scm_open_diff` path was not used.
		if (initialDiff === null) void requestHunks();
		void languagePromise.then((language) => {
			if (!language) return;
			languageSupport = language.support;
			editor.languageName = language.name;
			const effect = languageSlot.reconfigure(language.support);
			if (editor.merge?.a && editor.merge.b) {
				editor.merge.a.dispatch({ effects: effect });
				editor.merge.b.dispatch({ effects: effect });
			}
			if (editor.view) editor.view.dispatch({ effects: effect });
			this.emitActive();
		});
	},

	async openLocalHexCompare(left: string, right: string): Promise<void> {
		const input: Extract<EditorInput, { kind: 'diff' }> = {
			kind: 'diff',
			id: `paths:${left}::${right}`,
			title: `${basename(left)} ↔ ${basename(right)}`,
			hex: true,
			left: { revision: '*', path: left, label: left, exists: true, local: true },
			right: { revision: '*', path: right, label: right, exists: true, local: true }
		};
		const existing = this.open.find((e) => e.input.kind === 'diff' && e.input.id === input.id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		await this.openHexCompare(input, undefined, intent);
	},

	async openHexCompare(input: Extract<EditorInput, { kind: 'diff' }>, paths?: { left: string; right: string }, intent?: number): Promise<void> {
		const leftPath = paths?.left ?? input.left.path;
		const rightPath = paths?.right ?? input.right.path;
		const tempPaths = [leftPath, rightPath].filter((p) => p.includes('git-graph-studio-hex-'));
		const editor: Editor = {
			input,
			id: 'diff:' + input.id,
			label: input.title,
			iconClass: 'file-binary',
			pane: el('div', 'editor-pane binary-hex'),
			dirty: false
		};
		const sideLabel = (side: DiffSide): string => side.local || side.label === side.path ? side.path : `${side.path} (${side.label})`;
		const { HexCompareView } = await loadHexCompare();
		const view = new HexCompareView(leftPath, rightPath, { left: sideLabel(input.left), right: sideLabel(input.right) });
		editor.hexCompare = view;
		editor.pane.appendChild(view.root);
		editor.onClose = () => {
			view.destroy();
			for (const tempPath of tempPaths) void discardTempBlob(tempPath).catch(() => undefined);
		};
		this.add(editor, true, intent);
		void view.load().then(() => view.scan());
	},

	async openRevision(revision: string, path: string, title: string, repo?: string): Promise<void> {
		return this.loading.track(() => this.openRevisionInner(revision, path, title, repo));
	},

	async openRevisionInner(revision: string, path: string, title: string, repo?: string): Promise<void> {
		const id = `rev:${revision}:${path}`;
		// The tab id matches what `inputId` computes for the input (a revision shows as a
		// read-only diff-kind editor), or back/forward could never find the open tab.
		const existing = this.open.find((e) => e.id === 'diff:' + id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		let file: FileContents;
		try {
			file = await readFileAt(revision, path, repo);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		const name = basename(path);
		// The panes' headers name the side beside the path: a full hash reads short —
		// a symbolic ref (the extension's "HEAD") stays itself.
		const revisionLabel = /^[0-9a-f]{40}$/i.test(revision) ? revision.slice(0, 8) : revision;
		const editor: Editor = {
			input: { kind: 'diff', id, title, repo, revision, readOnly: true, left: { revision, path, label: revisionLabel, exists: true }, right: { revision, path, label: revisionLabel, exists: true } },
			id: 'diff:' + id,
			label: title,
			iconClass: fileIcon(name),
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		if (file.binary || file.contents === null) {
			editor.pane.appendChild(notice('file-binary', 'The file is binary and cannot be shown in the text editor.'));
		} else {
			const { EditorView, EditorState, baseExtensions, languageSlot, loadLanguage } = await textEditor();
			editor.languageName = 'Plain Text';
			editor.view = new EditorView({
				state: EditorState.create({
					doc: file.contents,
					extensions: [
						...baseExtensions(true),
						languageSlot.of([]),
						EditorView.updateListener.of((update) => {
							if (update.selectionSet) this.emitActive();
						})
					]
				}),
				parent: editor.pane
			});
			void loadLanguage(name).then((language) => {
				if (!language || editor.view === undefined) return;
				editor.languageName = language.name;
				editor.view.dispatch({ effects: languageSlot.reconfigure(language.support) });
				this.emitActive();
			});
			this.attachTextServices(editor);
		}
		this.add(editor, true, intent);
	},

	openHelp(help: 'welcome' | 'shortcuts'): void {
		const id = 'help:' + help;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input: { kind: 'help', help },
			id,
			label: help === 'welcome' ? 'Welcome' : 'Keyboard Shortcuts',
			iconClass: help === 'welcome' ? 'book' : 'keyboard',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		const page = el('div', 'welcome');
		editor.pane.appendChild(page);
		this.renderHelp?.(help, page);
		this.add(editor);
	},

	openSelfTest(): void {
		const id = 'selftest';
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input: { kind: 'selftest', id },
			id,
			label: 'Module Self-Tests',
			iconClass: 'checklist',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		const page = el('div', 'selftest-page');
		editor.pane.appendChild(page);
		this.renderSelfTest?.(page);
		this.add(editor);
	},

	openProviders(): void {
		const id = 'providers';
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input: { kind: 'providers', id },
			id,
			label: t('providers.title'),
			iconClass: 'cloud',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		const page = el('div', 'providers-page');
		editor.pane.appendChild(page);
		const dispose = this.renderProviders?.(page);
		if (typeof dispose === 'function') editor.onClose = dispose;
		this.add(editor);
	},

	async openFolderCompare(input: Extract<EditorInput, { kind: 'folders' }>): Promise<void> {
		const existing = this.open.find((e) => e.input.kind === 'folders' && e.input.id === input.id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const { FolderCompareView } = await loadFolderCompare();
		const editor: Editor = {
			input,
			id: 'folders:' + input.id,
			label: 'Folder Compare',
			iconClass: 'diff',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		editor.folderCompare = new FolderCompareView(editor.pane, { left: input.left, right: input.right });
		editor.folderCompare.onFilesChanged = () => this.onExternalFileChange?.();
		this.add(editor, true, intent);
	},

	async openSymbolDatabase(): Promise<void> {
		const id = `symboldb:${this.rootPath ?? ''}`;
		const existing = this.open.find((e) => e.input.kind === 'symboldb' && e.input.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const { SymbolDatabaseView } = await loadSymbolDbView();
		const editor: Editor = {
			input: { kind: 'symboldb', id },
			id,
			label: 'Symbol Database',
			iconClass: 'symbol-class',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		editor.symbolDatabase = new SymbolDatabaseView(editor.pane);
		editor.symbolDatabase.onOpen = (path, line) => void this.openFile(joinPath(this.rootPath ?? '', path), { line });
		this.add(editor, true, intent);
	},

	/** The analysis index's status push (boot routes `studio://analysis-index` here
	 *  beside the sidebar): every open analysis page's build-progress line follows —
	 *  a page whose load waits on a cold build shows the counter moving instead of a
	 *  bare spinner. */
	noteAnalysisStatus(status: import('../../platform/ipc/analysis').AnalysisStatus | null): void {
		for (const editor of this.open) {
			if (editor.input.kind === 'analysis') editor.analysis?.noteBuildStatus?.(status);
		}
	},

	async openAnalysisPage(
		tool: import('../analysis').AnalysisToolId,
		folders?: string[]
	): Promise<void> {
		const scope = folders?.filter((folder) => folder !== '') ?? [];
		const id = `analysis:${tool}${scope.length > 0 ? `:${scope.join(',')}` : ''}`;
		const existing = this.open.find((e) => e.input.kind === 'analysis' && e.input.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		// The tab's label names the scope the way the compare tabs name their
		// sides — English, like every tab label; the pages' own text goes
		// through `t()`.
		const scopeSuffix = scope.length === 0
			? ''
			: ` (${scope.slice(0, 3).map((folder) => basename(folder) || folder).join(', ')}${scope.length > 3 ? ` +${scope.length - 3}` : ''})`;
		const editor: Editor = {
			input: { kind: 'analysis', id, tool, folders: scope },
			id,
			label: ANALYSIS_PAGE_LABELS[tool] + scopeSuffix,
			iconClass: ANALYSIS_PAGE_ICONS[tool],
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		editor.pane.appendChild(el('div', 'an-loading', ['Loading…']));
		this.add(editor);
		const { createAnalysisPage } = await loadAnalysisPages();
		if (!this.open.includes(editor)) return; // the tab closed while the chunk loaded
		editor.pane.textContent = '';
		editor.analysis = createAnalysisPage(tool, editor.pane, scope);
		editor.analysis.onOpen = (path, line) => void this.openFile(joinPath(this.rootPath ?? '', path), { line });
		editor.analysis.onShowDefinition = (subject) => this.onShowDefinition?.(subject);
		editor.onClose = () => editor.analysis?.destroy?.();
	},

	async openCallTree(symbol: WsSymbol): Promise<void> {
		const id = `calltree:${symbol.path}:${symbol.line}`;
		const existing = this.open.find((e) => e.input.kind === 'calltree' && e.input.id === id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const intent = this.beginOpen();
		const { CallTreeView } = await loadCallTree();
		const editor: Editor = {
			input: { kind: 'calltree', id, symbol },
			id,
			label: `Calls — ${symbol.name}`,
			iconClass: 'symbol-method',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		CallTreeView.repoRoot = this.rootPath;
		editor.callTree = new CallTreeView(editor.pane, symbol);
		editor.callTree.onOpen = (path, line) => void this.openFile(path, { line });
		this.add(editor, true, intent);
	},

	async openRelationTab(root?: RelationRoot | null, relationKind?: RelationKind, tabKey?: string): Promise<void> {
		const key = tabKey ?? (root ? `${root.path}:${root.line}:${root.name}` : 'workspace');
		const id = 'relation:' + key;
		const existing = this.open.find((e) => e.id === id);
		if (existing) {
			this.activate(existing);
			if (root && existing.relationPage) existing.relationPage.setRoot(root, relationKind);
			return;
		}
		const intent = this.beginOpen();
		const { RelationPage } = await loadRelationPage();
		const editor: Editor = {
			input: { kind: 'relation', id: key, root: root ?? null, relationKind },
			id,
			label: root ? `Relations: ${root.name}` : 'Relation Graph',
			iconClass: 'graph',
			pane: el('div', 'editor-pane'),
			dirty: false
		};
		const page = new RelationPage(editor.pane, root ?? null, relationKind);
		page.onOpen = (path, line) => {
			const abs = /^([a-zA-Z]:[\\/]|\\|\/)/.test(path) || !this.rootPath ? path : joinPath(this.rootPath, path);
			void this.openFile(abs, { line });
		};
		page.onShowDefinition = (subject) => this.onShowDefinition?.(subject);
		page.onTitleChange = (title) => {
			editor.label = title;
			this.renderTabs();
		};
		page.onStateChange = () => {
			if (editor.input.kind !== 'relation') return;
			const currentRoot = page.graph.getRoot();
			const currentKind = page.graph.getStats().kind;
			if (editor.input.root === currentRoot && editor.input.relationKind === currentKind) return;
			editor.input.root = currentRoot;
			editor.input.relationKind = currentKind;
			this.onTabsChange?.();
		};
		editor.relationPage = page;
		editor.onClose = () => page.dispose();
		this.add(editor, true, intent);
	},

	async openExtPage(
		input: Extract<EditorInput, { kind: 'extpage' }>,
		mount: (pane: HTMLElement) => (() => void) | void,
		iconSrc?: string | null
	): Promise<void> {
		const editor: Editor = {
			input,
			id: input.id,
			label: input.title,
			// The package's own icon when it declares one (a data URL), the generic globe else.
			...(iconSrc ? { iconSrc } : { iconClass: 'globe' }),
			pane: el('div', 'editor-pane ext-page'),
			dirty: false
		};
		// The frame's DOM home: the overlay host when the area provides one (the pane stays in
		// the rebuilt tree as the placeholder the host is positioned over), the pane itself
		// otherwise — the standalone-group shape the tests use.
		const overlay = this.extOverlayHost?.(editor.pane);
		const dispose = mount(overlay?.host ?? editor.pane);
		if (dispose || overlay) {
			const teardownOverlay = overlay?.dispose;
			editor.onClose = () => {
				dispose?.();
				teardownOverlay?.();
			};
		}
		this.add(editor);
	},

	openExtDetail(
		input: Extract<EditorInput, { kind: 'extdetail' }>,
		mount: (pane: HTMLElement) => (() => void) | void
	): void {
		const existing = this.open.find((editor) => editor.id === input.id);
		if (existing) {
			this.activate(existing);
			return;
		}
		const editor: Editor = {
			input,
			id: input.id,
			label: input.title,
			iconClass: 'extensions',
			pane: el('div', 'editor-pane ext-detail-pane'),
			dirty: false
		};
		const dispose = mount(editor.pane);
		if (dispose) editor.onClose = dispose;
		this.add(editor);
	},

	revealIn(editor: Editor, line: number, column: number): void {
		if (editor.fast) editor.fast.revealLine(line - 1);
		if (editor.doc) void editor.doc.revealLine(line - 1, column - 1);
		if (editor.view) this.revealPosition(editor.view, line, column);
	},


	textMenu(editor: Editor, pos: number | null, pane: EditorView | null = editor.view ?? editor.merge?.b ?? null): MenuEntry[] {
		const view = pane;
		const readOnly = !!view && view.state.readOnly;
		// Cut and copy speak for the cursor's whole line when the selection is empty — the
		// linewise form the native Ctrl+X / Ctrl+C already have through CodeMirror's
		// copiedRange, so the menu rows behave like the keys they are labelled with.
		const copy = () => {
			if (!view) return;
			const selection = view.state.selection.main;
			if (selection.empty) {
				const line = view.state.doc.lineAt(selection.head);
				void writeText(line.text + view.state.lineBreak);
				return;
			}
			void writeText(view.state.sliceDoc(selection.from, selection.to));
		};
		const cut = () => {
			if (!view || readOnly) return;
			const selection = view.state.selection.main;
			if (selection.empty) {
				const line = view.state.doc.lineAt(selection.head);
				void writeText(line.text + view.state.lineBreak);
				// The line's own newline goes with it; the document's last line has none to take.
				const to = line.number < view.state.doc.lines ? line.to + 1 : line.to;
				view.dispatch({ changes: { from: line.from, to }, selection: { anchor: line.from } });
				return;
			}
			void writeText(view.state.sliceDoc(selection.from, selection.to));
			view.dispatch({ changes: { from: selection.from, to: selection.to } });
		};
		const paste = async () => {
			if (!view || readOnly) return;
			try {
				const text = await readText();
				const selection = view.state.selection.main;
				view.dispatch({ changes: { from: selection.from, to: selection.to, insert: text }, selection: { anchor: selection.from + text.length } });
			} catch {
				notify('warning', 'The clipboard could not be read.');
			}
		};
		// VS Code's Compare with Clipboard (the copy-compare extensions' entry): the live
		// buffer against the clipboard's text in the shell's own diff editor — both sides
		// cross as in-memory content (`DiffSide.content`), no temp file, no re-read.
		const compareWithClipboard = async (): Promise<void> => {
			if (!view) return;
			const path = editor.input.kind === 'file' ? editor.input.path : editor.label;
			let clipboard: string;
			try {
				clipboard = await readText();
			} catch {
				notify('warning', 'The clipboard could not be read.');
				return;
			}
			const name = basename(path);
			await this.openDiff({
				kind: 'diff',
				id: `clipboard:${editor.id}:${Date.now()}`,
				title: `${name} ↔ Clipboard`,
				left: { revision: '*', path, label: 'Clipboard', exists: true, content: clipboard },
				right: { revision: '*', path, label: path, exists: true, content: view.state.doc.toString() }
			});
		};
		const currentLine = view ? view.state.doc.lineAt(view.state.selection.main.head).number : null;
		// VS Code's Copy Deleted/Changed Lines: on a diff pane, the change the cursor (or a
		// right-clicked position, when no selection stands) intersects has its lines copied
		// whole — the deleted side's text from the read-only pane, the inserted side's from
		// the modified one. The click's own pane decides which entry appears, so the menu
		// speaks for what was right-clicked, never the other side.
		const diffSide = editor.input.kind !== 'diff'
			? null
			: pane && editor.merge?.a === pane ? 'a' : pane && editor.merge?.b === pane ? 'b' : editor.view && pane === editor.view ? 'inline' : null;
		const diffCopyRows = (): MenuEntry[] => {
			if (!view || !diffSide || !editor.diffRanges?.length) return [];
			const selection = view.state.selection.main;
			// A right-click without a selection reads the clicked position; a selection
			// (or an ordinary cursor standing inside a change) reads the selection.
			const from = selection.empty && pos !== null ? pos : selection.from;
			const to = selection.empty && pos !== null ? pos : selection.to;
			const hits = editor.diffRanges.filter((range) => {
				const start = diffSide === 'a' ? range.fromA : range.fromB;
				const end = diffSide === 'a' ? range.toA : range.toB;
				if (end <= start) return false;
				// A bare cursor hits the change its position sits inside; a selection hits
				// every change its range overlaps.
				return from === to ? from >= start && from < end : from < end && to > start;
			});
			if (hits.length === 0) return [];
			const run = (): void => {
				const texts = hits.map((range) => view!.state.sliceDoc(diffSide === 'a' ? range.fromA : range.fromB, diffSide === 'a' ? range.toA : range.toB));
				void writeText(texts.join('\n'));
			};
			return [{
				label: t(diffSide === 'a' ? 'diff.menu.copyDeletedLines' : 'diff.menu.copyChangedLines'),
				run,
			}];
		};
		return [
			{ label: 'Go to Definition', keybinding: 'F12', run: () => void this.goToDefinition(editor, pos) },
			{ label: 'Find References', keybinding: 'Shift+F12', run: () => void this.findReferences(editor, pos) },
			{ label: 'Show Call Tree', run: () => void this.openCallTreeAtCursor(editor, pos) },
			'separator',
			{ label: 'Go Back', keybinding: 'Alt+Left', disabled: !this.canGoBack(), run: () => this.goBack() },
			{ label: 'Go Forward', keybinding: 'Alt+Right', disabled: !this.canGoForward(), run: () => this.goForward() },
			'separator',
			{ label: currentLine !== null && editor.input.kind === 'file' && hasBookmark(editor.input.path, currentLine) ? 'Remove Bookmark' : 'Toggle Bookmark', keybinding: 'Ctrl+Alt+B', disabled: currentLine === null || editor.input.kind !== 'file', run: () => this.toggleBookmarkAt(editor, currentLine!) },
			'separator',
			{ label: 'Change All Occurrences', keybinding: 'Ctrl+F2', disabled: !view || readOnly, run: () => { if (view) editorState.cm?.changeAllOccurrences(view); } },
			'separator',
			{ label: 'Cut', keybinding: 'Ctrl+X', disabled: readOnly, run: () => cut() },
			{ label: 'Copy', keybinding: 'Ctrl+C', disabled: !view, run: () => copy() },
			...diffCopyRows(),
			{ label: 'Paste', keybinding: 'Ctrl+V', disabled: readOnly, run: () => void paste() },
			{ label: t('editor.menu.compareWithClipboard'), disabled: !view, run: () => void compareWithClipboard() },
			'separator',
			// VS Code's selection/comment block: the duplicate (its palette row and the
			// selection family), the comment toggles and the formatter — every command the
			// rows name exists; the menu is the discoverable surface the palette alone misses.
			{ label: trText('Duplicate Selection'), disabled: !view || readOnly, run: () => this.runEditorCommand('duplicateSelection') },
			{ label: trText('Toggle Line Comment'), keybinding: 'Ctrl+/', disabled: !view || readOnly, run: () => this.runEditorCommand('toggleLineComment') },
			{ label: trText('Toggle Block Comment'), keybinding: 'Shift+Alt+A', disabled: !view || readOnly, run: () => this.runEditorCommand('toggleBlockComment') },
			{ label: trText('Format Document'), keybinding: 'Ctrl+Shift+I', disabled: !view || readOnly, run: () => void commands.execute('editor.formatDocument') },
			'separator',
			{ label: 'Find', keybinding: 'Ctrl+F', run: () => this.runEditorCommand('find') },
			{ label: 'Command Palette...', keybinding: 'Ctrl+Shift+P', run: () => void commands.execute('workbench.commandPalette') },
			// Extensions' `contributes.menus["editor/context"]` entries, handed the file the
			// editor shows (VS Code's resource argument) when it shows one.
			...menuSection('editor/context', editor.input.kind === 'file' ? [contextUri(editor.input.path), [contextUri(editor.input.path)]] : undefined, editor.input.kind === 'file' ? { ...resourceContext(editor.input.path), editorTextFocus: true, editorHasSelection: !editor.view?.state.selection.main.empty } : undefined)
		];
	},

	runEditorCommand(command: EditorCommandName): void {
		// A windowed editor keeps its undo stack in the backend's document; the rest run on
		// its small window view.
		if (this.active?.doc) {
			if (command === 'undo') void this.active.doc.undo();
			else if (command === 'redo') void this.active.doc.redo();
			else if (command === 'find') this.active.doc.openFind();
			else if (command === 'replace') this.active.doc.openReplace();
			else if (command === 'toggleLineComment') this.active.doc.toggleComment('line');
			else if (command === 'toggleBlockComment') this.active.doc.toggleComment('block');
			else if (command === 'selectAll') this.active.doc.selectAll();
			// The line-editing and selection-ladder commands have no whole-document view here
			// to work on: they answer nothing, like a disabled palette row.
			return;
		}
		// A fast-view tab has no editor at all — find still serves its read-only rope.
		if (this.active?.fast) {
			if (command === 'find') this.active.fast.openFind();
			return;
		}
		// A Plist editor handles its own undo/redo stack and search input.
		if (this.active?.plist) {
			if (command === 'undo') this.active.plist.undo();
			else if (command === 'redo') this.active.plist.redo();
			else if (command === 'find') this.active.plist.openFind();
			return;
		}
		const view = this.activeView;
		if (!view || !editorState.cm) return;
		const cm = editorState.cm;
		// The line-editing and selection-ladder commands live on the CodeMirror module (the
		// async chunk); they run on a whole-document view only, which is what an activeView
		// is — the windowed editor's window above never sees them.
		const lineCommand: Partial<Record<EditorCommandName, (target: EditorView) => boolean>> = {
			joinLines: cm.joinLines,
			sortLinesAscending: cm.sortLines(1),
			sortLinesDescending: cm.sortLines(-1),
			transformToUppercase: cm.transformSelection('upper'),
			transformToLowercase: cm.transformSelection('lower'),
			transformToTitleCase: cm.transformSelection('title'),
			trimTrailingWhitespace: cm.trimTrailingWhitespace,
			moveLineUp: cm.moveLineUp,
			moveLineDown: cm.moveLineDown,
			copyLineUp: cm.copyLineUp,
			copyLineDown: cm.copyLineDown,
			deleteLine: cm.deleteLine,
			goToBracket: cm.cursorMatchingBracket,
			addCursorAbove: cm.addCursorAbove,
			addCursorBelow: cm.addCursorBelow,
			duplicateSelection: cm.duplicateSelection,
			expandSelection: cm.expandSelection,
			shrinkSelection: cm.shrinkSelection
		};
		const lineRun = lineCommand[command];
		if (lineRun) {
			lineRun(view);
			return;
		}
		const path = this.active?.input.kind === 'file' ? this.active.input.path : this.active?.label ?? '';
		if (command === 'find') cm.openSearchPanel(view);
		else if (command === 'replace') cm.openReplacePanel(view);
		else if (command === 'toggleLineComment') void import('./comments').then(({ toggleLineComment }) => toggleLineComment(view, path));
		else if (command === 'toggleBlockComment') void import('./comments').then(({ toggleBlockComment }) => toggleBlockComment(view, path));
		else if (command === 'undo') cm.undo(view);
		else if (command === 'redo') cm.redo(view);
		else if (command === 'selectAll') cm.selectAll(view);
	},
};
