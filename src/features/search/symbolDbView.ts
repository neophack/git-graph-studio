// The Symbol Database page (plan M4): the whole index as one collapsible tree — folders,
// files, declarations — with per-symbol reference counts, a name filter, and a rebuild
// action. The same backend shape (`symbol_tree`) serves the MCP server's `symbol_tree`
// tool, so what the page shows is exactly what an AI assistant is told.

import { Channel } from '../../platform/ipc/core';
import { symbolTree, symbolsRebuild } from '../../platform/ipc/symbols';

import { onLocaleChange, t } from '../../platform/i18n';
import { KIND_ICONS } from './contextView';
import { actionButton, el, icon } from '../../platform/ui/index';

import './symbolDb.css';


import type { TreeFile, TreeSymbol } from '../../platform/ipc/symbols';
export type { TreeFile, TreeSymbol };

/** A folder of the tree: nested folders and the files directly in it. */
export interface FolderNode {
	name: string;
	/** The folder's repo-relative path ('' for the root). */
	path: string;
	folders: FolderNode[];
	files: TreeFile[];
}

/** Group the path-sorted file list into the nested folder tree the page renders — the
 *  returned node is the root (its  are the top-level ones). Pure, so the tests
 *  shape it without a backend. */
export function buildTree(files: TreeFile[]): FolderNode {
	const root: FolderNode = { name: '', path: '', folders: [], files: [] };
	const childrenOf = new Map<FolderNode, Map<string, FolderNode>>();
	const folderAt = (segments: string[]): FolderNode => {
		let node = root;
		let path = '';
		for (const segment of segments) {
			path = path ? `${path}/${segment}` : segment;
			let byName = childrenOf.get(node);
			if (!byName) {
				byName = new Map();
				childrenOf.set(node, byName);
			}
			let next = byName.get(segment);
			if (!next) {
				next = { name: segment, path, folders: [], files: [] };
				byName.set(segment, next);
				node.folders.push(next);
			}
			node = next;
		}
		return node;
	};
	for (const file of files) {
		const segments = file.path.split('/');
		segments.pop();
		const folder = folderAt(segments);
		folder.files.push({ ...file, path: file.path });
	}
	const sortNode = (node: FolderNode): void => {
		if (node.files.length > 1) node.files.sort((a, b) => a.path.localeCompare(b.path));
		if (node.folders.length > 1) node.folders.sort((a, b) => a.name.localeCompare(b.name));
		for (const folder of node.folders) sortNode(folder);
	};
	sortNode(root);
	return root;
}

/** How many files and symbols a subtree holds, for the folder rows' counters. */
export function subtreeCounts(folders: FolderNode[], files: TreeFile[]): { files: number; symbols: number } {
	let fileCount = files.length;
	let symbols = files.reduce((sum, file) => sum + file.symbols.length, 0);
	for (const folder of folders) {
		const nested = subtreeCounts(folder.folders, folder.files);
		fileCount += nested.files;
		symbols += nested.symbols;
	}
	return { files: fileCount, symbols };
}

/** One category of the Categories mode: every symbol of one kind across the whole index. */
export interface CategoryNode {
	/** The kind exactly as the index spells it ('function', 'struct', …). */
	kind: string;
	/** The row label: the kind with its first letter capitalised. */
	label: string;
	/** The category's symbols, name-alphabetical, each with its declaring file. */
	symbols: { file: TreeFile; symbol: TreeSymbol }[];
}

/** Fold the file list into kind categories — kinds alphabetical, each kind's symbols
 *  name-alphabetical. Pure, so the tests shape it without a backend. */
export function buildCategories(files: TreeFile[]): CategoryNode[] {
	const byKind = new Map<string, { file: TreeFile; symbol: TreeSymbol }[]>();
	for (const file of files) {
		for (const symbol of file.symbols) {
			const bucket = byKind.get(symbol.kind);
			if (bucket) bucket.push({ file, symbol });
			else byKind.set(symbol.kind, [{ file, symbol }]);
		}
	}
	const categories = Array.from(byKind.entries(), ([kind, symbols]) => ({
		kind,
		label: kind.charAt(0).toUpperCase() + kind.slice(1),
		symbols
	}));
	categories.sort((a, b) => a.kind.localeCompare(b.kind));
	for (const category of categories) {
		category.symbols.sort(
			(a, b) => a.symbol.name.localeCompare(b.symbol.name) || a.file.path.localeCompare(b.file.path) || a.symbol.line - b.symbol.line
		);
	}
	return categories;
}

/** The row keys of Categories mode, prefixed so they can never collide with the folders
 *  tree's path-and-line keys (nor with each other across kinds). */
const categoryKey = (kind: string): string => `kind:${kind}`;
const categorySymbolKey = (kind: string, path: string, line: number): string => `${categoryKey(kind)}:${path}:${line}`;

/** One visible row's identity and content — what the render's reconciliation compares
 *  before keeping an existing row's DOM (element, listeners included) instead of rebuilding. */
interface RowSpec {
	/** The folder path, file path, or `file:line` of a symbol (a `kind:`-prefixed key in
	 *  Categories mode) — unique per visible row. */
	key: string;
	container: boolean;
	glyph: string;
	label: string;
	description: string;
	tail: string | null;
	/** A symbol row's click handler (the open target folded in); a container row toggles
	 *  its own key instead. */
	onOpen: (() => void) | null;
}

const SD_RENDER_PAGE = 500;
const SD_DEBOUNCE_THRESHOLD = 500;

export class SymbolDatabaseView {
	private readonly list: HTMLElement;
	private files: TreeFile[] = [];
	private loading = true;
	/** Collapsed node keys (the folder or file path, or a Categories-mode `kind:` key); a
	 *  filter overrides the collapsing. */
	private collapsed = new Set<string>();
	private filter = '';
	private filterTimer: ReturnType<typeof setTimeout> | null = null;
	private renderLimit = SD_RENDER_PAGE;
	/** What the body renders: the folders tree (the default) or the kind categories. */
	private mode: 'folders' | 'categories' = 'folders';
	/** Cached folder tree, precomputed folder counts, and kind categories — rebuilt only
	 *  when `load` lands new data, never on a toggle or filter keystroke. */
	private treeRoot: FolderNode = { name: '', path: '', folders: [], files: [] };
	private folderCounts = new Map<string, { files: number; symbols: number }>();
	private totalCounts = { files: 0, symbols: 0 };
	private categories: CategoryNode[] = [];

	onOpen: ((path: string, line: number) => void) | null = null;

	constructor(container: HTMLElement) {
		container.classList.add('symbol-db');
		const header = el('div', 'sd-header');
		this.title = el('span', 'sd-title', [t('symbols.page.title')]);
		this.filterInput = el('input', 'sd-filter') as HTMLInputElement;
		this.filterInput.type = 'search';
		this.filterInput.placeholder = t('symbols.page.filter');
		this.filterInput.setAttribute('aria-label', t('symbols.page.filter'));
		this.filterInput.addEventListener('input', () => {
			const apply = () => {
				this.filter = this.filterInput.value.trim().toLowerCase();
				this.renderLimit = SD_RENDER_PAGE;
				this.render();
			};
			if (this.filterTimer !== null) { clearTimeout(this.filterTimer); this.filterTimer = null; }
			if (this.files.length < SD_DEBOUNCE_THRESHOLD) {
				apply();
			} else {
				this.filterTimer = setTimeout(() => { this.filterTimer = null; apply(); }, 100);
			}
		});
		this.modeFolders = el('button', 'sd-mode-btn active');
		this.modeFolders.type = 'button';
		this.modeFolders.textContent = t('symbols.page.byFolder');
		this.modeFolders.setAttribute('aria-pressed', 'true');
		this.modeFolders.addEventListener('click', () => this.setMode('folders'));
		this.modeCategories = el('button', 'sd-mode-btn');
		this.modeCategories.type = 'button';
		this.modeCategories.textContent = t('symbols.page.byCategory');
		this.modeCategories.setAttribute('aria-pressed', 'false');
		this.modeCategories.addEventListener('click', () => this.setMode('categories'));
		header.append(
			icon('symbol-class'),
			this.title,
			this.filterInput,
			el('div', 'sd-mode', [this.modeFolders, this.modeCategories]),
			el('div', 'actions', [
				actionButton('collapse-all', t('symbols.page.collapseAll'), () => this.setCollapsed(true)),
				actionButton('expand-all', t('symbols.page.expandAll'), () => this.setCollapsed(false)),
				actionButton('refresh', t('symbols.rebuild'), () => void this.rebuild())
			])
		);
		this.list = el('div', 'sd-list');
		this.list.setAttribute('role', 'tree');
		this.list.setAttribute('aria-label', t('symbols.page.title'));
		container.append(header, this.list);
		// The switch's labels are built once, so a display-language switch relabels them in
		// place (the view has no other rebuild path).
		onLocaleChange(() => {
			this.modeFolders.textContent = t('symbols.page.byFolder');
			this.modeCategories.textContent = t('symbols.page.byCategory');
		});
		this.render();
	}

	private readonly title: HTMLElement;
	private readonly filterInput: HTMLInputElement;
	private readonly modeFolders: HTMLButtonElement;
	private readonly modeCategories: HTMLButtonElement;

	/** Fetch the index outline and render it (the tab's open, or a rebuild's refresh). */
	async load(): Promise<void> {
		this.loading = true;
		this.render();
		try {
			this.files = (await symbolTree()) ?? [];
		} catch {
			this.files = [];
		}
		this.rebuildCaches();
		this.renderLimit = SD_RENDER_PAGE;
		this.loading = false;
		this.render();
	}

	private rebuildCaches(): void {
		this.treeRoot = buildTree(this.files);
		this.folderCounts.clear();
		const computeCounts = (node: FolderNode): { files: number; symbols: number } => {
			let fileCount = node.files.length;
			let symbolCount = 0;
			for (const f of node.files) symbolCount += f.symbols.length;
			for (const child of node.folders) {
				const sub = computeCounts(child);
				fileCount += sub.files;
				symbolCount += sub.symbols;
			}
			const res = { files: fileCount, symbols: symbolCount };
			if (node.path) this.folderCounts.set(node.path, res);
			return res;
		};
		this.totalCounts = computeCounts(this.treeRoot);
		this.categories = buildCategories(this.files);
	}

	private async rebuild(): Promise<void> {
		const onEvent = new Channel<{ kind: string }>();
		onEvent.onmessage = () => undefined; // the status bar follows the progress; the page reloads at the end
		try {
			await symbolsRebuild(onEvent);
		} catch {
			// An old backend or a cancelled build: the outline stands as it is.
		}
		await this.load();
	}

	private setCollapsed(collapsed: boolean): void {
		this.collapsed.clear();
		if (!collapsed) {
			this.renderLimit = SD_RENDER_PAGE;
			this.render();
			return;
		}
		if (this.mode === 'categories') {
			for (const category of this.categories) this.collapsed.add(categoryKey(category.kind));
		} else {
			const walk = (folders: FolderNode[]): void => {
				for (const folder of folders) {
					this.collapsed.add(folder.path);
					walk(folder.folders);
				}
			};
			walk(this.treeRoot.folders);
			for (const file of this.files) this.collapsed.add(file.path);
		}
		this.renderLimit = SD_RENDER_PAGE;
		this.render();
	}

	/** One node's children are visible when it is not collapsed — or when the filter needs
	 *  them open to show a match. */
	private isOpen(key: string): boolean {
		return this.filter !== '' || !this.collapsed.has(key);
	}

	private matches(symbol: TreeSymbol): boolean {
		return this.filter === '' || symbol.name.toLowerCase().includes(this.filter);
	}

	render(): void {
		const total = this.totalCounts;
		this.title.textContent = this.loading
			? `${t('symbols.indexing')}…`
			: `${total.files} ${t('symbols.page.files')} · ${total.symbols} ${t('symbols.page.symbols')}`;
		if (!this.loading && this.files.length === 0) {
			this.list.textContent = '';
			this.list.appendChild(el('div', 'sd-empty', [t('symbols.page.empty')]));
			return;
		}
		const rows: { spec: RowSpec; depth: number }[] = [];
		if (this.mode === 'categories') this.collectCategoryRows(rows);
		else {
			const matchedFolders = this.filter !== '' ? this.computeMatchingFolders(this.treeRoot) : null;
			this.collectRows(this.treeRoot.folders, this.treeRoot.files, 0, rows, matchedFolders);
		}
		const truncated = rows.length > this.renderLimit;
		this.reconcile(truncated ? rows.slice(0, this.renderLimit) : rows, truncated ? rows.length - this.renderLimit : 0);
	}

	private computeMatchingFolders(root: FolderNode): Set<string> {
		const matched = new Set<string>();
		const walk = (node: FolderNode): boolean => {
			let any = false;
			for (const child of node.folders) {
				if (walk(child)) any = true;
			}
			for (const file of node.files) {
				if (file.symbols.some((symbol) => this.matches(symbol))) any = true;
			}
			if (any && node.path) matched.add(node.path);
			return any;
		};
		walk(root);
		return matched;
	}

	/** Switch the body between the folders tree and the kind categories. The outline is
	 *  already cached — the backend is never asked again. */
	private setMode(mode: 'folders' | 'categories'): void {
		if (this.mode === mode) return;
		this.mode = mode;
		this.renderLimit = SD_RENDER_PAGE;
		this.modeFolders.classList.toggle('active', mode === 'folders');
		this.modeFolders.setAttribute('aria-pressed', String(mode === 'folders'));
		this.modeCategories.classList.toggle('active', mode === 'categories');
		this.modeCategories.setAttribute('aria-pressed', String(mode === 'categories'));
		this.render();
	}

	/** The visible rows in Categories mode: one collapsible group per kind (alphabetical,
	 *  the counter reading what is listed beneath it), each followed by its symbols. A
	 *  filter keeps a group on screen while its category name matches — the whole category
	 *  shows then — or while one of its symbol names matches, those symbols alone showing. */
	private collectCategoryRows(out: { spec: RowSpec; depth: number }[]): void {
		for (const category of this.categories) {
			const labelMatch =
				this.filter !== '' && (category.label.toLowerCase().includes(this.filter) || category.kind.toLowerCase().includes(this.filter));
			const shown = labelMatch ? category.symbols : category.symbols.filter((entry) => this.matches(entry.symbol));
			if (this.filter !== '' && shown.length === 0) continue;
			const key = categoryKey(category.kind);
			out.push({
				depth: 0,
				spec: {
					key,
					container: true,
					glyph: KIND_ICONS[category.kind] ?? 'symbol-variable',
					label: category.label,
					description: `${shown.length} ${t('symbols.page.symbols')}`,
					tail: null,
					onOpen: null
				}
			});
			if (!this.isOpen(key)) continue;
			for (const { file, symbol } of shown) {
				out.push({
					depth: 1,
					spec: {
						key: categorySymbolKey(category.kind, file.path, symbol.line),
						container: false,
						glyph: KIND_ICONS[symbol.kind] ?? 'symbol-variable',
						label: symbol.name,
						description: file.path,
						tail: `${symbol.line + 1} · ${symbol.refs} ${t('symbols.page.refs')}`,
						onOpen: () => this.onOpen?.(file.path, symbol.line + 1)
					}
				});
			}
		}
	}

	/** The visible rows in tree order: folders first (each followed by its subtree), then
	 *  the files, each open file followed by its declarations. Pure assembly — the DOM
	 *  changes only in `reconcile`. */
	private collectRows(folders: FolderNode[], files: TreeFile[], depth: number, out: { spec: RowSpec; depth: number }[], matchedFolders: Set<string> | null): void {
		for (const folder of folders) {
			if (matchedFolders !== null && !matchedFolders.has(folder.path)) continue;
			const counts = this.folderCounts.get(folder.path) ?? { files: 0, symbols: 0 };
			out.push({
				depth,
				spec: { key: folder.path, container: true, glyph: 'folder', label: folder.name, description: `${counts.files} ${t('symbols.page.files')}`, tail: null, onOpen: null }
			});
			if (this.isOpen(folder.path)) this.collectRows(folder.folders, folder.files, depth + 1, out, matchedFolders);
		}
		for (const file of files) {
			// With a filter, a file stays on screen only while one of its symbols matches.
			if (this.filter !== '' && !file.symbols.some((symbol) => this.matches(symbol))) continue;
			const name = file.path.slice(file.path.lastIndexOf('/') + 1);
			const directory = file.path.includes('/') ? file.path.slice(0, file.path.lastIndexOf('/')) : '';
			out.push({
				depth,
				spec: { key: file.path, container: true, glyph: 'file', label: name, description: `${file.symbols.length} ${t('symbols.page.symbols')}`, tail: directory, onOpen: null }
			});
			if (!this.isOpen(file.path)) continue;
			for (const symbol of file.symbols) {
				if (!this.matches(symbol)) continue;
				out.push({
					depth: depth + 1,
					spec: {
						key: `${file.path}:${symbol.line}`,
						container: false,
						glyph: KIND_ICONS[symbol.kind] ?? 'symbol-variable',
						label: symbol.name,
						description: symbol.kind,
						tail: `${symbol.line + 1} · ${symbol.refs} ${t('symbols.page.refs')}`,
						onOpen: () => this.onOpen?.(file.path, symbol.line + 1)
					}
				});
			}
		}
	}

	/** Rebuild only the rows whose content changed: a keystroke in the filter, a folder
	 *  toggle or a reload keeps every unchanged visible row's element (its listeners ride
	 *  along), so a 20k-symbol index never re-creates thousands of rows per keystroke. */
	private reconcile(rows: { spec: RowSpec; depth: number }[], remaining = 0): void {
		const existing = new Map<string, HTMLElement>();
		for (const child of Array.from(this.list.children) as HTMLElement[]) {
			if (child.dataset['key'] !== undefined) existing.set(child.dataset['key']!, child);
		}
		const next: HTMLElement[] = [];
		const keep = new Set<HTMLElement>();
		for (const { spec, depth } of rows) {
			// The signature is every input the row's DOM derives from; an unchanged one
			// keeps its element.
			const signature = [depth, spec.container ? 'c' : 'f', this.isOpen(spec.key) ? 'open' : 'closed', spec.glyph, spec.label, spec.description, spec.tail ?? ''].join('\u0000');
			const current = existing.get(spec.key);
			if (current && current.dataset['sig'] === signature) {
				keep.add(current);
				next.push(current);
				continue;
			}
			const row = this.row(spec, depth, signature);
			keep.add(row);
			next.push(row);
		}
		for (const child of Array.from(this.list.children) as HTMLElement[]) {
			if (!keep.has(child)) child.remove();
		}
		// Restore the tree order — skipped entirely when it already holds (the common
		// keystroke): every append of a kept row is a move, and a no-op order moves nothing.
		const unchanged = next.length === this.list.children.length && next.every((node, index) => this.list.children[index] === node);
		if (!unchanged) {
			const frag = document.createDocumentFragment();
			for (const node of next) frag.appendChild(node);
			this.list.appendChild(frag);
		}
		if (remaining > 0) {
			const more = el('button', 'sd-more', [`Show more (${remaining.toLocaleString()} remaining)`]) as HTMLButtonElement;
			more.type = 'button';
			more.addEventListener('click', () => {
				this.renderLimit += SD_RENDER_PAGE;
				this.render();
			});
			this.list.appendChild(more);
		}
	}

	private toggle(key: string): void {
		if (this.collapsed.has(key)) this.collapsed.delete(key);
		else this.collapsed.add(key);
		this.render();
	}

	/** One tree row: twistie + icon + label + description + tail, at an indentation depth.
	 *  `signature` is what reconciliation compared; a row carries it forward in its dataset. */
	private row(spec: RowSpec, depth: number, signature: string): HTMLElement {
		const row = el('div', 'sd-row' + (spec.container ? ' container' : ''));
		row.dataset['key'] = spec.key;
		row.dataset['sig'] = signature;
		row.style.setProperty('--depth', String(depth));
		row.setAttribute('role', 'treeitem');
		if (spec.container) row.setAttribute('aria-expanded', this.isOpen(spec.key) ? 'true' : 'false');
		const parts = [spec.label, spec.description, spec.tail].filter((part): part is string => Boolean(part));
		if (parts.length > 0) row.title = parts.join('\n');
		const twistie = el('span', 'twistie', [icon(spec.container ? (this.isOpen(spec.key) ? 'chevron-down' : 'chevron-right') : 'none')]);
		twistie.tabIndex = -1;
		row.append(twistie, icon(spec.glyph), el('span', 'label', [spec.label]));
		if (spec.description) row.appendChild(el('span', 'description', [spec.description]));
		if (spec.tail !== null) row.appendChild(el('span', 'tail', [spec.tail]));
		if (spec.container) row.addEventListener('click', () => this.toggle(spec.key));
		else row.addEventListener('click', () => spec.onOpen?.());
		return row;
	}
}
