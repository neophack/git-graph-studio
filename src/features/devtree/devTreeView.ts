// The device tree a `.dts` / `.dtsi` / `.dtb` opens in: the backend parsed the file
// once (`devtree_open` — the magic picked blob or source, both answering the same node
// tree), this view browses it — collapsible nodes, each property with its strings,
// cells, bytes or phandle references spelled out, the memory reservations on top, and
// a search box that keeps only the matching nodes (their ancestors included, expanded
// on the path to them). A quick filter keeps the nodes carrying a `compatible`, or the
// ones whose `status` reads `okay` or `disabled`; Expand All / Collapse All fold the
// whole tree one way; every node's path and every property copies; the parsed document
// exports as JSON. "Text" swaps the tab to the file's plain text form, editable (the
// caller owns the editor swap — the same one-button journey a CAN trace takes; a `.dtb`
// has no text form and shows no button).

import { type DevTreeOpenResult, type DevTreeNode, devtreeOpen } from '../../platform/ipc/devtree';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { basename, el, icon, notify } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';

/** Nodes a subtree renders before the expansion stops and a cap names itself. */
const MAX_RENDERED = 20000;

type QuickFilter = 'all' | 'compatible' | 'okay' | 'disabled';

/** The quick filters, the `all` one first, with their keys in the language tables. */
const QUICK_FILTERS: QuickFilter[] = ['all', 'compatible', 'okay', 'disabled'];

export interface DevTreeViewOptions {
	/** "Text" swaps this tab to the file's plain text form, editable (the caller owns
	 *  the editor swap). */
	onEditText?: () => void;
}

export class DevTreeView {
	readonly root: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly search: HTMLInputElement;
	private readonly filterBar: HTMLElement;
	private readonly treeHost: HTMLElement;
	private readonly reserveLine: HTMLElement;
	private doc: DevTreeOpenResult | null = null;
	private failed = false;
	private quickFilter: QuickFilter = 'all';
	private forceExpand: boolean | null = null;
	private timer: number | null = null;
	private disposed = false;

	constructor(private path: string, options: DevTreeViewOptions = {}) {
		const pathChip = el('span', 'can-path', [this.path]);
		pathChip.title = this.path;
		this.liveText = el('span', 'can-live-text', [t('dt.live.opening')]);
		const live = el('span', 'can-live can-live-parsing', [el('span', 'can-live-dot'), this.liveText]);
		this.search = el('input', 'dbc-search') as HTMLInputElement;
		this.search.type = 'text';
		this.search.placeholder = t('dt.search');
		this.search.setAttribute('aria-label', t('dt.search'));
		this.search.addEventListener('input', () => {
			this.forceExpand = null;
			this.renderTree();
		});

		const expandAllBtn = el('button', 'button secondary', [icon('expand-all')]) as HTMLButtonElement;
		expandAllBtn.type = 'button';
		expandAllBtn.title = t('dt.expandAll');
		expandAllBtn.setAttribute('aria-label', t('dt.expandAll'));
		expandAllBtn.classList.add('dt-expand-all');
		expandAllBtn.addEventListener('click', () => {
			this.forceExpand = true;
			this.renderTree();
		});

		const collapseAllBtn = el('button', 'button secondary', [icon('collapse-all')]) as HTMLButtonElement;
		collapseAllBtn.type = 'button';
		collapseAllBtn.title = t('dt.collapseAll');
		collapseAllBtn.setAttribute('aria-label', t('dt.collapseAll'));
		collapseAllBtn.classList.add('dt-collapse-all');
		collapseAllBtn.addEventListener('click', () => {
			this.forceExpand = false;
			this.renderTree();
		});

		const exportBtn = el('button', 'button secondary', [icon('export'), ` ${t('dt.exportJson')}`]) as HTMLButtonElement;
		exportBtn.type = 'button';
		exportBtn.title = t('dt.exportJson.title');
		exportBtn.classList.add('dt-export');
		exportBtn.addEventListener('click', () => {
			if (!this.doc) return;
			void writeText(JSON.stringify(this.doc, null, 2)).then(
				() => notify('info', t('dt.jsonCopied')),
				() => undefined
			);
		});

		const toolbar = el('div', 'hex-toolbar can-toolbar', [
			pathChip,
			live,
			this.search,
			expandAllBtn,
			collapseAllBtn,
			exportBtn
		]);
		if (options.onEditText) {
			const textButton = el('button', 'button secondary can-text', [icon('edit'), ` ${t('dt.text')}`]) as HTMLButtonElement;
			textButton.title = t('dt.text.title');
			textButton.addEventListener('click', () => options.onEditText?.());
			toolbar.appendChild(textButton);
		}

		this.filterBar = el('div', 'hex-toolbar dt-filter-bar');
		this.filterBar.style.gap = '6px';
		this.filterBar.style.padding = '4px 10px';
		this.filterBar.style.borderBottom = '1px solid var(--vscode-panel-border)';
		this.renderFilterBar();

		this.reserveLine = el('div', 'dt-reserve');
		this.reserveLine.hidden = true;
		this.treeHost = el('div', 'dt-tree');
		const scroller = el('div', 'dt-scroll', [this.reserveLine, this.treeHost]);
		this.root = el('div', 'can-view dt-view', [toolbar, this.filterBar, scroller]);
		void this.load();
	}

	private renderFilterBar(): void {
		this.filterBar.replaceChildren(...QUICK_FILTERS.map((key) => {
			const btn = el('button', 'button secondary' + (this.quickFilter === key ? ' active' : ''), [t(`dt.filter.${key}`)]) as HTMLButtonElement;
			btn.type = 'button';
			btn.dataset.filter = key;
			btn.addEventListener('click', () => {
				this.quickFilter = key;
				this.forceExpand = key === 'all' ? null : true;
				this.renderFilterBar();
				this.renderTree();
			});
			return btn;
		}));
	}

	private async load(): Promise<void> {
		let doc: DevTreeOpenResult;
		try {
			doc = await devtreeOpen(this.path);
		} catch (error) {
			this.fail(tf('dt.openFailed', basename(this.path), String(error)));
			return;
		}
		if (this.disposed) return; // no backend handle to release; the command keeps no state
		this.doc = doc;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(tf('dt.live.done', doc.format.toUpperCase(), doc.nodes.toLocaleString(), doc.properties.toLocaleString()));
		if (doc.memReserve.length > 0) {
			this.reserveLine.hidden = false;
			this.reserveLine.replaceChildren(
				el('span', 'dt-reserve-label', [t('dt.memreserve')]),
				...doc.memReserve.map((r) =>
					el('span', 'dt-reserve-pair', [`0x${r.address.toString(16)} +0x${r.size.toString(16)}`])
				)
			);
		}
		this.renderTree();
	}

	private setLive(text: string): void {
		this.liveText.textContent = text;
	}

	private fail(text: string): void {
		this.failed = true;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(t('dt.live.failed'));
		this.treeHost.replaceChildren(el('div', 'can-error dbc-banner', [text]));
	}

	private nodeMatchesQuickFilter(node: DevTreeNode): boolean {
		if (this.quickFilter === 'all') return true;
		if (this.quickFilter === 'compatible') {
			return node.properties.some((p) => p.name === 'compatible');
		}
		const statusProp = node.properties.find((p) => p.name === 'status');
		const statusText = statusProp?.values.map((v) => v.text).join(' ').toLowerCase() ?? '';
		if (this.quickFilter === 'okay') return statusText === 'okay' || statusText === 'ok';
		return statusText === 'disabled';
	}

	/** The whole tree, re-rendered on open, on every search keystroke, on a quick
	 *  filter's pick and on Expand / Collapse All — a device tree is small, and the
	 *  filters prune it before the DOM is built. */
	private renderTree(): void {
		if (!this.doc || this.failed) return;
		const query = this.search.value.trim().toLowerCase();
		const rootEl = this.renderNode(this.doc.root, '', query, true, { rendered: 0 });
		this.treeHost.replaceChildren(rootEl ?? el('div', 'dbc-capped', [t('dt.noMatch')]));
	}

	/** One node's row and its children — matching nodes stay, non-matching subtrees
	 *  drop (a node with no properties and no matching descendants goes). The search
	 *  and the quick filter each keep a node on their own terms, but either way the
	 *  ancestors of a kept node stay; `parentPath` is the `/`-joined path above it. */
	private renderNode(node: DevTreeNode, parentPath: string, query: string, isRoot: boolean, budget: { rendered: number }): HTMLElement | null {
		const fullPath = isRoot ? '/' : (parentPath === '/' ? `/${node.name}` : `${parentPath}/${node.name}`);
		const childMatches: HTMLElement[] = [];
		for (const child of node.children) {
			if (budget.rendered > MAX_RENDERED) break;
			const childEl = this.renderNode(child, fullPath, query, false, budget);
			if (childEl) childMatches.push(childEl);
		}
		const keptProps = query === '' ? node.properties : node.properties.filter((p) => this.propMatches(p, query));
		const queryMatch =
			query === '' ||
			node.name.toLowerCase().includes(query) ||
			fullPath.toLowerCase().includes(query) ||
			(node.label ?? '').toLowerCase().includes(query) ||
			(node.unitAddress ?? '').toLowerCase().includes(query) ||
			keptProps.length > 0;
		const filterMatch = this.nodeMatchesQuickFilter(node);
		const selfMatch = (queryMatch && filterMatch) || childMatches.length > 0;
		if (!selfMatch) return null;

		const wrap = el('div', 'dt-node');
		const titleBits: (string | HTMLElement)[] = [];
		if (node.label) titleBits.push(el('span', 'dt-label', [`${node.label}: `]));
		titleBits.push(el('span', 'dt-name', [isRoot ? `/${node.name === '/' ? '' : node.name}` : node.name]));

		// The compatible value rides the title line, and the node's full path copies.
		const compat = node.properties.find((p) => p.name === 'compatible')?.values[0]?.text;
		if (compat) {
			const badge = el('span', 'description', [`  [${compat}]`]);
			badge.style.opacity = '0.75';
			titleBits.push(badge);
		}
		const copyPathBtn = el('button', 'action-btn dt-copy-path', [icon('copy')]) as HTMLButtonElement;
		copyPathBtn.type = 'button';
		copyPathBtn.title = tf('dt.copyPath', fullPath);
		copyPathBtn.setAttribute('aria-label', copyPathBtn.title);
		copyPathBtn.style.marginLeft = '6px';
		copyPathBtn.addEventListener('click', (e) => {
			e.stopPropagation();
			void writeText(fullPath).then(() => notify('info', tf('dt.copied', fullPath)), () => undefined);
		});
		titleBits.push(copyPathBtn);

		const row = el('div', 'dt-node-row', titleBits);
		row.title = fullPath;

		const shouldExpand = this.forceExpand !== null
			? this.forceExpand
			: (isRoot || query !== '' || this.quickFilter !== 'all');

		if (node.children.length > 0) {
			const toggle = el('button', 'button secondary dt-toggle', [icon(shouldExpand ? 'chevron-down' : 'chevron-right')]) as HTMLButtonElement;
			toggle.type = 'button';
			toggle.title = t('dt.toggle');
			toggle.setAttribute('aria-expanded', String(shouldExpand));
			const childrenEl = el('div', 'dt-children', childMatches);
			childrenEl.hidden = !shouldExpand;
			toggle.addEventListener('click', () => {
				const open = childrenEl.hidden;
				childrenEl.hidden = !open;
				toggle.setAttribute('aria-expanded', String(open));
				toggle.replaceChildren(icon(open ? 'chevron-down' : 'chevron-right'));
			});
			row.prepend(toggle);
			wrap.append(row, childrenEl);
		} else {
			row.prepend(el('span', 'dt-toggle-spacer'));
			wrap.appendChild(row);
		}
		if (keptProps.length > 0 || (query !== '' && node.properties.length > 0)) {
			const props = el('div', 'dt-props');
			for (const p of keptProps) {
				const valueText = p.values.map((v) => (v.kind === 'str' ? `"${v.text}"` : v.text)).join(' ');
				const prop = el('div', 'dt-prop', [
					el('span', 'dt-prop-name', [p.name]),
					el('span', 'dt-prop-value', [valueText === '' ? ';' : `= ${valueText};`])
				]);
				prop.style.cursor = 'pointer';
				// The tooltip carries the whole value however long, as it did before the
				// copy moved onto the row.
				prop.title = tf('dt.copyProp', valueText === '' ? p.name : `${p.name} = ${valueText};`);
				prop.addEventListener('click', () => {
					const text = valueText === '' ? `${p.name};` : `${p.name} = ${valueText};`;
					void writeText(text).then(() => notify('info', tf('dt.copied', p.name)), () => undefined);
				});
				props.appendChild(prop);
			}
			wrap.appendChild(props);
		}
		budget.rendered += 1 + childMatches.length;
		return wrap;
	}

	private propMatches(p: { name: string; values: { text: string }[] }, query: string): boolean {
		return p.name.toLowerCase().includes(query) || p.values.some((v) => v.text.toLowerCase().includes(query));
	}

	dispose(): void {
		this.disposed = true;
		if (this.timer !== null) clearTimeout(this.timer);
		this.root.remove();
	}
}
