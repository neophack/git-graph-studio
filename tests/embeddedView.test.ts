import { describe, it, expect, vi, beforeEach } from 'vitest';
import { isEmbeddedFile, isEmbeddedTextFile } from '../src/platform/fileIcons';

vi.mock('@tauri-apps/api/core', () => ({
	invoke: vi.fn(),
}));

import { invoke } from '@tauri-apps/api/core';
import { EmbeddedView } from '../src/features/embedded/embeddedView';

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
});
