// The CAN log views: a .blf or .asc opens straight into the raw frame view (never the hex
// viewer) and browses frames while the backend parses — with CANoe's Trace-window filters
// (identifier ranges, channel, direction, frame type) narrowing the whole log on the
// backend, rows numbering in log order. Its Statistics button opens the statistics
// analysis as its own tab, where the backend's `can_log_stats` result renders
// asynchronously, the bus load follows the toolbar's bitrate, the filter bar narrows the
// tables, an identifier click opens the cycle analysis with its charts, and the convert
// button writes the log out in the other format.

import { afterEach, describe, expect, it } from 'vitest';

import { EditorGroup } from '../src/features/editor';
import { isCanLog } from '../src/platform/fileIcons';
import { busLoad, CanLogView, formatCycle, idHex, parseIdFilter, progressText, setCanPointerOverride, type CanIntervals, type CanLogStats, type CanProgress } from '../src/features/can';
import { CanRawView, absTimeParts, formatCanStart, type CanFrameLine } from '../src/features/can';
import { backend, Channel, dialog } from './tauriMock';
import { click, texts } from './helpers';

// Each test opens its own view; without this they pile up in the shared #editorGroup and
// every query would see the previous test's tables too.
afterEach(() => {
	document.getElementById('editorGroup')!.replaceChildren();
	backend.reset();
});

/** Resolve once `ready` holds (polled), failing the test after `ms`. */
async function waitForReady(ready: () => boolean, ms = 10000): Promise<void> {
	await Promise.race([
		(async (): Promise<void> => {
			while (!ready()) await new Promise((resolve) => setTimeout(resolve, 20));
		})(),
		new Promise((_, reject) => setTimeout(() => reject(new Error('condition not met in time')), ms))
	]);
}

/** The statistics view's root, distinct from the raw view's (both carry `.can-view`). */
const STATS_VIEW = '.can-view:not(.can-raw-view)';

const STATS: CanLogStats = {
	format: 'BLF',
	startTimestampS: 1_760_000_000,
	durationS: 10,
	totalFrames: 3500,
	errorFrames: 2,
	channels: [
		// Channel 1 carries the FD message, so its bits split between the phases
		// (40 % of them land in the data phase); channel 2 is classic-only.
		{ channel: 1, frames: 3000, errorFrames: 2, payloadBytes: 24000, arbBits: 56160, dataBits: 37440, firstS: 0, lastS: 10 },
		{ channel: 2, frames: 500, errorFrames: 0, payloadBytes: 6000, arbBits: 18720, dataBits: 0, firstS: 0, lastS: 10 }
	],
	messages: [
		{ channel: 1, id: 0x100, extended: false, fd: false, count: 1000, tx: 0, rx: 1000, payloadBytes: 8000, firstS: 0, lastS: 9.99, minCycleS: 0.01, maxCycleS: 0.01, avgCycleS: 0.01, stdCycleS: 0.0001 },
		{ channel: 1, id: 0x18ff0001, extended: true, fd: true, count: 500, tx: 100, rx: 400, payloadBytes: 6000, firstS: 0, lastS: 10, minCycleS: 0.02, maxCycleS: 0.02, avgCycleS: 0.02, stdCycleS: 0.0002 },
		{ channel: 2, id: 0x200, extended: false, fd: false, count: 500, tx: 0, rx: 500, payloadBytes: 4000, firstS: 0, lastS: 10, minCycleS: 0.02, maxCycleS: 0.02, avgCycleS: 0.02, stdCycleS: 0 }
	],
	skippedObjects: 7,
	messagesTruncated: 0,
	// The load timeline the backend's streaming buckets produce: channel 1 in ten 1 s
	// buckets (the first carries the burst - its load is the peak), channel 2 in two 5 s
	// buckets. The phases sum to the channels' own arb/data totals above.
	loadProfiles: [
		{
			channel: 1,
			buckets: Array.from({ length: 10 }, (_, i) => ({
				tS: i, durS: 1,
				frames: i === 0 ? 399 : 289,
				errors: i === 3 ? 2 : 0,
				arbBits: i === 0 ? 11232 : 4992,
				dataBits: i === 0 ? 7488 : 3328
			}))
		},
		{
			channel: 2,
			buckets: [0, 5].map((t) => ({ tS: t, durS: 5, frames: 250, errors: 0, arbBits: 9360, dataBits: 0 }))
		}
	],
	// Classic 8-byte frames dominate; channel 1 also carries the FD 12-byte and FD
	// 64-byte messages — the 64s in the last bin, the one the "64" label names.
	payloadDist: [
		{ channel: 1, counts: [0, 0, 0, 0, 0, 0, 0, 0, 1000, 500, 0, 0, 0, 0, 0, 200] },
		{ channel: 2, counts: [0, 0, 0, 0, 0, 0, 0, 0, 500, 0, 0, 0, 0, 0, 0, 0] }
	]
};

const INTERVALS: CanIntervals = {
	channel: 1, id: 0x100, extended: false, fd: false, count: 1000,
	firstS: 0, lastS: 9.99,
	medianCycleS: 0.01, avgCycleS: 0.0101, minCycleS: 0.0095, maxCycleS: 0.0106, stdS: 0.0002,
	missedGaps: 1, missedFrames: 1,
	points: [
		{ tS: 0.01, cycleS: 0.01, missed: false },
		{ tS: 0.02, cycleS: 0.01, missed: false },
		{ tS: 0.04, cycleS: 0.03, missed: true },
		{ tS: 0.05, cycleS: 0.01, missed: false }
	],
	histogram: [
		{ fromS: 0.0095, toS: 0.01, count: 800 },
		{ fromS: 0.01, toS: 0.0105, count: 150 },
		{ fromS: 0.03, toS: 0.0305, count: 1 }
	]
};

const RAW_LINES: CanFrameLine[] = [
	{ index: 0, tS: 0, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17 03 22 01 F1 26 08 08' },
	{ index: 1, tS: 0.01, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17 03 22 01 F1 26 08 08' },
	{ index: 2, tS: 0.02, channel: 1, id: 0x18ff0001, extended: true, fd: true, brs: true, esi: false, remote: false, error: false, tx: true, dlc: 9, dataHex: 'AA BB CC' },
	{ index: 3, tS: 0.03, channel: 1, id: 0, extended: false, fd: false, brs: false, esi: false, remote: false, error: true, tx: false, dlc: 0, dataHex: '' }
];

/** Scripts the raw view's commands: an already-complete walk of `RAW_LINES`. */
function mockRawDoc(): void {
	backend.on('can_log_open', () => ({ docId: 7, totalBytes: 1000 }));
	backend.on('can_log_count', () => ({ parsed: RAW_LINES.length, done: true, error: null }));
	backend.on('can_log_frames', ({ start, end }) => RAW_LINES.slice(start as number, end as number));
	backend.on('can_log_close', () => undefined);
}

/** One frame per filter dimension: both channels, both directions, classic / FD / remote /
 *  error frames — the raw view's filter test walks every combination out of these. */
const FILTER_LINES: CanFrameLine[] = [
	{ index: 0, tS: 0, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17' },
	{ index: 1, tS: 0.01, channel: 2, id: 0x200, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: true, dlc: 8, dataHex: '18' },
	{ index: 2, tS: 0.02, channel: 1, id: 0x300, extended: true, fd: true, brs: true, esi: false, remote: false, error: false, tx: false, dlc: 9, dataHex: 'AA BB' },
	{ index: 3, tS: 0.03, channel: 2, id: 0x55, extended: false, fd: false, brs: false, esi: false, remote: true, error: false, tx: false, dlc: 2, dataHex: '' },
	{ index: 4, tS: 0.04, channel: 1, id: 0x400, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: true, dlc: 1, dataHex: '17 CC' },
	{ index: 5, tS: 0.05, channel: 2, id: 0, extended: false, fd: false, brs: false, esi: false, remote: false, error: true, tx: false, dlc: 0, dataHex: '' }
];

/** The filter semantics of `can_log.rs`'s `passes`, over a scripted line. */
function framePassesFilter(line: CanFrameLine, filter: unknown): boolean {
	const f = (filter ?? {}) as { channels?: number[]; direction?: string; kind?: string; idRanges?: [number, number][] };
	if (f.channels?.length && !f.channels.includes(line.channel)) return false;
	if (f.direction === 'rx' && line.tx) return false;
	if (f.direction === 'tx' && !line.tx) return false;
	if (f.kind === 'error' && !line.error) return false;
	if (f.kind === 'remote' && (line.error || !line.remote)) return false;
	if (f.kind === 'canfd' && (line.error || line.remote || !line.fd)) return false;
	if (f.kind === 'can' && (line.error || line.remote || line.fd)) return false;
	if (f.idRanges?.length && !f.idRanges.some(([from, to]) => line.id >= from && line.id <= to)) return false;
	return true;
}

/** The raw view's commands over `FILTER_LINES`, honouring the filter argument the way
 *  `can_log.rs` does: the count reports the matches, the window serves them, and each
 *  line keeps its own index in the whole log. */
function mockFilteredDoc(): void {
	const matched = (filter: unknown): CanFrameLine[] => FILTER_LINES.filter((line) => framePassesFilter(line, filter));
	backend.on('can_log_open', () => ({ docId: 33, totalBytes: 1000 }));
	backend.on('can_log_count', ({ filter }) => ({ parsed: FILTER_LINES.length, matched: matched(filter).length, done: true, error: null, channels: [1, 2] }));
	backend.on('can_log_frames', ({ start, end, filter }) => matched(filter).slice(start as number, end as number));
	backend.on('can_log_close', () => undefined);
}

/** The same doc with `can_log_find` scripted beside the browse commands: a hex query
 *  matches a frame's id or a consecutive run of its payload bytes, and the positions
 *  address the (optionally filtered) row space — the command's exact contract. */
function mockFindDoc(): void {
	mockFilteredDoc();
	const parse = (query: string): { id: number | null; bytes: number[] } | null => {
		const cleaned = query.replace(/[\s,:]/g, '').replace(/^0x/i, '');
		if (!cleaned || /[^0-9a-fA-F]/.test(cleaned)) return null;
		const value = parseInt(cleaned, 16);
		return {
			id: value <= 0x1fff_ffff ? value : null,
			bytes: cleaned.length % 2 === 0 ? (cleaned.match(/../g) ?? []).map((pair) => parseInt(pair, 16)) : []
		};
	};
	backend.on('can_log_find', ({ query, filter }: { query: string; filter: unknown }) => {
		const needle = parse(query);
		if (!needle) throw new Error(`'${query}' is not a hexadecimal query — ids and data bytes are written in hex`);
		const positions: number[] = [];
		FILTER_LINES.filter((line) => framePassesFilter(line, filter)).forEach((line, position) => {
			const bytes = line.dataHex ? line.dataHex.split(' ').map((pair) => parseInt(pair, 16)) : [];
			const idHit = needle.id !== null && needle.id === line.id;
			const dataHit = needle.bytes.length > 0 && bytes.some((_, at) => needle.bytes.every((byte, offset) => bytes[at + offset] === byte));
			if (idHit || dataHit) positions.push(position);
		});
		return { positions, total: positions.length, capped: false };
	});
}

/** Scripts the statistics commands. */
function mockStats(): void {
	backend.on('can_log_stats', () => STATS);
	backend.on('can_intervals', () => INTERVALS);
	backend.on('convert_can_log', ({ format }) => (format === 'blf' ? 1234 : 5678));
}

/** Opens the stats fixture as its own analysis tab; resolves when the summary has painted. */
async function openStats(file = 'C:\\logs\\drive.blf'): Promise<void> {
	mockStats();
	const group = new EditorGroup(document.getElementById('editorGroup')!);
	group.openCanStats(file);
	await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-summary`) !== null);
}

describe('CAN log views', () => {
	it('recognises the CAN trace extensions', () => {
		expect(isCanLog('log.blf')).toBe(true);
		expect(isCanLog('trace.ASC')).toBe(true);
		expect(isCanLog('readme.asciidoc')).toBe(false);
		expect(isCanLog('run.bat')).toBe(false);
	});

	it('bus load prices each phase at its own bitrate, the CANoe arithmetic', () => {
		// 93600 arbitration bits over 10 s at 500 kbit/s = 1.872 %.
		expect(busLoad(93600, 0, 10, 500_000, 2_000_000)).toBeCloseTo(1.872, 9);
		expect(busLoad(500_000, 0, 1, 500_000, 2_000_000)).toBeCloseTo(100, 9);
		// The data phase at 2 Mbit/s: 500 kbits occupy a quarter of the second.
		expect(busLoad(0, 500_000, 1, 500_000, 2_000_000)).toBeCloseTo(25, 9);
		// A mixed window: 100 k arbitration bits at 500 k + 100 k data bits at 2 M = 0.25 s.
		expect(busLoad(100_000, 100_000, 1, 500_000, 2_000_000)).toBeCloseTo(25, 9);
		expect(busLoad(100, 0, 0, 500_000, 2_000_000)).toBe(0);
	});

	it('formats ids and cycles', () => {
		expect(idHex(0x123, false)).toBe('0x123');
		expect(idHex(0x18ff0001, true)).toBe('0x18FF0001');
		expect(formatCycle(0.01)).toContain('ms');
		expect(formatCycle(0)).toBe('—');
	});

	it('parses identifier filters: single ids, 0x prefixes and ranges', () => {
		const one = parseIdFilter('0x100')!;
		expect(one(0x100)).toBe(true);
		expect(one(0x101)).toBe(false);
		const mixed = parseIdFilter('100, 1A0-1FF 300')!;
		expect(mixed(0x100)).toBe(true);
		expect(mixed(0x1a5)).toBe(true);
		expect(mixed(0x1ff)).toBe(true);
		expect(mixed(0x200)).toBe(false);
		expect(mixed(0x300)).toBe(true);
		expect(parseIdFilter('')).toBeNull();
		expect(parseIdFilter('no-hex!')).toBeNull();
	});

	it('progress reports land on the status line while the backend walks the file', () => {
		// Frame counts are grouped by the host locale (toLocaleString in canLogView); mirror
		// that formatting instead of pinning en-US grouping.
		expect(progressText({ frames: 1_500_000, bytes: 500, totalBytes: 1000 }, 'Parsing')).toBe(`Parsing… 50%  ·  ${(1_500_000).toLocaleString()} frames`);
		expect(progressText({ frames: 3, bytes: 0, totalBytes: 0 }, 'Parsing')).toBe(`Parsing… 0%  ·  ${(3).toLocaleString()} frames`);
	});

	it('a .blf opens in the raw frame view at once; Statistics opens the analysis in its own tab', async () => {
		let wholeReads = 0;
		backend.on('read_file', () => {
			wholeReads++;
			return { contents: null, binary: true, size: 1000 };
		});
		mockRawDoc();
		mockStats();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\drive.blf');
		// The raw view paints immediately — the tab is the frames, not a parse placeholder.
		expect(document.querySelector('.can-raw-view')).not.toBeNull();
		expect(document.querySelector('.hex-view')).toBeNull();
		expect(wholeReads).toBe(0);
		const opened = backend.callsTo('can_log_open')[0]!;
		expect(opened.path).toBe('C:\\logs\\drive.blf');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		// The rows are the frames in log order: id, direction, payload.
		const cells = texts('.can-raw-rows .can-raw-row .can-raw-id');
		expect(cells[0]).toBe('0x100');
		expect(texts('.can-raw-rows .can-raw-data')[0]).toBe('17 03 22 01 F1 26 08 08');
		// An extended FD frame and an error frame carry their markers.
		expect(cells[2]).toBe('0x18FF0001x');
		expect(texts('.can-raw-rows .can-raw-type')[2]).toBe('CAN FD BRS');
		expect(texts('.can-raw-rows .can-raw-type')[3]).toBe('Error');
		// The finished walk's count lands on the live chip.
		await waitForReady(() => document.querySelector('.can-raw-view .can-live-text')!.textContent!.includes('4 frames'));
		// The analysis is only started by the Statistics button, and in its own tab.
		expect(backend.callsTo('can_log_stats').length).toBe(0);
		click(document.querySelector('.can-analyze')!);
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-summary`) !== null);
		const statsArgs = backend.callsTo('can_log_stats')[0]!;
		expect(statsArgs.path).toBe('C:\\logs\\drive.blf');
		// The parse went over a progress channel wired to the status line: a report sent
		// through it lands there, even after the tables have painted.
		expect(statsArgs.onProgress).toBeInstanceOf(Channel);
		(statsArgs.onProgress as Channel<CanProgress>).send({ frames: 1_234_567, bytes: 250, totalBytes: 1000 });
		expect(document.querySelector(`${STATS_VIEW} .hex-status`)!.textContent).toContain('25%');
		expect(document.querySelector(`${STATS_VIEW} .hex-status`)!.textContent).toContain((1_234_567).toLocaleString());
		// The summary carries the headline numbers; the channel rows carry the load at
		// each channel's own rates (defaults 500 k arbitration, 2 M data) - the FD channel
		// and the classic channel land apart, the CANoe figures.
		expect(texts(`${STATS_VIEW} .can-summary .can-summary-value`)).toContain((3_500).toLocaleString());
		const channelRows = document.querySelectorAll(`${STATS_VIEW} .can-channels .can-table-row`);
		expect(channelRows[0]!.querySelector('.can-load')!.textContent).toBe('1.31 %');
		expect(channelRows[1]!.querySelector('.can-load')!.textContent).toBe('0.37 %');
		// The identifier table: busiest first, cycle times in CANoe's ms units.
		const ids = texts(`${STATS_VIEW} .can-messages .can-table-row .can-left`);
		expect(ids[0]).toBe('0x100');
		const firstRow = document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`)[0]!;
		expect(firstRow.querySelectorAll('.can-num')[1]!.textContent).toBe((1_000).toLocaleString());

		// Switching the channel's arbitration rate recomputes its load: 56160 arb bits at
		// 1 Mbit/s, 37440 data bits still at 2 Mbit/s, over 10 s. (The table rebuilds, so
		// the row is re-queried, not the stale reference above.)
		const arb = channelRows[0]!.querySelector<HTMLSelectElement>('.can-rate-arb')!;
		arb.value = '1000000';
		arb.dispatchEvent(new Event('change'));
		expect(document.querySelector(`${STATS_VIEW} .can-channels .can-table-row .can-load`)!.textContent).toBe('0.75 %');

		// Switching the data rate re-prices the BRS frames' data phase — the load figure
		// and the load chart both redraw without a second backend walk: 56160 arb bits at
		// 1 Mbit/s, 37440 data bits now at 5 Mbit/s, over 10 s.
		const walks = backend.callsTo('can_log_stats').length;
		const loadLine = () => document.querySelector(`${STATS_VIEW} .can-section-load path.can-chart-line`)!.getAttribute('d');
		const lineBefore = loadLine();
		const data = document.querySelector<HTMLSelectElement>(`${STATS_VIEW} .can-channels .can-table-row .can-rate-data`)!;
		data.value = '5000000';
		data.dispatchEvent(new Event('change'));
		expect(document.querySelector(`${STATS_VIEW} .can-channels .can-table-row .can-load`)!.textContent).toBe('0.64 %');
		expect(loadLine()).not.toBe(lineBefore);
		expect(backend.callsTo('can_log_stats').length).toBe(walks);
	});

	it('the raw view filters by id, channel, direction and type, numbering rows in log order', async () => {
		mockFilteredDoc();
		const view = new CanRawView('/tmp/filter.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		// The channel select lists the channels the walk has named.
		expect(texts('.can-raw-view .can-channel option')).toEqual(['All channels', 'Channel 1', 'Channel 2']);
		expect(view.root.querySelector('.can-raw-empty')!.hidden).toBe(true);

		// Id range 0x300-0x3FF: the one FD frame, its "No." still its log number (3).
		const box = view.root.querySelector<HTMLInputElement>('.can-filter')!;
		box.value = '300-3FF';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => view.scroll.rowCount === 1);
		expect(texts('.can-raw-rows .can-raw-id')).toEqual(['0x00000300x']);
		expect(texts('.can-raw-rows .can-raw-no')).toEqual(['3']);
		// The spec the backend saw: the parsed range, every other control on its default.
		const asked = backend.callsTo('can_log_count').at(-1)!;
		expect(asked.filter).toEqual({ channels: [], direction: 'all', kind: 'all', idRanges: [[0x300, 0x3ff]] });

		// Id box cleared, direction Tx: the two transmitted frames.
		box.value = '';
		box.dispatchEvent(new Event('input'));
		const dir = view.root.querySelector<HTMLSelectElement>('.can-dir')!;
		dir.value = 'tx';
		dir.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === 2);
		expect(texts('.can-raw-rows .can-raw-no')).toEqual(['2', '5']);

		// Channel 1 on top: the one channel-1 Tx frame.
		const channel = view.root.querySelector<HTMLSelectElement>('.can-channel')!;
		channel.value = '1';
		channel.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === 1);
		expect(texts('.can-raw-rows .can-raw-no')).toEqual(['5']);

		// Channel and direction back to all, type CAN FD: the FD frame wherever it sits.
		channel.value = '';
		channel.dispatchEvent(new Event('change'));
		const kind = view.root.querySelector<HTMLSelectElement>('.can-type')!;
		kind.value = 'canfd';
		dir.value = 'all';
		dir.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === 1);
		expect(texts('.can-raw-rows .can-raw-type')).toEqual(['CAN FD BRS']);

		// A CAN FD frame that was also transmitted: nothing matches, and the view says so.
		dir.value = 'tx';
		dir.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === 0);
		expect(texts('.can-raw-rows .can-raw-row')).toEqual([]);
		expect(view.root.querySelector('.can-raw-empty')!.hidden).toBe(false);
		// The live chip carries the match against the whole log.
		expect(view.root.querySelector('.can-live-text')!.textContent).toContain('0 of 6 frames');

		// Everything back on its defaults: the whole log, and no filter crosses the bridge.
		kind.value = 'all';
		kind.dispatchEvent(new Event('change'));
		dir.value = 'all';
		dir.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		expect(backend.callsTo('can_log_frames').at(-1)!.filter).toBeNull();
		expect(view.root.querySelector('.can-raw-empty')!.hidden).toBe(true);
		view.dispose();
	});

	it('the quick-filter chips drive the selects they mirror, and the clear chip resets everything', async () => {
		mockFilteredDoc();
		const view = new CanRawView('/tmp/chips.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		const chips = Array.from(view.root.querySelectorAll<HTMLButtonElement>('.can-quick .can-chip:not(.can-chip-clear)'));
		expect(chips.map((chip) => chip.textContent)).toEqual(['Tx', 'Rx', 'Err', 'FD', 'Rmt']);
		const clear = view.root.querySelector<HTMLButtonElement>('.can-chip-clear')!;
		// Nothing filtered yet: the clear stands down.
		expect(clear.disabled).toBe(true);

		// The FD chip: the FD frame, the chip checked, the type select following it.
		const kind = view.root.querySelector<HTMLSelectElement>('.can-type')!;
		chips[3]!.click();
		await waitForReady(() => view.scroll.rowCount === 1);
		expect(texts('.can-raw-rows .can-raw-type')).toEqual(['CAN FD BRS']);
		expect(kind.value).toBe('canfd');
		expect(chips[3]!.classList.contains('can-chip-on')).toBe(true);
		expect(clear.disabled).toBe(false);

		// A chip already on turns itself off; the mark follows a select set by hand too.
		chips[3]!.click();
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		expect(kind.value).toBe('all');
		kind.value = 'error';
		kind.dispatchEvent(new Event('change'));
		expect(chips[2]!.classList.contains('can-chip-on')).toBe(true);

		// The clear chip: every control home on its default, no filter crosses the bridge.
		clear.click();
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		expect(backend.callsTo('can_log_count').at(-1)!.filter).toBeNull();
		expect(chips.every((chip) => !chip.classList.contains('can-chip-on'))).toBe(true);
		expect(view.root.querySelector<HTMLInputElement>('.can-filter')!.value).toBe('');
		expect(clear.disabled).toBe(true);
		view.dispose();
	});

	it('shows the header\'s measurement start and switches the Time column between relative and absolute', async () => {
		// 2026-09-14 08:30:00.250 local — the wall clock the .asc header's date line states.
		const startS = new Date(2026, 8, 14, 8, 30, 0, 250).getTime() / 1000;
		backend.on('can_log_open', () => ({ docId: 41, totalBytes: 1000, startTimestampS: startS }));
		backend.on('can_log_count', () => ({ parsed: RAW_LINES.length, done: true, error: null }));
		backend.on('can_log_frames', ({ start, end }) => RAW_LINES.slice(start as number, end as number));
		backend.on('can_log_close', () => undefined);
		const view = new CanRawView('/tmp/run.asc');
		document.body.append(view.root);
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		// The chip beside the path carries the header's own date and time.
		const startChip = view.root.querySelector<HTMLElement>('.can-start')!;
		expect(startChip.hidden).toBe(false);
		expect(startChip.textContent).toContain(formatCanStart(startS));
		// Relative by default: the Time column reads the frame's own seconds.
		const timeOf = (): string => view.root.querySelector<HTMLElement>('.can-raw-row .can-raw-time')!.textContent ?? '';
		expect(timeOf()).toBe((0).toFixed(6));
		// The toggle flips every rendered row to the wall clock (start + t) at once —
		// no refetch, the rows repaint from the t each one carries.
		const callsBefore = backend.callsTo('can_log_frames').length;
		const toggle = view.root.querySelector<HTMLButtonElement>('.can-time-chip')!;
		expect(toggle.disabled).toBe(false);
		toggle.click();
		await waitForReady(() => timeOf() === absTimeParts(startS, 0).cell);
		for (const row of Array.from(view.root.querySelectorAll<HTMLElement>('.can-raw-rows .can-raw-row'))) {
			const tS = Number(row.dataset.ts);
			expect(row.querySelector<HTMLElement>('.can-raw-time')!.textContent).toBe(absTimeParts(startS, tS).cell);
		}
		expect(toggle.getAttribute('aria-pressed')).toBe('true');
		expect(backend.callsTo('can_log_frames').length).toBe(callsBefore);
		// And back: the same rows read relative seconds again.
		toggle.click();
		expect(timeOf()).toBe((0).toFixed(6));
		expect(toggle.getAttribute('aria-pressed')).toBe('false');
		view.dispose();
	});

	it('a headerless log stays relative-only: no start chip, the toggle disabled', async () => {
		backend.on('can_log_open', () => ({ docId: 42, totalBytes: 1000, startTimestampS: null }));
		backend.on('can_log_count', () => ({ parsed: RAW_LINES.length, done: true, error: null }));
		backend.on('can_log_frames', ({ start, end }) => RAW_LINES.slice(start as number, end as number));
		backend.on('can_log_close', () => undefined);
		const view = new CanRawView('/tmp/bare.asc');
		document.body.append(view.root);
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		expect(view.root.querySelector<HTMLElement>('.can-start')!.hidden).toBe(true);
		const toggle = view.root.querySelector<HTMLButtonElement>('.can-time-chip')!;
		expect(toggle.disabled).toBe(true);
		// A click is a no-op: the rows keep their relative seconds.
		toggle.click();
		expect(view.root.querySelector<HTMLElement>('.can-raw-row .can-raw-time')!.textContent).toBe((0).toFixed(6));
		expect(toggle.getAttribute('aria-pressed')).toBe('false');
		view.dispose();
	});

	it('Ctrl+F opens the top-right search bar: id and payload hits, stepping, no replace', async () => {
		mockFindDoc();
		const view = new CanRawView('/tmp/find.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
		// Ctrl+F anywhere in the view opens the bar over the viewport's top right.
		view.root.querySelector<HTMLElement>('.can-raw-scroll')!.dispatchEvent(
			new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, cancelable: true, bubbles: true })
		);
		const bar = view.root.querySelector<HTMLElement>('.can-find')!;
		expect(bar.hidden).toBe(false);
		expect(bar.closest('.can-raw-viewport')).not.toBeNull();
		// Search only: one input, no replace row or replace controls.
		expect(view.root.querySelectorAll('.cm-find-input').length).toBe(1);
		expect(view.root.querySelector('.cm-replace-row')).toBeNull();
		const box = view.root.querySelector<HTMLInputElement>('.cm-find-input')!;
		const count = view.root.querySelector<HTMLElement>('.cm-find-count')!;

		// An id search: the 0x55 remote frame is row 3.
		box.value = '55';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => count.textContent === '1 of 1');
		expect(view.scroll.top).toBe(3);
		await waitForReady(() => view.root.querySelector('.can-raw-rows .can-raw-cur') !== null);

		// A payload search with two hits: the nearest from row 3 is the second (row 4), and
		// Enter steps and wraps through both.
		box.value = '17';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => count.textContent === '2 of 2');
		expect(view.scroll.top).toBe(4);
		box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', cancelable: true }));
		expect(count.textContent).toBe('1 of 2');
		expect(view.scroll.top).toBe(0);
		box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', cancelable: true }));
		expect(count.textContent).toBe('2 of 2');
		expect(view.scroll.top).toBe(4);
		box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, cancelable: true }));
		expect(count.textContent).toBe('1 of 2');
		expect(view.scroll.top).toBe(0);

		// The searched row space is the filtered one: CAN FD only leaves the 0x300 frame,
		// where the payload query AA BB is row 0 and the id query 400 finds nothing.
		const kind = view.root.querySelector<HTMLSelectElement>('.can-type')!;
		kind.value = 'canfd';
		kind.dispatchEvent(new Event('change'));
		await waitForReady(() => view.scroll.rowCount === 1);
		box.value = 'AA BB';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => count.textContent === '1 of 1');
		expect(view.scroll.top).toBe(0);
		box.value = '400';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => count.textContent === 'No matches');

		// A non-hex query is the bar's own invalid state, not the view's error banner.
		box.value = 'zz';
		box.dispatchEvent(new Event('input'));
		await waitForReady(() => count.textContent === 'Not hex');
		expect(box.classList.contains('invalid')).toBe(true);
		expect(view.root.querySelector('.can-raw-banner')!.hidden).toBe(true);

		// Escape closes the bar, clears the marks and returns focus to the rows.
		box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
		expect(bar.hidden).toBe(true);
		expect(view.root.querySelector('.can-raw-rows .can-raw-hit')).toBeNull();
		// The toolbar button reopens it with the query kept.
		click(view.root.querySelector('.can-find-open')!);
		expect(bar.hidden).toBe(false);
		view.dispose();
	});

	it('a multi-million-frame log scrolls to its last frames, past the engines\' height clamp', async () => {
		// 2,000,000 frames at 20 px a row is 40M px of document; the layout engines clamp
		// element height near 33.5M px, which used to strand every frame past ~1.6M behind a
		// spacer the scrollbar could not move past. Nothing is laid out at that height now:
		// the row model's bottom is the log's last frame, at the viewport's top.
		const FRAMES = 2_000_000;
		const frameAt = (index: number): CanFrameLine => ({
			index,
			tS: index * 0.001, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17'
		});
		backend.on('can_log_open', () => ({ docId: 9, totalBytes: 1000 }));
		backend.on('can_log_count', () => ({ parsed: FRAMES, done: true, error: null }));
		backend.on('can_log_frames', ({ start, end }) => Array.from({ length: (end as number) - (start as number) }, (_, i) => frameAt((start as number) + i)));
		backend.on('can_log_close', () => undefined);
		const view = new CanRawView('/tmp/huge.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === FRAMES);
		expect(view.scroll.maxScrollTop()).toBe(FRAMES - 1);
		// The scrollbar dragged to its very bottom is the log's last frame at the viewport's
		// top: the tail frames render — the ones the clamped old spacer kept out of reach.
		view.scroll.setTop(view.scroll.maxScrollTop());
		await waitForReady(() => {
			const rows = view.root.querySelectorAll('.can-raw-rows .can-raw-row');
			return rows.length > 0 && Number((rows[rows.length - 1] as HTMLElement).dataset.frame) === FRAMES - 1;
		});
		// And they render *in the viewport*, not merely fetched: each row sits within the
		// overscan band above the last frame's row at 0.
		for (const row of Array.from(view.root.querySelectorAll<HTMLElement>('.can-raw-rows .can-raw-row'))) {
			const top = Number.parseInt(row.style.top, 10);
			expect(top).toBeGreaterThanOrEqual(-10 * 20);
			expect(top).toBeLessThanOrEqual(0);
		}
		view.dispose();
	});

	it('keeps the scroll position anchored while the parse keeps growing under it', async () => {
		// While the walk is still running, `parsed` keeps growing every poll tick. The row
		// model's top is a row index: a growing row count changes the scrollbar's thumb and
		// nothing else — a drag left mid-parse stays put until the user scrolls again.
		const frameAt = (index: number): CanFrameLine => ({
			index,
			tS: index * 0.001, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17'
		});
		let parsed = 2_000_000;
		backend.on('can_log_open', () => ({ docId: 11, totalBytes: 1000 }));
		backend.on('can_log_count', () => ({ parsed, done: false, error: null }));
		backend.on('can_log_frames', ({ start, end }) => Array.from({ length: (end as number) - (start as number) }, (_, i) => frameAt((start as number) + i)));
		backend.on('can_log_close', () => undefined);
		const view = new CanRawView('/tmp/growing.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === 2_000_000);

		// Drag to a mid-file position of a log that is still being parsed.
		view.scroll.setTop(1_000_000);
		const frameOf = (): number | null => {
			const row = view.root.querySelector<HTMLElement>('.can-raw-rows .can-raw-row');
			return row ? Number(row.dataset.frame) : null;
		};
		await waitForReady(() => (frameOf() ?? 0) > 500_000);
		const before = frameOf();

		// The parse keeps going in the background: the backend now counts twice as many
		// frames, still not done. The scrollbar itself was never touched.
		const pollsBefore = backend.callsTo('can_log_count').length;
		parsed = 4_000_000;
		await waitForReady(() => backend.callsTo('can_log_count').length > pollsBefore, 3000);

		// The visible frame stayed exactly where it was.
		expect(frameOf()).toBe(before);
		expect(view.scroll.top).toBe(1_000_000);
		expect(view.scroll.rowCount).toBe(4_000_000);
		view.dispose();
	}, 10000);

	it('recovers rows a short backend response left unfetched, without the user scrolling again', async () => {
		// can_log_frames' own contract (can_log.rs): "a range past the parsed prefix comes back
		// short (or empty)" rather than waiting for it. The old fetch-completion handler only
		// cleared `fetching` for indices a line actually arrived for, so a short response
		// stranded the rest there forever — never retried, the view blank at that spot until
		// the whole log finished parsing (only then did a fresh scroll fetch it clean). The
		// fix clears the whole requested range unconditionally, so the next poll tick's
		// refresh (no user action needed) picks the gap back up on its own.
		const frameAt = (index: number): CanFrameLine => ({
			index,
			tS: index * 0.001, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17'
		});
		let parsed = 2_000_000;
		let calls = 0;
		let sawShortResponse = false;
		backend.on('can_log_open', () => ({ docId: 21, totalBytes: 1000 }));
		backend.on('can_log_count', () => ({ parsed, done: false, error: null }));
		backend.on('can_log_frames', ({ start, end }: any) => {
			calls++;
			if (calls === 1) {
				sawShortResponse = true;
				return []; // the parsed prefix has not reached this window yet
			}
			return Array.from({ length: (end as number) - (start as number) }, (_, i) => frameAt((start as number) + i));
		});
		backend.on('can_log_close', () => undefined);

		const view = new CanRawView('/tmp/short.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === 2_000_000);
		await waitForReady(() => sawShortResponse);

		// The short response left the window's rows unfetched, not stuck as blank placeholders
		// masquerading as loaded — nothing renders yet.
		expect(view.root.querySelectorAll('.can-raw-rows .can-raw-row').length).toBe(0);

		// The parse keeps going: the next poll tick refetches the still-missing window on its
		// own, with no scroll or other user action.
		parsed += 500_000;
		await waitForReady(() => view.root.querySelectorAll('.can-raw-rows .can-raw-row').length > 0, 3000);
		expect(calls).toBeGreaterThanOrEqual(2);
		view.dispose();
	}, 10000);

	it('pages a viewport less one row of frames per PageUp/PageDown, on a two-million-frame log', async () => {
		// 2,000,000 frames × 20 px is 40 M px, past the engines' ceiling: the row model has
		// no scale, so a page is the same 19 rows here as on a hundred-frame log.
		const frameAt = (index: number): CanFrameLine => ({
			index,
			tS: index * 0.001, channel: 1, id: 0x100, extended: false, fd: false, brs: false, esi: false, remote: false, error: false, tx: false, dlc: 8, dataHex: '17'
		});
		backend.on('can_log_open', () => ({ docId: 22, totalBytes: 1000 }));
		backend.on('can_log_count', () => ({ parsed: 2_000_000, done: true, error: null }));
		backend.on('can_log_frames', ({ start, end }) => Array.from({ length: (end as number) - (start as number) }, (_, i) => frameAt((start as number) + i)));
		backend.on('can_log_close', () => undefined);
		const view = new CanRawView('/tmp/huge.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.scroll.rowCount === 2_000_000);
		const scroller = view.root.querySelector<HTMLElement>('.can-raw-scroll')!;
		// A 400 px viewport is 20 rows: a page is 19, and the second press lands exactly.
		scroller.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', cancelable: true }));
		expect(view.scroll.top).toBe(19);
		scroller.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown', cancelable: true }));
		expect(view.scroll.top).toBe(38);
		scroller.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', cancelable: true }));
		expect(view.scroll.top).toBe(19);
		// Ctrl+PageDown is the workbench's Next Editor: untouched.
		const event = new KeyboardEvent('keydown', { key: 'PageDown', ctrlKey: true, cancelable: true });
		scroller.dispatchEvent(event);
		expect(event.defaultPrevented).toBe(false);
		expect(view.scroll.top).toBe(19);
		view.dispose();
	}, 10000);

	it('Text swaps the frame view for the editable plain text form and closes the log document', async () => {
		const TEXT = 'date 09/14/2026 08:30:00.250\nbase hex timestamps absolute\n';
		backend.on('read_file', () => ({ contents: TEXT, binary: false, size: TEXT.length, encoding: 'utf8', eol: 'lf' }));
		backend.on('file_probe', () => ({ size: TEXT.length, binary: false }));
		mockRawDoc();
		mockStats();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\trace.asc');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		click(document.querySelector('.can-text')!);
		// The frame view is replaced by the CodeMirror editor holding the raw text; the
		// background walk's document is released with the view.
		await waitForReady(() => document.querySelector('.can-text-wrap .cm-editor') !== null);
		expect(backend.callsTo('can_log_close').length).toBe(1);
		const view = group.activeView;
		expect(view).not.toBeNull();
		expect(view!.state.readOnly).toBeFalsy();
		expect(view!.state.doc.toString()).toBe(TEXT);
		// Frames switches the tab back to the raw frame view, re-opening the document.
		const opensBefore = backend.callsTo('can_log_open').length;
		click(document.querySelector('.can-frames')!);
		await waitForReady(() => document.querySelector('.can-raw-view') !== null);
		expect(backend.callsTo('can_log_open').length).toBe(opensBefore + 1);
		expect(document.querySelector('.cm-editor')).toBeNull();
	});

	it('a .blf offers Hex, not Text: the hex editor lands under the Frames bar and swaps back', async () => {
		backend.on('read_file', () => ({ contents: null, binary: true, size: 144 }));
		backend.on('file_probe', () => ({ size: 144, binary: true }));
		backend.on('read_file_chunk', ({ offset }: { offset: number }) => ({
			size: 144,
			base64: btoa(String.fromCharCode(...Array.from({ length: 16 }, (_, i) => (offset + i) & 0xff)))
		}));
		mockRawDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\drive.blf');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		// A .blf is binary: the button offers the hex editor, not a text form.
		const button = document.querySelector<HTMLButtonElement>('.can-text')!;
		expect(button.textContent).toContain('Hex');
		click(button);
		// The hex viewer mounts inside the text-form wrapper, under the path bar — not as a
		// sibling of it sharing the pane, which pushed the find-bytes toolbar mid-window.
		await waitForReady(() => document.querySelector('.can-text-wrap .hex-view') !== null);
		const wrap = document.querySelector('.can-text-wrap')!;
		expect(wrap.querySelector('.can-text-bar')).not.toBeNull();
		expect(wrap.querySelector('.hex-view .hex-toolbar')).not.toBeNull();
		expect(document.querySelector('.hex-view .hex-search')!.getAttribute('placeholder')).toContain('Find bytes');
		// Frames switches back to the raw frame view, releasing the hex view with it.
		const opensBefore = backend.callsTo('can_log_open').length;
		click(document.querySelector('.can-frames')!);
		await waitForReady(() => document.querySelector('.can-raw-view') !== null);
		expect(document.querySelector('.hex-view')).toBeNull();
		expect(backend.callsTo('can_log_open').length).toBe(opensBefore + 1);
	});

	it('a search hit opens the log directly in its text form at the line', async () => {
		const TEXT = 'date 09/14/2026 08:30:00.250\nbase hex timestamps absolute\n// the needle\n';
		backend.on('read_file', () => ({ contents: TEXT, binary: false, size: TEXT.length, encoding: 'utf8', eol: 'lf' }));
		backend.on('file_probe', () => ({ size: TEXT.length, binary: false }));
		mockRawDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\trace.asc', { line: 3 });
		// The text form is where the hit's line exists: no raw frame view, no background walk.
		await waitForReady(() => document.querySelector('.can-text-wrap .cm-editor') !== null);
		expect(document.querySelector('.can-raw-view')).toBeNull();
		expect(backend.callsTo('can_log_open')).toHaveLength(0);
		const view = group.activeView!;
		expect(view.state.readOnly).toBeFalsy();
		expect(view.state.doc.lineAt(view.state.selection.main.head).number).toBe(3);
		// Frames switches back to the raw frame view, exactly like the Text button's form.
		click(document.querySelector('.can-frames')!);
		await waitForReady(() => document.querySelector('.can-raw-view') !== null);
	});

	it('a search hit on an open raw tab swaps it to the text form and reveals the line', async () => {
		const TEXT = 'date 09/14/2026\nbase hex\n// the needle\n';
		backend.on('read_file', () => ({ contents: TEXT, binary: false, size: TEXT.length, encoding: 'utf8', eol: 'lf' }));
		backend.on('file_probe', () => ({ size: TEXT.length, binary: false }));
		mockRawDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\trace.asc');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		await group.openFile('C:\\logs\\trace.asc', { line: 3 });
		await waitForReady(() => document.querySelector('.can-text-wrap .cm-editor') !== null);
		const view = group.activeView!;
		expect(view.state.doc.lineAt(view.state.selection.main.head).number).toBe(3);
	});

	it('Text on a large log opens the editable editor, not the read-only viewer', async () => {
		const TEXT = 'date 09/14/2026\n' + '   0.000001 1  100  Rx   d 1 00\n'.repeat(200);
		backend.on('read_file', () => ({ contents: TEXT, binary: false, size: 100 * 1024 * 1024, encoding: 'utf8', eol: 'lf' }));
		backend.on('file_probe', () => ({ size: 100 * 1024 * 1024, binary: false, longLines: false }));
		backend.on('viewer_open', () => ({ docId: 9, lineCount: 201, language: '', syntaxName: 'Plain Text', symbols: [] }));
		backend.on('viewer_text', ({ start, end }: { start: number; end: number }) => ({
			startLine: start,
			lineCount: 201,
			lines: TEXT.split('\n').slice(start, end + 1)
		}));
		backend.on('viewer_edit', () => ({ lineCount: 201, rehighlightFrom: 0 }));
		backend.on('viewer_close', () => null);
		mockRawDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\big.asc');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		click(document.querySelector('.can-text')!);
		// 100 MB is large but editable by default — the windowed editor, no read-only detour.
		await waitForReady(() => document.querySelector('.can-text-wrap .doc-edit') !== null);
		expect(document.querySelector('.fast-view')).toBeNull();
		expect(backend.callsTo('viewer_open').length).toBeGreaterThan(0);
	});

	it('Text on a giant log keeps the Frames bar above the windowed editable editor', async () => {
		backend.on('file_probe', () => ({ size: 500 * 1024 * 1024, binary: false, longLines: false }));
		const LINES = Array.from({ length: 100 }, (_, i) => `   0.00000${i % 10} 1  100  Rx   d 1 0${i % 10}`);
		backend.on('viewer_open', () => ({ docId: 3, lineCount: LINES.length, language: '', syntaxName: 'Plain Text', symbols: [] }));
		backend.on('viewer_text', ({ start, end }: { start: number; end: number }) => ({
			startLine: start,
			lineCount: LINES.length,
			lines: LINES.slice(start, end + 1)
		}));
		backend.on('viewer_edit', () => ({ lineCount: LINES.length, rehighlightFrom: 0 }));
		backend.on('viewer_close', () => null);
		mockRawDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\logs\\huge.asc');
		await waitForReady(() => document.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
		click(document.querySelector('.can-text')!);
		// The windowed editor and the Frames bar share one wrapper — the editor positions
		// itself absolutely and would otherwise cover the bar (the 13 GB case).
		await waitForReady(() => document.querySelector('.can-text-wrap .doc-edit') !== null);
		const wrap = document.querySelector('.can-text-wrap')!;
		expect(wrap.querySelector('.can-text-bar .can-frames')).not.toBeNull();
		expect(backend.callsTo('read_file')).toHaveLength(0);
		// Frames returns to the raw frame view and releases the viewer's document.
		const closesBefore = backend.callsTo('viewer_close').length;
		click(wrap.querySelector('.can-frames')!);
		await waitForReady(() => document.querySelector('.can-raw-view') !== null);
		expect(backend.callsTo('viewer_close').length).toBeGreaterThan(closesBefore);
	});

	it('the filter bar narrows the tables to the chosen ids and channel', async () => {
		await openStats('C:\\logs\\filter.blf');
		// The identifier column of each row (the first .can-left; the type column is one too).
		const idsOf = (): string[] => Array.from(document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`)).map((r) => r.querySelector('.can-left')!.textContent!);
		// All three identifiers before any filter.
		expect(document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`).length).toBe(3);
		expect(texts(`${STATS_VIEW} .can-summary .can-summary-value`)).toContain((3_500).toLocaleString());

		// Only ids in 0x100-0x2FF: 0x100 and 0x200 remain, 0x18FF0001 is gone.
		const filter = document.querySelector<HTMLInputElement>(`${STATS_VIEW} .can-filter`)!;
		filter.value = '100-2FF';
		filter.dispatchEvent(new Event('input'));
		expect(document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`).length).toBe(2);
		expect(idsOf()).toEqual(['0x100', '0x200']);
		// The summary follows the filtered channels, not the whole log.
		expect(texts(`${STATS_VIEW} .can-summary .can-summary-value`)).toContain((3_500).toLocaleString());

		// The channel select narrows to channel 2: only 0x200 remains.
		const channel = document.querySelector<HTMLSelectElement>(`${STATS_VIEW} .can-channel`)!;
		channel.value = '2';
		channel.dispatchEvent(new Event('change'));
		expect(idsOf()).toEqual(['0x200']);
		expect(texts(`${STATS_VIEW} .can-summary .can-summary-value`)).toContain('500');

		// A filter nothing matches says so instead of an empty table.
		filter.value = 'fff';
		filter.dispatchEvent(new Event('input'));
		expect(document.querySelector(`${STATS_VIEW} .can-messages .can-empty`)!.textContent).toContain('No identifiers match');
	});

	it('clicking an identifier opens the cycle analysis with its charts and lost frames', async () => {
		await openStats('C:\\logs\\analysis.blf');
		click(document.querySelector(`${STATS_VIEW} .can-messages .can-table-row`));
		await waitForReady(() => document.querySelector('.can-analysis .can-chart') !== null);
		const asked = backend.callsTo('can_intervals')[0]!;
		expect(asked.path).toBe('C:\\logs\\analysis.blf');
		expect(asked.channel).toBe(1);
		expect(asked.id).toBe(256);
		expect(asked.extended).toBe(false);
		// The panel reports the cycle and the frame loss.
		expect(document.querySelector('.can-analysis .can-section-title')!.textContent).toContain('0x100');
		expect(document.querySelector('.can-analysis-missed')!.textContent).toContain('1 frame lost in 1 gap');
		const values = texts('.can-analysis .can-summary-value');
		expect(values.some((v) => v.includes('ms'))).toBe(true);
		// Two charts: the cycle series (with the missed point marked) and the histogram.
		const charts = document.querySelectorAll('.can-analysis svg.can-chart');
		expect(charts.length).toBe(2);
		expect(charts[0]!.querySelectorAll('circle.can-chart-missed').length).toBe(1);
		expect(charts[0]!.querySelector('path.can-chart-line')).not.toBeNull();
		expect(charts[1]!.querySelectorAll('rect.can-chart-bar').length).toBeGreaterThan(0);

		// Close dismisses the panel.
		click(document.querySelector('.can-analysis-close'));
		expect(document.querySelector('.can-analysis')).toBeNull();
	});

	it('the convert button writes the log out in the chosen format', async () => {
		await openStats('C:\\logs\\drive.blf');
		dialog.save.mockImplementation(async () => {
			backend.dialog.saveResult = 'C:\\logs\\drive.asc';
			return backend.dialog.saveResult;
		});
		click(document.querySelector(`${STATS_VIEW} .can-convert`));
		// The format quick input: pick the first choice (the other format, ASC for a BLF).
		await waitForReady(() => document.querySelector('.quick-input .row') !== null);
		click(document.querySelector('.quick-input .row'));
		await waitForReady(() => backend.callsTo('convert_can_log').length === 1);
		const converted = backend.callsTo('convert_can_log')[0]!;
		expect(converted.from).toBe('C:\\logs\\drive.blf');
		expect(converted.to).toBe('C:\\logs\\drive.asc');
		expect(converted.format).toBe('asc');
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .hex-status`)!.textContent!.includes(`Exported ${(5_678).toLocaleString()} frames`));
	});

	it('a log with more identifiers than the response cap notes it instead of flooding the table', async () => {
		backend.on('can_log_stats', () => ({ ...STATS, messages: STATS.messages.slice(0, 1), messagesTruncated: 12_345 }));
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		group.openCanStats('C:\\logs\\huge.blf');
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-summary`) !== null);
		expect(document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`).length).toBe(1);
		expect(document.querySelector(`${STATS_VIEW} .hex-status`)!.textContent).toContain(`top 1 of ${(12_346).toLocaleString()} identifiers shown`);
	});

	it('an .asc opens the same analysis', async () => {
		await openStats('C:\\logs\\trace.asc');
		expect(backend.callsTo('can_log_stats').at(-1)!.path).toBe('C:\\logs\\trace.asc');
	});

	it('a parse failure shows the error instead of an empty table', async () => {
		backend.on('can_log_stats', () => {
			throw new Error('not a BLF file (missing LOGG signature)');
		});
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		group.openCanStats('C:\\logs\\broken.blf');
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-error`) !== null);
		expect(document.querySelector(`${STATS_VIEW} .can-error`)!.textContent).toContain('missing LOGG signature');
	});

	it('drops the "Parsing the log…" placeholder once the statistics land', async () => {
		await openStats('C:\\logs\\drive.blf');
		expect(document.querySelector(`${STATS_VIEW} .can-loading`)).toBeNull();
	});

	it('a late answer for a superseded selection is dropped; a filter re-render keeps the panel', async () => {
		await openStats('C:\\logs\\analysis.blf');
		const pending: ((intervals: CanIntervals) => void)[] = [];
		backend.on('can_intervals', ({ channel, id, extended }: { channel: number; id: number; extended: boolean }) =>
			new Promise<CanIntervals>((resolve) => { pending.push((answer: CanIntervals) => resolve({ ...answer, channel, id, extended })); }));
		const rows = () => Array.from(document.querySelectorAll(`${STATS_VIEW} .can-messages .can-table-row`));
		// Two analyses are kicked off in a row; only the last click owns the panel.
		click(rows()[0]!);
		await waitForReady(() => document.querySelector('.can-analysis-host .can-loading') !== null);
		click(rows()[1]!);
		// The first (superseded) answer arrives: it must not paint.
		pending.shift()!(INTERVALS);
		await new Promise((resolve) => setTimeout(resolve, 50));
		expect(document.querySelector('.can-analysis .can-chart')).toBeNull();
		expect(document.querySelector('.can-analysis-host .can-loading')).not.toBeNull();
		// The second answer paints the clicked identifier's panel.
		pending.shift()!(INTERVALS);
		await waitForReady(() => document.querySelector('.can-analysis .can-chart') !== null);
		expect(document.querySelector('.can-analysis .can-section-title')!.textContent).toContain('0x18FF0001');
		// A filter re-render redraws the panel from the cached answer - no third walk - and
		// the tables narrow underneath it.
		const walks = backend.callsTo('can_intervals').length;
		const filter = document.querySelector<HTMLInputElement>(`${STATS_VIEW} .can-filter`)!;
		filter.value = '100';
		filter.dispatchEvent(new Event('input'));
		expect(backend.callsTo('can_intervals').length).toBe(walks);
		expect(document.querySelector('.can-analysis .can-chart')).not.toBeNull();
	});

	it('the dashboard draws the per-channel load, rate and payload charts off the one walk', async () => {
		await openStats('C:\\logs\\charts.blf');
		// One line per channel on the load and rate charts, each in its palette colour.
		expect(document.querySelectorAll(`${STATS_VIEW} .can-section-load path.can-chart-line`).length).toBe(2);
		expect(document.querySelectorAll(`${STATS_VIEW} .can-section-rate path.can-chart-line`).length).toBe(2);
		expect(document.querySelector(`${STATS_VIEW} .can-section-load path.can-chart-line`)!.getAttribute('class')).toContain('can-series-0');
		expect(document.querySelector(`${STATS_VIEW} .can-section-load path.can-chart-line.can-series-1`)).not.toBeNull();
		// The legends name the channels.
		expect(texts(`${STATS_VIEW} .can-section-load .can-legend-chip`)).toEqual(['Channel 1', 'Channel 2']);
		// The payload distribution stacks one segment per channel per bin: bin 8 holds
		// both channels, bin 9 (FD 12) only channel 1 and the last bin (FD 64) only
		// channel 1 - four segments in all.
		expect(document.querySelectorAll(`${STATS_VIEW} .can-section-payload rect.can-chart-bar`).length).toBe(4);
		// The channel table carries the peak beside the average load: channel 1's burst
		// bucket (11232 arb bits + 7488 data bits in 1 s at 500 k / 2 M) is 2.62 % against
		// the 1.31 % average.
		const loads = (row: Element): string[] => Array.from(row.querySelectorAll('.can-load')).map((c) => c.textContent!);
		expect(loads(document.querySelector(`${STATS_VIEW} .can-channels .can-table-row`)!)).toEqual(['1.31 %', '2.62 %']);

		// The channel select narrows the charts to the one channel's series.
		const channel = document.querySelector<HTMLSelectElement>(`${STATS_VIEW} .can-channel`)!;
		channel.value = '2';
		channel.dispatchEvent(new Event('change'));
		expect(document.querySelectorAll(`${STATS_VIEW} .can-section-load path.can-chart-line`).length).toBe(1);
		expect(texts(`${STATS_VIEW} .can-section-load .can-legend-chip`)).toEqual(['Channel 2']);

		// A rate change recomputes every load figure from the same buckets - the shown
		// channel 2 at 1 Mbit/s (18720 bits over 10 s; the peak bucket 9360 over 5 s) -
		// without a second backend call.
		const walks = backend.callsTo('can_log_stats').length;
		const arb = document.querySelector<HTMLSelectElement>(`${STATS_VIEW} .can-channels .can-table-row .can-rate-arb`)!;
		arb.value = '1000000';
		arb.dispatchEvent(new Event('change'));
		expect(loads(document.querySelector(`${STATS_VIEW} .can-channels .can-table-row`)!)).toEqual(['0.19 %', '0.19 %']);
		expect(backend.callsTo('can_log_stats').length).toBe(walks);
	});

	it('hovering a dashboard chart reads the values at the cursor: crosshair, dots, tooltip', async () => {
		await openStats('C:\\logs\\hover.blf');
		// jsdom lays nothing out; the hover layer maps the pointer through the svg's own
		// rect, which the test fixes at the viewBox size so a clientX lands where it says.
		const viewBoxRect = (height: number) => ({ left: 0, top: 0, width: 800, height, right: 800, bottom: height }) as DOMRect;
		const hover = (selector: string, clientX: number, height = 200): SVGElement => {
			const svg = document.querySelector(`${STATS_VIEW} ${selector}`)! as SVGElement;
			svg.getBoundingClientRect = () => viewBoxRect(height);
			svg.dispatchEvent(new MouseEvent('mousemove', { clientX, clientY: 100, bubbles: true }));
			return svg;
		};
		const rowTexts = (host: Element): string[] => Array.from(host.querySelectorAll('.can-chart-tip-row')).map((r) => r.textContent!);

		// x=400 of [0, 9] s is 4.23 s: the indicator SNAPS to the nearest sample x=4 (it
		// steps between samples, ECharts-style) — the axis labels it, and each channel's
		// dot sits on it: channel 1's covering bucket is [4, 5) s (1.1648 % at 500 k / 2 M),
		// channel 2's is [0, 5) s (0.3744 %, the dot clamped into its window).
		hover('.can-section-load svg.can-chart', 400);
		const tip = document.querySelector(`${STATS_VIEW} .can-section-load .can-chart-tip`)!;
		expect(tip.querySelector('.can-chart-tip-head')!.textContent).toBe('4.0 s');
		expect(rowTexts(tip)).toEqual(['Channel 11.16 %', 'Channel 20.37 %']);
		// The crosshair, the axis label and both dots meet at the snapped sample.
		const snapPx = 56 + (4 / 9) * (800 - 12 - 56);
		expect(Number(document.querySelector(`${STATS_VIEW} .can-section-load .can-chart-cross`)!.getAttribute('x1'))).toBeCloseTo(snapPx, 3);
		expect(document.querySelector(`${STATS_VIEW} .can-section-load .can-chart-axislabel-text`)!.textContent).toBe('4.0 s');
		const dots = document.querySelectorAll(`${STATS_VIEW} .can-section-load .can-chart-dot`);
		expect(dots.length).toBe(2);
		for (const dot of dots) expect(Number(dot.getAttribute('cx'))).toBeCloseTo(snapPx, 3);
		// Leaving the chart clears the whole readout.
		document.querySelector(`${STATS_VIEW} .can-section-load svg.can-chart`)!.dispatchEvent(new MouseEvent('mouseleave'));
		expect(document.querySelector(`${STATS_VIEW} .can-section-load .can-chart-tip`)).toBeNull();
		expect(document.querySelector(`${STATS_VIEW} .can-section-load .can-chart-axislabel`)).toBeNull();

		// The rate chart reads the same buckets' frame rates.
		hover('.can-section-rate svg.can-chart', 400, 160);
		expect(rowTexts(document.querySelector(`${STATS_VIEW} .can-section-rate .can-chart-tip`)!)).toEqual(['Channel 1289 fr/s', 'Channel 250 fr/s']);

		// The payload chart lights the length bin under the cursor, labels it on the axis
		// and totals it: bin 8 holds 1000 of channel 1's frames and 500 of channel 2's.
		// 16 bins share the 732-unit plot, so each column is 732 / 16 wide.
		hover('.can-section-payload svg.can-chart', 56 + 8 * (732 / 16) + 10, 170);
		const payTip = document.querySelector(`${STATS_VIEW} .can-section-payload .can-chart-tip`)!;
		expect(payTip.querySelector('.can-chart-tip-head')!.textContent).toBe('8 B');
		expect(rowTexts(payTip)).toEqual([`Channel 1${(1_000).toLocaleString()}`, `Channel 2${(500).toLocaleString()}`, `Total${(1_500).toLocaleString()}`]);
		expect(document.querySelector(`${STATS_VIEW} .can-section-payload .can-chart-col`)).not.toBeNull();
		expect(document.querySelector(`${STATS_VIEW} .can-section-payload .can-chart-axislabel-text`)!.textContent).toBe('8 B');

		// The last bin receives the FD 64-byte frames: hovering the "64" column reads
		// channel 1's 200 and no channel 2 — the frames the off-by-one backend used to
		// fold into the "48" column, leaving "64" permanently empty.
		document.querySelector(`${STATS_VIEW} .can-section-payload svg.can-chart`)!.dispatchEvent(new MouseEvent('mouseleave'));
		hover('.can-section-payload svg.can-chart', 56 + 15 * (732 / 16) + 10, 170);
		const lastTip = document.querySelector(`${STATS_VIEW} .can-section-payload .can-chart-tip`)!;
		expect(lastTip.querySelector('.can-chart-tip-head')!.textContent).toBe('64 B');
		expect(rowTexts(lastTip)).toEqual([`Channel 1${(200).toLocaleString()}`, `Channel 2${(0).toLocaleString()}`, `Total${(200).toLocaleString()}`]);
	});

	it('hovering the analysis charts reads the cycle sample and the histogram bin', async () => {
		await openStats('C:\\logs\\analysis-hover.blf');
		click(document.querySelector(`${STATS_VIEW} .can-messages .can-table-row`));
		await waitForReady(() => document.querySelectorAll('.can-analysis svg.can-chart').length === 2);
		const [series, histogram] = Array.from(document.querySelectorAll('.can-analysis svg.can-chart')) as SVGElement[];

		// x=642 of [0, 0.05] s is 0.0401 s: the indicator snaps to the 0.04 s sample - the
		// interval the frame-loss check blames - so the tooltip carries its cycle and note,
		// and the axis labels the snapped time.
		series.getBoundingClientRect = () => ({ left: 0, top: 0, width: 800, height: 240, right: 800, bottom: 240 }) as DOMRect;
		series.dispatchEvent(new MouseEvent('mousemove', { clientX: 642, clientY: 100, bubbles: true }));
		const tip = document.querySelector('.can-analysis .can-chart-tip')!;
		expect(tip.querySelector('.can-chart-tip-head')!.textContent).toBe('0.04 s');
		expect(Array.from(tip.querySelectorAll('.can-chart-tip-row')).map((r) => r.textContent!)).toEqual(['cycle30 ms']);
		expect(tip.querySelector('.can-chart-tip-note')!.textContent).toBe('missed frame');
		expect(series.querySelector('.can-chart-axislabel-text')!.textContent).toBe('0.04 s');
		series.dispatchEvent(new MouseEvent('mouseleave'));

		// The histogram lights the bin under the cursor and labels its range on the axis:
		// bin 0 counts 800 frames of 9.5-10 ms.
		histogram.getBoundingClientRect = () => ({ left: 0, top: 0, width: 800, height: 200, right: 800, bottom: 200 }) as DOMRect;
		histogram.dispatchEvent(new MouseEvent('mousemove', { clientX: 100, clientY: 100, bubbles: true }));
		const histTip = document.querySelector('.can-analysis .can-chart-tip')!;
		expect(histTip.querySelector('.can-chart-tip-head')!.textContent).toBe('9.5 – 10 ms');
		expect(Array.from(histTip.querySelectorAll('.can-chart-tip-row')).map((r) => r.textContent!)).toEqual([`frames${(800).toLocaleString()}`]);
		expect(histogram.querySelector('.can-chart-axislabel-text')!.textContent).toBe('9.5 – 10 ms');
	});

	it('the sashes resize the panes, persist the shares, and a double-click resets', async () => {
		await openStats('C:\\logs\\panes.blf');
		const left = document.querySelector(`${STATS_VIEW} .can-pane-left`) as HTMLElement;
		const right = document.querySelector(`${STATS_VIEW} .can-pane-right`) as HTMLElement;
		const top = document.querySelector(`${STATS_VIEW} .can-dash-top`) as HTMLElement;
		const messages = document.querySelector(`${STATS_VIEW} .can-pane-messages`) as HTMLElement;
		// The defaults: 34/66 across, 62/38 down.
		expect(left.style.flexGrow).toBe('34');
		expect(top.style.flexGrow).toBe('62');
		// Drag the vertical sash 50 px right (jsdom's zero-width parents clamp to the cap).
		const drag = (target: Element, from: number, to: number): void => {
			target.dispatchEvent(new MouseEvent('mousedown', { clientX: from, clientY: from, bubbles: true }));
			document.dispatchEvent(new MouseEvent('mousemove', { clientX: to, clientY: to }));
			document.dispatchEvent(new MouseEvent('mouseup'));
		};
		drag(document.querySelector(`${STATS_VIEW} .can-sash.vertical`)!, 100, 150);
		expect(left.style.flexGrow).toBe('82');
		expect(right.style.flexGrow).toBe('18');
		expect(JSON.parse(localStorage.getItem('ggstudio.canStats.layout')!)).toEqual({ left: 82, top: 62 });
		// Drag the horizontal sash down: the dashboard above takes more height, capped
		// (jsdom's zero-height parents clamp the share to the cap).
		drag(document.querySelector(`${STATS_VIEW} .can-sash.horizontal`)!, 200, 300);
		expect(top.style.flexGrow).toBe('85');
		expect(messages.style.flexGrow).toBe('15');
		// Dragging it back up hands the height to the messages table, capped at the floor.
		drag(document.querySelector(`${STATS_VIEW} .can-sash.horizontal`)!, 300, 200);
		expect(top.style.flexGrow).toBe('20');
		expect(messages.style.flexGrow).toBe('80');
		// A double-click resets the whole layout to the defaults (both shares) and saves them.
		document.querySelector(`${STATS_VIEW} .can-sash.vertical`)!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
		expect(left.style.flexGrow).toBe('34');
		expect(right.style.flexGrow).toBe('66');
		expect(top.style.flexGrow).toBe('62');
		expect(messages.style.flexGrow).toBe('38');
		expect(JSON.parse(localStorage.getItem('ggstudio.canStats.layout')!)).toEqual({ left: 34, top: 62 });
	});

	it('the status bar separates the live walk from the sections that fill in late', async () => {
		let release!: (stats: CanLogStats) => void;
		backend.on('can_log_stats', () => new Promise<CanLogStats>((resolve) => { release = resolve; }));
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		group.openCanStats('C:\\logs\\slow.blf');
		// While the walk runs: the chip pulses, the progress strip moves, and the sections
		// hold their parse placeholders - the tables have not been invented early.
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-live-parsing`) !== null);
		expect(document.querySelectorAll(`${STATS_VIEW} .can-loading`).length).toBeGreaterThan(0);
		expect(document.querySelector(`${STATS_VIEW} .can-summary`)).toBeNull();
		const args = backend.callsTo('can_log_stats')[0]!;
		(args.onProgress as Channel<CanProgress>).send({ frames: 10, bytes: 500, totalBytes: 1000 });
		expect(document.querySelector(`${STATS_VIEW} .can-live-text`)!.textContent).toContain('50%');
		// jsdom's CSSOM normalises '50.0%' on read-back.
		expect((document.querySelector(`${STATS_VIEW} .can-progress i`) as HTMLElement).style.width).toBe('50%');
		// The answer lands: the pulsing stands down and the sections fill in.
		release(STATS);
		await waitForReady(() => document.querySelector(`${STATS_VIEW} .can-summary`) !== null);
		expect(document.querySelector(`${STATS_VIEW} .can-live-parsing`)).toBeNull();
		expect(document.querySelector(`${STATS_VIEW} .can-loading`)).toBeNull();
		expect(document.querySelector(`${STATS_VIEW} .can-live-text`)!.textContent).toContain((3_500).toLocaleString());
	});

	it('an open analysis survives a rate change from its cached answer, without a re-walk', async () => {
		await openStats('C:\\logs\\analysis.blf');
		click(document.querySelector(`${STATS_VIEW} .can-messages .can-table-row`));
		await waitForReady(() => document.querySelector('.can-analysis .can-chart') !== null);
		const walks = backend.callsTo('can_intervals').length;
		const select = document.querySelector<HTMLSelectElement>(`${STATS_VIEW} .can-channels .can-table-row .can-rate-arb`)!;
		select.value = '1000000';
		select.dispatchEvent(new Event('change'));
		expect(backend.callsTo('can_intervals').length).toBe(walks);
		expect(document.querySelector('.can-analysis .can-chart')).not.toBeNull();
	});

	it('the analysis charts label their axes in the units the data carries', async () => {
		await openStats('C:\\logs\\axis.blf');
		backend.on('can_intervals', () => ({
			...INTERVALS,
			points: [{ tS: 0.01, cycleS: 0.01, missed: false }, { tS: 0.02, cycleS: 0.01, missed: false }],
			histogram: [{ fromS: 0.0095, toS: 0.01, count: 800 }, { fromS: 0.01, toS: 0.0105, count: 150 }]
		}));
		click(document.querySelector(`${STATS_VIEW} .can-messages .can-table-row`));
		await waitForReady(() => document.querySelectorAll('.can-analysis svg.can-chart').length === 2);
		const [series, histogram] = Array.from(document.querySelectorAll('.can-analysis svg.can-chart'));
		const tickTexts = (svg: Element): (string | null)[] => Array.from(svg.querySelectorAll('text')).map((t) => t.textContent);
		// The series' y is cycle time: a 0.01 s cycle shows as a 10 ms tick, the unit named.
		expect(tickTexts(series!)).toContain('10');
		expect(tickTexts(series!)).toContain('ms');
		// The histogram's y is a frame count (ticks, no unit); its x is the cycle in ms.
		expect(tickTexts(histogram!)).toContain('500');
		expect(Array.from(histogram!.querySelectorAll('text')).every((t) => t.getAttribute('x') !== '4')).toBe(true);
		expect(tickTexts(histogram!).some((t) => t !== null && t.endsWith('ms'))).toBe(true);
	});
	it('renders symbolic message names and opens the CANoe frame detail inspector on row click', async () => {
		const CANOE_LINES: CanFrameLine[] = [
			{
				index: 0,
				tS: 0.001149,
				channel: 2,
				id: 0x21d,
				name: 'RLA_WorkSts_20ms',
				extended: false,
				fd: true,
				brs: true,
				esi: false,
				remote: false,
				error: false,
				tx: false,
				dlc: 13,
				dataHex: '00 00 00 00 00 00 FF FF',
				durationNs: 220984,
				bitCount: 371,
				flags: {
					raw: 0x303000,
					nerr: false,
					highVoltageWakeup: false,
					remote: false,
					txAck: false,
					txReq: false,
					srr: false,
					r0: false,
					r1: false,
					fdf: true,
					brs: true,
					esi: false,
					burst: false,
					singleShotFailed: false,
					singleShotDisturbed: false,
					internalFlags: 3
				},
				crc: {
					raw: 0x8016bda7,
					value: 0x16bda7,
					isoFormat: true,
					stuffCount: 0,
					stuffCountParity: false
				},
				btrArb: {
					raw: 0x50a00150,
					quartzMhz: 80,
					prescaler: 1,
					btlCycles: 160,
					samplingPointPct: 80,
					bitrateBps: 500_000
				},
				btrData: {
					raw: 0x4b280150,
					quartzMhz: 80,
					prescaler: 1,
					btlCycles: 40,
					samplingPointPct: 75,
					bitrateBps: 2_000_000
				},
				btrExtArb: {
					raw: 0x20001f7e,
					quartzCode: 2,
					quartzMhz: 80,
					prescaler: 1,
					tseg1: 127,
					tseg2: 32,
					btlCycles: 160,
					samplingPointPct: 80.0,
					bitrateBps: 500_000
				},
				btrExtData: {
					raw: 0x2000091c,
					quartzCode: 2,
					quartzMhz: 80,
					prescaler: 1,
					tseg1: 29,
					tseg2: 10,
					btlCycles: 40,
					samplingPointPct: 75.0,
					bitrateBps: 2_000_000
				}
			}
		];
		backend.on('can_log_open', () => ({ docId: 88, totalBytes: 512, startTimestampS: null }));
		backend.on('can_log_count', () => ({ parsed: CANOE_LINES.length, done: true, error: null, channels: [2] }));
		backend.on('can_log_frames', ({ start, end }) => CANOE_LINES.slice(start as number, end as number));
		backend.on('can_log_close', () => undefined);

		const view = new CanRawView('/tmp/canoe.asc');
		document.body.append(view.root);
		view.scroll.setViewport(400);
		await waitForReady(() => view.root.querySelectorAll('.can-raw-rows .can-raw-row').length === 1);

		// Name column is hidden by default even when names exist; checking the toggle reveals it.
		expect(view.root.hasAttribute('data-no-names')).toBe(true);
		const nameToggle = view.root.querySelector<HTMLLabelElement>('.can-name-toggle')!;
		const nameCheck = view.root.querySelector<HTMLInputElement>('.can-name-check')!;
		expect(nameToggle.hidden).toBe(false);
		expect(nameCheck.checked).toBe(false);
		nameCheck.checked = true;
		nameCheck.dispatchEvent(new Event('change'));
		expect(view.root.hasAttribute('data-no-names')).toBe(false);
		expect(texts('.can-raw-rows .can-raw-row .can-raw-name')).toEqual(['RLA_WorkSts_20ms']);
		nameCheck.checked = false;
		nameCheck.dispatchEvent(new Event('change'));
		expect(view.root.hasAttribute('data-no-names')).toBe(true);
		const detail = view.root.querySelector<HTMLElement>('.can-raw-detail')!;
		expect(detail.hidden).toBe(true);

		const row = view.root.querySelector<HTMLElement>('.can-raw-rows .can-raw-row')!;
		click(row);
		expect(detail.hidden).toBe(false);
		expect(row.classList.contains('can-raw-selected')).toBe(true);
		const detailText = detail.textContent ?? '';
		expect(detailText).toContain('RLA_WorkSts_20ms');
		expect(detailText).toContain('220.984 µs');
		expect(detailText).toContain('371 bits');
		expect(detailText).toContain('0x303000');
		expect(detailText).toContain('FDF');
		expect(detailText).toContain('BRS');
		expect(detailText).toContain('0x16BDA7');
		expect(detailText).toContain('ISO CAN FD');
		expect(detailText).toContain('500 kbps');
		expect(detailText).toContain('2 Mbps');
		expect(detailText).toContain('TSEG1 127');
		expect(detailText).toContain('TSEG2 10');

		// Clicking close dismisses the inspector and clears row selection.
		click(detail.querySelector('.can-raw-detail-close')!);
		expect(detail.hidden).toBe(true);
		expect(row.classList.contains('can-raw-selected')).toBe(false);
		view.dispose();
	});
	it('every column in the raw trace and statistics tables can be dragged to resize, persists, and double-click resets', async () => {
		const dragCol = (handle: Element, fromX: number, toX: number): void => {
			handle.dispatchEvent(new MouseEvent('mousedown', { button: 0, clientX: fromX, bubbles: true, cancelable: true }));
			document.dispatchEvent(new MouseEvent('mousemove', { clientX: toX, bubbles: true }));
			document.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
		};

		try {
			// A nameless log (e.g. BLF) hides both the Name column and its toggle, so resizing
			// emits 8 grid tracks matching the 8 visible columns.
			mockRawDoc();
			const raw = new CanRawView('/tmp/resize.blf');
			document.body.append(raw.root);
			await waitForReady(() => raw.root.querySelectorAll('.can-raw-rows .can-raw-row').length > 0);
			expect(raw.root.hasAttribute('data-no-names')).toBe(true);
			expect(raw.root.querySelector<HTMLElement>('.can-name-toggle')!.hidden).toBe(true);
			const rawHandles = raw.root.querySelectorAll('.can-raw-head .can-col-resizer');
			expect(rawHandles.length).toBe(9);
			// Widen the ID column (index 3, default 96px) by +44px -> 140px.
			dragCol(rawHandles[3]!, 100, 144);
			expect(raw.root.style.getPropertyValue('--can-raw-cols')).toBe('64px 96px 20px 140px 28px 96px 24px max-content');
			expect(JSON.parse(localStorage.getItem('ggstudio.canRaw.cols')!)).toEqual([64, 96, 20, 140, 140, 28, 96, 24, null]);
			// Resize the Data column (index 8, default max-content -> starts at 180px fallback in jsdom) by +40px -> 220px.
			dragCol(rawHandles[8]!, 200, 240);
			expect(raw.root.style.getPropertyValue('--can-raw-cols')).toBe('64px 96px 20px 140px 28px 96px 24px 220px');
			// Double-clicking each resized handle resets it back to default and clears the override.
			rawHandles[3]!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
			rawHandles[8]!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
			expect(raw.root.style.getPropertyValue('--can-raw-cols')).toBe('');
			raw.dispose();

			// Statistics Channels & Messages tables also have resizers on every column.
			await openStats('C:\\logs\\resize.blf');
			const chHandles = document.querySelectorAll(`${STATS_VIEW} .can-channels .can-col-resizer`);
			const msgHandles = document.querySelectorAll(`${STATS_VIEW} .can-messages .can-col-resizer`);
			expect(chHandles.length).toBe(9);
			expect(msgHandles.length).toBe(9);
			dragCol(chHandles[0]!, 100, 150);
			const chHost = document.querySelector<HTMLElement>(`${STATS_VIEW} .can-section-channels .can-section-body`)!;
			expect(chHost.style.getPropertyValue('--can-ch-cols')).toContain('146px');
			dragCol(msgHandles[3]!, 100, 140);
			const msgHost = document.querySelector<HTMLElement>(`${STATS_VIEW} .can-section-messages .can-section-body`)!;
			expect(msgHost.style.getPropertyValue('--can-msg-cols')).toContain('104px');
			// Double-click resets the resized column.
			msgHandles[3]!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
			expect(msgHost.style.getPropertyValue('--can-msg-cols')).toBe('');
		} finally {
			localStorage.removeItem('ggstudio.canRaw.cols');
			localStorage.removeItem('ggstudio.canStats.chCols');
			localStorage.removeItem('ggstudio.canStats.msgCols');
		}
	});
});

describe('CAN responsive form (the phone / narrow layout, canLayout.ts)', () => {
	/** Forces the view's own width and settles the form watch — a scripted layout has no
	 *  resize event to ride. */
	const setWidth = (view: { root: HTMLElement; form: { check(): void } }, width: number): void => {
		view.root.getBoundingClientRect = () => ({ left: 0, top: 0, right: width, bottom: 700, width, height: 700, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
		view.form.check();
	};

	/** A touch pointer event (imageViewer's helper shape, the CAN suite's own copy). */
	const finger = (target: Element, type: string, x: number, y: number): void => {
		target.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, pointerId: 7, pointerType: 'touch', isPrimary: true }));
	};

	it('the statistics dashboard takes the narrow form: meta-wrapped rows, compact charts, the sort sheet', async () => {
		mockStats();
		const view = new CanLogView('C:\logs\phone.blf');
		document.body.append(view.root);
		try {
			await waitForReady(() => view.root.querySelector('.can-summary') !== null);
			// Wide first (jsdom lays nothing out): the board draws at the wide viewBox.
			expect(view.root.hasAttribute('data-compact')).toBe(false);
			expect(view.root.querySelector('.can-section-load svg.can-chart')!.getAttribute('viewBox')).toBe('0 0 800 200');
			setWidth(view, 390);
			expect(view.root.hasAttribute('data-compact')).toBe(true);
			// The channel and identifier rows carry their counts on one wrapped meta line —
			// the two-line cards the narrow tables draw.
			expect(view.root.querySelectorAll('.can-ch-grid .can-ch-meta .can-num').length).toBe(10);
			expect(view.root.querySelectorAll('.can-msg-grid .can-msg-meta span').length).toBe(21);
			// The charts redraw at the compact viewBox: a phone's width keeps them legible.
			expect(view.root.querySelector('.can-section-load svg.can-chart')!.getAttribute('viewBox')).toBe('0 0 400 200');
			// The sort the wide column headers own rides the Messages head's sheet: pick
			// Identifier (descending: channel, then id — 0x200 first), then the direction row
			// flips it ascending.
			const idsOf = (): string[] => Array.from(view.root.querySelectorAll('.can-messages .can-table-row')).map((r) => r.querySelector('.can-left')!.textContent!);
			expect(idsOf()).toEqual(['0x100', '0x18FF0001 x', '0x200']);
			click(view.root.querySelector('.can-sort-menu')!);
			expect(view.root.querySelector<HTMLElement>('.can-sheet-scrim')!.hidden).toBe(false);
			// The open takes the focus into the sheet (the ⋯ button left it outside the
			// scrim's Escape path): the first row holds it, and an Escape bubbling from it
			// closes the sheet.
			expect((document.activeElement as Element | null)?.classList.contains('can-sheet-action')).toBe(true);
			document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
			expect(view.root.querySelector<HTMLElement>('.can-sheet-scrim')!.hidden).toBe(true);
			click(view.root.querySelector('.can-sort-menu')!);
			click(Array.from(view.root.querySelectorAll('.can-sheet .can-sheet-action')).find((r) => r.textContent!.includes('Identifier'))!);
			expect(idsOf()).toEqual(['0x200', '0x18FF0001 x', '0x100']);
			click(view.root.querySelector('.can-sort-menu')!);
			click(Array.from(view.root.querySelectorAll('.can-sheet .can-sheet-action')).find((r) => r.textContent!.includes('Descending'))!);
			expect(idsOf()).toEqual(['0x100', '0x18FF0001 x', '0x200']);
			// Back wide: the sort menu stands down and the charts return to the wide board.
			setWidth(view, 1200);
			expect(view.root.hasAttribute('data-compact')).toBe(false);
			expect(view.root.querySelector('.can-section-load svg.can-chart')!.getAttribute('viewBox')).toBe('0 0 800 200');
		} finally {
			// The vm pool shares one jsdom per worker: nothing may outlive the test.
			view.root.remove();
		}
	});

	it('the raw trace takes the narrow form: the ⋯ sheet adopts the filters, the rows grow, a drag scrolls', async () => {
		setCanPointerOverride('coarse');
		try {
			let analyzed = 0;
			mockFilteredDoc();
			const view = new CanRawView('/tmp/phone.asc', { onAnalyze: () => analyzed++ });
			document.body.append(view.root);
			view.scroll.setViewport(400);
			await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
			setWidth(view, 390);
			expect(view.root.hasAttribute('data-compact')).toBe(true);
			expect(view.root.getAttribute('data-pointer')).toBe('coarse');
			// A finger's rows: the model and the CSS share the taller height.
			expect(view.scroll.rowHeight).toBe(30);
			// The viewport owns its gestures — the phone's page pager steps aside.
			expect(view.root.querySelector('.can-raw-viewport')!.hasAttribute('data-owns-gestures')).toBe(true);
			// ⋯ opens the sheet: the direction and type selects move in as themselves (the
			// very node, its state and listeners intact) and the toolbar stops carrying them.
			const dirInToolbar = view.root.querySelector<HTMLElement>('.can-toolbar .can-dir')!;
			expect(dirInToolbar).not.toBeNull();
			click(view.root.querySelector('.can-more')!);
			const sheet = view.root.querySelector<HTMLElement>('.can-sheet-scrim')!;
			expect(sheet.hidden).toBe(false);
			expect(sheet.querySelector('select.can-dir')).toBe(dirInToolbar);
			expect(view.root.querySelector('.can-toolbar .can-dir')).toBeNull();
			// The Statistics action drives the toolbar's own button.
			click(Array.from(sheet.querySelectorAll('.can-sheet-action')).find((r) => r.textContent!.includes('Statistics'))!);
			expect(analyzed).toBe(1);
			// A finger's drag over the viewport scrolls the frames: 60 px up at 30 px rows.
			const scroller = view.root.querySelector('.can-raw-scroll')!;
			finger(scroller, 'pointerdown', 100, 300);
			finger(scroller, 'pointermove', 100, 240);
			finger(scroller, 'pointerup', 100, 240);
			expect(view.scroll.top).toBeGreaterThan(0);
			// Back wide: the controls come home and the rows return to the precise height.
			setWidth(view, 1200);
			expect(view.root.hasAttribute('data-compact')).toBe(false);
			expect(view.scroll.rowHeight).toBe(20);
			expect(view.root.querySelector('.can-toolbar .can-dir')).not.toBeNull();
			view.dispose();
		} finally {
			setCanPointerOverride(null);
		}
	});

	it('a second finger neither hijacks nor ends the first one’s scroll drag', async () => {
		setCanPointerOverride('coarse');
		try {
			mockFilteredDoc();
			const view = new CanRawView('/tmp/twofingers.asc', { onAnalyze: () => undefined });
			document.body.append(view.root);
			view.scroll.setViewport(400);
			await waitForReady(() => view.scroll.rowCount === FILTER_LINES.length);
			setWidth(view, 390);
			const scroller = view.root.querySelector('.can-raw-scroll')!;
			const drag = (type: string, id: number, y: number): void => {
				scroller.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, clientX: 100, clientY: y, pointerId: id, pointerType: 'touch', isPrimary: id === 7 }));
			};
			const before = view.scroll.top;
			drag('pointerdown', 7, 300);
			drag('pointermove', 7, 280); // the first finger: 20 px
			drag('pointerdown', 8, 320); // a second finger lands
			// Its wild move must not re-anchor the drag (the old jump) — and the model only
			// ever sees the first finger's steps: 20 px, then 60 px.
			drag('pointermove', 8, 100);
			drag('pointermove', 7, 220);
			drag('pointerup', 7, 220);
			drag('pointerup', 8, 100); // the second finger's lift ends nothing further
			// The model's top is in rows: 80 px of the one finger's travel over its row height.
			expect(view.scroll.top - before).toBeCloseTo(80 / view.scroll.rowHeight, 6);
			view.dispose();
		} finally {
			setCanPointerOverride(null);
		}
	});

	it('a finger reads a chart: the press shows the values under it, the lift lingers', async () => {
		mockStats();
		const view = new CanLogView('C:\logs\touchchart.blf');
		document.body.append(view.root);
		try {
			await waitForReady(() => view.root.querySelector('.can-section-load svg.can-chart') !== null);
			setWidth(view, 390);
			const svg = view.root.querySelector('.can-section-load svg.can-chart')! as SVGElement;
			// The compact board maps a pointer through its own 400-unit rect.
			svg.getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 200, right: 400, bottom: 200 }) as DOMRect;
			finger(svg, 'pointerdown', 200, 100);
			expect(view.root.querySelector('.can-section-load .can-chart-tip')).not.toBeNull();
			expect(view.root.querySelector('.can-section-load .can-chart-cross')).not.toBeNull();
			expect(view.root.querySelector('.can-section-load .can-chart-axislabel-text')).not.toBeNull();
			// The lift keeps the readout a moment for a touch has no hover to carry it.
			finger(svg, 'pointerup', 200, 100);
			expect(view.root.querySelector('.can-section-load .can-chart-tip')).not.toBeNull();
		} finally {
			view.root.remove();
		}
	});
});
