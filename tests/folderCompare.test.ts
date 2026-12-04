// The Folder Compare view: the status list, the selected file's diff detail - including the
// race between the async detail load and a re-render - and the sync actions' file I/O.

import { describe, expect, it, vi } from 'vitest';

import { FolderCompareView } from '../src/features/compare';
import { backend } from './tauriMock';
import { click, flush, menuItem, rightClick, texts, type } from './helpers';

const LEFT = 'C:\\left';
const RIGHT = 'C:\\right';

/** Resolve once `ready` holds (polled), failing the test after `ms`. */
async function waitFor(ready: () => boolean, ms = 10000): Promise<void> {
	const step = async (): Promise<void> => {
		if (ready()) return;
		await new Promise((resolve) => setTimeout(resolve, 20));
		return step();
	};
	await Promise.race([step(), new Promise((_, reject) => setTimeout(() => reject(new Error('condition not met in time')), ms))]);
}

function textFile(contents: string, encoding = 'utf8', eol = 'lf') {
	return { contents, binary: false, size: contents.length, encoding, eol };
}

describe('folder compare', () => {
	it('lists the compared entries and shows the selected file’s diff', async () => {
		backend.on('compare_dirs', () => [
			{ path: 'a.txt', status: 'different', leftSize: 3, rightSize: 3 },
			{ path: 'gone.txt', status: 'leftOnly', leftSize: 5, rightSize: 0 }
		]);
		backend.on('file_probe', () => ({ size: 3, binary: false }));
		backend.on('read_file', ({ path }) => textFile(`text of ${path}\n`));
		const host = document.createElement('div');
		document.body.appendChild(host);
		const view = new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		expect(texts('.fc-row .label', host)).toEqual(['a.txt', 'gone.txt']);

		click(host.querySelector('.fc-row')!);
		await waitFor(() => host.querySelectorAll('.cm-mergeView').length === 1);
		expect(host.querySelector('.fc-detail-header span:not(.codicon)')!.textContent).toBe('a.txt');
		view.dispose();
	});

	it('a detail load superseded by a re-render never attaches nor claims the diff slot', async () => {
		backend.on('compare_dirs', () => [{ path: 'a.txt', status: 'different', leftSize: 3, rightSize: 3 }]);
		backend.on('file_probe', () => ({ size: 3, binary: false }));
		// The reads are gates: each detail load parks on its two read_file calls until the
		// test releases them, so the two loads' finish order is under the test's control.
		const gates: (() => void)[] = [];
		backend.on('read_file', ({ path }) => new Promise((resolve) => {
			gates.push(() => resolve(textFile(`text of ${path}\n`)));
		}));
		const host = document.createElement('div');
		document.body.appendChild(host);
		const view = new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		click(host.querySelector('.fc-row')!);
		await flush();
		expect(gates).toHaveLength(2); // the first load is parked on its two reads

		// A filter keystroke re-renders the pane (the selection is unchanged): the first
		// load's detail element is detached and a second load starts.
		type(host.querySelector<HTMLInputElement>('.fc-header input')!, 'a');
		await flush();
		expect(gates).toHaveLength(4);

		// The second load finishes first and shows its diff in the live pane…
		gates[2]!();
		gates[3]!();
		await waitFor(() => host.querySelectorAll('.cm-mergeView').length === 1);
		// …then the stale first load finishes: it must not overwrite the live diff.
		gates[0]!();
		gates[1]!();
		await flush(10);

		expect(host.querySelectorAll('.cm-mergeView')).toHaveLength(1);
		const fileDiff = (view as unknown as { fileDiff: { host: HTMLElement } | null }).fileDiff;
		expect(fileDiff).not.toBeNull();
		expect(fileDiff!.host.isConnected).toBe(true);

		// Disposing destroys the live diff, not the superseded one (which was never
		// created): the pane leaves the DOM with the views that owned it.
		view.dispose();
		expect(host.querySelectorAll('.cm-mergeView')).toHaveLength(0);
	});

	it('copies a file to the other side in its own encoding and line endings', async () => {
		backend.on('compare_dirs', () => [{ path: 'gbk.txt', status: 'different', leftSize: 10, rightSize: 6 }]);
		backend.on('file_probe', () => ({ size: 10, binary: false }));
		backend.on('read_file', () => textFile('中文注释\r\n', 'gb18030', 'crlf'));
		backend.on('write_file', () => null);
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();

		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right'));
		await flush();

		// A GBK file must land as GBK with its CRLF endings - not transcoded to UTF-8.
		expect(backend.callsTo('write_file')).toEqual([
			{ path: `${RIGHT}\\gbk.txt`, contents: '中文注释\r\n', encoding: 'gb18030', eol: 'crlf' }
		]);
	});
});

describe('folder compare header', () => {
	it('keeps the filter box focused (and its text) while typing', async () => {
		backend.on('compare_dirs', () => [
			{ path: 'alpha.txt', status: 'different', leftSize: 3, rightSize: 3 },
			{ path: 'beta.txt', status: 'leftOnly', leftSize: 5, rightSize: 0 },
			{ path: 'same.txt', status: 'same', leftSize: 5, rightSize: 5 }
		]);
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		const filter = host.querySelector<HTMLInputElement>('.fc-header input')!;
		filter.focus();
		// Each keystroke narrows the list; the input the user types into is the same element
		// throughout, still focused, still holding what was typed.
		type(filter, 'b');
		type(filter, 'be');
		expect(document.activeElement).toBe(filter);
		expect(host.querySelector('.fc-header input')).toBe(filter);
		expect(filter.value).toBe('be');
		expect(texts('.fc-row .label', host)).toEqual(['beta.txt']);

		// The hide-same toggle keeps reflecting its state on the surviving header.
		const toggle = host.querySelector<HTMLElement>('.fc-controls .toggle')!;
		expect(toggle.classList.contains('active')).toBe(true);
		type(filter, '');
		click(toggle);
		expect(toggle.classList.contains('active')).toBe(false);
		expect(texts('.fc-row .label', host)).toEqual(['alpha.txt', 'beta.txt', 'same.txt']);
	});

	it('copying a file into a folder the other side lacks creates that folder first', async () => {
		backend.on('compare_dirs', () => [{ path: 'src/new/x.txt', status: 'leftOnly', leftSize: 2, rightSize: 0 }]);
		// The copy probes its source first (a pair can have lost the file since the walk).
		backend.on('file_probe', () => ({ size: 2, binary: false }));
		backend.on('read_file', () => textFile('x\n'));
		const created: string[] = [];
		backend.on('create_folder', ({ path }) => { created.push(String(path)); return null; });
		backend.on('write_file', ({ path }) => {
			if (!created.includes(`${RIGHT}\\src/new`)) throw new Error(`${path}: the containing folder no longer exists`);
			return null;
		});
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right'));
		await flush();
		expect(created).toEqual([`${RIGHT}\\src/new`]);
		expect(backend.callsTo('write_file')).toEqual([{ path: `${RIGHT}\\src/new/x.txt`, contents: 'x\n', encoding: 'utf8', eol: 'lf' }]);
		expect(document.querySelectorAll('#notifications .notification')).toHaveLength(0);
	});

	it('a known-binary pair copies through copy_into and keeps delete enabled', async () => {
		backend.on('compare_dirs', () => [{ path: 'fw.bin', status: 'different', leftSize: 4, rightSize: 5 }]);
		// The probes answer binary: the detail opens the hex comparison. The Copy entries
		// stay enabled — a binary pair copies through `copy_into`, which moves the bytes
		// whole — and the Delete entries never disable.
		backend.on('file_probe', () => ({ size: 5, binary: true }));
		backend.on('read_file', () => ({ contents: null, binary: true, size: 4, encoding: 'utf8', eol: 'lf' }));
		backend.on('read_file_chunk', ({ path, offset, len }) => {
			const bytes = Buffer.from(String(path) === `${LEFT}\\fw.bin` ? [1, 2, 3, 4] : [5, 6, 7, 8, 9]);
			const start = Math.min(Number(offset), bytes.length);
			const end = Math.min(start + Number(len), bytes.length);
			return { size: bytes.length, base64: bytes.subarray(start, end).toString('base64') };
		});
		const copies: Record<string, unknown>[] = [];
		backend.on('copy_into', ({ sources, destDir }) => {
			copies.push({ sources, destDir });
			// The copier answers where its copy landed: the other side's own path.
			return [`${RIGHT}\\fw.bin`];
		});
		// The other side's file moves aside for the copy, and goes once the copy stands.
		backend.on('rename_path', () => null);
		backend.on('delete_path', () => null);
		const host = document.createElement('div');
		document.body.appendChild(host);
		const view = new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		click(host.querySelector('.fc-row')!);
		await waitFor(() => host.querySelector('.fc-file-diff') !== null);

		rightClick(host.querySelector('.fc-row')!);
		expect(menuItem('Copy Left → Right')!.classList.contains('disabled')).toBe(false);
		expect(menuItem('Copy Right → Left')!.classList.contains('disabled')).toBe(false);
		expect(menuItem('Delete Left File')!.classList.contains('disabled')).toBe(false);
		expect(menuItem('Delete Right File')!.classList.contains('disabled')).toBe(false);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(copies).toEqual([{ sources: [`${LEFT}\\fw.bin`], destDir: RIGHT }]);
		expect(document.querySelectorAll('#notifications .notification')).toHaveLength(0);
		view.dispose();
	});

	/** A binary pair `lib.dll` with both sides present, every filesystem call recorded in
	 *  order as `rename A -> B` / `copy S -> D` / `delete P permanent=…`. */
	function binaryPair(events: string[], land: () => string[] | Promise<string[]>): HTMLElement {
		backend.on('compare_dirs', () => [{ path: 'lib.dll', status: 'different', leftSize: 4, rightSize: 5 }]);
		backend.on('file_probe', () => ({ size: 4, binary: true }));
		backend.on('read_file', () => ({ contents: null, binary: true, size: 4, encoding: 'utf8', eol: 'lf' }));
		backend.on('rename_path', ({ from, to }) => {
			events.push(`rename ${String(from)} -> ${String(to)}`);
			return null;
		});
		backend.on('copy_into', ({ sources, destDir }) => {
			events.push(`copy ${String(sources[0])} -> ${String(destDir)}`);
			return land();
		});
		backend.on('delete_path', ({ path, permanent }) => {
			events.push(`delete ${String(path)} permanent=${String(permanent)}`);
			return null;
		});
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		return host;
	}

	const notices = (): string[] => texts('#notifications .notification .message');
	const asidePattern = /^rename C:\\right\\lib\.dll -> C:\\right\\\.lib\.dll\.ggs-old-\d+$/;

	it('a copy never touches the other side for a source that is gone', async () => {
		// 2026-12-04: the copy deleted the other side's file before reading its source, so
		// a pair whose source had vanished since the walk lost the only remaining copy.
		backend.on('compare_dirs', () => [{ path: 'notes.txt', status: 'different', leftSize: 3, rightSize: 3 }]);
		backend.on('file_probe', ({ path }) => {
			if (path === `${LEFT}\\notes.txt`) throw new Error(`${String(path)}: cannot find the file`);
			return { size: 3, binary: true };
		});
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(backend.callsTo('delete_path')).toEqual([]);
		expect(backend.callsTo('rename_path')).toEqual([]);
		expect(backend.callsTo('copy_into')).toEqual([]);
		expect(backend.callsTo('write_file')).toEqual([]);
		expect(notices()).toEqual([expect.stringContaining('cannot find the file')]);
	});

	it('a binary copy moves the old file aside and drops it only once the new one stands', async () => {
		const events: string[] = [];
		const host = binaryPair(events, () => [`${RIGHT}\\lib.dll`]);
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(events).toHaveLength(3);
		expect(events[0]).toMatch(asidePattern);
		expect(events[1]).toBe(`copy ${LEFT}\\lib.dll -> ${RIGHT}`);
		// The old file is never deleted before the copy: only after, and only the copy
		// that landed under its own name counts.
		expect(events[2]).toMatch(/^delete C:\\right\\\.lib\.dll\.ggs-old-\d+ permanent=true$/);
		expect(notices()).toEqual([]);
	});

	it('a copy that fails puts the old file back and keeps it', async () => {
		const events: string[] = [];
		const host = binaryPair(events, () => {
			throw new Error(`${LEFT}\\lib.dll: Access is denied`);
		});
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(events).toHaveLength(3);
		expect(events[0]).toMatch(asidePattern);
		expect(events[1]).toBe(`copy ${LEFT}\\lib.dll -> ${RIGHT}`);
		expect(events[2]).toMatch(/^rename C:\\right\\\.lib\.dll\.ggs-old-\d+ -> C:\\right\\lib\.dll$/);
		expect(backend.callsTo('delete_path')).toEqual([]);
		expect(notices()).toEqual([expect.stringContaining('Access is denied')]);
	});

	it('a copy that lands as a "(copy)" sibling is removed, and the old file put back', async () => {
		// The copier never clobbers: a destination name retaken meanwhile makes it land
		// beside — which is not the sync the user asked for.
		const events: string[] = [];
		const host = binaryPair(events, () => [`${RIGHT}\\lib (copy).dll`]);
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(events).toHaveLength(4);
		expect(events[0]).toMatch(asidePattern);
		expect(events[1]).toBe(`copy ${LEFT}\\lib.dll -> ${RIGHT}`);
		expect(events[2]).toBe(`delete ${RIGHT}\\lib (copy).dll permanent=true`);
		expect(events[3]).toMatch(/^rename C:\\right\\\.lib\.dll\.ggs-old-\d+ -> C:\\right\\lib\.dll$/);
		expect(notices()).toEqual([expect.stringContaining('lib (copy).dll')]);
	});

	it('a binary with nothing on the other side copies straight in', async () => {
		const events: string[] = [];
		backend.on('compare_dirs', () => [{ path: 'new.bin', status: 'leftOnly', leftSize: 4, rightSize: 0 }]);
		backend.on('file_probe', ({ path }) => {
			if (path === `${RIGHT}\\new.bin`) throw new Error(`${String(path)}: cannot find the file`);
			return { size: 4, binary: true };
		});
		backend.on('read_file', () => ({ contents: null, binary: true, size: 4, encoding: 'utf8', eol: 'lf' }));
		backend.on('rename_path', ({ from, to }) => {
			events.push(`rename ${String(from)} -> ${String(to)}`);
			return null;
		});
		backend.on('copy_into', ({ sources, destDir }) => {
			events.push(`copy ${String(sources[0])} -> ${String(destDir)}`);
			return [`${RIGHT}\\new.bin`];
		});
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		rightClick(host.querySelector('.fc-row')!);
		click(menuItem('Copy Left → Right')!);
		await flush();
		expect(events).toEqual([`copy ${LEFT}\\new.bin -> ${RIGHT}`]);
		expect(backend.callsTo('delete_path')).toEqual([]);
		expect(notices()).toEqual([]);
	});

	it('the arrow keys walk the list one row per press', async () => {
		backend.on('compare_dirs', () => [
			{ path: 'a.txt', status: 'different', leftSize: 3, rightSize: 3 },
			{ path: 'b.txt', status: 'different', leftSize: 3, rightSize: 3 },
			{ path: 'c.txt', status: 'different', leftSize: 3, rightSize: 3 }
		]);
		backend.on('file_probe', () => ({ size: 3, binary: false }));
		backend.on('read_file', ({ path }) => textFile(`text of ${String(path)}\n`));
		const host = document.createElement('div');
		document.body.appendChild(host);
		const view = new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		click(host.querySelector('.fc-row')!);
		await flush();
		const selected = (): string | undefined => host.querySelector('.fc-row.selected .label')?.textContent;
		const press = async (key: string): Promise<void> => {
			host.querySelector('.fc-list')!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
			await flush();
		};
		expect(selected()).toBe('a.txt');
		await press('ArrowDown');
		expect(selected()).toBe('b.txt');
		// Each step rebuilds the list: the new one takes the focus back, or the second
		// press lands on the document and moves nothing.
		expect(document.activeElement).toBe(host.querySelector('.fc-list'));
		await press('ArrowDown');
		expect(selected()).toBe('c.txt');
		await press('ArrowDown');
		expect(selected()).toBe('c.txt');
		await press('ArrowUp');
		expect(selected()).toBe('b.txt');
		view.dispose();
	});

	it('a status pill with no matches says so, not "All files are identical"', async () => {
		backend.on('compare_dirs', () => [
			{ path: 'a.txt', status: 'different', leftSize: 3, rightSize: 3 },
			{ path: 'b.txt', status: 'leftOnly', leftSize: 5, rightSize: 0 }
		]);
		const host = document.createElement('div');
		document.body.appendChild(host);
		new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		const pill = (label: string): HTMLButtonElement => [...host.querySelectorAll<HTMLButtonElement>('.fc-controls .button')].find((button) => button.textContent!.startsWith(label))!;
		expect(pill('Right Only').textContent).toBe('Right Only (0)');
		click(pill('Right Only'));
		expect(texts('.fc-empty', host)).toEqual(['No files']);
		click(pill('All'));
		expect(texts('.fc-row .label', host)).toEqual(['a.txt', 'b.txt']);
		// Nothing but identical files, hidden by default: the view's own wording stands.
		backend.on('compare_dirs', () => [{ path: 'same.txt', status: 'same', leftSize: 1, rightSize: 1 }]);
		const twin = document.createElement('div');
		document.body.appendChild(twin);
		new FolderCompareView(twin, { left: LEFT, right: RIGHT });
		await flush();
		expect(texts('.fc-empty', twin)).toEqual(['All files are identical']);
	});

	it('repeated refreshes coalesce: one walk in flight, one queued', async () => {
		// Each walk parks on its compare_dirs until the test releases it.
		const gates: (() => void)[] = [];
		backend.on('compare_dirs', () => new Promise((resolve) => {
			gates.push(() => resolve([{ path: 'a.txt', status: 'same', leftSize: 1, rightSize: 1 }]));
		}));
		const host = document.createElement('div');
		document.body.appendChild(host);
		const view = new FolderCompareView(host, { left: LEFT, right: RIGHT });
		await flush();
		expect(gates).toHaveLength(1); // the constructor's walk is in flight

		// Two more refreshes while the first still runs: they join one queued run, they
		// never stack a second and third concurrent full walk on the backend.
		const second = view.refresh();
		const third = view.refresh();
		await flush();
		expect(gates).toHaveLength(1);
		expect(backend.callsTo('compare_dirs')).toHaveLength(1);

		gates[0]!();
		// The queued walk starts only after the in-flight one finished; both callers'
		// promises settle with it (they share the one queued run).
		await flush();
		expect(gates).toHaveLength(2);
		expect(backend.callsTo('compare_dirs')).toHaveLength(2);
		gates[1]!();
		await second;
		await third;
		view.dispose();
	});
});
