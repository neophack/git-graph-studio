// The ELF Inspector (`.elf` / `.axf`): flat, modern embedded-engineering layout with
// KPI summary cards, a stacked ROM/RAM footprint bar, collapsible Program Headers,
// filterable & sortable Section Headers with proportional size bars, and a virtual-
// scrolled Symbol Table (`elf_symbols` windows the kept functions and objects — largest
// first, with a case-insensitive filter applied in Rust).

import './elf.css';
import {
	type ElfDiff,
	type ElfOpenResult,
	type ElfSection,
	type ElfSymbolLine,
	elfClose,
	elfDiff,
	elfOpen,
	elfSymbols,
} from '../../platform/ipc/elf';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { attachWheel, type Disposable } from '../../scroll/input';
import { ScrollModel } from '../../scroll/model';
import { Scrollbar } from '../../scroll/scrollbar';
import { basename, el, icon, notify } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';

/** Fixed row height for the virtualized symbol list. */
const ROW_HEIGHT = 26;
/** Rows kept rendered above and below the viewport. */
const OVERSCAN = 12;
/** Rows per backend fetch, bounded so one response stays small. */
const MAX_WINDOW = 500;

type SectionFilter = 'all' | 'alloc' | 'rom' | 'ram' | 'exec';
type SectionSortKey = 'index' | 'name' | 'kind' | 'addr' | 'offset' | 'size';

const hexAddr = (v: number): string => (v === 0 ? '—' : `0x${v.toString(16)}`);
const fmtSize = (v: number): string =>
	v >= 1024 * 1024
		? `${(v / 1024 / 1024).toFixed(2)} MB`
		: v >= 1024
			? `${(v / 1024).toFixed(1)} KB`
			: `${v} B`;

function copyText(text: string, target: HTMLElement): void {
	if (!text || text === '—') return;
	if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
		void navigator.clipboard.writeText(text).catch(() => undefined);
	}
	const prev = target.title;
	target.title = t('elf.copied');
	window.setTimeout(() => {
		target.title = prev;
	}, 900);
}

export class ElfView {
	readonly root: HTMLElement;
	private readonly archPill: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly sectionsChip: HTMLButtonElement;
	private readonly symbolsChip: HTMLButtonElement;
	private readonly diffChip: HTMLButtonElement;
	private readonly search: HTMLInputElement;
	private readonly searchClear: HTMLButtonElement;
	private readonly summary: HTMLElement;
	private readonly overviewScroll: HTMLElement;
	private readonly segmentsPane: HTMLElement;
	private readonly sectionsPane: HTMLElement;
	private readonly symbolsPane: HTMLElement;
	private readonly diffPane: HTMLElement;
	private readonly symCountBadge: HTMLElement;
	/** The symbols' viewport position over the filtered rows (scroll/model.ts). */
	readonly scroll: ScrollModel;
	private readonly symRows: HTMLElement;
	private readonly symHead: HTMLElement;
	private readonly scrollbar: Scrollbar;
	private readonly sizer: ResizeObserver | null;
	private readonly wheel: Disposable;
	private doc: ElfOpenResult | null = null;
	private diffResult: { otherPath: string; diff: ElfDiff } | null = null;
	private failed = false;
	private mode: 'sections' | 'symbols' | 'diff' = 'sections';
	private filter = '';
	private sectionFilter: SectionFilter = 'all';
	private sectionSort: { key: SectionSortKey; desc: boolean } = { key: 'index', desc: false };
	private segmentsCollapsed = false;
	private rowCount = 0;
	private topSymbolSize = 0;
	private fetchGen = 0;
	private windowFirst = 0;
	private windowLast = Infinity;
	private cache = new Map<number, HTMLElement>();
	private fetching = new Set<number>();
	private fetchInFlight = false;
	private refetch = false;
	private disposed = false;

	constructor(private path: string) {
		this.archPill = el('span', 'elf-arch-pill');
		const pathChip = el('span', 'can-path', [this.path]);
		pathChip.title = this.path;

		this.sectionsChip = el('button', 'elf-mode-chip can-chip-on', [icon('list-flat'), t('elf.sections')]) as HTMLButtonElement;
		this.sectionsChip.type = 'button';
		this.sectionsChip.title = t('elf.sections.title');
		this.sectionsChip.setAttribute('aria-pressed', 'true');

		this.symbolsChip = el('button', 'elf-mode-chip', [icon('symbol-function'), t('elf.symbols')]) as HTMLButtonElement;
		this.symbolsChip.type = 'button';
		this.symbolsChip.title = t('elf.symbols.title');
		this.symbolsChip.setAttribute('aria-pressed', 'false');

		this.diffChip = el('button', 'elf-mode-chip', [icon('diff'), ' Compare…']) as HTMLButtonElement;
		this.diffChip.type = 'button';
		this.diffChip.title = 'Compare this ELF against another ELF binary (ROM/RAM/Section/Symbol deltas)';
		this.diffChip.setAttribute('aria-pressed', 'false');

		this.sectionsChip.addEventListener('click', () => this.setMode('sections'));
		this.symbolsChip.addEventListener('click', () => this.setMode('symbols'));
		this.diffChip.addEventListener('click', () => void this.pickAndCompareElf());
		const tabs = el('div', 'elf-tabs', [this.sectionsChip, this.symbolsChip, this.diffChip]);

		const exportCsvBtn = el('button', 'button secondary', [icon('export'), ' CSV']) as HTMLButtonElement;
		exportCsvBtn.type = 'button';
		exportCsvBtn.title = 'Copy sections table as CSV';
		exportCsvBtn.addEventListener('click', () => void this.exportSectionsCsv());

		this.liveText = el('span', 'can-live-text', [t('elf.live.opening')]);
		const live = el('span', 'can-live can-live-parsing', [el('span', 'can-live-dot'), this.liveText]);

		this.search = el('input', 'elf-search') as HTMLInputElement;
		this.search.type = 'text';
		this.search.placeholder = t('elf.search.sections');
		this.search.setAttribute('aria-label', t('elf.search'));
		this.searchClear = el('button', 'elf-search-clear', [icon('close')]) as HTMLButtonElement;
		this.searchClear.type = 'button';
		this.searchClear.hidden = true;
		this.searchClear.addEventListener('click', () => {
			this.search.value = '';
			this.onSearchInput();
			this.search.focus();
		});
		this.search.addEventListener('input', () => this.onSearchInput());
		const searchWrap = el('div', 'elf-search-wrap', [icon('search'), this.search, this.searchClear]);

		const toolbar = el('div', 'elf-toolbar', [this.archPill, pathChip, tabs, live, searchWrap, exportCsvBtn]);

		this.summary = el('div', 'elf-summary');
		this.segmentsPane = el('div', 'elf-segments elf-card');
		this.sectionsPane = el('div', 'elf-table elf-sections elf-card');
		this.overviewScroll = el('div', 'elf-overview-scroll', [this.segmentsPane, this.sectionsPane]);

		// The symbol table: a subheader + sticky head over a virtual-scroll viewport.
		this.symCountBadge = el('span', 'elf-count-badge', ['0']);
		const symSubhead = el('div', 'elf-sym-subhead', [
			el('div', 'elf-sym-subhead-left', [el('span', 'elf-card-title', [t('elf.symbols')]), this.symCountBadge]),
			el('span', 'elf-mono', [t('elf.symbols.sortedBySize')]),
		]);
		this.symHead = el('div', 'elf-t-head elf-sym-head', [
			el('span', 'elf-hcell elf-b-name', [t('elf.col.name')]),
			el('span', 'elf-hcell elf-b-addr', [t('elf.col.addr')]),
			el('span', 'elf-hcell elf-b-size elf-num', [t('elf.col.size')]),
			el('span', 'elf-hcell elf-b-kind', [t('elf.col.kind')]),
			el('span', 'elf-hcell elf-b-bind', [t('elf.col.bind')]),
		]);
		this.symRows = el('div', 'elf-sym-rows');
		const scroller = el('div', 'elf-sym-scroll', [this.symRows]);
		const emptyHint = el('div', 'dbc-capped elf-sym-empty', [t('elf.symbols.empty')]);
		emptyHint.hidden = true;
		const viewport = el('div', 'elf-sym-viewport', [scroller, emptyHint]);
		this.symbolsPane = el('div', 'elf-table elf-symbols', [symSubhead, this.symHead, viewport]);

		this.scroll = new ScrollModel(ROW_HEIGHT);
		this.scroll.onChange(() => this.refresh());
		this.scrollbar = new Scrollbar(viewport, this.scroll);
		this.wheel = attachWheel(scroller, this.scroll);
		this.sizer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => this.layout());
		this.sizer?.observe(scroller);

		this.diffPane = el('div', 'elf-overview-scroll');
		this.diffPane.hidden = true;
		this.root = el('div', 'can-view elf-view', [toolbar, this.summary, this.overviewScroll, this.symbolsPane, this.diffPane]);
		this.symbolsPane.hidden = true;
		void this.load();
	}

	private onSearchInput(): void {
		this.filter = this.search.value.trim();
		this.searchClear.hidden = this.filter.length === 0;
		if (this.mode === 'symbols') {
			this.refetchWindow(0);
		} else {
			this.renderSections();
		}
	}

	private async load(): Promise<void> {
		let doc: ElfOpenResult;
		try {
			doc = await elfOpen(this.path);
		} catch (error) {
			this.fail(tf('elf.openFailed', basename(this.path), String(error)));
			return;
		}
		if (this.disposed) {
			void elfClose(doc.docId);
			return;
		}
		this.doc = doc;
		this.archPill.textContent = `ELF${doc.classBits} · ${doc.fileType}`;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(tf('elf.live.done', doc.sections.length.toLocaleString(), doc.symbolsTotal.toLocaleString()));
		this.renderSummary();
		this.renderSegments();
		this.renderSections();
		if (this.mode === 'symbols') this.refetchWindow(0);
	}

	private setLive(text: string): void {
		this.liveText.textContent = text;
	}

	private fail(text: string): void {
		this.failed = true;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(t('elf.live.failed'));
		this.overviewScroll.hidden = true;
		this.symbolsPane.hidden = true;
		this.summary.replaceChildren(el('div', 'can-error dbc-banner', [text]));
	}

	/** Flat KPI summary grid + stacked ROM/RAM footprint bar + dynamic libraries. */
	private renderSummary(): void {
		const doc = this.doc;
		if (!doc) return;

		const kpi = (label: string, value: string, extraClass = '', copyable = false, tooltip?: string) => {
			const valEl = el('span', `elf-sum-value${copyable ? ' elf-copyable' : ''}`, [value]);
			if (tooltip) valEl.title = tooltip;
			if (copyable && value !== '—') {
				valEl.title = tooltip ? `${tooltip} · ${t('elf.copyHint')}` : t('elf.copyHint');
				valEl.addEventListener('click', () => copyText(value, valEl));
			}
			return el('div', `elf-sum-row elf-kpi${extraClass ? ` ${extraClass}` : ''}`, [
				el('span', 'elf-sum-label', [label]),
				valEl,
			]);
		};

		const grid = el('div', 'elf-kpi-grid', [
			kpi(t('elf.sum.machine'), doc.machineName),
			kpi(t('elf.sum.class'), `${doc.classBits}-bit ${doc.littleEndian ? 'LE' : 'BE'}`),
			kpi(t('elf.sum.type'), doc.fileType),
			kpi(t('elf.sum.entry'), hexAddr(doc.entry), '', true),
			kpi(t('elf.sum.rom'), fmtSize(doc.romBytes), 'elf-kpi-rom', false, `${doc.romBytes.toLocaleString()} bytes`),
			kpi(t('elf.sum.ram'), fmtSize(doc.ramBytes), 'elf-kpi-ram', false, `${doc.ramBytes.toLocaleString()} bytes`),
			kpi(t('elf.sum.symbols'), doc.symbolsTotal.toLocaleString()),
			kpi(t('elf.sum.file'), fmtSize(doc.totalBytes), '', false, `${doc.totalBytes.toLocaleString()} bytes`),
		]);

		const parts: HTMLElement[] = [grid];

		const footprint = this.buildFootprintBar(doc);
		if (footprint) parts.push(footprint);

		if (doc.needed.length > 0) {
			const chips = doc.needed.map((lib) => el('span', 'elf-needed-chip', [lib]));
			parts.push(
				el('div', 'elf-sum-needed', [
					el('span', 'elf-sum-label', [t('elf.sum.needed')]),
					el('div', 'elf-needed-list', chips),
				])
			);
		}
		this.summary.replaceChildren(...parts);
	}

	private buildFootprintBar(doc: ElfOpenResult): HTMLElement | null {
		let execBytes = 0;
		let roBytes = 0;
		let dataBytes = 0;
		let bssBytes = 0;
		for (const s of doc.sections) {
			if (!s.alloc || s.size === 0) continue;
			if (!s.write) {
				if (s.exec) execBytes += s.size;
				else roBytes += s.size;
			} else {
				if (s.kind === 'NOBITS') bssBytes += s.size;
				else dataBytes += s.size;
			}
		}
		const total = execBytes + roBytes + dataBytes + bssBytes;
		if (total === 0) return null;

		const buckets = [
			{ name: 'Code (.text)', bytes: execBytes, cls: 'elf-fp-text' },
			{ name: 'RO Data', bytes: roBytes, cls: 'elf-fp-ro' },
			{ name: 'RW Data', bytes: dataBytes, cls: 'elf-fp-data' },
			{ name: 'BSS (Zero-init)', bytes: bssBytes, cls: 'elf-fp-bss' },
		].filter((b) => b.bytes > 0);

		const bar = el(
			'div',
			'elf-footprint-bar',
			buckets.map((b) => {
				const seg = el('div', `elf-fp-seg ${b.cls}`);
				const pct = (b.bytes / total) * 100;
				seg.style.width = `${pct.toFixed(2)}%`;
				seg.title = `${b.name}: ${fmtSize(b.bytes)} (${pct.toFixed(1)}%)`;
				return seg;
			})
		);

		const legend = el(
			'div',
			'elf-footprint-legend',
			buckets.map((b) => {
				const pct = ((b.bytes / total) * 100).toFixed(1);
				return el('span', 'elf-fp-item', [
					el('span', `elf-fp-dot ${b.cls}`),
					el('span', 'elf-fp-name', [b.name]),
					`${fmtSize(b.bytes)} (${pct}%)`,
				]);
			})
		);

		return el('div', 'elf-footprint', [
			el('div', 'elf-footprint-head', [
				el('span', 'elf-footprint-title', [t('elf.footprint.title')]),
				el('span', 'elf-footprint-total', [`${fmtSize(total)} (${total.toLocaleString()} B)`]),
			]),
			bar,
			legend,
		]);
	}

	private renderSegments(): void {
		const doc = this.doc;
		if (!doc || doc.segments.length === 0) {
			this.segmentsPane.hidden = true;
			return;
		}
		this.segmentsPane.hidden = this.mode !== 'sections';
		this.segmentsPane.classList.toggle('collapsed', this.segmentsCollapsed);

		const toggleBtn = el('button', 'elf-card-toggle', [
			icon(this.segmentsCollapsed ? 'chevron-right' : 'chevron-down'),
			t('elf.segments'),
		]) as HTMLButtonElement;
		toggleBtn.type = 'button';
		toggleBtn.addEventListener('click', () => {
			this.segmentsCollapsed = !this.segmentsCollapsed;
			this.segmentsPane.classList.toggle('collapsed', this.segmentsCollapsed);
			const ic = toggleBtn.querySelector('.codicon');
			if (ic) ic.className = `codicon codicon-${this.segmentsCollapsed ? 'chevron-right' : 'chevron-down'}`;
		});
		const cardHead = el('div', 'elf-card-head', [
			toggleBtn,
			el('span', 'elf-count-badge', [String(doc.segments.length)]),
		]);

		const maxMem = Math.max(1, ...doc.segments.map((s) => s.memBytes));
		const head = el('div', 'elf-t-head elf-seg-head', [
			el('span', 'elf-hcell elf-c-kind', [t('elf.seg.kind')]),
			el('span', 'elf-hcell elf-c-flags', [t('elf.col.flags')]),
			el('span', 'elf-hcell elf-c-offset', [t('elf.seg.offset')]),
			el('span', 'elf-hcell elf-c-vaddr', [t('elf.seg.vaddr')]),
			el('span', 'elf-hcell elf-c-file elf-num', [t('elf.seg.file')]),
			el('span', 'elf-hcell elf-c-mem elf-num', [t('elf.seg.mem')]),
		]);

		const rows = doc.segments.map((s) => {
			const flagBadges = s.flags
				? Array.from(s.flags).map((ch) => el('span', `elf-badge elf-badge-flag elf-flag-${ch.toLowerCase()}`, [ch]))
				: ['—'];
			const memPct = Math.min(100, (s.memBytes / maxMem) * 100);
			const memCell = el('span', `elf-cell elf-mono elf-num elf-size-cell${s.flags.includes('W') ? ' elf-size-ram' : ''}`, [
				fmtSize(s.memBytes),
			]);
			memCell.style.setProperty('--elf-pct', `${memPct.toFixed(1)}%`);
			memCell.title = `${s.memBytes.toLocaleString()} bytes`;

			const vaddrCell = el('span', 'elf-cell elf-mono elf-c-vaddr elf-copyable', [hexAddr(s.vaddr)]);
			if (s.vaddr !== 0) {
				vaddrCell.title = t('elf.copyHint');
				vaddrCell.addEventListener('click', () => copyText(hexAddr(s.vaddr), vaddrCell));
			}

			return el('div', 'elf-t-row elf-seg-row', [
				el('span', 'elf-cell elf-c-kind', [el('span', 'elf-badge', [s.kind])]),
				el('span', 'elf-cell elf-c-flags elf-flag-group', flagBadges),
				el('span', 'elf-cell elf-mono elf-c-offset', [hexAddr(s.offset)]),
				vaddrCell,
				el('span', 'elf-cell elf-mono elf-num elf-c-file', [fmtSize(s.fileBytes)]),
				memCell,
			]);
		});

		const body = el('div', 'elf-seg-body elf-t-body', [head, ...rows]);
		this.segmentsPane.replaceChildren(cardHead, body);
	}

	private renderSections(): void {
		const doc = this.doc;
		if (!doc) return;
		if (doc.sections.length === 0) {
			this.sectionsPane.replaceChildren(el('div', 'dbc-capped elf-empty-row', [t('elf.sections.empty')]));
			return;
		}

		const q = this.mode === 'sections' ? this.filter.toLowerCase() : '';
		const filtered = doc.sections
			.map((sec, index) => ({ sec, index }))
			.filter(({ sec }) => {
				if (this.sectionFilter === 'alloc' && !sec.alloc) return false;
				if (this.sectionFilter === 'rom' && (!sec.alloc || sec.write)) return false;
				if (this.sectionFilter === 'ram' && (!sec.alloc || !sec.write)) return false;
				if (this.sectionFilter === 'exec' && !sec.exec) return false;
				if (q && !sec.name.toLowerCase().includes(q) && !sec.kind.toLowerCase().includes(q)) return false;
				return true;
			});

		const { key, desc } = this.sectionSort;
		const dir = desc ? -1 : 1;
		filtered.sort((a, b) => {
			if (key === 'index') return (a.index - b.index) * dir;
			if (key === 'name') return a.sec.name.localeCompare(b.sec.name) * dir;
			if (key === 'kind') return a.sec.kind.localeCompare(b.sec.kind) * dir;
			if (key === 'addr') return (a.sec.addr - b.sec.addr) * dir;
			if (key === 'offset') return (a.sec.offset - b.sec.offset) * dir;
			return (a.sec.size - b.sec.size) * dir;
		});

		const filterSpecs: { id: SectionFilter; label: string }[] = [
			{ id: 'all', label: t('elf.filter.all') },
			{ id: 'alloc', label: t('elf.filter.alloc') },
			{ id: 'rom', label: t('elf.filter.rom') },
			{ id: 'ram', label: t('elf.filter.ram') },
			{ id: 'exec', label: t('elf.filter.exec') },
		];
		const filterPills = el(
			'div',
			'elf-filter-pills',
			filterSpecs.map((f) => {
				const btn = el('button', `elf-pill${this.sectionFilter === f.id ? ' active' : ''}`, [f.label]) as HTMLButtonElement;
				btn.type = 'button';
				btn.addEventListener('click', () => {
					this.sectionFilter = f.id;
					this.renderSections();
				});
				return btn;
			})
		);

		const countText =
			filtered.length === doc.sections.length
				? String(doc.sections.length)
				: `${filtered.length} / ${doc.sections.length}`;
		const cardHead = el('div', 'elf-card-head', [
			el('span', 'elf-card-title', [t('elf.sections')]),
			el('span', 'elf-count-badge', [countText]),
			filterPills,
		]);

		const sortHeader = (label: string, sortKey: SectionSortKey, extraCls = '') => {
			const isSorted = this.sectionSort.key === sortKey;
			const arrow = isSorted ? (this.sectionSort.desc ? ' ↓' : ' ↑') : '';
			const btn = el('button', `elf-hcell elf-sortable${isSorted ? ' sorted' : ''}${extraCls ? ` ${extraCls}` : ''}`, [
				`${label}${arrow}`,
			]) as HTMLButtonElement;
			btn.type = 'button';
			btn.addEventListener('click', () => {
				if (this.sectionSort.key === sortKey) {
					this.sectionSort.desc = !this.sectionSort.desc;
				} else {
					this.sectionSort = { key: sortKey, desc: sortKey === 'size' };
				}
				this.renderSections();
			});
			return btn;
		};

		const secHead = el('div', 'elf-t-head elf-sec-head', [
			sortHeader(t('elf.col.name'), 'name', 'elf-a-name-h'),
			sortHeader(t('elf.col.kind'), 'kind', 'elf-a-kind'),
			sortHeader(t('elf.col.addr'), 'addr', 'elf-a-addr'),
			sortHeader(t('elf.col.offset'), 'offset', 'elf-a-offset'),
			sortHeader(t('elf.col.size'), 'size', 'elf-a-size elf-num'),
			el('span', 'elf-hcell elf-a-flags', [t('elf.col.flags')]),
		]);

		const maxSize = Math.max(1, ...doc.sections.map((s) => s.size));
		const rows: HTMLElement[] =
			filtered.length === 0
				? [el('div', 'elf-empty-row', [t('elf.sections.noMatch')])]
				: filtered.map(({ sec }) => this.renderSectionRow(sec, maxSize));

		const secBody = el('div', 'elf-t-body', rows);
		this.sectionsPane.replaceChildren(cardHead, secHead, secBody);
	}

	private renderSectionRow(s: ElfSection, maxSize: number): HTMLElement {
		let dotCls = '';
		if (s.alloc) {
			if (s.write) dotCls = s.kind === 'NOBITS' ? ' sec-bss' : ' sec-rw';
			else dotCls = s.exec ? ' sec-exec' : ' sec-ro';
		}

		const nameEl = el('span', `elf-cell elf-a-name${dotCls}`, [s.name || '—']);
		nameEl.title = s.name || '—';

		const kindCls = s.kind === 'NOBITS' ? ' elf-kind-nobits' : s.kind === 'PROGBITS' ? ' elf-kind-progbits' : '';
		const kindEl = el('span', 'elf-cell elf-a-kind', [el('span', `elf-badge${kindCls}`, [s.kind])]);

		const addrStr = hexAddr(s.addr);
		const addrEl = el('span', `elf-cell elf-mono elf-a-addr${s.addr !== 0 ? ' elf-copyable' : ''}`, [addrStr]);
		if (s.addr !== 0) {
			addrEl.title = t('elf.copyHint');
			addrEl.addEventListener('click', () => copyText(addrStr, addrEl));
		}

		const offEl = el('span', 'elf-cell elf-mono elf-a-offset', [hexAddr(s.offset)]);

		const pct = Math.min(100, (s.size / maxSize) * 100);
		const sizeEl = el('span', `elf-cell elf-mono elf-num elf-a-size elf-size-cell${s.write && s.alloc ? ' elf-size-ram' : ''}`, [
			fmtSize(s.size),
		]);
		sizeEl.style.setProperty('--elf-pct', `${pct.toFixed(1)}%`);
		sizeEl.title = `${s.size.toLocaleString()} bytes`;

		const flags: HTMLElement[] = [];
		if (s.alloc) flags.push(el('span', 'elf-badge elf-badge-flag elf-flag-a', ['A']));
		if (s.write) flags.push(el('span', 'elf-badge elf-badge-flag elf-flag-w', ['W']));
		if (s.exec) flags.push(el('span', 'elf-badge elf-badge-flag elf-flag-x', ['X']));
		const flagsEl = el('span', 'elf-cell elf-a-flags elf-flag-group', flags.length > 0 ? flags : ['—']);

		return el('div', 'elf-t-row elf-sec-row', [nameEl, kindEl, addrEl, offEl, sizeEl, flagsEl]);
	}

	/* ---------- modes ---------- */

	private setMode(mode: 'sections' | 'symbols' | 'diff'): void {
		if (this.mode === mode) return;
		this.mode = mode;
		this.syncChips();
		const inSections = mode === 'sections';
		const inSymbols = mode === 'symbols';
		const inDiff = mode === 'diff';
		this.overviewScroll.hidden = !inSections;
		this.segmentsPane.hidden = !inSections || !this.doc || this.doc.segments.length === 0;
		this.sectionsPane.hidden = !inSections;
		this.symbolsPane.hidden = !inSymbols;
		this.diffPane.hidden = !inDiff;
		this.search.placeholder = inSections ? t('elf.search.sections') : t('elf.search');
		if (inSymbols) {
			this.refetchWindow(0);
			this.layout();
		} else if (inSections) {
			this.renderSections();
		} else {
			this.renderDiff();
		}
	}

	private syncChips(): void {
		this.sectionsChip.classList.toggle('can-chip-on', this.mode === 'sections');
		this.sectionsChip.setAttribute('aria-pressed', String(this.mode === 'sections'));
		this.symbolsChip.classList.toggle('can-chip-on', this.mode === 'symbols');
		this.symbolsChip.setAttribute('aria-pressed', String(this.mode === 'symbols'));
		this.diffChip.classList.toggle('can-chip-on', this.mode === 'diff');
		this.diffChip.setAttribute('aria-pressed', String(this.mode === 'diff'));
	}

	private async exportSectionsCsv(): Promise<void> {
		if (!this.doc) return;
		const rows = [
			'name,kind,addr,offset,size,alloc,write,exec',
			...this.doc.sections.map((s) =>
				`"${s.name.replace(/"/g, '""')}",${s.kind},0x${s.addr.toString(16)},0x${s.offset.toString(16)},${s.size},${s.alloc},${s.write},${s.exec}`
			)
		];
		await writeText(rows.join('\n')).then(() => notify('info', 'ELF sections CSV copied to clipboard.'), () => undefined);
	}

	private async pickAndCompareElf(): Promise<void> {
		const picked = await openDialog({
			title: 'Select ELF binary to compare against',
			multiple: false,
			filters: [{ name: 'ELF Binaries', extensions: ['elf', 'axf', 'out', 'so', 'o', 'bin'] }]
		}).catch(() => null);
		const otherPath = typeof picked === 'string' ? picked : null;
		if (!otherPath || this.disposed) return;
		this.setMode('diff');
		this.diffPane.replaceChildren(el('div', 'elf-card', [el('div', 'elf-empty-row', ['Computing ELF diff…'])]));
		try {
			const diff = await elfDiff(this.path, otherPath);
			if (this.disposed) return;
			this.diffResult = { otherPath, diff };
			this.renderDiff();
		} catch (err) {
			if (this.disposed) return;
			this.diffPane.replaceChildren(el('div', 'can-error dbc-banner', [String(err)]));
		}
	}

	private renderDiff(): void {
		if (!this.diffResult) {
			this.diffPane.replaceChildren(el('div', 'elf-card', [el('div', 'elf-empty-row', ['Click Compare… to select another ELF binary.'])]));
			return;
		}
		const { otherPath, diff } = this.diffResult;
		const fmtDelta = (d: number) => `${d > 0 ? '+' : d < 0 ? '-' : ''}${fmtSize(Math.abs(d))} (${d >= 0 ? '+' : ''}${d} B)`;
		const header = el('div', 'elf-card', [
			el('div', 'elf-card-head', [
				el('span', 'elf-card-title', [`ELF Diff: ${basename(this.path)} → ${basename(otherPath)}`])
			]),
			el('div', 'elf-kpi-grid', [
				el('div', 'elf-sum-row elf-kpi', [el('span', 'elf-sum-label', ['ROM Delta']), el('span', 'elf-sum-value', [fmtDelta(diff.romDelta)])]),
				el('div', 'elf-sum-row elf-kpi', [el('span', 'elf-sum-label', ['RAM Delta']), el('span', 'elf-sum-value', [fmtDelta(diff.ramDelta)])]),
				el('div', 'elf-sum-row elf-kpi', [el('span', 'elf-sum-label', ['File Delta']), el('span', 'elf-sum-value', [fmtDelta(diff.totalDelta)])])
			])
		]);
		const secRows = diff.sections.length === 0
			? [el('div', 'elf-empty-row', ['No section size changes.'])]
			: diff.sections.map((s) => el('div', 'elf-t-row elf-sec-row', [
				el('span', 'elf-cell elf-a-name', [s.name]),
				el('span', 'elf-cell elf-mono elf-num', [fmtSize(s.leftSize)]),
				el('span', 'elf-cell elf-mono elf-num', [fmtSize(s.rightSize)]),
				el('span', 'elf-cell elf-mono elf-num', [fmtDelta(s.delta)])
			]));
		const secCard = el('div', 'elf-card', [
			el('div', 'elf-card-head', [el('span', 'elf-card-title', [`Changed Sections (${diff.sections.length})`])]),
			el('div', 'elf-t-body', secRows)
		]);
		const symRows = diff.symbols.length === 0
			? [el('div', 'elf-empty-row', ['No symbol size changes.'])]
			: diff.symbols.slice(0, 200).map((s) => el('div', 'elf-t-row elf-sym-row', [
				el('span', 'elf-cell elf-b-name', [s.name]),
				el('span', 'elf-cell elf-b-kind', [el('span', 'elf-badge', [s.kind])]),
				el('span', 'elf-cell elf-mono elf-num', [fmtSize(s.leftSize)]),
				el('span', 'elf-cell elf-mono elf-num', [fmtSize(s.rightSize)]),
				el('span', 'elf-cell elf-mono elf-num', [fmtDelta(s.delta)])
			]));
		const symCard = el('div', 'elf-card', [
			el('div', 'elf-card-head', [el('span', 'elf-card-title', [`Changed Symbols (${diff.symbols.length})`])]),
			el('div', 'elf-t-body', symRows)
		]);
		this.diffPane.replaceChildren(header, secCard, symCard);
	}

	/* ---------- the symbol table ---------- */

	private layout(): void {
		const scroller = this.symbolsPane.querySelector('.elf-sym-scroll') as HTMLElement | null;
		if (scroller) this.scroll.setViewport(scroller.clientHeight);
		this.refresh();
	}

	/** A new filter (or first show): clear the window, restart at the top. */
	private refetchWindow(top: number): void {
		this.fetchGen++;
		this.cache.forEach((node) => node.remove());
		this.cache.clear();
		this.fetching.clear();
		this.fetchInFlight = false;
		this.refetch = false;
		this.rowCount = 0;
		this.topSymbolSize = 0;
		this.scroll.setRowCount(0);
		this.scroll.setTop(top);
		this.refresh();
	}

	private refresh(): void {
		const doc = this.doc;
		if (!doc || this.disposed || this.failed || this.mode !== 'symbols') return;
		for (const [index, node] of this.cache) node.style.top = `${this.scroll.rowTop(index)}px`;
		let { first, last } = this.scroll.visibleRange(OVERSCAN);
		if (last < first && this.rowCount === 0) {
			first = 0;
			last = Math.max(OVERSCAN, Math.ceil(this.scroll.visibleLines) + OVERSCAN) - 1;
		}
		this.windowFirst = first;
		this.windowLast = last;
		const wanted: number[] = [];
		for (let index = first; index <= last; index++) {
			if (!this.cache.has(index) && !this.fetching.has(index)) wanted.push(index);
		}
		for (const [index, node] of this.cache) {
			if (index < first - OVERSCAN * 2 || index > last + OVERSCAN * 2) {
				node.remove();
				this.cache.delete(index);
			}
		}
		if (wanted.length === 0) return;
		if (this.fetchInFlight) {
			this.refetch = true;
			return;
		}
		const start = wanted[0]!;
		const end = Math.min(wanted[wanted.length - 1]! + 1, start + MAX_WINDOW);
		for (let index = start; index < end; index++) this.fetching.add(index);
		this.fetchInFlight = true;
		const docId = doc.docId;
		const gen = this.fetchGen;
		elfSymbols(docId, start, end, this.filter === '' ? null : this.filter)
			.then((answer) => {
				if (gen !== this.fetchGen) return;
				this.fetchInFlight = false;
				if (!this.disposed && this.doc?.docId === docId) {
					if (start === 0 && answer.lines.length > 0 && this.topSymbolSize === 0) {
						this.topSymbolSize = Math.max(1, answer.lines[0]!.size);
					}
					if (answer.total !== this.rowCount) {
						this.rowCount = answer.total;
						this.scroll.setRowCount(answer.total);
						this.symCountBadge.textContent = answer.total.toLocaleString();
					}
					for (let index = start; index < end; index++) this.fetching.delete(index);
					answer.lines.forEach((line, offset) => {
						const index = start + offset;
						if (index < this.windowFirst || index > this.windowLast) return;
						if (this.cache.has(index)) return;
						const row = this.renderSymbolRow(index, line);
						this.cache.set(index, row);
						this.place(row, index);
					});
					const empty = this.symbolsPane.querySelector('.elf-sym-empty') as HTMLElement | null;
					if (empty) empty.hidden = answer.total > 0;
				}
				if (this.refetch) {
					this.refetch = false;
					this.refresh();
				}
			})
			.catch((error) => {
				if (gen !== this.fetchGen) return;
				this.fetchInFlight = false;
				this.refetch = false;
				for (let index = start; index < end; index++) this.fetching.delete(index);
				if (!this.disposed) this.fail(String(error));
			});
	}

	private place(row: HTMLElement, index: number): void {
		row.style.top = `${this.scroll.rowTop(index)}px`;
		const key = (n: HTMLElement) => Number(n.dataset.row);
		let after: HTMLElement | null = null;
		for (const n of Array.from(this.symRows.children) as HTMLElement[]) {
			if (key(n) > index) {
				after = n;
				break;
			}
		}
		this.symRows.insertBefore(row, after);
	}

	private renderSymbolRow(index: number, line: ElfSymbolLine): HTMLElement {
		const nameStr = line.name || '—';
		const nameEl = el('span', 'elf-cell elf-b-name elf-copyable', [nameStr]);
		nameEl.title = `${nameStr} · ${t('elf.copyHint')}`;
		nameEl.addEventListener('click', () => copyText(nameStr, nameEl));

		const addrStr = hexAddr(line.value);
		const addrEl = el('span', `elf-cell elf-mono elf-b-addr${line.value !== 0 ? ' elf-copyable' : ''}`, [addrStr]);
		if (line.value !== 0) {
			addrEl.title = t('elf.copyHint');
			addrEl.addEventListener('click', () => copyText(addrStr, addrEl));
		}

		const denom = this.topSymbolSize > 0 ? this.topSymbolSize : Math.max(1, line.size);
		const pct = Math.min(100, (line.size / denom) * 100);
		const sizeEl = el('span', `elf-cell elf-mono elf-num elf-b-size elf-size-cell${line.kind === 'object' ? ' elf-size-ram' : ''}`, [
			fmtSize(line.size),
		]);
		sizeEl.style.setProperty('--elf-pct', `${pct.toFixed(1)}%`);
		sizeEl.title = `${line.size.toLocaleString()} bytes`;

		const kindCls = line.kind === 'func' ? ' elf-kind-func' : line.kind === 'object' ? ' elf-kind-object' : '';
		const bindCls = line.bind === 'global' ? ' elf-bind-global' : line.bind === 'weak' ? ' elf-bind-weak' : '';

		const row = el('div', 'elf-t-row elf-sym-row', [
			nameEl,
			addrEl,
			sizeEl,
			el('span', 'elf-cell elf-b-kind', [el('span', `elf-badge${kindCls}`, [line.kind])]),
			el('span', 'elf-cell elf-b-bind', [el('span', `elf-badge${bindCls}`, [line.bind])]),
		]);
		row.dataset.row = String(index);
		return row;
	}

	dispose(): void {
		this.disposed = true;
		this.wheel.dispose();
		this.scrollbar.dispose();
		this.sizer?.disconnect();
		if (this.doc) void elfClose(this.doc.docId);
		this.root.remove();
	}
}
