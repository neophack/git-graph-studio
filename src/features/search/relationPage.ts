// Full Editor Tab page for the Relation Graph — brings Module Analysis parity
// (workspace symbol search, 13 relation kind selector, Back/Forward, Graph/Outline
// toggle, floating zoombar, draggable nodes, interactive minimap, Mermaid & SVG export,
// neighborhood isolation, and a resizable right-hand Properties Inspector drawer) into
// an independent editor tab.

import { writeText } from '@tauri-apps/plugin-clipboard-manager';

import { workspaceSymbols, type WsSymbol } from '../../platform/ipc/search';
import type { RelationKind } from '../../platform/ipc/symbols';
import { t, tf } from '../../platform/i18n';
import { actionButton, el, icon, notify } from '../../platform/ui/index';

import { KIND_ICONS } from './contextView';
import type { DefinitionSubject } from './definitionView';
import {
	RELATION_KINDS,
	RelationGraphView,
	type RelationRoot,
	type RelationSelectedInfo
} from './relationGraph';

export class RelationPage {
	readonly graph: RelationGraphView;

	onOpen: ((path: string, line: number) => void) | null = null;
	onShowDefinition: ((subject: DefinitionSubject) => void) | null = null;
	onTitleChange: ((title: string) => void) | null = null;
	onStateChange: (() => void) | null = null;

	private readonly titleEl: HTMLElement;
	private readonly symbolInput: HTMLInputElement;
	private readonly symbolDropdown: HTMLElement;
	private readonly kindSelect: HTMLSelectElement;
	private readonly backBtn: HTMLButtonElement;
	private readonly forwardBtn: HTMLButtonElement;
	private readonly graphToggle: HTMLElement;
	private readonly listToggle: HTMLElement;
	private readonly inspectorSash: HTMLElement;
	private readonly inspector: HTMLElement;
	private readonly onDocPointerDown: (ev: PointerEvent) => void;

	private symbolSearchToken = 0;
	private symbolResults: WsSymbol[] = [];
	private selectedInfo: RelationSelectedInfo | null = null;
	private inspectorWidth = 360;

	constructor(container: HTMLElement, initialRoot?: RelationRoot | null, initialKind?: RelationKind) {
		container.classList.add('an-page', 'an-graph', 'rg-page');
		this.titleEl = el('span', 'an-title', [t('relations.tabEmptyTitle')]);

		this.symbolInput = el('input', 'an-sym-search') as HTMLInputElement;
		this.symbolInput.type = 'search';
		this.symbolInput.placeholder = t('relations.searchSymbol');
		this.symbolInput.setAttribute('aria-label', t('relations.searchSymbol'));
		this.symbolDropdown = el('div', 'an-sym-dropdown');
		this.symbolDropdown.hidden = true;
		const symbolWrap = el('div', 'an-sym-search-wrap', [
			icon('search'),
			this.symbolInput,
			this.symbolDropdown
		]);

		let symTimer: ReturnType<typeof setTimeout> | null = null;
		this.symbolInput.addEventListener('input', () => {
			if (symTimer !== null) clearTimeout(symTimer);
			const q = this.symbolInput.value.trim();
			if (!q) {
				this.symbolResults = [];
				this.symbolDropdown.hidden = true;
				return;
			}
			symTimer = setTimeout(() => {
				symTimer = null;
				void this.runSymbolSearch(q);
			}, 140);
		});
		this.symbolInput.addEventListener('focus', () => {
			if (this.symbolInput.value.trim() && this.symbolResults.length > 0) {
				this.symbolDropdown.hidden = false;
			}
		});
		this.symbolInput.addEventListener('keydown', (event) => {
			if (event.key === 'Escape') {
				this.symbolDropdown.hidden = true;
			} else if (event.key === 'Enter' && this.symbolResults.length > 0) {
				event.preventDefault();
				this.pickSymbol(this.symbolResults[0]!);
			}
		});
		this.onDocPointerDown = (event: PointerEvent) => {
			if (!symbolWrap.contains(event.target as Node)) this.symbolDropdown.hidden = true;
		};
		document.addEventListener('pointerdown', this.onDocPointerDown);

		this.kindSelect = el('select', 'an-sort rg-page-kind') as HTMLSelectElement;
		this.kindSelect.setAttribute('aria-label', t('relations.kind.pick'));
		for (const entry of RELATION_KINDS) {
			const opt = el('option', undefined, [t(entry.label)]) as HTMLOptionElement;
			opt.value = entry.kind;
			this.kindSelect.appendChild(opt);
		}
		this.kindSelect.addEventListener('change', () => {
			this.graph.setKind(this.kindSelect.value as RelationKind);
		});

		this.backBtn = actionButton('arrow-left', t('relations.back'), () => this.graph.goBack());
		this.forwardBtn = actionButton('arrow-right', t('relations.forward'), () => this.graph.goForward());

		this.graphToggle = el('button', 'an-toggle on', [t('analysis.modules.view.graph')]);
		this.listToggle = el('button', 'an-toggle', [t('relations.view.outline')]);
		this.graphToggle.addEventListener('click', () => {
			if (this.graph.getViewMode() === 'outline') this.graph.setViewMode('graphVertical');
		});
		this.listToggle.addEventListener('click', () => {
			this.graph.setViewMode('outline');
		});

		this.graph = new RelationGraphView({ tabMode: true });
		this.graph.onOpen = (path, line) => this.onOpen?.(path, line);
		this.graph.onShowDefinition = (subject) => this.onShowDefinition?.(subject);
		this.graph.onSelectNode = (info) => {
			this.selectedInfo = info;
			this.renderInspector();
		};
		this.graph.onRootChange = (root) => {
			if (root) this.onTitleChange?.(tf('relations.tabTitle', root.name));
			else this.onTitleChange?.(t('relations.tabEmptyTitle'));
			this.onStateChange?.();
		};
		this.graph.onStateChange = () => {
			this.syncHeader();
			this.onStateChange?.();
		};

		this.inspectorSash = el('div', 'an-insp-sash');
		this.inspectorSash.hidden = true;
		this.wireInspectorSash();
		this.inspector = el('aside', 'an-inspector');
		this.inspector.hidden = true;
		this.inspector.style.width = `${this.inspectorWidth}px`;

		const workspace = el('div', 'an-mod-workspace rg-page-workspace', [
			this.graph.element,
			this.inspectorSash,
			this.inspector
		]);

		const header = el('div', 'an-header', [
			icon('graph'),
			this.titleEl,
			symbolWrap,
			this.kindSelect,
			el('div', 'rg-page-nav', [this.backBtn, this.forwardBtn]),
			el('div', 'an-toggles', [this.graphToggle, this.listToggle]),
			el('div', 'actions', [
				actionButton('copy', t('relations.copyMermaid'), () => this.copyMermaid()),
				actionButton('export', t('relations.exportSvg'), () => this.copySvg()),
				actionButton('refresh', t('analysis.page.rerun'), () => this.graph.refresh())
			])
		]);

		container.append(header, workspace);

		if (initialKind) this.graph.applyRelationKind(initialKind);
		if (initialRoot) this.graph.setRoot(initialRoot);
		this.syncHeader();
	}

	setRoot(root: RelationRoot | null, kind?: RelationKind): void {
		if (kind) this.graph.applyRelationKind(kind);
		this.graph.setRoot(root);
		this.syncHeader();
	}

	dispose(): void {
		document.removeEventListener('pointerdown', this.onDocPointerDown);
		this.graph.dispose();
	}

	private wireInspectorSash(): void {
		let startX = 0;
		let startW = this.inspectorWidth;
		const onMove = (event: PointerEvent) => {
			const maxW = Math.max(640, Math.floor(window.innerWidth * 0.72));
			const next = Math.max(260, Math.min(maxW, startW + (startX - event.clientX)));
			this.inspectorWidth = next;
			this.inspector.style.width = `${next}px`;
		};
		const onUp = () => {
			this.inspectorSash.classList.remove('active');
			window.removeEventListener('pointermove', onMove);
			window.removeEventListener('pointerup', onUp);
			window.removeEventListener('pointercancel', onUp);
		};
		this.inspectorSash.addEventListener('pointerdown', (event) => {
			if (event.button !== 0) return;
			event.preventDefault();
			startX = event.clientX;
			startW = this.inspector.offsetWidth || this.inspectorWidth;
			this.inspectorSash.classList.add('active');
			window.addEventListener('pointermove', onMove);
			window.addEventListener('pointerup', onUp);
			window.addEventListener('pointercancel', onUp);
		});
	}

	private syncHeader(): void {
		const root = this.graph.getRoot();
		const stats = this.graph.getStats();
		const depthPart = stats.depth > 1 ? ` · D${stats.depth}` : '';
		const cyclePart = stats.cyclesDetected > 0 ? ` · ↻${stats.cyclesDetected}` : '';
		this.titleEl.textContent = root
			? `${root.name} (${stats.nodes} · ${stats.edges}${depthPart}${cyclePart})`
			: t('relations.tabEmptyTitle');
		this.titleEl.title = root ? `${root.name} (${root.kind})\n${root.path}:${root.line + 1}` : '';

		const activeKind = stats.kind === 'refsTo' ? 'referencedByFunctions' : stats.kind;
		if (this.kindSelect.value !== activeKind) this.kindSelect.value = activeKind;

		this.backBtn.disabled = !this.graph.canGoBack();
		this.forwardBtn.disabled = !this.graph.canGoForward();

		const isOutline = this.graph.getViewMode() === 'outline';
		this.graphToggle.classList.toggle('on', !isOutline);
		this.listToggle.classList.toggle('on', isOutline);

		if (this.selectedInfo) {
			this.selectedInfo = this.graph.getNodeInfo(this.selectedInfo.key);
			this.renderInspector();
		}
	}

	private async runSymbolSearch(query: string): Promise<void> {
		const token = ++this.symbolSearchToken;
		const rows = await workspaceSymbols(query, 60).catch(() => null);
		if (token !== this.symbolSearchToken) return;
		this.symbolResults = rows ?? [];
		this.renderSymbolDropdown();
	}

	private renderSymbolDropdown(): void {
		this.symbolDropdown.textContent = '';
		if (this.symbolResults.length === 0) {
			this.symbolDropdown.append(el('div', 'an-sym-empty', [t('analysis.modules.symbolSearchEmpty')]));
			this.symbolDropdown.hidden = false;
			return;
		}
		for (const sym of this.symbolResults.slice(0, 40)) {
			const fullName = sym.container ? `${sym.container}.${sym.name}` : sym.name;
			const item = el('div', 'an-sym-item', [
				icon(KIND_ICONS[sym.kind] ?? 'symbol-method'),
				el('div', 'an-sym-item-main', [
					el('span', 'an-sym-item-name', [fullName]),
					el('span', 'an-sym-item-path', [`${sym.path}:${sym.line + 1}`])
				]),
				el('span', 'an-sym-item-mod', [sym.kind])
			]);
			item.title = `${fullName} (${sym.kind})\n${sym.path}:${sym.line + 1}`;
			item.addEventListener('click', () => this.pickSymbol(sym));
			this.symbolDropdown.append(item);
		}
		this.symbolDropdown.hidden = false;
	}

	private pickSymbol(sym: WsSymbol): void {
		this.symbolDropdown.hidden = true;
		this.symbolInput.value = sym.name;
		this.graph.setRoot({ kind: sym.kind, name: sym.name, path: sym.path, line: sym.line });
	}

	private copyMermaid(): void {
		const mmd = this.graph.exportMermaid();
		if (!mmd) return;
		void writeText(mmd).then(() => notify('info', t('relations.copyMermaid')), () => {});
	}

	private copySvg(): void {
		const svg = this.graph.exportSvg();
		if (!svg) return;
		void writeText(svg).then(() => notify('info', t('relations.exportSvg')), () => {});
	}

	private renderInspectorSection(title: string, children: HTMLElement[], defaultOpen = true): HTMLElement {
		const sec = el('div', `an-insp-group${defaultOpen ? '' : ' collapsed'}`);
		const chevron = icon(defaultOpen ? 'chevron-down' : 'chevron-right');
		const head = el('button', 'an-insp-sec', [chevron, el('span', undefined, [title])]);
		const content = el('div', 'an-insp-group-body', children);
		head.addEventListener('click', () => {
			const collapsed = sec.classList.toggle('collapsed');
			chevron.className = `codicon codicon-${collapsed ? 'chevron-right' : 'chevron-down'}`;
		});
		sec.append(head, content);
		return sec;
	}

	private renderPropRow(label: string, value: string): HTMLElement {
		const row = el('div', 'an-prop-row', [
			el('span', 'an-prop-key', [label]),
			el('span', 'an-prop-val', [value])
		]);
		row.title = `${label}: ${value}`;
		return row;
	}

	private renderInspector(): void {
		this.inspector.textContent = '';
		const info = this.selectedInfo;
		if (!info) {
			this.inspector.hidden = true;
			this.inspectorSash.hidden = true;
			return;
		}
		this.inspector.hidden = false;
		this.inspectorSash.hidden = false;

		const fullName = info.container ? `${info.container}.${info.name}` : info.name;
		const head = el('div', 'an-insp-head', [
			icon(KIND_ICONS[info.kind] ?? 'symbol-misc'),
			el('span', 'an-insp-title', [fullName]),
			actionButton('copy', t('analysis.modules.copyPath'), () => {
				void writeText(`${info.path}:${info.line + 1}`).then(() => {}, () => {});
			}),
			actionButton('close', t('analysis.modules.inspector.close'), () => this.graph.clearSelection())
		]);
		head.title = `${fullName} (${info.kind})\n${info.path}:${info.line + 1}`;

		const actions = el('div', 'an-insp-actions');
		if (!info.isRoot) {
			const reRootBtn = el('button', 'button', [icon('graph'), t('relations.inspector.reRoot')]);
			reRootBtn.addEventListener('click', () => {
				this.graph.setRoot({ kind: info.kind, name: info.name, path: info.path, line: info.line });
			});
			actions.append(reRootBtn);
		}
		const previewBtn = el('button', 'button secondary', [icon('go-to-file'), t('relations.inspector.previewDef')]);
		previewBtn.addEventListener('click', () => {
			if (this.onShowDefinition) {
				this.onShowDefinition({ kind: info.kind, name: info.name, path: info.path, line: info.line });
			} else {
				this.onOpen?.(info.path, info.line + 1);
			}
		});
		const openBtn = el('button', 'button secondary', [icon('file-code'), t('relations.inspector.openSource')]);
		openBtn.addEventListener('click', () => this.onOpen?.(info.path, info.line + 1));
		actions.append(previewBtn, openBtn);

		if (info.hasChildren) {
			const expBtn = el('button', 'button secondary', [
				icon(info.expanded ? 'collapse-all' : 'expand-all'),
				info.expanded ? t('relations.collapse') : t('relations.expand')
			]);
			expBtn.addEventListener('click', () => void this.graph.toggleExpandNode(info.key));
			actions.append(expBtn);
		}

		const isIsolated = this.graph.getIsolatedKey() === info.key;
		const isoBtn = el('button', `button secondary${isIsolated ? ' active' : ''}`, [
			icon('filter'),
			isIsolated ? t('relations.clearFocus') : t('relations.isolate')
		]);
		isoBtn.addEventListener('click', () => this.graph.isolateNode(info.key));
		const centerBtn = actionButton('target', t('analysis.modules.centerNode'), () => this.graph.focusNode(info.key));
		actions.append(isoBtn, centerBtn);

		const props: HTMLElement[] = [
			this.renderPropRow(t('analysis.modules.inspector.kind'), info.kind),
			this.renderPropRow(t('relations.outline.file'), `${info.path}:${info.line + 1}`)
		];
		if (info.edgeCount > 1) {
			props.push(this.renderPropRow(t('relations.outline.count'), String(info.edgeCount)));
		}
		if (info.access) {
			props.push(this.renderPropRow('Access', info.access));
		}
		if (info.metrics) {
			if (info.metrics.effectiveLines > 0) props.push(this.renderPropRow('Effective Lines (.ggs_sym)', `${info.metrics.effectiveLines} L`));
			if (info.metrics.controlFlow > 0) props.push(this.renderPropRow('Control Flow (.ggs_sym)', `${info.metrics.controlFlow} br`));
			if (info.metrics.paramCount > 0) props.push(this.renderPropRow('Params (.ggs_sym)', String(info.metrics.paramCount)));
		}

		const body = el('div', 'an-insp-body', [
			actions,
			this.renderInspectorSection(t('relations.inspector.title'), [
				el('div', 'an-prop-grid', props)
			])
		]);

		if (info.edgeLines.length > 0 && !info.isRoot) {
			const siteRows = info.edgeLines.map((line, idx) => {
				const row = el('div', 'an-row an-insp-row', [
					icon('references'),
					el('div', 'an-insp-stack', [
						el('span', 'label', [`#${idx + 1} · ${info.edgePath}:${line + 1}`])
					])
				]);
				row.title = `${info.edgePath}:${line + 1}`;
				row.addEventListener('click', () => {
					if (this.onShowDefinition) {
						this.onShowDefinition({ kind: info.kind, name: info.name, path: info.edgePath, line });
					} else {
						this.onOpen?.(info.edgePath, line + 1);
					}
				});
				row.addEventListener('dblclick', () => this.onOpen?.(info.edgePath, line + 1));
				return row;
			});
			body.append(this.renderInspectorSection(
				tf('relations.inspector.references', info.edgeLines.length),
				siteRows
			));
		}

		const renderPeerList = (title: string, peers: RelationSelectedInfo['incoming'], dir: 'in' | 'out') => {
			if (peers.length === 0) return;
			const rows = peers.map((peer) => {
				const peerName = peer.container ? `${peer.container}.${peer.name}` : peer.name;
				const row = el('div', `an-row an-insp-row an-dir-${dir}`, [
					icon(dir === 'out' ? 'arrow-right' : 'arrow-left'),
					el('div', 'an-insp-stack', [
						el('span', 'label', [peerName]),
						el('span', 'description', [`${peer.path}:${peer.line + 1}`])
					]),
					...(peer.count > 1 ? [el('span', 'an-weight-pill', [`×${peer.count}`])] : [])
				]);
				row.title = `${peerName} (${peer.kind})\n${peer.path}:${peer.line + 1}`;
				row.addEventListener('click', () => this.graph.focusNode(peer.key));
				return row;
			});
			body.append(this.renderInspectorSection(title, rows));
		};

		renderPeerList(tf('analysis.modules.inspector.usedBy', info.incoming.length), info.incoming, 'in');
		renderPeerList(tf('analysis.modules.inspector.dependsOn', info.outgoing.length), info.outgoing, 'out');

		this.inspector.append(head, body);
	}
}
