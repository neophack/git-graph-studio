// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { PlistNode, PlistOpenResult, PlistSaveResult } from '../src/platform/ipc/plist';
import {
	addChildAt,
	addSiblingAt,
	bytesToBase64,
	bytesToHex,
	convertNodeKind,
	countNodes,
	deleteAt,
	duplicateAt,
	formatKeyPath,
	hexToBytes,
	moveItemAt,
	plistNodeToJsonValue,
	renameKeyAt,
	sortDictAt
} from '../src/features/plist/plistModel';
import { displayPlistKey } from '../src/features/plist/appleKeys';

const invokeMock = vi.fn();

vi.mock('../src/platform/ipc/core', () => ({
	invoke: (...args: unknown[]) => invokeMock(...args)
}));

vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({
	writeText: vi.fn().mockResolvedValue(undefined)
}));

import { PlistView } from '../src/features/plist/plistView';

const sampleRoot: PlistNode = {
	kind: 'dict',
	entries: [
		{ key: 'CFBundleIdentifier', value: { kind: 'string', value: 'com.gitgraph.studio' } },
		{ key: 'NSHighResolutionCapable', value: { kind: 'boolean', value: true } },
		{ key: 'Count', value: { kind: 'integer', value: '42', unsigned: false } },
		{
			key: 'Items',
			value: {
				kind: 'array',
				items: [
					{ kind: 'string', value: 'first' },
					{ kind: 'real', value: 3.14 }
				]
			}
		}
	]
};

describe('plistModel', () => {
	it('adds, renames, duplicates, moves, sorts, and deletes nodes immutably', () => {
		const added = addChildAt(sampleRoot, [], 'string', 'CFBundleName')!;
		expect(added.addedPath).toEqual([4]);
		expect(countNodes(added.root)).toBe(countNodes(sampleRoot) + 1);

		const renamed = renameKeyAt(added.root, [4], 'ZebraKey');
		expect(formatKeyPath(renamed, [4])).toBe('ZebraKey');

		const dup = duplicateAt(renamed, [4])!;
		expect(formatKeyPath(dup.root, [5])).toBe('ZebraKey copy');

		const moved = moveItemAt(dup.root, [5], -1)!;
		expect(formatKeyPath(moved.root, [4])).toBe('ZebraKey copy');

		const sorted = sortDictAt(moved.root, [], 'asc')!;
		expect(sorted.kind === 'dict' && sorted.entries[0]!.key).toBe('CFBundleIdentifier');

		const afterDelete = deleteAt(sorted, [0])!;
		expect(afterDelete.kind === 'dict' && afterDelete.entries.length).toBe(5);
	});

	it('smartly converts between plist value types and handles hex/base64 data', () => {
		expect(convertNodeKind({ kind: 'string', value: '123' }, 'integer')).toEqual({
			kind: 'integer',
			value: '123',
			unsigned: false
		});
		expect(convertNodeKind({ kind: 'boolean', value: true }, 'string')).toEqual({
			kind: 'string',
			value: 'true'
		});
		const bytes = hexToBytes('DE AD BE EF')!;
		expect(bytesToHex(bytes)).toBe('DE AD BE EF');
		expect(bytesToBase64(bytes)).toBe('3q2+7w==');
		expect(hexToBytes('ZZ')).toBeNull();
		expect(addSiblingAt(sampleRoot, [3, 0], 'boolean')!.addedPath).toEqual([3, 1]);
		expect(plistNodeToJsonValue({ kind: 'uid', value: 5 })).toEqual({ CF$UID: 5 });
	});

	it('maps standard Apple Info.plist keys to Xcode-style friendly labels', () => {
		expect(displayPlistKey('CFBundleIdentifier', false)).toBe('Bundle identifier');
		expect(displayPlistKey('CFBundleIdentifier', true)).toBe('CFBundleIdentifier');
		expect(displayPlistKey('CustomKey', false)).toBe('CustomKey');
	});
});

describe('PlistView (Xcode-style UI)', () => {
	beforeEach(() => {
		invokeMock.mockReset();
		document.body.innerHTML = '';
	});

	it('renders Info.plist with friendly keys, toggles Raw Keys, edits values, undoes, and saves', async () => {
		const openResult: PlistOpenResult = {
			format: 'xml',
			size: 256,
			nodeCount: 7,
			root: sampleRoot,
			xml: '<plist version="1.0"><dict/></plist>'
		};
		const saveResult: PlistSaveResult = {
			format: 'binary',
			size: 128,
			xml: '<plist version="1.0"><dict/></plist>'
		};
		invokeMock.mockImplementation((cmd: string) => {
			if (cmd === 'plist_open') return Promise.resolve(openResult);
			if (cmd === 'plist_save') return Promise.resolve(saveResult);
			if (cmd === 'plist_to_xml') return Promise.resolve('<plist version="1.0"><dict/></plist>');
			return Promise.resolve(null);
		});

		const dirtyChanges: boolean[] = [];
		const view = new PlistView('/app/Info.plist', {
			onDirtyChange: (d) => dirtyChanges.push(d)
		});
		document.body.appendChild(view.root);

		// Wait for async plist_open
		await new Promise((r) => setTimeout(r, 20));

		// Root row uses Xcode's "Information Property List" label for Info.plist
		const labels = Array.from(view.root.querySelectorAll('.plist-key-label')).map((el) => el.textContent);
		expect(labels[0]).toBe('Information Property List');
		expect(labels).toContain('Bundle identifier');

		// Toggle Raw Keys & Values
		const rawBtn = view.root.querySelector<HTMLButtonElement>('button[aria-label*="Raw Keys"]')!;
		rawBtn.click();
		const rawLabels = Array.from(view.root.querySelectorAll('.plist-key-label')).map((el) => el.textContent);
		expect(rawLabels[0]).toBe('Root');
		expect(rawLabels).toContain('CFBundleIdentifier');

		// Click Xcode circular (+) button on root to add a row -> marks dirty
		const plusBtn = view.root.querySelector<HTMLButtonElement>('.plist-circle-btn.plus')!;
		plusBtn.click();
		expect(view.isDirty).toBe(true);
		expect(dirtyChanges.at(-1)).toBe(true);

		// Undo returns cleanly to unmodified state
		view.undo();
		expect(view.isDirty).toBe(false);

		// Switch format to Binary and save
		const fmtSelect = view.root.querySelector<HTMLSelectElement>('.plist-format-select')!;
		fmtSelect.value = 'binary';
		fmtSelect.dispatchEvent(new Event('change'));
		expect(view.isDirty).toBe(true);

		const saved = await view.save();
		expect(saved).toBe(true);
		expect(view.isDirty).toBe(false);
		expect(invokeMock).toHaveBeenCalledWith('plist_save', expect.objectContaining({
			path: '/app/Info.plist',
			format: 'binary'
		}));

		view.dispose();
	});
});
