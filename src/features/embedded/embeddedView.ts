// Unified interactive inspector for Module 25 (Embedded Formats):
// - Linker Map (.map): multi-column regions with usage bars, sections, objects/libs, symbols, discarded, + Diff UI.
// - Firmware Image (.hex/.srec/.mot/.uf2): metadata, contiguous segments, CRC32 & hex preview, + Cross-Format Diff UI.
// - CMSIS-SVD (.svd): peripheral/register tree, bitfields, and bidirectional hex/bitfield encoder-decoder.
// - Kconfig (.config/defconfig/Kconfig): state badges, section filter, depends/selects, + Semantic Diff UI.
// - U-Boot FIT (.itb/.its): images, load/entry addresses, hashes/signatures, configurations.
// - ASAM MDF (.mf4/.mdf): channel groups, min/max/avg stats, inline SVG sparklines.
// - ASAM ASAP2 (.a2l): measurements, characteristics, axis_pts, compu_methods.
// - Packet Capture (.pcap/.pcapng): protocol filter chips, packet table, and Hex+ASCII packet detail inspector.

import './embedded.css';
import { open } from '@tauri-apps/plugin-dialog';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import {
	type A2lDocument,
	type EmbeddedOpenResult,
	type FirmwareDiff,
	type FirmwareDocument,
	type FitDocument,
	type KconfigDiff,
	type KconfigDocument,
	type MapDiff,
	type MapDocument,
	type MdfDocument,
	type PcapDocument,
	type SvdDocument,
	type SvdRegister,
	embeddedFirmwareDiff,
	embeddedKconfigDiff,
	embeddedMapDiff,
	embeddedOpen,
} from '../../platform/ipc/embedded';
import { basename, el, icon, notify } from '../../platform/ui/index';

export interface EmbeddedViewOptions {
	/** When present, shows a "Text" button to swap back to the raw text editor. */
	onEditText?: () => void;
}

type KpiTone = 'default' | 'blue' | 'amber' | 'green' | 'red' | 'purple';
type KpiItem = [label: string, val: string, tone?: KpiTone];

type EmbeddedDiffState =
	| { kind: 'map'; targetPath: string; diff: MapDiff }
	| { kind: 'firmware'; targetPath: string; diff: FirmwareDiff }
	| { kind: 'kconfig'; targetPath: string; diff: KconfigDiff };

const MAX_ROWS = 400;

function fmtBytes(n: number): string {
	if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
	if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
	return `${n} B`;
}

function fmtSignedBytes(n: number): string {
	if (n === 0) return '0 B';
	const sign = n > 0 ? '+' : '−';
	return `${sign}${fmtBytes(Math.abs(n))}`;
}

function fmtHex(n?: number, width = 8): string {
	if (n === undefined || n === null) return '—';
	return `0x${n.toString(16).toUpperCase().padStart(width, '0')}`;
}

function fmtBinary(val: bigint, bits: number): string {
	const width = Math.max(8, Math.min(64, bits || 32));
	const mask = (1n << BigInt(width)) - 1n;
	const raw = (val & mask).toString(2).padStart(width, '0');
	return raw.replace(/(.{4})(?=.)/g, '$1 ');
}

function csvCell(v: string): string {
	if (v.includes(',') || v.includes('"') || v.includes('\n') || v.includes('\r')) {
		return `"${v.replace(/"/g, '""')}"`;
	}
	return v;
}

function toCsv(headers: string[], rows: string[][]): string {
	return [headers.map(csvCell).join(','), ...rows.map((r) => r.map(csvCell).join(','))].join('\n');
}

function formatHexAsciiDump(previewHex: string): string {
	const tokens = previewHex.trim().split(/\s+/).filter(Boolean);
	if (tokens.length === 0) return '(no payload bytes captured)';
	const lines: string[] = [];
	for (let i = 0; i < tokens.length; i += 16) {
		const slice = tokens.slice(i, i + 16);
		const offset = i.toString(16).toUpperCase().padStart(4, '0');
		const hexLeft = slice.slice(0, 8).join(' ').padEnd(23, ' ');
		const hexRight = slice.slice(8, 16).join(' ').padEnd(23, ' ');
		const ascii = slice
			.map((tok) => {
				const b = parseInt(tok, 16);
				return Number.isFinite(b) && b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : '.';
			})
			.join('');
		lines.push(`${offset}  ${hexLeft}  ${hexRight}  |${ascii}|`);
	}
	return lines.join('\n');
}

export class EmbeddedView {
	readonly root: HTMLElement;
	private readonly kindPill: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly search: HTMLInputElement;
	private readonly compareBtn: HTMLButtonElement;
	private readonly exportBtn: HTMLButtonElement;
	private readonly body: HTMLElement;
	private result: EmbeddedOpenResult | null = null;
	private diffState: EmbeddedDiffState | null = null;
	private diffTab = 0;
	private activeTab = 0;
	private selectedPeripheral = 0;
	private selectedRegister = 0;
	private svdDecodeInput = '0x0';
	private pcapProtocolFilter: string | null = null;
	private selectedPacketIndex: number | null = null;
	private lastCsvHeaders: string[] = [];
	private lastCsvRows: string[][] = [];
	private disposed = false;

	constructor(private readonly path: string, options: EmbeddedViewOptions = {}) {
		this.kindPill = el('span', 'emb-kind-pill');
		const pathChip = el('span', 'can-path', [this.path]);
		pathChip.title = this.path;
		this.liveText = el('span', 'can-live-text', ['Parsing…']);
		const live = el('span', 'can-live can-live-parsing', [el('span', 'can-live-dot'), this.liveText]);
		this.search = el('input', 'dbc-search') as HTMLInputElement;
		this.search.type = 'text';
		this.search.placeholder = 'Filter symbols, registers, signals, packets…';
		this.search.setAttribute('aria-label', 'Filter');
		this.search.addEventListener('input', () => this.render());

		this.compareBtn = el('button', 'button secondary', [icon('diff'), ' Compare…']) as HTMLButtonElement;
		this.compareBtn.type = 'button';
		this.compareBtn.hidden = true;
		this.compareBtn.title = 'Compare with another file';
		this.compareBtn.addEventListener('click', () => void this.pickAndCompare());

		this.exportBtn = el('button', 'button secondary', [icon('export'), ' CSV']) as HTMLButtonElement;
		this.exportBtn.type = 'button';
		this.exportBtn.hidden = true;
		this.exportBtn.title = 'Copy current table as CSV';
		this.exportBtn.addEventListener('click', () => void this.exportCurrentCsv());

		const toolbar = el('div', 'hex-toolbar can-toolbar', [
			this.kindPill,
			pathChip,
			live,
			this.search,
			this.compareBtn,
			this.exportBtn,
		]);
		if (options.onEditText) {
			const textBtn = el('button', 'button secondary can-text', [icon('edit'), ' Text']) as HTMLButtonElement;
			textBtn.title = 'Open raw text form';
			textBtn.addEventListener('click', () => options.onEditText?.());
			toolbar.appendChild(textBtn);
		}
		this.body = el('div', 'emb-body');
		this.root = el('div', 'can-view emb-view', [toolbar, this.body]);
		void this.load();
	}

	private async load(): Promise<void> {
		let res: EmbeddedOpenResult;
		try {
			res = await embeddedOpen(this.path);
		} catch (error) {
			if (this.disposed) return;
			this.liveText.parentElement?.classList.remove('can-live-parsing');
			this.liveText.textContent = 'Failed';
			this.body.replaceChildren(el('div', 'can-error dbc-banner', [`${basename(this.path)}: ${String(error)}`]));
			return;
		}
		if (this.disposed) return;
		this.result = res;
		this.root.dataset.kind = res.kind;
		this.kindPill.textContent = this.kindLabelFor(res);
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.liveText.textContent = this.badgeFor(res);
		this.compareBtn.hidden = res.kind !== 'map' && res.kind !== 'firmware' && res.kind !== 'kconfig';
		this.exportBtn.hidden = false;
		if (res.kind === 'svd') {
			const firstReg = res.doc.peripherals[0]?.registers[0];
			if (firstReg) this.svdDecodeInput = fmtHex(firstReg.resetValue, Math.max(2, Math.ceil(firstReg.size / 4)));
		}
		this.render();
	}

	private async pickAndCompare(): Promise<void> {
		if (!this.result) return;
		const kind = this.result.kind;
		if (kind !== 'map' && kind !== 'firmware' && kind !== 'kconfig') return;
		const filters =
			kind === 'map'
				? [{ name: 'Linker Map', extensions: ['map'] }]
				: kind === 'firmware'
					? [{ name: 'Firmware Image', extensions: ['hex', 'ihex', 'srec', 's19', 's28', 's37', 'mot', 'uf2'] }]
					: [{ name: 'Kconfig', extensions: ['config', 'defconfig'] }];
		try {
			const picked = await open({
				multiple: false,
				directory: false,
				title: `Compare ${basename(this.path)} with…`,
				filters,
			});
			if (!picked || typeof picked !== 'string' || this.disposed) return;
			this.liveText.textContent = 'Comparing…';
			if (kind === 'map') {
				const diff = await embeddedMapDiff(this.path, picked);
				if (this.disposed) return;
				this.diffState = { kind: 'map', targetPath: picked, diff };
			} else if (kind === 'firmware') {
				const diff = await embeddedFirmwareDiff(this.path, picked);
				if (this.disposed) return;
				this.diffState = { kind: 'firmware', targetPath: picked, diff };
			} else {
				const diff = await embeddedKconfigDiff(this.path, picked);
				if (this.disposed) return;
				this.diffState = { kind: 'kconfig', targetPath: picked, diff };
			}
			this.diffTab = 0;
			this.liveText.textContent = `Diff vs ${basename(picked)}`;
			this.render();
		} catch (error) {
			if (this.disposed) return;
			// The diff already on screen stays: the badge names it, not the inspector
			// badge of a view that is no longer what is shown.
			this.liveText.textContent = this.diffState ? `Diff vs ${basename(this.diffState.targetPath)}` : this.result ? this.badgeFor(this.result) : '';
			notify('error', `Compare failed: ${String(error)}`);
		}
	}

	private async exportCurrentCsv(): Promise<void> {
		if (this.lastCsvHeaders.length === 0) {
			notify('info', 'No tabular rows to export');
			return;
		}
		const csv = toCsv(this.lastCsvHeaders, this.lastCsvRows);
		try {
			await writeText(csv);
			notify('info', `Copied ${this.lastCsvRows.length.toLocaleString()} rows as CSV`);
		} catch (error) {
			notify('error', `CSV copy failed: ${String(error)}`);
		}
	}

	private setExportData(headers: string[], rows: string[][]): void {
		this.lastCsvHeaders = headers;
		this.lastCsvRows = rows;
	}

	private kindLabelFor(res: EmbeddedOpenResult): string {
		switch (res.kind) {
			case 'map':
				return 'MAP';
			case 'firmware':
				return res.doc.variant.toUpperCase();
			case 'svd':
				return 'SVD';
			case 'kconfig':
				return 'KCONFIG';
			case 'fit':
				return 'FIT';
			case 'mdf':
				return res.doc.format.toUpperCase();
			case 'a2l':
				return 'A2L';
			case 'pcap':
				return res.doc.format.toUpperCase();
		}
	}

	private badgeFor(res: EmbeddedOpenResult): string {
		switch (res.kind) {
			case 'map':
				return `${res.doc.toolchain} · ROM ${fmtBytes(res.doc.totalRom)} · RAM ${fmtBytes(res.doc.totalRam)}`;
			case 'firmware':
				return `${res.doc.variant} · ${fmtBytes(res.doc.payloadBytes)} · ${res.doc.segments.length} segs`;
			case 'svd':
				return `SVD ${res.doc.schemaVersion} · ${res.doc.deviceName} · ${res.doc.peripheralCount} periphs`;
			case 'kconfig':
				return `${res.doc.format} · ${res.doc.totalEntries} items (y:${res.doc.enabledY} m:${res.doc.enabledM} n:${res.doc.disabledN})`;
			case 'fit':
				return `FIT (${res.doc.sourceKind.toUpperCase()}) · ${res.doc.images.length} images · ${res.doc.configurations.length} configs`;
			case 'mdf':
				return `${res.doc.format.toUpperCase()} v${res.doc.version} · ${res.doc.groupCount} groups · ${res.doc.channelCount} ch`;
			case 'a2l':
				return `ASAP2 v${res.doc.asap2Version} · ${res.doc.measurementCount} meas · ${res.doc.characteristicCount} char`;
			case 'pcap':
				return `${res.doc.format.toUpperCase()} ${res.doc.version} · ${res.doc.totalPackets.toLocaleString()} pkts · ${res.doc.linkType}`;
		}
	}

	private render(): void {
		if (!this.result) return;
		const q = this.search.value.trim().toLowerCase();
		if (this.diffState) {
			this.renderDiff(this.diffState, q);
			return;
		}
		switch (this.result.kind) {
			case 'map':
				this.renderMap(this.result.doc, q);
				break;
			case 'firmware':
				this.renderFirmware(this.result.doc, q);
				break;
			case 'svd':
				this.renderSvd(this.result.doc, q);
				break;
			case 'kconfig':
				this.renderKconfig(this.result.doc, q);
				break;
			case 'fit':
				this.renderFit(this.result.doc, q);
				break;
			case 'mdf':
				this.renderMdf(this.result.doc, q);
				break;
			case 'a2l':
				this.renderA2l(this.result.doc, q);
				break;
			case 'pcap':
				this.renderPcap(this.result.doc, q);
				break;
		}
	}

	private renderDiff(state: EmbeddedDiffState, q: string): void {
		const backBtn = el('button', 'button secondary', [icon('arrow-left'), ' Back to Inspector']) as HTMLButtonElement;
		backBtn.type = 'button';
		backBtn.addEventListener('click', () => {
			this.diffState = null;
			if (this.result) this.liveText.textContent = this.badgeFor(this.result);
			this.render();
		});
		const header = el('div', 'emb-diff-banner', [
			backBtn,
			el('span', 'emb-diff-title', [`Comparing ${basename(this.path)} → ${basename(state.targetPath)}`]),
		]);

		if (state.kind === 'map') {
			const d = state.diff;
			const nodes: HTMLElement[] = [
				header,
				this.kpiStrip([
					['ROM Delta', fmtSignedBytes(d.romDelta), d.romDelta > 0 ? 'red' : d.romDelta < 0 ? 'green' : 'default'],
					['RAM Delta', fmtSignedBytes(d.ramDelta), d.ramDelta > 0 ? 'amber' : d.ramDelta < 0 ? 'green' : 'default'],
					['ROM (L → R)', `${fmtBytes(d.leftRom)} → ${fmtBytes(d.rightRom)}`, 'blue'],
					['RAM (L → R)', `${fmtBytes(d.leftRam)} → ${fmtBytes(d.rightRam)}`, 'purple'],
				]),
				this.customTabBar(
					[
						`Objects (${d.objectDeltas.length})`,
						`Sections (${d.sectionDeltas.length})`,
						`Symbols (${d.symbolDeltas.length})`,
					],
					this.diffTab,
					(idx) => {
						this.diffTab = idx;
						this.render();
					}
				),
			];
			const list = this.diffTab === 0 ? d.objectDeltas : this.diffTab === 1 ? d.sectionDeltas : d.symbolDeltas;
			const filtered = list.filter((item) => !q || item.name.toLowerCase().includes(q));
			const headers = ['Name', 'Baseline', 'Target', 'Delta'];
			const csvRows = filtered.map((item) => [item.name, String(item.left), String(item.right), String(item.delta)]);
			this.setExportData(headers, csvRows);
			const rows = filtered.map((item) => [
				item.name,
				fmtBytes(item.left),
				fmtBytes(item.right),
				el('span', `emb-badge ${item.delta > 0 ? 'emb-badge-m' : 'emb-badge-y'}`, [fmtSignedBytes(item.delta)]),
			]);
			nodes.push(this.table(headers, rows, true));
			this.body.replaceChildren(...nodes);
			return;
		}

		if (state.kind === 'firmware') {
			const d = state.diff;
			const filtered = d.regions.filter(
				(r) => !q || fmtHex(r.address).toLowerCase().includes(q) || r.kind.toLowerCase().includes(q)
			);
			const headers = ['#', 'Address', 'Size', 'Change'];
			this.setExportData(
				headers,
				filtered.map((r, i) => [String(i + 1), fmtHex(r.address), String(r.size), r.kind])
			);
			const rows = filtered.map((r, i) => [
				String(i + 1),
				fmtHex(r.address),
				fmtBytes(r.size),
				el('span', `emb-badge ${r.kind === 'added' ? 'emb-badge-y' : r.kind === 'modified' ? 'emb-badge-m' : 'emb-badge-n'}`, [
					r.kind,
				]),
			]);
			this.body.replaceChildren(
				header,
				this.kpiStrip([
					['Formats', `${d.leftFormat} → ${d.rightFormat}`, 'blue'],
					['Payload Delta', fmtSignedBytes(d.payloadDelta), d.payloadDelta === 0 ? 'default' : 'amber'],
					['Modified Bytes', fmtBytes(d.changedBytes), d.changedBytes > 0 ? 'amber' : 'green'],
					['Added Bytes', fmtBytes(d.addedBytes), d.addedBytes > 0 ? 'green' : 'default'],
					['Removed Bytes', fmtBytes(d.removedBytes), d.removedBytes > 0 ? 'red' : 'default'],
				]),
				this.table(headers, rows, true)
			);
			return;
		}

		const d = state.diff;
		const filtered = d.items.filter(
			(it) =>
				!q ||
				it.symbol.toLowerCase().includes(q) ||
				it.kind.toLowerCase().includes(q) ||
				it.section.toLowerCase().includes(q) ||
				(it.leftValue ?? '').toLowerCase().includes(q) ||
				(it.rightValue ?? '').toLowerCase().includes(q)
		);
		const headers = ['Symbol', 'Change', 'Baseline', 'Target', 'Section'];
		this.setExportData(
			headers,
			filtered.map((it) => [it.symbol, it.kind, it.leftValue ?? '—', it.rightValue ?? '—', it.section || '—'])
		);
		const rows = filtered.map((it) => [
			it.symbol,
			el(
				'span',
				`emb-badge ${it.kind === 'enabled' || it.kind === 'added' ? 'emb-badge-y' : it.kind === 'changed' ? 'emb-badge-m' : 'emb-badge-n'}`,
				[it.kind]
			),
			it.leftValue ?? '—',
			it.rightValue ?? '—',
			it.section || '—',
		]);
		this.body.replaceChildren(
			header,
			this.kpiStrip([
				['Enabled', String(d.enabled), 'green'],
				['Disabled', String(d.disabled), 'red'],
				['Changed', String(d.changed), 'amber'],
				['Added', String(d.added), 'blue'],
				['Removed', String(d.removed), 'purple'],
			]),
			this.table(headers, rows, true)
		);
	}

	private kpiStrip(items: KpiItem[]): HTMLElement {
		return el(
			'div',
			'emb-kpis',
			items.map(([label, val, tone]) => {
				const cls = tone && tone !== 'default' ? `emb-kpi emb-kpi-${tone}` : 'emb-kpi';
				const valEl = el('div', 'emb-kpi-val', [val]);
				valEl.title = val;
				return el('div', cls, [el('div', 'emb-kpi-label', [label]), valEl]);
			})
		);
	}

	private tabBar(labels: string[]): HTMLElement {
		if (this.activeTab >= labels.length) this.activeTab = 0;
		return this.customTabBar(labels, this.activeTab, (idx) => {
			this.activeTab = idx;
			this.render();
		});
	}

	private customTabBar(labels: string[], active: number, onSelect: (idx: number) => void): HTMLElement {
		return el(
			'div',
			'emb-tabs',
			labels.map((label, idx) => {
				const btn = el('button', `emb-tab${idx === active ? ' active' : ''}`, [label]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => onSelect(idx));
				return btn;
			})
		);
	}

	private table(
		headers: string[],
		rows: (string | HTMLElement)[][],
		fill = false,
		onRowClick?: (rowIndex: number) => void,
		selectedRowIndex?: number
	): HTMLElement {
		const thead = el('thead', '', [el('tr', '', headers.map((h) => el('th', '', [h])))]);
		const tbody = el(
			'tbody',
			'',
			rows.length > 0
				? rows.slice(0, MAX_ROWS).map((cells, idx) => {
						const cls = onRowClick
							? selectedRowIndex === idx
								? 'emb-row-clickable emb-row-selected'
								: 'emb-row-clickable'
							: '';
						const tr = el('tr', cls, cells.map((c) => el('td', '', [c])));
						if (onRowClick) tr.addEventListener('click', () => onRowClick(idx));
						return tr;
					})
				: [
						el('tr', 'emb-empty-tr', [
							(() => {
								const td = el('td', 'emb-empty-td', ['No matching entries']) as HTMLTableCellElement;
								td.colSpan = Math.max(1, headers.length);
								return td;
							})(),
						]),
					]
		);
		const wrap = el('div', fill ? 'emb-table-wrap emb-table-fill' : 'emb-table-wrap', [
			el('table', 'emb-table', [thead, tbody]),
		]);
		if (rows.length > MAX_ROWS) {
			wrap.appendChild(el('div', 'emb-cap', [`Showing first ${MAX_ROWS} of ${rows.length.toLocaleString()} rows`]));
		}
		return wrap;
	}

	private sectionCard(title: string, count: number, content: HTMLElement): HTMLElement {
		return el('div', 'emb-section-card', [
			el('div', 'emb-section-head', [
				el('span', 'emb-section-title', [title]),
				el('span', 'emb-count-badge', [String(count)]),
			]),
			content,
		]);
	}

	private renderMap(doc: MapDocument, q: string): void {
		const nodes: HTMLElement[] = [
			this.kpiStrip([
				['Toolchain', doc.toolchain],
				['ROM (Code+RO+Data)', fmtBytes(doc.totalRom), 'blue'],
				['RAM (Data+BSS)', fmtBytes(doc.totalRam), 'amber'],
				['Objects / Libs', String(doc.objects.length)],
				['Discarded', `${doc.discardedCount} (${fmtBytes(doc.discardedBytes)})`, doc.discardedCount > 0 ? 'purple' : 'default'],
			]),
		];
		if (doc.regions.length > 0) {
			const cards = doc.regions.map((r) => {
				const pct = r.length > 0 ? Math.min(100, (r.used / r.length) * 100) : 0;
				const toneClass = pct >= 90 ? ' emb-bar-fill-high' : pct >= 75 ? ' emb-bar-fill-warn' : '';
				const fill = el('div', `emb-bar-fill${toneClass}`);
				fill.style.width = `${pct.toFixed(1)}%`;
				const metaText = `${fmtBytes(r.used)} / ${fmtBytes(r.length)} (${pct.toFixed(1)}%)`;
				const nameEl = el('span', 'emb-bar-name', [r.name]);
				nameEl.title = r.name;
				const metaEl = el('span', 'emb-bar-meta', [metaText]);
				metaEl.title = metaText;
				const card = el('div', 'emb-bar-card', [
					el('div', 'emb-bar-head', [nameEl, metaEl]),
					el('div', 'emb-bar-track', [fill]),
				]);
				card.title = `${r.name}: ${metaText}`;
				return card;
			});
			nodes.push(
				el('div', 'emb-regions-box', [
					el('div', 'emb-section-head', [
						el('span', 'emb-section-title', ['Memory Regions']),
						el('span', 'emb-count-badge', [String(doc.regions.length)]),
					]),
					el('div', 'emb-bars emb-bars-grid', cards),
				])
			);
		}
		nodes.push(
			this.tabBar([
				`Objects (${doc.objects.length})`,
				`Sections (${doc.sections.length})`,
				`Symbols (${doc.symbols.length})`,
				`Discarded (${doc.discardedCount})`,
			])
		);
		if (this.activeTab === 0) {
			const headers = ['Object', 'Archive', 'Code', 'RO Data', 'Data', 'BSS', 'Total'];
			const filtered = doc.objects.filter(
				(o) => !q || o.object.toLowerCase().includes(q) || (o.archive ?? '').toLowerCase().includes(q)
			);
			this.setExportData(
				headers,
				filtered.map((o) => [o.object, o.archive ?? '', String(o.code), String(o.rodata), String(o.data), String(o.bss), String(o.total)])
			);
			const rows = filtered.map((o) => [
				o.object,
				o.archive ?? '—',
				fmtBytes(o.code),
				fmtBytes(o.rodata),
				fmtBytes(o.data),
				fmtBytes(o.bss),
				fmtBytes(o.total),
			]);
			nodes.push(this.table(headers, rows, true));
		} else if (this.activeTab === 1) {
			const headers = ['Section', 'Kind', 'Region', 'VMA', 'LMA', 'Size'];
			const filtered = doc.sections.filter(
				(s) => !q || s.name.toLowerCase().includes(q) || (s.region ?? '').toLowerCase().includes(q)
			);
			this.setExportData(
				headers,
				filtered.map((s) => [s.name, s.kind, s.region ?? '', fmtHex(s.vma), fmtHex(s.lma), String(s.size)])
			);
			const rows = filtered.map((s) => [s.name, s.kind, s.region ?? '—', fmtHex(s.vma), fmtHex(s.lma), fmtBytes(s.size)]);
			nodes.push(this.table(headers, rows, true));
		} else if (this.activeTab === 2) {
			const headers = ['Symbol', 'Address', 'Size', 'Section', 'Object'];
			const filtered = doc.symbols.filter(
				(s) => !q || s.name.toLowerCase().includes(q) || s.object.toLowerCase().includes(q)
			);
			this.setExportData(
				headers,
				filtered.map((s) => [s.name, fmtHex(s.address), String(s.size), s.section, s.object])
			);
			const rows = filtered.map((s) => [s.name, fmtHex(s.address), fmtBytes(s.size), s.section, s.object]);
			nodes.push(this.table(headers, rows, true));
		} else {
			const headers = ['Discarded Section', 'Size', 'Object'];
			const filtered = doc.discarded.filter(
				(d) => !q || d.section.toLowerCase().includes(q) || d.object.toLowerCase().includes(q)
			);
			this.setExportData(
				headers,
				filtered.map((d) => [d.section, String(d.size), d.object])
			);
			const rows = filtered.map((d) => [d.section, fmtBytes(d.size), d.object]);
			nodes.push(this.table(headers, rows, true));
		}
		this.body.replaceChildren(...nodes);
	}

	private renderFirmware(doc: FirmwareDocument, q: string): void {
		const kpis: KpiItem[] = [
			['Format', doc.variant, 'blue'],
			['Payload', fmtBytes(doc.payloadBytes)],
			['Address Range', doc.minAddress !== undefined ? `${fmtHex(doc.minAddress)} – ${fmtHex(doc.maxAddress)}` : '—'],
			['Entry Point', fmtHex(doc.entryPoint)],
			['Checksums', doc.checksumErrors === 0 ? 'All valid' : `${doc.checksumErrors} errors`, doc.checksumErrors === 0 ? 'green' : 'red'],
		];
		if (doc.familyId) kpis.push(['UF2 Family', doc.familyId, 'purple']);
		const headers = ['#', 'Start Address', 'Size', 'CRC32', 'First 32 Bytes'];
		const filtered = doc.segments.filter(
			(s) => !q || fmtHex(s.address).toLowerCase().includes(q) || s.previewHex.toLowerCase().includes(q)
		);
		this.setExportData(
			headers,
			filtered.map((s, i) => [String(i + 1), fmtHex(s.address), String(s.size), fmtHex(s.crc32), s.previewHex])
		);
		const rows = filtered.map((s, i) => [String(i + 1), fmtHex(s.address), fmtBytes(s.size), fmtHex(s.crc32), s.previewHex]);
		this.body.replaceChildren(this.kpiStrip(kpis), this.table(headers, rows, true));
	}

	private renderSvd(doc: SvdDocument, q: string): void {
		const periphs = doc.peripherals.filter(
			(p) =>
				!q ||
				p.name.toLowerCase().includes(q) ||
				p.groupName.toLowerCase().includes(q) ||
				p.registers.some((r) => r.name.toLowerCase().includes(q))
		);
		if (this.selectedPeripheral >= periphs.length) this.selectedPeripheral = 0;
		const curP = periphs[this.selectedPeripheral];

		const leftList = el(
			'div',
			'emb-svd-list',
			periphs.map((p, idx) => {
				const item = el('button', `emb-svd-item${idx === this.selectedPeripheral ? ' active' : ''}`, [
					el('span', 'emb-svd-pname', [p.name]),
					el('span', 'emb-svd-paddr', [fmtHex(p.baseAddress)]),
				]) as HTMLButtonElement;
				item.type = 'button';
				item.addEventListener('click', () => {
					this.selectedPeripheral = idx;
					this.selectedRegister = 0;
					const nextReg = p.registers[0];
					if (nextReg) {
						this.svdDecodeInput = fmtHex(nextReg.resetValue, Math.max(2, Math.ceil(nextReg.size / 4)));
					}
					this.render();
				});
				return item;
			})
		);

		const detail = el('div', 'emb-svd-detail');
		if (curP) {
			const regs = curP.registers.filter((r) => !q || r.name.toLowerCase().includes(q) || curP.name.toLowerCase().includes(q));
			if (this.selectedRegister >= regs.length) this.selectedRegister = 0;
			const curR = regs[this.selectedRegister];
			detail.appendChild(
				el('div', 'emb-svd-header', [`${curP.name} @ ${fmtHex(curP.baseAddress)} — ${curP.description || curP.groupName}`])
			);
			const headers = ['Register', 'Address', 'Offset', 'Width', 'Access', 'Reset', 'Description'];
			this.setExportData(
				headers,
				regs.map((r) => [
					r.name,
					fmtHex(r.absoluteAddress),
					`+${fmtHex(r.addressOffset, 4)}`,
					`${r.size}b`,
					r.access,
					fmtHex(r.resetValue),
					r.description,
				])
			);
			const regRows = regs.map((r, idx) => {
				const btn = el('button', `emb-link${idx === this.selectedRegister ? ' active' : ''}`, [r.name]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => {
					this.selectedRegister = idx;
					this.svdDecodeInput = fmtHex(r.resetValue, Math.max(2, Math.ceil(r.size / 4)));
					this.render();
				});
				return [btn, fmtHex(r.absoluteAddress), `+${fmtHex(r.addressOffset, 4)}`, `${r.size}b`, r.access, fmtHex(r.resetValue), r.description];
			});
			const regTable = this.table(headers, regRows);
			regTable.classList.add('emb-svd-reg-table');
			detail.appendChild(regTable);
			if (curR) {
				detail.appendChild(this.renderSvdDecoder(curR));
			}
		} else {
			this.setExportData([], []);
		}

		this.body.replaceChildren(
			this.kpiStrip([
				['Device', `${doc.deviceName} (v${doc.version || '—'})`, 'blue'],
				['CPU', doc.cpu ? `${doc.cpu.name} ${doc.cpu.revision} (${doc.cpu.endian})` : '—'],
				['Peripherals', String(doc.peripheralCount)],
				['Registers', String(doc.registerCount)],
				['Bitfields', String(doc.fieldCount)],
			]),
			el('div', 'emb-svd-split', [leftList, detail])
		);
	}

	private renderSvdDecoder(reg: SvdRegister): HTMLElement {
		const widthHex = Math.max(2, Math.ceil((reg.size || 32) / 4));
		const regMask = (1n << BigInt(Math.max(1, Math.min(64, reg.size || 32)))) - 1n;
		const input = el('input', 'dbc-search emb-svd-val') as HTMLInputElement;
		input.type = 'text';
		input.value = this.svdDecodeInput;
		input.placeholder = fmtHex(reg.resetValue, widthHex);

		const resetBtn = el('button', 'button secondary', ['Reset']) as HTMLButtonElement;
		resetBtn.type = 'button';
		resetBtn.title = `Set to reset value (${fmtHex(reg.resetValue, widthHex)})`;

		const copyBtn = el('button', 'button secondary', [icon('copy'), ' Copy Hex']) as HTMLButtonElement;
		copyBtn.type = 'button';
		copyBtn.addEventListener('click', () => {
			void writeText(input.value.trim()).then(() => notify('info', `Copied ${input.value.trim()}`));
		});

		const binStrip = el('div', 'emb-svd-bin');
		const outHost = el('div', 'emb-svd-decoded');

		const parseVal = (): bigint | null => {
			const raw = input.value.trim();
			try {
				const parsed = raw.startsWith('0x') || raw.startsWith('0X') ? BigInt(raw) : BigInt(raw || '0');
				return parsed & regMask;
			} catch {
				return null;
			}
		};

		const applyVal = (nextVal: bigint) => {
			const masked = nextVal & regMask;
			const formatted = `0x${masked.toString(16).toUpperCase().padStart(widthHex, '0')}`;
			this.svdDecodeInput = formatted;
			input.value = formatted;
			update();
		};

		// The reset value is the register's own width, 64 bits included — `>>> 0` kept
		// only its low 32.
		resetBtn.addEventListener('click', () => applyVal(BigInt(reg.resetValue)));

		const update = () => {
			this.svdDecodeInput = input.value;
			const val = parseVal();
			if (val === null) {
				binStrip.textContent = '';
				outHost.replaceChildren(el('div', 'emb-cap', ['Enter hex (0x...) or decimal value']));
				return;
			}
			binStrip.textContent = `BIN (${reg.size || 32}b): ${fmtBinary(val, reg.size || 32)}`;
			const hexOf = (value: bigint): string => `0x${value.toString(16).toUpperCase()}`;
			const rows = reg.fields.map((f) => {
				// A field spans its own width, up to the register's 64 bits: clamped at
				// 32 before, a wider field decoded only its low half.
				const width = Math.max(1, Math.min(64, f.bitWidth));
				const mask = width >= 64 ? (1n << 64n) - 1n : (1n << BigInt(width)) - 1n;
				const shift = BigInt(f.bitOffset);
				const fval = (val >> shift) & mask;
				const msb = f.bitOffset + width - 1;
				const range = width <= 1 ? `[${f.bitOffset}]` : `[${msb}:${f.bitOffset}]`;
				const matched = f.enums.find((e) => BigInt(e.value) === fval);

				const writeField = (nextFieldVal: bigint) => {
					const clamped = nextFieldVal & mask;
					const cleared = val & ~(mask << shift);
					applyVal(cleared | (clamped << shift));
				};

				let editor: HTMLElement;
				if (f.enums.length > 0) {
					const sel = el('select', 'select emb-svd-field-select') as HTMLSelectElement;
					for (const en of f.enums) {
						const opt = el('option', '', [`${en.name} (${en.value})`]) as HTMLOptionElement;
						opt.value = String(en.value);
						if (BigInt(en.value) === fval) opt.selected = true;
						sel.appendChild(opt);
					}
					if (!matched) {
						const customOpt = el('option', '', [`${hexOf(fval)} (${fval})`]) as HTMLOptionElement;
						customOpt.value = fval.toString();
						customOpt.selected = true;
						sel.prepend(customOpt);
					}
					sel.addEventListener('change', () => writeField(BigInt(sel.value)));
					editor = sel;
				} else if (width === 1) {
					const chk = el('input', 'emb-svd-field-check') as HTMLInputElement;
					chk.type = 'checkbox';
					chk.checked = fval !== 0n;
					chk.setAttribute('aria-label', f.name);
					chk.addEventListener('change', () => writeField(chk.checked ? 1n : 0n));
					editor = el('label', 'emb-svd-check-wrap', [chk, el('span', '', [fval ? '1' : '0'])]);
				} else {
					const numInput = el('input', 'dbc-search emb-svd-field-input') as HTMLInputElement;
					numInput.type = 'text';
					numInput.value = hexOf(fval);
					numInput.title = `Range: 0..${hexOf(mask)} (hex or dec)`;
					numInput.addEventListener('change', () => {
						const rawField = numInput.value.trim();
						let parsed: bigint | null = null;
						try {
							parsed = BigInt(rawField);
						} catch {
							parsed = null;
						}
						if (parsed !== null && parsed >= 0n) writeField(parsed);
						else numInput.value = hexOf(fval);
					});
					editor = numInput;
				}

				return [f.name, range, `${hexOf(fval)} (${fval})`, editor, f.description];
			});
			outHost.replaceChildren(this.table(['Field', 'Bits', 'Value', 'Edit / Enum', 'Description'], rows));
		};
		input.addEventListener('input', update);
		update();
		return el('div', 'emb-svd-decoder', [
			el('div', 'emb-svd-decoder-bar', [
				el('strong', '', [`Bitfield Encoder / Decoder — ${reg.name}`]),
				input,
				resetBtn,
				copyBtn,
			]),
			binStrip,
			outHost,
		]);
	}

	private renderKconfig(doc: KconfigDocument, q: string): void {
		const headers = ['Symbol', 'State', 'Value', 'Section', 'Line'];
		const filtered = doc.entries.filter(
			(e) =>
				!q ||
				e.symbol.toLowerCase().includes(q) ||
				e.value.toLowerCase().includes(q) ||
				e.section.toLowerCase().includes(q)
		);
		this.setExportData(
			headers,
			filtered.map((e) => [e.symbol, e.state, e.value, e.section, String(e.line)])
		);
		const rows = filtered.map((e) => [
			e.symbol,
			el('span', `emb-badge emb-badge-${e.state}`, [e.state]),
			e.value || '—',
			e.section || '—',
			String(e.line),
		]);
		this.body.replaceChildren(
			this.kpiStrip([
				['Format', doc.format],
				['Total', String(doc.totalEntries)],
				['Enabled (y)', String(doc.enabledY), 'green'],
				['Module (m)', String(doc.enabledM), 'amber'],
				['Disabled (n)', String(doc.disabledN)],
			]),
			this.table(headers, rows, true)
		);
	}

	private renderFit(doc: FitDocument, q: string): void {
		const imgHeaders = ['Image', 'Type', 'Arch / OS', 'Compression', 'Load', 'Entry', 'Size', 'Hashes'];
		const filteredImgs = doc.images.filter(
			(i) => !q || i.name.toLowerCase().includes(q) || i.imageType.toLowerCase().includes(q) || i.description.toLowerCase().includes(q)
		);
		this.setExportData(
			imgHeaders,
			filteredImgs.map((i) => [
				i.name,
				i.imageType,
				`${i.arch || '—'} / ${i.os || '—'}`,
				i.compression,
				fmtHex(i.loadAddress),
				fmtHex(i.entryAddress),
				i.dataSize !== undefined ? String(i.dataSize) : '',
				i.hashes.map((h) => h.algo).join(', '),
			])
		);
		const imgRows = filteredImgs.map((i) => [
			i.name,
			i.imageType,
			`${i.arch || '—'} / ${i.os || '—'}`,
			i.compression,
			fmtHex(i.loadAddress),
			fmtHex(i.entryAddress),
			i.dataSize !== undefined ? fmtBytes(i.dataSize) : '—',
			i.hashes.map((h) => h.algo).join(', ') || '—',
		]);
		const cfgRows = doc.configurations
			.filter((c) => !q || c.name.toLowerCase().includes(q) || c.description.toLowerCase().includes(q))
			.map((c) => [
				c.name + (doc.defaultConfig === c.name ? ' ★' : ''),
				c.kernel ?? '—',
				c.fdt ?? '—',
				c.ramdisk ?? '—',
				c.signatures.map((s) => `${s.algo} (${s.keyNameHint})`).join(', ') || '—',
			]);
		this.body.replaceChildren(
			this.kpiStrip([
				['Kind', doc.sourceKind.toUpperCase(), 'blue'],
				['Description', doc.description || '—'],
				['Default Config', doc.defaultConfig ?? '—', 'green'],
				['Images', String(doc.images.length)],
				['Configs', String(doc.configurations.length)],
			]),
			this.sectionCard('Images', imgRows.length, this.table(imgHeaders, imgRows)),
			this.sectionCard(
				'Boot Configurations',
				cfgRows.length,
				this.table(['Configuration', 'Kernel', 'FDT', 'Ramdisk', 'Signatures'], cfgRows)
			)
		);
	}

	private renderMdf(doc: MdfDocument, q: string): void {
		const headers = ['Group', 'Channel', 'Type', 'Unit', 'Samples', 'Min', 'Max', 'Avg', 'Preview'];
		const csvRows: string[][] = [];
		const rows: (string | HTMLElement)[][] = [];
		for (const g of doc.groups) {
			for (const ch of g.channels) {
				if (q && !ch.name.toLowerCase().includes(q) && !g.name.toLowerCase().includes(q)) continue;
				const minStr = ch.min !== undefined ? ch.min.toFixed(3) : '—';
				const maxStr = ch.max !== undefined ? ch.max.toFixed(3) : '—';
				const avgStr = ch.avg !== undefined ? ch.avg.toFixed(3) : '—';
				csvRows.push([`G${g.index}: ${g.name}`, ch.name, ch.dataType, ch.unit || '', String(ch.sampleCount), minStr, maxStr, avgStr]);
				rows.push([
					`G${g.index}: ${g.name}`,
					ch.name,
					ch.dataType,
					ch.unit || '—',
					String(ch.sampleCount),
					minStr,
					maxStr,
					avgStr,
					this.sparkline(ch.preview),
				]);
			}
		}
		this.setExportData(headers.slice(0, 8), csvRows);
		this.body.replaceChildren(
			this.kpiStrip([
				['Format', `${doc.format.toUpperCase()} v${doc.version}`, 'blue'],
				['Program', doc.programId || '—'],
				['Groups', String(doc.groupCount)],
				['Channels', String(doc.channelCount)],
				['Size', fmtBytes(doc.fileBytes)],
			]),
			this.table(headers, rows, true)
		);
	}

	private sparkline(pts: number[]): HTMLElement {
		if (pts.length < 2) return el('span', '', ['—']);
		const min = Math.min(...pts);
		const max = Math.max(...pts);
		const span = max - min || 1;
		const w = 84;
		const h = 18;
		const coords = pts.map((v, i) => {
			const x = ((i / (pts.length - 1)) * w).toFixed(1);
			const y = (h - 2 - ((v - min) / span) * (h - 4)).toFixed(1);
			return [x, y] as const;
		});
		const line = coords.map(([x, y], i) => `${i === 0 ? 'M' : 'L'}${x},${y}`).join(' ');
		const area = `${line} L${w},${h} L0,${h} Z`;
		const box = el('span', 'emb-spark');
		box.innerHTML = `<svg width="${w}" height="${h}" viewBox="0 0 ${w} ${h}"><path d="${area}" fill="currentColor" fill-opacity="0.14"/><path d="${line}" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" stroke-linecap="round"/></svg>`;
		return box;
	}

	private renderA2l(doc: A2lDocument, q: string): void {
		const nodes: HTMLElement[] = [
			this.kpiStrip([
				['ASAP2', `v${doc.asap2Version}`, 'blue'],
				['Project / Module', `${doc.projectName || '—'} / ${doc.moduleName || '—'}`],
				['Measurements', String(doc.measurementCount)],
				['Characteristics', String(doc.characteristicCount), 'amber'],
				['Compu Methods', String(doc.compuMethodCount), 'purple'],
			]),
			this.tabBar([
				`Measurements (${doc.measurementCount})`,
				`Characteristics (${doc.characteristicCount})`,
				`Axis Pts (${doc.axisPtsCount})`,
				`Compu Methods (${doc.compuMethodCount})`,
			]),
		];
		if (this.activeTab === 0) {
			const headers = ['Name', 'Type', 'ECU Addr', 'Unit', 'Range', 'Conversion', 'Symbol Link'];
			const filtered = doc.measurements.filter(
				(m) => !q || m.name.toLowerCase().includes(q) || (m.symbolLink ?? '').toLowerCase().includes(q)
			);
			const rows = filtered.map((m) => [
				m.name,
				m.dataType,
				fmtHex(m.ecuAddress),
				m.physUnit ?? '—',
				`${m.lowerLimit}..${m.upperLimit}`,
				m.conversion,
				m.symbolLink ?? '—',
			]);
			this.setExportData(headers, rows);
			nodes.push(this.table(headers, rows, true));
		} else if (this.activeTab === 1) {
			const headers = ['Name', 'Kind', 'Address', 'Deposit', 'Range', 'Conversion', 'Symbol Link'];
			const filtered = doc.characteristics.filter(
				(c) => !q || c.name.toLowerCase().includes(q) || (c.symbolLink ?? '').toLowerCase().includes(q)
			);
			const rows = filtered.map((c) => [
				c.name,
				c.kind,
				fmtHex(c.address),
				c.deposit,
				`${c.lowerLimit}..${c.upperLimit}`,
				c.conversion,
				c.symbolLink ?? '—',
			]);
			this.setExportData(headers, rows);
			nodes.push(this.table(headers, rows, true));
		} else if (this.activeTab === 2) {
			const headers = ['Name', 'Address', 'Input Qty', 'Max Pts', 'Range'];
			const filtered = doc.axisPts.filter((a) => !q || a.name.toLowerCase().includes(q));
			const rows = filtered.map((a) => [
				a.name,
				fmtHex(a.address),
				a.inputQuantity,
				String(a.maxAxisPoints),
				`${a.lowerLimit}..${a.upperLimit}`,
			]);
			this.setExportData(headers, rows);
			nodes.push(this.table(headers, rows, true));
		} else {
			const headers = ['Name', 'Type', 'Unit', 'Format', 'Coefficients'];
			const filtered = doc.compuMethods.filter((c) => !q || c.name.toLowerCase().includes(q));
			const rows = filtered.map((c) => [c.name, c.conversionType, c.unit || '—', c.format, c.coeffs.join(', ') || '—']);
			this.setExportData(headers, rows);
			nodes.push(this.table(headers, rows, true));
		}
		this.body.replaceChildren(...nodes);
	}

	private renderPcap(doc: PcapDocument, q: string): void {
		const protoCards = doc.protocols.slice(0, 12).map((p) => {
			const pct = doc.totalPackets > 0 ? (p.packets / doc.totalPackets) * 100 : 0;
			const fill = el('div', 'emb-bar-fill');
			fill.style.width = `${pct.toFixed(1)}%`;
			const metaText = `${p.packets.toLocaleString()} pkts (${pct.toFixed(1)}%) · ${fmtBytes(p.bytes)}`;
			const active = this.pcapProtocolFilter === p.protocol;
			const card = el('div', `emb-bar-card emb-bar-clickable${active ? ' active' : ''}`, [
				el('div', 'emb-bar-head', [
					el('span', 'emb-bar-name', [p.protocol]),
					el('span', 'emb-bar-meta', [metaText]),
				]),
				el('div', 'emb-bar-track', [fill]),
			]);
			card.title = `${p.protocol}: ${metaText} (click to filter)`;
			card.addEventListener('click', () => {
				this.pcapProtocolFilter = active ? null : p.protocol;
				this.selectedPacketIndex = null;
				this.render();
			});
			return card;
		});
		const protoBox =
			protoCards.length > 0
				? el('div', 'emb-regions-box', [
						el('div', 'emb-section-head', [
							el('span', 'emb-section-title', ['Protocol Distribution']),
							el('span', 'emb-count-badge', [String(doc.protocols.length)]),
						]),
						el('div', 'emb-bars emb-bars-grid', protoCards),
					])
				: null;

		const filterChips: HTMLElement[] = [];
		if (doc.protocols.length > 0) {
			const allChip = el('button', `emb-tab${this.pcapProtocolFilter === null ? ' active' : ''}`, [
				`All (${doc.packets.length.toLocaleString()})`,
			]) as HTMLButtonElement;
			allChip.type = 'button';
			allChip.addEventListener('click', () => {
				this.pcapProtocolFilter = null;
				this.selectedPacketIndex = null;
				this.render();
			});
			filterChips.push(allChip);
			for (const p of doc.protocols.slice(0, 10)) {
				const btn = el('button', `emb-tab${this.pcapProtocolFilter === p.protocol ? ' active' : ''}`, [
					`${p.protocol} (${p.packets})`,
				]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => {
					this.pcapProtocolFilter = this.pcapProtocolFilter === p.protocol ? null : p.protocol;
					this.selectedPacketIndex = null;
					this.render();
				});
				filterChips.push(btn);
			}
		}

		const filtered = doc.packets.filter((p) => {
			if (this.pcapProtocolFilter && p.protocol !== this.pcapProtocolFilter) return false;
			if (!q) return true;
			return (
				p.protocol.toLowerCase().includes(q) ||
				p.src.toLowerCase().includes(q) ||
				p.dst.toLowerCase().includes(q) ||
				p.info.toLowerCase().includes(q) ||
				String(p.index).includes(q)
			);
		});

		const headers = ['#', 'Time', 'Protocol', 'Source', 'Destination', 'Len', 'Info'];
		this.setExportData(
			headers,
			filtered.map((p) => [
				String(p.index),
				`${p.timestampSecs.toFixed(6)}s`,
				p.protocol,
				p.src,
				p.dst,
				String(p.capturedLen),
				p.info,
			])
		);

		const selectedFilteredIdx =
			this.selectedPacketIndex !== null ? filtered.findIndex((p) => p.index === this.selectedPacketIndex) : -1;
		const selectedPkt = selectedFilteredIdx >= 0 ? filtered[selectedFilteredIdx] : null;

		const rows = filtered.map((p) => [
			String(p.index),
			`${p.timestampSecs.toFixed(6)}s`,
			el('span', 'emb-badge', [p.protocol]),
			p.src,
			p.dst,
			String(p.capturedLen),
			p.info,
		]);

		const children: HTMLElement[] = [
			this.kpiStrip([
				['Capture', `${doc.format.toUpperCase()} ${doc.version}`, 'blue'],
				['Link Type', doc.linkType],
				['Packets', doc.totalPackets.toLocaleString(), 'green'],
				['Captured', fmtBytes(doc.totalCapturedBytes)],
				['Duration', `${doc.durationSecs.toFixed(3)} s`],
			]),
		];
		if (protoBox) children.push(protoBox);
		if (filterChips.length > 0) children.push(el('div', 'emb-tabs', filterChips));
		// The backend hands the table a cut of the capture while the protocol cards count
		// all of it: the note says both, and the parser's warnings stand with it.
		if (doc.packets.length < doc.totalPackets) {
			children.push(
				el('div', 'emb-cap', [
					`Showing the first ${doc.packets.length.toLocaleString()} of ${doc.totalPackets.toLocaleString()} packets — the protocol cards count the whole capture.`,
				])
			);
		}
		if (doc.warnings.length > 0) {
			children.push(el('div', 'emb-warnings', doc.warnings.map((w) => el('div', 'emb-cap emb-warn', [icon('warning'), ' ', w]))));
		}
		children.push(
			this.table(
				headers,
				rows,
				true,
				(rowIdx) => {
					const pkt = filtered[rowIdx];
					if (!pkt) return;
					this.selectedPacketIndex = this.selectedPacketIndex === pkt.index ? null : pkt.index;
					this.render();
				},
				selectedFilteredIdx >= 0 ? selectedFilteredIdx : undefined
			)
		);

		if (selectedPkt) {
			const copyHexBtn = el('button', 'button secondary', [icon('copy'), ' Copy Hex']) as HTMLButtonElement;
			copyHexBtn.type = 'button';
			copyHexBtn.addEventListener('click', () => {
				void writeText(selectedPkt.previewHex).then(() => notify('info', `Copied packet #${selectedPkt.index} hex`));
			});
			const closeBtn = el('button', 'button secondary', [icon('close')]) as HTMLButtonElement;
			closeBtn.type = 'button';
			closeBtn.title = 'Close packet inspector';
			closeBtn.addEventListener('click', () => {
				this.selectedPacketIndex = null;
				this.render();
			});
			const detailCard = el('div', 'emb-section-card emb-pcap-detail', [
				el('div', 'emb-section-head', [
					el('span', 'emb-section-title', [
						`Packet #${selectedPkt.index} · ${selectedPkt.protocol} · ${selectedPkt.src} → ${selectedPkt.dst}`,
					]),
					el('span', 'emb-count-badge', [`${selectedPkt.capturedLen} / ${selectedPkt.originalLen} B`]),
					el('span', 'emb-pcap-detail-actions', [copyHexBtn, closeBtn]),
				]),
				el('div', 'emb-pcap-meta', [
					`Time: ${selectedPkt.timestampSecs.toFixed(6)}s · Info: ${selectedPkt.info || '—'} · first ${selectedPkt.previewHex.trim().split(/\s+/).filter(Boolean).length} of ${selectedPkt.capturedLen} captured bytes`,
				]),
				el('pre', 'emb-pcap-hex', [formatHexAsciiDump(selectedPkt.previewHex)]),
			]);
			children.push(detailCard);
		}

		this.body.replaceChildren(...children);
	}

	dispose(): void {
		this.disposed = true;
		this.root.remove();
	}
}
