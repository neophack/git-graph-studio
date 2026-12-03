// The full-boot lifecycle: switching folders (or to a single file) with dirty editors,
// closing the window, and tearing the workbench down - the flows where a session snapshot is
// lost or a global listener leaks, exercised against the scripted backend like
// uiHarness.test.ts does.

import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { applyContributions, localizeAssetRoots, removeContributions } from '../src/features/extensions';
import type { Editor } from '../src/features/editor';
import { commands } from '../src/platform/commands';
import { ExtensionHost } from '../src/features/extensions';
import { createNodeRequire } from '../src/hosts/extModuleLoader';
import { createVscodeApi, Uri } from '../src/hosts/vscodeApi';
import * as state from '../src/platform/state';
import { hook, provideHook } from '../src/platform/hooks';
import { closeContextMenu } from '../src/platform/ui/index';
import { FS_CHANGED_EVENT, OPEN_PATHS_EVENT, Workbench } from '../src/workbench';
import { backend, windowApi } from './tauriMock';
import { click, DefaultingHandlers, flush, key, menuLabels, menuItem, notificationButton, texts, until, workbenchShell } from './helpers';

const REPO_A = 'C:\\repo-a';
const REPO_B = 'C:\\repo-b';
const STANDALONE = 'C:\\docs\\notes.md';

let workbench: Workbench;
/** The onCloseRequested handler of the live workbench, kept by the patched window mock so the
 *  window-close flow can be fired by hand (the stock mock discards it). */
let closeHandlers: ((event: { preventDefault(): void }) => Promise<void>)[];

const baseWindow = windowApi.getCurrentWindow;

beforeAll(async () => {
	// The editor widget lives in an async chunk; pay its one-time transform before the flows.
	await import('../src/features/editor');
});

beforeEach(async () => {
	localStorage.clear();
	workbenchShell();
	workbench?.dispose();
	backend.reset();
	backend.handlers = new DefaultingHandlers([
		['boot_context', () => ({ file: null, actions: [], repo: REPO_A })],
		['open_folder', ({ path }) => ({ root: path, isRepo: true })],
		['open_workspace', () => ({ roots: [{ root: `${REPO_A}\\one`, isRepo: true }, { root: `${REPO_A}\\two`, isRepo: true }] })],
		['open_single_file', () => null],
		['close_folder', () => null],
		['boot_stage', () => null],
		['webview_beat', () => null],
		['window_close_ack', () => null],
		['list_dir', () => []],
		['list_files', () => ['a.txt', 'b.txt']],
		['read_file', ({ path }) => ({ contents: `contents of ${String(path)}\n`, binary: false, size: 12 })],
		['read_file_at', () => ({ contents: 'one\n', binary: false, size: 3 })],
		['write_file', () => null],
		['file_fingerprint', () => '12:1'],
		['repo_head', () => ({ branch: 'main', shortHash: 'abc1234', ahead: 0, behind: 0, upstream: 'origin/main' })],
		['scm_status', () => []],
		['scm_branches', () => []],
		['scm_remotes', () => []],
		['scm_tags', () => []],
		['viewer_open', () => ({ docId: 1, lineCount: 1, language: 'plaintext', syntaxName: 'Plain Text', symbols: [] })],
		['viewer_close', () => null],
		['ext_list', () => []],
		['keybindings_read', () => null],
		['keybindings_write', () => null],
		['settings_read', () => null],
		['settings_write', () => null],
		['backup_list', () => []],
		['git_output_log', () => []],
		['graph_request', ({ message }) => ({ command: (message as { command: string }).command, error: null, commits: [] })]
	] as [string, (args: Record<string, unknown>) => unknown][]);

	closeHandlers = [];
	windowApi.getCurrentWindow = () => ({
		...baseWindow(),
		onCloseRequested: async (handler: (event: { preventDefault(): void }) => Promise<void>) => {
			closeHandlers.push(handler);
			return () => {
				const index = closeHandlers.indexOf(handler);
				if (index !== -1) closeHandlers.splice(index, 1);
			};
		}
	});

	workbench = new Workbench();
	await workbench.boot();
	await flush(10);
});

/** Open two tabs in the open folder and dirty the active one, as a user about to switch away. */
async function openAndDirty(files: string[]): Promise<void> {
	for (const file of files) await workbench.editors.openFile(file);
	await flush(8);
	workbench.editors.activeView!.dispatch({ changes: { from: 0, insert: 'dirty ' } });
	await flush(2);
	expect(workbench.editors.hasDirtyEditors()).toBe(true);
}

describe('the boot sequence', () => {
	it('asks the launch form in one round trip and starts the deferred services after the first frame', async () => {
		// The beforeEach booted the workbench against the scripted backend.
		expect(backend.callsTo('boot_context').length).toBe(1);
		expect(backend.callsTo('initial_file').length + backend.callsTo('initial_actions').length + backend.callsTo('initial_repo').length).toBe(0);
		// ...and the backend's heavy services (the symbol/analysis index builds, the watcher)
		// start only once the first frame with the folder has painted. The paint is jsdom's
		// ~16.7 ms frame timer, later than the beforeEach's zero-delay flush rounds can wait
		// out — on a loaded CI runner the tick landed past them and the count read 0
		// (2026-10-22) — so wait the frame out on the wall clock, then hold the count at one.
		await until(() => backend.callsTo('post_first_paint').length === 1);
		expect(backend.callsTo('post_first_paint').length).toBe(1);
	});

	it('starts the deferred services on a hidden page too — rAF is suspended there', async () => {
		// A page opened while hidden or occluded (a phone mirror driving this window, the
		// liveness reload of a minimized one) paints no frame, so its rAF never fires — the
		// watcher install would never start and the status bar's dot would sit gray forever
		// waiting for the push that never comes. Hidden runs the start on the microtask queue
		// (scheduleRefresh's own idiom), so the invoke lands without any frame at all.
		await until(() => backend.callsTo('post_first_paint').length === 1); // the boot's own start
		Reflect.defineProperty(document, 'hidden', { configurable: true, get: () => true });
		try {
			backend.calls.length = 0;
			await workbench.openFolder(REPO_B);
			// Two zero-delay rounds only — the frame timer (~16.7 ms) has not fired; the call
			// must already be here, and exactly once for this open.
			await flush(2);
			expect(backend.callsTo('post_first_paint').length).toBe(1);
		} finally {
			Reflect.deleteProperty(document, 'hidden');
		}
	});

	it('dismisses the native startup splash via boot_ready without waiting for requestAnimationFrame', () => {
		// The main window starts hidden (`visible: false`) while the native softbuffer
		// splash is up; WKWebView / Chromium suspend rAF on hidden/occluded windows, so
		// gating `boot_ready` on rAF stalled startup until the 10 s watchdog fired.
		const originalRaf = window.requestAnimationFrame;
		window.requestAnimationFrame = () => 0;
		try {
			workbench.dispose();
			backend.calls.length = 0;
			workbench = new Workbench();
			expect(backend.callsTo('boot_ready').length).toBe(1);
		} finally {
			window.requestAnimationFrame = originalRaf;
		}
	});

	it('applies the folder the launch already opened, without a second round trip', async () => {
		const openCallsBefore = backend.callsTo('open_folder').length;
		workbench.dispose();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: REPO_A, opened: { root: REPO_A, isRepo: true }, openedFor: REPO_A }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
		expect(workbench.currentRepo).toBe(REPO_A);
		// The folder rode along with boot_context: this boot ran no open_folder exchange.
		expect(backend.callsTo('open_folder').length).toBe(openCallsBefore);
	});

	/** Re-boot against the given launch context, with `remembered` as the last session's folder. */
	async function reboot(context: Record<string, unknown>, remembered: string): Promise<void> {
		workbench.dispose();
		state.rememberFolder(remembered);
		backend.calls.length = 0;
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], workspace: null, ...context }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
	}

	it('an explicit folder launch beats a remembered workspace file', async () => {
		await reboot({ repo: REPO_B, reloaded: false }, 'C:\\team.ggs-workspace');
		expect(backend.callsTo('open_workspace')).toEqual([]);
		expect(backend.callsTo('open_folder')).toEqual([{ path: REPO_B }]);
	});

	it('a page reload of a multi-root workspace reopens the workspace, not its first root alone', async () => {
		// The backend still holds the open workspace's roots, so `repo` is its first root —
		// opening that as a plain folder would drop the workspace's other roots.
		await reboot({ repo: `${REPO_A}\\one`, reloaded: true }, 'C:\\team.ggs-workspace');
		expect(backend.callsTo('open_workspace')).toEqual([{ path: 'C:\\team.ggs-workspace' }]);
		expect(backend.callsTo('open_folder')).toEqual([]);
	});

	it('a page reload reopens what the window holds now, not the workspace file it was launched with', async () => {
		// Launched as `ggs team.ggs-workspace`, then switched to a plain folder: the launch
		// form is spent, the reload shows the folder.
		await reboot({ repo: REPO_B, workspace: 'C:\\team.ggs-workspace', reloaded: true }, REPO_B);
		expect(backend.callsTo('open_workspace')).toEqual([]);
		expect(workbench.currentRepo).toBe(REPO_B);
	});

	it('a --new-window launch opens blank — the remembered folder stays closed', async () => {
		// The taskbar jump list's (and the File menu's) New Window: no folder restores,
		// none opens — yet the remembered fact stays for the next plain launch.
		await reboot({ repo: null, reloaded: false, blank: true }, REPO_B);
		expect(backend.callsTo('open_folder')).toEqual([]);
		expect(backend.callsTo('open_workspace')).toEqual([]);
		expect(state.lastFolder()).toBe(REPO_B);
		// A plain argumentless launch beside it still restores (the flag decides).
		await reboot({ repo: null, reloaded: false }, REPO_B);
		expect(backend.callsTo('open_folder')).toEqual([{ path: REPO_B }]);
	});

	it('the boot re-renders the taskbar jump list once a folder lands', async () => {
		await workbench.openFolder(REPO_B);
		await flush(6);
		const calls = backend.callsTo('jump_list_apply');
		expect(calls.length).toBeGreaterThanOrEqual(1);
		expect(calls.at(-1)!.folders[0]).toBe(REPO_B);
	});

	it('a single-file and a workspace launch run the deferred services too', async () => {
		// The `ggs <file>` and `ggs <workspace>` boots used to return before the idle block:
		// extensions never activated and the panel never restored on those windows.
		workbench.dispose();
		backend.handlers.set('boot_context', () => ({ file: STANDALONE, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
		expect(backend.callsTo('ext_list').length).toBeGreaterThanOrEqual(1);
		expect(backend.callsTo('boot_stage').some((args) => args.stage === 'single file shown')).toBe(true);

		workbench.dispose();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null, workspace: 'C:\\team.ggs-workspace', reloaded: false }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
		expect(backend.callsTo('open_workspace')).toEqual([{ path: 'C:\\team.ggs-workspace' }]);
		expect(backend.callsTo('ext_list').length).toBeGreaterThanOrEqual(2);
		// The backup recovery ran over the workspace's repository (a file launch has no
		// repo to recover over, so only the folder-shaped boot asks for the list).
		expect(backend.callsTo('backup_list').length).toBeGreaterThanOrEqual(1);
	});

	it('a folder that fails to open is dropped from the recents AND as the last folder', async () => {
		// Removed from the recents but kept as lastFolder, a broken folder re-opened (and
		// re-errored) at every boot.
		workbench.dispose();
		state.rememberFolder('C:\\broken');
		expect(state.lastFolder()).toBe('C:\\broken');
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null }));
		backend.handlers.set('open_folder', () => { throw new Error('gone'); });
		workbench = new Workbench();
		await workbench.boot();
		await flush(6);
		expect(state.lastFolder()).toBeNull();
		expect(state.recentFolders()).not.toContain('C:\\broken');
	});
});



describe('the session snapshot across a folder switch', () => {
	it('switching folders with a dirty editor keeps the old folder\'s session', async () => {
		await openAndDirty([`${REPO_A}\\a.txt`, `${REPO_A}\\b.txt`]);

		const switching = workbench.openFolder(REPO_B);
		await flush(4);
		click(notificationButton("Don't Save"));
		await switching;
		await flush(8);

		expect(workbench.currentRepo).toBe(REPO_B);
		// Settling the dirty editor closed the tabs; the snapshot must predate that.
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`, `${REPO_A}\\b.txt`]);
	});

	it('switching to a multi-root workspace with a dirty editor keeps the old folder\'s session', async () => {
		await openAndDirty([`${REPO_A}\\a.txt`]);

		const switching = workbench.openWorkspace('C:\\team.ggs-workspace');
		await flush(4);
		click(notificationButton("Don't Save"));
		await switching;
		await flush(8);

		expect(workbench.currentRepo).toBe(`${REPO_A}\\one`);
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`]);
	});

	it('a one-folder workspace keeps the old folder\'s session too (no double settle)', async () => {
		backend.handlers.set('open_workspace', () => ({ roots: [{ root: REPO_B, isRepo: true }] }));
		await openAndDirty([`${REPO_A}\\a.txt`]);

		const switching = workbench.openWorkspace('C:\\one.ggs-workspace');
		await flush(4);
		click(notificationButton("Don't Save"));
		await switching;
		await flush(8);

		// The single root delegates to the plain-folder path - which must not snapshot the
		// already-emptied editor area over the session saved before the settle.
		expect(workbench.currentRepo).toBe(REPO_B);
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`]);
	});

	it('Open File... (single-file mode) keeps the old folder\'s session', async () => {
		await openAndDirty([`${REPO_A}\\a.txt`]);

		const switching = workbench.openFileStandalone(STANDALONE);
		await flush(4);
		click(notificationButton("Don't Save"));
		await switching;
		await flush(8);

		expect(workbench.currentRepo).toBeNull();
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`]);
	});

	it('closing the window saves the session before settling dirty editors', async () => {
		await openAndDirty([`${REPO_A}\\a.txt`]);
		// Anything persisted earlier is stale: the close handler's own save must rewrite it
		// (the window dies long before the debounced save would fire).
		state.saveWorkspaceSnapshot(REPO_A, { openFiles: [], activeFile: null, expanded: [] });

		expect(closeHandlers).toHaveLength(1);
		let prevented = false;
		const closing = closeHandlers[0]!({ preventDefault: () => { prevented = true; } });
		await flush(4);
		click(notificationButton("Don't Save"));
		await closing;
		await flush(2);

		expect(prevented).toBe(false); // "Don't Save" lets the close through
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`]);
	});

	it('the close handler acks the backend watchdog before anything it awaits', async () => {
		// A dead webview cannot run the handler at all — and Tauri hands the whole close
		// decision to the page (it prevents the native close the moment the listener
		// exists), which is how a gray window could never be closed. The ack is the
		// page's first word: it crosses before `keepRunningHidden`'s own awaits, so the
		// backend's watchdog (window.rs) leaves the window to a live page and performs
		// the close itself only when no ack can come.
		expect(closeHandlers).toHaveLength(1);
		const acksBefore = backend.callsTo('window_close_ack').length;
		let acksWhenStatusQueried = -1;
		backend.handlers.set('remote_host_status', () => {
			acksWhenStatusQueried = backend.callsTo('window_close_ack').length;
			return { connected: false, remoteHostOnly: false, remoteSessions: 0, folders: [] };
		});
		const closing = closeHandlers[0]!({ preventDefault: () => undefined });
		await flush(2);

		// The status round trip is the handler's first await; by the time the backend
		// answers it, the ack is already on the wire.
		expect(acksWhenStatusQueried).toBe(acksBefore + 1);
		await closing;
	});
});

describe('single-file mode', () => {
	it('Open File... clears the workspace folders the extension host sees', async () => {
		expect(ExtensionHost.workspaceFolders).toEqual([REPO_A]); // the boot's applyRoots
		await workbench.openFileStandalone(STANDALONE);
		await flush(8);
		expect(workbench.currentRepo).toBeNull();
		expect(ExtensionHost.workspaceFolders).toEqual([]);
	});

	it('keeps the terminal panel hidden on single-file boot even when panelVisible was saved true', async () => {
		workbench.dispose();
		state.layout.panelVisible = true;
		state.saveLayout();
		backend.handlers.set('boot_context', () => ({ file: STANDALONE, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
		expect(workbench.singleFile).toBe(STANDALONE);
		expect(workbench.panel.isVisible()).toBe(false);
		expect(document.getElementById('panel')!.hidden).toBe(true);
		expect(document.getElementById('panelSash')!.hidden).toBe(true);
	});

	it('hides an already-open terminal panel when switching to single-file mode', async () => {
		workbench.panel.show('terminal');
		expect(workbench.panel.isVisible()).toBe(true);
		await workbench.openFileStandalone(STANDALONE);
		await flush(8);
		expect(workbench.panel.isVisible()).toBe(false);
		expect(document.getElementById('panel')!.hidden).toBe(true);
	});
});

describe('the keyboard routing', () => {
	it('a keydown targeted at the document itself is not treated as editor focus', async () => {
		await workbench.editors.openFile(`${REPO_A}\\a.txt`);
		await flush(8);
		const ran: string[] = [];
		const inner = workbench.editors.runEditorCommand;
		workbench.editors.runEditorCommand = (command) => { ran.push(command); inner(command); };

		// Nothing focused: the event's target is the document, which has no closest() - and is
		// not an editor, so the workbench's own undo command answers the key.
		key(document, 'z', { ctrlKey: true });
		expect(ran).toEqual(['undo']);

		// A real input keeps its own Ctrl+Z, though.
		const input = document.createElement('input');
		document.body.appendChild(input);
		key(input, 'z', { ctrlKey: true });
		expect(ran).toEqual(['undo']);
	});

	it('Ctrl+C and Ctrl+X stay the browser\'s own copy and cut, editor open or not', async () => {
		const executed: string[] = [];
		const original = document.execCommand;
		document.execCommand = ((command: string) => { executed.push(command); return true; }) as typeof document.execCommand;
		try {
			// Text selected in a report, a preview or the Output view, no editor open: the
			// workbench used to claim the key for the disabled `editor.copy` and swallow it.
			const report = document.createElement('div');
			report.className = 'an-list';
			report.textContent = 'src/main.ts:12';
			document.body.appendChild(report);
			expect(key(report, 'c', { ctrlKey: true }).defaultPrevented).toBe(false);
			expect(key(report, 'C', { metaKey: true, shiftKey: true }).defaultPrevented).toBe(false);

			// With an editor open the native event still does the copying, never a second
			// execCommand on top of a view's own clipboard write.
			await workbench.editors.openFile(`${REPO_A}\\a.txt`);
			await flush(8);
			expect(key(document, 'c', { ctrlKey: true }).defaultPrevented).toBe(false);
			expect(key(document, 'x', { ctrlKey: true }).defaultPrevented).toBe(false);
			expect(executed).toEqual([]);

			// The Edit menu's Copy still runs the command.
			await commands.execute('editor.copy');
			expect(executed).toEqual(['copy']);
		} finally {
			document.execCommand = original;
		}
	});
});

describe('dispose', () => {
	it('unwires every listener the workbench registered', async () => {
		// The boot's first `scm_status` rides an animation frame (the workbench defers it
		// past first paint), and flush()'s zero-delay rounds cannot wait a frame timer out:
		// on a loaded CI runner the straggler landed after the count was taken and grew it
		// by one. Settle real time first, then the promise chains it armed.
		await new Promise((resolve) => setTimeout(resolve, 40));
		await flush(8);
		const scmCallsBefore = backend.callsTo('scm_status').length;
		const fsListenersBefore = (backend.listeners.get(FS_CHANGED_EVENT) ?? []).length;
		expect(closeHandlers).toHaveLength(1);

		const reloaded: string[] = [];
		workbench.editors.reloadIfClean = async (path) => { reloaded.push(path); };
		let blurred = 0;
		workbench.editors.onWindowBlur = () => { blurred++; };

		workbench.dispose();

		// The backend event and the window-close handler are unlistened.
		expect((backend.listeners.get(FS_CHANGED_EVENT) ?? []).length).toBe(fsListenersBefore - 1);
		expect(closeHandlers).toHaveLength(0);
		backend.emit(FS_CHANGED_EVENT, { root: REPO_A, paths: ['a.txt'], truncated: false, gitChanged: false });
		expect(reloaded).toEqual([]);
		// The window focus/blur listeners are gone: no refresh, no editor blur.
		window.dispatchEvent(new Event('blur'));
		expect(blurred).toBe(0);
		window.dispatchEvent(new Event('focus'));
		await flush(5);
		expect(backend.callsTo('scm_status')).toHaveLength(scmCallsBefore);
	});
});

describe('a stale session restore', () => {
	it('leaves the new folder\'s editor layout and the restore flags alone', async () => {
		await workbench.editors.openFile(`${REPO_A}\\a.txt`);
		await flush(8);
		const groupsBefore = workbench.editors.groupCount;
		let gridApplied = 0;
		const applyGridLayout = workbench.editors.applyGridLayout.bind(workbench.editors);
		workbench.editors.applyGridLayout = (cell) => { gridApplied++; return applyGridLayout(cell); };

		// The restore scheduled by folder A fires when folder B is already open.
		const w = workbench as unknown as { restoreSnapshot(root: string, snapshot: state.WorkspaceSnapshot): Promise<void>; restoring: boolean };
		await w.restoreSnapshot(REPO_B, { openFiles: [`${REPO_B}\\b.txt`], activeFile: `${REPO_B}\\b.txt`, expanded: [] });

		expect(gridApplied).toBe(0);
		expect(workbench.editors.groupCount).toBe(groupsBefore);
		expect(workbench.editors.openFilePaths()).toEqual([`${REPO_A}\\a.txt`]);
		expect(w.restoring).toBe(false);
	});

	it('a session whose files the disk lost opens silently and prunes the snapshot', async () => {
		// A folder opened, then its files deleted/moved elsewhere: every boot used to raise
		// one sticky error toast per vanished path (os error 2/3), forever, because the
		// snapshot kept listing them.
		state.saveWorkspaceSnapshot(REPO_A, { openFiles: [`${REPO_A}\\a.txt`, `${REPO_A}\\gone.txt`], activeFile: `${REPO_A}\\a.txt`, expanded: [] });
		backend.handlers.set('read_file', ({ path }) => {
			if (String(path).endsWith('gone.txt')) throw new Error(`${String(path)}: 系统找不到指定的文件。(os error 2)`);
			return { contents: `contents of ${String(path)}\n`, binary: false, size: 12 };
		});

		const w = workbench as unknown as { restoreSnapshot(root: string, snapshot: state.WorkspaceSnapshot): Promise<void>; restoring: boolean };
		await w.restoreSnapshot(REPO_A, state.workspaceSnapshot(REPO_A)!);
		await flush(4);

		// The surviving file opened; the missing one left no tab and no toast.
		expect(workbench.editors.openFilePaths()).toEqual([`${REPO_A}\\a.txt`]);
		expect(texts('#notifications .message').join('\n')).not.toContain('os error');
		expect(w.restoring).toBe(false);
		// The snapshot now holds the surviving session: the vanished path is gone for good.
		expect(state.workspaceSnapshot(REPO_A)!.openFiles).toEqual([`${REPO_A}\\a.txt`]);
	});
});

describe('the watcher dot\u2019s retry of a starting report nothing answers', () => {
	it('re-invokes post_first_paint on the backoff and re-queries; a live answer stops the ladder', async () => {
		await until(() => backend.callsTo('post_first_paint').length === 1); // the boot's own start
		// The lost-install shape: the dot's answer says starting with no install behind
		// it. noteWatcherStatus is the push listener's own path, so this drives both the
		// query answer and a push the same way.
		const starting = { root: REPO_A, running: false, error: null, starting: true };
		backend.handlers.set('fs_watcher_status', () => [starting]);
		backend.calls.length = 0;
		workbench.noteWatcherStatus([starting]);
		// The first backoff tick (1 s out) drains and then re-queries; the still-starting
		// answer arms the next tick, whose timer the live answer below clears.
		await until(() => backend.callsTo('post_first_paint').length >= 1, 40, 4000);
		expect(backend.callsTo('fs_watcher_status').length).toBeGreaterThanOrEqual(1);
		backend.handlers.set('fs_watcher_status', () => [{ root: REPO_A, running: true, error: null, starting: false }]);
		await until(() => workbench.watcherRetryTimer === null, 40, 4000);
		// The live answer reset the ladder: a later starting report backoffs from 1 s
		// again, not from wherever the abandoned ladder stood.
		const drainCount = backend.callsTo('post_first_paint').length;
		workbench.noteWatcherStatus([starting]);
		expect(workbench.watcherRetryTimer).not.toBeNull();
		backend.handlers.set('fs_watcher_status', () => [{ root: REPO_A, running: true, error: null, starting: false }]);
		await until(() => workbench.watcherRetryTimer === null, 40, 4000);
		expect(backend.callsTo('post_first_paint').length).toBeGreaterThanOrEqual(drainCount);
	});

	it('a no-folder answer clears a pending retry', async () => {
		await until(() => backend.callsTo('post_first_paint').length === 1); // the boot's own start
		workbench.noteWatcherStatus([{ root: REPO_A, running: false, error: null, starting: true }]);
		expect(workbench.watcherRetryTimer).not.toBeNull();
		workbench.noteWatcherStatus([]);
		expect(workbench.watcherRetryTimer).toBeNull();
		// The cleared timer never fires its drain.
		backend.calls.length = 0;
		await new Promise((resolve) => setTimeout(resolve, 1100));
		expect(backend.callsTo('post_first_paint').length).toBe(0);
	});
});

describe('external changes the watcher could not list in full', () => {
	it('reloads every clean tab under the root, not just the active one', async () => {
		await workbench.editors.openFile(`${REPO_A}\\a.txt`);
		await workbench.editors.openFile(`${REPO_A}\\b.txt`);
		await flush(8);
		const reloaded: string[] = [];
		workbench.editors.reloadIfClean = async (path) => { reloaded.push(path); };

		// A truncated batch (a checkout touched more files than it lists): every open file of
		// that root re-reads itself - the inactive a.txt included - so switching to it later
		// never shows the pre-checkout contents.
		backend.emit(FS_CHANGED_EVENT, { root: REPO_A, paths: ['x.txt'], truncated: true, gitChanged: true });
		expect(reloaded.sort()).toEqual([`${REPO_A}\\a.txt`, `${REPO_A}\\b.txt`]);

		// A complete batch reloads exactly what it names.
		reloaded.length = 0;
		backend.emit(FS_CHANGED_EVENT, { root: REPO_A, paths: ['a.txt'], truncated: false, gitChanged: false });
		expect(reloaded).toEqual([`${REPO_A}\\a.txt`]);

		// A batch from another root (a folder that was just closed) is ignored altogether.
		reloaded.length = 0;
		backend.emit(FS_CHANGED_EVENT, { root: REPO_B, paths: ['a.txt'], truncated: true, gitChanged: false });
		expect(reloaded).toEqual([]);
	});

	it('a truncated batch re-reads the diff tabs whose working file sits under the root', async () => {
		// A checkout's batch names no paths: the Source Control diff a user left open must
		// follow its file like the file tabs do, or it shows the previous branch's
		// comparison until the tab (or the app) was closed and reopened.
		const disk: Record<string, string> = { 'src/a.ts': 'first\n' };
		backend.handlers.set('read_file_at', ({ revision, path }) => revision === '*'
			? { contents: disk[String(path)] ?? '', binary: false, size: 6, encoding: 'utf8', eol: 'lf' }
			: { contents: 'base\n', binary: false, size: 5, encoding: 'utf8', eol: 'lf' });
		await workbench.editors.openDiff({
			kind: 'diff', id: 'scm:worktree:src/a.ts', title: 'a.ts (Working Tree)',
			left: { revision: 'HEAD', path: 'src/a.ts', label: 'HEAD', exists: true },
			right: { revision: '*', path: 'src/a.ts', label: 'Working Tree', exists: true }
		});
		const groups = (workbench.editors as unknown as { groups: () => { open: Editor[] }[] }).groups();
		const diff = groups.flatMap((g) => g.open).find((e) => e.input.kind === 'diff')!;
		await until(() => diff.merge !== undefined);
		expect(diff.merge!.b.state.doc.toString()).toBe('first\n');

		disk['src/a.ts'] = 'checked out\n';
		backend.emit(FS_CHANGED_EVENT, { root: REPO_A, paths: [], truncated: true, gitChanged: true });
		await until(() => diff.merge!.b.state.doc.toString() === 'checked out\n');
	});
});

describe('an index-only watcher batch', () => {
	it('re-checks the Source Control view though no working-tree path moved', async () => {
		// The completing write of a stash apply (or of `stash push --staged`, a terminal
		// `git add`) rewrites `.git/index` alone: the working tree itself may not move, and
		// a batch dropped for naming nothing left the Source Control view on its previous
		// snapshot — the applied changes invisible until some unrelated file changed.
		await flush(8);
		const before = backend.callsTo('scm_status').length;

		backend.emit(FS_CHANGED_EVENT, { root: REPO_A, paths: [], truncated: false, gitChanged: false, gitIndexChanged: true });
		await flush(6);
		expect(backend.callsTo('scm_status').length).toBeGreaterThan(before);

		// A batch from another root is still ignored altogether.
		const settled = backend.callsTo('scm_status').length;
		backend.emit(FS_CHANGED_EVENT, { root: REPO_B, paths: [], truncated: false, gitChanged: false, gitIndexChanged: true });
		await flush(6);
		expect(backend.callsTo('scm_status').length).toBe(settled);
	});
});

describe('chords', () => {
	it('spells the second key like a binding, with every modifier, and Escape cancels', async () => {
		const ran: string[] = [];
		const { commands } = await import('../src/platform/commands');
		commands.register({ id: 'test.chordArrow', title: 'Chord Arrow', keybinding: 'Ctrl+K Alt+Left', run: () => { ran.push('arrow'); } });
		commands.register({ id: 'test.chordEnter', title: 'Chord Enter', keybinding: 'Ctrl+K Enter', run: () => { ran.push('enter'); } });
		commands.register({ id: 'test.chordTilde', title: 'Chord Tilde', keybinding: 'Ctrl+K Ctrl+Shift+`', run: () => { ran.push('tilde'); } });

		// "Ctrl+K Alt+Left": the arrow arrives as ArrowLeft, the Alt must count.
		key(document, 'k', { ctrlKey: true });
		key(document, 'ArrowLeft', { altKey: true });
		await flush();
		expect(ran).toEqual(['arrow']);

		// A named key keeps its spelling; a shifted glyph resolves to the unshifted key.
		key(document, 'k', { ctrlKey: true });
		key(document, 'Enter');
		key(document, 'k', { ctrlKey: true });
		key(document, '~', { ctrlKey: true, shiftKey: true });
		await flush();
		expect(ran).toEqual(['arrow', 'enter', 'tilde']);

		// Escape drops the pending chord: the next Enter is a plain Enter, not "Ctrl+K Enter".
		key(document, 'k', { ctrlKey: true });
		key(document, 'Escape');
		key(document, 'Enter');
		await flush();
		expect(ran).toEqual(['arrow', 'enter', 'tilde']);

		// The stock chord still works after all that.
		let shortcuts = 0;
		workbench.editors.openHelp = (help) => { if (help === 'shortcuts') shortcuts++; };
		key(document, 'k', { ctrlKey: true });
		key(document, 's', { ctrlKey: true });
		await flush();
		expect(shortcuts).toBe(1);
	});

	it('spells a chord\'s Space second key "Space", not the bare character', async () => {
		// The spacer branch ordered after the length check was dead code: the Space key IS a
		// one-character string, so "Ctrl+K Space" never resolved.
		const ran: string[] = [];
		const { commands } = await import('../src/platform/commands');
		commands.register({ id: 'test.chordSpace', title: 'Chord Space', keybinding: 'Ctrl+K Space', run: () => { ran.push('space'); } });

		key(document, 'k', { ctrlKey: true });
		key(document, ' ');
		await flush();
		expect(ran).toEqual(['space']);
	});
});

describe('the About box', () => {
	it('reports the version package.json carries, not a stale literal', async () => {
		const { commands } = await import('../src/platform/commands');
		const pkg = await import('../package.json');
		await commands.execute('help.about');
		const message = document.querySelector('#notifications .message')!.textContent!;
		expect(message).toContain(`Git Graph Studio ${pkg.version}`);
		expect(message).not.toContain('0.1.0 -');
	});
});

describe("the integrated terminal's open", () => {
	it('opens the shell IN the folder — the cwd rides the spawn, no cd line is typed', async () => {
		// The Explorer's "Open in Integrated Terminal" hands the folder to the spawn's
		// working directory (pty_create's cwd), VS Code's own shape. The shell that
		// starts at the workspace root is never asked to `cd` after the fact.
		const folders: string[] = [];
		workbench.panel.openTerminal = async (cwd?: string) => { folders.push(cwd ?? ''); };
		workbench.explorer.onOpenInTerminal!('C:\\My Projects\\repo');
		expect(folders).toEqual(['C:\\My Projects\\repo']);
	});
});

describe('files dragged onto the window', () => {
	// jsdom lays nothing out, so the Explorer's hit test reads a stubbed
	// elementFromPoint — the element each scenario drops on.
	const hitTest = (element: Element | null): void => {
		(document as Document & { elementFromPoint?: (x: number, y: number) => Element | null }).elementFromPoint = () => element;
	};
	afterEach(() => {
		delete (document as Document & { elementFromPoint?: unknown }).elementFromPoint;
	});

	it('opens each dropped file like "Open File..." would', async () => {
		expect(backend.dropHandlers).toHaveLength(1);
		// Dropped away from the Explorer (the editor area): the files open, as they always have.
		hitTest(document.body);
		backend.dropHandlers[0]!({ payload: { type: 'over', position: { x: 10, y: 10 } } });
		backend.dropHandlers[0]!({ payload: { type: 'drop', paths: [`${REPO_A}\\a.txt`, 'C:\\outside\\readme.md'], position: { x: 10, y: 10 } } });
		await flush(8);
		expect(workbench.editors.openFilePaths()).toEqual([`${REPO_A}\\a.txt`, 'C:\\outside\\readme.md']);
	});

	it('ignores the hover and leave phases', async () => {
		hitTest(document.body);
		backend.dropHandlers[0]!({ payload: { type: 'enter', paths: [`${REPO_A}\\a.txt`], position: { x: 10, y: 10 } } });
		backend.dropHandlers[0]!({ payload: { type: 'leave' } });
		await flush(4);
		expect(workbench.editors.openFilePaths()).toEqual([]);
	});

	it('copies into the Explorer folder under the cursor instead of opening', async () => {
		// A folder row in the open repo's tree (the boot's empty listing re-read).
		backend.handlers.set('list_dir', ({ path }) => String(path) === REPO_A
			? [{ name: 'src', path: `${REPO_A}\\src`, isDir: true, size: 0 }]
			: []);
		const copies: { sources: string[]; destDir: string }[] = [];
		backend.handlers.set('copy_into', ({ sources, destDir }) => {
			copies.push({ sources: sources.map(String), destDir: String(destDir) });
			return (sources as string[]).map((source) => `${destDir}\\${String(source).split('\\').pop()}`);
		});
		await workbench.explorer.refresh();
		const row = document.querySelector<HTMLElement>('#sidebar .tree .row[data-dir="1"]')!;
		hitTest(row);

		// The drag rings the folder under the cursor, and the drop copies into it — the
		// files never open as editor tabs.
		backend.dropHandlers[0]!({ payload: { type: 'enter', paths: ['C:\\elsewhere\\dropped.txt'], position: { x: 5, y: 5 } } });
		expect(row.classList.contains('drop-into')).toBe(true);
		backend.dropHandlers[0]!({ payload: { type: 'drop', paths: ['C:\\elsewhere\\dropped.txt'], position: { x: 5, y: 5 } } });
		await flush(10);
		expect(copies).toEqual([{ sources: ['C:\\elsewhere\\dropped.txt'], destDir: `${REPO_A}\\src` }]);
		expect(workbench.editors.openFilePaths()).toEqual([]);
		expect(row.classList.contains('drop-into')).toBe(false);
	});
});

describe('the Finder open-paths handoff', () => {
	it('hands a folder to a new instance while a window is showing something', async () => {
		backend.emit(OPEN_PATHS_EVENT, { folders: [REPO_B], files: [] });
		await flush(8);
		// The occupied window never reopens the folder itself — the new instance does.
		expect(backend.callsTo('app_new_instance')).toEqual([{ folder: REPO_B }]);
		expect(backend.callsTo('open_folder').some((args) => args.path === REPO_B)).toBe(false);
	});

	it('opens a file as an editor tab in the window that is showing a folder', async () => {
		backend.emit(OPEN_PATHS_EVENT, { folders: [], files: [STANDALONE] });
		await flush(8);
		expect(workbench.editors.openFilePaths()).toEqual([STANDALONE]);
		expect(backend.callsTo('app_new_instance')).toEqual([]);
	});

	it('takes a folder over an empty window, and a file standalone', async () => {
		// An empty window: boot with no repo and no remembered folder (the default boot's
		// REPO_A must not win as the recents entry).
		workbench.dispose();
		localStorage.clear();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(6);

		backend.emit(OPEN_PATHS_EVENT, { folders: [REPO_B], files: [] });
		await flush(8);
		// The beforeEach boot's own open of REPO_A stays in the log; what matters is that
		// the handoff's folder was opened here, and only once.
		expect(backend.callsTo('open_folder').filter((args) => args.path === REPO_B)).toEqual([{ path: REPO_B }]);
		expect(backend.callsTo('app_new_instance')).toEqual([]);

		// A file into the now-open folder opens as a tab, not a standalone window.
		backend.emit(OPEN_PATHS_EVENT, { folders: [], files: [STANDALONE] });
		await flush(8);
		expect(workbench.editors.openFilePaths()).toEqual([STANDALONE]);
		expect(backend.callsTo('boot_stage').some((args) => args.stage === 'single file shown')).toBe(false);
	});

	it('shows a file standalone when the window has nothing open', async () => {
		workbench.dispose();
		localStorage.clear();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(6);

		backend.emit(OPEN_PATHS_EVENT, { folders: [], files: [STANDALONE] });
		await flush(8);
		expect(workbench.editors.openFilePaths()).toEqual([STANDALONE]);
		expect(backend.callsTo('boot_stage').some((args) => args.stage === 'single file shown')).toBe(true);
	});

	it('takes a workspace file over an empty window — the workspace opens, never the JSON standalone', async () => {
		workbench.dispose();
		localStorage.clear();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(6);

		backend.emit(OPEN_PATHS_EVENT, { folders: [], files: ['C:\\team.ggs-workspace'] });
		await flush(12);
		expect(backend.callsTo('open_workspace')).toEqual([{ path: 'C:\\team.ggs-workspace' }]);
		expect(backend.callsTo('boot_stage').some((args) => args.stage === 'single file shown')).toBe(false);
		expect(workbench.editors.openFilePaths()).toEqual([]);
	});

	it('hands a workspace file to a new instance while a window is showing something', async () => {
		backend.emit(OPEN_PATHS_EVENT, { folders: [], files: ['C:\\team.ggs-workspace'] });
		await flush(8);
		expect(backend.callsTo('app_new_instance')).toEqual([{ folder: 'C:\\team.ggs-workspace' }]);
		expect(workbench.editors.openFilePaths()).toEqual([]);
	});
});

describe("the menus' folder opens", () => {
	it('a folder from Open Recent wins a new window once this one shows something', async () => {
		// The beforeEach boot opened REPO_A here: the current window keeps its session,
		// the sibling instance takes the folder — the drop's rule, from the menu.
		await workbench.openRecent(REPO_B);
		expect(backend.callsTo('app_new_instance')).toEqual([{ folder: REPO_B }]);
		expect(backend.callsTo('open_folder').some((args) => args.path === REPO_B)).toBe(false);
		expect(workbench.currentRepo).toBe(REPO_A);
	});

	it('a recent takes an empty window in place — the welcome screen fills it as before', async () => {
		workbench.dispose();
		localStorage.clear();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: null }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(6);
		await workbench.openRecent(REPO_B);
		expect(backend.callsTo('open_folder').filter((args) => args.path === REPO_B)).toEqual([{ path: REPO_B }]);
		expect(backend.callsTo('app_new_instance')).toEqual([]);
	});

	it('a workspace entry from the recents opens as a workspace, in a new window when occupied', async () => {
		await workbench.openRecent('C:\\team.ggs-workspace');
		expect(backend.callsTo('app_new_instance')).toEqual([{ folder: 'C:\\team.ggs-workspace' }]);
		expect(backend.callsTo('open_workspace')).toEqual([]);
	});

	it('a mirror viewer driving the window keeps the open in place', async () => {
		// The spawned window would show on the PC's screen alone; the phone drives the
		// in-window open and sees it in its copy.
		const prior = hook('mirror');
		provideHook('mirror', { install: () => () => undefined, viewersActive: async () => false, viewersNow: () => true });
		try {
			await workbench.openRecent(REPO_B);
			expect(backend.callsTo('app_new_instance')).toEqual([]);
			expect(backend.callsTo('open_folder').filter((args) => args.path === REPO_B)).toEqual([{ path: REPO_B }]);
		} finally {
			provideHook('mirror', prior as NonNullable<typeof prior>);
		}
	});
});

describe('Quick Open in a multi-root workspace', () => {
	it('delegates multi-root scoring to the Rust backend without pulling all files into JS heap', async () => {
		const allHits = [
			{ path: `${REPO_A}\\one\\one.txt`, label: 'one.txt', ranges: [] },
			{ path: `${REPO_A}\\two\\two.txt`, label: 'two.txt', ranges: [] }
		];
		backend.handlers.set('fuzzy_files', ({ query }) => {
			const q = String(query ?? '').toLowerCase();
			return q ? allHits.filter((hit) => hit.label.toLowerCase().includes(q)) : allHits;
		});
		backend.handlers.set('list_files', ({ repo }) => (String(repo).endsWith('two') ? ['two.txt'] : ['one.txt']));
		await workbench.openWorkspace('C:\\team.ggs-workspace');
		await flush(8);
		expect(workbench.currentRepo).toBe(`${REPO_A}\\one`);
		backend.calls.length = 0;

		void workbench.quickOpen('');
		await flush(8);
		const labels = texts('.quick-input .row .label');
		expect(labels).toContain('one.txt');
		expect(labels).toContain('two.txt');
		// The rows carry absolute paths, so the second root's file opens from its own root.
		const input = document.querySelector('.quick-input input') as HTMLInputElement;
		input.value = 'two';
		input.dispatchEvent(new Event('input', { bubbles: true }));
		await flush(8);
		click(Array.from(document.querySelectorAll('.quick-input .row')).find((row) => row.textContent!.includes('two.txt')));
		await flush(8);
		expect(workbench.editors.openFilePaths()).toEqual([`${REPO_A}\\two\\two.txt`]);
		expect(backend.callsTo('fuzzy_files').length).toBeGreaterThan(0);
		expect(backend.callsTo('list_files')).toEqual([]);
	});
});

describe('command-line launch actions', () => {
	/** The `read_file_raw` framing: 8-byte little-endian metadata length, the JSON metadata,
	 *  then the UTF-8 text (the raw channel's contract, editor.ts readFileRaw). */
	const framed = (text: string): Uint8Array => {
		const encode = new TextEncoder();
		const meta = encode.encode(JSON.stringify({ binary: false, size: text.length, encoding: 'utf8', eol: 'lf' }));
		const bytes = new Uint8Array(8 + meta.length + encode.encode(text).length);
		new DataView(bytes.buffer).setBigUint64(0, BigInt(meta.length), true);
		bytes.set(meta, 8);
		bytes.set(encode.encode(text), 8 + meta.length);
		return bytes;
	};

	/** Re-boot the workbench as a `ggs <subcommand> ...` launch would: the actions the backend
	 *  parsed answer `boot_context`'s actions, and the backend commands the comparison views read are
	 *  scripted (the raw text channel, the hex slabs, the folder comparison). */
	const bootWithActions = async (action: Record<string, unknown>): Promise<void> => {
		workbench.dispose();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [action], repo: null }));
		backend.handlers.set('read_file_raw', () => framed('the left text\n'));
		backend.handlers.set('read_file_chunk', () => ({ size: 2, base64: 'aGk=' }));
		backend.handlers.set('compare_dirs', () => []);
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
	};

	it('compare opens the two-file diff as the window\'s first tab, over no folder', async () => {
		await bootWithActions({ type: 'compareFiles', left: 'C:\l.txt', right: 'C:\r.txt' });
		expect(workbench.editors.activeInput).toMatchObject({ kind: 'diff', id: 'paths:C:\l.txt::C:\r.txt' });
		// The launch opened its comparison instead of a folder: the repo view never booted.
		expect(document.querySelector('.graph-host iframe')).toBeNull();
	});

	it('hex-compare opens the hex comparison tab', async () => {
		await bootWithActions({ type: 'hexCompare', left: 'C:\l.bin', right: 'C:\r.bin' });
		expect(workbench.editors.activeInput).toMatchObject({ kind: 'diff', id: 'paths:C:\l.bin::C:\r.bin' });
		expect(document.querySelector('.hex-view.hex-compare')).not.toBeNull();
	});

	it('hex opens the hex viewer tab', async () => {
		await bootWithActions({ type: 'hexView', path: 'C:\data.bin' });
		expect(workbench.editors.activeInput).toMatchObject({ kind: 'hex', path: 'C:\data.bin' });
	});

	it('folder-compare opens the Folder Compare tab', async () => {
		await bootWithActions({ type: 'folderCompare', left: 'C:\left', right: 'C:\right' });
		expect(workbench.editors.activeInput).toMatchObject({ kind: 'folders', id: 'C:\left::C:\right' });
	});

	it('a launch without actions boots the folder as before', async () => {
		workbench.dispose();
		backend.handlers.set('boot_context', () => ({ file: null, actions: [], repo: REPO_A }));
		workbench = new Workbench();
		await workbench.boot();
		await flush(10);
		// The shell boots to the welcome page now — the Git Graph view is the plugin's own
		// page, opened by its command, not part of the app's boot.
		expect(workbench.editors.activeInput?.kind ?? 'welcome').toBe('welcome');
	});
});

describe('extension view containers follow setContext', () => {
	it('a setContext that changes the visible views rebuilds the sidebar; one that does not leaves it be', async () => {
		// Claude Code's shape: the chat view is gated on a key only an old host sets, the
		// sessions list on a key its activation sets.
		applyContributions('acme.side', {
			commands: [{ command: 'acme-vscode.open', title: 'Open' }],
			viewsContainers: { activitybar: [{ id: 'acme-chat', title: 'Acme Chat' }, { id: 'acme-list', title: 'Acme List' }] },
			views: {
				'acme-chat': [{ id: 'acmeChat', name: 'Chat', when: 'side:oldHost' }],
				'acme-list': [{ id: 'acmeList', name: 'List', when: 'acme-vscode.listEnabled' }]
			}
		}, {}, () => undefined, () => true);
		const entries = () => [...document.querySelectorAll<HTMLElement>('#activitybar .activity-item')].map((item) => item.getAttribute('aria-label') ?? '').filter((label) => label.startsWith('Acme'));
		workbench.extensionHost.onViewsChanged!();
		expect(entries()).toEqual([]);

		await workbench.extensionHost.executeCommand('setContext', ['acme-vscode.listEnabled', true]);
		expect(entries()).toEqual(['Acme List']);
		const listItem = document.querySelector<HTMLElement>('#activitybar .activity-item[aria-label="Acme List"]');

		// A key no view reads changes nothing: the live sections are not remounted.
		await workbench.extensionHost.executeCommand('setContext', ['acme-vscode.busy', true]);
		expect(document.querySelector('#activitybar .activity-item[aria-label="Acme List"]')).toBe(listItem);
		removeContributions('acme.side');
		workbench.extensionHost.onViewsChanged!();
	});

	it('each extension views container carries VS Code\'s <id>.focus command — the chat reveals its sidebar with it', async () => {
		applyContributions('acme.side', {
			viewsContainers: { activitybar: [{ id: 'acme-chat', title: 'Acme Chat' }] },
			views: { 'acme-chat': [{ id: 'acmeChat', name: 'Chat', type: 'webview' }] }
		}, {}, () => undefined, () => true);
		workbench.extensionHost.onViewsChanged!();
		expect(commands.get('acme-chat.focus')).toBeDefined();
		expect(commands.isEnabled('acme-chat.focus')).toBe(true);
		await commands.execute('acme-chat.focus');
		expect(document.querySelector<HTMLElement>('#activitybar .activity-item[aria-label="Acme Chat"]')!.classList.contains('active')).toBe(true);
		// The container gone (the extension uninstalled): its focus command stands down
		// instead of dragging the sidebar to a view that no longer exists.
		removeContributions('acme.side');
		workbench.extensionHost.onViewsChanged!();
		expect(commands.isEnabled('acme-chat.focus')).toBe(false);
	});

	it('each extension view carries its own <view-id>.focus command, titled by the view — kimi-code calls kimi.webview.focus', async () => {
		applyContributions('acme.side', {
			viewsContainers: { activitybar: [{ id: 'acme-chat', title: 'Acme Chat' }] },
			views: { 'acme-chat': [{ id: 'acmeChat', name: 'Chat', type: 'webview' }, { id: 'acmeHistory', name: 'History' }] }
		}, {}, () => undefined, () => true);
		workbench.extensionHost.onViewsChanged!();
		expect(commands.isEnabled('acmeChat.focus')).toBe(true);
		// One palette row per view, each with its own name — not N copies of the container's.
		expect(commands.get('acmeChat.focus')!.title).toContain('Chat');
		expect(commands.get('acmeHistory.focus')!.title).toContain('History');
		expect(commands.get('acmeHistory.focus')!.title).not.toContain('Acme Chat');
		await commands.execute('acmeHistory.focus');
		expect(document.querySelector<HTMLElement>('#activitybar .activity-item[aria-label="Acme Chat"]')!.classList.contains('active')).toBe(true);
		removeContributions('acme.side');
		workbench.extensionHost.onViewsChanged!();
		expect(commands.isEnabled('acmeChat.focus')).toBe(false);
	});

	it('renders SVG activity-bar icons as currentColor masks, keeps active extension views across rebuilds, and mounts view/title actions on webview views', async () => {
		const ran: string[] = [];
		backend.handlers.set('ext_read_file_base64', ({ path }) => {
			if (String(path).endsWith('.svg')) return btoa('<svg xmlns="http://www.w3.org/2000/svg"><rect stroke="currentColor"/></svg>');
			return btoa('pngbytes');
		});
		applyContributions('moonshot-ai.kimi-code', {
			commands: [
				{ command: 'kimi.openInTab', title: 'Kimi Code: Open in New Tab', icon: '$(link-external)' },
				{ command: 'kimi.newConversation', title: 'Kimi Code: New Conversation', icon: '$(add)' }
			],
			viewsContainers: { activitybar: [{ id: 'kimi-sidebar', title: 'Kimi Code', icon: 'resources/kimi-icon.svg' }] },
			views: { 'kimi-sidebar': [{ id: 'kimi.webview', name: 'Kimi Code', type: 'webview' }] },
			menus: {
				'view/title': [
					{ command: 'kimi.openInTab', when: 'view == kimi.webview', group: 'navigation' },
					{ command: 'kimi.newConversation', when: 'view == kimi.webview', group: 'navigation' }
				]
			}
		}, {}, (cmd) => { ran.push(cmd); }, () => true);
		workbench.extensionHost.onViewsChanged!();
		await flush(6);

		const kimiItem = document.querySelector<HTMLElement>('#activitybar .activity-item[aria-label="Kimi Code"]')!;
		expect(kimiItem).not.toBeNull();
		expect(kimiItem.dataset.iconMask).toBe('1');
		expect(kimiItem.querySelector('.activity-icon-mask')).not.toBeNull();
		expect(kimiItem.querySelector('img')).toBeNull();

		// Opening the Kimi sidebar view and rebuilding extension views keeps Kimi active.
		await commands.execute('kimi.webview.focus');
		expect(kimiItem.classList.contains('active')).toBe(true);
		workbench.extensionHost.onViewsChanged!();
		await flush(6);
		const rebuiltItem = document.querySelector<HTMLElement>('#activitybar .activity-item[aria-label="Kimi Code"]')!;
		expect(rebuiltItem.classList.contains('active')).toBe(true);

		// Webview view header carries the declared `view/title` navigation actions.
		const openInTabBtn = document.querySelector<HTMLButtonElement>('#sidebar .ext-webview-view-section .ext-tree-title-actions button[aria-label="Kimi Code: Open in New Tab"]');
		expect(openInTabBtn).not.toBeNull();
		click(openInTabBtn!);
		await flush(4);
		expect(ran).toEqual(['kimi.openInTab']);

		removeContributions('moonshot-ai.kimi-code');
		workbench.extensionHost.onViewsChanged!();
	});

	it('extModuleLoader shields browser DOM globals (Window.document) and binds CJS this to module.exports', () => {
		const { runEntry } = createNodeRequire({
			files: {
				'extension.js': [
					'exports.thisIsExports = (this === module.exports);',
					'exports.windowType = typeof window;',
					'exports.documentType = typeof document;',
					'exports.selfType = typeof self;',
					'exports.globalDocType = typeof global.document;',
					'exports.globalThisDocType = typeof globalThis.document;',
					'exports.derivedDoc = Object.create(globalThis).document;',
					'exports.timerWorks = typeof globalThis.setTimeout === "function";'
				].join('\n')
			},
			truncated: false,
			extensionPath: '/ext/google.google-antigravity',
			vscode: {},
			builtin: () => undefined
		});
		const mod = runEntry('./extension.js') as { exports: Record<string, unknown> };
		expect(mod.exports).toEqual({
			thisIsExports: true,
			windowType: 'undefined',
			documentType: 'undefined',
			selfType: 'undefined',
			globalDocType: 'undefined',
			globalThisDocType: 'undefined',
			derivedDoc: undefined,
			timerWorks: true
		});
	});

	it('retries webviewView.resolve once webviewView.register arrives after the view was already shown', async () => {
		const host = new ExtensionHost();
		const resolves: string[] = [];
		let registered = false;
		const handle = {
			frame: document.body.appendChild(document.createElement('iframe')),
			commandIds: new Set<string>(),
			pendingCalls: new Set<(error: Error) => void>(),
			send: (message: unknown) => {
				const data = message as { type?: string; id?: number; method?: string; args?: unknown[] };
				if (data?.type !== '__studioExtCall') return;
				if (data.method === 'webviewView.resolve') {
					resolves.push(String(data.args?.[0] ?? ''));
					window.dispatchEvent(new MessageEvent('message', {
						data: { type: '__studioExtCallResult', id: data.id, ok: true, result: registered }
					}));
				}
			}
		};
		host['frames'].set('moonshot-ai.kimi-code', handle);
		applyContributions('moonshot-ai.kimi-code', {
			viewsContainers: { activitybar: [{ id: 'kimi-sidebar', title: 'Kimi Code' }] },
			views: { 'kimi-sidebar': [{ id: 'kimi.webview', name: 'Kimi Code', type: 'webview' }] }
		}, {}, () => undefined, () => true);
		try {
			// User opens the sidebar view before the extension finishes registering its provider.
			host.noteViewVisible('kimi.webview', true);
			await flush(6);
			expect(resolves).toEqual(['kimi.webview']);
			expect(host['resolvedWebviewViews'].has('kimi.webview')).toBe(false);

			// Extension finishes activating and registers the provider: host retries resolve automatically.
			registered = true;
			await host['serve']('webviewView.register', ['kimi.webview'], 'moonshot-ai.kimi-code', handle as never);
			await new Promise((resolve) => setTimeout(resolve, 20));
			expect(resolves).toEqual(['kimi.webview', 'kimi.webview']);
			expect(host['resolvedWebviewViews'].has('kimi.webview')).toBe(true);
		} finally {
			removeContributions('moonshot-ai.kimi-code');
			handle.frame.remove();
		}
	});

	it('asWebviewUri handles exact extensionUri root and localizeAssetRoots keeps trailing slash', () => {
		const api = createVscodeApi(
			{ extensionId: 'moonshot-ai.kimi-code', extensionPath: '/ext/moonshot-ai.kimi-code-0.9.0', workspaceFolders: [], settings: {}, language: 'en', webviewResourceBase: 'ggs://localhost/moonshot-ai.kimi-code-0.9.0/' },
			{ request: async () => undefined, registerCommandHandler: () => undefined }
		);
		const panel = api.window.createWebviewPanel('kimi.chat', 'Kimi', undefined);
		expect(panel.webview.asWebviewUri(Uri.file('/ext/moonshot-ai.kimi-code-0.9.0')).toString())
			.toBe('ggs://localhost/moonshot-ai.kimi-code-0.9.0');
		expect(panel.webview.asWebviewUri(Uri.file('/ext/moonshot-ai.kimi-code-0.9.0/dist/webview.js')).toString())
			.toBe('ggs://localhost/moonshot-ai.kimi-code-0.9.0/dist/webview.js');

		const prev = hook('assetUrl');
		provideHook('assetUrl', () => 'ggs://localhost');
		try {
			const out = localizeAssetRoots('<script src="ggs://localhost/moonshot-ai.kimi-code-0.9.0/dist/webview.js"></script>');
			expect(out).toBe('<script src="ggs://localhost/moonshot-ai.kimi-code-0.9.0/dist/webview.js"></script>');
		} finally {
			provideHook('assetUrl', prev);
		}
	});
});

describe('a webview view: its title submenu, and "Open in New Tab"', () => {
	const EXT = 'acme.agent';
	const VIEW = 'acme.panel';
	const TAB = `webview-view:${EXT}:${VIEW}`;
	const HTML = '<html><body>agent</body></html>';
	const ran: string[] = [];
	/** Everything the host sent the extension's frame: calls by method and args, events by name. */
	const sent: { method?: string; args?: unknown[]; event?: string }[] = [];
	let handleFrame: HTMLIFrameElement | null = null;

	/** Google Antigravity 1.13.0's own shape under a neutral id: a New Conversation button,
	 *  and a declared "More Actions..." submenu placed beside it in the title's navigation
	 *  group, its items in groups. */
	const manifest = () => ({
		commands: [
			{ command: 'acme.startNewConversation', title: 'New Conversation', icon: '$(add)' },
			{ command: 'acme.openSettings', title: 'Open Settings' },
			{ command: 'acme.signOut', title: 'Sign Out' }
		],
		submenus: [{ id: 'acme.panelMoreSubmenu', label: 'More Actions...', icon: '$(ellipsis)' }],
		viewsContainers: { activitybar: [{ id: 'acme-sidebar', title: 'Agent' }] },
		views: { 'acme-sidebar': [{ id: VIEW, name: 'Agent', type: 'webview' }] },
		menus: {
			'view/title': [
				{ command: 'acme.startNewConversation', group: 'navigation@1', when: `view == ${VIEW}` },
				{ submenu: 'acme.panelMoreSubmenu', group: 'navigation@9', when: `view == ${VIEW}` }
			],
			'acme.panelMoreSubmenu': [
				{ command: 'acme.openSettings', group: '1_settings@1' },
				{ command: 'acme.signOut', group: '3_account@1' }
			]
		}
	});

	/** The extension's frame handle: every call is answered at once, and every message the
	 *  host sends it is recorded — the view's resolves and visibility notes are read off it. */
	const installFrame = (extId: string): void => {
		const frame = document.body.appendChild(document.createElement('iframe'));
		handleFrame = frame;
		workbench.extensionHost['frames'].set(extId, {
			frame,
			commandIds: new Set<string>(),
			pendingCalls: new Set(),
			send: (message: unknown) => {
				const data = message as { type?: string; id?: number; method?: string; args?: unknown[]; event?: string; viewId?: string; visible?: boolean };
				if (data.type === '__studioExtCall') {
					sent.push({ method: data.method, args: data.args });
					window.dispatchEvent(new MessageEvent('message', { data: { type: '__studioExtCallResult', id: data.id, ok: true, result: true } }));
				} else if (data.type === '__studioExtEvent') sent.push({ event: data.event, args: [data.viewId, data.visible] });
			}
		} as never);
	};

	const header = (): HTMLElement => document.querySelector('#sidebar .ext-webview-view-section .sidebar-title')!;
	const buttons = (): HTMLButtonElement[] => Array.from(header().querySelectorAll<HTMLButtonElement>('.ext-tree-title-actions button'));
	const glyphs = (): (string | undefined)[] => buttons().map((button) => /codicon-(\S+)/.exec(button.querySelector('.codicon')?.className ?? '')?.[1]);
	const labels = (): (string | null)[] => buttons().map((button) => button.getAttribute('aria-label'));
	const calls = (method: string): unknown[][] => sent.filter((message) => message.method === method).map((message) => message.args);
	const resolves = (): number => calls('webviewView.resolve').length;
	const tabOpen = (id: string): boolean => workbench.editors.groups().some((group) => group.hasEditor(id));

	beforeEach(async () => {
		ran.length = 0;
		sent.length = 0;
		applyContributions(EXT, manifest(), {}, (command) => { ran.push(command); }, () => true);
		installFrame(EXT);
		workbench.extensionHost.onViewsChanged!();
		await flush(6);
		// The user opens the extension's side bar view.
		await commands.execute(`${VIEW}.focus`);
		await until(() => resolves() === 1);
	});

	afterEach(async () => {
		closeContextMenu();
		removeContributions(EXT);
		removeContributions('moonshot-ai.kimi-code');
		workbench.extensionHost.onViewsChanged!();
		await flush(4);
		workbench.extensionHost['frames'].delete(EXT);
		workbench.extensionHost['frames'].delete('moonshot-ai.kimi-code');
		handleFrame?.remove();
		handleFrame = null;
	});

	it('mounts a view/title submenu as its own button — the "More Actions..." beside New Conversation — and adds Open in New Tab', () => {
		expect(header().querySelector('.label')!.textContent).toBe('Agent');
		// The `{ submenu }` placement used to name no command and was skipped as undeclared:
		// the "…" button was missing beside the two the commands made.
		expect(glyphs()).toEqual(['add', 'ellipsis', 'link-external']);
		expect(labels()).toEqual(['New Conversation', 'More Actions...', 'Open in New Tab']);
		// The host's button is a command too — the palette's way in.
		expect(commands.get(`${VIEW}.openInNewTab`)!.title).toBe('Open Agent in New Tab');
		expect(commands.isEnabled(`${VIEW}.openInNewTab`)).toBe(true);

		click(buttons()[1]!);
		expect(menuLabels()).toEqual(['Open Settings', 'Sign Out']);
		// Its groups are separated, as VS Code separates them.
		expect(document.querySelectorAll('.context-menu .separator')).toHaveLength(1);
		click(menuItem('Open Settings'));
		expect(ran).toEqual(['acme.openSettings']);
		expect(document.querySelector('.context-menu')).toBeNull();
	});

	it('Open in New Tab moves the view\'s page into an editor tab — one page, never a second — and closing the tab moves it back', async () => {
		const home = workbench.extWebviewViewHomes.get(VIEW)!;
		const sectionFrame = home.pane.querySelector('iframe');
		expect(sectionFrame).not.toBeNull();
		// What the host built around the page rides the pane — the provider bridge's usage
		// strip is one such element — and must stay with the page wherever it goes.
		const strip = document.createElement('div');
		strip.className = 'provider-usage-strip';
		home.pane.prepend(strip);
		// Shown in its section: resolved once, and told it is visible.
		expect(calls('webviewView.setVisible')).toEqual([[VIEW, true]]);

		click(buttons()[2]!);
		await until(() => resolves() === 2);
		// The tab hosts the page: the extension's pushes land on ITS frame now.
		expect(workbench.extWebviewViewTabs.get(VIEW)).toBe(TAB);
		expect(workbench.editors.activeGroup.activeEditor?.id).toBe(TAB);
		expect(workbench.editors.activeGroup.activeEditor?.label).toBe('Agent');
		const record = workbench.extensionHost.webviewViews.get(VIEW)!;
		expect(record.frame).not.toBe(sectionFrame);
		expect(record.frame!.closest('.ext-overlay-host')).not.toBeNull();
		// The view's PANE moved with the page, empty at the moment of the move (the old frame
		// was released first), and with it everything the host built around the page.
		expect(home.pane.contains(record.frame!)).toBe(true);
		expect(home.pane.contains(sectionFrame!)).toBe(false);
		expect(home.pane.closest('.ext-overlay-host')).not.toBeNull();
		expect(home.section.contains(home.pane)).toBe(false);
		expect(home.pane.classList.contains('ext-webview-view-pane-in-tab')).toBe(true);
		expect(home.pane.firstElementChild).toBe(strip);
		expect(workbench.editors.openExtPageIds()).toEqual([]);
		// The section says where the page went, and its button is the way back.
		expect(home.section.querySelector('.ext-webview-view-moved')!.textContent).toBe('Agent is open in an editor tab.');
		expect(labels()[2]).toBe('Move to Side Bar');
		expect(buttons()[2]!.getAttribute('aria-pressed')).toBe('true');
		expect(glyphs()[2]).toBe('layout-sidebar-left');
		expect(commands.isEnabled(`${VIEW}.openInNewTab`)).toBe(false);
		// The page was re-made for the tab: the view is visible again, its provider resolved afresh.
		expect(calls('webviewView.setVisible')).toEqual([[VIEW, true], [VIEW, false], [VIEW, true]]);

		// What the extension sets now reaches the tab: its html, and a runtime title the tab label wears.
		await workbench.extensionHost['serve']('webviewView.setHtml', [VIEW, HTML], EXT, {} as never);
		await workbench.extensionHost['serve']('webviewView.setTitle', [VIEW, 'Agent · Reviewing'], EXT, {} as never);
		expect(workbench.editors.activeGroup.activeEditor?.label).toBe('Agent · Reviewing');
		await until(() => workbench.extensionHost.webviewViews.get(VIEW)!.painted === HTML);

		// Another tab in front: the view is no longer showing and the extension is told so; back in front: visible again.
		await workbench.editors.openFile('C:\\repo-a\\a.txt');
		await flush(4);
		expect(workbench.editors.isTabShowing(TAB)).toBe(false);
		expect(calls('webviewView.setVisible').at(-1)).toEqual([VIEW, false]);
		workbench.editors.revealById(TAB);
		await flush(4);
		expect(calls('webviewView.setVisible').at(-1)).toEqual([VIEW, true]);

		// The way back: the button closes the tab, and the page returns to its section.
		const tabFrame = record.frame;
		click(buttons()[2]!);
		await until(() => resolves() === 3);
		expect(tabOpen(TAB)).toBe(false);
		expect(workbench.extWebviewViewTabs.has(VIEW)).toBe(false);
		expect(home.section.querySelector('.ext-webview-view-moved')).toBeNull();
		const returned = workbench.extensionHost.webviewViews.get(VIEW)!.frame!;
		// The pane came home with its page — the same pane, back in its section, chrome and all.
		expect(home.section.contains(home.pane)).toBe(true);
		expect(home.pane.classList.contains('ext-webview-view-pane-in-tab')).toBe(false);
		expect(home.pane.firstElementChild).toBe(strip);
		expect(home.pane.contains(returned)).toBe(true);
		expect(returned).not.toBe(tabFrame);
		expect(sectionFrame!.isConnected).toBe(false);
		expect(tabFrame!.isConnected).toBe(false);
		expect(labels()[2]).toBe('Open in New Tab');
		expect(buttons()[2]!.getAttribute('aria-pressed')).toBe('false');
		expect(commands.isEnabled(`${VIEW}.openInNewTab`)).toBe(true);
		// The html the view had in its tab is the page that came home.
		expect(workbench.extensionHost.webviewViews.get(VIEW)!.painted).toBe(HTML);
		expect(header().querySelector('.label')!.textContent).toBe('Agent · Reviewing');
		// A tab closed from its own × returns the page the same way.
		workbench.openWebviewViewInTab(VIEW);
		expect(workbench.extWebviewViewTabs.get(VIEW)).toBe(TAB);
		workbench.editors.closeById(TAB);
		expect(workbench.extWebviewViewTabs.has(VIEW)).toBe(false);
		expect(home.pane.querySelector('iframe')).not.toBeNull();
	});

	it('keeps the tab — and the pane in it — across a section rebuild, closes the tab when the view leaves the manifests, and leaves an extension\'s own tab opener alone', async () => {
		workbench.openWebviewViewInTab(VIEW);
		await flush(6);
		const pane = workbench.extWebviewViewHomes.get(VIEW)!.pane;
		// A rebuild (any extension installed or uninstalled) moves nothing: the tab stays, the
		// rebuilt section takes the same pane back as its own, and says the page is in the tab.
		workbench.extensionHost.onViewsChanged!();
		await flush(6);
		expect(tabOpen(TAB)).toBe(true);
		expect(workbench.extWebviewViewTabs.get(VIEW)).toBe(TAB);
		expect(workbench.extWebviewViewHomes.get(VIEW)!.pane).toBe(pane);
		expect(workbench.extWebviewViewHomes.get(VIEW)!.section.contains(pane)).toBe(false);
		expect(pane.closest('.ext-overlay-host')).not.toBeNull();
		expect(document.querySelector('#sidebar .ext-webview-view-section .ext-webview-view-moved')).not.toBeNull();
		expect(document.querySelector('#sidebar .ext-webview-view-section .ext-webview-view-pane')).toBeNull();
		expect(labels()[2]).toBe('Move to Side Bar');
		// The way back still works after the rebuild: the tab closes into the rebuilt section.
		workbench.editors.closeById(TAB);
		expect(workbench.extWebviewViewHomes.get(VIEW)!.section.contains(pane)).toBe(true);
		expect(pane.querySelector('iframe')).not.toBeNull();

		// The view is gone from the manifests: its tab goes with it, and the view is nobody's.
		workbench.openWebviewViewInTab(VIEW);
		expect(tabOpen(TAB)).toBe(true);
		removeContributions(EXT);
		workbench.extensionHost.onViewsChanged!();
		await flush(6);
		expect(tabOpen(TAB)).toBe(false);
		expect(workbench.extWebviewViewTabs.size).toBe(0);
		expect(document.querySelector('.ext-webview-view-section')).toBeNull();

		// Kimi Code contributes its own tab opener to the title: the host adds no second button.
		applyContributions('moonshot-ai.kimi-code', {
			commands: [{ command: 'kimi.openInTab', title: 'Kimi Code: Open in New Tab', icon: '$(link-external)' }],
			viewsContainers: { activitybar: [{ id: 'kimi-sidebar', title: 'Kimi Code' }] },
			views: { 'kimi-sidebar': [{ id: 'kimi.webview', name: 'Kimi Code', type: 'webview' }] },
			menus: { 'view/title': [{ command: 'kimi.openInTab', group: 'navigation', when: 'view == kimi.webview' }] }
		}, {}, () => undefined, () => true);
		workbench.extensionHost.onViewsChanged!();
		await flush(6);
		expect(header().querySelectorAll('.codicon-link-external')).toHaveLength(1);
		expect(labels()).toEqual(['Kimi Code: Open in New Tab']);
		expect(commands.get('kimi.webview.openInNewTab')).toBeUndefined();
	});
});
