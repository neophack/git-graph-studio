// The device tree a `.dts` / `.dtsi` / `.dtb` opens in: full-featured browser with
// search auto-expansion, Expand/Collapse All, quick status/compatible filters, full
// node path breadcrumbs with click-to-copy, property copy, and JSON export.

import { type DevTreeOpenResult, type DevTreeNode, devtreeOpen } from '../../platform/ipc/devtree';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { basename, el, icon, notify } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';

/** Nodes a subtree renders before the expansion stops and a cap names itself. */
const MAX_RENDERED = 20000;

type QuickFilter = 'all' | 'compatible' | 'okay' | 'disabled';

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
		expandAllBtn.title = 'Expand all nodes';
		expandAllBtn.addEventListener('click', () => {
			this.forceExpand = true;
			this.renderTree();
		});

		const collapseAllBtn = el('button', 'button secondary', [icon('collapse-all')]) as HTMLButtonElement;
		collapseAllBtn.type = 'button';
		collapseAllBtn.title = 'Collapse all nodes';
		collapseAllBtn.addEventListener('click', () => {
			this.forceExpand = false;
			this.renderTree();
		});

		const exportBtn = el('button', 'button secondary', [icon('export'), ' JSON']) as HTMLButtonElement;
		exportBtn.type = 'button';
		exportBtn.title = 'Copy parsed Device Tree as JSON';
		exportBtn.addEventListener('click', () => {
			if (!this.doc) return;
			void writeText(JSON.stringify(this.doc, null, 2)).then(
				() => notify('info', 'Device Tree JSON copied to clipboard.'),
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

		this.filterBar = el('div', 'hex-toolbar');
		this.filterBar.style.cssText = 'gap:6px;padding:4px 10px;border-bottom:1px solid var(--vscode-panel-border);';
		this.renderFilterBar();

		this.reserveLine = el('div', 'dt-reserve');
		this.reserveLine.hidden = true;
		this.treeHost = el('div', 'dt-tree');
		const scroller = el('div', 'dt-scroll', [this.reserveLine, this.treeHost]);
		this.root = el('div', 'can-view dt-view', [toolbar, this.filterBar, scroller]);
		void this.load();
	}

	private renderFilterBar(): void {
		const items: [QuickFilter, string][] = [
			['all', 'All Nodes'],
			['compatible', 'Has compatible'],
			['okay', 'status = "okay"'],
			['disabled', 'status = "disabled"']
		];
		this.filterBar.replaceChildren(...items.map(([key, label]) => {
			const btn = el('button', 'button secondary' + (this.quickFilter === key ? ' active' : ''), [label]) as HTMLButtonElement;
			btn.type = 'button';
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
		if (this.disposed) return;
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

	/** The whole tree, re-rendered on open, search, filter, or expand/collapse all. */
	private renderTree(): void {
		const doc = this.doc;
		if (!doc || this.failed) return;
		const query = this.search.value.trim().toLowerCase();
		const rootEl = this.renderNode(doc.root, '', query, true, { rendered: 0 });
		this.treeHost.replaceChildren(rootEl ?? el('div', 'dbc-capped', [t('dt.noMatch')]));
	}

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

		const compat = node.properties.find((p) => p.name === 'compatible')?.values[0]?.text;
		if (compat) {
			const badge = el('span', 'description', [`  [${compat}]`]);
			badge.style.opacity = '0.75';
			titleBits.push(badge);
		}
		const copyPathBtn = el('button', 'action-btn', [icon('copy')]) as HTMLButtonElement;
		copyPathBtn.type = 'button';
		copyPathBtn.title = `Copy path: ${fullPath}`;
		copyPathBtn.style.marginLeft = '6px';
		copyPathBtn.addEventListener('click', (e) => {
			e.stopPropagation();
			void writeText(fullPath).then(() => notify('info', `Copied ${fullPath}`), () => undefined);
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
				prop.title = valueText ? `Click to copy: ${p.name} = ${valueText}` : `Click to copy: ${p.name}`;
				prop.addEventListener('click', () => {
					const text = valueText ? `${p.name} = ${valueText};` : `${p.name};`;
					void writeText(text).then(() => notify('info', `Copied ${p.name}`), () => undefined);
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
