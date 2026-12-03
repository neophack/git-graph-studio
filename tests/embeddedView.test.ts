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
});
