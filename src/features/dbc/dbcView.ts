// The CAN database a `.dbc` opens in: full-featured CAN database explorer with
// message + signal-name search, ECU transmitter filter, 8×8 bit-layout matrix
// visualization, VAL_ enum table display, interactive CAN frame Encoder (physical →
// hex payload), and Decoder (hex payload → physical values).

import { type DbcMessage, type DbcOpenResult, type DbcSignal, dbcClose, dbcDecode, dbcOpen } from '../../platform/ipc/dbc';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { basename, el, icon, notify } from '../../platform/ui/index';
import { t, tf } from '../../platform/i18n';

const MAX_RENDERED = 3000;

const BIT_COLORS = [
	'#4ea1f3', '#4ec9b0', '#dcdcaa', '#ce9178', '#c586c0', '#9cdcfe', '#b5cea8', '#f48771',
	'#569cd6', '#d7ba7d', '#d16969', '#6a9955', '#3dc9b0', '#c8a2c8', '#e5c07b', '#61afef'
];

/** Compute the (byteIndex, bitInByte) bit positions occupied by a DBC signal. */
function signalBitPositions(sig: DbcSignal, dlc: number): { byte: number; bit: number; pos: number }[] {
	const out: { byte: number; bit: number; pos: number }[] = [];
	const totalBits = Math.max(dlc, 8) * 8;
	if (sig.littleEndian) {
		for (let i = 0; i < sig.length; i++) {
			const b = sig.startBit + i;
			if (b >= 0 && b < totalBits) out.push({ byte: Math.floor(b / 8), bit: b % 8, pos: i });
		}
	} else {
		// Motorola (MSB-first): startBit is the MSB; walk right within the byte then next byte MSB.
		let byteIdx = Math.floor(sig.startBit / 8);
		let bitIdx = sig.startBit % 8;
		for (let i = 0; i < sig.length; i++) {
			if (byteIdx >= 0 && byteIdx < Math.max(dlc, 8)) {
				out.push({ byte: byteIdx, bit: bitIdx, pos: sig.length - 1 - i });
			}
			if (bitIdx === 0) {
				byteIdx += 1;
				bitIdx = 7;
			} else {
				bitIdx -= 1;
			}
		}
	}
	return out;
}

/** The multiplexer group a signal serves: null for the switch (`M`) and an ordinary
 *  signal, else the `mN` number — an `mNM` nested switch belongs to group N as well,
 *  the way the backend's decoder reads the mark. */
function multiplexGroup(sig: DbcSignal): number | null {
	if (sig.multiplex === null || sig.multiplex === 'M') return null;
	const group = /^m(\d+)M?$/.exec(sig.multiplex);
	return group === null ? null : Number(group[1]);
}

/** The raw value a physical one packs to: `(physical − offset) / scale` rounded — a `×0`
 *  factor reads as `×1` — a negative signed value in its two's complement, and an
 *  unsigned one never below zero. */
function rawValue(sig: DbcSignal, physical: number): number {
	const scale = sig.scale === 0 ? 1 : sig.scale;
	let raw = Math.round((physical - sig.offset) / scale);
	if (sig.signed && raw < 0) {
		raw = (1n << BigInt(sig.length)) + BigInt(raw) >= 0n
			? Number((1n << BigInt(sig.length)) + BigInt(raw))
			: 0;
	}
	return Math.max(0, raw);
}

/** Pack physical signal values into a CAN payload byte array (hex string). */
function encodeFramePayload(m: DbcMessage, physicalValues: Map<string, number>): string {
	const len = Math.max(1, Math.min(64, m.dlc || 8));
	const bytes = new Uint8Array(len);
	const typed = (sig: DbcSignal): number | undefined => {
		const phys = physicalValues.get(sig.name);
		return phys !== undefined && Number.isFinite(phys) ? phys : undefined;
	};
	// The multiplexer switch leads: a member of group N packs only while the switch reads
	// N. The decoder shows that one group, and the other groups' members share its bits —
	// packing them all would overwrite the selected group's values.
	const switchSig = m.signals.find((sig) => sig.multiplex === 'M') ?? null;
	const switchPhys = switchSig === null ? undefined : typed(switchSig);
	const group = switchSig === null || switchPhys === undefined ? null : rawValue(switchSig, switchPhys);
	for (const sig of m.signals) {
		const phys = typed(sig);
		if (phys === undefined) continue;
		const member = multiplexGroup(sig);
		if (member !== null && member !== group) continue;
		const rawBig = BigInt(rawValue(sig, phys));
		const positions = signalBitPositions(sig, len);
		for (const p of positions) {
			if (p.byte >= len) continue;
			const bitVal = Number((rawBig >> BigInt(p.pos)) & 1n);
			if (bitVal) bytes[p.byte]! |= (1 << p.bit);
			else bytes[p.byte]! &= ~(1 << p.bit);
		}
	}
	return [...bytes].map((b) => b.toString(16).toUpperCase().padStart(2, '0')).join(' ');
}

export interface DbcViewOptions {
	onEditText?: () => void;
}

export class DbcView {
	readonly root: HTMLElement;
	private readonly liveText: HTMLElement;
	private readonly search: HTMLInputElement;
	private readonly ecuFilter: HTMLSelectElement;
	private readonly listBody: HTMLElement;
	private readonly detail: HTMLElement;
	private doc: DbcOpenResult | null = null;
	private failed = false;
	private selected: DbcMessage | null = null;
	private timer: number | null = null;
	private disposed = false;

	constructor(private path: string, options: DbcViewOptions = {}) {
		const pathChip = el('span', 'can-path', [this.path]);
		pathChip.title = this.path;
		this.liveText = el('span', 'can-live-text', [t('dbc.live.opening')]);
		const live = el('span', 'can-live can-live-parsing', [el('span', 'can-live-dot'), this.liveText]);
		this.search = el('input', 'dbc-search') as HTMLInputElement;
		this.search.type = 'text';
		this.search.placeholder = t('dbc.search.hint');
		this.search.setAttribute('aria-label', t('dbc.search'));
		this.search.addEventListener('input', () => this.renderList());

		this.ecuFilter = el('select', 'select') as HTMLSelectElement;
		this.ecuFilter.setAttribute('aria-label', t('dbc.ecu.filter'));
		this.ecuFilter.title = t('dbc.ecu.filter');
		const allOpt = el('option', '', [t('dbc.ecu.all')]) as HTMLOptionElement;
		allOpt.value = '';
		this.ecuFilter.appendChild(allOpt);
		this.ecuFilter.addEventListener('change', () => this.renderList());

		const toolbar = el('div', 'hex-toolbar can-toolbar', [pathChip, live, this.search, this.ecuFilter]);
		if (options.onEditText) {
			const textButton = el('button', 'button secondary can-text', [icon('edit'), ` ${t('dbc.text')}`]) as HTMLButtonElement;
			textButton.title = t('dbc.text.title');
			textButton.addEventListener('click', () => options.onEditText?.());
			toolbar.appendChild(textButton);
		}
		this.listBody = el('div', 'dbc-list-body');
		const head = el('div', 'dbc-list-head', [
			el('span', 'dbc-hcell dbc-c-id', [t('dbc.col.id')]),
			el('span', 'dbc-hcell dbc-c-name', [t('dbc.col.name')]),
			el('span', 'dbc-hcell dbc-c-dlc', [t('dbc.col.dlc')]),
			el('span', 'dbc-hcell dbc-c-sender', [t('dbc.col.sender')])
		]);
		const list = el('div', 'dbc-list', [head, this.listBody]);
		this.detail = el('div', 'dbc-detail', [el('div', 'dbc-detail-empty', [t('dbc.pick')])]);
		const body = el('div', 'dbc-body', [list, this.detail]);
		this.root = el('div', 'can-view dbc-view', [toolbar, body]);
		void this.load();
	}

	private async load(): Promise<void> {
		let doc: DbcOpenResult;
		try {
			doc = await dbcOpen(this.path);
		} catch (error) {
			this.fail(tf('dbc.openFailed', basename(this.path), String(error)));
			return;
		}
		if (this.disposed) {
			void dbcClose(doc.docId);
			return;
		}
		this.doc = doc;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(tf('dbc.live.done', doc.messages.length.toLocaleString(), doc.nodes.length.toLocaleString()));
		const transmitters = [...new Set(doc.messages.map((m) => m.transmitter).filter(Boolean))].sort();
		for (const ecu of transmitters) {
			const opt = el('option', '', [ecu]) as HTMLOptionElement;
			opt.value = ecu;
			this.ecuFilter.appendChild(opt);
		}
		this.renderList();
	}

	private setLive(text: string): void {
		this.liveText.textContent = text;
	}

	private fail(text: string): void {
		this.failed = true;
		this.liveText.parentElement?.classList.remove('can-live-parsing');
		this.setLive(t('dbc.live.failed'));
		this.listBody.replaceChildren(el('div', 'can-error dbc-banner', [text]));
	}

	private renderList(): void {
		const doc = this.doc;
		if (!doc || this.failed) return;
		const query = this.search.value.trim().toLowerCase();
		const ecu = this.ecuFilter.value;
		const matches = doc.messages.filter((m) => {
			if (ecu !== '' && m.transmitter !== ecu) return false;
			if (query === '') return true;
			const idHex = m.id.toString(16).toLowerCase();
			if (
				m.name.toLowerCase().includes(query) ||
				idHex.includes(query.replace(/^0x/, '')) ||
				String(m.id).includes(query) ||
				m.transmitter.toLowerCase().includes(query) ||
				(m.comment ?? '').toLowerCase().includes(query)
			) {
				return true;
			}
			return m.signals.some((s) => s.name.toLowerCase().includes(query) || (s.comment ?? '').toLowerCase().includes(query));
		});
		const rows: HTMLElement[] = [];
		const shown = matches.slice(0, MAX_RENDERED);
		for (const m of shown) {
			const selected = this.selected?.id === m.id && this.selected?.extended === m.extended;
			const row = el('button', 'dbc-row' + (selected ? ' dbc-row-on' : ''), [
				el('span', 'dbc-cell dbc-c-id', [`0x${m.id.toString(16).toUpperCase()}`]),
				el('span', 'dbc-cell dbc-c-name', [el('span', 'dbc-name-text', [m.name])]),
				el('span', 'dbc-cell dbc-c-dlc', [String(m.dlc)]),
				el('span', 'dbc-cell dbc-c-sender', [m.transmitter || '—'])
			]) as HTMLButtonElement;
			row.type = 'button';
			if (m.extended) {
				const mark = el('span', 'dbc-ext', ['EXT']);
				mark.title = t('dbc.extended');
				row.children[1]?.appendChild(mark);
			}
			row.title = m.comment ?? '';
			row.addEventListener('click', () => this.select(m));
			rows.push(row);
		}
		const tail: HTMLElement[] = [];
		if (matches.length > MAX_RENDERED) {
			tail.push(el('div', 'dbc-capped', [tf('dbc.capped', matches.length.toLocaleString(), MAX_RENDERED.toLocaleString())]));
		} else if (matches.length === 0) {
			tail.push(el('div', 'dbc-capped', [t('dbc.noMatch')]));
		}
		this.listBody.replaceChildren(...rows, ...tail);
		if (this.selected && !matches.includes(this.selected)) {
			this.selected = null;
			this.renderDetail();
		}
	}

	private select(m: DbcMessage): void {
		this.selected = m;
		for (const row of this.listBody.querySelectorAll('.dbc-row')) row.classList.remove('dbc-row-on');
		this.renderDetail();
		this.renderList();
	}

	private renderBitMatrix(m: DbcMessage): HTMLElement {
		const numBytes = Math.max(1, Math.min(8, m.dlc || 8));
		const grid = new Map<string, { sig: DbcSignal; color: string; bitIdx: number }>();
		m.signals.forEach((sig, idx) => {
			const color = BIT_COLORS[idx % BIT_COLORS.length]!;
			for (const p of signalBitPositions(sig, numBytes)) {
				if (p.byte < numBytes) grid.set(`${p.byte}:${p.bit}`, { sig, color, bitIdx: p.pos });
			}
		});
		const wrap = el('div', 'dbc-decode dbc-matrix');
		wrap.appendChild(el('div', 'dbc-decode-title', [tf('dbc.matrix.title', numBytes)]));
		const table = el('table');
		table.style.cssText = 'width:100%;border-collapse:collapse;font-family:var(--vscode-editor-font-family,monospace);font-size:11px;margin-top:6px;';
		const thead = el('thead');
		const hr = el('tr');
		hr.appendChild(el('th', '', [t('dbc.matrix.byte')]));
		for (let bit = 7; bit >= 0; bit--) {
			const th = el('th', '', [`b${bit}`]);
			th.style.cssText = 'padding:2px 4px;border:1px solid var(--vscode-panel-border);text-align:center;';
			hr.appendChild(th);
		}
		thead.appendChild(hr);
		table.appendChild(thead);
		const tbody = el('tbody');
		for (let b = 0; b < numBytes; b++) {
			const tr = el('tr');
			const lbl = el('td', '', [`B${b}`]);
			lbl.style.cssText = 'padding:2px 6px;border:1px solid var(--vscode-panel-border);font-weight:600;text-align:center;';
			tr.appendChild(lbl);
			for (let bit = 7; bit >= 0; bit--) {
				const cell = grid.get(`${b}:${bit}`);
				const td = el('td', '', [cell ? cell.sig.name.slice(0, 8) : '·']);
				td.style.cssText = 'padding:3px 4px;border:1px solid var(--vscode-panel-border);text-align:center;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:72px;';
				if (cell) {
					td.style.background = `${cell.color}33`;
					td.style.borderColor = cell.color;
					td.title = tf('dbc.matrix.cell', cell.sig.name, cell.bitIdx, cell.sig.littleEndian ? t('dbc.order.intel') : t('dbc.order.motorola'));
				}
				tr.appendChild(td);
			}
			tbody.appendChild(tr);
		}
		table.appendChild(tbody);
		wrap.appendChild(table);
		return wrap;
	}

	private renderDetail(): void {
		const m = this.selected;
		if (!m) {
			this.detail.replaceChildren(el('div', 'dbc-detail-empty', [t('dbc.pick')]));
			return;
		}
		const title = el('div', 'dbc-detail-title', [
			el('span', 'dbc-title-name', [m.name]),
			el('span', 'dbc-title-id', [`0x${m.id.toString(16).toUpperCase()}`]),
			m.extended ? el('span', 'dbc-ext', ['EXT']) : el('span', 'dbc-ext dbc-ext-std', ['STD']),
			el('span', 'dbc-title-meta', [tf('dbc.title.meta', m.dlc, m.transmitter || '—')])
		]);
		const parts: HTMLElement[] = [title];
		if (m.comment) parts.push(el('div', 'dbc-comment', [m.comment]));

		// Signal table with color swatch + VAL_ enum annotations
		const head = el('div', 'dbc-sig-head', [
			el('span', 'dbc-hcell dbc-s-name', [t('dbc.sig.name')]),
			el('span', 'dbc-hcell dbc-s-bits', [t('dbc.sig.bits')]),
			el('span', 'dbc-hcell dbc-s-order', [t('dbc.sig.order')]),
			el('span', 'dbc-hcell dbc-s-scale', [t('dbc.sig.scale')]),
			el('span', 'dbc-hcell dbc-s-range', [t('dbc.sig.range')]),
			el('span', 'dbc-hcell dbc-s-unit', [t('dbc.sig.unit')]),
			el('span', 'dbc-hcell dbc-s-rx', [t('dbc.sig.rx')])
		]);
		const sigRows: HTMLElement[] = [];
		m.signals.forEach((s, idx) => {
			const order = s.littleEndian ? t('dbc.order.intel') : t('dbc.order.motorola');
			const scale = s.offset === 0 ? `×${s.scale}` : `×${s.scale} ${s.offset >= 0 ? '+' : '−'} ${Math.abs(s.offset)}`;
			const range = s.min === null && s.max === null ? '—' : `[${s.min ?? ''}|${s.max ?? ''}]`;
			const mux = s.multiplex ? ` ${s.multiplex}` : '';
			const swatch = el('span');
			swatch.style.cssText = `display:inline-block;width:8px;height:8px;border-radius:2px;margin-right:6px;background:${BIT_COLORS[idx % BIT_COLORS.length]};`;
			const row = el('div', 'dbc-sig-row', [
				el('span', 'dbc-cell dbc-s-name', [swatch, s.name + mux]),
				el('span', 'dbc-cell dbc-s-bits', [`${s.startBit}|${s.length}`]),
				el('span', 'dbc-cell dbc-s-order', [order]),
				el('span', 'dbc-cell dbc-s-scale', [scale + (s.signed ? ' ' + t('dbc.signed') : '')]),
				el('span', 'dbc-cell dbc-s-range', [range]),
				el('span', 'dbc-cell dbc-s-unit', [s.unit || '—']),
				el('span', 'dbc-cell dbc-s-rx', [s.receivers.join(', ') || '—'])
			]);
			if (s.comment) row.title = s.comment;
			sigRows.push(row);
			if (s.values.length > 0) {
				const enumLine = el('div', 'dbc-comment', [
					`${s.name} VAL_: ` + s.values.map((v) => `${v.value}=${v.label}`).join(' · ')
				]);
				enumLine.style.fontSize = '11px';
				sigRows.push(enumLine);
			}
		});
		parts.push(el('div', 'dbc-signals', [head, ...sigRows]));

		// 8×8 Bit Layout Matrix
		if (m.signals.length > 0 && m.dlc <= 8) {
			parts.push(this.renderBitMatrix(m));
		}

		// Decode panel
		const idInput = el('input', 'dbc-decode-id') as HTMLInputElement;
		idInput.type = 'text';
		idInput.placeholder = t('dbc.decode.idHint');
		idInput.value = `0x${m.id.toString(16).toLowerCase()}`;
		const dataInput = el('input', 'dbc-decode-data') as HTMLInputElement;
		dataInput.type = 'text';
		dataInput.placeholder = t('dbc.decode.dataHint');
		const run = el('button', 'button secondary dbc-decode-run', [icon('zap'), ` ${t('dbc.decode.run')}`]) as HTMLButtonElement;
		run.type = 'button';
		const results = el('div', 'dbc-decode-results');
		run.addEventListener('click', () => void this.decode(idInput, dataInput, results));
		const enter = (event: KeyboardEvent) => {
			if (event.key === 'Enter') void this.decode(idInput, dataInput, results);
		};
		idInput.addEventListener('keydown', enter);
		dataInput.addEventListener('keydown', enter);
		const decodeBar = el('div', 'dbc-decode-bar', [
			el('span', 'dbc-decode-label', [t('dbc.decode.id')]),
			idInput,
			el('span', 'dbc-decode-label', [t('dbc.decode.data')]),
			dataInput,
			run
		]);
		parts.push(el('div', 'dbc-decode', [el('div', 'dbc-decode-title', [t('dbc.decode.title')]), decodeBar, results]));

		// The frame encoder: each signal's physical value, the packed hex beside them.
		if (m.signals.length > 0) {
			const values = new Map<string, number>();
			const hexOut = el('code', 'an-code', [encodeFramePayload(m, values)]);
			// A multiplexer's members answer the switch: only the selected group's are
			// editable (and packed) — the other groups share their bits.
			const switchSig = m.signals.find((s) => s.multiplex === 'M') ?? null;
			const members: { control: HTMLInputElement | HTMLSelectElement; group: number }[] = [];
			const syncMembers = (): void => {
				const phys = switchSig === null ? undefined : values.get(switchSig.name);
				const group = switchSig === null || phys === undefined || !Number.isFinite(phys) ? null : rawValue(switchSig, phys);
				for (const member of members) member.control.disabled = member.group !== group;
			};
			const refreshHex = (): void => {
				syncMembers();
				hexOut.textContent = encodeFramePayload(m, values);
			};
			const encRows = m.signals.slice(0, 32).map((s) => {
				let control: HTMLInputElement | HTMLSelectElement;
				if (s.values.length > 0) {
					const sel = el('select', 'select') as HTMLSelectElement;
					// Unset packs nothing — the number inputs' own empty state.
					const unset = el('option', '', [t('dbc.encode.unset')]) as HTMLOptionElement;
					unset.value = '';
					sel.appendChild(unset);
					// VAL_ names raw values; the option carries the physical one, through the
					// factor the encoder packs with.
					const scale = s.scale === 0 ? 1 : s.scale;
					for (const v of s.values) {
						const opt = el('option', '', [`${v.value}: ${v.label}`]) as HTMLOptionElement;
						opt.value = String(v.value * scale + s.offset);
						sel.appendChild(opt);
					}
					sel.addEventListener('change', () => {
						if (sel.value === '') values.delete(s.name);
						else values.set(s.name, Number(sel.value));
						refreshHex();
					});
					control = sel;
				} else {
					const inp = el('input', 'dbc-decode-id') as HTMLInputElement;
					inp.type = 'number';
					inp.step = String(s.scale || 1);
					inp.placeholder = s.unit ? `0 ${s.unit}` : '0';
					inp.addEventListener('input', () => {
						const n = Number(inp.value);
						if (inp.value === '' || !Number.isFinite(n)) values.delete(s.name);
						else values.set(s.name, n);
						refreshHex();
					});
					control = inp;
				}
				const group = multiplexGroup(s);
				if (group !== null) members.push({ control, group });
				return el('div', 'dbc-decode-row', [
					el('span', 'dbc-cell dbc-d-name', [s.name]),
					control,
					el('span', 'dbc-cell', [s.unit || ''])
				]);
			});
			refreshHex();
			const copyHexBtn = el('button', 'button secondary', [icon('copy'), ` ${t('dbc.encode.copy')}`]) as HTMLButtonElement;
			copyHexBtn.type = 'button';
			copyHexBtn.addEventListener('click', () => {
				void writeText(hexOut.textContent ?? '').then(() => notify('info', t('dbc.encode.copied')), () => undefined);
			});
			const sendToDecodeBtn = el('button', 'button secondary', [icon('zap'), ` ${t('dbc.encode.decode')}`]) as HTMLButtonElement;
			sendToDecodeBtn.type = 'button';
			sendToDecodeBtn.addEventListener('click', () => {
				dataInput.value = hexOut.textContent ?? '';
				void this.decode(idInput, dataInput, results);
			});
			const encBar = el('div', 'dbc-decode-bar', [hexOut, copyHexBtn, sendToDecodeBtn]);
			parts.push(el('div', 'dbc-decode dbc-encode', [el('div', 'dbc-decode-title', [t('dbc.encode.title')]), encBar, ...encRows]));
		}

		this.detail.replaceChildren(...parts);
	}

	private async decode(idInput: HTMLInputElement, dataInput: HTMLInputElement, results: HTMLElement): Promise<void> {
		const doc = this.doc;
		if (!doc || this.disposed) return;
		const raw = idInput.value.trim().toLowerCase();
		const base = raw.startsWith('0x') || /[a-f]/.test(raw.replace(/^0x/, '')) ? 16 : 10;
		const id = Number.parseInt(raw.replace(/^0x/, ''), base);
		if (!Number.isFinite(id) || id < 0) {
			results.replaceChildren(el('div', 'dbc-decode-error', [t('dbc.decode.badId')]));
			return;
		}
		try {
			const out = await dbcDecode(doc.docId, id, dataInput.value);
			if (this.disposed) return;
			const rows = out.map((d) =>
				el('div', 'dbc-decode-row', [
					el('span', 'dbc-cell dbc-d-name', [d.name]),
					el('span', 'dbc-cell dbc-d-raw', [tf('dbc.decode.raw', String(d.raw))]),
					el('span', 'dbc-cell dbc-d-value', [
						String(d.value),
						d.unit ? ` ${d.unit}` : '',
						d.label ? ` (${d.label})` : ''
					])
				])
			);
			results.replaceChildren(...rows);
		} catch (error) {
			if (this.disposed) return;
			results.replaceChildren(el('div', 'dbc-decode-error', [String(error)]));
		}
	}

	dispose(): void {
		this.disposed = true;
		if (this.timer !== null) clearTimeout(this.timer);
		if (this.doc) void dbcClose(this.doc.docId);
		this.root.remove();
	}
}
