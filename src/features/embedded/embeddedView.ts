// Unified interactive inspector for Module 25 (Embedded Formats):
// - Linker Map (.map): multi-column regions with usage bars, sections, objects/libs, symbols, discarded.
// - Firmware Image (.hex/.srec/.mot/.uf2): metadata, contiguous segments, CRC32 & hex preview.
// - CMSIS-SVD (.svd): peripheral/register tree, bitfields, and live hex value decoder.
// - Kconfig (.config/defconfig/Kconfig): state badges, section filter, depends/selects.
// - U-Boot FIT (.itb/.its): images, load/entry addresses, hashes/signatures, configurations.
// - ASAM MDF (.mf4/.mdf): channel groups, min/max/avg stats, inline SVG sparklines.
// - ASAM ASAP2 (.a2l): measurements, characteristics, axis_pts, compu_methods.
// - Packet Capture (.pcap/.pcapng): multi-column protocol distribution bars + packet table.

import './embedded.css';
import {
	type A2lDocument,
	type EmbeddedOpenResult,
	type FirmwareDocument,
	type FitDocument,
	type KconfigDocument,
	type MapDocument,
	type MdfDocument,
	type PcapDocument,
	type SvdDocument,
	type SvdRegister,
	embeddedOpen,
} from '../../platform/ipc/embedded';
import { basename, el, icon } from '../../platform/ui/index';

export interface EmbeddedViewOptions {
	/** When present, shows a "Text" button to swap back to the raw text editor. */
	onEditText?: () => void;
}

type KpiTone = 'default' | 'blue' | 'amber' | 'green' | 'red' | 'purple';
type KpiItem = [label: string, val: string, tone?: KpiTone];

const MAX_ROWS = 400;

function fmtBytes(n: number): string {
	if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
	if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
	return `${n} B`;
}

function fmtHex(n?: number, width = 8): string {
	if (n === undefined || n === null) return '—';
	return `0x${n.toString(16).toUpperCase().padStart(width, '0')}`;
}

export class EmbeddedView {
	readonly root: HTMLElement;
	private readonly kindPill: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly search: HTMLInputElement;
	private readonly body: HTMLElement;
	private result: EmbeddedOpenResult | null = null;
	private activeTab = 0;
	private selectedPeripheral = 0;
	private selectedRegister = 0;
	private svdDecodeInput = '0x0';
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

		const toolbar = el('div', 'hex-toolbar can-toolbar', [this.kindPill, pathChip, live, this.search]);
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
		this.render();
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
		return el(
			'div',
			'emb-tabs',
			labels.map((label, idx) => {
				const btn = el('button', `emb-tab${idx === this.activeTab ? ' active' : ''}`, [label]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => {
					this.activeTab = idx;
					this.render();
				});
				return btn;
			})
		);
	}

	private table(headers: string[], rows: (string | HTMLElement)[][], fill = false): HTMLElement {
		const thead = el('thead', '', [el('tr', '', headers.map((h) => el('th', '', [h])))]);
		const tbody = el(
			'tbody',
			'',
			rows.length > 0
				? rows.slice(0, MAX_ROWS).map((cells) => el('tr', '', cells.map((c) => el('td', '', [c]))))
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
			const rows = doc.objects
				.filter((o) => !q || o.object.toLowerCase().includes(q) || (o.archive ?? '').toLowerCase().includes(q))
				.map((o) => [o.object, o.archive ?? '—', fmtBytes(o.code), fmtBytes(o.rodata), fmtBytes(o.data), fmtBytes(o.bss), fmtBytes(o.total)]);
			nodes.push(this.table(['Object', 'Archive', 'Code', 'RO Data', 'Data', 'BSS', 'Total'], rows, true));
		} else if (this.activeTab === 1) {
			const rows = doc.sections
				.filter((s) => !q || s.name.toLowerCase().includes(q) || (s.region ?? '').toLowerCase().includes(q))
				.map((s) => [s.name, s.kind, s.region ?? '—', fmtHex(s.vma), fmtHex(s.lma), fmtBytes(s.size)]);
			nodes.push(this.table(['Section', 'Kind', 'Region', 'VMA', 'LMA', 'Size'], rows, true));
		} else if (this.activeTab === 2) {
			const rows = doc.symbols
				.filter((s) => !q || s.name.toLowerCase().includes(q) || s.object.toLowerCase().includes(q))
				.map((s) => [s.name, fmtHex(s.address), fmtBytes(s.size), s.section, s.object]);
			nodes.push(this.table(['Symbol', 'Address', 'Size', 'Section', 'Object'], rows, true));
		} else {
			const rows = doc.discarded
				.filter((d) => !q || d.section.toLowerCase().includes(q) || d.object.toLowerCase().includes(q))
				.map((d) => [d.section, fmtBytes(d.size), d.object]);
			nodes.push(this.table(['Discarded Section', 'Size', 'Object'], rows, true));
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
		const rows = doc.segments
			.filter((s) => !q || fmtHex(s.address).toLowerCase().includes(q) || s.previewHex.toLowerCase().includes(q))
			.map((s, i) => [String(i + 1), fmtHex(s.address), fmtBytes(s.size), fmtHex(s.crc32), s.previewHex]);
		this.body.replaceChildren(
			this.kpiStrip(kpis),
			this.table(['#', 'Start Address', 'Size', 'CRC32', 'First 32 Bytes'], rows, true)
		);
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
			const regRows = regs.map((r, idx) => {
				const btn = el('button', `emb-link${idx === this.selectedRegister ? ' active' : ''}`, [r.name]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => {
					this.selectedRegister = idx;
					this.render();
				});
				return [btn, fmtHex(r.absoluteAddress), `+${fmtHex(r.addressOffset, 4)}`, `${r.size}b`, r.access, fmtHex(r.resetValue), r.description];
			});
			const regTable = this.table(['Register', 'Address', 'Offset', 'Width', 'Access', 'Reset', 'Description'], regRows);
			regTable.classList.add('emb-svd-reg-table');
			detail.appendChild(regTable);
			if (curR) {
				detail.appendChild(this.renderSvdDecoder(curR));
			}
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
		const input = el('input', 'dbc-search emb-svd-val') as HTMLInputElement;
		input.type = 'text';
		input.value = this.svdDecodeInput;
		input.placeholder = '0x00000000';
		const outHost = el('div', 'emb-svd-decoded');

		const update = () => {
			this.svdDecodeInput = input.value;
			const raw = input.value.trim();
			let val = 0n;
			try {
				val = raw.startsWith('0x') || raw.startsWith('0X') ? BigInt(raw) : BigInt(raw || '0');
			} catch {
				outHost.replaceChildren(el('div', 'emb-cap', ['Enter hex (0x...) or decimal value']));
				return;
			}
			const rows = reg.fields.map((f) => {
				const mask = (1n << BigInt(f.bitWidth)) - 1n;
				const fval = Number((val >> BigInt(f.bitOffset)) & mask);
				const msb = f.bitOffset + Math.max(0, f.bitWidth - 1);
				const range = f.bitWidth <= 1 ? `[${f.bitOffset}]` : `[${msb}:${f.bitOffset}]`;
				const matched = f.enums.find((e) => e.value === fval);
				return [f.name, range, `0x${fval.toString(16).toUpperCase()} (${fval})`, matched ? matched.name : '—', f.description];
			});
			outHost.replaceChildren(this.table(['Field', 'Bits', 'Decoded', 'Enum', 'Description'], rows));
		};
		input.addEventListener('input', update);
		update();
		return el('div', 'emb-svd-decoder', [
			el('div', 'emb-svd-decoder-bar', [el('strong', '', [`Bitfield Decoder — ${reg.name}`]), input]),
			outHost,
		]);
	}

	private renderKconfig(doc: KconfigDocument, q: string): void {
		const rows = doc.entries
			.filter(
				(e) =>
					!q ||
					e.symbol.toLowerCase().includes(q) ||
					e.value.toLowerCase().includes(q) ||
					e.section.toLowerCase().includes(q)
			)
			.map((e) => [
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
			this.table(['Symbol', 'State', 'Value', 'Section', 'Line'], rows, true)
		);
	}

	private renderFit(doc: FitDocument, q: string): void {
		const imgRows = doc.images
			.filter((i) => !q || i.name.toLowerCase().includes(q) || i.imageType.toLowerCase().includes(q) || i.description.toLowerCase().includes(q))
			.map((i) => [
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
			this.sectionCard(
				'Images',
				imgRows.length,
				this.table(['Image', 'Type', 'Arch / OS', 'Compression', 'Load', 'Entry', 'Size', 'Hashes'], imgRows)
			),
			this.sectionCard(
				'Boot Configurations',
				cfgRows.length,
				this.table(['Configuration', 'Kernel', 'FDT', 'Ramdisk', 'Signatures'], cfgRows)
			)
		);
	}

	private renderMdf(doc: MdfDocument, q: string): void {
		const rows: (string | HTMLElement)[][] = [];
		for (const g of doc.groups) {
			for (const ch of g.channels) {
				if (q && !ch.name.toLowerCase().includes(q) && !g.name.toLowerCase().includes(q)) continue;
				rows.push([
					`G${g.index}: ${g.name}`,
					ch.name,
					ch.dataType,
					ch.unit || '—',
					String(ch.sampleCount),
					ch.min !== undefined ? ch.min.toFixed(3) : '—',
					ch.max !== undefined ? ch.max.toFixed(3) : '—',
					ch.avg !== undefined ? ch.avg.toFixed(3) : '—',
					this.sparkline(ch.preview),
				]);
			}
		}
		this.body.replaceChildren(
			this.kpiStrip([
				['Format', `${doc.format.toUpperCase()} v${doc.version}`, 'blue'],
				['Program', doc.programId || '—'],
				['Groups', String(doc.groupCount)],
				['Channels', String(doc.channelCount)],
				['Size', fmtBytes(doc.fileBytes)],
			]),
			this.table(['Group', 'Channel', 'Type', 'Unit', 'Samples', 'Min', 'Max', 'Avg', 'Preview'], rows, true)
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
			const rows = doc.measurements
				.filter((m) => !q || m.name.toLowerCase().includes(q) || (m.symbolLink ?? '').toLowerCase().includes(q))
				.map((m) => [m.name, m.dataType, fmtHex(m.ecuAddress), m.physUnit ?? '—', `${m.lowerLimit}..${m.upperLimit}`, m.conversion, m.symbolLink ?? '—']);
			nodes.push(this.table(['Name', 'Type', 'ECU Addr', 'Unit', 'Range', 'Conversion', 'Symbol Link'], rows, true));
		} else if (this.activeTab === 1) {
			const rows = doc.characteristics
				.filter((c) => !q || c.name.toLowerCase().includes(q) || (c.symbolLink ?? '').toLowerCase().includes(q))
				.map((c) => [c.name, c.kind, fmtHex(c.address), c.deposit, `${c.lowerLimit}..${c.upperLimit}`, c.conversion, c.symbolLink ?? '—']);
			nodes.push(this.table(['Name', 'Kind', 'Address', 'Deposit', 'Range', 'Conversion', 'Symbol Link'], rows, true));
		} else if (this.activeTab === 2) {
			const rows = doc.axisPts
				.filter((a) => !q || a.name.toLowerCase().includes(q))
				.map((a) => [a.name, fmtHex(a.address), a.inputQuantity, String(a.maxAxisPoints), `${a.lowerLimit}..${a.upperLimit}`]);
			nodes.push(this.table(['Name', 'Address', 'Input Qty', 'Max Pts', 'Range'], rows, true));
		} else {
			const rows = doc.compuMethods
				.filter((c) => !q || c.name.toLowerCase().includes(q))
				.map((c) => [c.name, c.conversionType, c.unit || '—', c.format, c.coeffs.join(', ') || '—']);
			nodes.push(this.table(['Name', 'Type', 'Unit', 'Format', 'Coefficients'], rows, true));
		}
		this.body.replaceChildren(...nodes);
	}

	private renderPcap(doc: PcapDocument, q: string): void {
		const protoCards = doc.protocols.slice(0, 12).map((p) => {
			const pct = doc.totalPackets > 0 ? (p.packets / doc.totalPackets) * 100 : 0;
			const fill = el('div', 'emb-bar-fill');
			fill.style.width = `${pct.toFixed(1)}%`;
			const metaText = `${p.packets.toLocaleString()} pkts (${pct.toFixed(1)}%) · ${fmtBytes(p.bytes)}`;
			const card = el('div', 'emb-bar-card', [
				el('div', 'emb-bar-head', [
					el('span', 'emb-bar-name', [p.protocol]),
					el('span', 'emb-bar-meta', [metaText]),
				]),
				el('div', 'emb-bar-track', [fill]),
			]);
			card.title = `${p.protocol}: ${metaText}`;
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
		const rows = doc.packets
			.filter(
				(p) =>
					!q ||
					p.protocol.toLowerCase().includes(q) ||
					p.src.toLowerCase().includes(q) ||
					p.dst.toLowerCase().includes(q) ||
					p.info.toLowerCase().includes(q)
			)
			.map((p) => [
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
		children.push(this.table(['#', 'Time', 'Protocol', 'Source', 'Destination', 'Len', 'Info'], rows, true));
		this.body.replaceChildren(...children);
	}

	dispose(): void {
		this.disposed = true;
		this.root.remove();
	}
}
