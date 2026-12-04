// The CAN database view: a .dbc opens straight into the message browser (never the
// text editor), the header names the database's shape, a click shows the picked
// frame's signals, the search box narrows the list through the backend's answer, and
// the decode panel sends the id and payload hex to the backend and reads the physical
// values back — with the Text button asking the caller for the text swap. The search
// reaches signals, comments and senders beside the frame names and ids, the sender
// dropdown filters the list, the bit-layout matrix spells each signal's bits, and the
// encoder packs physical values into the payload hex the decoder reads back.

import { afterEach, describe, expect, it } from 'vitest';

import { EditorGroup } from '../src/features/editor';
import { isDbcFile } from '../src/platform/fileIcons';
import { DbcView } from '../src/features/dbc';
import type { DbcMessage, DbcOpenResult, DbcSignal } from '../src/platform/ipc/dbc';
import { t } from '../src/platform/i18n';
import { updateSetting } from '../src/platform/settings';
import { backend } from './tauriMock';
import { click, texts } from './helpers';

afterEach(() => {
	document.getElementById('editorGroup')!.replaceChildren();
	backend.reset();
	updateSetting('locale', 'en');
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

const MESSAGES: DbcMessage[] = [
	{
		id: 0x100,
		name: 'EngineData',
		dlc: 8,
		transmitter: 'Engine',
		extended: false,
		comment: 'The engine frame',
		signals: [
			{
				name: 'VehicleSpeed',
				startBit: 24,
				length: 16,
				littleEndian: true,
				signed: false,
				scale: 0.01,
				offset: 0,
				min: 0,
				max: 655.35,
				unit: 'km/h',
				receivers: ['Gateway'],
				multiplex: null,
				comment: null,
				values: [{ value: 0, label: 'Stopped' }]
			},
			{
				name: 'Temperature',
				startBit: 40,
				length: 8,
				littleEndian: true,
				signed: true,
				scale: 1,
				offset: -40,
				min: -40,
				max: 215,
				unit: 'degC',
				receivers: ['Gateway', 'Diag'],
				multiplex: null,
				comment: null,
				values: []
			}
		]
	},
	{ id: 0x1f4, name: 'DiagRequest', dlc: 3, transmitter: 'Diag', extended: false, comment: null, signals: [] },
	{ id: 0x18ff0100, name: 'Status', dlc: 8, transmitter: 'Engine', extended: true, comment: null, signals: [] }
];

const DOC: DbcOpenResult = { docId: 7, version: 'Sample', nodes: ['Engine', 'Gateway', 'Diag'], messages: MESSAGES };

/** The plain backend: the doc opens, the decode answers the two signals. */
function mockDoc(): void {
	backend.on('dbc_open', () => DOC);
	backend.on('dbc_decode', ({ id }) =>
		id === 0x100
			? [
					{ name: 'VehicleSpeed', raw: 12345, value: 123.45, unit: 'km/h', label: null },
					{ name: 'Temperature', raw: -56, value: -96, unit: 'degC', label: null }
				]
			: []
	);
	backend.on('dbc_close', () => undefined);
}

describe('the CAN database routing', () => {
	it('a .dbc opens in the database view, not the text editor or the hex viewer', async () => {
		mockDoc();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\can\\powertrain.dbc');
		expect(document.querySelector('.dbc-view')).not.toBeNull();
		expect(document.querySelector('.cm-editor')).toBeNull();
		expect(document.querySelector('.hex-view')).toBeNull();
		expect(backend.callsTo('dbc_open')[0]!.path).toBe('C:\\can\\powertrain.dbc');
	});

	it('only .dbc routes this way', () => {
		expect(isDbcFile('a.dbc')).toBe(true);
		expect(isDbcFile('a.DBC')).toBe(true);
		expect(isDbcFile('a.asc')).toBe(false);
		expect(isDbcFile('dbc')).toBe(false);
	});
});

describe('the CAN database view', () => {
	it('renders every frame as a row with its hex id, dlc and sender', async () => {
		mockDoc();
		const view = new DbcView('C:\\can\\powertrain.dbc');
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === MESSAGES.length);
		expect(texts('.dbc-row .dbc-name-text')).toEqual(['EngineData', 'DiagRequest', 'Status']);
		expect(texts('.dbc-row .dbc-c-id')).toEqual(['0x100', '0x1F4', '0x18FF0100']);
		expect(texts('.dbc-row .dbc-c-dlc')).toEqual(['8', '3', '8']);
		// The extended frame carries its mark; the standard ones do not.
		expect(view.root.querySelectorAll('.dbc-row .dbc-ext').length).toBe(1);
		// The settled live chip names the frames and the nodes.
		await waitForReady(() => view.root.querySelector('.can-live-text')!.textContent!.includes('3 frames'));
		view.dispose();
		await waitForReady(() => backend.callsTo('dbc_close').length > 0);
		expect(backend.callsTo('dbc_close')[0]!.docId).toBe(7);
	});

	it('a frame click opens the detail pane: signals, comments and the value table label', async () => {
		mockDoc();
		const view = new DbcView('C:\\can\\powertrain.dbc');
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === MESSAGES.length);
		expect(document.querySelector('.dbc-detail-empty')).not.toBeNull();
		click(view.root.querySelectorAll('.dbc-row')[0]!);
		await waitForReady(() => view.root.querySelectorAll('.dbc-sig-row').length === 2);
		expect(texts('.dbc-sig-row .dbc-s-name')).toEqual(['VehicleSpeed', 'Temperature']);
		expect(texts('.dbc-sig-row .dbc-s-order')).toEqual(['Intel', 'Intel']);
		// The scale column spells the offset (`×1 − 40`), the value-table label rides
		// only in the decode output.
		expect(texts('.dbc-sig-row .dbc-s-scale')[1]).toContain('− 40');
		expect(document.querySelector('.dbc-detail .dbc-comment')!.textContent).toContain('engine frame');
		// The decode panel pre-fills the picked frame's id.
		const idInput = view.root.querySelector('.dbc-decode-id') as HTMLInputElement;
		expect(idInput.value).toBe('0x100');
		view.dispose();
	});

	it('the search box narrows the list by name and by hex id', async () => {
		mockDoc();
		const view = new DbcView('C:\\can\\powertrain.dbc');
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === MESSAGES.length);
		const search = view.root.querySelector('.dbc-search') as HTMLInputElement;
		search.value = 'diag';
		search.dispatchEvent(new Event('input', { bubbles: true }));
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === 1);
		expect(texts('.dbc-row .dbc-name-text')).toEqual(['DiagRequest']);
		// By hex id — with or without the 0x.
		search.value = '18ff';
		search.dispatchEvent(new Event('input', { bubbles: true }));
		await waitForReady(() => texts('.dbc-row .dbc-name-text')[0] === 'Status');
		// A filter that matches nothing says so, and the detail pane resets.
		search.value = 'zzz';
		search.dispatchEvent(new Event('input', { bubbles: true }));
		await waitForReady(() => view.root.querySelector('.dbc-capped') !== null);
		expect(document.querySelector('.dbc-detail-empty')).not.toBeNull();
		view.dispose();
	});

	it('the decode panel sends the id and payload and renders the physical values', async () => {
		mockDoc();
		const view = new DbcView('C:\\can\\powertrain.dbc');
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === MESSAGES.length);
		click(view.root.querySelectorAll('.dbc-row')[0]!);
		await waitForReady(() => view.root.querySelector('.dbc-decode-run') !== null);
		const dataInput = view.root.querySelector('.dbc-decode-data') as HTMLInputElement;
		dataInput.value = '00 01 00 39 30 c8 00 00';
		click(view.root.querySelector('.dbc-decode-run')!);
		await waitForReady(() => view.root.querySelectorAll('.dbc-decode-row').length === 2);
		const sent = backend.callsTo('dbc_decode').at(-1)!;
		expect(sent.id).toBe(0x100);
		expect(sent.dataHex).toBe('00 01 00 39 30 c8 00 00');
		const rows = texts('.dbc-decode-row');
		expect(rows[0]).toContain('VehicleSpeed');
		expect(rows[0]).toContain('123.45');
		expect(rows[0]).toContain('km/h');
		expect(rows[1]).toContain('raw -56');
		// A backend refusal lands on the error line.
		const bad = view.root.querySelectorAll('.dbc-row')[1]!;
		click(bad);
		await waitForReady(() => (view.root.querySelector('.dbc-decode-id') as HTMLInputElement).value === '0x1f4');
		backend.on('dbc_decode', () => {
			throw new Error('no frame with id');
		});
		click(view.root.querySelector('.dbc-decode-run')!);
		await waitForReady(() => view.root.querySelector('.dbc-decode-error') !== null);
		view.dispose();
	});

	it('a parse failure lands on the list and the chip', async () => {
		backend.on('dbc_open', () => {
			throw new Error('no BO_ frames found');
		});
		backend.on('dbc_close', () => undefined);
		const view = new DbcView('C:\\can\\broken.dbc');
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => view.root.querySelector('.dbc-banner') !== null);
		expect(view.root.querySelector('.dbc-banner')!.textContent).toContain('no BO_ frames found');
		expect(view.root.querySelector('.can-live-text')!.textContent).toContain('failed');
		view.dispose();
	});

	it('the Text button asks the caller for the text swap', async () => {
		mockDoc();
		let swapped = false;
		const view = new DbcView('C:\\can\\powertrain.dbc', { onEditText: () => (swapped = true) });
		document.getElementById('editorGroup')!.appendChild(view.root);
		await waitForReady(() => texts('.dbc-row .dbc-c-name').length === MESSAGES.length);
		click(view.root.querySelector('.can-text')!);
		expect(swapped).toBe(true);
		// Without the option there is no button (a caller with no text form).
		const bare = new DbcView('C:\\can\\powertrain.dbc');
		document.getElementById('editorGroup')!.appendChild(bare.root);
		await waitForReady(() => texts('.dbc-row .dbc-name-text').length === MESSAGES.length);
		expect(bare.root.querySelector('.can-text')).toBeNull();
		bare.dispose();
		view.dispose();
	});
});

/** One signal with the fixture's defaults filled in (8 Intel bits, ×1, no offset). */
function signal(name: string, fields: Partial<DbcSignal>): DbcSignal {
	return {
		name,
		startBit: 0,
		length: 8,
		littleEndian: true,
		signed: false,
		scale: 1,
		offset: 0,
		min: null,
		max: null,
		unit: '',
		receivers: [],
		multiplex: null,
		comment: null,
		values: [],
		...fields
	};
}

/** Frames exercising the search, the matrix and the encoder: both byte orders, a signed
 *  signal, scaled value tables (one with the degenerate ×0 scale), and a multiplexed
 *  frame whose two groups share byte 1. */
const SEARCH_MESSAGES: DbcMessage[] = [
	{
		id: 0x500,
		name: 'Body_1',
		dlc: 8,
		transmitter: 'BCM',
		extended: false,
		comment: 'The body controller status',
		signals: [signal('DoorLock', { comment: '0 unlocked, 1 locked', values: [{ value: 0, label: 'Open' }, { value: 1, label: 'Locked' }] })]
	},
	{ id: 0x501, name: 'Body_2', dlc: 8, transmitter: 'BCM', extended: false, comment: null, signals: [] }
];
const ENCODER_MESSAGES: DbcMessage[] = [
	{
		id: 0x200,
		name: 'Mixed',
		dlc: 8,
		transmitter: 'ECU',
		extended: false,
		comment: null,
		signals: [
			signal('Motor', { startBit: 7, length: 16, littleEndian: false }),
			signal('Pedal', { startBit: 16, scale: 0.5, offset: 10, unit: '%' }),
			signal('Temp', { startBit: 24, signed: true })
		]
	},
	{
		id: 0x300,
		name: 'Choices',
		dlc: 8,
		transmitter: 'ECU',
		extended: false,
		comment: null,
		signals: [
			signal('Gear', { length: 4, scale: 2, offset: 1, values: [{ value: 0, label: 'Park' }, { value: 1, label: 'Drive' }, { value: 2, label: 'Reverse' }] }),
			signal('Flat', { startBit: 4, length: 4, scale: 0, offset: 5, values: [{ value: 0, label: 'A' }, { value: 3, label: 'B' }] })
		]
	},
	{
		id: 0x400,
		name: 'Multiplexed',
		dlc: 8,
		transmitter: 'ECU',
		extended: false,
		comment: null,
		signals: [
			signal('Mux', { length: 2, multiplex: 'M' }),
			signal('Voltage', { startBit: 8, multiplex: 'm0' }),
			signal('Current', { startBit: 8, multiplex: 'm1' })
		]
	}
];

/** Open a view over `messages` (every frame decodes to nothing) and pick one frame; the
 *  detail pane renders in the click, so nothing is waited for past the rows. */
async function openDetail(messages: DbcMessage[], pick: string): Promise<DbcView> {
	backend.on('dbc_open', () => ({ docId: 9, version: 'Sample', nodes: ['ECU', 'BCM'], messages }));
	backend.on('dbc_decode', () => []);
	backend.on('dbc_close', () => undefined);
	const view = new DbcView('C:\\can\\encoder.dbc');
	document.getElementById('editorGroup')!.appendChild(view.root);
	await waitForReady(() => view.root.querySelectorAll('.dbc-row').length === messages.length);
	const row = [...view.root.querySelectorAll<HTMLButtonElement>('.dbc-row')].find((r) => r.querySelector('.dbc-name-text')!.textContent === pick)!;
	click(row);
	return view;
}

/** An element's control (the number input or the value-table select) in the encoder. */
function encoderControl(view: DbcView, name: string): HTMLInputElement | HTMLSelectElement {
	const row = [...view.root.querySelectorAll<HTMLElement>('.dbc-encode .dbc-decode-row')].find((r) => r.querySelector('.dbc-d-name')!.textContent === name);
	if (!row) throw new Error(`no encoder row names ${name}`);
	return row.querySelector<HTMLInputElement | HTMLSelectElement>('input, select')!;
}

function typeInto(control: HTMLInputElement | HTMLSelectElement, value: string): void {
	control.value = value;
	control.dispatchEvent(new Event(control.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
}

const encodedHex = (view: DbcView): string => view.root.querySelector('.dbc-encode .an-code')!.textContent ?? '';

describe('the CAN database search and sender filter', () => {
	it('the search reaches signal names, comments and senders beside the frame names and ids', async () => {
		const view = await openDetail([...MESSAGES, ...SEARCH_MESSAGES], 'Body_1');
		const search = view.root.querySelector('.dbc-search') as HTMLInputElement;
		// A signal's name and its comment, and the frame's own comment.
		for (const query of ['doorlock', 'unlocked', 'body controller']) {
			search.value = query;
			search.dispatchEvent(new Event('input', { bubbles: true }));
			expect(texts('.dbc-row .dbc-name-text')).toEqual(['Body_1']);
		}
		// A sender narrows to its frames — here the two that share one, there the one.
		search.value = 'bcm';
		search.dispatchEvent(new Event('input', { bubbles: true }));
		expect(texts('.dbc-row .dbc-name-text')).toEqual(['Body_1', 'Body_2']);
		view.dispose();
	});

	it('the sender dropdown lists every transmitter once and filters the list', async () => {
		const view = await openDetail([...MESSAGES, ...SEARCH_MESSAGES], 'EngineData');
		const filter = view.root.querySelector('.can-toolbar select') as HTMLSelectElement;
		expect([...filter.options].map((o) => o.textContent)).toEqual([t('dbc.ecu.all'), 'BCM', 'Diag', 'Engine']);
		expect(texts('.dbc-row .dbc-name-text')).toHaveLength(5);
		filter.value = 'Diag';
		filter.dispatchEvent(new Event('change', { bubbles: true }));
		expect(texts('.dbc-row .dbc-name-text')).toEqual(['DiagRequest']);
		// A sender with the picked frame outside it empties the detail pane.
		expect(document.querySelector('.dbc-detail-empty')).not.toBeNull();
		filter.value = '';
		filter.dispatchEvent(new Event('change', { bubbles: true }));
		expect(texts('.dbc-row .dbc-name-text')).toHaveLength(5);
		view.dispose();
	});

	it('the search placeholder follows the display language', async () => {
		// 2026-12-04: the wider search replaced the translated placeholder with an
		// English literal, and a zh-cn session lost it.
		const view = await openDetail(MESSAGES, 'EngineData');
		const english = t('dbc.search.hint');
		expect(english.trim()).not.toBe('');
		expect((view.root.querySelector('.dbc-search') as HTMLInputElement).placeholder).toBe(english);
		view.dispose();
		updateSetting('locale', 'zh-cn');
		const chinese = t('dbc.search.hint');
		expect(chinese).not.toBe(english);
		const zh = await openDetail(MESSAGES, 'EngineData');
		expect((zh.root.querySelector('.dbc-search') as HTMLInputElement).placeholder).toBe(chinese);
		zh.dispose();
	});
});

describe('the bit-layout matrix', () => {
	it('spells a Motorola and an Intel signal across their bytes and bits', async () => {
		const view = await openDetail(ENCODER_MESSAGES, 'Mixed');
		const table = view.root.querySelector('.dbc-matrix table')!;
		expect(view.root.querySelector('.dbc-matrix .dbc-decode-title')!.textContent).toContain('8');
		const rows = [...table.querySelectorAll('tbody tr')];
		expect(rows.map((row) => row.querySelector('td')!.textContent)).toEqual(['B0', 'B1', 'B2', 'B3', 'B4', 'B5', 'B6', 'B7']);
		const cells = (row: number) => [...rows[row]!.querySelectorAll('td')].slice(1);
		// `Motor` is 7|16 Motorola: byte 0 from b7 down, then byte 1 — the MSB at b7.
		expect(cells(0).map((td) => td.textContent)).toEqual(['Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor']);
		expect(cells(1).map((td) => td.textContent)).toEqual(['Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor', 'Motor']);
		expect(cells(0)[0]!.title).toBe('Motor (bit 15, Motorola)');
		expect(cells(0)[7]!.title).toBe('Motor (bit 8, Motorola)');
		expect(cells(1)[7]!.title).toBe('Motor (bit 0, Motorola)');
		// `Pedal` is 16|8 Intel: byte 2, the LSB at b0 — the header reads b7 … b0.
		expect(cells(2).map((td) => td.textContent)).toEqual(['Pedal', 'Pedal', 'Pedal', 'Pedal', 'Pedal', 'Pedal', 'Pedal', 'Pedal']);
		expect(cells(2)[0]!.title).toBe('Pedal (bit 7, Intel)');
		expect(cells(2)[7]!.title).toBe('Pedal (bit 0, Intel)');
		expect(texts('thead th')).toEqual(['Byte', 'b7', 'b6', 'b5', 'b4', 'b3', 'b2', 'b1', 'b0']);
		// Bits nobody declares stay blank; a frame with no signal shows no matrix.
		expect(cells(4).every((td) => td.textContent === '·')).toBe(true);
		view.dispose();
		const empty = await openDetail(MESSAGES, 'DiagRequest');
		expect(empty.root.querySelector('.dbc-matrix')).toBeNull();
		empty.dispose();
	});
});

describe('the frame encoder', () => {
	it('packs Motorola, scaled Intel and signed values into the payload hex', async () => {
		const view = await openDetail(ENCODER_MESSAGES, 'Mixed');
		// Nothing typed: every byte zero.
		expect(encodedHex(view)).toBe('00 00 00 00 00 00 00 00');
		typeInto(encoderControl(view, 'Motor'), '4660'); // 0x1234, MSB first
		typeInto(encoderControl(view, 'Pedal'), '20.5'); // (20.5 − 10) / 0.5 = 21 = 0x15
		typeInto(encoderControl(view, 'Temp'), '-2'); // two's complement, 0xFE
		expect(encodedHex(view)).toBe('12 34 15 FE 00 00 00 00');
		// An unsigned signal never goes below zero; clearing an input packs nothing.
		typeInto(encoderControl(view, 'Pedal'), '-40');
		expect(encodedHex(view)).toBe('12 34 00 FE 00 00 00 00');
		typeInto(encoderControl(view, 'Temp'), '');
		expect(encodedHex(view)).toBe('12 34 00 00 00 00 00 00');
		// A value under a signal's declared minimum still packs its bits.
		typeInto(encoderControl(view, 'Temp'), '-128');
		expect(encodedHex(view)).toBe('12 34 00 80 00 00 00 00');
		view.dispose();
	});

	it('a value table picks raw values through the scale and offset, and unsets', async () => {
		const view = await openDetail(ENCODER_MESSAGES, 'Choices');
		const gear = encoderControl(view, 'Gear') as HTMLSelectElement;
		// VAL_ names raw values; the option carries the physical one (raw × scale + offset).
		expect([...gear.options].map((o) => [o.textContent, o.value])).toEqual([
			['—', ''],
			['0: Park', '1'],
			['1: Drive', '3'],
			['2: Reverse', '5']
		]);
		expect(encodedHex(view)).toBe('00 00 00 00 00 00 00 00');
		typeInto(gear, '3');
		expect(encodedHex(view)).toBe('01 00 00 00 00 00 00 00');
		// A ×0 scale decodes as ×1; the table's options follow the same rule, or every
		// entry packs the offset alone (the old `raw × 0 + offset`).
		typeInto(encoderControl(view, 'Flat'), '8'); // raw 3 = 0b0011, the high nibble
		expect(encodedHex(view)).toBe('31 00 00 00 00 00 00 00');
		// Back to unset: the signal's bits clear.
		typeInto(gear, '');
		expect(encodedHex(view)).toBe('30 00 00 00 00 00 00 00');
		view.dispose();
	});

	it('a multiplexed frame packs only the group the switch selects', async () => {
		const view = await openDetail(ENCODER_MESSAGES, 'Multiplexed');
		const mux = encoderControl(view, 'Mux') as HTMLInputElement;
		const voltage = encoderControl(view, 'Voltage') as HTMLInputElement;
		const current = encoderControl(view, 'Current') as HTMLInputElement;
		// No switch value: no group is on the wire, and the members wait.
		expect(mux.disabled).toBe(false);
		expect(voltage.disabled).toBe(true);
		expect(current.disabled).toBe(true);
		typeInto(mux, '1');
		expect(current.disabled).toBe(false);
		expect(voltage.disabled).toBe(true);
		typeInto(current, '34');
		expect(encodedHex(view)).toBe('01 22 00 00 00 00 00 00');
		// The other group: its member shares the byte, and the first group's value must
		// not bleed through — the decoder shows one group, the encoder writes one group.
		typeInto(mux, '0');
		expect(voltage.disabled).toBe(false);
		expect(current.disabled).toBe(true);
		typeInto(voltage, '17');
		expect(encodedHex(view)).toBe('00 11 00 00 00 00 00 00');
		// Back to group 1: its typed value returns with it.
		typeInto(mux, '1');
		expect(encodedHex(view)).toBe('01 22 00 00 00 00 00 00');
		// "Decode This" hands the payload to the decoder with the frame's id.
		const buttons = view.root.querySelectorAll<HTMLButtonElement>('.dbc-encode .dbc-decode-bar button');
		click(buttons[1]!);
		await waitForReady(() => backend.callsTo('dbc_decode').length > 0);
		const sent = backend.callsTo('dbc_decode').at(-1)!;
		expect(sent.id).toBe(0x400);
		expect(sent.dataHex).toBe('01 22 00 00 00 00 00 00');
		expect((view.root.querySelector('.dbc-decode-data') as HTMLInputElement).value).toBe('01 22 00 00 00 00 00 00');
		view.dispose();
	});
});
