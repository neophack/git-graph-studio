// The raw CAN log view a `.blf` / `.asc` trace opens in: every frame as a row, on screen
// the moment the tab paints. The backend parse runs in the background and appends frames
// as it walks (`can_log_open`); this view polls the published count (`can_log_count`) to
// extend the row model's range (scroll/) and fetches only the visible window of rows
// (`can_log_frames`) — a multi-gigabyte log is browsable while it is still being parsed.
//
// The toolbar carries CANoe's Trace-window filters — identifiers (hex ids or `from-to`
// ranges), channel, direction and frame type — shipped to the backend on every poll and
// fetch: the filtered row space is a backend-owned match index over the same columns, so a
// filter narrows the whole log, not just the frames already on screen. Rows keep numbering
// in log order whatever the filter removed.
//
// Time reads two ways: the header's measurement start (an .asc `date` line, a BLF's
// SYSTEMTIME — the open answer carries it) shows beside the path as a date, and the chip
// next to it switches the Time column between the frames' relative seconds and their
// wall-clock absolute time (`start + t`) — every rendered row repaints in place.
//
// The view answers the space it gets (canLayout.ts): wide, the toolbar is the desktop
// row and the rows are 20px; narrow (the phone's editor page, a thin desktop column), the
// same two rows take phone heights — the command bar (the file, the live chip, ⋯) over
// the filter row, with the direction/type selects and the find/text/statistics/convert
// actions in the ⋯ bottom sheet — the rows grow to a finger's height under a coarse pointer, and a drag
// over the viewport scrolls with momentum (`attachTouchScroll`; the viewport carries
// `data-owns-gestures`, so the phone's page pager yields). The data column still scrolls
// sideways natively — a payload is never clipped or wrapped.
//
// The rest of the chrome stays out of the way: one live chip in the toolbar (frame count,
// percentage and speed while the walk runs) and two actions — "Statistics" opens the
// analysis as its own tab (the caller owns that flow), "Convert" exports the log to the
// other format. Neither blocks browsing — both run on the backend's blocking pool.

import { type CanBitTiming, type CanExtBitTiming, type CanFindResult, type CanFrameCrc, type CanFrameFilter, type CanFrameFlags, type CanLogCount, canLogClose, canLogCount, canLogFind, canLogFrames, canLogOpen, type CanOpenResult } from '../../platform/ipc/can';
import type { CanFrameLine } from '../../platform/ipc/can';
export type { CanFrameLine };

import { convertCanLog, idFilterRanges, idHex } from './canLogView';
import { CanActionSheet, CanLayout, attachCanColumnResizers, attachTouchScroll, canCoarsePointer, canMoreButton } from './canLayout';
import { attachPageKeys, attachWheel, type Disposable } from '../../scroll/input';
import { ScrollModel } from '../../scroll/model';
import { Scrollbar } from '../../scroll/scrollbar';
import { basename, el, icon } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';

/** The raw view's filter, one field per toolbar control — CANoe's Trace-window set. Sent
 *  on every poll and fetch; `null` while every control sits on its "all" default, so the
 *  unfiltered browse skips the backend's match index entirely. */
/** Fixed row height keeps the scroll math allocation-free (shell.css `.can-raw-row`). */
const ROW_HEIGHT = 20;
/** The narrow form's row height under a coarse pointer — a finger's target; a narrow
 *  desktop window (a fine pointer) keeps the precise rows. */
const ROW_HEIGHT_TOUCH = 30;
/** Rows kept rendered above and below the viewport, so small scrolls don't flash empty. */
const OVERSCAN = 10;
/** Rows per backend fetch (viewport + overscan), bounded so one response stays small. */
const MAX_WINDOW = 500;
/** How often the view asks the background walk how far it has come. */
const POLL_MS = 400;

/** The "Type" column's badge: what kind of frame the row carries. CAN, CAN FD, BRS and
 *  ESI are the protocol's own acronyms — Latin in both display languages. */
function typeBadge(line: CanFrameLine): HTMLElement {
	if (line.error) return el('span', 'can-raw-type can-badge can-badge-err', [t('can.raw.kindError')]);
	if (line.remote) return el('span', 'can-raw-type can-badge can-badge-rmt', [t('can.raw.kindRemote')]);
	if (line.fd) {
		const text = 'CAN FD' + (line.brs ? ' BRS' : '') + (line.esi ? ' ESI' : '');
		return el('span', 'can-raw-type can-badge can-badge-fd', [text]);
	}
	return el('span', 'can-raw-type can-badge can-badge-can', ['CAN']);
}

/** `1234567` → `1,234,567`; a rate is compacted to `812k` / `1.2M` for the live chip. */
function compact(value: number): string {
	if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}M`;
	if (value >= 1_000) return `${Math.round(value / 1_000)}k`;
	return String(Math.round(value));
}

/** A frame's absolute time: the log's wall-clock start plus the frame's own t, as the
 *  local clock reads it. `cell` is the Time column's `HH:MM:SS.mmm`; `full` carries the
 *  date too (`yyyy-MM-dd HH:MM:SS.mmm`) — the cell tooltip and the start chip's text. */
export function absTimeParts(startS: number, tS: number): { cell: string; full: string } {
	const d = new Date((startS + tS) * 1000);
	const pad = (value: number, width: number) => String(value).padStart(width, '0');
	const cell = `${pad(d.getHours(), 2)}:${pad(d.getMinutes(), 2)}:${pad(d.getSeconds(), 2)}.${pad(d.getMilliseconds(), 3)}`;
	return { cell, full: `${d.getFullYear()}-${pad(d.getMonth() + 1, 2)}-${pad(d.getDate(), 2)} ${cell}` };
}

/** The start chip's text: the log's own measurement start. */
export function formatCanStart(startS: number): string {
	return absTimeParts(startS, 0).full;
}

/** One `<option>` with its value — the filter selects' shared builder. */
function selectOption(value: string, label: string): HTMLOptionElement {
	const option = el('option', undefined, [label]) as HTMLOptionElement;
	option.value = value;
	return option;
}

function formatHex(value: number, minDigits: number): string {
	return '0x' + (value >>> 0).toString(16).toUpperCase().padStart(minDigits, '0');
}

function formatBitrate(bps?: number): string {
	if (bps === undefined) return '';
	if (bps >= 1_000_000 && bps % 100_000 === 0) return `${(bps / 1_000_000).toFixed(bps % 1_000_000 === 0 ? 0 : 1)} Mbps`;
	if (bps >= 1_000) return `${bps % 1_000 === 0 ? bps / 1_000 : (bps / 1_000).toFixed(1)} kbps`;
	return `${bps} bps`;
}

function formatDurationNs(ns: number): string {
	if (ns >= 1_000_000) return `${ns.toLocaleString()} ns (${(ns / 1_000_000).toFixed(3)} ms)`;
	if (ns >= 1_000) return `${ns.toLocaleString()} ns (${(ns / 1_000).toFixed(3)} µs)`;
	return `${ns.toLocaleString()} ns`;
}

function formatFlagsNode(flags: CanFrameFlags): HTMLElement {
	const parts: (HTMLElement | string)[] = [el('span', 'can-raw-detail-hex', [formatHex(flags.raw, 6)])];
	const labels: [boolean, string][] = [
		[flags.fdf, 'FDF'],
		[flags.brs, 'BRS'],
		[flags.esi, 'ESI'],
		[flags.burst, 'Burst'],
		[flags.nerr, 'NERR'],
		[flags.highVoltageWakeup, 'HVW'],
		[flags.remote, 'RTR'],
		[flags.txAck, 'TxAck'],
		[flags.txReq, 'TxReq'],
		[flags.srr, 'SRR'],
		[flags.r0, 'R0'],
		[flags.r1, 'R1'],
		[flags.singleShotFailed, 'SingleShotFailed'],
		[flags.singleShotDisturbed, 'SingleShotDisturbed']
	];
	for (const [on, label] of labels) {
		if (on) parts.push(el('span', 'can-raw-flag-chip', [label]));
	}
	if (flags.internalFlags !== 0) {
		parts.push(el('span', 'can-raw-flag-chip', [`Internal=0x${flags.internalFlags.toString(16).toUpperCase()}`]));
	}
	return el('span', 'can-raw-detail-flags', parts);
}

function formatCrcText(crc: CanFrameCrc): string {
	const mode = crc.isoFormat
		? `ISO CAN FD, StuffCount=${crc.stuffCount ?? 0}, Parity=${crc.stuffCountParity ? 1 : 0}`
		: 'non-ISO / Classic';
	return `${formatHex(crc.value, 4)} (${mode}) [raw ${formatHex(crc.raw, 8)}]`;
}

function formatBitTimingText(btr: CanBitTiming): string {
	const rate = formatBitrate(btr.bitrateBps);
	const prefix = rate ? `${rate} · ` : '';
	return `${prefix}${btr.quartzMhz} MHz · Prescaler ${btr.prescaler} · BTL ${btr.btlCycles} · SP ${btr.samplingPointPct}% [raw ${formatHex(btr.raw, 8)}]`;
}

function formatExtBitTimingText(btr: CanExtBitTiming): string {
	const rate = formatBitrate(btr.bitrateBps);
	const prefix = rate ? `${rate} · ` : '';
	const clk = btr.quartzMhz !== undefined ? `${btr.quartzMhz} MHz (code ${btr.quartzCode})` : `Quartz code ${btr.quartzCode}`;
	return `${prefix}${clk} · Prescaler ${btr.prescaler} · TSEG1 ${btr.tseg1} · TSEG2 ${btr.tseg2} · BTL ${btr.btlCycles} · SP ${btr.samplingPointPct.toFixed(1)}% [raw ${formatHex(btr.raw, 8)}]`;
}

export interface CanRawViewOptions {
	/** "Statistics" opens the analysis tab for the same file (the caller owns the tabs). */
	onAnalyze?: () => void;
	/** "Text" swaps this tab to the log's plain text form, editable (the caller owns the
	 * editor swap — a giant log cannot become a CodeMirror document). */
	onEditText?: () => void;
}

export class CanRawView {
	readonly root: HTMLElement;
	private readonly scroller: HTMLElement;
	private readonly rows: HTMLElement;
	/** The viewport's position over the parsed frames (scroll/model.ts). */
	readonly scroll: ScrollModel;
	private readonly scrollbar: Scrollbar;
	private readonly sizer: ResizeObserver | null;
	private readonly live: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly liveDot: HTMLElement;
	private readonly progress: HTMLElement;
	private readonly progressFill: HTMLElement;
	private readonly banner: HTMLElement;
	/** The toolbar's two rows — the sheet's controls come home to their own row. */
	private readonly mainBar: HTMLElement;
	private readonly filtersBar: HTMLElement;
	/** The measurement start the log's header stated (a `date` line / the BLF SYSTEMTIME):
	 *  the chip after the path shows it, and the Time column can render each frame's
	 *  absolute time as `start + t`. `null` (no date in the header) keeps the view
	 *  relative-only — the toggle then sits disabled with the reason in its tooltip. */
	private readonly startChip: HTMLElement;
	private readonly startLabel: HTMLElement;
	private readonly timeChip: HTMLButtonElement;
	private startS: number | null = null;
	private absTime = false;
	private readonly idBox: HTMLInputElement;
	private readonly channelSelect: HTMLSelectElement;
	private readonly dirSelect: HTMLSelectElement;
	private readonly kindSelect: HTMLSelectElement;
	/** The quick-filter chips (the selects' common one-tap states) and the ⊘ that clears
	 *  the whole filter — the group living in the space the identifier box gave back. */
	private readonly quickBar: HTMLElement;
	private readonly clearChip: HTMLButtonElement;
	private readonly quickChips: { chip: HTMLButtonElement; select: HTMLSelectElement; value: string }[] = [];
	/** The toolbar's actions — the ⋯ sheet's rows drive these buttons themselves. */
	private readonly findButton: HTMLButtonElement;
	private readonly textButton: HTMLButtonElement;
	private readonly analyzeButton: HTMLButtonElement;
	private readonly convertButton: HTMLButtonElement;
	/** "No frames match the filter" across the viewport when a filter leaves nothing. */
	private readonly emptyHint: HTMLElement;
	private doc: CanOpenResult | null = null;
	/** The frame count the backend has published so far — the raw parse progress. */
	private parsed = 0;
	/** The row count the scroll model spans: `matched` while a filter is on, else `parsed`. */
	private rowCount = 0;
	/** The filter the next poll and fetch carry; null while the bar sits on its defaults. */
	private filter: CanFrameFilter | null = null;
	/** Bumped on every filter change: a fetch that lands from the row space before the
	 *  change would place its rows at meaningless offsets, so it is aged out. */
	private fetchGen = 0;
	/** The find bar over the viewport's top right (the shared `.cm-find-widget` look):
	 *  search only — a trace is a measurement, nothing in it is replaced. */
	private readonly findBar: HTMLElement;
	private readonly findBox: HTMLInputElement;
	private readonly findCount: HTMLElement;
	/** The find's hit positions in the current row space (capped by the backend), the true
	 *  total behind them, and the current hit's index into the list. */
	private hits: number[] = [];
	private hitTotal = 0;
	private hitsCapped = false;
	private hitIndex = -1;
	/** The hits as a set, so a row can test itself as it renders. */
	private hitSet: Set<number> = new Set();
	/** Every find bumps this; an answer whose generation is stale is dropped. */
	private findGen = 0;
	private findTimer: number | null = null;
	/** The visible window the last refresh computed — what a landing fetch checks itself
	 *  against before placing rows. */
	private windowFirst = 0;
	private windowLast = Infinity;
	private done = false;
	private failed = false;
	/** The previous poll's reading, so the live chip can show the walk's speed. */
	private mark: { at: number; parsed: number } | null = null;
	/** Row cache, 0-based frame index → rendered row element. Frames are append-only, so a
	 * cached row never goes stale; far-scrolled rows are dropped to bound the DOM. */
	private cache = new Map<number, HTMLElement>();
	private lineCache = new Map<number, CanFrameLine>();
	private readonly detailPanel: HTMLElement;
	private readonly nameToggle: HTMLLabelElement;
	private readonly nameCheck: HTMLInputElement;
	private readonly colResizers: { refresh(): void };
	private hasNames = false;
	private showNames = false;
	private selectedIndex: number | null = null;
	private fetching = new Set<number>();
	/** One `can_log_frames` request in flight at a time. A fast drag (or a poll tick landing
	 *  mid-drag) fires a refresh per scroll event; letting each issue its own fetch piles
	 *  overlapping requests onto the backend — exactly while its CPU is busiest with the walk
	 *  — so later ones queue up and the view sits blank until parsing lets the backlog drain.
	 *  A later refresh while one is pending just marks `refetch`, and the landing fetch picks
	 *  up whatever the viewport still wants. */
	private fetchInFlight = false;
	private refetch = false;
	private timer: number | null = null;
	private disposed = false;
	/** The wheel and the page keys over the scroller (scroll/input.ts), disposed with the view. */
	private readonly wheel: Disposable;
	private readonly pageKeys: Disposable;
	/** A finger's drag over the viewport (canLayout.ts) — the touch half the wheel serves. */
	private readonly touchScroll: Disposable;
	/** The wide/narrow watch: the app-bar toolbar, the sheet's membership and the row
	 *  heights follow it. */
	readonly form: CanLayout;
	/** The narrow form's ⋯ sheet: the direction and type selects (their own live nodes)
	 *  over the find/text/statistics/convert actions. */
	private readonly sheet: CanActionSheet;

	constructor(private path: string, options: CanRawViewOptions = {}) {
		this.analyzeButton = el('button', 'button secondary can-analyze', [icon('pulse'), ` ${t('can.raw.statistics')}`]) as HTMLButtonElement;
		this.analyzeButton.title = t('can.raw.statistics.title');
		this.analyzeButton.addEventListener('click', () => options.onAnalyze?.());
		this.convertButton = el('button', 'button secondary can-convert', [icon('save-as'), ` ${t('can.convert')}`]) as HTMLButtonElement;
		this.convertButton.title = t('can.convert.title');
		this.convertButton.addEventListener('click', () => {
			this.convertButton.disabled = true;
			void convertCanLog(this.path, null, (text) => this.setLive(text)).finally(() => (this.convertButton.disabled = false));
		});
		this.liveDot = el('span', 'can-live-dot');
		this.liveText = el('span', 'can-live-text', [t('can.live.opening')]);
		this.live = el('span', 'can-live can-live-parsing', [this.liveDot, this.liveText]);
		this.progressFill = el('i');
		this.progress = el('div', 'can-progress', [this.progressFill]);
		// A `.blf` is binary: the form its button swaps to is the hex editor; an `.asc` is
		// text and really does switch to the text editor.
		const binaryLog = /\.blf$/i.test(path);
		this.textButton = el('button', 'button secondary can-text', [icon(binaryLog ? 'file-binary' : 'edit'), binaryLog ? ` ${t('can.raw.hex')}` : ` ${t('can.raw.text')}`]) as HTMLButtonElement;
		this.textButton.title = binaryLog ? t('can.raw.hex.title') : t('can.raw.text.title');
		this.textButton.addEventListener('click', () => options.onEditText?.());
		// CANoe's Trace-window filter set: identifiers, channel, direction, frame type. All
		// four sit on "all" defaults, and only a non-default state makes a spec — the
		// unfiltered browse stays the backend's fast path.
		this.idBox = el('input', 'hex-search can-filter') as HTMLInputElement;
		this.idBox.type = 'search';
		this.idBox.placeholder = t('can.filter.placeholder');
		this.idBox.spellcheck = false;
		this.idBox.addEventListener('input', () => this.onFilterChange());
		this.channelSelect = el('select', 'can-channel') as HTMLSelectElement;
		this.channelSelect.title = t('can.raw.channelFilter');
		this.channelSelect.setAttribute('aria-label', t('can.raw.channelFilter'));
		this.channelSelect.append(selectOption('', t('can.channel.all')));
		this.channelSelect.addEventListener('change', () => this.onFilterChange());
		this.dirSelect = el('select', 'can-dir') as HTMLSelectElement;
		this.dirSelect.title = t('can.raw.directionFilter');
		this.dirSelect.setAttribute('aria-label', t('can.raw.directionFilter'));
		this.dirSelect.append(selectOption('all', t('can.raw.directionAll')), selectOption('rx', 'Rx'), selectOption('tx', 'Tx'));
		this.dirSelect.addEventListener('change', () => this.onFilterChange());
		this.kindSelect = el('select', 'can-type') as HTMLSelectElement;
		this.kindSelect.title = t('can.raw.kindFilter');
		this.kindSelect.setAttribute('aria-label', t('can.raw.kindFilter'));
		this.kindSelect.append(selectOption('all', t('can.raw.kindAll')), selectOption('can', 'CAN'), selectOption('canfd', 'CAN FD'), selectOption('error', t('can.raw.kindError')), selectOption('remote', t('can.raw.kindRemote')));
		this.kindSelect.addEventListener('change', () => this.onFilterChange());
		this.clearChip = el('button', 'can-chip can-chip-clear', [icon('clear-all')]) as HTMLButtonElement;
		this.clearChip.type = 'button';
		this.clearChip.title = t('can.quick.clear');
		this.clearChip.setAttribute('aria-label', t('can.quick.clear'));
		this.clearChip.addEventListener('click', () => {
			this.idBox.value = '';
			this.channelSelect.value = '';
			this.dirSelect.value = 'all';
			this.kindSelect.value = 'all';
			this.onFilterChange();
		});
		this.quickBar = el('div', 'can-quick', [
			this.quickChip('Tx', t('can.quick.tx'), this.dirSelect, 'tx'),
			this.quickChip('Rx', t('can.quick.rx'), this.dirSelect, 'rx'),
			this.quickChip('Err', t('can.quick.err'), this.kindSelect, 'error'),
			this.quickChip('FD', t('can.quick.fd'), this.kindSelect, 'canfd'),
			this.quickChip('Rmt', t('can.quick.rmt'), this.kindSelect, 'remote'),
			this.clearChip
		]);
		const pathChip = el('span', 'can-path', [this.path]);
		pathChip.title = this.path;
		// The measurement start (hidden until the open answer names one) and the Time
		// column's relative/absolute toggle beside it — the chips' vocabulary (a pressed
		// state, a title explaining both sides), not part of the filter set.
		this.startLabel = el('span');
		this.startChip = el('span', 'can-start', [icon('clock'), this.startLabel]);
		this.startChip.title = t('can.raw.start.title');
		this.startChip.hidden = true;
		this.timeChip = el('button', 'can-chip can-time-chip', [t('can.raw.time.absChip')]) as HTMLButtonElement;
		this.timeChip.type = 'button';
		this.timeChip.setAttribute('aria-pressed', 'false');
		this.timeChip.disabled = true;
		this.timeChip.addEventListener('click', () => this.toggleTimeMode());
		this.syncTimeChip();
		// The find bar's toolbar entry — Ctrl+F anywhere in the view opens it too.
		this.findButton = el('button', 'button secondary can-find-open', [icon('search')]) as HTMLButtonElement;
		this.findButton.title = t('can.raw.find.title');
		this.findButton.addEventListener('click', () => this.openFind());
		// The toolbar is two compact rows at every width (the 2026-10-19 redesign): the
		// command row (the file, the live chip, then Find / Text / Statistics / Convert at
		// the right — ⋯ alone on the narrow form, the actions adopted by its sheet) over
		// the filter row (the identifier box, the quick-filter chips, the channel,
		// direction and type selects).
		// No third row ever appears; the path truncates, the filter takes what remains,
		// and every control stays a single compact height.
		const moreButton = canMoreButton(() => this.openMoreSheet(binaryLog));
		this.mainBar = el('div', 'can-bar can-bar-main', [
			pathChip,
			this.startChip,
			this.timeChip,
			this.live,
			moreButton,
			this.findButton,
			this.textButton,
			this.analyzeButton,
			this.convertButton
		]);
		this.nameCheck = el('input', 'can-name-check') as HTMLInputElement;
		this.nameCheck.type = 'checkbox';
		this.nameCheck.checked = false;
		this.nameCheck.addEventListener('change', () => {
			this.showNames = this.nameCheck.checked;
			this.syncNameColumn();
		});
		this.nameToggle = el('label', 'can-name-toggle', [this.nameCheck, t('can.raw.showName')]) as HTMLLabelElement;
		this.nameToggle.title = t('can.raw.showName.title');
		this.nameToggle.hidden = true;
		this.filtersBar = el('div', 'can-bar can-bar-filters', [
			this.idBox,
			this.quickBar,
			this.channelSelect,
			this.dirSelect,
			this.kindSelect,
			this.nameToggle
		]);
		const toolbar = el('div', 'hex-toolbar can-toolbar', [this.mainBar, this.filtersBar]);
		const heads = [t('can.raw.col.no'), t('can.raw.col.time'), t('can.raw.col.ch'), t('can.raw.col.id'), t('can.raw.col.name'), t('can.raw.col.dir'), t('can.raw.col.type'), t('can.raw.col.dlc'), t('can.raw.col.data')];
		const headClasses = ['can-raw-no', 'can-raw-time', 'can-raw-ch', 'can-raw-id', 'can-raw-name', 'can-raw-dir', 'can-raw-type-h', 'can-raw-dlc', ''];
		const header = el('div', 'can-raw-head can-raw-grid', heads.map((head, i) => el('span', headClasses[i]!, [head])));
		const headWrap = el('div', 'can-raw-head-wrap', [header]);
		this.banner = el('div', 'can-error can-raw-banner');
		this.banner.hidden = true;
		this.scroller = el('div', 'can-raw-scroll');
		this.scroller.addEventListener('scroll', () => {
			header.style.transform = this.scroller.scrollLeft ? `translateX(${-this.scroller.scrollLeft}px)` : '';
		});
		this.rows = el('div', 'can-raw-rows');
		this.scroller.appendChild(this.rows);
		this.emptyHint = el('div', 'can-raw-empty', [t('can.raw.noMatch')]);
		this.emptyHint.hidden = true;
		const viewport = el('div', 'can-raw-viewport', [this.scroller, this.emptyHint]);
		// Search only: the query matches a frame's id or its payload bytes (hex, the way
		// the log writes them), the count is "n of m", Enter / F3 step, Escape closes —
		// no replace controls, a trace is a measurement.
		this.findBox = el('input', 'cm-find-input') as HTMLInputElement;
		this.findBox.placeholder = t('can.raw.find.placeholder');
		this.findBox.spellcheck = false;
		this.findBox.addEventListener('input', () => this.scheduleFind());
		this.findBox.addEventListener('keydown', (event) => this.findKeydown(event));
		this.findCount = el('span', 'cm-find-count');
		const findButtonIn = (name: string, title: string, run: () => void) => {
			const node = el('button', 'cm-find-btn', [icon(name)]);
			node.title = title;
			node.addEventListener('click', run);
			return node;
		};
		this.findBar = el('div', 'cm-find-widget can-find', [
			el('div', 'cm-find-row', [
				el('span', 'cm-find-spacer'),
				this.findBox,
				this.findCount,
				findButtonIn('arrow-up', t('can.raw.find.prev'), () => this.stepFind(-1)),
				findButtonIn('arrow-down', t('can.raw.find.next'), () => this.stepFind(1)),
				findButtonIn('close', t('can.raw.find.close'), () => this.closeFind())
			])
		]);
		this.findBar.hidden = true;
		viewport.appendChild(this.findBar);
		this.detailPanel = el('div', 'can-raw-detail');
		this.detailPanel.hidden = true;
		this.root = el('div', 'can-view can-raw-view', [toolbar, this.progress, headWrap, this.banner, viewport, this.detailPanel]);
		// Hide the Name column by default; users opt in via the Name checkbox when the log
		// carries symbolic message names (BLF and nameless ASC traces keep the toggle hidden).
		this.root.toggleAttribute('data-no-names', true);
		this.colResizers = attachCanColumnResizers({
			host: this.root,
			header,
			cssVar: '--can-raw-cols',
			storageKey: 'canRaw.cols',
			defaults: [64, 96, 20, 96, 140, 28, 96, 24, null],
			minWidths: [36, 56, 20, 56, 60, 24, 52, 24, 80],
			isColumnHidden: (index) => index === 4 && !this.nameColumnVisible
		});
		this.root.addEventListener('keydown', (event) => {
			if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
				event.preventDefault();
				event.stopPropagation();
				this.openFind();
			}
		});
		this.sheet = new CanActionSheet(this.root);
		this.form = new CanLayout(this.root);
		this.form.onChange((compact) => this.applyForm(compact));
		this.scroll = new ScrollModel(ROW_HEIGHT);
		this.scroll.onChange(() => this.refresh());
		this.scrollbar = new Scrollbar(viewport, this.scroll);
		this.wheel = attachWheel(this.scroller, this.scroll);
		this.pageKeys = attachPageKeys(this.scroller, this.scroll);
		this.touchScroll = attachTouchScroll(this.scroller, this.scroll);
		// The trace owns its drags: a finger over it scrolls the frames (and the data
		// column pans sideways), so the phone's page pager steps aside (swipeNav's list).
		viewport.setAttribute('data-owns-gestures', '');
		this.sizer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => this.layout());
		this.sizer?.observe(this.scroller);
		// A view mounted already narrow (the phone's editor page) never hears a flip: the
		// watch settled inside its own constructor, before this listener existed.
		this.applyForm(this.form.isCompact);
		this.syncQuickChips();
		void this.load();
	}

	/** The form flipped: the toolbar's wide controls come home or fold into the ⋯ sheet's
	 *  care, and the rows take the height the pointer calls for. The grid's area map
	 *  places whatever is present, so membership is the only thing moved. */
	private applyForm(compact: boolean): void {
		this.sheet.close();
		if (!compact) {
			// Every control the sheet may have adopted comes home to its own row.
			this.filtersBar.append(this.dirSelect, this.kindSelect);
			this.mainBar.append(this.findButton, this.textButton, this.analyzeButton, this.convertButton);
		}
		const height = compact && canCoarsePointer() ? ROW_HEIGHT_TOUCH : ROW_HEIGHT;
		this.scroll.setRowHeight(height);
		this.layout();
	}

	/** The ⋯ sheet: the two selects the narrow filter row cannot carry (their own nodes,
	 *  state and listeners intact) over the toolbar's actions, each action row driving the
	 *  very button it stands in for. */
	private openMoreSheet(binaryLog: boolean): void {
		this.sheet.open(t('can.more'), [
			{ control: this.dirSelect, label: t('can.sheet.direction') },
			{ control: this.kindSelect, label: t('can.sheet.kind') },
			{ divider: true },
			{ action: () => this.openFind(), label: t('can.sheet.find'), iconName: 'search' },
			{ action: () => this.textButton.click(), label: binaryLog ? t('can.sheet.hex') : t('can.sheet.text'), iconName: binaryLog ? 'file-binary' : 'edit' },
			{ action: () => this.analyzeButton.click(), label: t('can.sheet.analyze'), iconName: 'pulse' },
			{ action: () => this.convertButton.click(), label: t('can.convert'), iconName: 'save-as' }
		]);
	}

	private setLive(text: string): void {
		this.liveText.textContent = text;
	}

	/** The chip while the walk runs: count, file percentage and speed; just the count once
	 *  done — the progress strip empties with it. While a filter is on the count is the
	 *  matches, "N of M" against the whole log. */
	private paintProgress(count: CanLogCount): void {
		const total = count.totalBytes || 0;
		const at = count.bytes || 0;
		const pct = total > 0 ? Math.min(100, Math.floor((at / total) * 100)) : null;
		const shown = count.matched ?? count.parsed;
		const ofAll = this.filter ? tf('can.raw.live.of', count.parsed.toLocaleString()) : '';
		if (count.done) {
			this.live.classList.remove('can-live-parsing');
			this.progress.classList.add('can-progress-done');
			this.setLive(`${shown.toLocaleString()}${ofAll} ${t('can.status.frames')}`);
			return;
		}
		const now = performance.now();
		let speed = '';
		if (this.mark && now > this.mark.at) {
			const rate = ((count.parsed - this.mark.parsed) * 1000) / (now - this.mark.at);
			if (rate > 0) speed = ` · ${tf('can.raw.live.rate', compact(rate))}`;
		}
		this.mark = { at: now, parsed: count.parsed };
		this.setLive(`${shown.toLocaleString()}${ofAll} ${t('can.status.frames')} · ${t('can.raw.live.parsing')}${pct !== null ? ` ${pct}%` : ''}${speed}`);
		if (pct !== null) this.progressFill.style.width = `${pct}%`;
	}

	/** Opens the document — the backend returns as soon as it exists and keeps parsing in
	 *  the background; this view then polls the walk's progress until it is done. */
	private async load(): Promise<void> {
		let doc: CanOpenResult;
		try {
			doc = await canLogOpen(this.path);
		} catch (error) {
			this.fail(tf('can.raw.openFailed', basename(this.path), String(error)));
			return;
		}
		if (this.disposed) {
			void canLogClose(doc.docId);
			return;
		}
		this.doc = doc;
		// The header's start lights the chip and arms the toggle — one add per frame is
		// all absolute time costs, and a header without a date leaves the view relative.
		this.startS = doc.startTimestampS;
		if (doc.startTimestampS !== null) {
			this.startLabel.textContent = formatCanStart(doc.startTimestampS);
			this.startChip.hidden = false;
		}
		this.timeChip.disabled = this.startS === null;
		this.syncTimeChip();
		this.poll();
	}

	/** The toggle flipped: every rendered row's Time cell repaints in place — the frame
	 *  data is unchanged, so no refetch; each row carries its own t in `data-ts`. */
	private toggleTimeMode(): void {
		if (this.startS === null) return;
		this.absTime = !this.absTime;
		this.syncTimeChip();
		for (const [index, node] of this.cache) {
			const cell = node.querySelector<HTMLElement>('.can-raw-time');
			if (cell) this.paintTimeCell(cell, index, Number(node.dataset.ts));
		}
	}

	/** The toggle chip's look and tooltip follow the mode: pressed is absolute, the
	 *  titles say what is shown and what a click does. */
	private syncTimeChip(): void {
		this.timeChip.classList.toggle('can-chip-on', this.absTime);
		this.timeChip.setAttribute('aria-pressed', String(this.absTime));
		this.timeChip.title = this.startS === null
			? t('can.raw.time.noStart')
			: this.absTime
				? t('can.raw.time.absOn')
				: t('can.raw.time.absOff');
	}

	/** One Time cell's text: the relative seconds as the log writes them, or the wall
	 *  clock over the measurement start — the full date rides the tooltip there. */
	private paintTimeCell(cell: HTMLElement, index: number, tS: number): void {
		if (this.absTime && this.startS !== null) {
			const { cell: text, full } = absTimeParts(this.startS, tS);
			cell.textContent = text;
			cell.title = `#${(index + 1).toLocaleString()} ${full}`;
		} else {
			cell.textContent = tS.toFixed(6);
			cell.title = '';
		}
	}

	/** One progress poll: extend the scroll range with the newly parsed (and, with a
	 *  filter, matching) frames, refresh the visible window, and schedule the next poll
	 *  until the walk reports itself done. */
	private async poll(): Promise<void> {
		const doc = this.doc;
		if (!doc || this.disposed || this.done) return;
		try {
			const count = await canLogCount(doc.docId, this.filter);
			if (this.disposed || !this.doc || this.doc.docId !== doc.docId) return;
			this.applyCount(count);
			if (count.done) {
				this.done = true;
				if (count.error && this.parsed === 0) this.fail(`${t('can.parseError')} '${basename(this.path)}': ${count.error}`);
				else if (count.error) this.setLive(`${count.parsed.toLocaleString()} ${t('can.status.frames')} · ${tf('can.raw.parseStopped', count.error)}`);
				// A find over the still-growing log saw only the parsed prefix; the finished
				// walk gets one rescan so the count and the jumps cover the whole file.
				if (!count.error) this.scheduleFind(0);
				return;
			}
		} catch {
			// A transient poll failure (the view closing mid-walk) just stops the loop; the
			// frame fetches surface real errors of their own.
			return;
		}
		this.timer = window.setTimeout(() => void this.poll(), POLL_MS);
	}

	/** One out-of-band count call — the filter's own poll tick, for when the walk already
	 *  finished and no loop is running to pick the change up. */
	private async recount(): Promise<void> {
		const doc = this.doc;
		if (!doc || this.disposed || this.failed) return;
		try {
			const count = await canLogCount(doc.docId, this.filter);
			if (!this.disposed && this.doc?.docId === doc.docId) this.applyCount(count);
		} catch {
			// Transient (the view closing mid-call); while the walk still runs, the poll
			// loop retries on its own.
		}
	}

	/** A count answer applied: the scroll spans the filtered `matched` (equal to `parsed`
	 *  unfiltered), the channel list fills the select, the live chip and the empty hint
	 *  follow. */
	private applyCount(count: CanLogCount): void {
		this.parsed = count.parsed;
		this.paintProgress(count);
		const rows = count.matched ?? count.parsed;
		if (rows !== this.rowCount) {
			this.rowCount = rows;
			// The model's range grows with the parse; the row the user is looking at
			// stays put, the scrollbar's thumb shrinks.
			this.scroll.setRowCount(rows);
			this.layout();
		}
		if (count.hasNames) this.syncHasNames(true);
		this.syncChannels(count.channels ?? []);
		this.updateEmptyHint();
		this.syncQuickChips();
	}

	private get nameColumnVisible(): boolean {
		return this.hasNames && this.showNames;
	}

	private syncHasNames(hasNames: boolean): void {
		if (hasNames === this.hasNames) return;
		this.hasNames = hasNames;
		this.syncNameColumn();
	}

	private syncNameColumn(): void {
		this.nameToggle.hidden = !this.hasNames;
		this.root.toggleAttribute('data-no-names', !this.nameColumnVisible);
		this.colResizers.refresh();
	}

	/** The channel list follows the walk — channels join the select as their first frames
	 *  parse, and an existing selection stays selected. */
	private syncChannels(channels: number[]): void {
		const current = this.channelSelect.value;
		const options = this.channelSelect.options;
		if (options.length === channels.length + 1 && Array.from(options).every((option, i) => option.value === (i === 0 ? '' : String(channels[i - 1])))) return;
		this.channelSelect.replaceChildren(selectOption('', t('can.channel.all')), ...channels.map((channel) => selectOption(String(channel), `${t('can.channel')} ${channel}`)));
		this.channelSelect.value = channels.includes(Number(current)) ? current : '';
	}

	/** The hint says "nothing matches" only while a filter is actually on — an unfiltered,
	 *  still-empty view is the parse's business, reported by the live chip. */
	private updateEmptyHint(): void {
		this.emptyHint.hidden = !(this.filter !== null && this.rowCount === 0 && !this.failed);
	}

	/** One quick-filter chip: a toggle over one value of a select — clicking sets the
	 *  value (or falls back to the select's all-state when it held it already) and
	 *  re-filters. The checked look follows the select, however the value got set. */
	private quickChip(label: string, title: string, select: HTMLSelectElement, value: string): HTMLButtonElement {
		const chip = el('button', 'can-chip', [label]) as HTMLButtonElement;
		chip.type = 'button';
		chip.title = title;
		chip.setAttribute('aria-label', title);
		this.quickChips.push({ chip, select, value });
		chip.addEventListener('click', () => {
			select.value = select.value === value ? 'all' : value;
			this.onFilterChange();
		});
		return chip;
	}

	/** The chips' checked marks and the clear's enablement follow the filter controls —
	 *  every filter change flows through onFilterChange, which keeps them honest. */
	private syncQuickChips(): void {
		for (const { chip, select, value } of this.quickChips) {
			const on = select.value === value;
			chip.classList.toggle('can-chip-on', on);
			chip.setAttribute('aria-pressed', String(on));
		}
		this.clearChip.disabled = this.filter === null && this.idBox.value.trim() === '';
	}

	/** A filter control changed: rebuild the spec, drop the rows of the old row space and
	 *  start from the top of the new one. The count call carries the change; while the walk
	 *  still runs, the poll loop picks the new spec up on its next tick. */
	private onFilterChange(): void {
		const idRanges = idFilterRanges(this.idBox.value);
		const channels = this.channelSelect.value === '' ? [] : [Number(this.channelSelect.value)];
		const direction = this.dirSelect.value as CanFrameFilter['direction'];
		const kind = this.kindSelect.value as CanFrameFilter['kind'];
		const active = Boolean(idRanges) || channels.length > 0 || direction !== 'all' || kind !== 'all';
		this.filter = active ? { channels, direction, kind, idRanges: idRanges ?? [] } : null;
		// The rows on screen belong to the old row space; a fetch in flight from before the
		// change is aged out by generation so it cannot land in the new one.
		this.fetchGen++;
		this.cache.forEach((node) => node.remove());
		this.cache.clear();
		this.lineCache.clear();
		this.clearSelection();
		this.fetching.clear();
		this.fetchInFlight = false;
		this.refetch = false;
		this.rowCount = 0;
		this.scroll.setTop(0);
		this.scroll.setRowCount(0);
		this.updateEmptyHint();
		this.syncQuickChips();
		// The find's hit positions address the old row space; the open bar rescans the new
		// one on its own, the count shows the scan pending.
		this.resetFindState();
		if (!this.findBar.hidden) {
			this.findCount.textContent = '…';
			if (this.doc && this.findBox.value.trim() !== '') this.scheduleFind(0);
		}
		if (!this.doc || this.failed) return;
		this.refresh();
		void this.recount();
	}

	/** Opens the find bar: focused and selected, a kept query re-runs at once. */
	private openFind(): void {
		this.findBar.hidden = false;
		this.findBox.focus();
		this.findBox.select();
		if (this.findBox.value.trim() !== '') this.scheduleFind(0);
	}

	private closeFind(): void {
		this.findBar.hidden = true;
		this.resetFindState();
		this.paintHits();
		this.scroller.focus();
	}

	/** Drops the current find's state wholesale — a document switch (the hits address the
	 *  old row space) and a find-bar close both start from nothing. */
	private resetFindState(): void {
		this.findGen++;
		if (this.findTimer !== null) {
			clearTimeout(this.findTimer);
			this.findTimer = null;
		}
		this.hits = [];
		this.hitSet = new Set();
		this.hitIndex = -1;
		this.hitTotal = 0;
		this.hitsCapped = false;
	}

	/** Typing re-runs the backend scan this late: a giant log's pass takes a moment, and
	 *  every keystroke rescanning it would starve the window reads. */
	private scheduleFind(delay = 250): void {
		if (this.findTimer !== null) clearTimeout(this.findTimer);
		if (this.findBar.hidden || !this.doc) return;
		this.findTimer = window.setTimeout(() => {
			this.findTimer = null;
			void this.runFind();
		}, delay);
	}

	/** One scan of the row space as the backend sees it (the live filter included). */
	private async runFind(): Promise<void> {
		const doc = this.doc;
		const query = this.findBox.value.trim();
		const gen = ++this.findGen;
		if (!doc || query === '') {
			this.hits = [];
			this.hitSet = new Set();
			this.hitIndex = -1;
			this.hitTotal = 0;
			this.hitsCapped = false;
			this.findBox.classList.remove('invalid');
			this.findCount.classList.remove('invalid');
			this.findCount.textContent = '';
			this.paintHits();
			return;
		}
		let result: CanFindResult;
		try {
			result = await canLogFind(doc.docId, query, this.filter);
		} catch (error) {
			if (gen !== this.findGen || this.disposed) return;
			this.hits = [];
			this.hitSet = new Set();
			this.hitIndex = -1;
			this.hitTotal = 0;
			this.hitsCapped = false;
			this.paintHits();
			const message = String(error);
			if (message.includes('not a hexadecimal')) {
				this.findBox.classList.add('invalid');
				this.findCount.textContent = t('can.raw.find.notHex');
				this.findCount.classList.add('invalid');
			} else {
				this.findCount.textContent = '';
				this.findCount.title = message;
			}
			return;
		}
		if (gen !== this.findGen || this.disposed) return;
		this.findBox.classList.remove('invalid');
		this.findCount.classList.remove('invalid');
		this.findCount.title = '';
		this.hits = result.positions;
		this.hitTotal = result.total;
		this.hitsCapped = result.capped;
		this.hitSet = new Set(this.hits);
		// The first hit at or after the viewport's top, wrapping — typing lands on the
		// nearest hit, the way every find bar does.
		this.hitIndex = this.hits.findIndex((position) => position >= this.scroll.top);
		if (this.hitIndex === -1 && this.hits.length > 0) this.hitIndex = 0;
		this.refreshFindCount();
		this.paintHits();
		if (this.hitIndex >= 0) this.revealHit();
	}

	/** Jump to the next (`1`) or previous (`-1`) hit, wrapping — Enter / F3's job. */
	private stepFind(delta: number): void {
		if (this.hits.length === 0) return;
		this.hitIndex = (this.hitIndex + delta + this.hits.length) % this.hits.length;
		this.revealHit();
		this.paintHits();
		this.refreshFindCount();
	}

	/** The current hit becomes the viewport's top row — the model clamps it in. */
	private revealHit(): void {
		const position = this.hits[this.hitIndex];
		if (position === undefined) return;
		this.scroll.setTop(position);
		// Already at the top: no change event fires, and the row (and its current-mark)
		// still has to land.
		this.refresh();
	}

	private refreshFindCount(): void {
		if (this.hits.length === 0) {
			this.findCount.textContent = this.findBox.value.trim() === '' ? '' : t('can.raw.find.noMatches');
			return;
		}
		const current = (this.hitIndex + 1).toLocaleString();
		this.findCount.textContent = this.hitsCapped
			? `${current} of ${this.hits.length.toLocaleString()}+`
			: `${current} of ${this.hitTotal.toLocaleString()}`;
	}

	/** Repaint the hit marks over the rendered rows: a hit tints, the current one outlines. */
	private paintHits(): void {
		const current = this.hits[this.hitIndex];
		for (const [index, node] of this.cache) {
			node.classList.toggle('can-raw-hit', this.hitSet.has(index));
			node.classList.toggle('can-raw-cur', index === current);
		}
	}

	private findKeydown(event: KeyboardEvent): void {
		// The workbench must not see the bar's keys (the panel's, the palette's).
		event.stopPropagation();
		if (event.key === 'Escape') {
			event.preventDefault();
			this.closeFind();
			return;
		}
		if (event.key === 'Enter' || event.key === 'F3') {
			event.preventDefault();
			this.stepFind(event.shiftKey ? -1 : 1);
		}
	}

	private fail(text: string): void {
		this.failed = true;
		this.done = true;
		this.banner.textContent = text;
		this.banner.hidden = false;
		this.live.classList.remove('can-live-parsing');
		this.liveDot.classList.add('can-live-dot-failed');
		this.progress.classList.add('can-progress-done');
		this.setLive(t('can.raw.failed'));
	}

	/** Pull the newly visible window from the backend. Runs on every scroll event and every
	 *  progress tick; the row cache makes it a no-op unless something actually moved. */
	/** The viewport was (re)laid out: the model takes its height, and the rows follow. */
	private layout(): void {
		this.scroll.setViewport(this.scroller.clientHeight);
		this.refresh();
	}

	private refresh(): void {
		const doc = this.doc;
		if (!doc || this.disposed || this.failed) return;
		for (const [index, node] of this.cache) node.style.top = `${this.scroll.rowTop(index)}px`;
		const { first, last } = this.scroll.visibleRange(OVERSCAN);
		this.windowFirst = first;
		this.windowLast = last;
		const wanted: number[] = [];
		for (let index = first; index <= last; index++) {
			if (!this.cache.has(index) && !this.fetching.has(index)) wanted.push(index);
		}
		// Keep the DOM bounded: rows scrolled far away are dropped.
		for (const [index, node] of this.cache) {
			if (index < first - OVERSCAN * 2 || index > last + OVERSCAN * 2) {
				node.remove();
				this.cache.delete(index);
				this.lineCache.delete(index);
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
		// The generation this fetch belongs to: a filter change while it is out ages it
		// out on landing — its rows are positions in a row space that no longer exists.
		const gen = this.fetchGen;
		canLogFrames(docId, start, end, this.filter)
			.then((lines) => {
				if (gen !== this.fetchGen) return;
				this.fetchInFlight = false;
				if (!this.disposed && this.doc?.docId === docId) {
					// The backend serves only its parsed prefix: a window that reaches past it
					// comes back short (or empty) rather than waiting. Every requested index is
					// released here regardless — clearing only the ones a line arrived for would
					// strand the rest in `fetching` forever, never retried once the walk actually
					// gets there, leaving the view blank at that spot until the whole log finishes.
					for (let index = start; index < end; index++) this.fetching.delete(index);
					lines.forEach((line, offset) => {
						if (line.name) this.syncHasNames(true);
						const index = start + offset;
						// A fetch lands after the viewport moved on (a scaled drag covers
						// millions of rows in one bound): a row outside the current window is
						// dropped, not placed — its viewport-relative offset would mean nothing.
						if (index < this.windowFirst || index > this.windowLast) return;
						if (this.cache.has(index)) return;
						const row = this.renderRow(index, line);
						this.cache.set(index, row);
						this.lineCache.set(index, line);
						this.place(row, index);
					});
				}
				// The viewport (or the parsed prefix) moved on while this fetch was out: pick up
				// whatever it still wants, short response or not — no scroll event is coming to
				// ask again on its own.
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
		// Viewport-relative: where the model's top puts the row, whatever its index.
		row.style.top = `${this.scroll.rowTop(index)}px`;
		// Rows arrive out of order; insert before the first row with a larger index.
		const key = (node: HTMLElement) => Number(node.dataset.frame);
		let after: HTMLElement | null = null;
		for (const node of Array.from(this.rows.children) as HTMLElement[]) {
			if (key(node) > index) {
				after = node;
				break;
			}
		}
		this.rows.insertBefore(row, after);
	}

	private renderRow(index: number, line: CanFrameLine): HTMLElement {
		// The DLC column shows the payload the row actually carries (a FD length code like
		// 13 is the code, not the bytes); the code itself stays in the tooltip.
		const bytes = line.dataHex ? line.dataHex.split(' ').length : 0;
		const dlcShown = line.remote || line.error ? line.dlc : bytes;
		const dir = el('span', 'can-raw-dir' + (line.tx ? ' can-dir-tx' : ''), [line.tx ? 'Tx' : 'Rx']);
		dir.title = line.tx ? t('can.raw.dir.tx') : t('can.raw.dir.rx');
		const id = el('span', 'can-raw-id' + (line.error ? ' can-warn' : ''), [idHex(line.id, line.extended) + (line.extended && !line.error ? 'x' : '')]);
		const nameCell = el('span', 'can-raw-name', [line.name ?? '']);
		if (line.name) nameCell.title = line.name;
		const dlcCell = el('span', 'can-raw-dlc', [String(dlcShown)]);
		if (line.fd && line.dlc !== bytes) dlcCell.title = `DLC ${line.dlc} (${bytes} B)`;
		const data = el('span', 'can-raw-data', [line.dataHex]);
		const time = el('span', 'can-raw-time');
		const cells = [
			// The "No." is the frame's own place in the log (`line.index`), not its position
			// among the matches — a filtered view still numbers the frames it shows the way
			// the whole log does.
			el('span', 'can-raw-no', [String(line.index + 1)]),
			time,
			el('span', 'can-raw-ch', [String(line.channel)]),
			id,
			nameCell,
			dir,
			typeBadge(line),
			dlcCell,
			data
		];
		const row = el('div', 'can-raw-row can-raw-grid' + (line.error ? ' can-row-error' : ''), cells);
		// The toggle repaints cached rows in place from this — the frame's own t.
		row.dataset.ts = String(line.tS);
		this.paintTimeCell(time, index, line.tS);
		// The find's marks travel with the row: a hit tints, the current one outlines.
		if (this.hitSet.has(index)) row.classList.add('can-raw-hit');
		if (this.hits[this.hitIndex] === index) row.classList.add('can-raw-cur');
		if (this.selectedIndex === index) row.classList.add('can-raw-selected');
		row.dataset.frame = String(index);
		row.addEventListener('click', () => this.toggleSelect(index, line));
		return row;
	}

	/** Selects a frame row to open the CANoe detail inspector below the viewport (clicking
	 *  the active row again dismisses it). */
	private toggleSelect(index: number, line: CanFrameLine): void {
		if (this.selectedIndex === index) {
			this.clearSelection();
			return;
		}
		if (this.selectedIndex !== null) {
			this.cache.get(this.selectedIndex)?.classList.remove('can-raw-selected');
		}
		this.selectedIndex = index;
		this.cache.get(index)?.classList.add('can-raw-selected');
		this.renderDetail(line);
		this.detailPanel.hidden = false;
		this.layout();
	}

	private clearSelection(): void {
		if (this.selectedIndex !== null) {
			this.cache.get(this.selectedIndex)?.classList.remove('can-raw-selected');
			this.selectedIndex = null;
		}
		if (!this.detailPanel.hidden) {
			this.detailPanel.hidden = true;
			this.detailPanel.replaceChildren();
			this.layout();
		}
	}

	private renderDetail(line: CanFrameLine): void {
		const idText = idHex(line.id, line.extended) + (line.extended && !line.error ? 'x' : '');
		const titleText = line.name ? `#${(line.index + 1).toLocaleString()} · ${idText} · ${line.name}` : `#${(line.index + 1).toLocaleString()} · ${idText}`;
		const bytes = line.dataHex ? line.dataHex.split(' ').length : 0;
		const metaText = `Ch ${line.channel} · ${line.tx ? 'Tx' : 'Rx'} · ${line.tS.toFixed(6)} s · DLC ${line.dlc} (${bytes} B)`;
		const closeBtn = el('button', 'can-raw-detail-close', [icon('close')]) as HTMLButtonElement;
		closeBtn.type = 'button';
		closeBtn.title = t('can.raw.detail.close');
		closeBtn.setAttribute('aria-label', t('can.raw.detail.close'));
		closeBtn.addEventListener('click', () => this.clearSelection());
		const head = el('div', 'can-raw-detail-head', [
			el('span', 'can-raw-detail-title', [titleText]),
			typeBadge(line),
			el('span', 'can-raw-detail-meta', [metaText]),
			closeBtn
		]);

		const gridItems: HTMLElement[] = [];
		const addRow = (key: string, value: string | HTMLElement, extraClass = '') => {
			gridItems.push(el('span', 'can-raw-detail-key', [key]));
			gridItems.push(el('span', `can-raw-detail-val${extraClass ? ' ' + extraClass : ''}`, [value]));
		};

		let hasExtra = false;
		if (line.durationNs !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.duration'), formatDurationNs(line.durationNs));
		}
		if (line.bitCount !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.bitCount'), `${line.bitCount.toLocaleString()} bits`);
		}
		if (line.flags !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.flags'), formatFlagsNode(line.flags));
		}
		if (line.crc !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.crc'), formatCrcText(line.crc));
		}
		if (line.btrArb !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.btrArb'), formatBitTimingText(line.btrArb));
		}
		if (line.btrData !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.btrData'), formatBitTimingText(line.btrData));
		}
		if (line.btrExtArb !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.btrExtArb'), formatExtBitTimingText(line.btrExtArb));
		}
		if (line.btrExtData !== undefined) {
			hasExtra = true;
			addRow(t('can.raw.detail.btrExtData'), formatExtBitTimingText(line.btrExtData));
		}
		if (line.dataHex) {
			addRow(t('can.raw.detail.payload'), line.dataHex, 'can-raw-detail-payload');
		}
		if (!hasExtra) {
			gridItems.push(el('span', 'can-raw-detail-empty', [t('can.raw.detail.noExtra')]));
		}
		const grid = el('div', 'can-raw-detail-grid', gridItems);
		this.detailPanel.replaceChildren(head, grid);
	}

	dispose(): void {
		this.disposed = true;
		this.wheel.dispose();
		this.pageKeys.dispose();
		this.touchScroll.dispose();
		this.form.dispose();
		this.sheet.dispose();
		this.scrollbar.dispose();
		this.sizer?.disconnect();
		if (this.timer !== null) clearTimeout(this.timer);
		if (this.findTimer !== null) clearTimeout(this.findTimer);
		if (this.doc) void canLogClose(this.doc.docId);
		this.root.remove();
	}
}
