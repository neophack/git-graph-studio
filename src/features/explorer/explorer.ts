// The Explorer view: the folder tree (lazy, with VS Code's indent guides, twisties and
// codicon file/folder icons), git status decorations, the title actions (new file / new
// folder / refresh / collapse all), inline new/rename inputs, the context menu with VS
// Code's clipboard group (Copy / Cut / Paste / Duplicate over the selection), and the
// "Find in Folder" hand-off to the Search view.

import { copyInto, createFile, createFolder, deletePath, type DirEntryInfo, listDir, listDirPage, pasteCopy, pasteMove, renamePath } from '../../platform/ipc/fs';
import { openPath, revealItemInDir } from '@tauri-apps/plugin-opener';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';

import { fileIcon, fileIconColor } from '../../platform/fileIcons';
import { mediaMime } from '../../platform/markdown';
import type { StatusMap } from '../../platform/ipc/scm';
import { contextUri, matchingCustomEditors, menuSection, resourceContext } from '../extensions';
import { t, tf } from '../../platform/i18n';
import { coalesced } from '../../platform/coalesce';
import { transferMenuEntries } from './transfer';
import { actionButton, basename, confirmDialog, dirname, el, icon, joinPath, liveSidebarTitle, notify, relativeTo, showContextMenu, toPosix, ViewProgressBar, type MenuEntry } from '../../platform/ui/index';

import './explorer.css';

/** Directory page size for both desktop and remote Explorer: a huge directory renders its
 *  first `DIR_PAGE_SIZE` entries and gates the rest behind a "load more" row on demand,
 *  preventing tens of thousands of synchronous DOM nodes from freezing the UI thread. */
const DIR_PAGE_SIZE = 500;

/** Cap restored expanded folders from a previous session so reopening a massive workspace
 *  only expands the shallowest folders automatically; deeper ones load lazily on click. */
const MAX_RESTORE_EXPANDED = 40;

/** How long the typed label's buffer lives idle before the next key restarts it — VS Code's
 *  type navigation keeps roughly a second of quiet between separate words. */
const TYPE_NAV_RESET_MS = 1000;

function remoteShell(): boolean {
	return typeof document !== 'undefined' && document.documentElement.hasAttribute('data-remote-shell');
}

const DECORATION_CLASS: Record<string, string> = { M: 'git-modified', A: 'git-added', D: 'git-deleted', R: 'git-renamed', U: 'git-untracked', '!': 'git-conflict' };

/** An absolute path (a drive letter, a UNC or a posix root): how a multi-root snapshot
 *  spells its per-root expanded entries, next to a single root's repo-relative spellings. */
function isAbsolutePath(path: string): boolean {
	return /^[A-Za-z]:[\\/]/.test(path) || path.startsWith('\\\\') || path.startsWith('/');
}

/** The depth of refresh reconciles in flight: their row moves detach and reattach the rows,
 *  which the browser reports as a blur — an inline input mid-refresh holds its state (the
 *  refresh re-anchors and re-focuses it) instead of settling as a commit or a cancel. */
let reconcileDepth = 0;

export class Explorer {
	private readonly pane: HTMLElement;
	private readonly header: HTMLElement;
	private readonly progress = new ViewProgressBar();
	private readonly body: HTMLElement;
	private readonly tree: HTMLElement;
	private readonly loadingFolders = new Set<string>();
	private readonly folderLoadToken = new Map<string, number>();
	private rootPath: string | null = null;
	/** Every open root: one entry for a plain folder, one per folder of a workspace (M3 3.8).
	 *  Several roots render a virtual top level - one expandable folder row per root. */
	private rootPaths: string[] = [];

	/** The open roots as the sync's remote-open boundary reads them (workbenchSync). */
	public roots(): string[] {
		return this.rootPaths;
	}
	private status: StatusMap = new Map();
	/** Precomputed highest-priority Git status per ancestor folder (O(1) lookup in decorate()). */
	private dirStatus = new Map<string, string>();
	/** O(1) path -> row DOM index to avoid repeated full-tree querySelectorAll scans on large repos. */
	private readonly rowByPath = new Map<string, HTMLElement>();
	/** Bumped on setRoot: a listing that started before a folder switch is dropped. */
	private generation = 0;
	/** The remotely paged listings (§10.3): dir path -> the entries loaded so far, the
	 *  directory's total, and whether the entries were just fetched (a load-more merge may
	 *  render straight from them — refetching the whole loaded span would pay for it twice).
	 *  Desktop paging never writes here — `list_dir` answers whole. */
	private readonly dirPages = new Map<string, { entries: DirEntryInfo[]; total: number; fresh: boolean }>();
	private readonly expanded = new Set<string>();
	/** The anchor of the selection - the focused row, where a Shift+click range starts. */
	private selected: string | null = null;
	/** Every selected path, in selection order (Ctrl+click adds, Shift+click replaces with the
	 *  range from the anchor). Always contains the anchor; a plain click collapses it to one. */
	private selection: string[] = [];
	/** The entry picked through "Select for Compare", waiting for the "Compare with Selected"
	 *  that pairs it with another entry of the same kind (VS Code's flow). It rides across
	 *  selections and refreshes; a folder switch drops it. */
	private compareWith: string | null = null;
	/** The Explorer clipboard (VS Code's Cut / Copy): the absolute paths and whether a paste
	 *  moves them. Cleared by a folder switch — the entries belonged to the old tree — and
	 *  by the paste of a cut. */
	private clipboard: { paths: string[]; cut: boolean } | null = null;

	/** The selected entry's absolute path, or null. */
	get selectedPath(): string | null {
		return this.selected;
	}

	/** Every selected path, in selection order (the left/right sides of a compare, and the
	 *  files "Show File History in Git Graph" filters the view to). */
	get selectedPaths(): string[] {
		return [...this.selection];
	}

	private collapsed = false;

	onFileOpened: ((path: string) => void) | null = null;
	/** "Open to the Left/Right/Above/Below": the file opens in that editor layer, which is
	 *  created when missing and disappears again once all its files are closed. */
	onOpenInDirection: ((path: string, direction: 'left' | 'right' | 'up' | 'down') => void) | null = null;
	/** "Open in Hex Viewer": the file opens as the hex editor's tab (any file, however
	 *  large - it is paged, never read whole). */
	onOpenHex: ((path: string) => void) | null = null;
	/** "Open Preview" / "Open Preview to the Side": a Markdown file opens as its rendered
	 *  preview tab (the same one the editor's own toolbar button and Ctrl+Shift+V open). */
	onOpenMarkdownPreview: ((path: string, toSide: boolean) => void) | null = null;
	onOpenWithCustomEditor: ((viewType: string, path: string) => void) | null = null;
	onOpenWithDefault: ((path: string) => void) | null = null;
	onOpenFolder: (() => void) | null = null;
	onPathRenamed: ((from: string, to: string) => void) | null = null;
	onPathDeleted: ((path: string) => void) | null = null;
/** Two selected entries of the same kind asked for a compare (the left one was selected
 *  first): a Beyond Compare-style file or folder comparison in an editor tab. */
onCompare: ((left: string, right: string, isDir: boolean) => void) | null = null;
/** "Open in Integrated Terminal": the shell is asked to cd into the folder. */
onOpenInTerminal: ((folder: string) => void) | null = null;
/** "Find in Folder": the Search view opens with the folder's own include glob seeded. */
onFindInFolder: ((folder: string) => void) | null = null;
/** "Module Analysis" over the picked folder(s): every folder in the selection
 *  (the clicked one alone when it sits outside it), handed repo-relative with
 *  forward slashes — the Module Analysis page's scope. */
onModuleAnalysis: ((folders: string[]) => void) | null = null;

	constructor(container: HTMLElement) {
		container.appendChild(liveSidebarTitle('explorer.title'));
		this.pane = el('div', 'view-pane');
		this.header = el('div', 'pane-header');
		this.header.addEventListener('click', () => {
			this.collapsed = !this.collapsed;
			this.render();
		});
		this.body = el('div', 'pane-body list');
		this.body.tabIndex = 0;
		this.tree = el('div', 'tree');
		this.body.appendChild(this.tree);
		this.pane.append(this.header, this.progress.el, this.body);
		container.appendChild(this.pane);
		this.body.addEventListener('contextmenu', (event) => {
			if ((event.target as HTMLElement).closest('.row')) return;
			event.preventDefault();
			if (this.rootPath) this.showMenu(event, this.rootPath, true);
		});
		this.body.addEventListener('keydown', (event) => this.onKey(event));
		// Focus leaving the tree drops the type navigation (VS Code's typed label clears
		// when the list loses focus).
		this.body.addEventListener('blur', () => this.clearTypeFilter());
		this.render();
	}

	/** Expanded folders changed (a toggle, collapse all): the workbench snapshots them. */
	onExpandedChange: (() => void) | null = null;
	/** The render of the current root, for `whenRendered`. */
	private rendered: Promise<void> = Promise.resolve();

	/** `expanded` re-expands folders of a previous session, spelled repo-relative as
	 *  `expandedFolders()` reports them. */
	/** Open one or more roots (a workspace passes its folders). The first root stays
	 *  `rootPath` - the single-root seam (menus, the SCM status, reveal) keeps working; a
	 *  multi-root tree adds a virtual level above, one folder row per root. */
	setRoots(roots: string[], expanded: string[] = []): void {
		this.rootPaths = roots;
		if (roots.length <= 1) {
			this.setRoot(roots[0] ?? null, expanded);
			return;
		}
		// A multi-root snapshot keys each entry by its own root: absolute spellings restore
		// under the root that holds them (a legacy snapshot's relative entries belong to the
		// first root, as setRoot's one-root restore always assumed).
		const absolute = expanded.filter((folder) => isAbsolutePath(folder));
		this.setRoot(roots[0], expanded.filter((folder) => !isAbsolutePath(folder)));
		// The roots sit on the virtual level, always expanded; their contents follow the
		// same expanded-folders machinery as any folder.
		for (const root of roots) this.expanded.add(root);
		for (const folder of absolute) {
			const owner = this.rootFor(folder);
			if (!owner) continue;
			// The snapshot spells paths with forward slashes; the rows use the OS's own.
			this.expanded.add(owner.includes('\\') ? folder.replaceAll('/', '\\') : folder);
		}
		this.render();
	}

	setRoot(rootPath: string | null, expanded: string[] = []): void {
		this.rootPath = rootPath;
		this.generation++;
		this.status = new Map(); // the old repo's status letters must not decorate the new tree
		this.dirStatus = new Map();
		this.rowByPath.clear();
		this.expanded.clear();
		this.loadingFolders.clear();
		this.folderLoadToken.clear();
		this.dirPages.clear(); // the old tree's paging state belongs to the old tree
		this.clipboard = null; // the clipped entries belonged to the old tree
		if (rootPath && expanded.length > 0) {
			const separator = rootPath.includes('\\') ? '\\' : '/';
			const capped = expanded.length <= MAX_RESTORE_EXPANDED
				? expanded
				: [...expanded].sort((a, b) => a.split('/').length - b.split('/').length).slice(0, MAX_RESTORE_EXPANDED);
			for (const folder of capped) this.expanded.add(rootPath.replace(/[\\/]+$/, '') + separator + folder.replaceAll('/', separator));
		}
		this.selected = null;
		this.selection = [];
		this.compareWith = null; // the picked compare entry belonged to the old tree
		this.collapsed = false;
		if (rootPath === null) this.rootPaths = [];
		else if (this.rootPaths.length <= 1) this.rootPaths = rootPath ? [rootPath] : [];
		this.render();
	}

	/** Apply a fresh working-tree status to every rendered entry. Precomputes folder rollup
	 *  in O(changes * depth) so decorating thousands of folder rows is O(1) per row. */
	setStatus(status: StatusMap): void {
		this.status = status;
		this.dirStatus = new Map();
		for (const [file, letter] of status) {
			const rank = letter === '!' ? 3 : (letter === 'M' || letter === 'D' || letter === 'R') ? 2 : 1;
			const mapped = rank === 3 ? '!' : rank === 2 ? 'M' : 'U';
			let slash = file.lastIndexOf('/');
			while (slash > 0) {
				const dir = file.slice(0, slash);
				const prev = this.dirStatus.get(dir);
				if (prev === '!') break;
				if (prev === undefined || (prev === 'U' && rank >= 2) || (prev === 'M' && rank === 3)) {
					this.dirStatus.set(dir, mapped);
				}
				slash = file.lastIndexOf('/', slash - 1);
			}
		}
		if (!this.rootPath) return;
		for (const row of this.rowByPath.values()) {
			this.decorate(row, row.dataset['path']!, row.dataset['dir'] === '1');
		}
	}

	/** Re-read every expanded level (files changed on disk). The old rows stay on screen
	 *  until each level's fresh listing arrives (renderLevel swaps them in), so refreshing
	 *  never blanks the tree - clearing up front made it flash on every refresh. */
	refresh(): Promise<void> {
		return this.refreshFlight();
	}

	/** One re-read in flight at most, one queued behind it (a build's watcher batches used
	 *  to re-list every expanded level concurrently, once per batch). */
	private readonly refreshFlight = coalesced(() => this.refreshNow());

	private async refreshNow(): Promise<void> {
		if (!this.rootPath) return;
		const scrollTop = this.body.scrollTop;
		// A refresh reconciles rows instead of dropping them, so a half-typed inline input
		// survives the watcher burst the way VS Code's does: capture the live inputs, keep
		// the ones still anchored (the reconcile reuses their rows), settle as cancelled
		// only the ones whose anchor row vanished with the refresh.
		const inputs = Array.from(this.tree.querySelectorAll<HTMLInputElement>('.inline-input'));
		const focused = inputs.find((input) => document.activeElement === input) ?? null;
		reconcileDepth++;
		const endProgress = this.progress.begin();
		try {
			if (this.rootPaths.length > 1) await this.renderRoots();
			else await this.renderLevel(this.tree, this.rootPath, 0);
		} finally {
			endProgress();
			reconcileDepth--;
		}
		for (const input of inputs) {
			if (this.tree.contains(input)) continue;
			// An explicit cancel, not a blur: the row is gone, so nothing would settle it.
			input.dispatchEvent(new CustomEvent(INLINE_CANCEL_EVENT));
		}
		// The reconcile's row moves read as a blur to the browser; a suppressed one leaves
		// the focus on the body, so the typing input takes it back. A focus the user moved
		// during the listing is left alone.
		if (focused && this.tree.contains(focused) && (document.activeElement === document.body || document.activeElement === null)) focused.focus();
		this.body.scrollTop = scrollTop;
		// Reconciliation keeps (or builds) rows without the clipboard's knowledge: the cut
		// dim is re-painted over whatever rows now exist.
		this.paintClipboard();
		this.repaintTypeFilter();
	}

	/** An inline new/rename input must settle when the tree is rebuilt from scratch (a
	 *  folder switch, a collapse), or the operation awaiting it hangs forever. A refresh
	 *  takes the reconcile path instead (refreshNow), which keeps a still-anchored input. */
	private cancelInlineInputs(): void {
		for (const input of this.tree.querySelectorAll<HTMLInputElement>('.inline-input')) {
			// An explicit cancel, not a blur: losing focus would commit a half-typed name.
			input.dispatchEvent(new CustomEvent(INLINE_CANCEL_EVENT));
			if (document.activeElement === input) input.blur();
		}
	}

	/** Expand the folders down to a file and select it (the "reveal" of an opened editor).
	 *  The walk starts at the entry's own root: a multi-root workspace's `relativeTo` against
	 *  the first root returned the path unchanged and silently no-oped every other root. */
	async reveal(path: string): Promise<void> {
		if (!this.rootPath) return;
		const root = this.rootFor(path);
		if (!root) return;
		const relative = relativeTo(root, path);
		if (relative === path) return;
		const parts = relative.split('/');
		let current = root;
		for (const part of parts.slice(0, -1)) {
			current = joinPath(current, part);
			if (!this.expanded.has(current)) {
				this.expanded.add(current);
				const row = this.rowFor(current);
				if (row) await this.renderLevel(this.childrenContainer(row, current), current, Number(row.dataset['depth']) + 1);
				this.updateTwistie(current);
			}
		}
		this.select(path);
		this.rowFor(path)?.scrollIntoView({ block: 'nearest' });
	}

	/** The open root a path belongs to (the deepest match wins when roots nest), or null when
	 *  the path is outside every open root. Either separator dialect compares posix-normalized. */
	private rootFor(path: string): string | null {
		const posix = toPosix(path);
		let best: string | null = null;
		let bestLength = -1;
		for (const root of this.rootPaths) {
			const normalized = toPosix(root).replace(/\/+$/, '');
			if (posix !== normalized && !posix.startsWith(normalized + '/')) continue;
			if (normalized.length > bestLength) {
				best = root;
				bestLength = normalized.length;
			}
		}
		return best;
	}

	/* ---------- Rendering ---------- */

	private render(): void {
		this.header.innerHTML = '';
		this.cancelInlineInputs();
		this.tree.innerHTML = '';
		this.rowByPath.clear();
		this.body.classList.toggle('collapsed', this.collapsed);
		this.pane.classList.toggle('collapsed', this.collapsed);
		if (!this.rootPath) {
			this.header.hidden = true;
			const welcome = el('div', 'welcome-view', [
				el('p', '', [t('explorer.noFolder')]),
				(() => {
					const button = el('button', 'button', [t('explorer.openFolder')]);
					button.addEventListener('click', () => this.onOpenFolder?.());
					return button;
				})(),
				el('p', '', [t('explorer.noFolderHint')])
			]);
			this.tree.appendChild(welcome);
			return;
		}
		this.header.hidden = false;
		this.header.append(
			icon(this.collapsed ? 'chevron-right' : 'chevron-down', 'twistie'),
			el('span', 'label', [basename(this.rootPath)])
		);
		this.header.title = this.rootPath;
		const actions = el('div', 'actions', [
			actionButton('new-file', t('explorer.newFile'), () => void this.createInline(this.targetFolder(), false)),
			actionButton('new-folder', t('explorer.newFolder'), () => void this.createInline(this.targetFolder(), true)),
			actionButton('refresh', t('explorer.refresh'), () => this.refresh()),
			actionButton('collapse-all', t('explorer.collapseAll'), () => this.collapseAll())
		]);
		this.header.appendChild(actions);
		if (!this.collapsed && this.rootPath) {
			this.rendered = this.rootPaths.length > 1 ? this.renderRoots() : this.renderLevel(this.tree, this.rootPath, 0);
			// The rebuilt rows know nothing of a live type filter: repaint once they exist.
			void this.rendered.then(() => this.repaintTypeFilter());
		}
	}

	/** Settles once the tree of the last `setRoot(s)` is on screen (its top level listed and
	 *  every remembered folder re-expanded) - the folder-open boot stamp keys on it. */
	whenRendered(): Promise<void> {
		return this.rendered;
	}

	/** The virtual top level of a multi-root workspace: one expandable folder row per root,
	 *  reconciled like any other level so refreshes keep the rows (and their open groups). */
	private async renderRoots(): Promise<void> {
		const entries: DirEntryInfo[] = this.rootPaths.map((root) => ({
			name: basename(root),
			path: root,
			isDir: true,
			size: 0
		}));
		// Reuse the row machinery by driving the same reconciliation as renderLevel, minus
		// the directory listing: the "listing" here is the root list itself.
		const existing = this.collectExisting(this.tree);
		const next: HTMLElement[] = [];
		const recurse: Promise<void>[] = [];
		for (const entry of entries) {
			const kept = existing.get(entry.path);
			if (kept) existing.delete(entry.path);
			const row = kept?.row ?? this.makeRow(entry, 0);
			next.push(row);
			let group = kept?.group ?? null;
			if (this.expanded.has(entry.path)) {
				if (!group) {
					group = el('div', 'children');
					group.dataset['parent'] = entry.path;
				}
				next.push(group);
				recurse.push(this.renderLevel(group, entry.path, 1));
			} else if (group) {
				group.remove();
			}
		}
		for (const { row, group } of existing.values()) {
			row.remove();
			group?.remove();
		}
		const unchanged =
			next.length === this.tree.children.length && next.every((node, i) => this.tree.children[i] === node);
		if (unchanged) {
			await Promise.all(recurse);
			return;
		}
		for (const node of next) this.tree.appendChild(node);
		await Promise.all(recurse);
	}

	/** Render one folder's children into `parent`. Refreshes reconcile in place: unchanged rows
	 *  keep their DOM (and their expanded `.children` groups), so re-listing a folder that
	 *  didn't change never flickers — clearing and rebuilding made expanded folders visibly
	 *  collapse and re-expand on every refresh. */
	/** The drawn rows of a level, by path, each with its expanded children group — what
	 *  reconciliation (renderLevel, renderRoots) reuses instead of rebuilding. The
	 *  "load more" row is not a file row: renderLoadMore owns its lifetime. */
	private collectExisting(parent: HTMLElement): Map<string, { row: HTMLElement; group: HTMLElement | null }> {
		const existing = new Map<string, { row: HTMLElement; group: HTMLElement | null }>();
		for (const child of Array.from(parent.children) as HTMLElement[]) {
			if (child.classList.contains('more-row')) continue;
			if (child.classList.contains('row') && child.dataset['path']) {
				existing.set(child.dataset['path']!, { row: child, group: null });
			} else if (child.classList.contains('children') && child.dataset['parent']) {
				const owner = existing.get(child.dataset['parent']);
				if (owner) owner.group = child;
			}
		}
		return existing;
	}

	private async fetchDirPage(dirPath: string, offset: number, limit: number): Promise<{ entries: DirEntryInfo[]; total: number; offset: number; limit: number }> {
		// Prefer backend-side `list_dir_page`; fall back to `list_dir` with client-side
		// slicing when a host or test harness only implements `list_dir`.
		let page: { entries: DirEntryInfo[]; total: number; offset: number; limit: number } | null = null;
		try {
			page = await listDirPage(dirPath, offset, limit);
		} catch {
			page = null;
		}
		if (page && Array.isArray(page.entries)) return page;
		const all = await listDir(dirPath);
		return {
			entries: all.slice(offset, offset + limit),
			total: all.length,
			offset,
			limit
		};
	}

	private async renderLevel(parent: HTMLElement, dirPath: string, depth: number): Promise<void> {
		const generation = this.generation;
		let entries: DirEntryInfo[];
		/** Paged directory state: how much of this directory is loaded, and whether more
		 *  waits behind the "load more" row (enabled on both desktop and remote). */
		let paging: { total: number } | null = null;
		try {
			const record = this.dirPages.get(dirPath);
			if (record?.fresh) {
				// A load-more just merged its page: render from what is loaded, no refetch.
				record.fresh = false;
				entries = record.entries;
				paging = record.entries.length < record.total ? { total: record.total } : null;
			} else {
				const limit = Math.max(DIR_PAGE_SIZE, record?.entries.length ?? 0);
				const page = await this.fetchDirPage(dirPath, 0, limit);
				this.dirPages.set(dirPath, { entries: page.entries, total: page.total, fresh: false });
				entries = page.entries;
				if (page.entries.length < page.total) paging = { total: page.total };
			}
		} catch (error) {
			if (generation !== this.generation) return;
			notify('error', String(error));
			return;
		}
		// The folder switched while the listing was in flight: its rows belong to the old tree.
		if (generation !== this.generation) return;
		const existing = this.collectExisting(parent);
		const next: HTMLElement[] = [];
		const recurse: Promise<void>[] = [];
		for (const entry of entries) {
			const kept = existing.get(entry.path);
			if (kept) existing.delete(entry.path);
			const row = kept?.row ?? this.makeRow(entry, depth);
			next.push(row);
			const shouldHaveChildren = entry.isDir && this.expanded.has(entry.path);
			let group = kept?.group ?? null;
			if (!shouldHaveChildren) {
				// The subtree's DOM goes with the group; its rows must leave `rowByPath`
				// the same way a removed entry's do, or the map grows across every
				// expand/collapse cycle of a large tree.
				if (group) {
					for (const nested of group.querySelectorAll<HTMLElement>('.row[data-path]')) {
						const p = nested.dataset['path'];
						if (p && this.rowByPath.get(p) === nested) this.rowByPath.delete(p);
					}
				}
				group?.remove();
				continue;
			}
			if (!group) {
				group = el('div', 'children');
				group.dataset['parent'] = entry.path;
			}
			next.push(group);
			recurse.push(this.renderLevel(group, entry.path, depth + 1));
		}
		for (const [removedPath, { row, group }] of existing.entries()) {
			if (this.rowByPath.get(removedPath) === row) this.rowByPath.delete(removedPath);
			if (group) {
				for (const nested of group.querySelectorAll<HTMLElement>('.row[data-path]')) {
					const p = nested.dataset['path'];
					if (p && this.rowByPath.get(p) === nested) this.rowByPath.delete(p);
				}
			}
			row.remove();
			group?.remove();
		}
		// Skip DOM mutation entirely when nothing changed — the common case on refresh. The
		// expanded folders beneath re-list either way, and this level settles only once they
		// have: `refresh()` (and `whenRendered`) promise the whole tree, not just its top.
		const unchanged =
			next.length === parent.children.length && next.every((node, i) => parent.children[i] === node);
		if (!unchanged) {
			const frag = document.createDocumentFragment();
			for (const node of next) frag.appendChild(node);
			parent.appendChild(frag);
		}
		this.renderLoadMore(parent, dirPath, depth, paging);
		await Promise.all(recurse);
	}

	/** The "load more" row of a remotely paged directory (§10.3): one below the loaded
	 *  entries while more wait, gone once the last page landed. Reconciled by hand — it is
	 *  not a file row, so the listing reconcile above never owns it. */
	private renderLoadMore(parent: HTMLElement, dirPath: string, depth: number, paging: { total: number } | null): void {
		let row = parent.querySelector<HTMLDivElement>('.row.load-more');
		if (!paging) {
			row?.remove();
			return;
		}
		if (!row) {
			row = el('div', 'row load-more');
			row.dataset['depth'] = String(depth);
			row.style.paddingLeft = `${8 + depth * 8}px`;
			row.appendChild(el('span', 'twistie'));
			row.appendChild(el('span', 'icon', [icon('ellipsis')]));
			row.appendChild(el('span', 'label'));
			row.addEventListener('click', () => {
				if (row!.classList.contains('is-loading')) return;
				row!.classList.add('is-loading');
				const glyph = row!.querySelector('.icon .codicon');
				if (glyph) glyph.className = 'codicon codicon-loading codicon-modifier-spin';
				const loaded = this.dirPages.get(dirPath)?.entries.length ?? 0;
				void this.progress.track(() => this.fetchDirPage(dirPath, loaded, DIR_PAGE_SIZE)
					.then((page) => {
						const current = this.dirPages.get(dirPath);
						// Another load-more (or a refresh) raced ahead: keep whichever saw more.
						if (current && page.offset === current.entries.length) {
							this.dirPages.set(dirPath, { entries: current.entries.concat(page.entries), total: page.total, fresh: true });
						}
						return this.renderLevel(parent, dirPath, depth);
					})
					.catch((error) => notify('error', String(error)))
					.finally(() => {
						row?.classList.remove('is-loading');
						const g = row?.querySelector('.icon .codicon');
						if (g) g.className = 'codicon codicon-ellipsis';
					}));
			});
		}
		parent.appendChild(row); // always last: the reconcile above may have re-appended its rows
		const loaded = this.dirPages.get(dirPath)?.entries.length ?? 0;
		const label = row.querySelector<HTMLElement>('.label');
		if (label) label.textContent = tf('explorer.loadMore', loaded, paging.total);
	}

	private makeRow(entry: DirEntryInfo, depth: number): HTMLElement {
		const row = el('div', 'row');
		row.dataset['path'] = entry.path;
		this.rowByPath.set(entry.path, row);
		row.dataset['dir'] = entry.isDir ? '1' : '0';
		row.dataset['depth'] = String(depth);
		row.title = entry.path;
		row.style.paddingLeft = `${8 + depth * 8}px`;
		for (let level = 0; level < depth; level++) {
			const guide = el('span', 'indent-guide');
			guide.style.left = `${16 + level * 8}px`;
			row.appendChild(guide);
		}
		const expanded = this.expanded.has(entry.path);
		row.appendChild(entry.isDir ? icon(expanded ? 'chevron-down' : 'chevron-right', 'twistie') : el('span', 'twistie'));
		const glyph = icon(entry.isDir ? (expanded ? 'folder-opened' : 'folder') : fileIcon(entry.name));
		if (!entry.isDir) glyph.style.color = fileIconColor(entry.name) ?? '';
		row.appendChild(el('span', 'icon', [glyph]));
		row.appendChild(el('span', 'label', [entry.name]));
		if (this.selection.includes(entry.path)) row.classList.add('selected');
		if (this.selected === entry.path) row.classList.add('focused');
		this.decorate(row, entry.path, entry.isDir);
		row.addEventListener('click', (event) => {
			// Ctrl/Cmd+click toggles one entry, Shift+click takes the range from the anchor -
			// neither opens the file, so a compare pair can be picked without opening either.
			if (event.ctrlKey || event.metaKey) {
				this.toggleSelect(entry.path);
				return;
			}
			if (event.shiftKey) {
				this.rangeSelect(entry.path);
				return;
			}
			this.select(entry.path);
			if (entry.isDir) {
				void this.toggle(entry.path);
			} else {
				this.onFileOpened?.(entry.path);
			}
		});
		row.addEventListener('contextmenu', (event) => {
			event.preventDefault();
			event.stopPropagation();
			// Right-clicking into an existing multi-selection keeps it, so the menu can act on
			// the pair; right-clicking outside it collapses to the clicked entry.
			if (this.selection.length < 2 || !this.selection.includes(entry.path)) this.select(entry.path);
			this.showMenu(event, entry.path, entry.isDir);
		});
		return row;
	}

	private decorate(row: HTMLElement, path: string, isDir: boolean): void {
		row.querySelector('.decoration')?.remove();
		row.classList.remove(...Object.values(DECORATION_CLASS));
		if (!this.rootPath) return;
		const relative = relativeTo(this.rootPath, path);
		let letter: string | null = null;
		if (isDir) {
			// O(1) lookup from precomputed ancestor rollup map.
			const best = this.dirStatus.get(relative) ?? null;
			if (best) {
				row.classList.add(DECORATION_CLASS[best]!);
				row.appendChild(el('span', 'decoration', ['●']));
			}
			return;
		}
		letter = this.status.get(relative) ?? null;
		if (!letter) return;
		row.classList.add(DECORATION_CLASS[letter] ?? 'git-modified');
		const badge = el('span', 'decoration', [letter]);
		badge.title = { M: 'Modified', A: 'Added', D: 'Deleted', R: 'Renamed', U: 'Untracked', '!': 'Conflict' }[letter] ?? letter;
		row.appendChild(badge);
	}

	private rowFor(path: string): HTMLElement | null {
		const cached = this.rowByPath.get(path);
		if (cached && this.tree.contains(cached)) return cached;
		for (const row of this.tree.querySelectorAll<HTMLElement>('.row[data-path]')) {
			if (row.dataset['path'] === path) {
				this.rowByPath.set(path, row);
				return row;
			}
		}
		return null;
	}

	private childrenContainer(row: HTMLElement, path: string): HTMLElement {
		const next = row.nextElementSibling as HTMLElement | null;
		if (next && next.classList.contains('children') && next.dataset['parent'] === path) return next;
		const group = el('div', 'children');
		group.dataset['parent'] = path;
		row.after(group);
		return group;
	}

	private updateTwistie(path: string): void {
		const row = this.rowFor(path);
		if (!row) return;
		const expanded = this.expanded.has(path);
		const twistie = row.querySelector('.twistie');
		if (twistie) {
			twistie.className = this.loadingFolders.has(path)
				? 'codicon codicon-loading codicon-modifier-spin twistie'
				: `codicon codicon-${expanded ? 'chevron-down' : 'chevron-right'} twistie`;
		}
		row.querySelector('.icon')!.innerHTML = '';
		row.querySelector('.icon')!.appendChild(icon(expanded ? 'folder-opened' : 'folder'));
	}

	private async toggle(path: string): Promise<void> {
		const row = this.rowFor(path);
		if (!row) return;
		if (this.expanded.has(path)) {
			this.expanded.delete(path);
			this.loadingFolders.delete(path);
			this.folderLoadToken.set(path, (this.folderLoadToken.get(path) ?? 0) + 1);
			const next = row.nextElementSibling as HTMLElement | null;
			if (next?.classList.contains('children')) next.remove();
		} else {
			if (this.loadingFolders.has(path)) return;
			const token = (this.folderLoadToken.get(path) ?? 0) + 1;
			this.folderLoadToken.set(path, token);
			this.expanded.add(path);
			this.loadingFolders.add(path);
			this.updateTwistie(path);
			try {
				await this.renderLevel(this.childrenContainer(row, path), path, Number(row.dataset['depth']) + 1);
			} finally {
				if (this.folderLoadToken.get(path) === token) {
					this.loadingFolders.delete(path);
				}
			}
			if (this.folderLoadToken.get(path) !== token) return;
		}
		this.updateTwistie(path);
		this.onExpandedChange?.();
	}

	private collapseAll(): void {
		this.expanded.clear();
		this.onExpandedChange?.();
		void this.refresh();
	}

	/* ---------- Type navigation (VS Code's list type-to-navigate) ---------- */

	/** The label characters typed while the tree holds the focus, and when the last one
	 *  landed — idle past the reset window and the buffer starts over with the next key. */
	private typeFilter = '';
	private typeFilterAt = 0;
	/** The chip that shows the buffer at the list's bottom-right (and clears it). */
	private typeFilterChip: HTMLElement | null = null;

	/** One typed character: it joins the buffer (or restarts it after the idle window), the
	 *  match runs, and a buffer that matches nothing falls back to the new character alone —
	 *  VS Code restarts the match rather than carrying a dead buffer — then clears. */
	private typeNavigate(char: string): void {
		const now = Date.now();
		const next = now - this.typeFilterAt <= TYPE_NAV_RESET_MS ? this.typeFilter + char : char;
		this.typeFilterAt = now;
		if (this.applyTypeFilter(next)) return;
		if (!this.applyTypeFilter(char)) this.clearTypeFilter();
	}

	/** Match the buffer against the rows' labels: matching rows highlight, the focus moves to
	 *  the first match at or after the anchor (wrapping to the first one), and the chip shows
	 *  the buffer. False when no row matches — the caller decides what the buffer becomes. */
	private applyTypeFilter(filter: string): boolean {
		const rows = Array.from(this.tree.querySelectorAll<HTMLElement>('.row[data-path]'));
		const matches: number[] = [];
		let anchor = 0;
		for (const [index, row] of rows.entries()) {
			if (row.dataset['path'] === this.selected) anchor = index;
			if (row.querySelector('.label')?.textContent?.toLowerCase().includes(filter.toLowerCase())) matches.push(index);
		}
		if (matches.length === 0) return false;
		this.typeFilter = filter;
		const set = new Set(matches);
		for (const [index, row] of rows.entries()) row.classList.toggle('filter-match', set.has(index));
		const target = matches.find((index) => index >= anchor) ?? matches[0]!;
		this.select(rows[target]!.dataset['path']!);
		rows[target]!.scrollIntoView({ block: 'nearest' });
		this.paintTypeFilterChip();
		return true;
	}

	/** The highlights and the chip over the rows that exist right now, with no focus
	 *  movement — a refresh or a re-render reconciles rows without the filter's knowledge. */
	private repaintTypeFilter(): void {
		if (this.typeFilter === '') return;
		const filter = this.typeFilter.toLowerCase();
		for (const row of this.tree.querySelectorAll<HTMLElement>('.row[data-path]')) {
			row.classList.toggle('filter-match', row.querySelector('.label')?.textContent?.toLowerCase().includes(filter) === true);
		}
		this.paintTypeFilterChip();
	}

	private clearTypeFilter(): void {
		this.typeFilter = '';
		this.typeFilterAt = 0;
		this.typeFilterChip?.remove();
		this.typeFilterChip = null;
		for (const row of this.tree.querySelectorAll<HTMLElement>('.row.filter-match')) row.classList.remove('filter-match');
	}

	private paintTypeFilterChip(): void {
		if (!this.typeFilterChip) {
			const chip = el('div', 'type-filter');
			const clear = el('button', 'type-filter-clear', [icon('close')]);
			clear.title = t('explorer.typeNavClear');
			clear.setAttribute('aria-label', t('explorer.typeNavClear'));
			// The pointerdown's blur must not fire before the click: focus stays in the tree.
			clear.addEventListener('pointerdown', (event) => event.preventDefault());
			clear.addEventListener('click', () => {
				this.clearTypeFilter();
				this.body.focus();
			});
			chip.append(el('span', 'type-filter-text'), clear);
			this.body.appendChild(chip);
			this.typeFilterChip = chip;
		}
		this.typeFilterChip.querySelector<HTMLElement>('.type-filter-text')!.textContent = this.typeFilter;
	}

	private select(path: string | null): void {
		this.setSelection(path === null ? [] : [path], path);
	}

	/** Ctrl/Cmd+click: toggle one entry, anchoring it when it joins the selection. */
	private toggleSelect(path: string): void {
		if (this.selection.includes(path)) {
			const rest = this.selection.filter((p) => p !== path);
			this.setSelection(rest, this.selected === path ? rest[rest.length - 1] ?? null : this.selected);
		} else {
			this.setSelection([...this.selection, path], path);
		}
	}

	/** Shift+click: every row from the anchor to the clicked one, in tree order. */
	private rangeSelect(path: string): void {
		const order = Array.from(this.tree.querySelectorAll<HTMLElement>('.row[data-path]')).map((r) => r.dataset['path']!);
		const anchor = this.selected && order.includes(this.selected) ? this.selected : order[0]!;
		const from = Math.min(order.indexOf(anchor), order.indexOf(path));
		const to = Math.max(order.indexOf(anchor), order.indexOf(path));
		this.setSelection(order.slice(from, to + 1), anchor);
	}

	private setSelection(paths: string[], anchor: string | null): void {
		this.selection = paths;
		this.selected = anchor;
		const set = new Set(paths);
		for (const row of this.tree.querySelectorAll<HTMLElement>('.row[data-path]')) {
			row.classList.toggle('selected', set.has(row.dataset['path']!));
			row.classList.toggle('focused', row.dataset['path'] === anchor);
		}
	}

	/** Exactly two selected entries of one kind, the clicked one among them - what the menu's
	 *  compare entry needs. */
	private comparePair(path: string, isDir: boolean): [string, string] | null {
		if (this.selection.length !== 2 || !this.selection.includes(path)) return null;
		return this.selection.every((p) => (this.rowFor(p)?.dataset['dir'] === '1') === isDir)
			? [this.selection[0]!, this.selection[1]!]
			: null;
	}

	/** The folders a folder-scoped Module Analysis runs over, repo-relative: the
	 *  selection's folders when the right-clicked one is among them (files in the
	 *  selection are passed over), else the clicked folder itself - the same rule
	 *  the extension entries' arguments follow. The workspace root's empty
	 *  relative drops out, so analyzing the root is the whole-workspace page. */
	private selectedFolders(path: string): string[] {
		const picked = this.selection.includes(path)
			? this.selection.filter((p) => this.rowFor(p)?.dataset['dir'] === '1')
			: [path];
		return picked
			.map((folder) => {
				const root = this.rootFor(folder) ?? this.rootPath!;
				return toPosix(relativeTo(root, folder));
			})
			.filter((relative) => relative !== '');
	}

	/** The folder a "new file" lands in: the selected folder, the selected file's folder, or root. */
	private targetFolder(): string {
		if (!this.selected) return this.rootPath!;
		const row = this.rowFor(this.selected);
		if (row?.dataset['dir'] === '1') return this.selected;
		return this.selected.slice(0, this.selected.length - basename(this.selected).length - 1) || this.rootPath!;
	}

	/* ---------- External drops: a drag from the OS over the tree copies in ---------- */

	/** The row wearing the drop ring (`noteExternalDrag` moves it with the cursor). */
	private dropRow: HTMLElement | null = null;
	/** The folder an external file drop at this viewport point (CSS pixels) copies into:
	 *  the folder row under the cursor, a file row's parent, or the tree's own root —
	 *  over the Explorer's chrome (the header, the background below the rows). Null when
	 *  the point is off the Explorer, or over a multi-root workspace's virtual top level,
	 *  where no one folder owns the drop. */
	private dropFolderAt(x: number, y: number): string | null {
		const hit = document.elementFromPoint(x, y);
		if (!hit) return null;
		const inside = hit === this.body || this.body.contains(hit) || hit === this.header || this.header.contains(hit);
		if (!inside) return null;
		const row = (hit as HTMLElement).closest<HTMLElement>('.row[data-path]');
		if (row) {
			if (row.dataset['dir'] === '1') return row.dataset['path']!;
			// A file row: the drop lands beside it, in its containing folder.
			return (row.parentElement as HTMLElement | null)?.dataset['parent'] ?? this.rootPath;
		}
		return this.rootPaths.length > 1 ? null : this.rootPath;
	}

	/** The folder an external drag currently points at (the drop ring's owner). */
	private dropFolder: string | null = null;

	/** An OS file drag moved over the window (the workbench routes Tauri's window-level
	 *  drag events here, the physical position already divided into CSS pixels): the
	 *  folder under the cursor takes the drop ring. Returns whether the Explorer owns
	 *  the drop — false and the workbench keeps its own, opening the files. */
	noteExternalDrag(x: number, y: number): boolean {
		this.dropFolder = this.dropFolderAt(x, y);
		this.paintDropTarget(this.dropFolder);
		return this.dropFolder !== null;
	}

	/** The drag left the window or settled: the ring goes. */
	endExternalDrag(): void {
		this.dropFolder = null;
		this.paintDropTarget(null);
	}

	private paintDropTarget(folder: string | null): void {
		this.dropRow?.classList.remove('drop-into');
		this.dropRow = null;
		// The single root has no row of its own: the whole tree rings instead.
		this.body.classList.toggle('drop-root', folder !== null && folder === this.rootPath && this.rootPaths.length <= 1);
		if (folder !== null) this.dropRow = this.rowFor(folder);
		this.dropRow?.classList.add('drop-into');
	}

	/** Files dropped over the Explorer at this viewport point: copied into the folder
	 *  under it (each beside whatever already exists there — the backend's " (copy)"
	 *  naming), the last landed entry revealed and selected. Returns whether the drop
	 *  was consumed here — false and the workbench opens the files, as a drop anywhere
	 *  else always has. */
	async dropExternalFiles(x: number, y: number, paths: string[]): Promise<boolean> {
		const folder = this.dropFolderAt(x, y);
		this.endExternalDrag();
		if (folder === null) return false;
		if (paths.length === 0) return true;
		let landed: string[] = [];
		try {
			landed = await this.progress.track(() => copyInto(paths, folder));
		} catch (error) {
			notify('error', String(error));
			return true;
		}
		if (landed.length > 0) {
			await this.refresh();
			await this.reveal(landed[landed.length - 1]!);
		}
		return true;
	}

	private onKey(event: KeyboardEvent): void {
		const rows = Array.from(this.tree.querySelectorAll<HTMLElement>('.row[data-path]'));
		if (rows.length === 0) return;
		const index = rows.findIndex((r) => r.dataset['path'] === this.selected);
		const current = index === -1 ? null : rows[index]!;
		if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
			event.preventDefault();
			const next = rows[Math.max(0, Math.min(rows.length - 1, index + (event.key === 'ArrowDown' ? 1 : -1)))]!;
			this.select(next.dataset['path']!);
			next.scrollIntoView({ block: 'nearest' });
		} else if (event.key === 'ArrowRight' && current?.dataset['dir'] === '1') {
			event.preventDefault();
			// A collapsed folder expands; an expanded one steps into its first child.
			if (!this.expanded.has(current.dataset['path']!)) {
				void this.toggle(current.dataset['path']!);
			} else {
				const child = rows[index + 1];
				if (child && (child.parentElement as HTMLElement).dataset['parent'] === current.dataset['path']) {
					this.select(child.dataset['path']!);
					child.scrollIntoView({ block: 'nearest' });
				}
			}
		} else if (event.key === 'ArrowLeft' && current) {
			event.preventDefault();
			if (current.dataset['dir'] === '1' && this.expanded.has(current.dataset['path']!)) {
				void this.toggle(current.dataset['path']!);
			} else {
				const parent = (current.parentElement as HTMLElement).dataset['parent'];
				if (parent) this.select(parent);
			}
		} else if (event.key === 'Enter' && current) {
			event.preventDefault();
			current.click();
		} else if (event.key === 'F2' && current) {
			event.preventDefault();
			void this.renameInline(current.dataset['path']!);
		} else if (event.key === 'Delete' && current) {
			event.preventDefault();
			void this.delete(current.dataset['path']!, event.shiftKey);
		} else if ((event.key === 'Home' || event.key === 'End') && !event.ctrlKey && !event.metaKey && !event.altKey) {
			event.preventDefault();
			const target = event.key === 'Home' ? rows[0]! : rows[rows.length - 1]!;
			this.select(target.dataset['path']!);
			target.scrollIntoView({ block: 'nearest' });
		} else if (event.key.length === 1 && event.key !== ' ' && !event.ctrlKey && !event.metaKey && !event.altKey) {
			// VS Code's type navigation: printable characters (only while the tree holds the
			// focus) navigate the tree by label. The key never reaches the global handler.
			event.preventDefault();
			event.stopPropagation();
			this.typeNavigate(event.key);
		} else if (event.key === 'Escape' && this.typeFilter !== '') {
			event.preventDefault();
			event.stopPropagation();
			this.clearTypeFilter();
		} else if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey) {
			// The tree's own clipboard keys (VS Code's explorer keys, only while the tree holds
			// the focus): Copy / Cut clip the selection, Paste lands in the focused row's
			// folder. The propagation stops here, so the global handler never turns the key
			// into an editor command against the tree.
			const key = event.key.toLowerCase();
			if (key === 'c' && current) {
				event.preventDefault();
				event.stopPropagation();
				this.clipSelection(this.groupFor(current.dataset['path']!), false);
			} else if (key === 'x' && current) {
				event.preventDefault();
				event.stopPropagation();
				this.clipSelection(this.groupFor(current.dataset['path']!), true);
			} else if (key === 'v') {
				event.preventDefault();
				event.stopPropagation();
				void this.pasteInto(this.targetFolder());
			}
		}
	}

	/** File > New File: an inline input in the selected folder (or the root). */
	newFile(): Promise<void> {
		if (!this.rootPath) return Promise.resolve();
		return this.createInline(this.targetFolder(), false);
	}

	/* ---------- Context menu & operations ---------- */

	private showMenu(event: MouseEvent, path: string, isDir: boolean): void {
		const folder = isDir ? path : path.slice(0, path.length - basename(path).length - 1);
		const isRoot = path === this.rootPath;
		const pair = this.comparePair(path, isDir);
		// A right-click into a live multi-selection acts on the whole of it (the clipboard's
		// Copy/Cut below, and the delete); anywhere else the clicked entry is the whole story.
		const group = this.groupFor(path);
		// The entry picked through "Select for Compare" pairs with another entry of the same
		// kind; opening the pair clears the pick, ready for the next one.
		const withRow = this.compareWith !== null && this.compareWith !== path ? this.rowFor(this.compareWith) : null;
		const canCompare = withRow !== null && (withRow.dataset['dir'] === '1') === isDir;
		showContextMenu(event.clientX, event.clientY, [
			...(pair ? [
				{ label: isDir ? t('explorer.compareFolders') : t('explorer.compareFiles'), run: () => this.onCompare?.(pair[0], pair[1], isDir) },
				'separator'
			] : []) as MenuEntry[],
				...(isDir ? [] : [
					// A Markdown file opens as its rendered preview, like VS Code's own
					// explorer entries (the editor's toolbar button and Ctrl+Shift+V do the same).
					...(/\.(md|markdown)$/i.test(path) ? [
						{ label: t('explorer.openPreview'), run: () => this.onOpenMarkdownPreview?.(path, false) },
						{ label: t('explorer.openPreviewSide'), run: () => this.onOpenMarkdownPreview?.(path, true) }
					] as MenuEntry[] : []),
					// An HTML page renders in the system's default browser (the opener's
					// open-path does the platform open) — the editor has no page preview to
					// offer, and a visitor's browser cannot reach the PC's file, so the row
					// hides on the remote shell like the Reveal entry.
					...(remoteShell() || !/\.(html?|xhtml)$/i.test(path) ? [] : [
						{ label: t('explorer.openInBrowser'), run: () => void openPath(path).catch((e) => notify('error', String(e))) }
					] as MenuEntry[]),
					// A video/audio file opens in its system player too — the webview build's
					// codec set is not every codec's, and the file manager's open does not
					// depend on it (desktop only; the remote open is a download).
					...(remoteShell() || isDir || !mediaMime(basename(path)) ? [] : [
						{ label: t('media.systemPlayer'), run: () => void openPath(path).catch((e) => notify('error', String(e))) }
					] as MenuEntry[]),
					{ label: t('explorer.openToTheRight'), run: () => this.onOpenInDirection?.(path, 'right') },
				{ label: t('explorer.openToTheLeft'), run: () => this.onOpenInDirection?.(path, 'left') },
				{ label: t('explorer.openBelow'), run: () => this.onOpenInDirection?.(path, 'down') },
				{ label: t('explorer.openAbove'), run: () => this.onOpenInDirection?.(path, 'up') },
				...(() => {
					const custom = matchingCustomEditors(path);
					if (custom.length === 0) return [] as MenuEntry[];
					const items: MenuEntry[] = custom.map((editor) => ({
						label: `Open with ${editor.displayName}`,
						run: () => this.onOpenWithCustomEditor?.(editor.viewType, path)
					}));
					if (custom.some((editor) => editor.priority === 'default')) {
						items.push({ label: 'Open with Text Editor', run: () => this.onOpenWithDefault?.(path) });
					}
					return items;
				})(),
				{ label: t('explorer.openHex'), run: () => this.onOpenHex?.(path) },
				'separator'
			] as MenuEntry[]),
			{ label: t('explorer.newFile'), run: () => void this.createInline(folder, false) },
			{ label: t('explorer.newFolder'), run: () => void this.createInline(folder, true) },
			'separator',
			// "Reveal in File Explorer" opens the PC's own desktop Explorer: a browser page
			// has no such place. Hidden on the remote shell (the opener shim's
			// remote-picker fallback stays for anything else that reveals).
			...(remoteShell() ? [] : [{ label: t('explorer.revealInFileExplorer'), run: () => void revealItemInDir(path).catch((e) => notify('error', String(e))) }] as MenuEntry[]),
			// File transfers are the remote session's own (K16, docs/remote-client-plan.md
			// §11): a file downloads to the device, a folder downloads zipped and receives
			// uploads — over the remote wire. The desktop app has no rows: copying between
			// two folders of one machine is the system file manager's job.
			...(remoteShell() ? transferMenuEntries(path, isDir) : []),
			...(isDir ? [
				{ label: t('explorer.findInFolder'), run: () => this.onFindInFolder?.(path) },
				{ label: t('explorer.moduleAnalysis'), run: () => this.onModuleAnalysis?.(this.selectedFolders(path)) }
			] : []),
			// A folder row opens the terminal in the folder; a file row in its containing one.
			{ label: t('explorer.openInTerminal'), run: () => this.onOpenInTerminal?.(folder) },
			'separator',
			// The Explorer clipboard (VS Code's group): the multi-selection is what Copy and
			// Cut speak for (a lone row clips alone), Paste lands in the folder the menu was
			// opened on, Duplicate clones the selection in place. The backend confines both
			// paste halves to the open folders and never clobbers what exists.
			{ label: t('explorer.cut'), keybinding: 'Ctrl+X', disabled: isRoot, run: () => this.clipSelection(group, true) },
			{ label: t('explorer.copy'), keybinding: 'Ctrl+C', run: () => this.clipSelection(group, false) },
			// A multi-selection copies one path per line, in selection order (VS Code's
			// behaviour); a lone entry copies alone.
			{ label: t('explorer.copyPath'), keybinding: 'Shift+Alt+C', run: () => void writeText(group.join('\n')) },
			{ label: t('explorer.copyRelativePath'), keybinding: 'Ctrl+K Ctrl+Shift+C', run: () => void writeText(group.map((p) => relativeTo(this.rootPath!, p)).join('\n')) },
			{ label: t('explorer.paste'), keybinding: 'Ctrl+V', disabled: this.clipboard === null, run: () => void this.pasteInto(folder) },
			{ label: t('explorer.duplicate'), disabled: isRoot, run: () => void this.duplicateSelection(group) },
			'separator',
			{ label: t('explorer.selectForCompare'), disabled: this.compareWith === path, run: () => { this.compareWith = path; } },
			...(canCompare ? [{
				label: t('explorer.compareWithSelected'),
				run: () => {
					const left = this.compareWith!;
					this.compareWith = null;
					this.onCompare?.(left, path, isDir);
				}
			}] as MenuEntry[] : []),
			'separator',
			{ label: t('explorer.rename'), keybinding: 'F2', disabled: isRoot, run: () => void this.renameInline(path) },
			{ label: t('explorer.delete'), keybinding: 'Delete', disabled: isRoot, run: () => void this.delete(path) },
			// Extensions' `contributes.menus["explorer/context"]` entries, handed VS Code's
			// arguments: the clicked resource as a Uri, then the whole selection as Uris (the
			// clicked one alone when it is outside the selection).
			...menuSection('explorer/context', [contextUri(path), (this.selection.includes(path) ? this.selectedPaths : [path]).map(contextUri)], { ...resourceContext(path), explorerResourceIsFolder: isDir, explorerResourceIsRoot: isRoot, listMultiSelection: this.selection.length > 1 })
		]);
	}

	/** An inline input row under `folder` (expanded first), like VS Code's new file/folder. */
	private async createInline(folder: string, isDir: boolean): Promise<void> {
		if (!this.rootPath) return;
		let container: HTMLElement = this.tree;
		let depth = 0;
		if (folder !== this.rootPath) {
			const row = this.rowFor(folder);
			if (!row) return;
			if (!this.expanded.has(folder)) await this.toggle(folder);
			container = this.childrenContainer(row, folder);
			depth = Number(row.dataset['depth']) + 1;
		}
		const row = el('div', 'row');
		row.style.paddingLeft = `${8 + depth * 8}px`;
		const placeholder = icon(isDir ? 'folder' : 'file');
		row.append(el('span', 'twistie'), el('span', 'icon', [placeholder]));
		const input = el('input', 'inline-input');
		input.type = 'text';
		input.spellcheck = false;
		row.appendChild(input);
		if (!isDir) input.addEventListener('input', () => {
			placeholder.style.color = fileIconColor(input.value) ?? '';
		});
		container.prepend(row);
		input.focus();
		const value = await inlineInput(input, (name) => this.validateName(folder, name));
		row.remove();
		if (value === null) return;
		const target = joinPath(folder, value);
		try {
			await (isDir ? createFolder(target) : createFile(target));
		} catch (error) {
			notify('error', String(error));
			return;
		}
		await this.refresh();
		this.select(target);
		if (!isDir) this.onFileOpened?.(target);
	}

	private async renameInline(path: string): Promise<void> {
		const row = this.rowFor(path);
		if (!row || path === this.rootPath) return;
		const label = row.querySelector<HTMLElement>('.label')!;
		const input = el('input', 'inline-input');
		input.type = 'text';
		input.spellcheck = false;
		input.value = basename(path);
		label.replaceWith(input);
		input.focus();
		const stem = input.value.lastIndexOf('.');
		input.setSelectionRange(0, row.dataset['dir'] === '1' || stem <= 0 ? input.value.length : stem);
		const folder = path.slice(0, path.length - basename(path).length - 1);
		// The entry's own name never collides with itself: a case-only rename (readme.md ->
		// README.md) is a rename, not a clash with an existing file.
		const value = await inlineInput(input, (name) => (name === basename(path) ? null : this.validateName(folder, name, basename(path))));
		input.replaceWith(label);
		if (value === null || value === basename(path)) return;
		const target = joinPath(folder, value);
		try {
			await renamePath(path, target);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		this.rekeyExpanded(path, target);
		this.onPathRenamed?.(path, target);
		await this.refresh();
		this.select(target);
	}

	/** A renamed folder keeps its expanded state (and that of the folders beneath it): the
	 *  expanded set is keyed by path, so the old spellings are moved to the new ones. A
	 *  deleted folder (`to` null) just drops out, so stale paths never reach the snapshot. */
	private rekeyExpanded(from: string, to: string | null): void {
		const prefix = toPosix(from) + '/';
		for (const expanded of [...this.expanded]) {
			if (expanded !== from && !toPosix(expanded).startsWith(prefix)) continue;
			this.expanded.delete(expanded);
			if (to !== null) this.expanded.add(to + expanded.slice(from.length));
		}
		this.onExpandedChange?.();
	}

	/** VS Code's delete: to the Recycle Bin by default (Shift+Delete, or a Recycle Bin that
	 *  refuses, deletes permanently), with VS Code's prompts. The menu and the keyboard hand
	 *  in the clicked (or focused) entry, and a live multi-selection around it deletes as
	 *  one: a single confirmation naming the count, each entry through the same machinery,
	 *  one refresh when the last has landed. */
	private async delete(path: string, permanent = false): Promise<void> {
		const targets = this.selection.length > 1 && this.selection.includes(path) ? [...this.selection] : [path];
		const deletable = targets.filter((target) => target !== this.rootPath);
		if (deletable.length === 0) return;
		const isDir = deletable.length === 1 && this.rowFor(deletable[0]!)?.dataset['dir'] === '1';
		const what = deletable.length === 1
			? tf(isDir ? 'explorer.deleteWhat.withContents' : 'explorer.deleteWhat.named', basename(deletable[0]!))
			: tf('explorer.deleteWhat.entries', deletable.length);
		const restorable = deletable.length === 1 ? t(isDir ? 'explorer.deleteRestoreFolder' : 'explorer.deleteRestoreFile') : t('explorer.deleteRestoreThem');
		const confirmed = permanent
			? await confirmDialog(tf('explorer.deletePermanentConfirm', what), t('explorer.deletePermanentButton'))
			: await confirmDialog(tf('explorer.deleteConfirm', what, restorable), t('explorer.deleteRecycleButton'));
		if (!confirmed) return;
		await this.progress.track(async () => {
			for (const target of deletable) await this.deleteConfirmed(target, permanent);
		});
		await this.refresh();
	}

	/** The confirmed half of one delete: the IPC call, the Recycle Bin refusal's
	 *  permanent-delete offer, the expanded set's rekey, the workbench's notification. */
	private async deleteConfirmed(path: string, permanent: boolean): Promise<void> {
		const isDir = this.rowFor(path)?.dataset['dir'] === '1';
		const what = tf(isDir ? 'explorer.deleteWhat.withContents' : 'explorer.deleteWhat.named', basename(path));
		try {
			await deletePath(path, permanent);
		} catch (error) {
			if (permanent) {
				notify('error', String(error));
				return;
			}
			// The Recycle Bin refused (a network share, a path it cannot handle): offer the
			// permanent delete instead, as VS Code does - one more confirmation, no re-prompt.
			const retry = await confirmDialog(tf('explorer.deleteRecycleFailed', what), t('explorer.deletePermanentButton'), 'error');
			if (!retry) return;
			try {
				await deletePath(path, true);
			} catch (again) {
				notify('error', String(again));
				return;
			}
		}
		if (isDir) this.rekeyExpanded(path, null);
		await this.onPathDeleted?.(path);
	}

	/* ---------- Clipboard: Copy / Cut / Paste / Duplicate (VS Code's group) ---------- */

	/** The entries a clipboard- or delete-shaped act on one row speaks for: the whole live
	 *  multi-selection when the row is inside it, the row alone otherwise. */
	private groupFor(path: string): string[] {
		return this.selection.includes(path) && this.selection.length >= 2 ? [...this.selection] : [path];
	}

	/** Clip `paths` for the next paste — a cut dims its rows until the paste lands. The root
	 *  itself is never clipped (a paste of the workspace would move it into itself). */
	private clipSelection(paths: string[], cut: boolean): void {
		const entries = paths.filter((p) => p !== this.rootPath);
		if (entries.length === 0) return;
		this.clipboard = { paths: entries, cut };
		this.paintClipboard();
	}

	/** The cut dim over the rows that exist right now (a refresh reconciles rows without the
	 *  clipboard's knowledge, so the paint runs over the whole tree). */
	private paintClipboard(): void {
		const cut = new Set(this.clipboard?.cut ? this.clipboard.paths : []);
		for (const row of this.tree.querySelectorAll<HTMLElement>('.row[data-path]')) {
			row.classList.toggle('cut-pending', cut.has(row.dataset['path']!));
		}
	}

	/** Paste the clipboard into `folder`: a cut's entries move (the clipboard and its dim
	 *  clear with them), a copy's land beside whatever exists (" (copy)" naming). The last
	 *  landed entry is revealed; the paste's own refresh and the watcher's ride the one
	 *  coalesced flight (src/platform/coalesce.ts). */
	private async pasteInto(folder: string): Promise<void> {
		const clipped = this.clipboard;
		if (!clipped || !this.rootPath) return;
		let landed: string[] = [];
		try {
			landed = await this.progress.track(async () =>
				(clipped.cut ? await pasteMove(clipped.paths, folder) : await pasteCopy(clipped.paths, folder)) ?? []
			);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (clipped.cut) {
			this.clipboard = null;
			this.paintClipboard();
		}
		await this.refresh();
		if (landed.length > 0) void this.reveal(landed[landed.length - 1]!);
	}

	/** Duplicate: every entry is copied into its own containing folder, beside whatever
	 *  exists there — the entries grouped by folder, one paste per folder. */
	private async duplicateSelection(paths: string[]): Promise<void> {
		if (!this.rootPath) return;
		const groups = new Map<string, string[]>();
		for (const path of paths) {
			if (path === this.rootPath) continue;
			const parent = dirname(path);
			const list = groups.get(parent) ?? [];
			list.push(path);
			groups.set(parent, list);
		}
		if (groups.size === 0) return;
		let landed: string[] = [];
		try {
			await this.progress.track(async () => {
				for (const [parent, entries] of groups) {
					landed = landed.concat((await pasteCopy(entries, parent)) ?? []);
				}
			});
		} catch (error) {
			notify('error', String(error));
			return;
		}
		await this.refresh();
		if (landed.length > 0) void this.reveal(landed[landed.length - 1]!);
	}

	/** `except` is the entry being renamed: its own current name is not a collision. */
	private validateName(folder: string, name: string, except: string | null = null): string | null {
		if (name.trim() === '') return 'A file or folder name must be provided.';
		if (/[<>:"/\\|?*\x00-\x1f]/.test(name) || name === '.' || name === '..' || name.endsWith(' ') || name.endsWith('.')) return `The name ${name} is not valid as a file or folder name.`;
		const existing = Array.from(this.childrenNames(folder)).filter((n) => n !== except);
		if (existing.some((n) => n.toLowerCase() === name.toLowerCase())) return `A file or folder ${name} already exists at this location.`;
		return null;
	}

	private *childrenNames(folder: string): Iterable<string> {
		// The rendered children of `folder`: the tree's own top level is the single root's
		// listing, but a multi-root tree renders a virtual level there — even the first
		// root's children sit in the root row's `.children` group.
		let container: HTMLElement | null = null;
		if (this.rootPaths.length <= 1 && folder === this.rootPath) {
			container = this.tree;
		} else {
			const next = this.rowFor(folder)?.nextElementSibling as HTMLElement | null;
			if (next?.classList.contains('children') && next.dataset['parent'] === folder) container = next;
		}
		if (!container) return;
		for (const row of container.querySelectorAll<HTMLElement>(':scope > .row[data-path]')) {
			yield basename(row.dataset['path']!);
		}
	}

	/** Every folder currently expanded, spelled repo-relative, for callers that mirror the
	 *  tree. A multi-root workspace keys each entry by its own root — the entry serializes
	 *  as its absolute posix path (unambiguous per root), which `setRoots` routes back to
	 *  its root; a single root keeps the repo-relative spelling. */
	expandedFolders(): string[] {
		if (!this.rootPath) return [];
		if (this.rootPaths.length > 1) return Array.from(this.expanded).map((p) => toPosix(p));
		return Array.from(this.expanded).map((p) => toPosix(relativeTo(this.rootPath!, p)));
	}
}

/** The tree asks its inline inputs to give up (a refresh or re-render drops their rows). */
const INLINE_CANCEL_EVENT = 'inline-cancel';

/** Resolve with the input's value on Enter (when valid), null on Escape or a tree-side cancel.
 *  Losing focus commits a valid name and cancels an empty or invalid one - VS Code's explorer
 *  input box. */
function inlineInput(input: HTMLInputElement, validate: (name: string) => string | null): Promise<string | null> {
	return new Promise((resolve) => {
		let done = false;
		const finish = (value: string | null) => {
			if (done) return;
			done = true;
			input.removeEventListener('blur', onBlur);
			resolve(value);
		};
			const onBlur = () => {
			// A refresh's reconcile moves rows (detach + reattach), which the browser reports
			// as a blur; while one runs, an input still in the tree holds its state — the
			// refresh re-anchors and re-focuses it. Only the user's own blur settles.
			if (reconcileDepth > 0 && input.isConnected) return;
			finish(input.value.trim() !== '' && validate(input.value) === null ? input.value : null);
		};
		input.addEventListener('keydown', (event) => {
			event.stopPropagation();
			if (event.key === 'Enter') {
				event.preventDefault();
				const error = validate(input.value);
				if (error) {
					input.title = error;
					input.style.borderColor = 'var(--vscode-inputValidation-errorBorder)';
					notify('error', error);
					return;
				}
				finish(input.value);
			} else if (event.key === 'Escape') {
				event.preventDefault();
				finish(null);
			}
		});
		input.addEventListener('blur', onBlur);
		input.addEventListener(INLINE_CANCEL_EVENT, () => finish(null));
	});
}
