// A file's history: the commits that touched it, newest first, as VS Code's Timeline lists
// them - hash, subject, author, relative date - with commit search/filtering, compare-any-two
// revisions, compare-with-working-tree, copy hash, and open-at-revision actions.

import { fileLog, type HistoryEntry } from '../../platform/ipc/scm';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';

import type { DiffRequest } from '../editor/types';
import type { BlameLine } from './types';
import { basename, el, icon, notify, toPosix, ViewProgressBar, withBusyButton } from '../../platform/ui/index';


/** The commits that touched `relativePath` (repo-relative, posix), newest first. A null
 *  answer (an unscripted mock, a backend that answered nothing) lists no commits. */
export async function loadFileHistory(repo: string, relativePath: string, maxCommits = 300): Promise<HistoryEntry[]> {
	return (await fileLog(relativePath, maxCommits, repo)) ?? [];
}

/** "3 hours ago", "2 days ago", or the date for anything older than a month. */
export function relativeDate(seconds: number, now = Date.now()): string {
	const delta = Math.max(0, Math.floor(now / 1000) - seconds);
	if (delta < 60) return 'just now';
	if (delta < 3600) return `${Math.floor(delta / 60)} min ago`;
	if (delta < 86400) { const h = Math.floor(delta / 3600); return `${h} hour${h === 1 ? '' : 's'} ago`; }
	if (delta < 30 * 86400) { const d = Math.floor(delta / 86400); return `${d} day${d === 1 ? '' : 's'} ago`; }
	return new Date(seconds * 1000).toLocaleDateString();
}

/** The history tab's contents: searchable list of commits for one file, with two-revision diffing. */
export class FileHistoryView {
	private readonly list: HTMLElement;
	private readonly countBadge: HTMLElement;
	private readonly compareBanner: HTMLElement;
	private readonly progress = new ViewProgressBar();
	private entries: HistoryEntry[] = [];
	private filter = '';
	private pinnedBase: HistoryEntry | null = null;
	/** A row was clicked: the diff of the file at that commit against its parent (or pinned base). */
	onOpenDiff: ((diff: DiffRequest) => void) | null = null;
	/** The file at that commit, read-only. */
	onOpenRevision: ((revision: string, path: string, title: string) => void) | null = null;

	constructor(container: HTMLElement, private readonly repo: string, private readonly path: string) {
		container.classList.add('file-history');
		const relative = toPosix(path);
		this.countBadge = el('span', 'description', ['']);
		const searchInput = el('input', 'input') as HTMLInputElement;
		searchInput.type = 'text';
		searchInput.placeholder = 'Filter by message, author, or hash…';
		searchInput.spellcheck = false;
		searchInput.addEventListener('input', () => {
			this.filter = searchInput.value.trim().toLowerCase();
			this.render();
		});
		searchInput.addEventListener('keydown', (e) => e.stopPropagation());
		const refreshBtn = el('button', 'action-btn', [icon('refresh')]) as HTMLButtonElement;
		refreshBtn.title = 'Refresh history';
		refreshBtn.addEventListener('click', () => void withBusyButton(refreshBtn, () => this.load()));
		container.appendChild(el('div', 'file-history-header', [
			icon('history'),
			el('span', 'label', [basename(relative)]),
			el('span', 'description', [relative]),
			this.countBadge,
			refreshBtn
		]));
		container.appendChild(this.progress.el);
		const filterBar = el('div', 'file-history-header', [searchInput]);
		container.appendChild(filterBar);
		this.compareBanner = el('div', 'file-history-header');
		this.compareBanner.hidden = true;
		container.appendChild(this.compareBanner);
		this.list = el('div', 'file-history-list');
		this.list.appendChild(el('div', 'file-history-empty', ['Loading history…']));
		container.appendChild(this.list);
		void this.load();
	}

	async load(): Promise<void> {
		await this.progress.track(async () => {
			let entries: HistoryEntry[];
			try {
				entries = await loadFileHistory(this.repo, toPosix(this.path));
			} catch (error) {
				this.list.replaceChildren(el('div', 'file-history-empty', [String(error)]));
				return;
			}
			this.entries = entries;
			this.render();
		});
	}

	private renderCompareBanner(): void {
		if (!this.pinnedBase) {
			this.compareBanner.hidden = true;
			this.compareBanner.replaceChildren();
			return;
		}
		this.compareBanner.hidden = false;
		const clearBtn = el('button', 'action-btn', [icon('close')]) as HTMLButtonElement;
		clearBtn.title = 'Cancel compare selection';
		clearBtn.addEventListener('click', () => {
			this.pinnedBase = null;
			this.render();
		});
		this.compareBanner.replaceChildren(
			icon('diff'),
			el('span', 'label', [`Base: ${this.pinnedBase.hash.slice(0, 8)} — click another commit to compare`]),
			clearBtn
		);
	}

	private render(): void {
		this.renderCompareBanner();
		this.list.innerHTML = '';
		const filtered = this.filter === ''
			? this.entries
			: this.entries.filter((e) =>
				e.message.toLowerCase().includes(this.filter) ||
				e.author.toLowerCase().includes(this.filter) ||
				e.hash.toLowerCase().includes(this.filter)
			);
		this.countBadge.textContent = this.entries.length === filtered.length
			? `(${this.entries.length})`
			: `(${filtered.length} / ${this.entries.length})`;
		if (filtered.length === 0) {
			this.list.appendChild(el('div', 'file-history-empty', [
				this.entries.length === 0 ? 'No commits touch this file.' : 'No matching commits.'
			]));
			return;
		}
		const relative = toPosix(this.path);
		const pathAt = (revision: string | undefined, fallback: string): string =>
			this.entries.find((entry) => entry.hash === revision)?.path || fallback;

		for (const entry of filtered) {
			const entryPath = entry.path || relative;
			const parent = entry.parents[0];
			const isPinned = this.pinnedBase?.hash === entry.hash;
			const copyBtn = el('button', 'action-btn', [icon('copy')]) as HTMLButtonElement;
			copyBtn.title = `Copy commit hash (${entry.hash.slice(0, 8)})`;
			copyBtn.addEventListener('click', (e) => {
				e.stopPropagation();
				void writeText(entry.hash).then(() => notify('info', `Copied ${entry.hash.slice(0, 8)}`), () => undefined);
			});
			const pinBtn = el('button', 'action-btn' + (isPinned ? ' active' : ''), [icon('git-compare')]) as HTMLButtonElement;
			pinBtn.title = isPinned ? 'Unpin compare base' : 'Select as base commit for two-revision diff';
			pinBtn.addEventListener('click', (e) => {
				e.stopPropagation();
				this.pinnedBase = isPinned ? null : entry;
				this.render();
			});
			const worktreeBtn = el('button', 'action-btn', [icon('diff')]) as HTMLButtonElement;
			worktreeBtn.title = 'Compare this revision with working tree';
			worktreeBtn.addEventListener('click', (e) => {
				e.stopPropagation();
				this.onOpenDiff?.({
					id: `history-wt:${entry.hash}:${entryPath}`,
					title: `${basename(entryPath)} (${entry.hash.slice(0, 8)} ↔ Working Tree)`,
					left: { revision: entry.hash, path: entryPath, label: entry.hash.slice(0, 8), exists: true },
					right: { revision: '*', path: relative, label: 'Working Tree', exists: true }
				});
			});
			const openRevBtn = el('button', 'action-btn', [icon('go-to-file')]) as HTMLButtonElement;
			openRevBtn.title = 'Open file at this revision (read-only)';
			openRevBtn.addEventListener('click', (e) => {
				e.stopPropagation();
				this.onOpenRevision?.(entry.hash, entryPath, `${basename(entryPath)} @ ${entry.hash.slice(0, 8)}`);
			});

			const row = el('div', 'row file-history-row' + (isPinned ? ' selected' : ''), [
				el('span', 'file-history-hash', [entry.hash.slice(0, 8)]),
				el('span', 'file-history-message', [entry.message]),
				el('span', 'file-history-meta', [`${entry.author} · ${relativeDate(entry.date)}`]),
				el('span', 'actions', [pinBtn, worktreeBtn, openRevBtn, copyBtn])
			]);
			row.title = `${entry.hash}\n${entry.message}\n${entry.author}, ${new Date(entry.date * 1000).toLocaleString()}`;
			row.addEventListener('click', () => {
				if (this.pinnedBase && this.pinnedBase.hash !== entry.hash) {
					const base = this.pinnedBase;
					const basePath = base.path || relative;
					this.pinnedBase = null;
					this.render();
					this.onOpenDiff?.({
						id: `history-pair:${base.hash}:${entry.hash}:${entryPath}`,
						title: `${basename(entryPath)} (${base.hash.slice(0, 8)} ↔ ${entry.hash.slice(0, 8)})`,
						left: { revision: base.hash, path: basePath, label: base.hash.slice(0, 8), exists: true },
						right: { revision: entry.hash, path: entryPath, label: entry.hash.slice(0, 8), exists: true }
					});
					return;
				}
				this.onOpenDiff?.({
					id: `history:${entry.hash}:${entryPath}`,
					title: `${basename(entryPath)} (${entry.hash.slice(0, 8)})`,
					left: { revision: parent ?? entry.hash, path: parent ? pathAt(parent, entryPath) : entryPath, label: parent ? parent.slice(0, 8) : 'empty', exists: parent !== undefined },
					right: { revision: entry.hash, path: entryPath, label: entry.hash.slice(0, 8), exists: true }
				});
			});
			row.addEventListener('contextmenu', (event) => {
				event.preventDefault();
				this.onOpenRevision?.(entry.hash, entryPath, `${basename(entryPath)} @ ${entry.hash.slice(0, 8)}`);
			});
			this.list.appendChild(row);
		}
	}
}

/* ---------- Blame ---------- */

/** The gutter text of a blame line: "author, 3 days ago" - the uncommitted marker for an
 *  all-zero hash. */
export function blameLabel(line: BlameLine, now = Date.now()): string {
	if (/^0+$/.test(line.hash)) return 'You, uncommitted';
	return `${line.author}, ${relativeDate(line.time, now)}`;
}
