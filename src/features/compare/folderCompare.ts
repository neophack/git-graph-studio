// The Folder Compare editor: a Beyond Compare-style view of two folders - every file with its
// status (left only / right only / different / same), a text diff of a chosen file's two
// versions, and the sync actions (copy to the other side, delete) that flow through the same
// filesystem commands the Explorer uses.

import { copyInto, createFolder, type FileContents, deletePath, fileProbe, readFile, renamePath, writeFile } from '../../platform/ipc/fs';
import { compareDirs } from '../../platform/ipc/search';
import { scmDiff } from '../../platform/ipc/scm';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import type { EditorView } from '@codemirror/view';
import type { TextDiffView } from '../editor/types';

import { coalesced } from '../../platform/coalesce';
import { loadDiffView, loadHexCompare, loadTextEditor } from '../../platform/lazy';
import type { HexCompareView } from '../viewers/types';

import { tf } from '../../platform/i18n';
import { basename, confirmDialog, dirname, el, icon, joinPath, notify, progressToast, showContextMenu, ViewProgressBar, withBusyButton, type MenuEntry } from '../../platform/ui/index';

import type { DirDiffEntry } from '../../platform/ipc/search';
export type { DirDiffEntry };

const STATUS_META: Record<DirDiffEntry['status'], { icon: string; title: string; cls: string }> = {
	leftOnly: { icon: 'arrow-left', title: 'Only in the left folder', cls: 'fc-left-only' },
	rightOnly: { icon: 'arrow-right', title: 'Only in the right folder', cls: 'fc-right-only' },
	different: { icon: 'diff', title: 'The files differ', cls: 'fc-different' },
	same: { icon: 'check', title: 'Identical', cls: 'fc-same' }
};

const FC_RENDER_PAGE = 500;
const FC_DEBOUNCE_THRESHOLD = 1000;

/** Whether two absolute paths name the same file: separators apart (the backend joins
 *  with the platform's own) and, on a Windows drive path, case apart. */
function sameFile(a: string, b: string): boolean {
	const spelled = (path: string): string => {
		const slashed = path.replace(/\\/g, '/').replace(/\/+$/, '');
		return /^[a-zA-Z]:\//.test(slashed) ? slashed.toLowerCase() : slashed;
	};
	return spelled(a) === spelled(b);
}

export class FolderCompareView {
	private readonly pane: HTMLElement;
	private readonly progress = new ViewProgressBar();
	private readonly left: string;
	private readonly right: string;
	private entries: DirDiffEntry[] = [];
	private filter = '';
	private statusFilter: 'all' | DirDiffEntry['status'] = 'all';
	private filterTimer: ReturnType<typeof setTimeout> | null = null;
	private renderLimit = FC_RENDER_PAGE;
	private hideSame = true;
	private selected: string | null = null;
	private summaryBar: HTMLElement | null = null;
	private loading = false;
	/** The currently shown file's diff: both texts (a text file), or the hex comparison of
	 *  two binaries - whichever the chosen file asked for. */
	private fileDiff: { path: string; left: string; right: string; merge?: TextDiffView; view?: EditorView; hexCompare?: HexCompareView; host: HTMLElement } | null = null;
	/** Incremented on every render: a detail load started before the latest render is stale -
	 *  its DOM was wiped and its `fileDiff` slot reassigned, so its continuation must not
	 *  attach to the detached element nor claim the slot (the stale check in `detail`). */
	private detailLoad = 0;
	/** One comparison walk in flight, one queued: repeated Refresh clicks (or a sync action's
	 *  refresh landing inside a run) never stack concurrent full two-tree walks on the
	 *  backend — the platform's single-flight coalescer, as the SCM and Explorer use it. */
	private readonly refresh = coalesced(() => this.refreshOnce());

	onDispose: (() => void) | null = null;
	/** A file changed on disk through a sync action; the host refreshes editors and SCM. */
	onFilesChanged: (() => void) | null = null;

	constructor(pane: HTMLElement, options: { left: string; right: string }) {
		this.pane = pane;
		this.left = options.left;
		this.right = options.right;
		this.pane.classList.add('folder-compare');
		this.render();
		void this.refresh();
	}

	dispose(): void {
		this.fileDiff?.merge?.destroy();
		this.fileDiff?.view?.destroy();
		this.fileDiff?.hexCompare?.destroy();
		this.onDispose?.();
	}

	private async refreshOnce(): Promise<void> {
		this.loading = true;
		this.renderLimit = FC_RENDER_PAGE;
		this.render();
		await this.progress.track(async () => {
			try {
				const entries = await compareDirs(this.left, this.right, null, null);
				// A backend that answers nothing (a stub, a refused call) is an empty comparison,
				// not a crash in the render that follows.
				this.entries = Array.isArray(entries) ? entries : [];
			} catch (error) {
				this.entries = [];
				notify('error', String(error));
			}
		});
		this.loading = false;
		if (this.selected && !this.entries.some((e) => e.path === this.selected)) this.selected = null;
		this.render();
	}

	private visibleEntries(): DirDiffEntry[] {
		const query = this.filter.toLowerCase();
		return this.entries.filter((entry) => {
			if (this.statusFilter !== 'all') {
				if (entry.status !== this.statusFilter) return false;
			} else if (this.hideSame && entry.status === 'same') {
				return false;
			}
			return query === '' || entry.path.toLowerCase().includes(query);
		});
	}

	/* ---------- Rendering ---------- */

	/** The header (the two folders, the filter box, the toggles) is built once and stays: a
	 *  render replaces only the body beneath it, so a filter keystroke never rebuilds the very
	 *  input being typed into (which lost its focus after every character). */
	private headerElement: HTMLElement | null = null;

	private render(): void {
		this.fileDiff?.merge?.destroy();
		this.fileDiff?.view?.destroy();
		this.fileDiff?.hexCompare?.destroy();
		this.fileDiff = null;
		this.detailLoad++;
		if (!this.headerElement) {
			this.headerElement = this.header();
			this.pane.appendChild(this.headerElement);
			this.pane.appendChild(this.progress.el);
			this.summaryBar = el('div', 'fc-controls');
			this.summaryBar.style.cssText = 'padding:4px 10px;border-bottom:1px solid var(--vscode-panel-border);gap:6px;flex-wrap:wrap;';
			this.pane.appendChild(this.summaryBar);
		}
		this.renderSummaryBar();
		this.pane.querySelector(':scope > .fc-body')?.remove();
		const body = el('div', 'fc-body');
		body.appendChild(this.list());
		if (this.selected) body.appendChild(this.detail());
		this.pane.appendChild(body);
	}

	private header(): HTMLElement {
		const side = (label: 'left' | 'right', path: string) => {
			const button = el('button', 'fc-side', [icon(label === 'left' ? 'arrow-left' : 'arrow-right'), el('span', '', [path])]);
			button.title = path;
			return button;
		};
		const filter = el('input', 'input');
		filter.type = 'text';
		filter.placeholder = 'Filter by name';
		filter.spellcheck = false;
		filter.value = this.filter;
		filter.addEventListener('input', () => {
			const apply = () => {
				this.filter = filter.value;
				this.renderLimit = FC_RENDER_PAGE;
				this.render();
			};
			if (this.filterTimer !== null) { clearTimeout(this.filterTimer); this.filterTimer = null; }
			if (this.entries.length < FC_DEBOUNCE_THRESHOLD) {
				apply();
			} else {
				this.filterTimer = setTimeout(() => { this.filterTimer = null; apply(); }, 100);
			}
		});
		filter.addEventListener('keydown', (event) => event.stopPropagation());
		const hideSame = el('button', 'action-btn toggle' + (this.hideSame ? ' active' : ''), [icon('filter')]);
		hideSame.title = 'Hide identical files';
		hideSame.addEventListener('click', () => {
			this.hideSame = !this.hideSame;
			this.renderLimit = FC_RENDER_PAGE;
			hideSame.classList.toggle('active', this.hideSame);
			this.render();
		});
		const syncLR = el('button', 'action-btn', [icon('arrow-right')]) as HTMLButtonElement;
		syncLR.title = 'Sync all differing & left-only files Left → Right';
		syncLR.addEventListener('click', () => void withBusyButton(syncLR, () => this.syncAll('lr')));
		const syncRL = el('button', 'action-btn', [icon('arrow-left')]) as HTMLButtonElement;
		syncRL.title = 'Sync all differing & right-only files Right → Left';
		syncRL.addEventListener('click', () => void withBusyButton(syncRL, () => this.syncAll('rl')));
		const exportBtn = el('button', 'action-btn', [icon('copy')]) as HTMLButtonElement;
		exportBtn.title = 'Copy comparison report (Markdown)';
		exportBtn.addEventListener('click', () => void withBusyButton(exportBtn, () => this.copyReport()));
		const refresh = el('button', 'action-btn', [icon('refresh')]) as HTMLButtonElement;
		refresh.title = 'Refresh comparison';
		refresh.addEventListener('click', () => void withBusyButton(refresh, () => this.refresh()));
		return el('div', 'fc-header', [
			el('div', 'fc-sides', [side('left', this.left), el('span', 'fc-vs', ['↔']), side('right', this.right)]),
			el('div', 'fc-controls', [filter, hideSame, syncLR, syncRL, exportBtn, refresh])
		]);
	}

	private renderSummaryBar(): void {
		if (!this.summaryBar) return;
		const counts = { different: 0, leftOnly: 0, rightOnly: 0, same: 0 };
		for (const e of this.entries) counts[e.status]++;
		const pills: [typeof this.statusFilter, string, number][] = [
			['all', 'All', this.entries.length],
			['different', 'Different', counts.different],
			['leftOnly', 'Left Only', counts.leftOnly],
			['rightOnly', 'Right Only', counts.rightOnly],
			['same', 'Identical', counts.same]
		];
		this.summaryBar.replaceChildren(...pills.map(([key, label, count]) => {
			const btn = el('button', 'button secondary' + (this.statusFilter === key ? ' active' : ''), [`${label} (${count})`]) as HTMLButtonElement;
			btn.type = 'button';
			btn.addEventListener('click', () => {
				this.statusFilter = key;
				this.renderLimit = FC_RENDER_PAGE;
				this.render();
			});
			return btn;
		}));
	}

	/** Copy one file over the other side's: a text file through the read and write that
	 *  keep its encoding and line endings; anything else (a binary, a file the reader
	 *  declines) through the no-clobber `copy_into`. */
	private async copyOneFile(from: string, to: string): Promise<void> {
		const parent = dirname(to);
		if (parent !== '') await createFolder(parent).catch(() => undefined);
		// The source has to be there: a pair the walk listed a moment ago can have lost
		// its file since, and nothing below may touch the other side for a missing source.
		await fileProbe(from);
		const file = await readFile(from).catch(() => null);
		if (file && file.contents !== null && !file.binary) {
			await writeFile(to, file.contents, file.encoding, file.eol);
			return;
		}
		await this.replaceWithCopy(from, to, parent);
	}

	/** Put a copy of `from` at `to` through the no-clobber copier, whatever stands there.
	 *  The other side's file is never deleted first: it moves aside under a temporary
	 *  name, the copy lands where it stood, and a copy that failed — or that landed as a
	 *  "(copy)" sibling because the name was retaken meanwhile — puts the old file back.
	 *  The old file goes only once the new one stands in its place (2026-12-04: the
	 *  delete-first form lost the only remaining copy whenever the source had gone or
	 *  could not be read, and left a stray "(copy)" beside a destination it could not
	 *  delete). */
	private async replaceWithCopy(from: string, to: string, parent: string): Promise<void> {
		let aside: string | null = null;
		if (await fileProbe(to).catch(() => null) !== null) {
			aside = joinPath(parent, `.${basename(to)}.ggs-old-${Date.now()}`);
			// A rename refused here (the file is open elsewhere) leaves everything as it was.
			await renamePath(to, aside);
		}
		try {
			const [landed] = await copyInto([from], parent || '.');
			if (landed === undefined || !sameFile(landed, to)) {
				// Nothing of this copy stays behind — not under a "(copy)" name.
				if (landed !== undefined) await deletePath(landed, true).catch(() => undefined);
				throw new Error(tf('folderCompare.copy.landedAside', landed ?? basename(to)));
			}
		} catch (error) {
			if (aside !== null && !(await renamePath(aside, to).then(() => true, () => false))) {
				throw new Error(tf('folderCompare.copy.keptOld', String(error), aside));
			}
			throw error;
		}
		if (aside !== null) await deletePath(aside, true).catch(() => undefined);
	}

	private async syncAll(direction: 'lr' | 'rl'): Promise<void> {
		const targets = this.visibleEntries().filter((e) =>
			direction === 'lr' ? (e.status === 'leftOnly' || e.status === 'different') : (e.status === 'rightOnly' || e.status === 'different')
		);
		if (targets.length === 0) { notify('info', 'No files to sync in current view.'); return; }
		const label = direction === 'lr' ? 'Left → Right' : 'Right → Left';
		const ok = await confirmDialog(`Copy ${targets.length} file(s) ${label}?`, 'Sync');
		if (!ok) return;
		let copied = 0;
		const toast = targets.length > 1 ? progressToast(tf('compare.syncingProgress', 0, targets.length)) : null;
		await this.progress.track(async () => {
			try {
				for (let i = 0; i < targets.length; i++) {
					const entry = targets[i]!;
					const from = joinPath(direction === 'lr' ? this.left : this.right, entry.path);
					const to = joinPath(direction === 'lr' ? this.right : this.left, entry.path);
					try { await this.copyOneFile(from, to); copied++; } catch (err) { notify('error', `${entry.path}: ${String(err)}`); }
					toast?.update(((i + 1) / targets.length) * 100, tf('compare.syncingProgress', i + 1, targets.length));
				}
			} finally {
				toast?.done();
			}
		});
		this.onFilesChanged?.();
		notify('info', `Synced ${copied} / ${targets.length} file(s) ${label}.`);
		await this.refresh();
	}

	private async copyReport(): Promise<void> {
		const visible = this.visibleEntries();
		const lines = [
			'# Folder Comparison Report',
			'- Left: ' + this.left,
			'- Right: ' + this.right,
			'- Entries shown: ' + visible.length + ' / ' + this.entries.length,
			'',
			'| Status | Path | Size |',
			'| --- | --- | --- |',
			...visible.map((e) => '| ' + e.status + ' | ' + e.path + ' | ' + sizes(e) + ' |')
		];
		await writeText(lines.join('\n')).then(() => notify('info', 'Comparison report copied to clipboard.'), () => undefined);
	}

	private renderEntryRow(entry: DirDiffEntry): HTMLElement {
		const meta = STATUS_META[entry.status];
		const row = el('div', `row fc-row ${meta.cls}` + (entry.path === this.selected ? ' selected' : ''), [
			icon(meta.icon, 'fc-status'),
			el('span', 'label', [entry.path]),
			el('span', 'description', [sizes(entry)])
		]);
		row.title = `${entry.path} — ${meta.title}`;
		row.addEventListener('click', () => { this.selected = entry.path; this.render(); });
		row.addEventListener('contextmenu', (event) => {
			event.preventDefault();
			showContextMenu(event.clientX, event.clientY, this.entryMenu(entry));
		});
		return row;
	}

	private list(): HTMLElement {
		const list = el('div', 'fc-list');
		list.tabIndex = 0;
		list.addEventListener('keydown', (event) => {
			if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
			const visible = this.visibleEntries();
			if (visible.length === 0) return;
			event.preventDefault();
			const cur = visible.findIndex((e) => e.path === this.selected);
			const next = event.key === 'ArrowDown'
				? Math.min(visible.length - 1, cur + 1)
				: Math.max(0, cur <= 0 ? 0 : cur - 1);
			this.selected = visible[next]!.path;
			const fromTop = list.scrollTop;
			this.render();
			// The render rebuilt the body, and with it this list: the focus goes back to
			// the new one, or the next arrow lands on the document and moves nothing.
			const fresh = this.pane.querySelector<HTMLElement>('.fc-list');
			if (fresh) {
				fresh.scrollTop = fromTop;
				fresh.focus();
				fresh.querySelector('.fc-row.selected')?.scrollIntoView?.({ block: 'nearest' });
			}
		});
		if (this.loading) {
			list.appendChild(el('div', 'fc-empty', ['Comparing folders…']));
			return list;
		}
		const visible = this.visibleEntries();
		if (visible.length === 0) {
			// "All identical" is the hide-same view's own emptiness; a status pill or a
			// name filter that matches nothing says so.
			const identical = this.filter === '' && this.statusFilter === 'all' && this.hideSame && this.entries.length > 0;
			list.appendChild(el('div', 'fc-empty', [identical ? 'All files are identical' : 'No files']));
			return list;
		}
		const limit = Math.min(visible.length, this.renderLimit);
		const frag = document.createDocumentFragment();
		for (let i = 0; i < limit; i++) frag.appendChild(this.renderEntryRow(visible[i]!));
		list.appendChild(frag);
		if (visible.length > limit) {
			const remaining = visible.length - limit;
			const more = el('button', 'fc-more', [`Show more (${remaining.toLocaleString()} remaining)`]) as HTMLButtonElement;
			more.type = 'button';
			more.addEventListener('click', () => {
				const prev = this.renderLimit;
				this.renderLimit += FC_RENDER_PAGE;
				const nextLimit = Math.min(visible.length, this.renderLimit);
				const nextFrag = document.createDocumentFragment();
				for (let i = prev; i < nextLimit; i++) nextFrag.appendChild(this.renderEntryRow(visible[i]!));
				more.before(nextFrag);
				if (nextLimit >= visible.length) more.remove();
				else more.textContent = `Show more (${(visible.length - nextLimit).toLocaleString()} remaining)`;
			});
			list.appendChild(more);
		}
		return list;
	}

	private entryMenu(entry: DirDiffEntry): MenuEntry[] {
		const leftPath = joinPath(this.left, entry.path);
		const rightPath = joinPath(this.right, entry.path);
		const copy = async (from: string, to: string) => {
			try {
				await this.copyOneFile(from, to);
				this.onFilesChanged?.();
				await this.refresh();
			} catch (error) {
				notify('error', String(error));
			}
		};
		const remove = async (path: string) => {
			const confirmed = await confirmDialog(tf('folderCompare.delete.confirm', path), 'Delete');
			if (!confirmed) return;
			try {
				await deletePath(path, false);
				this.onFilesChanged?.();
				await this.refresh();
			} catch (error) {
				notify('error', String(error));
			}
		};
		const entries: MenuEntry[] = [];
		if (entry.status !== 'rightOnly') entries.push({ label: 'Copy Left → Right', disabled: entry.status === 'same', run: () => void copy(leftPath, rightPath) });
		if (entry.status !== 'leftOnly') entries.push({ label: 'Copy Right → Left', disabled: entry.status === 'same', run: () => void copy(rightPath, leftPath) });
		entries.push('separator');
		if (entry.status !== 'rightOnly') entries.push({ label: 'Delete Left File', run: () => void remove(leftPath) });
		if (entry.status !== 'leftOnly') entries.push({ label: 'Delete Right File', run: () => void remove(rightPath) });
		return entries;
	}

	/** The selected file's two versions, side by side (or inline when narrow). */
	private detail(): HTMLElement {
		const entry = this.entries.find((e) => e.path === this.selected)!;
		const meta = STATUS_META[entry.status];
		const detail = el('div', 'fc-detail');
		detail.appendChild(el('div', 'fc-detail-header', [
			icon(meta.icon),
			el('span', '', [entry.path]),
			el('span', 'description', [meta.title])
		]));
		if (entry.status === 'same') {
			detail.appendChild(el('div', 'fc-empty', ['The files are identical.']));
			return detail;
		}
		if (entry.status === 'leftOnly' || entry.status === 'rightOnly') {
			detail.appendChild(el('div', 'fc-empty', [`The file exists only in the ${entry.status === 'leftOnly' ? 'left' : 'right'} folder.`]));
			return detail;
		}
		// Both exist and differ: binaries open the hex comparison, text files the merge
		// view. A probe decides which before anything is read whole; the read races a
		// vanished file, which simply shows as empty.
		const probe = (path: string) => fileProbe(path).catch(() => null);
		const read = (path: string) => readFile(path).catch(() => ({ contents: '', binary: false, size: 0, encoding: 'utf8', eol: 'lf' }) as FileContents);
		// The load's token: any re-render (a filter keystroke, the hide-same toggle, a
		// refresh) wipes this detail element and bumps `detailLoad`, so a continuation that
		// finds itself stale stops before attaching to the detached element or claiming
		// `fileDiff` - the merge/hex view it would have built is never created, never leaked.
		const load = this.detailLoad;
		const stale = () => load !== this.detailLoad || this.selected !== entry.path;
		void (async () => {
			const [leftProbe, rightProbe] = await Promise.all([
				probe(joinPath(this.left, entry.path)),
				probe(joinPath(this.right, entry.path))
			]);
			if (stale()) return;
			if (leftProbe?.binary || rightProbe?.binary) {
				const { HexCompareView } = await loadHexCompare();
				if (stale()) return;
				const host = el('div', 'fc-file-diff');
				detail.appendChild(host);
				const view = new HexCompareView(joinPath(this.left, entry.path), joinPath(this.right, entry.path));
				this.fileDiff = { path: entry.path, left: '', right: '', hexCompare: view, host };
				host.appendChild(view.root);
				await view.load();
				if (stale()) return;
				view.scan();
				return;
			}
		const [left, right] = await Promise.all([
			read(joinPath(this.left, entry.path)),
			read(joinPath(this.right, entry.path))
		]);
		const [{ mountTextDiffView }, { readOnlyExtensions, attachOverviewRuler, chunkOverviewMarks }] = await Promise.all([
			loadDiffView(),
			loadTextEditor()
		]);
		// The hunks come from the backend's gix diff, both sides' texts riding along (a
		// folder compare needs no repository — the texts are the whole answer).
		const diff = await scmDiff({
			left: { revision: '*', path: joinPath(this.left, entry.path), text: left.contents ?? '' },
			right: { revision: '*', path: joinPath(this.right, entry.path), text: right.contents ?? '' }
		}).catch(() => ({ binary: true, hunks: [], additions: 0, deletions: 0 }));
		if (stale()) return;
		const host = el('div', 'cm-merge-view fc-file-diff');
		detail.appendChild(host);
		const merge = mountTextDiffView(host, {
			split: true,
			leftDoc: left.contents ?? '',
			rightDoc: right.contents ?? '',
			hunks: diff.hunks,
			collapse: true,
			aExtensions: readOnlyExtensions(),
			bExtensions: readOnlyExtensions()
		});
		// The scrollbar change map (VS Code's overview ruler): red at the left side's
		// deletions, green at the right side's insertions. The panes never edit here, so
		// one build serves the diff's life.
		attachOverviewRuler(merge.a!, () => chunkOverviewMarks(merge.ranges(), 'a', merge.a!.state.doc));
		attachOverviewRuler(merge.b!, () => chunkOverviewMarks(merge.ranges(), 'b', merge.b!.state.doc));
		this.fileDiff = { path: entry.path, left: left.contents ?? '', right: right.contents ?? '', merge, host };
		})();
		return detail;
	}
}

function sizes(entry: DirDiffEntry): string {
	const human = (size: number) => (size < 1024 ? `${size} B` : size < 1024 * 1024 ? `${(size / 1024).toFixed(1)} KB` : `${(size / 1024 / 1024).toFixed(1)} MB`);
	if (entry.status === 'leftOnly') return human(entry.leftSize);
	if (entry.status === 'rightOnly') return human(entry.rightSize);
	return entry.leftSize === entry.rightSize ? human(entry.leftSize) : `${human(entry.leftSize)} / ${human(entry.rightSize)}`;
}
