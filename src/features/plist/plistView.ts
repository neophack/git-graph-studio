// Xcode-inspired Apple Property List (.plist) Editor (module 26):
// - 3-column NSOutlineView-style table (Key | Type | Value) with subtle zebra striping
// - Circular (+) and (-) buttons inside the Key column on hover/selection (like Xcode)
// - "Raw Keys & Values" toggle mapping standard Apple Info.plist keys to human-readable names
// - Full support for XML & Binary (bplist00) plists and all 9 Plist types (Dictionary, Array,
//   String, Integer, Real, Boolean YES/NO, Date, Data <hex> + Hex/Base64/UTF-8 drawer, UID)
// - Undo/Redo, Search/Filter, Reorder, Sort, Context Menu, XML <-> Binary format switch,
//   and live Property List <-> Source Code (XML) mode toggle.

import './plist.css';
import {
	type PlistFormat,
	type PlistNode,
	type PlistNodeKind,
	type PlistOpenResult,
	plistOpen,
	plistParseXml,
	plistSave,
	plistToXml
} from '../../platform/ipc/plist';
import { basename, el, icon, notify, showContextMenu, type MenuEntry } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { APPLE_PLIST_KEY_LIST, APPLE_PLIST_KEYS, displayPlistKey } from './appleKeys';
import {
	ALL_PLIST_KINDS,
	type PlistPath,
	addChildAt,
	addSiblingAt,
	base64ToBytes,
	bytesToBase64,
	bytesToHex,
	bytesToUtf8Preview,
	cloneNode,
	collectAllContainerKeys,
	convertNodeKind,
	countNodes,
	dataByteLength,
	deleteAt,
	duplicateAt,
	formatKeyPath,
	getEntryAt,
	getNodeAt,
	hexToBytes,
	moveItemAt,
	nodeDirectlyMatches,
	pathKey,
	plistNodeToJsonValue,
	renameKeyAt,
	replaceNodeAt,
	samePlistPath,
	scalarSummary,
	sortDictAt,
	utf8ToBase64
} from './plistModel';

export interface PlistViewOptions {
	/** Notifies EditorGroup when dirty state changes so the tab dot updates. */
	onDirtyChange?: (dirty: boolean) => void;
	/** Swaps the tab to the full CodeMirror text editor (for XML plists). */
	onEditText?: () => void;
	/** Opens the file in the Hex Viewer (handy for inspecting binary bplist00 bytes). */
	onOpenHex?: () => void;
}

interface Snapshot {
	root: PlistNode;
	format: PlistFormat;
}

type ViewMode = 'tree' | 'xml';
type DataEditMode = 'hex' | 'base64' | 'utf8';

const KIND_LABELS: Record<PlistNodeKind, string> = {
	dict: 'Dictionary',
	array: 'Array',
	string: 'String',
	integer: 'Number (Int)',
	real: 'Number (Real)',
	boolean: 'Boolean',
	date: 'Date',
	data: 'Data',
	uid: 'UID'
};

function formatBytes(size: number): string {
	if (size < 1024) return `${size} B`;
	if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
	return `${(size / (1024 * 1024)).toFixed(2)} MB`;
}

/** Xcode-style 4-byte grouped lowercase hex preview inside angle brackets: `<deadbeef 01020304>`. */
function formatXcodeDataPreview(bytes: Uint8Array): string {
	if (bytes.length === 0) return '<>';
	const slice = bytes.slice(0, 24);
	let hex = '';
	for (let i = 0; i < slice.length; i++) {
		if (i > 0 && i % 4 === 0) hex += ' ';
		hex += slice[i]!.toString(16).padStart(2, '0');
	}
	return `<${hex}${bytes.length > 24 ? ' …' : ''}>`;
}

let nextDatalistId = 1;

export class PlistView {
	readonly root: HTMLElement;
	private readonly pathChip: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly searchInput: HTMLInputElement;
	private readonly matchBadge: HTMLElement;
	private readonly formatSelect: HTMLSelectElement;
	private readonly modeTreeBtn: HTMLButtonElement;
	private readonly modeXmlBtn: HTMLButtonElement;
	private readonly rawKeysBtn: HTMLButtonElement;
	private readonly undoBtn: HTMLButtonElement;
	private readonly redoBtn: HTMLButtonElement;
	private readonly saveBtn: HTMLButtonElement;
	private readonly bodyHost: HTMLElement;
	private readonly statusLeft: HTMLElement;
	private readonly statusRight: HTMLElement;
	private readonly keyDatalistId: string;

	private doc: PlistNode | null = null;
	private format: PlistFormat = 'xml';
	private fileSize = 0;
	private mode: ViewMode = 'tree';
	private showRawKeys = false;
	private xmlBuffer = '';
	private xmlError: string | null = null;
	private xmlDirtyFromTree = false;

	private savedSignature = '';
	private dirty = false;
	private undoStack: Snapshot[] = [];
	private redoStack: Snapshot[] = [];

	private expanded = new Set<string>(['root']);
	private selectedPath: PlistPath | null = [];
	private editingKeyPath: PlistPath | null = null;
	private openDataDrawerKey: string | null = null;
	private dataEditMode: DataEditMode = 'hex';
	private visiblePaths: PlistPath[] = [];
	private disposed = false;

	constructor(private path: string, private readonly options: PlistViewOptions = {}) {
		this.keyDatalistId = `plist-apple-keys-${nextDatalistId++}`;

		this.pathChip = el('span', 'can-path', [this.path]);
		this.pathChip.title = this.path;

		this.liveText = el('span', 'can-live-text', [t('plist.live.opening')]);
		const live = el('span', 'can-live can-live-parsing', [el('span', 'can-live-dot'), this.liveText]);

		// Xcode-style Open As: Property List / Source Code segmented control
		this.modeTreeBtn = el('button', 'plist-seg-btn active', [icon('list-tree'), t('plist.mode.tree')]) as HTMLButtonElement;
		this.modeTreeBtn.type = 'button';
		this.modeTreeBtn.addEventListener('click', () => void this.setMode('tree'));

		this.modeXmlBtn = el('button', 'plist-seg-btn', [icon('code'), t('plist.mode.xml')]) as HTMLButtonElement;
		this.modeXmlBtn.type = 'button';
		this.modeXmlBtn.addEventListener('click', () => void this.setMode('xml'));

		const modeSeg = el('div', 'plist-seg', [this.modeTreeBtn, this.modeXmlBtn]);

		// Format selector (native <select> -> auto VS Code flat dropdown)
		this.formatSelect = el('select', 'plist-format-select', [
			el('option', '', ['XML']),
			el('option', '', ['Binary (bplist00)'])
		]) as HTMLSelectElement;
		(this.formatSelect.options[0] as HTMLOptionElement).value = 'xml';
		(this.formatSelect.options[1] as HTMLOptionElement).value = 'binary';
		this.formatSelect.title = t('plist.format.title');
		this.formatSelect.addEventListener('change', () => {
			if (!this.doc) return;
			const nextFmt = this.formatSelect.value === 'binary' ? 'binary' : 'xml';
			if (nextFmt === this.format) return;
			this.pushUndo();
			this.format = nextFmt;
			this.recomputeDirty();
			this.updateLivePill();
		});

		// Xcode "Raw Keys & Values" toggle
		this.rawKeysBtn = this.makeToolBtn('symbol-key', t('plist.action.rawKeys'), () => {
			this.showRawKeys = !this.showRawKeys;
			this.rawKeysBtn.classList.toggle('active', this.showRawKeys);
			this.renderBody();
		});

		const addBtn = this.makeToolBtn('add', t('plist.action.add'), () => this.addAtSelection());
		this.undoBtn = this.makeToolBtn('discard', t('plist.action.undo'), () => this.undo());
		this.redoBtn = this.makeToolBtn('redo', t('plist.action.redo'), () => this.redo());
		const expandAllBtn = this.makeToolBtn('expand-all', t('plist.action.expandAll'), () => this.expandAll());
		const collapseAllBtn = this.makeToolBtn('collapse-all', t('plist.action.collapseAll'), () => this.collapseAll());
		const sortBtn = this.makeToolBtn('sort-precedence', t('plist.action.sortKeys'), () => this.sortSelectedOrRoot());
		this.saveBtn = this.makeToolBtn('save', t('plist.action.save'), () => void this.save(), true);
		this.saveBtn.disabled = true;

		// Search box
		this.searchInput = el('input', 'dbc-search') as HTMLInputElement;
		this.searchInput.type = 'text';
		this.searchInput.placeholder = t('plist.search');
		this.searchInput.setAttribute('aria-label', t('plist.search'));
		this.searchInput.addEventListener('input', () => this.renderBody());
		this.matchBadge = el('span', 'plist-match-badge');
		const searchWrap = el('div', 'plist-search-wrap', [this.searchInput, this.matchBadge]);

		const actions = el('div', 'plist-toolbar-actions', [
			modeSeg,
			this.formatSelect,
			this.rawKeysBtn,
			addBtn,
			this.undoBtn,
			this.redoBtn,
			expandAllBtn,
			collapseAllBtn,
			sortBtn,
			this.saveBtn
		]);

		if (this.options.onEditText) {
			const textBtn = el('button', 'button secondary can-text', [icon('edit'), ` ${t('plist.action.text')}`]) as HTMLButtonElement;
			textBtn.type = 'button';
			textBtn.title = t('plist.action.textTitle');
			textBtn.addEventListener('click', () => this.options.onEditText?.());
			actions.appendChild(textBtn);
		}
		if (this.options.onOpenHex) {
			const hexBtn = el('button', 'button secondary can-text', [icon('file-binary'), ' Hex']) as HTMLButtonElement;
			hexBtn.type = 'button';
			hexBtn.title = t('plist.action.hexTitle');
			hexBtn.addEventListener('click', () => this.options.onOpenHex?.());
			actions.appendChild(hexBtn);
		}

		const toolbar = el('div', 'hex-toolbar can-toolbar', [this.pathChip, live, searchWrap, actions]);

		// Datalist for Apple Info.plist key suggestions during key editing
		const datalist = document.createElement('datalist');
		datalist.id = this.keyDatalistId;
		for (const k of APPLE_PLIST_KEY_LIST) {
			const opt = document.createElement('option');
			opt.value = k;
			opt.label = APPLE_PLIST_KEYS[k] ?? k;
			datalist.appendChild(opt);
		}

		this.bodyHost = el('div', 'plist-tree-wrap');
		this.statusLeft = el('span', '', ['Root']);
		this.statusRight = el('span', '', ['']);
		const statusbar = el('div', 'plist-statusbar', [this.statusLeft, this.statusRight]);

		this.root = el('div', 'can-view plist-view', [toolbar, datalist, this.bodyHost, statusbar]);
		this.root.tabIndex = 0;
		this.root.addEventListener('keydown', (e) => this.handleKeyDown(e));

		this.updateHistoryButtons();
		void this.load();
	}

	get isDirty(): boolean {
		return this.dirty;
	}

	get currentFormat(): PlistFormat {
		return this.format;
	}

	setPath(updated: string): void {
		this.path = updated;
		this.pathChip.textContent = updated;
		this.pathChip.title = updated;
	}

	async reload(): Promise<void> {
		if (this.dirty || this.disposed) return;
		await this.load();
	}

	openFind(): void {
		this.searchInput.focus();
		this.searchInput.select();
	}

	undo(): void {
		if (this.undoStack.length === 0 || !this.doc) return;
		this.redoStack.push({ root: cloneNode(this.doc), format: this.format });
		const prev = this.undoStack.pop()!;
		this.doc = prev.root;
		this.format = prev.format;
		this.formatSelect.value = this.format;
		this.recomputeDirty();
		this.updateHistoryButtons();
		this.updateLivePill();
		if (this.mode === 'xml') {
			void this.syncTreeToXmlBuffer().then(() => this.renderBody());
		} else {
			this.renderBody();
		}
	}

	redo(): void {
		if (this.redoStack.length === 0 || !this.doc) return;
		this.undoStack.push({ root: cloneNode(this.doc), format: this.format });
		const next = this.redoStack.pop()!;
		this.doc = next.root;
		this.format = next.format;
		this.formatSelect.value = this.format;
		this.recomputeDirty();
		this.updateHistoryButtons();
		this.updateLivePill();
		if (this.mode === 'xml') {
			void this.syncTreeToXmlBuffer().then(() => this.renderBody());
		} else {
			this.renderBody();
		}
	}

	async save(): Promise<boolean> {
		if (!this.doc) return false;
		if (this.mode === 'xml' && this.xmlDirtyFromTree) {
			const ok = await this.applyXmlBufferToTree();
			if (!ok) {
				notify('error', this.xmlError ?? t('plist.xml.invalid'));
				return false;
			}
		}
		try {
			const res = await plistSave(this.path, this.doc, this.format);
			if (this.disposed) return true;
			this.format = res.format;
			this.fileSize = res.size;
			this.xmlBuffer = res.xml;
			this.xmlDirtyFromTree = false;
			this.xmlError = null;
			this.savedSignature = this.computeSignature();
			this.recomputeDirty();
			this.updateLivePill();
			return true;
		} catch (error) {
			notify('error', tf('plist.saveFailed', basename(this.path), String(error)));
			return false;
		}
	}

	dispose(): void {
		this.disposed = true;
		this.root.remove();
	}

	private rootDisplayName(): string {
		if (!this.showRawKeys && basename(this.path).toLowerCase() === 'info.plist') {
			return 'Information Property List';
		}
		return 'Root';
	}

	private makeToolBtn(iconName: string, title: string, onClick: () => void, primary = false): HTMLButtonElement {
		const btn = el('button', `plist-icon-btn${primary ? ' primary' : ''}`, [icon(iconName)]) as HTMLButtonElement;
		btn.type = 'button';
		btn.title = title;
		btn.setAttribute('aria-label', title);
		btn.addEventListener('click', onClick);
		return btn;
	}

	private async load(): Promise<void> {
		let res: PlistOpenResult;
		try {
			res = await plistOpen(this.path);
		} catch (error) {
			if (this.disposed) return;
			this.liveText.parentElement?.classList.remove('can-live-parsing');
			this.liveText.textContent = t('plist.live.failed');
			this.bodyHost.replaceChildren(
				el('div', 'can-error dbc-banner', [tf('plist.openFailed', basename(this.path), String(error))])
			);
			return;
		}
		if (this.disposed) return;
		this.doc = res.root;
		this.format = res.format;
		this.fileSize = res.size;
		this.xmlBuffer = res.xml;
		this.xmlError = null;
		this.xmlDirtyFromTree = false;
		this.formatSelect.value = this.format;
		this.undoStack = [];
		this.redoStack = [];
		this.expanded = new Set<string>(['root']);
		this.selectedPath = [];
		this.savedSignature = this.computeSignature();
		this.recomputeDirty();
		this.updateHistoryButtons();
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.updateLivePill();
		this.renderBody();
	}

	private computeSignature(): string {
		if (!this.doc) return '';
		return `${this.format}::${JSON.stringify(this.doc)}`;
	}

	private recomputeDirty(): void {
		const next = this.xmlDirtyFromTree || this.computeSignature() !== this.savedSignature;
		this.saveBtn.disabled = !next;
		if (next !== this.dirty) {
			this.dirty = next;
			this.options.onDirtyChange?.(next);
		}
	}

	private pushUndo(): void {
		if (!this.doc) return;
		this.undoStack.push({ root: cloneNode(this.doc), format: this.format });
		if (this.undoStack.length > 200) this.undoStack.shift();
		this.redoStack.length = 0;
		this.updateHistoryButtons();
	}

	private commitTree(nextRoot: PlistNode, nextSelected?: PlistPath | null): void {
		this.pushUndo();
		this.doc = nextRoot;
		if (nextSelected !== undefined) this.selectedPath = nextSelected;
		this.recomputeDirty();
		this.updateLivePill();
		this.renderBody();
	}

	private updateHistoryButtons(): void {
		this.undoBtn.disabled = this.undoStack.length === 0;
		this.redoBtn.disabled = this.redoStack.length === 0;
	}

	private updateLivePill(): void {
		if (!this.doc) return;
		const fmt = this.format === 'binary' ? 'Binary' : 'XML';
		const nodes = countNodes(this.doc);
		this.liveText.textContent = tf('plist.live.done', fmt, nodes.toLocaleString(), formatBytes(this.fileSize));
		this.statusRight.textContent = `${fmt} · ${nodes} ${t('plist.status.nodes')}${this.dirty ? ` · ${t('plist.status.modified')}` : ''}`;
	}

	private updateStatusPath(): void {
		if (!this.doc || !this.selectedPath) {
			this.statusLeft.textContent = this.rootDisplayName();
			return;
		}
		this.statusLeft.textContent = formatKeyPath(this.doc, this.selectedPath);
	}

	private async setMode(next: ViewMode): Promise<void> {
		if (next === this.mode || !this.doc) return;
		if (next === 'xml') {
			await this.syncTreeToXmlBuffer();
			this.mode = 'xml';
		} else {
			if (this.xmlDirtyFromTree) {
				const ok = await this.applyXmlBufferToTree();
				if (!ok) {
					this.renderBody();
					return;
				}
			}
			this.mode = 'tree';
		}
		this.modeTreeBtn.classList.toggle('active', this.mode === 'tree');
		this.modeXmlBtn.classList.toggle('active', this.mode === 'xml');
		this.renderBody();
	}

	private async syncTreeToXmlBuffer(): Promise<void> {
		if (!this.doc) return;
		try {
			this.xmlBuffer = await plistToXml(this.doc);
			this.xmlError = null;
			this.xmlDirtyFromTree = false;
		} catch (error) {
			this.xmlError = String(error);
		}
	}

	private async applyXmlBufferToTree(): Promise<boolean> {
		try {
			const parsed = await plistParseXml(this.xmlBuffer);
			this.pushUndo();
			this.doc = parsed;
			this.xmlError = null;
			this.xmlDirtyFromTree = false;
			this.recomputeDirty();
			this.updateLivePill();
			return true;
		} catch (error) {
			this.xmlError = String(error);
			return false;
		}
	}

	private expandAll(): void {
		if (!this.doc) return;
		this.expanded = collectAllContainerKeys(this.doc);
		this.renderBody();
	}

	private collapseAll(): void {
		this.expanded = new Set<string>(['root']);
		this.renderBody();
	}

	/** Xcode (+) button behavior: on an expanded container (or root), adds a child;
	 *  on a collapsed container or scalar row, adds a sibling right below it. */
	private addAtPath(targetPath: PlistPath, kind: PlistNodeKind = 'string'): void {
		if (!this.doc) return;
		const target = getNodeAt(this.doc, targetPath);
		const isExpandedContainer =
			target !== null &&
			(target.kind === 'dict' || target.kind === 'array') &&
			(targetPath.length === 0 || this.expanded.has(pathKey(targetPath)));
		if (isExpandedContainer) {
			const res = addChildAt(this.doc, targetPath, kind);
			if (!res) return;
			this.expanded.add(pathKey(targetPath));
			this.editingKeyPath = target.kind === 'dict' ? res.addedPath : null;
			this.commitTree(res.root, res.addedPath);
			return;
		}
		const res = addSiblingAt(this.doc, targetPath, kind);
		if (!res) return;
		const parent = getNodeAt(this.doc, targetPath.slice(0, -1));
		this.editingKeyPath = parent?.kind === 'dict' ? res.addedPath : null;
		this.commitTree(res.root, res.addedPath);
	}

	private addAtSelection(kind: PlistNodeKind = 'string'): void {
		this.addAtPath(this.selectedPath ?? [], kind);
	}

	private sortSelectedOrRoot(direction: 'asc' | 'desc' = 'asc'): void {
		if (!this.doc) return;
		const sel = this.selectedPath ?? [];
		const node = getNodeAt(this.doc, sel);
		const targetPath = node?.kind === 'dict' ? sel : [];
		const sorted = sortDictAt(this.doc, targetPath, direction);
		if (sorted) this.commitTree(sorted, this.selectedPath);
	}

	private handleKeyDown(e: KeyboardEvent): void {
		const mod = e.metaKey || e.ctrlKey;
		if (mod && e.key.toLowerCase() === 's') {
			e.preventDefault();
			void this.save();
			return;
		}
		if (mod && e.key.toLowerCase() === 'f') {
			e.preventDefault();
			this.openFind();
			return;
		}
		const tag = (e.target as HTMLElement | null)?.tagName;
		const inInput = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
		if (inInput) return;

		if (mod && e.key.toLowerCase() === 'z') {
			e.preventDefault();
			if (e.shiftKey) this.redo();
			else this.undo();
			return;
		}
		if (mod && e.key.toLowerCase() === 'y') {
			e.preventDefault();
			this.redo();
			return;
		}
		if (this.mode !== 'tree' || !this.doc) return;

		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			e.preventDefault();
			if (e.altKey && this.selectedPath && this.selectedPath.length > 0) {
				const moved = moveItemAt(this.doc, this.selectedPath, e.key === 'ArrowUp' ? -1 : 1);
				if (moved) this.commitTree(moved.root, moved.movedPath);
				return;
			}
			const idx = this.visiblePaths.findIndex((p) => samePlistPath(p, this.selectedPath));
			const nextIdx = e.key === 'ArrowDown'
				? Math.min(this.visiblePaths.length - 1, idx + 1)
				: Math.max(0, idx - 1);
			if (this.visiblePaths[nextIdx]) {
				this.selectedPath = this.visiblePaths[nextIdx]!;
				this.renderBody();
			}
			return;
		}
		if (e.key === 'ArrowRight' && this.selectedPath) {
			const k = pathKey(this.selectedPath);
			if (!this.expanded.has(k)) {
				this.expanded.add(k);
				this.renderBody();
			}
			return;
		}
		if (e.key === 'ArrowLeft' && this.selectedPath) {
			const k = pathKey(this.selectedPath);
			if (this.expanded.has(k) && this.selectedPath.length > 0) {
				this.expanded.delete(k);
				this.renderBody();
			} else if (this.selectedPath.length > 0) {
				this.selectedPath = this.selectedPath.slice(0, -1);
				this.renderBody();
			}
			return;
		}
		if ((e.key === 'F2' || e.key === 'Enter') && this.selectedPath && this.selectedPath.length > 0) {
			const parent = getNodeAt(this.doc, this.selectedPath.slice(0, -1));
			if (parent?.kind === 'dict') {
				e.preventDefault();
				this.editingKeyPath = this.selectedPath;
				this.renderBody();
			}
			return;
		}
		if ((e.key === 'Delete' || e.key === 'Backspace') && this.selectedPath && this.selectedPath.length > 0) {
			e.preventDefault();
			const next = deleteAt(this.doc, this.selectedPath);
			if (next) this.commitTree(next, this.selectedPath.slice(0, -1));
		}
	}

	private renderBody(): void {
		if (!this.doc) return;
		if (this.mode === 'xml') {
			this.renderXmlMode();
			return;
		}
		this.renderTreeMode();
	}

	private renderXmlMode(): void {
		this.matchBadge.textContent = '';
		const banner = el('div', `plist-xml-banner${this.xmlError ? ' has-error' : ''}`);
		const msg = el('span', '', [
			this.xmlError
				? this.xmlError
				: this.format === 'binary'
					? t('plist.xml.binaryHint')
					: t('plist.xml.hint')
		]);
		const applyBtn = el('button', 'button secondary', [t('plist.xml.applyToTree')]) as HTMLButtonElement;
		applyBtn.type = 'button';
		applyBtn.addEventListener('click', () => {
			void this.applyXmlBufferToTree().then((ok) => {
				if (ok) {
					this.mode = 'tree';
					this.modeTreeBtn.classList.add('active');
					this.modeXmlBtn.classList.remove('active');
				}
				this.renderBody();
			});
		});
		banner.append(msg, applyBtn);

		const textarea = el('textarea', 'plist-xml-editor') as HTMLTextAreaElement;
		textarea.value = this.xmlBuffer;
		textarea.spellcheck = false;
		textarea.addEventListener('input', () => {
			this.xmlBuffer = textarea.value;
			this.xmlDirtyFromTree = true;
			this.recomputeDirty();
			this.updateLivePill();
		});

		const wrap = el('div', 'plist-xml-wrap', [banner, textarea]);
		this.bodyHost.replaceChildren(wrap);
		this.updateStatusPath();
	}

	private renderTreeMode(): void {
		const doc = this.doc!;
		const query = this.searchInput.value.trim();
		const head = el('div', 'plist-grid-head', [
			el('span', '', [t('plist.col.key')]),
			el('span', '', [t('plist.col.type')]),
			el('span', '', [t('plist.col.value')])
		]);

		const body = el('div', 'plist-grid-body');
		this.visiblePaths = [];
		let matchCount = 0;

		const renderSubtree = (
			node: PlistNode,
			path: PlistPath,
			rawLabel: string,
			parentKind: 'root' | 'dict' | 'array',
			depth: number
		): HTMLElement[] => {
			const friendly = parentKind === 'dict' ? displayPlistKey(rawLabel, this.showRawKeys) : rawLabel;
			const directHit =
				query !== '' &&
				(nodeDirectlyMatches(node, rawLabel, query) || friendly.toLowerCase().includes(query.toLowerCase()));
			const childRows: HTMLElement[] = [];
			const key = pathKey(path);
			const isContainer = node.kind === 'dict' || node.kind === 'array';
			const isExpanded = query !== '' || this.expanded.has(key);

			if (node.kind === 'dict') {
				node.entries.forEach((entry, i) => {
					const sub = renderSubtree(entry.value, [...path, i], entry.key, 'dict', depth + 1);
					childRows.push(...sub);
				});
			} else if (node.kind === 'array') {
				node.items.forEach((item, i) => {
					const sub = renderSubtree(item, [...path, i], `Item ${i}`, 'array', depth + 1);
					childRows.push(...sub);
				});
			}

			if (query !== '' && !directHit && childRows.length === 0) {
				return [];
			}
			if (directHit) matchCount++;

			this.visiblePaths.push(path);
			const rowEl = this.buildRow(node, path, rawLabel, friendly, parentKind, depth, isContainer, isExpanded, directHit);
			const out: HTMLElement[] = [rowEl];

			if (node.kind === 'data' && this.openDataDrawerKey === key) {
				out.push(this.buildDataDrawer(node, path));
			}
			if (isContainer && isExpanded) {
				out.push(...childRows);
			}
			return out;
		};

		const rows = renderSubtree(doc, [], this.rootDisplayName(), 'root', 0);
		if (rows.length === 0) {
			body.appendChild(el('div', 'dbc-capped', [t('plist.noMatch')]));
		} else {
			body.append(...rows);
		}
		this.matchBadge.textContent = query ? tf('plist.matches', matchCount) : '';
		this.bodyHost.replaceChildren(head, body);
		this.updateStatusPath();
	}

	private buildRow(
		node: PlistNode,
		path: PlistPath,
		rawLabel: string,
		displayLabel: string,
		parentKind: 'root' | 'dict' | 'array',
		depth: number,
		isContainer: boolean,
		isExpanded: boolean,
		directHit: boolean
	): HTMLElement {
		const key = pathKey(path);
		const isSelected = samePlistPath(this.selectedPath, path);
		const row = el('div', `plist-row${isSelected ? ' selected' : ''}${directHit ? ' match-hit' : ''}`);
		row.dataset.path = key;

		row.addEventListener('mousedown', () => {
			if (!samePlistPath(this.selectedPath, path)) {
				this.selectedPath = path;
				for (const elRow of this.bodyHost.querySelectorAll('.plist-row.selected')) {
					elRow.classList.remove('selected');
				}
				row.classList.add('selected');
				this.updateStatusPath();
			}
		});

		row.addEventListener('contextmenu', (e) => {
			e.preventDefault();
			this.selectedPath = path;
			this.updateStatusPath();
			showContextMenu(e.clientX, e.clientY, this.buildContextMenu(node, path, rawLabel, parentKind));
		});

		// 1. Key column (Xcode outline chevron + key label/input + circular + / - buttons)
		const keyCell = el('div', 'plist-key-cell');
		keyCell.style.paddingLeft = `${8 + depth * 16}px`;

		if (isContainer) {
			const toggle = el('button', 'plist-toggle', [icon(isExpanded ? 'chevron-down' : 'chevron-right')]) as HTMLButtonElement;
			toggle.type = 'button';
			toggle.addEventListener('click', (e) => {
				e.stopPropagation();
				if (this.expanded.has(key)) this.expanded.delete(key);
				else this.expanded.add(key);
				this.renderBody();
			});
			keyCell.appendChild(toggle);
		} else {
			keyCell.appendChild(el('span', 'plist-toggle-spacer'));
		}

		if (parentKind === 'dict' && samePlistPath(this.editingKeyPath, path)) {
			const keyInput = el('input', 'plist-inline-input key-editing') as HTMLInputElement;
			keyInput.type = 'text';
			keyInput.value = rawLabel;
			keyInput.setAttribute('list', this.keyDatalistId);
			const commitRename = () => {
				if (!this.doc) return;
				this.editingKeyPath = null;
				const nextKey = keyInput.value;
				if (nextKey !== rawLabel) {
					this.commitTree(renameKeyAt(this.doc, path, nextKey), path);
				} else {
					this.renderBody();
				}
			};
			keyInput.addEventListener('blur', commitRename);
			keyInput.addEventListener('keydown', (e) => {
				if (e.key === 'Enter') {
					e.preventDefault();
					keyInput.blur();
				} else if (e.key === 'Escape') {
					e.preventDefault();
					this.editingKeyPath = null;
					this.renderBody();
				}
			});
			keyCell.appendChild(keyInput);
			requestAnimationFrame(() => {
				keyInput.focus();
				keyInput.select();
			});
		} else {
			const isRawStyle = parentKind === 'dict' && (this.showRawKeys || displayLabel === rawLabel);
			const keyLabel = el(
				'span',
				`plist-key-label${isRawStyle ? ' is-raw' : ''}${parentKind === 'array' ? ' array-index' : ''}${parentKind === 'root' ? ' root-label' : ''}`,
				[displayLabel]
			);
			keyLabel.title = displayLabel !== rawLabel ? `${displayLabel} (${rawLabel})` : rawLabel;
			if (parentKind === 'dict') {
				keyLabel.addEventListener('dblclick', (e) => {
					e.stopPropagation();
					this.editingKeyPath = path;
					this.renderBody();
				});
			}
			keyCell.appendChild(keyLabel);
		}

		// Xcode circular (+) and (-) buttons inside the Key column
		const xcodeBtns = el('div', 'plist-xcode-btns');
		const plusBtn = el('button', 'plist-circle-btn plus', ['+']) as HTMLButtonElement;
		plusBtn.type = 'button';
		plusBtn.title = isContainer && (path.length === 0 || isExpanded) ? t('plist.menu.addChild') : t('plist.menu.addSibling');
		plusBtn.setAttribute('aria-label', plusBtn.title);
		plusBtn.addEventListener('click', (e) => {
			e.stopPropagation();
			this.addAtPath(path);
		});
		xcodeBtns.appendChild(plusBtn);

		if (parentKind !== 'root') {
			const minusBtn = el('button', 'plist-circle-btn minus', ['−']) as HTMLButtonElement;
			minusBtn.type = 'button';
			minusBtn.title = t('plist.menu.delete');
			minusBtn.setAttribute('aria-label', t('plist.menu.delete'));
			minusBtn.addEventListener('click', (e) => {
				e.stopPropagation();
				if (!this.doc) return;
				const next = deleteAt(this.doc, path);
				if (next) this.commitTree(next, path.slice(0, -1));
			});
			xcodeBtns.appendChild(minusBtn);
		}
		keyCell.appendChild(xcodeBtns);

		// 2. Type column (VS Code flat dropdown)
		const typeSelect = el('select', 'plist-type-select') as HTMLSelectElement;
		for (const k of ALL_PLIST_KINDS) {
			const opt = el('option', '', [KIND_LABELS[k]]) as HTMLOptionElement;
			opt.value = k;
			opt.selected = k === node.kind;
			typeSelect.appendChild(opt);
		}
		typeSelect.addEventListener('change', () => {
			if (!this.doc) return;
			const nextKind = typeSelect.value as PlistNodeKind;
			if (nextKind === node.kind) return;
			const converted = convertNodeKind(node, nextKind);
			if (nextKind === 'dict' || nextKind === 'array') this.expanded.add(key);
			this.commitTree(replaceNodeAt(this.doc, path, converted), path);
		});
		const typeCell = el('div', 'plist-type-cell', [typeSelect]);

		// 3. Value column
		const valCell = this.buildValueCell(node, path, key);

		row.append(keyCell, typeCell, valCell);
		return row;
	}

	private buildValueCell(node: PlistNode, path: PlistPath, key: string): HTMLElement {
		const cell = el('div', 'plist-val-cell');

		switch (node.kind) {
			case 'dict': {
				const count = node.entries.length;
				cell.appendChild(
					el('span', 'plist-container-summary', [count === 1 ? t('plist.itemOne') : tf('plist.items', count)])
				);
				return cell;
			}
			case 'array': {
				const count = node.items.length;
				cell.appendChild(
					el('span', 'plist-container-summary', [count === 1 ? t('plist.itemOne') : tf('plist.items', count)])
				);
				return cell;
			}
			case 'string': {
				const input = el('input', 'plist-inline-input') as HTMLInputElement;
				input.type = 'text';
				input.value = node.value;
				input.addEventListener('change', () => {
					if (!this.doc || input.value === node.value) return;
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'string', value: input.value }), path);
				});
				cell.appendChild(input);
				return cell;
			}
			case 'integer': {
				const input = el('input', 'plist-inline-input') as HTMLInputElement;
				input.type = 'text';
				input.value = node.value;
				input.addEventListener('input', () => {
					input.classList.toggle('invalid', !/^-?\d+$/.test(input.value.trim()));
				});
				input.addEventListener('change', () => {
					const trimmed = input.value.trim();
					if (!this.doc || !/^-?\d+$/.test(trimmed)) {
						input.value = node.value;
						input.classList.remove('invalid');
						return;
					}
					if (trimmed === node.value) return;
					const unsigned = !trimmed.startsWith('-') && BigInt(trimmed) > 9223372036854775807n;
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'integer', value: trimmed, unsigned }), path);
				});
				cell.appendChild(input);
				return cell;
			}
			case 'real': {
				const input = el('input', 'plist-inline-input') as HTMLInputElement;
				input.type = 'text';
				input.value = String(node.value);
				input.addEventListener('input', () => {
					const v = Number(input.value.trim());
					input.classList.toggle('invalid', input.value.trim() === '' || !Number.isFinite(v));
				});
				input.addEventListener('change', () => {
					const v = Number(input.value.trim());
					if (!this.doc || input.value.trim() === '' || !Number.isFinite(v)) {
						input.value = String(node.value);
						input.classList.remove('invalid');
						return;
					}
					if (v === node.value) return;
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'real', value: v }), path);
				});
				cell.appendChild(input);
				return cell;
			}
			case 'boolean': {
				// Xcode-style YES / NO flat dropdown
				const sel = el('select', 'plist-bool-select') as HTMLSelectElement;
				const optYes = el('option', '', ['YES']) as HTMLOptionElement;
				optYes.value = 'true';
				optYes.selected = node.value;
				const optNo = el('option', '', ['NO']) as HTMLOptionElement;
				optNo.value = 'false';
				optNo.selected = !node.value;
				sel.append(optYes, optNo);
				sel.addEventListener('change', () => {
					if (!this.doc) return;
					const nextVal = sel.value === 'true';
					if (nextVal === node.value) return;
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'boolean', value: nextVal }), path);
				});
				cell.appendChild(sel);
				return cell;
			}
			case 'date': {
				const input = el('input', 'plist-inline-input') as HTMLInputElement;
				input.type = 'text';
				input.value = node.value;
				input.placeholder = 'YYYY-MM-DDTHH:MM:SSZ';
				input.addEventListener('change', () => {
					if (!this.doc || input.value.trim() === node.value) return;
					const parsed = Date.parse(input.value.trim());
					if (Number.isNaN(parsed)) {
						input.classList.add('invalid');
						return;
					}
					input.classList.remove('invalid');
					const iso = new Date(parsed).toISOString().replace(/\.\d{3}Z$/, 'Z');
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'date', value: iso }), path);
				});
				const nowBtn = el('button', 'plist-date-now', [t('plist.date.now')]) as HTMLButtonElement;
				nowBtn.type = 'button';
				nowBtn.addEventListener('click', () => {
					if (!this.doc) return;
					const iso = new Date().toISOString().replace(/\.\d{3}Z$/, 'Z');
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'date', value: iso }), path);
				});
				cell.append(input, nowBtn);
				return cell;
			}
			case 'data': {
				const len = dataByteLength(node.base64);
				let previewText = '<>';
				try {
					previewText = formatXcodeDataPreview(base64ToBytes(node.base64));
				} catch {
					previewText = `<${node.base64.slice(0, 24)}>`;
				}
				const preview = el('span', 'plist-data-preview', [previewText]);
				const badge = el('span', 'plist-data-badge', [`${len} B`]);
				const editBtn = el('button', 'plist-date-now', [
					this.openDataDrawerKey === key ? t('plist.data.close') : t('plist.data.edit')
				]) as HTMLButtonElement;
				editBtn.type = 'button';
				editBtn.addEventListener('click', () => {
					this.openDataDrawerKey = this.openDataDrawerKey === key ? null : key;
					this.renderBody();
				});
				cell.append(el('div', 'plist-data-pill', [preview, badge]), editBtn);
				return cell;
			}
			case 'uid': {
				const input = el('input', 'plist-inline-input') as HTMLInputElement;
				input.type = 'text';
				input.value = String(node.value);
				input.addEventListener('change', () => {
					const trimmed = input.value.trim();
					const num = Number(trimmed);
					if (!this.doc || !/^\d+$/.test(trimmed) || !Number.isSafeInteger(num)) {
						input.value = String(node.value);
						return;
					}
					if (num === node.value) return;
					this.commitTree(replaceNodeAt(this.doc, path, { kind: 'uid', value: num }), path);
				});
				cell.appendChild(input);
				return cell;
			}
		}
	}

	private buildDataDrawer(node: Extract<PlistNode, { kind: 'data' }>, path: PlistPath): HTMLElement {
		const bytes = (() => {
			try { return base64ToBytes(node.base64); } catch { return new Uint8Array(0); }
		})();

		const mkTab = (mode: DataEditMode, label: string) => {
			const b = el('button', `plist-seg-btn${this.dataEditMode === mode ? ' active' : ''}`, [label]) as HTMLButtonElement;
			b.type = 'button';
			b.addEventListener('click', () => {
				this.dataEditMode = mode;
				this.renderBody();
			});
			return b;
		};

		const tabs = el('div', 'plist-seg', [
			mkTab('hex', 'Hex'),
			mkTab('base64', 'Base64'),
			mkTab('utf8', 'UTF-8')
		]);

		const errEl = el('span', 'plist-data-error');
		const textarea = el('textarea', 'plist-data-textarea') as HTMLTextAreaElement;
		textarea.spellcheck = false;
		if (this.dataEditMode === 'hex') textarea.value = bytesToHex(bytes);
		else if (this.dataEditMode === 'base64') textarea.value = node.base64;
		else textarea.value = bytesToUtf8Preview(bytes);

		const applyBtn = el('button', 'button', [t('plist.data.apply')]) as HTMLButtonElement;
		applyBtn.type = 'button';
		applyBtn.addEventListener('click', () => {
			if (!this.doc) return;
			let nextB64: string;
			if (this.dataEditMode === 'hex') {
				const parsed = hexToBytes(textarea.value);
				if (!parsed) {
					errEl.textContent = t('plist.data.badHex');
					return;
				}
				nextB64 = bytesToBase64(parsed);
			} else if (this.dataEditMode === 'base64') {
				try {
					const parsed = base64ToBytes(textarea.value);
					nextB64 = bytesToBase64(parsed);
				} catch {
					errEl.textContent = t('plist.data.badBase64');
					return;
				}
			} else {
				nextB64 = utf8ToBase64(textarea.value);
			}
			errEl.textContent = '';
			this.commitTree(replaceNodeAt(this.doc, path, { kind: 'data', base64: nextB64 }), path);
		});

		const head = el('div', 'plist-data-drawer-head', [tabs, errEl, applyBtn]);
		return el('div', 'plist-data-drawer', [head, textarea]);
	}

	private buildContextMenu(
		node: PlistNode,
		path: PlistPath,
		rawLabel: string,
		parentKind: 'root' | 'dict' | 'array'
	): MenuEntry[] {
		const isContainer = node.kind === 'dict' || node.kind === 'array';
		const entries: MenuEntry[] = [];

		if (isContainer) {
			entries.push({
				label: t('plist.menu.addChild'),
				run: () => {
					if (!this.doc) return;
					const res = addChildAt(this.doc, path, 'string');
					if (!res) return;
					this.expanded.add(pathKey(path));
					this.editingKeyPath = node.kind === 'dict' ? res.addedPath : null;
					this.commitTree(res.root, res.addedPath);
				}
			});
		}
		if (parentKind !== 'root') {
			entries.push({
				label: t('plist.menu.addSibling'),
				run: () => {
					if (!this.doc) return;
					const res = addSiblingAt(this.doc, path, 'string');
					if (!res) return;
					this.editingKeyPath = parentKind === 'dict' ? res.addedPath : null;
					this.commitTree(res.root, res.addedPath);
				}
			});
		}
		if (parentKind === 'dict') {
			entries.push({
				label: t('plist.menu.renameKey'),
				keybinding: 'F2',
				run: () => {
					this.editingKeyPath = path;
					this.renderBody();
				}
			});
		}
		if (parentKind !== 'root') {
			entries.push(
				{
					label: t('plist.menu.duplicate'),
					run: () => {
						if (!this.doc) return;
						const dup = duplicateAt(this.doc, path);
						if (dup) this.commitTree(dup.root, dup.addedPath);
					}
				},
				'separator',
				{
					label: t('plist.menu.moveUp'),
					keybinding: 'Alt+Up',
					run: () => {
						if (!this.doc) return;
						const moved = moveItemAt(this.doc, path, -1);
						if (moved) this.commitTree(moved.root, moved.movedPath);
					}
				},
				{
					label: t('plist.menu.moveDown'),
					keybinding: 'Alt+Down',
					run: () => {
						if (!this.doc) return;
						const moved = moveItemAt(this.doc, path, 1);
						if (moved) this.commitTree(moved.root, moved.movedPath);
					}
				}
			);
		}
		if (node.kind === 'dict') {
			entries.push(
				'separator',
				{
					label: t('plist.menu.sortAsc'),
					run: () => {
						if (!this.doc) return;
						const sorted = sortDictAt(this.doc, path, 'asc');
						if (sorted) this.commitTree(sorted, path);
					}
				},
				{
					label: t('plist.menu.sortDesc'),
					run: () => {
						if (!this.doc) return;
						const sorted = sortDictAt(this.doc, path, 'desc');
						if (sorted) this.commitTree(sorted, path);
					}
				}
			);
		}

		entries.push(
			'separator',
			{
				label: this.showRawKeys ? t('plist.menu.showFriendlyKeys') : t('plist.menu.showRawKeys'),
				run: () => {
					this.showRawKeys = !this.showRawKeys;
					this.rawKeysBtn.classList.toggle('active', this.showRawKeys);
					this.renderBody();
				}
			},
			'separator',
			{
				label: t('plist.menu.copyKeyPath'),
				run: () => {
					if (!this.doc) return;
					void writeText(formatKeyPath(this.doc, path));
				}
			},
			{
				label: t('plist.menu.copyValue'),
				run: () => {
					void writeText(scalarSummary(node));
				}
			},
			{
				label: t('plist.menu.copyJson'),
				run: () => {
					const payload = parentKind === 'dict' && getEntryAt(this.doc!, path)
						? { [rawLabel]: plistNodeToJsonValue(node) }
						: plistNodeToJsonValue(node);
					void writeText(JSON.stringify(payload, null, 2));
				}
			},
			{
				label: t('plist.menu.copyXml'),
				run: () => {
					void plistToXml(node).then((xml) => writeText(xml)).catch(() => undefined);
				}
			}
		);

		if (parentKind !== 'root') {
			entries.push('separator', {
				label: t('plist.menu.delete'),
				keybinding: 'Delete',
				run: () => {
					if (!this.doc) return;
					const next = deleteAt(this.doc, path);
					if (next) this.commitTree(next, path.slice(0, -1));
				}
			});
		}

		return entries;
	}
}
