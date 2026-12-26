import { afterEach, describe, expect, it, vi } from 'vitest';

import { Explorer } from '../src/features/explorer';
import { Workbench } from '../src/workbench';
import { setRemoteEnv } from '../src/remote/session';
import { provideHook } from '../src/platform/hooks';
import { basename } from '../src/platform/ui';
import { backend } from './tauriMock';
import { click, flush, key, menuItem, menuLabels, notificationButton, notifications, rightClick, texts, type } from './helpers';

const ROOT = 'C:\\repo';

// The Explorer's transfer rows hide while a mirror viewer watches this window: the cached
// answer the real mirror bridge serves is host state nothing in this file drives, so the
// platform hook is overridden with the switch in hand (the seam the workbench reads now).
const { mirrorRig } = vi.hoisted(() => ({ mirrorRig: { watching: false } }));
provideHook('mirror', {
	install: () => () => undefined,
	viewersActive: async () => mirrorRig.watching,
	viewersNow: () => mirrorRig.watching
});
function setMirrorViewers(watching: boolean): void {
	mirrorRig.watching = watching;
}

function fileSystem(tree: Record<string, string[]>): void {
	backend.on('list_dir', ({ path }) => {
		const entries = tree[String(path)];
		if (!entries) throw new Error(`${path}: no such directory`);
		return entries.map((name) => {
			const isDir = name.endsWith('/');
			const clean = isDir ? name.slice(0, -1) : name;
			return { name: clean, path: `${path}\\${clean}`, isDir, size: 0 };
		});
	});
}

describe('explorer', () => {
	it('shows the welcome view without a folder', () => {
		const explorer = new Explorer(document.getElementById('sidebar')!);
		let opened = 0;
		explorer.onOpenFolder = () => opened++;
		expect(document.querySelector('.welcome-view')!.textContent).toContain('not yet opened a folder');
		click(document.querySelector('.welcome-view .button'));
		expect(opened).toBe(1);
	});

	it('renders the tree lazily, expands folders, opens files and reveals paths', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: ['main.ts'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const opened: string[] = [];
		explorer.onFileOpened = (p) => opened.push(p);
		explorer.setRoot(ROOT);
		await flush();
		expect(document.querySelector('.pane-header .label')!.textContent).toBe('repo');
		expect(texts('.tree .row .label')).toEqual(['src', 'README.md']);
		expect(document.querySelector('.tree .row .codicon-folder')).not.toBeNull();
		expect(document.querySelector('.tree .row .codicon-markdown')).not.toBeNull();

		click(document.querySelector('.tree .row'));
		await flush();
		expect(texts('.tree .row .label')).toEqual(['src', 'main.ts', 'README.md']);
		expect(document.querySelector('.tree .row .codicon-folder-opened')).not.toBeNull();
		click(document.querySelectorAll('.tree .row')[1]);
		expect(opened).toEqual([`${ROOT}\\src\\main.ts`]);

		click(document.querySelector('.tree .row'));
		expect(texts('.tree .row .label')).toEqual(['src', 'README.md']);
		await explorer.reveal(`${ROOT}\\src\\main.ts`);
		await flush();
		expect(texts('.tree .row.selected .label')).toEqual(['main.ts']);
		expect(explorer.expandedFolders()).toEqual(['src']);

		// Keyboard: down/up move the selection, Enter opens.
		const body = document.querySelector<HTMLElement>('.pane-body')!;
		key(body, 'ArrowDown');
		expect(texts('.tree .row.selected .label')).toEqual(['README.md']);
		key(body, 'Enter');
		expect(opened.at(-1)).toBe(`${ROOT}\\README.md`);
		click(document.querySelector('.pane-header .codicon-collapse-all')!.parentElement);
		await flush();
		expect(texts('.tree .row .label')).toEqual(['src', 'README.md']);
	});

	it('decorates rows with the git status', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md', 'new.txt'], [`${ROOT}\\src`]: ['a.ts'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		explorer.setStatus(new Map([['README.md', 'M'], ['new.txt', 'U'], ['src/a.ts', 'D']]));
		const rows = Array.from(document.querySelectorAll<HTMLElement>('.tree .row'));
		expect(rows[0]!.classList.contains('git-modified')).toBe(true);
		expect(rows[0]!.querySelector('.decoration')!.textContent).toBe('●');
		expect(rows[1]!.classList.contains('git-modified')).toBe(true);
		expect(rows[1]!.querySelector('.decoration')!.textContent).toBe('M');
		expect(rows[2]!.classList.contains('git-untracked')).toBe(true);
		expect(rows[2]!.querySelector('.decoration')!.textContent).toBe('U');
	});

	it('creates, renames and deletes through inline inputs and the context menu', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['a.txt'] };
		fileSystem(tree);
		backend.on('create_file', ({ path }) => { tree[ROOT]!.push(String(path).split('\\').pop()!); return null; });
		backend.on('rename_path', ({ from, to }) => { tree[ROOT] = tree[ROOT]!.map((n) => (n === String(from).split('\\').pop() ? String(to).split('\\').pop()! : n)).sort(); return null; });
		backend.on('delete_path', ({ path }) => { tree[ROOT] = tree[ROOT]!.filter((n) => n !== String(path).split('\\').pop()); return null; });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const renamed: string[] = [];
		const deleted: string[] = [];
		const opened: string[] = [];
		explorer.onPathRenamed = (from, to) => renamed.push(`${from}>${to}`);
		explorer.onPathDeleted = (p) => deleted.push(p);
		explorer.onFileOpened = (p) => opened.push(p);
		explorer.setRoot(ROOT);
		await flush();

		// New file from the title action: an inline input, validated, then created and opened.
		click(document.querySelector('.pane-header .codicon-new-file')!.parentElement);
		await flush();
		const input = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		type(input, 'a.txt');
		key(input, 'Enter');
		expect(notifications()[0]).toContain('already exists');
		type(input, 'b.txt');
		key(input, 'Enter');
		await flush();
		expect(backend.callsTo('create_file')[0]).toEqual({ path: `${ROOT}\\b.txt` });
		expect(texts('.tree .row .label')).toEqual(['a.txt', 'b.txt']);
		expect(opened).toEqual([`${ROOT}\\b.txt`]);

		// Rename through the context menu.
		rightClick(document.querySelector('.tree .row'));
		expect(menuLabels()).toEqual(['Open to the Right', 'Open to the Left', 'Open Below', 'Open Above', 'Open in Hex Viewer', 'New File...', 'New Folder...', 'Reveal in File Explorer', 'Open in Integrated Terminal', 'Cut', 'Copy', 'Copy Path', 'Copy Relative Path', 'Paste', 'Duplicate', 'Select for Compare', 'Rename...', 'Delete']);
		// "Open in Hex Viewer" hands the clicked file's path to the hex tab.
		const hexed: string[] = [];
		explorer.onOpenHex = (p) => hexed.push(p);
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Open in Hex Viewer'));
		expect(hexed).toEqual([`${ROOT}\\a.txt`]);
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Copy Relative Path'));
		await flush();
		expect(backend.clipboard).toEqual(['a.txt']);
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Rename...'));
		await flush();
		const rename = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		expect(rename.value).toBe('a.txt');
		type(rename, 'z.txt');
		key(rename, 'Enter');
		await flush();
		expect(renamed).toEqual([`${ROOT}\\a.txt>${ROOT}\\z.txt`]);
		expect(texts('.tree .row .label')).toEqual(['b.txt', 'z.txt']);

		// Delete asks first.
		rightClick(document.querySelectorAll('.tree .row')[1]);
		click(menuItem('Delete'));
		await flush();
		// VS Code's wording: the file goes to the Recycle Bin, where it can be restored.
		expect(notifications().at(-1)).toContain("delete 'z.txt'? You can restore this file from the Recycle Bin");
		click(notificationButton('Move to Recycle Bin'));
		await flush();
		expect(backend.callsTo('delete_path').at(-1)).toEqual({ path: `${ROOT}\\z.txt`, permanent: false });
		expect(deleted).toEqual([`${ROOT}\\z.txt`]);
		expect(texts('.tree .row .label')).toEqual(['b.txt']);

		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Reveal in File Explorer'));
		await flush();
		expect(backend.revealed).toEqual([`${ROOT}\\b.txt`]);

		// Shift+Delete deletes permanently, with the irreversible warning.
		await explorer.reveal(`${ROOT}\\b.txt`);
		document.querySelector<HTMLElement>('.pane-body')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', shiftKey: true, bubbles: true }));
		await flush();
		expect(notifications().at(-1)).toContain("permanently delete 'b.txt'");
		click(notificationButton('Delete Permanently'));
		await flush();
		expect(backend.callsTo('delete_path').at(-1)).toEqual({ path: `${ROOT}\\b.txt`, permanent: true });
		expect(texts('.tree .row .label')).toEqual([]);
	});

	it('hides the desktop-only Reveal entry on the remote shell, keeps it on the desktop', async () => {
		fileSystem({ [ROOT]: ['README.md'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		// On the desktop the PC's own File Explorer is a real place to show.
		rightClick(document.querySelector('.tree .row'));
		expect(menuLabels()).toContain('Reveal in File Explorer');
		// The remote workbench's marker (boot.ts sets it before main.ts loads): a browser
		// page has no such place — the entry hides while the rest of the menu stands.
		document.documentElement.setAttribute('data-remote-shell', '');
		try {
			rightClick(document.querySelector('.tree .row'));
			expect(menuLabels()).not.toContain('Reveal in File Explorer');
			expect(menuLabels()).toContain('Copy Path');
		} finally {
			document.documentElement.removeAttribute('data-remote-shell');
		}
	});

	it("a Markdown file opens with its preview — the menu leads with VS Code's own pair of rows", async () => {
		fileSystem({ [ROOT]: ['README.md', 'notes.markdown', 'a.txt'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const previewed: Array<[string, boolean]> = [];
		explorer.onOpenMarkdownPreview = (path, toSide) => previewed.push([path, toSide]);
		explorer.setRoot(ROOT);
		await flush();
		const rowFor = (name: string) =>
			[...document.querySelectorAll<HTMLElement>('.tree .row')].find((row) => row.querySelector('.label')?.textContent === name)!;

		// The preview rows lead a .md file's menu, handing the clicked path over.
		rightClick(rowFor('README.md'));
		expect(menuLabels().slice(0, 2)).toEqual(['Open Preview', 'Open Preview to the Side']);
		click(menuItem('Open Preview'));
		expect(previewed).toEqual([[`${ROOT}\\README.md`, false]]);
		rightClick(rowFor('README.md'));
		click(menuItem('Open Preview to the Side'));
		expect(previewed[1]).toEqual([`${ROOT}\\README.md`, true]);

		// The long .markdown spelling answers too; a plain text file never shows the rows.
		rightClick(rowFor('notes.markdown'));
		expect(menuLabels()).toContain('Open Preview');
		rightClick(rowFor('a.txt'));
		expect(menuLabels()).not.toContain('Open Preview');
	});

	it('an HTML file opens in the default browser — the explorer menu entry hands it the path', async () => {
		fileSystem({ [ROOT]: ['page.html', 'index.htm', 'site.xhtml', 'a.txt'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		const rowFor = (name: string) =>
			[...document.querySelectorAll<HTMLElement>('.tree .row')].find((row) => row.querySelector('.label')?.textContent === name)!;

		// Every HTML spelling carries the row; the opener's open-path answers it.
		for (const name of ['page.html', 'index.htm', 'site.xhtml']) {
			rightClick(rowFor(name));
			expect(menuLabels()).toContain('Open in Default Browser');
			click(menuItem('Open in Default Browser'));
			await flush();
		}
		expect(backend.openedPaths).toEqual([`${ROOT}\\page.html`, `${ROOT}\\index.htm`, `${ROOT}\\site.xhtml`]);

		// A non-HTML file never shows the row, and the remote shell (a visitor's browser
		// cannot reach the PC's file) hides it like the Reveal entry.
		rightClick(rowFor('a.txt'));
		expect(menuLabels()).not.toContain('Open in Default Browser');
		document.documentElement.setAttribute('data-remote-shell', '');
		try {
			rightClick(rowFor('page.html'));
			expect(menuLabels()).not.toContain('Open in Default Browser');
			expect(menuLabels()).toContain('Open to the Right');
		} finally {
			document.documentElement.removeAttribute('data-remote-shell');
		}
	});

	it("the transfer rows are the remote session's alone — the desktop never shows them (K16)", async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		const rows = () => document.querySelectorAll('.tree .row');
		// The desktop app has no transfer rows at all: copying between two folders of one
		// machine is the system file manager's job, and the native-picker pair left with
		// its commands (docs/remote-client-plan.md §11).
		rightClick(rows()[1]);
		expect(menuLabels()).not.toContain('Download');
		rightClick(rows()[0]);
		expect(menuLabels()).not.toContain('Download as Zip');
		expect(menuLabels()).not.toContain('Upload Files Here…');
		// A browser session's own UI keeps them (its transport is the remote wire): a
		// file downloads straight, a folder downloads zipped and receives uploads.
		document.documentElement.setAttribute('data-remote-shell', '');
		try {
			rightClick(rows()[1]);
			expect(menuLabels()).toContain('Download');
			expect(menuLabels()).not.toContain('Download as Zip');
			rightClick(rows()[0]);
			expect(menuLabels()).toContain('Download as Zip');
			expect(menuLabels()).toContain('Upload Files Here…');
			expect(menuLabels()).toContain('Upload Folder Here…');
		} finally {
			document.documentElement.removeAttribute('data-remote-shell');
		}
	});

	it('opens folders in the integrated terminal and keeps an inline input across a refresh', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const terminals: string[] = [];
		explorer.onOpenInTerminal = (folder) => terminals.push(folder);
		explorer.setRoot(ROOT);
		await flush();

		rightClick(document.querySelector('.tree .row'));
		expect(menuLabels()).toContain('Open in Integrated Terminal');
		click(menuItem('Open in Integrated Terminal'));
		expect(terminals).toEqual([`${ROOT}\\src`]);
		// A file row gets the entry too: the terminal opens at the file's containing folder.
		rightClick(document.querySelectorAll('.tree .row')[1]);
		expect(menuLabels()).toContain('Open in Integrated Terminal');
		click(menuItem('Open in Integrated Terminal'));
		expect(terminals).toEqual([`${ROOT}\\src`, ROOT]);

		// A refresh while an inline input is open keeps the input — VS Code does not close a
		// half-typed name box over a watcher burst — typed value and all; the user's own
		// Escape is what settles it as cancelled.
		const creating = explorer.newFile();
		await flush();
		const input = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		type(input, 'b.t');
		await explorer.refresh();
		await flush();
		expect(document.querySelector('.tree input.inline-input')).toBe(input);
		expect(input.value).toBe('b.t');
		expect(backend.callsTo('create_file')).toHaveLength(0);
		key(input, 'Escape');
		await creating; // the user's own Escape settles it, as cancelled
	});

	it('a refresh settles an inline input whose anchor row vanished', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/'], [`${ROOT}\\src`]: [] };
		fileSystem(tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row')); // select and expand src: newFile lands in it
		await flush();
		const creating = explorer.newFile();
		await flush();
		expect(document.querySelector('.tree input.inline-input')).not.toBeNull();
		// The anchor folder vanished from the disk: the refresh drops its row and the input
		// with it, and the awaiting operation settles as cancelled instead of hanging.
		tree[ROOT] = [];
		await explorer.refresh();
		await flush();
		await creating;
		expect(backend.callsTo('create_file')).toHaveLength(0);
	});

	it('runs Module Analysis over one folder or a multi-folder selection', async () => {
		fileSystem({ [ROOT]: ['src/', 'lib/', 'README.md'], [`${ROOT}\\src`]: ['a.ts'], [`${ROOT}\\lib`]: ['b.ts'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const scopes: string[][] = [];
		explorer.onModuleAnalysis = (folders) => scopes.push(folders);
		explorer.setRoot(ROOT);
		await flush();

		// One folder: the entry is there for folders only, and hands the folder's
		// repo-relative posix path over.
		const rows = document.querySelectorAll<HTMLElement>('.tree .row');
		rightClick(rows[0]);
		expect(menuLabels()).toContain('Module Analysis');
		click(menuItem('Module Analysis'));
		expect(scopes).toEqual([['src']]);
		rightClick(rows[2]);
		expect(menuLabels()).not.toContain('Module Analysis');

		// Two folders picked together (Ctrl+click): both scope one report — the
		// README check left it selected, so it rides along and is passed over.
		scopes.length = 0;
		rows[0].dispatchEvent(new MouseEvent('click', { bubbles: true, ctrlKey: true }));
		rows[1].dispatchEvent(new MouseEvent('click', { bubbles: true, ctrlKey: true }));
		rightClick(rows[1]);
		click(menuItem('Module Analysis'));
		expect(scopes).toEqual([['src', 'lib']]);

		// The file's own menu keeps the entry off, and the mixed selection's
		// report still covers exactly the folders.
		scopes.length = 0;
		rightClick(rows[2]);
		expect(menuLabels()).not.toContain('Module Analysis');
		rightClick(rows[1]);
		click(menuItem('Module Analysis'));
		expect(scopes).toEqual([['src', 'lib']]);
	});

	it('a multi-selection copies every path and deletes every entry together', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['a.txt', 'b.txt', 'c.txt'] };
		fileSystem(tree);
		backend.on('delete_path', ({ path }) => { tree[ROOT] = tree[ROOT]!.filter((n) => n !== String(path).split('\\').pop()); return null; });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const deleted: string[] = [];
		explorer.onPathDeleted = (p) => deleted.push(p);
		explorer.setRoot(ROOT);
		await flush();
		const rows = () => Array.from(document.querySelectorAll<HTMLElement>('.tree .row'));

		// Ctrl+click a second file, then right-click inside the selection: the copy carries
		// every selected path, one per line, in selection order (VS Code's behaviour).
		rows()[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
		rows()[1].dispatchEvent(new MouseEvent('click', { bubbles: true, ctrlKey: true }));
		rightClick(rows()[1]);
		expect(texts('.tree .row.selected .label')).toEqual(['a.txt', 'b.txt']);
		click(menuItem('Copy Path'));
		await flush();
		expect(backend.clipboard).toEqual([`${ROOT}\\a.txt\n${ROOT}\\b.txt`]);
		rightClick(rows()[1]);
		click(menuItem('Copy Relative Path'));
		await flush();
		expect(backend.clipboard.at(-1)).toBe('a.txt\nb.txt');

		// Delete acts on the whole selection: one confirmation naming the count, each entry
		// deleted through the same IPC path, one refresh at the end.
		rightClick(rows()[1]);
		click(menuItem('Delete'));
		await flush();
		expect(notifications().at(-1)).toContain('delete 2 entries');
		expect(notifications().at(-1)).toContain('restore them from the Recycle Bin');
		click(notificationButton('Move to Recycle Bin'));
		await flush();
		expect(backend.callsTo('delete_path')).toEqual([
			{ path: `${ROOT}\\a.txt`, permanent: false },
			{ path: `${ROOT}\\b.txt`, permanent: false }
		]);
		expect(deleted).toEqual([`${ROOT}\\a.txt`, `${ROOT}\\b.txt`]);
		expect(texts('.tree .row .label')).toEqual(['c.txt']);

		// Keyboard Delete over a fresh selection deletes the group too; Shift+Delete makes
		// the whole group permanent, still one confirmation.
		tree[ROOT] = ['d.txt', 'e.txt'];
		await explorer.refresh();
		rows()[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
		rows()[1].dispatchEvent(new MouseEvent('click', { bubbles: true, ctrlKey: true }));
		document.querySelector<HTMLElement>('.pane-body')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', shiftKey: true, bubbles: true }));
		await flush();
		expect(notifications().at(-1)).toContain('permanently delete 2 entries');
		click(notificationButton('Delete Permanently'));
		await flush();
		expect(backend.callsTo('delete_path').slice(-2)).toEqual([
			{ path: `${ROOT}\\d.txt`, permanent: true },
			{ path: `${ROOT}\\e.txt`, permanent: true }
		]);
		expect(deleted.slice(-2)).toEqual([`${ROOT}\\d.txt`, `${ROOT}\\e.txt`]);
		expect(texts('.tree .row .label')).toEqual([]);
	});

	it('pairs entries for compare the VS Code way: Select for Compare, then Compare with Selected', async () => {
		fileSystem({ [ROOT]: ['a.txt', 'b.txt', 'src/', 'other/'], [`${ROOT}\\src`]: [], [`${ROOT}\\other`]: [] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const compares: Array<[string, string, boolean]> = [];
		explorer.onCompare = (left, right, isDir) => compares.push([left, right, isDir]);
		explorer.setRoot(ROOT);
		await flush();
		const rowFor = (name: string) =>
			[...document.querySelectorAll<HTMLElement>('.tree .row')].find((row) => row.querySelector('.label')?.textContent === name)!;

		// Every menu offers the pick, and picking announces nothing (VS Code stays quiet).
		rightClick(rowFor('a.txt'));
		expect(menuLabels()).toContain('Select for Compare');
		expect(menuLabels()).not.toContain('Compare with Selected');
		click(menuItem('Select for Compare'));
		expect(notifications()).toEqual([]);

		// The picked entry's own menu disables the pick and offers no pairing with itself.
		rightClick(rowFor('a.txt'));
		expect(menuItem('Select for Compare')!.classList.contains('disabled')).toBe(true);
		expect(menuLabels()).not.toContain('Compare with Selected');

		// Another entry of the same kind pairs: the picked entry is the left side, and
		// opening the pair clears the pick.
		rightClick(rowFor('b.txt'));
		click(menuItem('Compare with Selected'));
		expect(compares).toEqual([[`${ROOT}\\a.txt`, `${ROOT}\\b.txt`, false]]);
		rightClick(rowFor('b.txt'));
		expect(menuLabels()).not.toContain('Compare with Selected');

		// A kind mismatch never pairs: the file stays picked and a folder's menu has no
		// pairing row, but picking the folder instead moves the pick.
		rightClick(rowFor('a.txt'));
		click(menuItem('Select for Compare'));
		rightClick(rowFor('src'));
		expect(menuLabels()).not.toContain('Compare with Selected');
		click(menuItem('Select for Compare'));
		rightClick(rowFor('other'));
		click(menuItem('Compare with Selected'));
		expect(compares.at(-1)).toEqual([`${ROOT}\\src`, `${ROOT}\\other`, true]);

		// The pick rides across refreshes, but a folder switch drops it.
		rightClick(rowFor('a.txt'));
		click(menuItem('Select for Compare'));
		await explorer.refresh();
		rightClick(rowFor('b.txt'));
		expect(menuLabels()).toContain('Compare with Selected');
		explorer.setRoot(ROOT);
		await flush();
		rightClick(rowFor('b.txt'));
		expect(menuLabels()).not.toContain('Compare with Selected');
	});
});

describe('explorer renames and refreshes', () => {
	it('a case-only rename is a rename, not a collision with the entry itself', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['README.md', 'other.md'] };
		fileSystem(tree);
		backend.on('rename_path', ({ from, to }) => {
			tree[ROOT] = tree[ROOT]!.map((n) => (n === basename(String(from)) ? basename(String(to)) : n));
			return null;
		});
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const renamed: string[] = [];
		explorer.onPathRenamed = (from, to) => renamed.push(`${from}>${to}`);
		explorer.setRoot(ROOT);
		await flush();

		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Rename...'));
		await flush();
		const input = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		// Another entry's name, whatever its case, still collides...
		type(input, 'OTHER.md');
		key(input, 'Enter');
		expect(notifications().at(-1)).toContain('already exists');
		// ...but the entry's own name respelled goes through.
		type(input, 'readme.md');
		key(input, 'Enter');
		await flush();
		expect(backend.callsTo('rename_path')).toEqual([{ from: `${ROOT}\\README.md`, to: `${ROOT}\\readme.md` }]);
		expect(renamed).toEqual([`${ROOT}\\README.md>${ROOT}\\readme.md`]);
		expect(texts('.tree .row .label')).toEqual(['readme.md', 'other.md']);
	});

	it('an expanded folder stays expanded across its rename, and a deleted one leaves the expanded set', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'lib/'], [`${ROOT}\\src`]: ['deep/'], [`${ROOT}\\src\\deep`]: ['a.ts'], [`${ROOT}\\lib`]: ['b.ts'] };
		fileSystem(tree);
		backend.on('rename_path', () => {
			tree[ROOT] = ['lib/', 'source/'];
			tree[`${ROOT}\\source`] = tree[`${ROOT}\\src`]!;
			tree[`${ROOT}\\source\\deep`] = tree[`${ROOT}\\src\\deep`]!;
			return null;
		});
		backend.on('delete_path', () => {
			tree[ROOT] = ['source/'];
			return null;
		});
		const explorer = new Explorer(document.getElementById('sidebar')!);
		let expandedChanges = 0;
		explorer.onExpandedChange = () => expandedChanges++;
		explorer.setRoot(ROOT);
		await flush();
		// Expand src and src/deep, and lib.
		click(document.querySelector('.tree .row'));
		await flush();
		click(document.querySelectorAll('.tree .row')[1]);
		await flush();
		click(document.querySelectorAll('.tree .row')[3]);
		await flush();
		expect(texts('.tree .row .label')).toEqual(['src', 'deep', 'a.ts', 'lib', 'b.ts']);
		expect(explorer.expandedFolders().sort()).toEqual(['lib', 'src', 'src/deep']);

		// Rename src -> source: it and its child stay open under the new name; the old
		// spellings are gone from the set (they would be saved into the session forever).
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Rename...'));
		await flush();
		const input = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		type(input, 'source');
		key(input, 'Enter');
		await flush();
		expect(explorer.expandedFolders().sort()).toEqual(['lib', 'source', 'source/deep']);
		expect(texts('.tree .row .label')).toEqual(['lib', 'b.ts', 'source', 'deep', 'a.ts']);
		expect(expandedChanges).toBeGreaterThan(3);

		// Delete lib: its expanded entry goes with it.
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Delete'));
		await flush();
		click(notificationButton('Move to Recycle Bin'));
		await flush();
		expect(explorer.expandedFolders().sort()).toEqual(['source', 'source/deep']);
		expect(texts('.tree .row .label')).toEqual(['source', 'deep', 'a.ts']);
	});

	it('refresh settles only once every expanded level has been re-listed', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/'], [`${ROOT}\\src`]: ['a.ts'] };
		fileSystem(tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row'));
		await flush();
		expect(texts('.tree .row .label')).toEqual(['src', 'a.ts']);

		// The top level is unchanged (the reconciliation's fast path); the nested one gained a
		// file, and its listing lands late - refresh() must still wait for it.
		tree[`${ROOT}\\src`] = ['a.ts', 'b.ts'];
		const listDir = backend.handlers.get('list_dir')!;
		backend.on('list_dir', (args) => {
			const entries = listDir(args);
			return String(args['path']).endsWith('src') ? new Promise((resolve) => setTimeout(() => resolve(entries), 20)) : entries;
		});
		await explorer.refresh();
		expect(texts('.tree .row .label')).toEqual(['src', 'a.ts', 'b.ts']);
	});

	// 1200 rows reconcile four times (three pages plus the refresh); under the full suite's
	// load — the vm pool shares one jsdom per worker, so co-resident files' timers interleave —
	// that crosses vitest's 5 s default, and a timeout here leaves this test's in-flight
	// refresh landing in the NEXT test's recording. The volume is the point; the budget follows.
	it('pages huge directories over the remote shell, loading more on demand', async () => {
		// The remote workbench's marker (boot.ts sets it before main.ts loads): over the
		// WebSocket every byte is metered, so a directory pages instead of arriving whole.
		document.documentElement.setAttribute('data-remote-shell', '');
		try {
			const many = Array.from({ length: 1200 }, (_, i) => `f${String(i).padStart(4, '0')}.txt`);
			fileSystem({ [ROOT]: many });
			const pages: Record<string, unknown>[] = [];
			backend.on('list_dir_page', (args) => {
				pages.push({ ...args });
				const offset = Number(args['offset']);
				const limit = Number(args['limit']);
				return { entries: many.slice(offset, offset + limit).map((name) => ({ name, path: `${ROOT}\\${name}`, isDir: false, size: 0 })), total: many.length, offset, limit };
			});
			const explorer = new Explorer(document.getElementById('sidebar')!);
			explorer.setRoot(ROOT);
			await flush();
			// The first 500 arrive; a "load more" row gates the rest.
			expect(backend.callsTo('list_dir')).toHaveLength(0);
			expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(500);
			const more = document.querySelector<HTMLElement>('.tree .row.load-more')!;
			expect(more.textContent).toContain('500');
			expect(more.textContent).toContain('1200');

			click(more);
			await flush();
			expect(pages.at(-1)).toMatchObject({ offset: 500 });
			expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(1000);
			expect(document.querySelector('.tree .row.load-more')).not.toBeNull();

			click(document.querySelector('.tree .row.load-more')!);
			await flush();
			expect(pages.at(-1)).toMatchObject({ offset: 1000 });
			expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(1200);
			// The last page landed: the gate row is gone.
			expect(document.querySelector('.tree .row.load-more')).toBeNull();

			// A refresh keeps what was loaded (the same span re-read), not the whole listing.
			await explorer.refresh();
			expect(pages.at(-1)).toMatchObject({ offset: 0 });
			expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(1200);
			expect(document.querySelector('.tree .row.load-more')).toBeNull();
		} finally {
			document.documentElement.removeAttribute('data-remote-shell');
		}
	}, 20_000);

	it('pages huge directories on the desktop too, loading more on demand', async () => {
		const many = Array.from({ length: 1200 }, (_, i) => `f${i}.txt`);
		fileSystem({ [ROOT]: many });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(500);
		const more = document.querySelector<HTMLElement>('.tree .row.load-more')!;
		expect(more).not.toBeNull();
		expect(more.textContent).toContain('500');
		expect(more.textContent).toContain('1200');
		click(more);
		await flush();
		expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(1000);
		click(document.querySelector('.tree .row.load-more')!);
		await flush();
		expect(document.querySelectorAll('.tree .row:not(.load-more)')).toHaveLength(1200);
		expect(document.querySelector('.tree .row.load-more')).toBeNull();
	}, 20_000);
});

describe('explorer multi-root workspaces', () => {
	const ONE = `${ROOT}\\one`;
	const TWO = `${ROOT}\\two`;

	function multiRootFileSystem(): Record<string, string[]> {
		const tree: Record<string, string[]> = {
			[ONE]: ['src/'],
			[`${ONE}\\src`]: ['a.ts'],
			[TWO]: ['lib/'],
			[`${TWO}\\lib`]: ['b.ts']
		};
		fileSystem(tree);
		return tree;
	}

	it('reveals a second root\'s file (the walk runs from the entry\'s own root)', async () => {
		multiRootFileSystem();
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoots([ONE, TWO]);
		await flush();
		// The virtual top level: each root row followed by its own listing.
		expect(texts('.tree .row .label')).toEqual(['one', 'src', 'two', 'lib']);

		// The old walk spelled the target relative to the first root, got the absolute path
		// back and silently no-oped; now the second root's folder expands and the file is
		// selected.
		await explorer.reveal(`${TWO}\\lib\\b.ts`);
		await flush();
		expect(texts('.tree .row.selected .label')).toEqual(['b.ts']);
		expect(texts('.tree .row .label')).toEqual(['one', 'src', 'two', 'lib', 'b.ts']);
	});

	it('round-trips every root\'s expanded state through the snapshot', async () => {
		multiRootFileSystem();
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoots([ONE, TWO]);
		await flush();
		// One folder open under each root: one's src expands by click, two's lib by reveal.
		click(document.querySelectorAll('.tree .row')[1]); // the src row of one
		await flush();
		await explorer.reveal(`${TWO}\\lib\\b.ts`);
		await flush();
		expect(texts('.tree .row .label')).toEqual(['one', 'src', 'a.ts', 'two', 'lib', 'b.ts']);

		// The snapshot keys every entry by its own root (absolute posix spellings); a
		// reopen rebuilds both roots' open folders — the old mapping folded the other
		// roots' folders under the first root's path, where nothing matched.
		const snapshot = explorer.expandedFolders();
		expect(snapshot.sort()).toEqual(['C:/repo/one', 'C:/repo/one/src', 'C:/repo/two', 'C:/repo/two/lib']);
		document.getElementById('sidebar')!.innerHTML = '';
		const reopened = new Explorer(document.getElementById('sidebar')!);
		reopened.setRoots([ONE, TWO], snapshot);
		await flush();
		expect(texts('.tree .row .label')).toEqual(['one', 'src', 'a.ts', 'two', 'lib', 'b.ts']);
		expect(reopened.expandedFolders().sort()).toEqual(snapshot.sort());
	});

	it('validates a new name against the open root\'s own rendered children', async () => {
		multiRootFileSystem();
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoots([ONE, TWO]);
		await flush();
		// The first root: its children live behind the root row's virtual group, and the
		// old lookup read the tree's top level — the root rows — comparing against nothing.
		// A right-click selects the root row without collapsing it (a click toggles it).
		rightClick(document.querySelector('.tree .row')!);
		key(document, 'Escape');
		const creating = explorer.newFile();
		await flush();
		const input = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		type(input, 'src');
		key(input, 'Enter');
		expect(notifications().at(-1)).toContain('already exists');
		key(input, 'Escape');
		await creating;
		expect(backend.callsTo('create_file')).toHaveLength(0);

		// The second root answers the same way.
		const twoRow = Array.from(document.querySelectorAll<HTMLElement>('.tree .row')).find((row) => row.dataset['path'] === TWO)!;
		rightClick(twoRow);
		key(document, 'Escape');
		const second = explorer.newFile();
		await flush();
		const other = document.querySelector<HTMLInputElement>('.tree input.inline-input')!;
		type(other, 'lib');
		key(other, 'Enter');
		expect(notifications().at(-1)).toContain('already exists');
		key(other, 'Escape');
		await second;
		expect(backend.callsTo('create_file')).toHaveLength(0);
	});
});

describe('explorer external drops', () => {
	// jsdom lays nothing out, so the hit test reads a stubbed elementFromPoint — the
	// element each scenario drops on, what Tauri would answer at that point.
	const hitTest = (element: Element | null): void => {
		(document as Document & { elementFromPoint?: (x: number, y: number) => Element | null }).elementFromPoint = () => element;
	};
	afterEach(() => {
		delete (document as Document & { elementFromPoint?: unknown }).elementFromPoint;
	});

	/** A recording copy_into that lands every source in the destination (the tree gains it,
	 *  so the post-drop refresh and reveal see it). */
	function copyInto(tree: Record<string, string[]>): { copies: { sources: string[]; destDir: string }[] } {
		const copies: { sources: string[]; destDir: string }[] = [];
		backend.on('copy_into', ({ sources, destDir }) => {
			const dir = String(destDir);
			const landed = (sources as string[]).map((source) => {
				tree[dir] = [...(tree[dir] ?? []), basename(source)];
				return `${dir}\\${basename(source)}`;
			});
			copies.push({ sources: [...(sources as string[])], destDir: dir });
			return landed;
		});
		return { copies };
	}

	it('copies dropped files into the folder under the cursor, a file row\'s parent, or the root', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: ['a.ts'] };
		fileSystem(tree);
		const { copies } = copyInto(tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row')); // expand src
		await flush();
		const rows = () => document.querySelectorAll<HTMLElement>('.tree .row');

		// Over the src folder row: it rings and owns the drop; the copy lands inside it,
		// the ring goes, and the landed file is revealed and selected.
		hitTest(rows()[0]);
		expect(explorer.noteExternalDrag(10, 10)).toBe(true);
		expect(rows()[0].classList.contains('drop-into')).toBe(true);
		expect(await explorer.dropExternalFiles(10, 10, ['C:\\elsewhere\\dropped.txt'])).toBe(true);
		expect(copies).toEqual([{ sources: ['C:\\elsewhere\\dropped.txt'], destDir: `${ROOT}\\src` }]);
		expect(rows()[0].classList.contains('drop-into')).toBe(false);
		expect(texts('.tree .row.selected .label')).toEqual(['dropped.txt']);

		// Over a file row: its containing folder takes the drop.
		hitTest(rows()[1]); // a.ts
		expect(await explorer.dropExternalFiles(10, 10, ['C:\\elsewhere\\b.md'])).toBe(true);
		expect(copies.at(-1)).toEqual({ sources: ['C:\\elsewhere\\b.md'], destDir: `${ROOT}\\src` });

		// Over the tree's own background: the single root, ringed as the whole tree.
		hitTest(document.querySelector('.pane-body')!);
		expect(explorer.noteExternalDrag(10, 10)).toBe(true);
		expect(document.querySelector<HTMLElement>('.pane-body')!.classList.contains('drop-root')).toBe(true);
		expect(await explorer.dropExternalFiles(10, 10, ['C:\\elsewhere\\c.txt'])).toBe(true);
		expect(copies.at(-1)).toEqual({ sources: ['C:\\elsewhere\\c.txt'], destDir: ROOT });
	});

	it('a drop off the Explorer is not consumed — the workbench opens the files', async () => {
		fileSystem({ [ROOT]: ['README.md'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		hitTest(document.body); // the editor area
		expect(explorer.noteExternalDrag(5, 5)).toBe(false);
		expect(document.querySelector('.drop-into')).toBeNull();
		expect(await explorer.dropExternalFiles(5, 5, ['C:\\elsewhere\\x.txt'])).toBe(false);
		expect(backend.callsTo('copy_into')).toHaveLength(0);
	});

	it('a multi-root workspace has no background target, but each root row owns its drop', async () => {
		const tree: Record<string, string[]> = { [`${ROOT}\\one`]: ['a.txt'], [`${ROOT}\\two`]: ['b.txt'] };
		fileSystem(tree);
		const { copies } = copyInto(tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoots([`${ROOT}\\one`, `${ROOT}\\two`]);
		await flush();
		// The virtual top level's background: no one folder owns the drop.
		hitTest(document.querySelector('.pane-body')!);
		expect(explorer.noteExternalDrag(5, 5)).toBe(false);
		expect(await explorer.dropExternalFiles(5, 5, ['C:\\elsewhere\\x.txt'])).toBe(false);
		// The second root's row: the drop copies into that root alone.
		const twoRow = Array.from(document.querySelectorAll<HTMLElement>('.tree .row')).find((row) => row.dataset['path'] === `${ROOT}\\two`)!;
		hitTest(twoRow);
		expect(explorer.noteExternalDrag(5, 5)).toBe(true);
		expect(twoRow.classList.contains('drop-into')).toBe(true);
		expect(await explorer.dropExternalFiles(5, 5, ['C:\\elsewhere\\x.txt'])).toBe(true);
		expect(copies).toEqual([{ sources: ['C:\\elsewhere\\x.txt'], destDir: `${ROOT}\\two` }]);
	});

	it('a failed copy reports and still consumes the drop', async () => {
		fileSystem({ [ROOT]: ['README.md'] });
		backend.on('copy_into', () => {
			throw new Error('disk full');
		});
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		hitTest(document.querySelector('.tree .row')); // the README row: its parent (the root) takes it
		expect(await explorer.dropExternalFiles(5, 5, ['C:\\elsewhere\\big.bin'])).toBe(true);
		expect(notifications().at(-1)).toContain('disk full');
	});
});

describe('explorer clipboard', () => {
	/** A recording paste half that lands every source in the destination (the tree gains
	 *  it, so the post-paste refresh and reveal see it). */
	function paste(command: 'fs_paste_copy' | 'fs_paste_move', tree: Record<string, string[]>): { calls: { sources: string[]; destDir: string }[] } {
		const calls: { sources: string[]; destDir: string }[] = [];
		backend.on(command, ({ sources, destDir }) => {
			const dir = String(destDir);
			const landed = (sources as string[]).map((source) => {
				tree[dir] = [...(tree[dir] ?? []), basename(source)];
				return `${dir}\\${basename(source)}`;
			});
			calls.push({ sources: [...(sources as string[])], destDir: dir });
			if (command === 'fs_paste_move') {
				// A move removes its source from the folder that held it.
				for (const source of sources as string[]) {
					const parent = source.slice(0, source.length - basename(source).length - 1);
					tree[parent] = (tree[parent] ?? []).filter((n) => n !== basename(source));
				}
			}
			return landed;
		});
		return { calls };
	}

	it('Copy then Paste pastes the selection into the pasted-on folder', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: ['a.ts'] };
		fileSystem(tree);
		const { calls } = paste('fs_paste_copy', tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row')); // expand src
		await flush();

		// Copy the README: its row menu clips it.
		rightClick(document.querySelectorAll('.tree .row')[2]);
		click(menuItem('Copy'));
		expect(backend.callsTo('fs_paste_copy')).toHaveLength(0);

		// Paste onto the src folder row: the copy lands inside it, revealed and selected.
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Paste'));
		await flush();
		expect(calls).toEqual([{ sources: [`${ROOT}\\README.md`], destDir: `${ROOT}\\src` }]);
		expect(texts('.tree .row.selected .label')).toEqual(['README.md']);
	});

	it('Cut dims its rows until the paste moves them, then the clipboard clears', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] };
		fileSystem(tree);
		const { calls } = paste('fs_paste_move', tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row')); // expand src
		await flush();
		const rows = () => Array.from(document.querySelectorAll<HTMLElement>('.tree .row'));

		rightClick(rows()[1]); // the README
		click(menuItem('Cut'));
		expect(rows()[1].classList.contains('cut-pending')).toBe(true);
		// A refresh reconciles rows without the clipboard's knowledge; the dim is re-painted.
		await explorer.refresh();
		expect(rows()[1].classList.contains('cut-pending')).toBe(true);

		rightClick(document.querySelector('.tree .row')); // the src folder
		click(menuItem('Paste'));
		await flush();
		expect(calls).toEqual([{ sources: [`${ROOT}\\README.md`], destDir: `${ROOT}\\src` }]);
		expect(backend.callsTo('fs_paste_move').length).toBe(1);
		// The moved entry is gone from the root's clipboard state: no row is dimmed any more.
		expect(rows().some((row) => row.classList.contains('cut-pending'))).toBe(false);
	});

	it('a multi-selection is what Cut and Copy speak for, Duplicate clones in place', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['a.txt', 'b.txt', 'c.txt'] };
		fileSystem(tree);
		const { calls } = paste('fs_paste_copy', tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		const rows = document.querySelectorAll<HTMLElement>('.tree .row');

		// Ctrl+click adds to the selection; the right-clicked row inside it clips the whole.
		click(rows[0], { ctrlKey: true });
		click(rows[1], { ctrlKey: true });
		rightClick(rows[1]);
		click(menuItem('Copy'));
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Paste'));
		await flush();
		expect(calls.at(-1)).toEqual({ sources: [`${ROOT}\\a.txt`, `${ROOT}\\b.txt`], destDir: ROOT });

		// Duplicate clones in place — the same paste-copy, one call per containing folder.
		rightClick(rows[2]);
		click(menuItem('Duplicate'));
		await flush();
		expect(calls.at(-1)).toEqual({ sources: [`${ROOT}\\c.txt`], destDir: ROOT });
	});

	it('the clipboard keys ride the tree focus alone: Ctrl+C clips, Ctrl+V pastes', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] };
		fileSystem(tree);
		const { calls } = paste('fs_paste_copy', tree);
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row')); // expand src
		await flush();
		const body = document.querySelector<HTMLElement>('.pane-body')!;

		// The selection stands on src (the click expanded it); ArrowDown reaches the README.
		key(body, 'ArrowDown');
		key(body, 'c', { ctrlKey: true });
		await flush();
		expect(backend.callsTo('fs_paste_copy')).toHaveLength(0);

		// ArrowUp back to src, then Ctrl+V pastes there — without the editor's global copy.
		key(body, 'ArrowUp');
		key(body, 'v', { ctrlKey: true });
		await flush();
		expect(calls).toEqual([{ sources: [`${ROOT}\\README.md`], destDir: `${ROOT}\\src` }]);
	});

	it('a failed paste reports and keeps the clipboard', async () => {
		const tree: Record<string, string[]> = { [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] };
		fileSystem(tree);
		backend.on('fs_paste_move', () => {
			throw new Error('cannot move');
		});
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		click(document.querySelector('.tree .row'));
		await flush();
		rightClick(document.querySelectorAll('.tree .row')[1]);
		click(menuItem('Cut'));
		rightClick(document.querySelector('.tree .row'));
		click(menuItem('Paste'));
		await flush();
		expect(notifications().at(-1)).toContain('cannot move');
		// The cut row keeps its dim: the clipboard still holds it for a retry.
		expect(document.querySelectorAll<HTMLElement>('.tree .row')[1].classList.contains('cut-pending')).toBe(true);
	});

	it('a folder row offers Find in Folder and hands the folder over', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: [] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		const found: string[] = [];
		explorer.onFindInFolder = (folder) => found.push(folder);
		explorer.setRoot(ROOT);
		await flush();

		rightClick(document.querySelector('.tree .row')); // the src folder
		expect(menuLabels()).toContain('Find in Folder...');
		click(menuItem('Find in Folder...'));
		expect(found).toEqual([`${ROOT}\\src`]);

		// A file row never shows the row.
		rightClick(document.querySelectorAll('.tree .row')[1]);
		expect(menuLabels()).not.toContain('Find in Folder...');
		key(document, 'Escape');
	});

	it('navigates by typed label characters (VS Code type navigation), Home/End and the chip clear', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: ['main.ts'] });
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		const body = document.querySelector<HTMLElement>('.pane-body')!;
		body.focus();

		// Home / End: the first and the last row.
		key(body, 'Home');
		expect(texts('.tree .row.selected .label')).toEqual(['src']);
		key(body, 'End');
		expect(texts('.tree .row.selected .label')).toEqual(['README.md']);

		// Typing navigates by label: 'r' matches both rows, the match at or after the anchor
		// (README) keeps the focus; every match highlights and the chip shows the buffer.
		key(body, 'r');
		expect(texts('.tree .row.filter-match .label')).toEqual(['src', 'README.md']);
		expect(texts('.tree .row.selected .label')).toEqual(['README.md']);
		key(body, 'e');
		expect(texts('.tree .row.filter-match .label')).toEqual(['README.md']);
		expect(document.querySelector('.type-filter .type-filter-text')!.textContent).toBe('re');

		// The chip's clear button drops the highlight and the chip, the focus back in the tree.
		click(document.querySelector('.type-filter .type-filter-clear'));
		expect(document.querySelector('.type-filter')).toBeNull();
		expect(document.querySelector('.row.filter-match')).toBeNull();

		// A buffer that matches nothing restarts with the character alone, then clears —
		// never a dead buffer. The next typed character starts a fresh match.
		key(body, 'z');
		expect(document.querySelector('.type-filter')).toBeNull();
		key(body, 'm');
		expect(document.querySelector('.type-filter .type-filter-text')!.textContent).toBe('m');
		expect(texts('.tree .row.selected .label')).toEqual(['README.md']);

		// Escape drops it all.
		key(body, 'Escape');
		expect(document.querySelector('.type-filter')).toBeNull();
		expect(document.querySelector('.row.filter-match')).toBeNull();
	});

	it('reveals the active file when the Explorer becomes visible (explorer.autoReveal)', async () => {
		fileSystem({ [ROOT]: ['src/', 'README.md'], [`${ROOT}\\src`]: ['main.ts'] });
		backend.on('boot_context', () => ({ file: null, actions: [], repo: null }));
		backend.on('ext_list', () => []);
		const workbench = new Workbench();
		workbench.explorer.setRoot(ROOT);
		await flush();
		// A file opened while the Explorer was elsewhere: the reveal parks on the workbench.
		workbench.pendingReveal = `${ROOT}\\src\\main.ts`;
		workbench.showView('explorer');
		await flush();
		expect(texts('.tree .row.selected .label')).toEqual(['main.ts']);
		expect(workbench.pendingReveal).toBeNull();
		workbench.dispose();
	});

	it('spins the folder twistie while lazily expanding a directory', async () => {
		fileSystem({ [ROOT]: ['src/'], [`${ROOT}\\src`]: ['a.ts'] });
		const orig = backend.handlers.get('list_dir')!;
		let release!: () => void;
		backend.on('list_dir', (args) => {
			const res = orig(args);
			if (String(args['path']).endsWith('src')) {
				return new Promise((resolve) => { release = () => resolve(res); });
			}
			return res;
		});
		const explorer = new Explorer(document.getElementById('sidebar')!);
		explorer.setRoot(ROOT);
		await flush();
		const srcRow = document.querySelector<HTMLElement>('.tree .row[data-dir="1"]')!;
		click(srcRow);
		await flush();
		expect(srcRow.querySelector('.twistie')!.className).toContain('codicon-loading');
		expect(srcRow.querySelector('.twistie')!.className).toContain('codicon-modifier-spin');
		release();
		await flush();
		expect(srcRow.querySelector('.twistie')!.className).toContain('codicon-chevron-down');
	});
});
