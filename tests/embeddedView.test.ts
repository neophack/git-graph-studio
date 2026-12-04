import { describe, it, expect, vi, beforeEach } from 'vitest';
import { isEmbeddedFile, isEmbeddedTextFile } from '../src/platform/fileIcons';

vi.mock('@tauri-apps/api/core', () => ({
	invoke: vi.fn(),
}));

import { invoke } from '@tauri-apps/api/core';
import { EmbeddedView } from '../src/features/embedded/embeddedView';
import { backend } from './tauriMock';

/** One macrotask: the view's open invoke lands. */
const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

describe('Embedded Formats (Module 25)', () => {
	beforeEach(() => {
		vi.clearAllMocks();
	});

	it('classifies all supported embedded file formats and text toggles', () => {
		for (const f of [
			'firmware.map',
			'app.hex',
			'boot.srec',
			'flash.mot',
			'pico.uf2',
			'stm32f4.svd',
			'.config',
			'arm64_defconfig',
			'Kconfig',
			'image.itb',
			'image.its',
			'log.mf4',
			'ecu.a2l',
			'eth.pcapng',
		]) {
			expect(isEmbeddedFile(f)).toBe(true);
		}
		expect(isEmbeddedFile('main.c')).toBe(false);
		expect(isEmbeddedTextFile('firmware.map')).toBe(true);
		expect(isEmbeddedTextFile('stm32f4.svd')).toBe(true);
		expect(isEmbeddedTextFile('eth.pcapng')).toBe(false);
		expect(isEmbeddedTextFile('log.mf4')).toBe(false);
	});

	it('renders SVD peripherals and decodes register bitfields interactively', async () => {
		vi.mocked(invoke).mockResolvedValueOnce({
			kind: 'svd',
			doc: {
				format: 'svd',
				schemaVersion: '1.3',
				deviceName: 'STM32F407',
				version: '1.0',
				description: 'MCU',
				fileBytes: 1024,
				peripheralCount: 1,
				registerCount: 1,
				fieldCount: 1,
				peripherals: [
					{
						name: 'USART1',
						groupName: 'USART',
						description: 'Serial',
						baseAddress: 0x40011000,
						interrupts: [],
						registers: [
							{
								name: 'CR1',
								description: 'Control 1',
								addressOffset: 0x0c,
								absoluteAddress: 0x4001100c,
								size: 32,
								access: 'read-write',
								resetValue: 0,
								fields: [
									{
										name: 'UE',
										description: 'Enable',
										bitOffset: 13,
										bitWidth: 1,
										access: 'read-write',
										enums: [
											{ name: 'Disabled', value: 0, description: '' },
											{ name: 'Enabled', value: 1, description: '' },
										],
									},
								],
							},
						],
					},
				],
			},
		});

		const view = new EmbeddedView('/tmp/stm32f4.svd', { onEditText: () => {} });
		await new Promise((r) => setTimeout(r, 0));
		expect(view.root.textContent).toContain('STM32F407');
		expect(view.root.textContent).toContain('USART1');
		expect(view.root.textContent).toContain('Disabled');

		const input = view.root.querySelector<HTMLInputElement>('.emb-svd-val')!;
		input.value = '0x2000';
		input.dispatchEvent(new Event('input'));
		expect(view.root.textContent).toContain('Enabled');
		view.dispose();
	});

	it('renders Map regions in a multi-column grid and displays the Discarded tab table', async () => {
		const regions = Array.from({ length: 24 }, (_, i) => ({
			name: `REGION_${i}`,
			origin: 0x08000000 + i * 0x10000,
			length: 0x10000,
			used: 0x4000,
			attributes: 'rx',
		}));
		vi.mocked(invoke).mockResolvedValueOnce({
			kind: 'map',
			doc: {
				format: 'map',
				toolchain: 'GNU ld',
				fileBytes: 8192,
				totalRom: 65536,
				totalRam: 16384,
				totalOther: 0,
				regions,
				sections: [],
				objects: [],
				symbols: [],
				discardedCount: 2,
				discardedBytes: 512,
				discarded: [
					{ section: '.text.unused_fn', size: 256, object: 'foo.o' },
					{ section: '.rodata.dead_str', size: 256, object: 'bar.o' },
				],
				warnings: [],
			},
		});

		const view = new EmbeddedView('/tmp/firmware.map');
		await new Promise((r) => setTimeout(r, 0));

		const grid = view.root.querySelector('.emb-bars-grid');
		expect(grid).not.toBeNull();
		expect(grid!.querySelectorAll('.emb-bar-card')).toHaveLength(24);

		const tabs = Array.from(view.root.querySelectorAll<HTMLButtonElement>('.emb-tab'));
		const discardedTab = tabs.find((t) => t.textContent?.includes('Discarded (2)'));
		expect(discardedTab).toBeDefined();
		discardedTab!.click();

		const tableWrap = view.root.querySelector('.emb-table-wrap.emb-table-fill');
		expect(tableWrap).not.toBeNull();
		expect(tableWrap!.textContent).toContain('.text.unused_fn');
		expect(tableWrap!.textContent).toContain('.rodata.dead_str');
		view.dispose();
	});

	it('the SVD decoder keeps a 64-bit register whole: its reset value and its fields past 32 bits', async () => {
		vi.mocked(invoke).mockResolvedValueOnce({
			kind: 'svd',
			doc: {
				format: 'svd',
				schemaVersion: '1.3',
				deviceName: 'WIDE64',
				version: '1.0',
				description: 'timer',
				fileBytes: 512,
				peripheralCount: 1,
				registerCount: 1,
				fieldCount: 2,
				peripherals: [
					{
						name: 'TIMER',
						groupName: 'TIMER',
						description: '',
						baseAddress: 0x40001000,
						interrupts: [],
						registers: [
							{
								name: 'COUNTER',
								description: 'free-running counter',
								addressOffset: 0,
								absoluteAddress: 0x40001000,
								size: 64,
								access: 'read-write',
								// Past 32 bits, and exact as a double.
								resetValue: 0x1_0000_2000,
								fields: [
									{ name: 'HI', description: 'the top byte', bitOffset: 56, bitWidth: 8, access: 'read-write', enums: [] },
									{ name: 'ALL64', description: 'the whole counter', bitOffset: 0, bitWidth: 64, access: 'read-write', enums: [] },
								],
							},
						],
					},
				],
			},
		});
		const view = new EmbeddedView('/tmp/wide.svd', { onEditText: () => {} });
		await tick();
		const input = view.root.querySelector<HTMLInputElement>('.emb-svd-val')!;
		// The open seeds the decoder with the reset value, every bit of it.
		expect(input.value).toBe('0x0000000100002000');
		// A value using all 64 bits decodes whole: a width clamped at 32 read only its
		// low half.
		input.value = '0xFFFFFFFFFFFFFFFF';
		input.dispatchEvent(new Event('input'));
		const decoded = view.root.querySelector('.emb-svd-decoded')!.textContent!;
		expect(decoded).toContain('0xFFFFFFFFFFFFFFFF (18446744073709551615)');
		expect(decoded).toContain('0xFF (255)');
		// Reset restores the register's reset value — it was cut to its low 32 bits.
		view.root.querySelector<HTMLButtonElement>('.emb-svd-decoder-bar button')!.click();
		expect(input.value).toBe('0x0000000100002000');
		view.dispose();
	});

	it('a truncated capture says so, and the packet inspector names its hex as a preview', async () => {
		vi.mocked(invoke).mockResolvedValueOnce({
			kind: 'pcap',
			doc: {
				format: 'pcap',
				version: '1.0',
				fileBytes: 5000,
				linkType: 'Ethernet',
				totalPackets: 5000,
				totalCapturedBytes: 900000,
				durationSecs: 1.5,
				protocols: [
					{ protocol: 'TCP', packets: 4000, bytes: 800000 },
					{ protocol: 'UDP', packets: 1000, bytes: 100000 },
				],
				packets: [
					{
						index: 1,
						timestampSecs: 0.000001,
						capturedLen: 100,
						originalLen: 100,
						protocol: 'TCP',
						src: '10.0.0.1',
						dst: '10.0.0.2',
						info: 'SYN',
						previewHex: Array.from({ length: 24 }, (_, i) => i.toString(16).padStart(2, '0')).join(' '),
					},
				],
				truncated: true,
				warnings: ['truncated final PCAP packet'],
			},
		});
		const view = new EmbeddedView('/tmp/eth.pcap');
		await tick();
		// The table holds a cut of the capture while the protocol cards count all of it:
		// the note says both, and the parser's warnings stand with it.
		expect(view.root.textContent).toContain('Showing the first 1 of 5,000 packets');
		expect(view.root.textContent).toContain('count the whole capture');
		expect(view.root.textContent).toContain('truncated final PCAP packet');
		// The inspector's hex is the first bytes captured, and says how much of the packet.
		view.root.querySelector<HTMLElement>('.emb-table tbody tr')!.click();
		const detail = view.root.querySelector('.emb-pcap-detail')!;
		expect(detail.textContent).toContain('first 24 of 100 captured bytes');
		view.dispose();
	});

	it('a failed compare leaves the diff on screen and its name on the badge', async () => {
		const mapDoc = {
			format: 'map',
			toolchain: 'GNU ld',
			fileBytes: 8192,
			totalRom: 65536,
			totalRam: 16384,
			totalOther: 0,
			regions: [],
			sections: [],
			objects: [],
			symbols: [],
			discardedCount: 0,
			discardedBytes: 0,
			discarded: [],
			warnings: [],
		};
		let diffs = 0;
		vi.mocked(invoke).mockImplementation(async (cmd: string) => {
			if (cmd === 'embedded_open') return { kind: 'map', doc: mapDoc };
			if (cmd === 'embedded_map_diff') {
				diffs++;
				if (diffs > 1) throw new Error('the right file is unreadable');
				return {
					leftToolchain: 'GNU ld',
					rightToolchain: 'GNU ld',
					romDelta: 0,
					ramDelta: 0,
					leftRom: 1,
					rightRom: 1,
					leftRam: 1,
					rightRam: 1,
					sectionDeltas: [],
					objectDeltas: [],
					symbolDeltas: [],
				};
			}
			return undefined;
		});
		backend.dialog.openResult = '/tmp/other.map';
		const view = new EmbeddedView('/tmp/firmware.map');
		await tick();
		const compare = view.root.querySelector<HTMLButtonElement>('button[title="Compare with another file"]')!;
		const badge = view.root.querySelector('.can-live-text')!;
		compare.click();
		await tick();
		await tick();
		expect(view.root.querySelector('.emb-diff-banner')).not.toBeNull();
		expect(badge.textContent).toBe('Diff vs other.map');
		// The second compare fails: the first diff is still what the view shows.
		compare.click();
		await tick();
		await tick();
		await tick();
		expect(view.root.querySelector('.emb-diff-banner')).not.toBeNull();
		expect(badge.textContent).toBe('Diff vs other.map');
		view.dispose();
	});
});
