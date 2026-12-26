// Remote Access, the responsive shell (module 19, docs/ggs-remote-plan.md §11, §17.3): form
// factor detection, context menus as the phone's action sheet, the phone's page model with
// its app bar, bottom navigation, drawer, open editors sheet and editing row, long-press as
// contextmenu, the terminal key row, the page stack and the edit lock.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installRemoteSessionHooks } from '../src/remote/desktopHooks';
import * as deviceClassModule from '../src/remote/app/deviceClass';
import { formFactorFor, initResponsive, formFactor, setDeviceOverride } from '../src/remote/responsive';

// The remote session's hooks, as boot.ts installs them: the editor suite's phone surfaces
// (the edit lock, the page-stack navigation) read them through platform/hooks lookups.
installRemoteSessionHooks();
import { installActionSheet, closeActionSheet, showActionSheet } from '../src/remote/actionSheet';
import { createBottomTabs } from '../src/remote/bottomTabs';
import { createNavRail } from '../src/remote/navRail';
import { collectLayoutParts } from '../src/remote/app/layouts/parts';
import { createAppBar, pageHeading, relativeFolder } from '../src/remote/appBar';
import { createEditorEmptyState, editorActionEntries, openEditorsSheet } from '../src/remote/editorSwitcher';
import { ACCESSORY_KEYS, createEditorAccessory } from '../src/remote/editorAccessory';
import { closeDrawer, drawerOpen, openDrawer } from '../src/remote/navDrawer';
import { leavingPage, pushBack, installStayGuard, uninstallStayGuard } from '../src/remote/backStack';
import { installSwipeNav } from '../src/remote/swipeNav';
import { goWindowsPicker } from '../src/remote/windowSwitcher';
import { setRemoteEnv } from '../src/remote/session';
import { currentPage, editorPlaceholderShown, resetWorkbenchWatch } from '../src/remote/pages';
import { installPageBack, pageBackAvailable, resetPageBack } from '../src/remote/pageBack';
import { installQuickInputBack, resetQuickInputBack } from '../src/remote/quickInputBack';
import { applyInteractiveWidget, editableFocused, keyboardOpen } from '../src/remote/responsive';
import { applyContributions, applyExtensionSettings, removeContributions } from '../src/features/extensions';
import { installLongPress, LONG_PRESS_MS } from '../src/remote/gestures';
import { createTerminalKeys } from '../src/remote/terminalKeys';
import { TERMINAL_SEND_EVENT } from '../src/features/terminal';
import { Panel } from '../src/workbench/panel';
import { showContextMenu, showMenuBelow, setMenuPresenter, dismissQuickInput, quickInput, type MenuEntry, type MenuItem } from '../src/platform/ui';
import { commands } from '../src/platform/commands';
import { EditorGroup } from '../src/features/editor';
import { closeSettingsPage, installPhoneSettingsEntry, openSettingsPage, settingsPageOpen } from '../src/remote/settingsPage';
import { openSettingsPanel } from '../src/workbench/settingsPanel';
import { DEFAULT_SETTINGS, settings } from '../src/platform/settings';
import { extSettings } from '../src/platform/state';
import { setLocale, t, trText } from '../src/platform/i18n';
import { backend } from './tauriMock';
import { click, flush, type, workbenchShell, DefaultingHandlers } from './helpers';
import { bootWorkbench, currentWorkbench } from '../src/workbench';

function setWidth(width: number, height = 800): void {
	Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
	Object.defineProperty(window, 'innerHeight', { configurable: true, value: height });
	// The classifier reads the LAYOUT viewport (§4.1), which jsdom reports as 0 — stub it
	// the way the plan's own test direction spells (§14.1).
	Object.defineProperty(document.documentElement, 'clientWidth', { configurable: true, value: width });
	Object.defineProperty(document.documentElement, 'clientHeight', { configurable: true, value: height });
	window.dispatchEvent(new Event('resize'));
}

/** The classifier settles 150 ms after the last resize (§4.2's debounce). */
async function settle(): Promise<void> {
	await new Promise((resolve) => setTimeout(resolve, 170));
}

function setCoarse(coarse: boolean): void {
	vi.stubGlobal('matchMedia', (query: string) => ({ matches: coarse && query.includes('coarse'), addEventListener: () => undefined, removeEventListener: () => undefined }));
}

afterEach(() => {
	setMenuPresenter(null);
	closeActionSheet();
	document.body.replaceChildren();
	vi.unstubAllGlobals();
});

describe('form factors', () => {
	it('follow the width breakpoints', () => {
		expect(formFactorFor(390)).toBe('phone');
		expect(formFactorFor(820)).toBe('tablet');
		expect(formFactorFor(1440)).toBe('desktop');
	});

	it('are written onto <html> and follow resizes', async () => {
		setCoarse(true);
		setWidth(390);
		const stop = initResponsive();
		expect(document.documentElement.dataset.formFactor).toBe('phone');
		expect(document.documentElement.dataset.device).toBe('phone-portrait');
		expect(document.documentElement.dataset.pointer).toBe('coarse');
		expect(document.documentElement.classList.contains('remote-shell')).toBe(true);
		// A touch device grown to 1300×800 is a TABLET landscape, not a desktop (§4.1's
		// own matrix: iPad Pro 13 landscape) — the desktop form needs the fine pointer.
		setWidth(1300);
		await settle();
		expect(document.documentElement.dataset.formFactor).toBe('tablet');
		expect(document.documentElement.dataset.device).toBe('tablet-landscape');
		// The precise pointer at the same size is the desktop browser.
		setCoarse(false);
		setWidth(1300);
		await settle();
		expect(document.documentElement.dataset.formFactor).toBe('desktop');
		expect(formFactor()).toBe('desktop');
		stop();
	});
});

// The manual override (§4.2's device-level setting "Layout"): the entry Settings and the
// palette pick —
// forced at once (never the resize debounce), aspect-aware, persisted, and worn from the
// first frame of the next load.
describe('the layout override', () => {
	afterEach(() => {
		localStorage.removeItem('ggsr.deviceOverride');
	});

	it('forces the class at once, survives a resize, and Auto returns to the algorithm', async () => {
		setCoarse(false);
		setWidth(1440);
		const stop = initResponsive();
		await settle();
		expect(document.documentElement.dataset.device).toBe('desktop');
		// Tablet mode on a desktop-sized viewport: the override is aspect-aware only.
		setDeviceOverride('tablet');
		expect(document.documentElement.dataset.deviceOverride).toBe('tablet');
		expect(document.documentElement.dataset.device).toBe('tablet-landscape');
		expect(document.documentElement.dataset.formFactor).toBe('tablet');
		expect(localStorage.getItem('ggsr.deviceOverride')).toBe('tablet');
		// A phone-width resize keeps honouring the override — portrait by the aspect.
		setWidth(390);
		await settle();
		expect(document.documentElement.dataset.device).toBe('tablet-portrait');
		// Auto: the algorithm's own answer for the same viewport returns.
		setDeviceOverride(null);
		expect(document.documentElement.dataset.deviceOverride).toBeUndefined();
		expect(document.documentElement.dataset.device).toBe('phone-portrait');
		expect(localStorage.getItem('ggsr.deviceOverride')).toBeNull();
		stop();
	});

	it('a persisted override is worn from the first frame', () => {
		localStorage.setItem('ggsr.deviceOverride', 'phone');
		setCoarse(false);
		setWidth(1440);
		const stop = initResponsive();
		// The first settle honours the override — no desktop flash first.
		expect(document.documentElement.dataset.deviceOverride).toBe('phone');
		expect(document.documentElement.dataset.device).toBe('phone-landscape');
		expect(document.documentElement.hasAttribute('data-page-stack')).toBe(true);
		stop();
	});
});

describe('action sheet', () => {
	it('replaces context menus on a touch phone only', async () => {
		document.body.innerHTML = '<div id="overlays"></div>';
		setCoarse(true);
		setWidth(390);
		const stop = initResponsive();
		installActionSheet();
		const run = vi.fn();
		showContextMenu(10, 10, [{ label: 'Rename', run }, 'separator', { label: 'Delete', disabled: true }]);
		const sheet = document.querySelector('.ggs-action-sheet')!;
		expect(sheet).not.toBeNull();
		expect(document.querySelector('.context-menu')).toBeNull();
		const rows = [...sheet.querySelectorAll<HTMLButtonElement>('.row')];
		expect(rows.map((r) => r.textContent)).toEqual(['Rename', 'Delete', 'Cancel']);
		expect(rows[1].disabled).toBe(true);
		rows[0].click();
		expect(run).toHaveBeenCalled();
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();

		setWidth(1300);
		await settle();
		showContextMenu(10, 10, [{ label: 'Rename', run }]);
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();
		expect(document.querySelector('.context-menu')).not.toBeNull();
		stop();
	});

	it('carries the "..." anchor menus onto the sheet too — no floating cascade on a touch phone', async () => {
		document.body.innerHTML = '<div id="overlays"></div><button id="more">…</button>';
		setCoarse(true);
		setWidth(390);
		const stop = initResponsive();
		installActionSheet();
		const ran = vi.fn();
		showMenuBelow(document.getElementById('more')!, [
			{ label: 'Commit', run: ran },
			{ label: 'Branches', submenu: [{ label: 'main', run: ran }] }
		]);
		// The sheet replaced the dropped panel — and its submenu drills in with a back step,
		// it never opens beside anything.
		const sheet = document.querySelector('.ggs-action-sheet')!;
		expect(sheet).not.toBeNull();
		expect(document.querySelector('.context-menu')).toBeNull();
		const rows = [...sheet.querySelectorAll<HTMLButtonElement>('.row')];
		expect(rows.map((row) => row.textContent)).toEqual(['Commit', 'Branches', 'Cancel']);
		rows[1]!.click();
		const inner = document.querySelector('.ggs-action-sheet')!;
		expect([...inner.querySelectorAll<HTMLButtonElement>('.row')].map((row) => row.textContent)).toEqual(['main', 'Cancel']);
		(inner.querySelector('.row') as HTMLButtonElement).click();
		expect(ran).toHaveBeenCalledTimes(1);
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();

		// Off the phone the anchor menu drops as the floating panel it always was.
		setWidth(1300);
		await settle();
		showMenuBelow(document.getElementById('more')!, [{ label: 'Commit', run: ran }]);
		expect(document.querySelector('.context-menu')).not.toBeNull();
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();
		stop();
	});
});

// The phone's page model (pages.ts) over a stand-in workbench: the side bar, the panel, the
// activity bar the navigation mirrors and one editor group, with the workbench's own view
// commands mirrored onto that DOM — the shell reaches the workbench only through the command
// registry, so the stand-ins prove the end states.
function phoneWorkbench(): { ran: string[]; sidebar: HTMLElement; panel: HTMLElement; group: HTMLElement } {
	document.documentElement.setAttribute('data-remote-shell', '');
	document.documentElement.dataset['formFactor'] = 'phone';
	// The page-stack marker (§5.1–§5.3): what the shell's navigation and edit-lock gates read.
	document.documentElement.setAttribute('data-page-stack', '');
	document.title = 'ws - Git Graph Studio';
	document.body.innerHTML = [
		'<div id="titlebar"></div>',
		'<div id="activitybar"><div class="activity-item active" data-view="explorer"></div><div class="activity-item" data-view="search"></div>',
		'<div class="activity-item" data-view="scm"><span class="badge">3</span></div><div class="activity-spacer"></div></div>',
		'<div id="sidebar"></div>',
		'<div id="editorPart"><div id="editorGroup"><div class="editor-group-box focused"><div class="tabs-container"></div></div></div><div id="panel" hidden></div></div>',
		'<div id="statusbar"><div class="status-item" data-item="branch">main</div></div>'
	].join('');
	const ran: string[] = [];
	const sidebar = document.getElementById('sidebar')!;
	const panel = document.getElementById('panel')!;
	const show = (view: string) => {
		sidebar.hidden = false;
		for (const item of document.querySelectorAll<HTMLElement>('#activitybar .activity-item')) item.classList.toggle('active', item.dataset.view === view);
	};
	const stub = (id: string, run: () => void) => commands.register({ id, title: id, run: () => { ran.push(id); run(); } });
	stub('workbench.showExplorer', () => show('explorer'));
	stub('workbench.showSearch', () => show('search'));
	stub('workbench.showScm', () => show('scm'));
	stub('workbench.toggleSidebar', () => { sidebar.hidden = !sidebar.hidden; });
	stub('workbench.togglePanel', () => { panel.hidden = !panel.hidden; });
	stub('terminal.toggle', () => { sidebar.hidden = true; panel.hidden = false; });
	return { ran, sidebar, panel, group: document.querySelector<HTMLElement>('.editor-group-box .tabs-container')! };
}

/** One tab in the stand-in strip, shaped as editor.ts renders it. */
function addTab(strip: HTMLElement, label: string, options: { path?: string; active?: boolean; dirty?: boolean; ext?: string } = {}): HTMLElement {
	const tab = document.createElement('div');
	tab.className = 'tab' + (options.active ? ' active' : '') + (options.dirty ? ' dirty' : '');
	tab.title = options.path ?? label;
	tab.dataset.kind = options.ext ? 'extpage' : 'file';
	if (options.ext) tab.dataset.ext = options.ext;
	tab.innerHTML = `<span class="icon"></span><span class="label">${label}</span><span class="close"></span>`;
	tab.addEventListener('click', () => {
		for (const other of strip.querySelectorAll('.tab')) other.classList.toggle('active', other === tab);
		document.getElementById('sidebar')!.hidden = true;
		document.getElementById('panel')!.hidden = true;
	});
	strip.appendChild(tab);
	return tab;
}

function leavePhone(): void {
	resetWorkbenchWatch();
	removeContributions('preview.graph');
	delete document.documentElement.dataset['formFactor'];
	document.documentElement.removeAttribute('data-remote-shell');
	document.documentElement.removeAttribute('data-page-stack');
}

describe('bottom navigation', () => {
	afterEach(leavePhone);

	it('shows its page on every tap — never toggles it away — and a second tap reselects', async () => {
		const { ran, sidebar, group } = phoneWorkbench();
		const reselected: string[] = [];
		const taps: string[] = [];
		const bar = createBottomTabs((page) => void reselected.push(page), (page) => void taps.push(page));
		document.body.appendChild(bar);
		const tab = (id: string) => bar.querySelector<HTMLButtonElement>(`[data-tab="${id}"]`)!;
		expect([...bar.querySelectorAll('button')].map((button) => button.dataset.tab)).toEqual(['explorer', 'editor', 'scm', 'panel', 'search']);
		expect(tab('explorer').classList.contains('active')).toBe(true);
		expect(tab('scm').querySelector('.badge')!.textContent).toBe('3');
		tab('scm').click();
		await flushMutations();
		expect(ran).toEqual(['workbench.showScm']);
		expect(taps).toEqual(['scm']);
		expect(tab('scm').classList.contains('active')).toBe(true);
		// The page already showing: a reselect, not a toggle (the old bar hid the side view).
		tab('scm').click();
		expect(reselected).toEqual(['scm']);
		expect(taps).toEqual(['scm', 'scm']);
		expect(sidebar.hidden).toBe(false);
		// The Editor: the side view gives way; a file open counts on the badge, its unsaved
		// state colours it.
		addTab(group, 'a.ts', { path: '/home/u/ws/src/a.ts', active: true, dirty: true });
		tab('editor').click();
		await flushMutations();
		expect(sidebar.hidden).toBe(true);
		expect(tab('editor').classList.contains('active')).toBe(true);
		expect(tab('editor').querySelector('.badge')!.textContent).toBe('1');
		expect(tab('editor').querySelector('.badge')!.classList.contains('dirty')).toBe(true);
		tab('editor').click();
		expect(reselected).toEqual(['scm', 'editor']);
		expect(taps).toEqual(['scm', 'scm', 'editor', 'editor']);
		// Terminal: the panel page; the Editor then takes the page back from it.
		tab('panel').click();
		await flushMutations();
		expect(currentPage()).toBe('panel');
		tab('editor').click();
		await flushMutations();
		expect(document.getElementById('panel')!.hidden).toBe(true);
		expect(currentPage()).toBe('editor');
	});

	it('the Editor tap reports on EVERY tap — the chooser rides it, first tap included (§6.2)', async () => {
		const { group, sidebar } = phoneWorkbench();
		const taps: string[] = [];
		const bar = createBottomTabs(() => undefined, (page) => void taps.push(page));
		document.body.appendChild(bar);
		const tab = (id: string) => bar.querySelector<HTMLButtonElement>(`[data-tab="${id}"]`)!;
		// From the Files page, with an editor open: the tap that SHOWS the page reports too.
		addTab(group, 'a.ts', { path: '/home/u/ws/src/a.ts', active: true });
		tab('editor').click();
		await flushMutations();
		expect(taps).toEqual(['editor']);
		expect(sidebar.hidden).toBe(true);
		tab('editor').click();
		expect(taps).toEqual(['editor', 'editor']);
	});

	it('the layout wiring opens the open editors list on the Editor tap alone — no other destination does', async () => {
		const { group } = phoneWorkbench();
		document.body.appendChild(Object.assign(document.createElement('div'), { id: 'workbench' }));
		addTab(group, 'a.ts', { path: '/home/u/ws/src/a.ts', active: true });
		// The real bar, as the layout host adopts it (parts.ts): before the fix the chooser rode
		// EVERY tap, so with an editor open any bottom-bar button opened the editors sheet.
		const parts = collectLayoutParts();
		document.body.appendChild(parts.bottomTabs);
		const tab = (id: string) => parts.bottomTabs.querySelector<HTMLButtonElement>(`[data-tab="${id}"]`)!;
		for (const other of ['scm', 'panel', 'search']) {
			tab(other).click();
			await flushMutations();
			expect(document.querySelector('.ggs-editors-sheet')).toBeNull();
		}
		tab('editor').click();
		await flushMutations();
		expect(document.querySelector('.ggs-editors-sheet')).not.toBeNull();
	});

	it('carries the extensions\' pages — a scm/title launcher and a views container — in place of Terminal and Search', async () => {
		const { group } = phoneWorkbench();
		let launched = 0;
		applyContributions('preview.graph', {
			commands: [{ command: 'preview.graph.view', title: 'View Git Graph (git log)', icon: '$(git-merge)' }],
			menus: { 'scm/title': [{ command: 'preview.graph.view', group: 'navigation' }] }
		}, {}, () => undefined, () => true);
		// After the manifest: applying it registers the command as the extension's dispatch.
		commands.register({
			id: 'preview.graph.view',
			title: 'View Graph',
			run: () => {
				launched++;
				addTab(group, 'Git Graph', { ext: 'preview.graph' }).click();
			}
		});
		const container = document.createElement('div');
		container.className = 'activity-item';
		container.dataset.view = 'ext-container:anthropic.claude-code.claude-sidebar';
		// Shaped as the workbench leaves it: the delayed tooltip strips the native `title`,
		// keeping the container's name as the accessible label.
		container.setAttribute('aria-label', 'Claude Code');
		let containerClicks = 0;
		container.addEventListener('click', () => {
			containerClicks++;
			document.getElementById('sidebar')!.hidden = false;
			for (const item of document.querySelectorAll<HTMLElement>('#activitybar .activity-item')) item.classList.toggle('active', item === container);
		});
		document.querySelector('#activitybar .activity-spacer')!.before(container);
		const bar = createBottomTabs();
		document.body.appendChild(bar);
		await flushMutations();
		expect([...bar.querySelectorAll('button')].map((button) => button.dataset.tab)).toEqual(['explorer', 'editor', 'scm', 'launch:preview.graph.view', 'ext-container:anthropic.claude-code.claude-sidebar']);
		const tab = (id: string) => bar.querySelector<HTMLButtonElement>(`[data-tab="${id}"]`)!;
		expect(tab('launch:preview.graph.view').textContent).toBe('Git Graph');
		// The container's tab carries its label — not the icon alone — wherever the workbench
		// kept the name (a stripped `title` falls back to the accessible one).
		expect(tab('ext-container:anthropic.claude-code.claude-sidebar').querySelector('.label')!.textContent).toBe('Claude Code');
		expect(pageHeading('ext-container:anthropic.claude-code.claude-sidebar').title).toBe('Claude Code');
		tab('ext-container:anthropic.claude-code.claude-sidebar').click();
		tab('ext-container:anthropic.claude-code.claude-sidebar').click();
		// The container's activity item toggles, so the page showing is never clicked again.
		expect(containerClicks).toBe(1);
		// The launcher runs once; its open page is then revealed, not relaunched.
		tab('launch:preview.graph.view').click();
		await flushMutations();
		expect(launched).toBe(1);
		expect(currentPage()).toBe('launch:preview.graph.view');
		tab('explorer').click();
		await flushMutations();
		tab('launch:preview.graph.view').click();
		await flushMutations();
		expect(launched).toBe(1);
		expect(currentPage()).toBe('launch:preview.graph.view');
		// The Editor over an extension page with no file open: the empty state, not the graph.
		tab('editor').click();
		await flushMutations();
		expect(currentPage()).toBe('editor');
		expect(editorPlaceholderShown()).toBe(true);
		const empty = createEditorEmptyState();
		document.body.appendChild(empty);
		expect(empty.hidden).toBe(false);
		// …which lists what is open, one tap from it.
		expect([...empty.querySelectorAll('.ggs-editor-row .name')].map((name) => name.textContent)).toEqual(['Git Graph']);
	});
});

describe('navigation rail', () => {
	afterEach(leavePhone);

	it('rebuilds its button when a container\'s package image arrives — the codicon stand-in is a stand-in, not a life sentence', async () => {
		phoneWorkbench();
		const container = document.createElement('div');
		container.className = 'activity-item';
		container.dataset.view = 'ext-container:anthropic.claude-code.claude-sidebar';
		container.setAttribute('aria-label', 'Claude Code');
		document.querySelector('#activitybar .activity-spacer')!.before(container);
		const rail = createNavRail();
		document.body.appendChild(rail);
		await flushMutations();
		const key = 'ext-container:anthropic.claude-code.claude-sidebar';
		const button = () => rail.querySelector<HTMLButtonElement>(`[data-tab="${key}"]`)!;
		expect(button().querySelector('img')).toBeNull();
		// The package image lands (applyExtensionViews swaps the activity item's children for
		// the loaded img): the destinations did not change, but the rail's keying carries the
		// images, so the button rebuilds wearing it — before the fix the key ignored them and
		// the rail kept the codicon until the destinations themselves changed.
		const image = document.createElement('img');
		image.src = 'data:image/png;base64,AA==';
		container.replaceChildren(image);
		await flushMutations();
		expect(button().querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AA==');
	});

	it('the portrait tablet\'s rail carries every page — search, extensions and terminal with them — the five-cap is the bottom bar\'s economy, not the rail\'s', async () => {
		// The settled device class is what the rail reads: a touch 820×1080 viewport is the
		// portrait tablet; the flip below lands the landscape phone.
		setCoarse(true);
		setWidth(820, 1080);
		const stop = initResponsive();
		phoneWorkbench();
		const rail = createNavRail();
		document.body.appendChild(rail);
		expect(document.documentElement.dataset.device).toBe('tablet-portrait');
		const ids = () => [...rail.querySelectorAll<HTMLButtonElement>('button[data-tab]')].map((button) => button.dataset.tab);
		// The drawer's own page list, uncapped (the owner's 2026-10-16 direction, the
		// tablet's left rail must also carry Search, Extensions and Terminal): the
		// launchers and containers ride between Changes and Terminal
		// when installed.
		expect(ids()).toEqual(['explorer', 'editor', 'search', 'scm', 'panel', 'extensions', 'analysis', 'symbolWindow', 'sandbox']);
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="extensions"]')!.getAttribute('aria-label')).toBe('Extensions');
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="analysis"]')!.title).toBe('Code Analysis');
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="symbolWindow"]')!.title).toBe('Symbols');
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="sandbox"]')!.title).toBe('Sandbox');
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="panel"]')!.getAttribute('aria-label')).toBe('Terminal');
		// The landscape phone's rail keeps the capped five — its height is the scarce side.
		setWidth(844, 390);
		await settle();
		expect(document.documentElement.dataset.device).toBe('phone-landscape');
		expect(ids()).toEqual(['explorer', 'editor', 'scm', 'panel', 'search']);
		stop();
	});

	it('the rail\'s ⋯ opens the page\'s action sheet — the phone app bar\'s trailing cluster, which the form drawing no app bar had no entry to (the owner\'s 2026-10-18 direction, 平板模式相对手机模式有些页面有内容缺失)', async () => {
		setCoarse(true);
		setWidth(820, 1080);
		const stop = initResponsive();
		phoneWorkbench();
		const rail = createNavRail();
		document.body.appendChild(rail);
		expect(document.documentElement.dataset.device).toBe('tablet-portrait');
		const more = () => rail.querySelector<HTMLButtonElement>('.ggs-rail-actions')!;
		expect(more()).not.toBeNull();
		// Pinned in the foot, above the ‹ — the back stays the rail's bottom-most button.
		expect(more()!.closest('.ggs-rail-foot')).not.toBeNull();
		expect([...rail.querySelectorAll('button')].at(-1)).toBe(rail.querySelector('.ggs-rail-back'));
		const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.ggs-action-sheet .row .label')].map((label) => label.textContent);
		// Changes: the git commands ride it (the app bar's sync icon and git ⋯ by another road).
		const sidebar = document.getElementById('sidebar')!;
		sidebar.hidden = false;
		for (const item of document.querySelectorAll<HTMLElement>('#activitybar .activity-item')) item.classList.toggle('active', item.dataset.view === 'scm');
		await flushMutations();
		expect(more()!.hidden).toBe(false);
		more()!.click();
		expect(document.querySelector('.ggs-action-sheet')).not.toBeNull();
		// The rows carry the git sheet's own labels (the label argument overrides the title).
		const hasRow = (label: string) => rows().some((text) => text === label);
		expect(hasRow('Sync Changes')).toBe(true);
		expect(hasRow('Push')).toBe(true);
		closeActionSheet();
		// Editor: the editor's actions sheet, headed by the file (save, find, format, …).
		const group = document.querySelector<HTMLElement>('.editor-group-box .tabs-container')!;
		const tab = document.createElement('div');
		tab.className = 'tab active';
		tab.title = '/home/u/ws/a.ts';
		tab.dataset.kind = 'file';
		tab.innerHTML = '<span class="icon"></span><span class="label">a.ts</span><span class="close"></span>';
		group.appendChild(tab);
		sidebar.hidden = true;
		await flushMutations();
		expect(more()!.hidden).toBe(false);
		more()!.click();
		expect(document.querySelector('.ggs-action-sheet .ggs-sheet-header')!.textContent).toContain('a.ts');
		expect(rows().includes('Save')).toBe(true);
		closeActionSheet();
		// Search: the phone app bar carries no actions there either — the ⋯ hides with it.
		sidebar.hidden = false;
		for (const item of document.querySelectorAll<HTMLElement>('#activitybar .activity-item')) item.classList.toggle('active', item.dataset.view === 'search');
		await flushMutations();
		expect(more()!.hidden).toBe(true);
		stop();
	});
});

describe('app bar', () => {
	afterEach(leavePhone);

	it('names the page: the file and its folder, the branch and its changes', () => {
		const { group } = phoneWorkbench();
		expect(pageHeading('scm')).toEqual({ title: 'Source Control', subtitle: 'main · 3 changes' });
		expect(pageHeading('explorer')).toEqual({ title: 'Files', subtitle: 'ws' });
		addTab(group, 'a.ts', { path: '/home/u/ws/src/remote/a.ts', active: true, dirty: true });
		expect(pageHeading('editor')).toEqual({ title: 'a.ts', subtitle: 'src/remote', dirty: true, switcher: true });
		expect(relativeFolder('C:\\work\\ws\\README.md', 'ws')).toBe('');
		expect(relativeFolder('/elsewhere/lib/x.ts', 'ws')).toBe('lib');
	});

	it('opens the drawer and, on the Editor only, the open editors list', async () => {
		const { group } = phoneWorkbench();
		const opened: string[] = [];
		const bar = createAppBar({ openDrawer: () => void opened.push('drawer'), openEditors: () => void opened.push('editors'), editorActions: () => void opened.push('actions') });
		document.body.prepend(bar);
		const heading = bar.querySelector<HTMLElement>('.ggs-appbar-heading')!;
		expect(heading.querySelector('.text')!.textContent).toBe('Files');
		heading.click();
		expect(opened).toEqual([]);
		bar.querySelector<HTMLElement>('.ggs-appbar-btn.leading')!.click();
		addTab(group, 'a.ts', { path: '/home/u/ws/a.ts', active: true });
		document.getElementById('sidebar')!.hidden = true;
		await flushMutations();
		expect(heading.querySelector('.text')!.textContent).toBe('a.ts');
		expect(bar.dataset.page).toBe('editor');
		heading.click();
		[...bar.querySelectorAll<HTMLElement>('.ggs-appbar-actions .ggs-appbar-btn')].pop()!.click();
		expect(opened).toEqual(['drawer', 'editors', 'actions']);
	});
});

// The page back (pageBack.ts, §5.1's hierarchy rule — the back gesture, the system back
// key and the app bar's back button all pop the stack top): a full-screen page over the
// editor — a side view, the panel, a launcher page — carries a back affordance on every
// page-stack shell (the app bar's ‹ on the phone forms,
// the rail's ‹ on the portrait tablet, which draws no app bar), and the system back key
// closes the page before it could ever leave the workbench.
describe('page back', () => {
	afterEach(() => {
		closeDrawer();
		closeActionSheet();
		resetPageBack();
		// Drain any ignorePop a consumed entry left behind, then leave the phone shell.
		window.dispatchEvent(new PopStateEvent('popstate'));
		leavePhone();
	});

	it('the app bar\'s ‹ shows while a page covers the editor and returns to it', async () => {
		const { sidebar } = phoneWorkbench();
		const bar = createAppBar({ openDrawer: () => undefined, openEditors: () => undefined, editorActions: () => undefined });
		document.body.prepend(bar);
		const back = () => bar.querySelector<HTMLButtonElement>('.ggs-appbar-btn.back')!;
		// The Files page is showing over the editor: back is there; the editor page has none.
		expect(back().hidden).toBe(false);
		sidebar.hidden = true;
		await flushMutations();
		expect(back().hidden).toBe(true);
		expect(pageBackAvailable()).toBe(false);
		// Off a page-stack shell there is never a back (tablet landscape, desktop web).
		document.documentElement.removeAttribute('data-page-stack');
		expect(pageBackAvailable()).toBe(false);
		document.documentElement.setAttribute('data-page-stack', '');
		// …and back from a page returns to the editor page.
		sidebar.hidden = false;
		await flushMutations();
		expect(back().hidden).toBe(false);
		back().click();
		await flush();
		expect(sidebar.hidden).toBe(true);
		expect(back().hidden).toBe(true);
		expect(currentPage()).toBe('editor');
	});

	it('a launcher page (Git Graph) shows back too — it answers with the regular tab', async () => {
		const { group } = phoneWorkbench();
		applyContributions('preview.graph', {
			commands: [{ command: 'preview.graph.view', title: 'View Git Graph (git log)', icon: '$(git-merge)' }],
			menus: { 'scm/title': [{ command: 'preview.graph.view', group: 'navigation' }] }
		}, {}, () => undefined, () => true);
		commands.register({ id: 'preview.graph.view', title: 'View Graph', run: () => undefined });
		const bar = createAppBar({ openDrawer: () => undefined, openEditors: () => undefined, editorActions: () => undefined });
		document.body.prepend(bar);
		const back = () => bar.querySelector<HTMLButtonElement>('.ggs-appbar-btn.back')!;
		const a = addTab(group, 'a.ts', { path: '/home/u/ws/src/a.ts', active: true });
		const graph = addTab(group, 'Git Graph', { ext: 'preview.graph' });
		graph.click();
		await flushMutations();
		expect(currentPage()).toBe('launch:preview.graph.view');
		expect(back().hidden).toBe(false);
		// Back is the Editor destination's own semantics: the most recent regular tab.
		back().click();
		await flush();
		expect(a.classList.contains('active')).toBe(true);
		expect(graph.classList.contains('active')).toBe(false);
		expect(currentPage()).toBe('editor');
		expect(back().hidden).toBe(true);
	});

	it('the rail\'s ‹ is the portrait tablet\'s back, pinned at the rail\'s foot — the form draws no app bar (the owner\'s 2026-10-16 direction, 平板模式下返回按钮放左边栏底下)', async () => {
		const { sidebar } = phoneWorkbench();
		const rail = createNavRail(() => undefined, () => undefined);
		document.body.appendChild(rail);
		const back = () => rail.querySelector<HTMLButtonElement>('.ggs-rail-back')!;
		// The foot, not the head it first took: beneath every destination — the rail's last
		// button — in its own pinned half, so the portrait tablet's uncapped set can never
		// scroll it away.
		expect([...rail.querySelectorAll('button')].at(-1)).toBe(back());
		expect(back().closest('.ggs-rail-foot')).not.toBeNull();
		expect(back().closest('.ggs-rail-body')).toBeNull();
		expect(back().hidden).toBe(false);
		sidebar.hidden = true;
		await flushMutations();
		expect(back().hidden).toBe(true);
		sidebar.hidden = false;
		await flushMutations();
		expect(back().hidden).toBe(false);
		back().click();
		await flush();
		expect(sidebar.hidden).toBe(true);
		expect(currentPage()).toBe('editor');
	});

	it('the system back closes the page over the editor — a sheet over it peels first', async () => {
		const { sidebar } = phoneWorkbench();
		installPageBack();
		await flushMutations();
		// A drawer over the Files page: one back closes the drawer, the next the page — the
		// back stack keeps one entry armed while layers remain beneath the back's target.
		openDrawer(() => []);
		expect(drawerOpen()).toBe(true);
		window.dispatchEvent(new PopStateEvent('popstate'));
		await flush();
		expect(drawerOpen()).toBe(false);
		expect(sidebar.hidden).toBe(false);
		window.dispatchEvent(new PopStateEvent('popstate'));
		await flush();
		expect(sidebar.hidden).toBe(true);
		expect(currentPage()).toBe('editor');
	});
});

// The quick input's back (quickInputBack.ts + quickInput's own ‹ row): on a page-stack shell
// the palette, Go to File and every quick pick draw as FULL-SCREEN pages — the outside click
// the desktop card closes on can never land, and a phone has no Escape. The row is the
// visible way out; the system back key peels the input first, before any page beneath it.
describe('quick input back', () => {
	afterEach(() => {
		closeDrawer();
		closeActionSheet();
		resetPageBack();
		resetQuickInputBack();
		// Close whatever quick input a case left open, then drain any ignorePop a consumed
		// entry left behind, and leave the phone shell.
		dismissQuickInput();
		window.dispatchEvent(new PopStateEvent('popstate'));
		leavePhone();
	});

	/** The overlays root quickInput appends into — the stand-in body carries none, so the
	 *  first caller creates it (as index.html does). */
	function ensureOverlays(): HTMLElement {
		return document.getElementById('overlays') ?? Object.assign(document.body.appendChild(document.createElement('div')), { id: 'overlays' });
	}

	it('the ‹ row rides the full-screen quick input — a tap resolves it as Escape does', async () => {
		phoneWorkbench();
		const box = () => ensureOverlays().querySelector<HTMLElement>('.quick-input');
		ensureOverlays();
		const picked = quickInput({ title: 'Go to File', items: [{ label: 'src/a.ts', value: 'a' }] });
		await flush();
		expect(box()).not.toBeNull();
		expect(box()!.querySelector('.title')?.textContent).toBe('Go to File');
		// The ‹ sits on the search box's own row — the back entry and the input share .qback.
		const row = box()!.querySelector<HTMLElement>('.qback')!;
		expect(row.querySelector('.input')).not.toBeNull();
		row.querySelector<HTMLButtonElement>('.qback-btn')!.click();
		await expect(picked).resolves.toBe(null);
		expect(box()).toBeNull();
		// A picked row closes the same way — the closer never leaks into the next input.
		const second = quickInput({ items: [{ label: 'x', value: 'x' }] });
		await flush();
		expect(dismissQuickInput()).toBe(true);
		await expect(second).resolves.toBe(null);
		expect(dismissQuickInput()).toBe(false);
	});

	it('the system back peels the quick input first, the page beneath it second', async () => {
		const { sidebar } = phoneWorkbench();
		ensureOverlays();
		installPageBack();
		installQuickInputBack();
		await flushMutations();
		// The Files page covers the editor, and a quick input covers the page.
		const picked = quickInput({ items: [{ label: 'src/a.ts', value: 'a' }] });
		await flushMutations();
		expect(ensureOverlays().querySelector('.quick-input')).not.toBeNull();
		expect(sidebar.hidden).toBe(false);
		window.dispatchEvent(new PopStateEvent('popstate'));
		await flush();
		// One back closes the quick input only — the page underneath is still showing.
		expect(ensureOverlays().querySelector('.quick-input')).toBeNull();
		await expect(picked).resolves.toBe(null);
		expect(sidebar.hidden).toBe(false);
		window.dispatchEvent(new PopStateEvent('popstate'));
		await flush();
		expect(sidebar.hidden).toBe(true);
		expect(currentPage()).toBe('editor');
	});

	it('a wide form never arms the entry — its quick input stays the outside-click card', async () => {
		phoneWorkbench();
		ensureOverlays();
		document.documentElement.removeAttribute('data-page-stack');
		installQuickInputBack();
		const picked = quickInput({ items: [{ label: 'x', value: 'x' }] });
		await flushMutations();
		window.dispatchEvent(new PopStateEvent('popstate'));
		await flush();
		// Nothing armed: the box survived the back — the outside click still serves there.
		expect(ensureOverlays().querySelector('.quick-input')).not.toBeNull();
		// The ‹ row works on every form regardless; only its VISIBILITY is the page-stack
		// CSS's choice (hidden on the wide card).
		ensureOverlays().querySelector<HTMLButtonElement>('.quick-input .qback-btn')!.click();
		await expect(picked).resolves.toBe(null);
		expect(ensureOverlays().querySelector('.quick-input')).toBeNull();
	});
});

// The horizontal pager (swipeNav.ts, the owner's 2026-10-18 direction — on the phone
// remote the browser gestures exited the page, so horizontal swipes became bottom-tab
// switching): a horizontal drag over the page column
// follows the finger and pages the bottom navigation's ring — left to the next destination,
// right to the previous, rubber-banded at the ends; the claim yields to the gestures that
// own their own drag (a swipe-reveal row, a horizontally scrollable strip), and the click
// that ends a drag never activates the row under it.
describe('horizontal pager', () => {
	afterEach(leavePhone);

	/** phoneWorkbench's DOM wrapped the remote page's own way: the side bar and the editor
	 *  part inside #workbench, the pager bound to it. */
	function pagedWorkbench(): { ran: string[]; workbench: HTMLElement; sidebar: HTMLElement } {
		const base = phoneWorkbench();
		const workbench = document.createElement('div');
		workbench.id = 'workbench';
		document.body.insertBefore(workbench, document.getElementById('titlebar'));
		workbench.append(document.getElementById('activitybar')!, document.getElementById('sidebar')!, document.getElementById('editorPart')!);
		installSwipeNav(workbench);
		return { ran: base.ran, workbench, sidebar: base.sidebar };
	}

	function touch(node: HTMLElement, type: 'pointerdown' | 'pointermove' | 'pointerup' | 'pointercancel', x: number, y = 40): void {
		const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y }) as MouseEvent & { pointerType: string; isPrimary: boolean };
		Object.defineProperty(event, 'pointerType', { value: 'touch' });
		Object.defineProperty(event, 'isPrimary', { value: true });
		node.dispatchEvent(event);
	}

	it('a leftward swipe pages to the next destination with the page following the finger', async () => {
		vi.useFakeTimers();
		const { ran, workbench, sidebar } = pagedWorkbench();
		touch(sidebar, 'pointerdown', 300);
		touch(sidebar, 'pointermove', 250);
		touch(sidebar, 'pointermove', 150);
		// Mid-drag: the column is at the finger and the glow's progress rides along.
		expect(workbench.style.transform).toBe('translateX(-150px)');
		expect(workbench.style.getPropertyValue('--ggs-swipe-pr')).not.toBe('0.000');
		touch(sidebar, 'pointerup', 140);
		await vi.advanceTimersByTimeAsync(130 + 190 + 10);
		// Files → Editor: the sidebar page dismissed, the settle cleaned the transform.
		expect(ran).toContain('workbench.toggleSidebar');
		expect(sidebar.hidden).toBe(true);
		expect(workbench.style.transform).toBe('');
		// The click that ends the drag is not the row's own tap.
		const tapped = vi.fn();
		sidebar.addEventListener('click', tapped);
		sidebar.dispatchEvent(new MouseEvent('click', { bubbles: true }));
		expect(tapped).not.toHaveBeenCalled();
		// A fresh tap after the drag still works (its pointerdown clears the swallow).
		touch(sidebar, 'pointerdown', 200);
		sidebar.dispatchEvent(new MouseEvent('click', { bubbles: true }));
		expect(tapped).toHaveBeenCalledTimes(1);
		vi.useRealTimers();
	});

	it('rubber-bands at the ring ends — a rightward swipe from the first destination stays', async () => {
		vi.useFakeTimers();
		const { ran, workbench, sidebar } = pagedWorkbench();
		touch(sidebar, 'pointerdown', 60);
		touch(sidebar, 'pointermove', 160);
		touch(sidebar, 'pointermove', 220);
		// Damped far below the finger's travel, and never a page move.
		const px = parseFloat(workbench.style.getPropertyValue('--ggs-swipe-x'));
		expect(px).toBeGreaterThan(0);
		expect(px).toBeLessThan(96);
		touch(sidebar, 'pointerup', 220);
		await vi.advanceTimersByTimeAsync(190 + 10);
		expect(ran).toEqual([]);
		expect(workbench.style.transform).toBe('');
		vi.useRealTimers();
	});

	it('a cancelled drag (the browser claimed it) snaps back without committing', async () => {
		vi.useFakeTimers();
		const { ran, workbench, sidebar } = pagedWorkbench();
		touch(sidebar, 'pointerdown', 300);
		touch(sidebar, 'pointermove', 200);
		touch(sidebar, 'pointercancel', 180);
		await vi.advanceTimersByTimeAsync(190 + 10);
		expect(ran).toEqual([]);
		expect(workbench.style.transform).toBe('');
		vi.useRealTimers();
	});

	it('yields to the gestures that own their drag: a swipe-reveal row, a scrollable strip', () => {
		const { ran, workbench, sidebar } = pagedWorkbench();
		const row = document.createElement('div');
		row.className = 'ggs-swipe-row';
		sidebar.appendChild(row);
		touch(row, 'pointerdown', 300);
		touch(row, 'pointermove', 200);
		touch(row, 'pointerup', 180);
		const wide = document.createElement('div');
		Object.defineProperty(wide, 'scrollWidth', { configurable: true, value: 800 });
		Object.defineProperty(wide, 'clientWidth', { configurable: true, value: 320 });
		sidebar.appendChild(wide);
		touch(wide, 'pointerdown', 300);
		touch(wide, 'pointermove', 200);
		touch(wide, 'pointerup', 180);
		expect(ran).toEqual([]);
		expect(workbench.style.transform).toBe('');
	});

	it('a destination the bar does not hold sits past the ring: back returns to the last one', async () => {
		vi.useFakeTimers();
		const { ran, sidebar } = pagedWorkbench();
		const ext = document.createElement('div');
		ext.className = 'activity-item';
		ext.dataset.view = 'extensions';
		document.getElementById('activitybar')!.appendChild(ext);
		for (const item of document.querySelectorAll<HTMLElement>('#activitybar .activity-item')) {
			item.classList.toggle('active', item.dataset.view === 'extensions');
		}
	expect(currentPage()).toBe('extensions');
	touch(sidebar, 'pointerdown', 60);
	touch(sidebar, 'pointermove', 180);
	touch(sidebar, 'pointerup', 260);
	await vi.advanceTimersByTimeAsync(130 + 190 + 10);
	expect(ran).toContain('workbench.showSearch');
		vi.useRealTimers();
	});

	it('the portrait tablet\'s ring walks the rail\'s uncapped set — editor\'s next is search, not scm', async () => {
		// The rail shows the drawer's pages (search between editor and scm), so the swipe
		// ring the finger walks reads the same list — on a phone this swipe lands on scm.
		vi.useFakeTimers();
		setCoarse(true);
		setWidth(820, 1080);
		const stop = initResponsive();
		const { ran, sidebar } = pagedWorkbench();
		expect(document.documentElement.dataset.device).toBe('tablet-portrait');
		touch(sidebar, 'pointerdown', 300);
		touch(sidebar, 'pointermove', 150);
		touch(sidebar, 'pointerup', 140);
		await vi.advanceTimersByTimeAsync(130 + 190 + 10);
		expect(ran).toContain('workbench.toggleSidebar');
		touch(sidebar, 'pointerdown', 300);
		touch(sidebar, 'pointermove', 150);
		touch(sidebar, 'pointerup', 140);
		await vi.advanceTimersByTimeAsync(130 + 190 + 10);
		expect(ran).toContain('workbench.showSearch');
		stop();
		vi.useRealTimers();
	});
});

// The stay guard (backStack.ts, same direction): a browser back peels the in-app layers —
// the overlays, the page over the editor — and the guard beneath them asks before it lets
// the back leave: the hint shows, the entry stays un-armed for the window (a second back
// leaves), and silence re-arms.
describe('stay guard', () => {
	afterEach(() => {
		uninstallStayGuard();
		// Drain any ignorePop a consumed entry left behind, then leave the phone shell.
		window.dispatchEvent(new PopStateEvent('popstate'));
		leavePhone();
	});

	it('peels the overlay first, then asks; a second back in the window would leave', async () => {
		vi.useFakeTimers();
		// A clean module state, as a fresh page load gives it (earlier suites leave their
		// spent closers behind — the file shares one module instance).
		leavingPage();
		const hints: number[] = [];
		installStayGuard(() => hints.push(hints.length));
		const closed: string[] = [];
		const release = pushBack(() => closed.push('sheet'));
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(closed).toEqual(['sheet']);
		expect(hints).toEqual([]);
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(hints.length).toBe(1);
		// The entry was deliberately left un-armed: this back would leave, not re-ask.
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(hints.length).toBe(1);
		await vi.advanceTimersByTimeAsync(2600 + 10);
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(hints.length).toBe(2);
		release();
		vi.useRealTimers();
	});

	it('an overlay opened during the leave window sits above the re-armed guard', async () => {
		vi.useFakeTimers();
		leavingPage();
		const hints: number[] = [];
		installStayGuard(() => hints.push(hints.length));
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(hints.length).toBe(1);
		const closed: string[] = [];
		const release = pushBack(() => closed.push('drawer'));
		window.dispatchEvent(new PopStateEvent('popstate'));
		// The drawer peeled; the guard kept its window — it did not ask a second time.
		expect(closed).toEqual(['drawer']);
		expect(hints.length).toBe(1);
		await vi.advanceTimersByTimeAsync(2600 + 10);
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(hints.length).toBe(2);
		release();
		vi.useRealTimers();
	});
});

describe('open editors sheet', () => {
	afterEach(leavePhone);

	it('lists every tab, switches on a tap and closes through the tab\'s own button', () => {
		const { group } = phoneWorkbench();
		const a = addTab(group, 'a.ts', { path: '/home/u/ws/src/a.ts', active: true });
		const b = addTab(group, 'b.ts', { path: '/home/u/ws/b.ts', dirty: true });
		let closed = 0;
		b.querySelector('.close')!.addEventListener('click', () => closed++);
		openEditorsSheet();
		const rows = () => [...document.querySelectorAll<HTMLElement>('.ggs-editors-sheet .ggs-editor-row')];
		expect(rows().map((row) => row.querySelector('.name')!.textContent)).toEqual(['a.ts', 'b.ts']);
		expect(rows()[0]!.classList.contains('current')).toBe(true);
		expect(rows()[1]!.querySelector('.dirty-dot')).not.toBeNull();
		expect(rows()[0]!.querySelector('.folder')!.textContent).toBe('src');
		rows()[1]!.querySelector<HTMLElement>('.ggs-sheet-btn')!.click();
		expect(closed).toBe(1);
		rows()[1]!.click();
		expect(b.classList.contains('active')).toBe(true);
		expect(a.classList.contains('active')).toBe(false);
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();
	});

	it('offers the editor\'s actions with their live enablement', () => {
		const { group } = phoneWorkbench();
		addTab(group, 'a.md', { path: '/home/u/ws/a.md', active: true });
		commands.register({ id: 'workbench.save', title: 'Save', enabled: () => false, run: () => undefined });
		const items = editorActionEntries().filter((entry): entry is MenuItem => entry !== 'separator');
		expect(items.find((entry) => entry.label === 'Save')!.disabled).toBe(true);
		expect(items.map((entry) => entry.label)).toContain('Open Preview');
		expect(items.map((entry) => entry.label)).toContain('More Tab Actions…');
	});
});

describe('the editor empty page', () => {
	afterEach(() => {
		localStorage.removeItem('remote.editor.recent');
		leavePhone();
	});

	it('is the workspace\'s dashboard: its name, the three tiles, no card off a repository', async () => {
		const { ran, sidebar } = phoneWorkbench();
		sidebar.hidden = true; // the Editor page
		const empty = createEditorEmptyState();
		document.body.appendChild(empty);
		await flushMutations();
		expect(empty.hidden).toBe(false);
		expect(empty.querySelector('.title')!.textContent).toBe('No open files');
		expect(empty.querySelector('.subtitle')!.textContent).toBe('ws');
		// No repository behind the stand-in workbench: the card is not there at all.
		expect(empty.querySelector<HTMLElement>('.ggs-empty-repo')!.hidden).toBe(true);
		const tiles = [...empty.querySelectorAll<HTMLButtonElement>('.tiles button')];
		expect(tiles.map((tile) => tile.querySelector('.label')!.textContent)).toEqual(['Browse Files', 'Go to File', 'Review Changes']);
		tiles[0]!.click();
		await flushMutations();
		expect(ran).toEqual(['workbench.showExplorer']);
		expect(sidebar.hidden).toBe(false);
		tiles[2]!.click();
		await flushMutations();
		expect(ran).toEqual(['workbench.showExplorer', 'workbench.showScm']);
	});

	it('records the file being looked at as this device\'s recent — once, wherever it is looked at', async () => {
		const { group, sidebar } = phoneWorkbench();
		const tab = addTab(group, 'a.ts', { path: '/home/u/ws/src/remote/a.ts', active: true });
		sidebar.hidden = true;
		const empty = createEditorEmptyState(); // its first sync already records the active file
		document.body.appendChild(empty);
		await flushMutations();
		// A regular file is showing: the page itself is not.
		expect(empty.hidden).toBe(true);
		expect(JSON.parse(localStorage.getItem('remote.editor.recent')!)).toEqual(['/home/u/ws/src/remote/a.ts']);
		// The same file looked at again (a reselect, a badge change) never duplicates it.
		tab.click();
		await flushMutations();
		expect(JSON.parse(localStorage.getItem('remote.editor.recent')!)).toEqual(['/home/u/ws/src/remote/a.ts']);
		// Nothing open anywhere: the page answers, and it is not a dead end — the tiles list.
		tab.remove();
		await flushMutations();
		expect(empty.hidden).toBe(false);
		expect(empty.querySelectorAll('.tiles button').length).toBe(3);
	});
});

/** MutationObserver callbacks run as microtasks. */
async function flushMutations(): Promise<void> {
	await Promise.resolve();
	await Promise.resolve();
}

describe('long press', () => {
	it('becomes a contextmenu at the finger, and swallows the click that ends it', () => {
		vi.useFakeTimers();
		const row = document.createElement('div');
		document.body.appendChild(row);
		const menu = vi.fn();
		const click = vi.fn();
		row.addEventListener('contextmenu', (e) => menu((e as MouseEvent).clientX));
		row.addEventListener('click', click);
		const stop = installLongPress(document);
		const pointer = (type: string, x = 40) => {
			const event = new MouseEvent(type, { bubbles: true, clientX: x, clientY: 20 }) as MouseEvent & { pointerType: string };
			Object.defineProperty(event, 'pointerType', { value: 'touch' });
			row.dispatchEvent(event);
		};
		pointer('pointerdown');
		vi.advanceTimersByTime(LONG_PRESS_MS + 10);
		pointer('pointerup');
		row.dispatchEvent(new MouseEvent('click', { bubbles: true }));
		expect(menu).toHaveBeenCalledWith(40);
		expect(click).not.toHaveBeenCalled();
		// A moving finger is a scroll, not a press.
		pointer('pointerdown');
		pointer('pointermove', 80);
		vi.advanceTimersByTime(LONG_PRESS_MS + 10);
		expect(menu).toHaveBeenCalledTimes(1);
		stop();
		vi.useRealTimers();
	});

	it('does not fire under a pinch: a second finger kills the first finger\'s timer', () => {
		vi.useFakeTimers();
		const row = document.createElement('div');
		document.body.appendChild(row);
		const menu = vi.fn();
		row.addEventListener('contextmenu', () => menu());
		const stop = installLongPress(document);
		const finger = (id: number, type: string, x = 40) => {
			const event = new MouseEvent(type, { bubbles: true, clientX: x, clientY: 20 }) as MouseEvent & { pointerType: string; pointerId: number };
			Object.defineProperty(event, 'pointerType', { value: 'touch' });
			Object.defineProperty(event, 'pointerId', { value: id });
			row.dispatchEvent(event);
		};
		// One finger held: its timer is running.
		finger(1, 'pointerdown');
		// A second finger lands before the deadline — the pinch forms, and the held timer
		// must die with it: no context menu, no vibration, at either finger's coordinates.
		finger(2, 'pointerdown', 200);
		vi.advanceTimersByTime(LONG_PRESS_MS + 10);
		expect(menu).not.toHaveBeenCalled();
		// The pinch itself never arms one: both fingers lift late, still nothing.
		finger(1, 'pointerup');
		finger(2, 'pointerup');
		vi.advanceTimersByTime(LONG_PRESS_MS + 10);
		expect(menu).not.toHaveBeenCalled();
		// And the next sole finger long-presses as ever.
		finger(3, 'pointerdown', 60);
		vi.advanceTimersByTime(LONG_PRESS_MS + 10);
		expect(menu).toHaveBeenCalledTimes(1);
		stop();
		vi.useRealTimers();
	});
});

describe('terminal key row', () => {
	it('sends keys, with a sticky Ctrl', () => {
		const sent: string[] = [];
		const listener = (e: Event) => sent.push((e as CustomEvent<string>).detail);
		window.addEventListener(TERMINAL_SEND_EVENT, listener);
		const row = createTerminalKeys();
		document.body.appendChild(row);
		const key = (label: string) => [...row.querySelectorAll('button')].find((b) => b.textContent === label)!;
		key('Tab').click();
		key('Ctrl').click();
		expect(key('Ctrl').classList.contains('on')).toBe(true);
		key('|').click();
		key('↑').click();
		window.removeEventListener(TERMINAL_SEND_EVENT, listener);
		expect(sent).toEqual(['\t', String.fromCharCode('|'.charCodeAt(0)), `${String.fromCharCode(27)}[A`]);
		expect(key('Ctrl').classList.contains('on')).toBe(false);
	});
});

// The drawer (navDrawer.ts): every page, the workspace actions, and the full menus — the menu
// bar is hidden on a phone, so its menus open here as sheets, enablement computed at open.
describe('navigation drawer', () => {
	afterEach(() => {
		closeDrawer();
		closeActionSheet();
		leavePhone();
	});

	it('goes to any page and serves the menus as sheets', async () => {
		const { ran } = phoneWorkbench();
		const menuRan: string[] = [];
		const menus = () => [
			{ label: 'File', entries: (): MenuEntry[] => [{ label: 'New File', run: () => void menuRan.push('new') }, 'separator', { label: 'Never', disabled: true, run: () => void menuRan.push('never') }] }
		];
		openDrawer(menus);
		const drawer = document.querySelector('.ggs-drawer')!;
		expect(drawer.querySelector('.workspace')!.textContent).toBe('ws');
		expect(drawer.querySelector('.meta')!.textContent).toContain('main');
		const row = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('.ggs-drawer-row')].find((candidate) => candidate.querySelector('.label')!.textContent === label)!;
		expect(row('Files').classList.contains('active')).toBe(true);
		expect(row('Source Control').querySelector('.count')!.textContent).toBe('3');
		row('File').click();
		expect(drawerOpen()).toBe(false);
		const entries = [...document.querySelectorAll<HTMLButtonElement>('.ggs-action-sheet .row')];
		expect(entries.map((entry) => entry.textContent)).toEqual(['New File', 'Never', 'Cancel']);
		expect(entries[1]!.disabled).toBe(true);
		entries[0]!.click();
		expect(menuRan).toEqual(['new']);
		openDrawer(menus);
		row('Search').click();
		await flushMutations();
		expect(ran).toEqual(['workbench.showSearch']);
	});

	it('closes on the phone\'s back, like every sheet', () => {
		phoneWorkbench();
		openDrawer(() => []);
		expect(drawerOpen()).toBe(true);
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(drawerOpen()).toBe(false);
		showActionSheet([{ label: 'One', run: () => undefined }]);
		expect(document.querySelector('.ggs-action-sheet')).not.toBeNull();
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(document.querySelector('.ggs-action-sheet')).toBeNull();
	});

	it('serves a browser session\'s rows — the picker page entry rides the switcher\'s', () => {
		phoneWorkbench();
		const ran: string[] = [];
		commands.register({ profiles: ['remote'], id: 'remote.windowsPage', title: t('remote.windowsPage'), run: () => void ran.push('picker') });
		setRemoteEnv({ transport: { instances: [{ id: 'ggs-1' }] } as never, attached: { instance: 'ggs-1' } as never, basePath: '/' });
		openDrawer(() => []);
		const row = [...document.querySelectorAll<HTMLButtonElement>('.ggs-drawer-row')].find((candidate) => candidate.querySelector('.label')!.textContent === t('remote.windowsPage'))!;
		expect(row.disabled).toBe(false);
		row.click();
		expect(drawerOpen()).toBe(false);
		expect(ran).toEqual(['picker']);
		setRemoteEnv(undefined);
	});

	// The regression this pins (2026-10-16, tapping the window-picker page could not enter
	// the page): a drawer row that
	// leaves the page closes the drawer first, whose release queues a history.back() one tick
	// out — and that traversal cancels the location.assign the same click started (verified
	// live in a browser: assign + a deferred back() stays on the origin page). The leave must
	// outride the entry: goWindowsPicker abandons it, so no traversal ever runs.
	it('leaves for the picker page from its drawer row without the close-back cancelling it', async () => {
		phoneWorkbench();
		const left: string[] = [];
		const backs: number[] = [];
		vi.spyOn(history, 'back').mockImplementation(() => backs.push(1));
		setRemoteEnv({
			transport: {
				instances: [{ id: 'ggs-1', title: 'repo', folders: [], version: '1', visible: true, state: 'ok' }],
				detach: () => void left.push('detach'),
				shutdown: () => void left.push('shutdown')
			} as never,
			attached: { instance: 'ggs-1' } as never,
			basePath: '/'
		});
		// shell.ts's own registration, verbatim: the row is the command, the command leaves.
		commands.register({ profiles: ['remote'], id: 'remote.windowsPage', title: t('remote.windowsPage'), category: 'Remote', run: () => goWindowsPicker() });
		openDrawer(() => []);
		const row = [...document.querySelectorAll<HTMLButtonElement>('.ggs-drawer-row')].find((candidate) => candidate.querySelector('.label')!.textContent === t('remote.windowsPage'))!;
		row.click();
		expect(drawerOpen()).toBe(false);
		// The leave started (jsdom does not navigate; the URL is pickerPageUrl's own case).
		expect(left).toEqual(['detach', 'shutdown']);
		await new Promise((resolve) => setTimeout(resolve, 5));
		expect(backs.length).toBe(0);
		// Drain any ignorePop residue so later popstate tests see a clean back stack.
		window.dispatchEvent(new PopStateEvent('popstate'));
		setRemoteEnv(undefined);
	});
});

// The overlay back stack (backStack.ts): the phone's back closes an overlay instead of
// leaving, and a full-page leave ABANDONS the entry — consuming it (a history.back() one
// tick after the closing click) is exactly what cancels the leave's own navigation.
describe('overlay back stack', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('consumes the entry on an overlay close — and a page leave abandons it instead', async () => {
		const backs: number[] = [];
		vi.spyOn(history, 'back').mockImplementation(() => backs.push(1));
		const release = pushBack(() => closeDrawer());
		release();
		await new Promise((resolve) => setTimeout(resolve, 5));
		expect(backs.length).toBe(1);

		const releaseAgain = pushBack(() => closeDrawer());
		releaseAgain();
		leavingPage();
		await new Promise((resolve) => setTimeout(resolve, 5));
		expect(backs.length).toBe(1);
		// Drain the one ignorePop the consumed entry left behind.
		window.dispatchEvent(new PopStateEvent('popstate'));
	});
});

describe('keyboard and the editing row', () => {
	afterEach(leavePhone);

	it('enables interactive-widget only where Chromium recognizes it', () => {
		const meta = document.createElement('meta');
		meta.content = 'width=device-width, initial-scale=1, viewport-fit=cover';
		applyInteractiveWidget(meta, 'Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 Version/26.0 Safari/605.1.15');
		expect(meta.content).not.toContain('interactive-widget');
		applyInteractiveWidget(meta, 'Mozilla/5.0 (iPhone) AppleWebKit/605.1.15 CriOS/143.0 Mobile/15E148 Safari/604.1');
		expect(meta.content).not.toContain('interactive-widget');
		applyInteractiveWidget(meta, 'Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/143.0.0.0 Mobile Safari/537.36');
		expect(meta.content).toContain('interactive-widget=resizes-content');
	});

	it('reads a raised keyboard off the viewport and the focus', () => {
		expect(keyboardOpen(420, 844, true)).toBe(true);
		expect(keyboardOpen(800, 844, true)).toBe(false);
		expect(keyboardOpen(420, 844, false)).toBe(false);
		document.body.innerHTML = '<input id="t"><input id="c" type="checkbox"><textarea id="a" readonly></textarea>';
		expect(editableFocused(document.getElementById('t'))).toBe(true);
		expect(editableFocused(document.getElementById('c'))).toBe(false);
		expect(editableFocused(document.getElementById('a'))).toBe(false);
	});

	it('runs its command keys and sends the editor its own key events', () => {
		phoneWorkbench();
		const ran: string[] = [];
		commands.register({ id: 'editor.undo', title: 'Undo', run: () => void ran.push('undo') });
		const row = createEditorAccessory();
		document.body.appendChild(row);
		const editor = document.createElement('div');
		editor.className = 'cm-editor';
		const content = document.createElement('div');
		content.tabIndex = 0;
		// jsdom computes no isContentEditable; the browser does for CodeMirror's content.
		Object.defineProperty(content, 'isContentEditable', { value: true });
		editor.appendChild(content);
		document.body.appendChild(editor);
		content.focus();
		const keys: string[] = [];
		content.addEventListener('keydown', (event) => {
			keys.push(event.key);
			event.preventDefault();
		});
		row.querySelector<HTMLButtonElement>('[data-key="undo"]')!.click();
		row.querySelector<HTMLButtonElement>('[data-key="left"]')!.click();
		row.querySelector<HTMLButtonElement>('[data-key="tab"]')!.click();
		expect(ran).toEqual(['undo']);
		expect(keys).toEqual(['ArrowLeft', 'Tab']);
		row.querySelector<HTMLButtonElement>('[data-key="done"]')!.click();
		expect(document.activeElement).not.toBe(content);
		expect(ACCESSORY_KEYS.every((key) => key.label().length > 0)).toBe(true);
	});
});

// The phone's page stack (§11.2): the side bar is a full-screen page laid over the
// workbench, so whatever opens beneath it — an editor activating, the panel showing —
// dismisses it, the way tapping an item in a phone app's list navigates to its detail page.
describe('phone page stack', () => {
	const files = () => backend.on('read_file', ({ path }) => {
		const text = String(path).endsWith('b.txt') ? 'the second file\n' : 'line one\nline two\n';
		return { contents: text, binary: false, size: text.length };
	});

	/** The phone shell's markers: the remote shell on a page-stack form (responsive.ts
	 *  writes both from the settled device class). */
	function shellForm(): void {
		document.documentElement.setAttribute('data-remote-shell', '');
		document.documentElement.dataset['formFactor'] = 'phone';
		document.documentElement.setAttribute('data-page-stack', '');
	}

	afterEach(() => {
		delete document.documentElement.dataset['formFactor'];
		document.documentElement.removeAttribute('data-remote-shell');
		document.documentElement.removeAttribute('data-page-stack');
	});

	/** The workbench's own toggle mirrored onto the test DOM: the dismissal crosses the
	 *  module boundary through the command registry, so the stand-in proves the end state. */
	function openSideView(): HTMLElement {
		const sidebar = document.getElementById('sidebar')!;
		sidebar.hidden = false;
		commands.register({ id: 'workbench.toggleSidebar', title: '', run: () => { sidebar.hidden = !sidebar.hidden; } });
		return sidebar;
	}

	it('an editor opening dismisses the full-screen side view, and so does re-opening its tab', async () => {
		shellForm();
		files();
		const sidebar = openSideView();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\repo\\a.txt');
		expect(sidebar.hidden).toBe(true);
		// The already-open tab: tapping it in the explorer is still a navigation.
		sidebar.hidden = false;
		await group.openFile('C:\\repo\\a.txt');
		expect(sidebar.hidden).toBe(true);
	});

	it('the panel showing dismisses the side view, and a covered panel is revealed, not toggled away', () => {
		shellForm();
		const sidebar = openSideView();
		backend.on('pty_create', () => 'ggs-bash');
		const panel = new Panel(document.getElementById('panel')!);
		panel.show('output');
		expect(sidebar.hidden).toBe(true);
		// The side view over an already-visible panel: the toggle reveals it — the user has
		// never seen it, so hiding it would read as "the terminal button does nothing".
		sidebar.hidden = false;
		panel.toggle('terminal');
		expect(sidebar.hidden).toBe(true);
		expect(panel.isVisible()).toBe(true);
		// Uncovered, the toggle hides as on the desktop.
		panel.toggle('terminal');
		expect(panel.isVisible()).toBe(false);
	});

	it('an editor opening closes the Terminal page above it too', async () => {
		shellForm();
		files();
		const panel = document.getElementById('panel')!;
		panel.hidden = false;
		commands.register({ id: 'workbench.togglePanel', title: '', run: () => { panel.hidden = !panel.hidden; } });
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\repo\\a.txt');
		expect(panel.hidden).toBe(true);
	});

	it('keeps the side bar beside the editor off the page-stack shells (tablet landscape, desktop web, the app)', async () => {
		// §5.3: the PORTRAIT tablet pages like the phone (the page-stack marker); the
		// landscape tablet and the desktop browser keep VS Code's side-by-side frame.
		document.documentElement.setAttribute('data-remote-shell', '');
		document.documentElement.dataset['formFactor'] = 'desktop';
		files();
		const sidebar = openSideView();
		const group = new EditorGroup(document.getElementById('editorGroup')!);
		await group.openFile('C:\\repo\\a.txt');
		expect(sidebar.hidden).toBe(false);
	});
});

// The phone's read-only open (editLock.ts): a locked editor refuses input until the app
// bar's lock button unlocks it, and the same button locks it again.
describe('edit lock', () => {
	const files = () => backend.on('read_file', ({ path }) => {
		const text = String(path).endsWith('b.txt') ? 'the second file\n' : 'line one\nline two\n';
		return { contents: text, binary: false, size: text.length };
	});

	afterEach(() => resetWorkbenchWatch());

	it('locks a freshly opened file on the phone shell and toggles it from the app bar', async () => {
		document.documentElement.setAttribute('data-remote-shell', '');
		document.documentElement.dataset['formFactor'] = 'phone';
		try {
			files();
			const sidebar = document.getElementById('sidebar');
			if (sidebar) sidebar.hidden = true;
			const bar = createAppBar({ openDrawer: () => undefined, openEditors: () => undefined, editorActions: () => undefined });
			document.body.prepend(bar);
			const lock = () => bar.querySelector<HTMLButtonElement>('.ggs-appbar-btn.edit-lock')!;
			// No editor yet: the button stays out of the bar.
			expect(lock().hidden).toBe(true);
			const group = new EditorGroup(document.getElementById('editorGroup')!);
			await group.openFile('C:\\repo\\a.txt');
			await flushMutations();
			const view = group.activeView!;
			expect(view.state.readOnly).toBe(true);
			// No bar above the editor any more: the lock lives in the app bar.
			expect(document.querySelector('.edit-lock-bar')).toBeNull();
			expect(lock().hidden).toBe(false);
			expect(lock().dataset.state).toBe('locked');
			expect(lock().querySelector('.codicon-lock')).not.toBeNull();
			expect(lock().getAttribute('aria-label')).toBe('Unlock to edit');
			click(lock());
			expect(view.state.readOnly).toBe(false);
			expect(lock().dataset.state).toBe('unlocked');
			expect(lock().querySelector('.codicon-unlock')).not.toBeNull();
			expect(lock().getAttribute('aria-label')).toBe('Lock editing');
			click(lock());
			expect(view.state.readOnly).toBe(true);
			expect(lock().dataset.state).toBe('locked');
			click(lock());
			// A second file opens locked — every fresh open does — while the unlocked tab
			// keeps its grant across a tab switch and back, the button following the tab.
			await group.openFile('C:\\repo\\b.txt');
			await flushMutations();
			expect(group.activeView!.state.readOnly).toBe(true);
			expect(lock().dataset.state).toBe('locked');
			await group.openFile('C:\\repo\\a.txt');
			await flushMutations();
			expect(group.activeView).toBe(view);
			expect(group.activeView!.state.readOnly).toBe(false);
			expect(lock().dataset.state).toBe('unlocked');
		} finally {
			delete document.documentElement.dataset['formFactor'];
			document.documentElement.removeAttribute('data-remote-shell');
		}
	});

	it('stays directly editable off the phone (desktop web, tablet, the app)', async () => {
		document.documentElement.setAttribute('data-remote-shell', '');
		document.documentElement.dataset['formFactor'] = 'tablet';
		try {
			files();
			const group = new EditorGroup(document.getElementById('editorGroup')!);
			await group.openFile('C:\\repo\\a.txt');
			expect(group.activeView!.state.readOnly).toBe(false);
			expect(document.querySelector('[data-edit-lock]')).toBeNull();
		} finally {
			delete document.documentElement.dataset['formFactor'];
			document.documentElement.removeAttribute('data-remote-shell');
		}
	});
});

// The app bar's Markdown source⇄preview toggle (the owner's 2026-10-16 direction: add a
// top-bar button to switch between source and preview): the button rides the Editor
// page's trailing actions, flips a
// Markdown file to its preview and back, and hides for every other editor. The state reads
// the workbench's active input, so the test boots the real workbench.
describe('markdown source⇄preview toggle', () => {
	async function bootPhoneEditor(): Promise<HTMLElement> {
		localStorage.clear();
		workbenchShell();
		document.documentElement.setAttribute('data-remote-shell', '');
		document.documentElement.dataset['formFactor'] = 'phone';
		document.documentElement.setAttribute('data-page-stack', '');
		backend.reset();
		backend.handlers = new DefaultingHandlers([
			['boot_context', () => ({ file: null, actions: [], repo: 'C:/repo', roots: ['C:/repo'], workspaceFile: null })],
			['open_folder', () => ({ root: 'C:/repo', isRepo: true })],
			['repo_head', () => ({ branch: 'main', shortHash: 'abc', ahead: 0, behind: 0, upstream: null })],
			['scm_status', () => []],
			['repo_submodules', () => []],
			['list_dir_page', () => ({ entries: [], total: 0, offset: 0, limit: 100 })],
			['ext_list', () => []],
			['backup_list', () => []],
			['pty_create', () => 1]
		] as [string, (args: Record<string, unknown>) => unknown][]);
		backend.on('read_file', ({ path }) => ({ contents: String(path).endsWith('a.txt') ? 'plain\n' : '# Guide\n', binary: false, size: 1, encoding: 'utf8', eol: 'lf' }));
		(window as unknown as { markdownIt: unknown }).markdownIt = { render: (text: string) => `<h1>${text.trim().replace(/^#\s*/, '')}</h1>` };
		await import('../src/features/editor'); // pre-warm the editor chunk, as the boot suites do
		await bootWorkbench();
		await flush(8);
		const bar = createAppBar({ openDrawer: () => undefined, openEditors: () => undefined, editorActions: () => undefined });
		document.body.prepend(bar);
		document.getElementById('sidebar')!.hidden = true; // the Editor page
		await flushMutations();
		return bar;
	}

	afterEach(() => {
		currentWorkbench?.dispose();
		leavePhone();
	});

	it('flips a Markdown file to its preview and back, hiding for other editors', { timeout: 30_000 }, async () => {
		const bar = await bootPhoneEditor();
		const toggle = () => bar.querySelector<HTMLButtonElement>('.ggs-appbar-btn.markdown-toggle')!;
		// The Editor page's actions are built with the bar: the toggle leads them.
		expect(bar.querySelector('.ggs-appbar-actions .ggs-appbar-btn')).toBe(toggle());
		// Nothing open: out of sight.
		expect(toggle().hidden).toBe(true);
		await currentWorkbench!.editors.openFile('C:/repo/README.md');
		await flushMutations();
		// A Markdown source tab: the button offers the preview.
		expect(toggle().hidden).toBe(false);
		expect(toggle().dataset.state).toBe('source');
		expect(toggle().getAttribute('aria-label')).toBe('Open Preview');
		expect(toggle().querySelector('.codicon-open-preview')).not.toBeNull();
		click(toggle());
		await flush(2); // the click's open settles through its own awaits before the tab mutates
		await flushMutations();
		expect(currentWorkbench!.editors.activeInput).toEqual({ kind: 'markdown', path: 'C:/repo/README.md' });
		expect(document.querySelector('.markdown-preview-body h1')!.textContent).toBe('Guide');
		// The preview up: the button offers the source back.
		expect(toggle().dataset.state).toBe('preview');
		expect(toggle().getAttribute('aria-label')).toBe('View Source');
		expect(toggle().querySelector('.codicon-code')).not.toBeNull();
		click(toggle());
		await flush(2);
		await flushMutations();
		expect(currentWorkbench!.editors.activeInput).toEqual({ kind: 'file', path: 'C:/repo/README.md' });
		expect(toggle().dataset.state).toBe('source');
		// A plain text file: nothing to flip.
		await currentWorkbench!.editors.openFile('C:/repo/a.txt');
		await flushMutations();
		expect(toggle().hidden).toBe(true);
	});
});

// The phone's Settings page (settingsPage.ts): the desktop dialog's two panes cannot fit a
// 390 px screen, so Settings on a phone is a full-screen page — categories as drill-in rows,
// choices as sheets, booleans as row switches, one registry under it all. The phone's back
// button pops one level at a time, the page itself last.
describe('settings page', () => {
	const CATALOG = [
		{ ext: 'blf', recommended: true },
		{ ext: 'md', recommended: false }
	];

	/** A row of the level currently showing, by its label. */
	const row = (label: string) => [...document.querySelectorAll<HTMLElement>('.ggs-settings-page .ggs-settings-level:last-child .ggs-settings-row')]
		.find((candidate) => candidate.querySelector('.label')!.textContent === label)!;
	const levelLabels = () => [...document.querySelectorAll<HTMLElement>('.ggs-settings-page .ggs-settings-level:last-child .ggs-settings-row .label')]
		.map((label) => label.textContent);
	const title = () => document.querySelector<HTMLElement>('.ggs-settings-title')!.textContent;

	beforeEach(() => {
		setLocale('en');
		settings.theme = 'dark-modern';
		settings.wordWrap = false;
		settings.autoSaveDelay = DEFAULT_SETTINGS.autoSaveDelay;
		settings.fileAssociations = [...DEFAULT_SETTINGS.fileAssociations];
		localStorage.clear();
		backend.on('settings_write', () => null);
		backend.on('assoc_list_defaults', () => CATALOG);
		backend.on('assoc_apply', () => ({ messageKey: 'assoc.applied.linux', detail: '' }));
		backend.on('context_menu_apply', () => null);
		commands.register({ id: 'workbench.openSettings', title: 'Settings', category: 'Preferences', run: () => openSettingsPanel() });
	});

	afterEach(() => {
		closeSettingsPage();
		closeActionSheet();
		removeContributions('demo.ext');
		installPhoneSettingsEntry(false);
		leavePhone();
	});

	it('opens from the drawer and lists the categories as drill-in rows', () => {
		phoneWorkbench();
		openDrawer(() => []);
		[...document.querySelectorAll<HTMLButtonElement>('.ggs-drawer-row')]
			.find((candidate) => candidate.querySelector('.label')!.textContent === t('remote.drawer.settings'))!.click();
		expect(drawerOpen()).toBe(false);
		expect(settingsPageOpen()).toBe(true);
		expect(levelLabels()).toEqual(['Remote Access', 'General', 'Appearance', 'Editor', 'Search', 'Extensions']);
		expect(title()).toBe('Settings');
	});

	it('drills in, picks a choice from a sheet, and the phone back pops one level at a time', async () => {
		phoneWorkbench();
		openSettingsPage();
		row('Appearance').click();
		expect(title()).toBe('Appearance');
		expect(levelLabels()).toContain(t('settings.theme'));
		row(t('settings.theme')).click();
		const sheetRows = [...document.querySelectorAll<HTMLElement>('.ggs-action-sheet .row')];
		expect(sheetRows.find((candidate) => candidate.textContent === 'Dark Modern')!.classList.contains('checked')).toBe(true);
		sheetRows.find((candidate) => candidate.textContent === 'Light Modern')!.click();
		await flush();
		expect(settings.theme).toBe('light-modern');
		expect(row(t('settings.theme')).querySelector('.value')!.textContent).toBe('Light Modern');
		expect(row(t('settings.theme')).classList.contains('modified')).toBe(true);
		// The phone's back pops the category level first, then closes the page.
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(title()).toBe('Settings');
		expect(settingsPageOpen()).toBe(true);
		window.dispatchEvent(new PopStateEvent('popstate'));
		expect(settingsPageOpen()).toBe(false);
	});

	it('the Remote category picks the layout override — tablet mode has its entry (§4.2)', () => {
		phoneWorkbench();
		openSettingsPage();
		row('Remote Access').click();
		const layout = () => row(t('remote.layout'));
		expect(layout().querySelector('.value')!.textContent).toBe(t('remote.layout.auto'));
		expect(layout().classList.contains('modified')).toBe(false);
		layout().click();
		const sheetRows = () => [...document.querySelectorAll<HTMLElement>('.ggs-action-sheet .row')];
		expect(sheetRows().map((entry) => entry.textContent)).toEqual([
			t('remote.layout.auto'), t('remote.layout.phone'), t('remote.layout.tablet'), t('remote.layout.desktop'), 'Cancel'
		]);
		sheetRows().find((entry) => entry.textContent === t('remote.layout.tablet'))!.click();
		expect(document.documentElement.dataset.deviceOverride).toBe('tablet');
		expect(localStorage.getItem('ggsr.deviceOverride')).toBe('tablet');
		expect(layout().querySelector('.value')!.textContent).toBe(t('remote.layout.tablet'));
		expect(layout().classList.contains('modified')).toBe(true);
		// Back to Auto: the dot goes and the override is withdrawn.
		layout().click();
		sheetRows().find((entry) => entry.textContent === t('remote.layout.auto'))!.click();
		expect(document.documentElement.dataset.deviceOverride).toBeUndefined();
		expect(layout().classList.contains('modified')).toBe(false);
		// Reset the settled state the pick left behind (no initResponsive ran in this describe).
		initResponsive()();
	});

	it('a boolean toggles through the registry and a number steps in its sheet', async () => {
		phoneWorkbench();
		openSettingsPage();
		row('Editor').click();
		expect(row(t('settings.wordWrap')).querySelector('.switch')!.classList.contains('on')).toBe(false);
		row(t('settings.wordWrap')).click();
		await flush();
		expect(settings.wordWrap).toBe(true);
		expect(row(t('settings.wordWrap')).querySelector('.switch')!.classList.contains('on')).toBe(true);
		row(t('settings.autoSaveDelay')).click();
		const picker = document.querySelector<HTMLElement>('.ggs-number-picker')!;
		expect(picker.querySelector<HTMLInputElement>('input')!.value).toBe('1000');
		[...picker.querySelectorAll('button')].pop()!.click();
		await flush();
		expect(settings.autoSaveDelay).toBe(1100);
		expect(picker.querySelector<HTMLInputElement>('input')!.value).toBe('1100');
	});

	it('the root search spans every category', () => {
		phoneWorkbench();
		openSettingsPage();
		type(document.querySelector<HTMLInputElement>('.ggs-settings-searchbar input')!, 'theme');
		expect(levelLabels()).toContain(t('settings.theme'));
		expect(levelLabels()).not.toContain('General');
		type(document.querySelector<HTMLInputElement>('.ggs-settings-searchbar input')!, 'zzzz-nothing');
		expect(levelLabels()).toEqual([]);
		expect(document.querySelector('.ggs-settings-level .empty')!.textContent).toBe(t('settings.noMatching'));
	});

	it('routes workbench.openSettings to the page on a phone, back to the dialog off it', async () => {
		phoneWorkbench();
		const overlays = document.createElement('div');
		overlays.id = 'overlays';
		document.body.appendChild(overlays);
		installPhoneSettingsEntry(true);
		await commands.execute('workbench.openSettings');
		expect(settingsPageOpen()).toBe(true);
		closeSettingsPage();
		installPhoneSettingsEntry(false);
		await commands.execute('workbench.openSettings');
		expect(settingsPageOpen()).toBe(false);
		expect(document.querySelector('.settings-overlay')).not.toBeNull();
	});

	it('extension-declared settings ride under Extensions and toggle through the store', async () => {
		phoneWorkbench();
		applyExtensionSettings('demo.ext', { properties: { 'demo.flag': { type: 'boolean', description: 'A demo flag', default: false } } }, {});
		openSettingsPage();
		row('Extensions').click();
		const flag = row('demo.flag');
		expect(flag.querySelector('.desc')!.textContent).toContain('demo.ext');
		flag.click();
		await flush();
		expect(extSettings('demo.ext')['demo.flag']).toBe(true);
	});

	it('the file associations level toggles over the backend catalogue', async () => {
		phoneWorkbench();
		// The apply pass reports through a toast; the notifications host must exist for it.
		const notes = document.createElement('div');
		notes.id = 'notifications';
		document.body.appendChild(notes);
		openSettingsPage();
		row('General').click();
		row(t('settings.fileAssociations')).click();
		expect(title()).toBe(t('settings.fileAssociations'));
		await flush();
		expect(row('.blf').querySelector('.switch.on')).not.toBeNull();
		row('.md').click();
		await flush();
		expect(settings.fileAssociations).toEqual([...DEFAULT_SETTINGS.fileAssociations, 'md']);
	});
});

describe('the device classifier (§4.1)', () => {
	const { classify, settleDeviceClass, withinHysteresis, overrideClass } = deviceClassModule;

	it("covers §4.1's table row by row", () => {
		// iPhone 15 portrait / landscape; Pixel 7 portrait / landscape.
		expect(classify(393, 852, true)).toBe('phone-portrait');
		expect(classify(852, 393, true)).toBe('phone-landscape');
		expect(classify(412, 915, true)).toBe('phone-portrait');
		expect(classify(915, 412, true)).toBe('phone-landscape');
		// A foldable opened out (short edge ~690, touch) is a tablet portrait.
		expect(classify(690, 720, true)).toBe('tablet-portrait');
		// iPad mini portrait / landscape; iPad Pro 13 landscape.
		expect(classify(744, 1133, true)).toBe('tablet-portrait');
		expect(classify(1133, 744, true)).toBe('tablet-landscape');
		expect(classify(1376, 1032, true)).toBe('tablet-landscape');
		// A 13" laptop browser (precise pointer) is a desktop; the same pixels with a
		// touch screen are a tablet — the pointer kind is what separates them at 1100+.
		expect(classify(1440, 800, false)).toBe('desktop');
		expect(classify(1440, 800, true)).toBe('tablet-landscape');
		// A desktop window dragged narrow is a phone portrait (600… is a tablet).
		expect(classify(500, 900, false)).toBe('phone-portrait');
		expect(classify(700, 900, false)).toBe('tablet-portrait');
	});

	it("keeps the current class inside §4.2's hysteresis band", () => {
		// A short edge 24 px either side of a boundary keeps the current class.
		expect(withinHysteresis(null, 512, 900)).toBe(false);
		expect(withinHysteresis('phone-portrait', 512, 900)).toBe(true);
		expect(withinHysteresis('phone-portrait', 476, 900)).toBe(true);
		expect(withinHysteresis('phone-portrait', 470, 900)).toBe(false);
		// The width boundaries ride along (a 1024-wide window flapping at the edge).
		expect(withinHysteresis('desktop', 1010, 800)).toBe(true);
		expect(withinHysteresis('desktop', 990, 800)).toBe(false);
	});

	it("freezes the class under the keyboard: a height change alone never reclassifies", () => {
		// 390×844 phone; the keyboard raises: height falls, width stands — frozen.
		expect(settleDeviceClass('phone-portrait', 390, 400, true, { w: 390, h: 844 }, true, null)).toBe('phone-portrait');
		// A WIDTH change reclassifies even while frozen (a rotate is a real change).
		expect(settleDeviceClass('phone-portrait', 844, 390, true, { w: 390, h: 844 }, true, null)).toBe('phone-landscape');
		// Unfrozen, the same keyboard drop is the tablet/phone boundary's business as usual.
		expect(settleDeviceClass('phone-portrait', 390, 400, true, { w: 390, h: 844 }, false, null)).toBe('phone-portrait');
	});

	it("honours the manual override, aspect-aware", () => {
		expect(overrideClass('phone', 390, 844)).toBe('phone-portrait');
		expect(overrideClass('phone', 844, 390)).toBe('phone-landscape');
		expect(overrideClass('desktop', 390, 844)).toBe('desktop');
		// An unknown value is no override at all.
		expect(overrideClass('nope', 390, 844)).toBeNull();
		expect(settleDeviceClass('phone-portrait', 1440, 800, false, { w: 390, h: 844 }, false, 'phone')).toBe('phone-landscape');
	});

	it('commits pure same-form-factor tablet orientation flips immediately', () => {
		// iPad portrait ↔ landscape
		expect(settleDeviceClass('tablet-portrait', 1024, 768, true, { w: 768, h: 1024 }, false, null)).toBe('tablet-landscape');
		expect(settleDeviceClass('tablet-landscape', 768, 1024, true, { w: 1024, h: 768 }, false, null)).toBe('tablet-portrait');
		// iPad Pro portrait ↔ landscape
		expect(settleDeviceClass('tablet-portrait', 1366, 1024, true, { w: 1024, h: 1366 }, false, null)).toBe('tablet-landscape');
		expect(settleDeviceClass('tablet-landscape', 1024, 1366, true, { w: 1366, h: 1024 }, false, null)).toBe('tablet-portrait');
	});

	it('uses touch vs desktop hysteresis bands', () => {
		// Touch boundary near 500 and 1100 (short edge) — desktop 600 / 1024 edges do not trap touch
		expect(withinHysteresis('phone-portrait', 512, 900, true)).toBe(true);
		expect(withinHysteresis('tablet-portrait', 1090, 1200, true)).toBe(true);
		expect(withinHysteresis('tablet-portrait', 1024, 1200, true)).toBe(false);
		expect(withinHysteresis('tablet-portrait', 610, 900, true)).toBe(false);
		// Desktop boundary near 600 and 1024 (width or short edge)
		expect(withinHysteresis('desktop', 1010, 800, false)).toBe(true);
		expect(withinHysteresis('tablet-portrait', 610, 900, false)).toBe(true);
		expect(withinHysteresis('tablet-portrait', 750, 900, false)).toBe(false);
	});
});

// The display language follows the remote shell (the owner's 2026-10-16 direction: the
// remote set Chinese and the menus stayed English): the shell's surfaces must speak
// whatever locale the settings
// say — the ones built once relabel on a switch, the sheets localize at open, and the
// registry's English command literals resolve through the display layer like everywhere else.
describe('the display language follows the shell', () => {
	afterEach(() => {
		setLocale('en');
		closeActionSheet();
		leavePhone();
	});

	it('the action sheet localizes literal menu labels the way the desktop menu renderer does', () => {
		setLocale('zh-cn');
		showActionSheet([
			{ label: 'Editor Layout', submenu: [{ label: 'Split Editor', run: () => undefined }] },
			{ label: 'Appearance', run: () => undefined }
		]);
		const labels = [...document.querySelectorAll('.ggs-action-sheet .row .label')].map((node) => node.textContent);
		expect(labels).toContain('编辑器布局');
		expect(labels).toContain('外观');
		// The submenu drills in under its localized title, with a localized row inside.
		(document.querySelectorAll<HTMLButtonElement>('.ggs-action-sheet .row')[0]!).click();
		expect(document.querySelector('.ggs-action-sheet .ggs-sheet-header .title')!.textContent).toBe('编辑器布局');
		expect([...document.querySelectorAll('.ggs-action-sheet .row .label')].map((node) => node.textContent)).toContain('拆分编辑器');
		// A label with no pair passes through untouched (already-localized callers stay).
		setLocale('en');
		showActionSheet([{ label: '上传文件…', run: () => undefined }]);
		expect(document.querySelector('.ggs-action-sheet .row .label')!.textContent).toBe('上传文件…');
	});

	it('the bottom navigation and the nav rail relabel on a language switch', () => {
		phoneWorkbench();
		const bar = createBottomTabs();
		document.body.appendChild(bar);
		const rail = createNavRail();
		document.body.appendChild(rail);
		expect(bar.querySelector('.label')!.textContent).toBe('Files');
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="explorer"]')!.getAttribute('aria-label')).toBe('Files');
		setLocale('zh-cn');
		expect(bar.querySelector('.label')!.textContent).toBe('文件');
		expect(bar.getAttribute('aria-label')).toBe(t('remote.nav.label'));
		expect(rail.querySelector<HTMLButtonElement>('button[data-tab="explorer"]')!.getAttribute('aria-label')).toBe('文件');
		expect(rail.querySelector<HTMLButtonElement>('.ggs-rail-back')!.getAttribute('aria-label')).toBe(t('remote.page.back'));
	});

	it("the app bar's built-once chrome relabels on a language switch", () => {
		phoneWorkbench();
		const barEl = createAppBar({ openDrawer: () => undefined, openEditors: () => undefined, editorActions: () => undefined });
		document.body.appendChild(barEl);
		const menu = barEl.querySelector<HTMLButtonElement>('.ggs-appbar-btn.leading')!;
		expect(menu.getAttribute('aria-label')).toBe('Menu');
		expect(barEl.querySelector<HTMLButtonElement>('.ggs-appbar-btn[title="More Actions"]')).not.toBeNull();
		setLocale('zh-cn');
		expect(menu.getAttribute('aria-label')).toBe(t('remote.menu'));
		// The trailing actions rebuilt: the Files page's kebab carries the localized title.
		expect(barEl.querySelector<HTMLButtonElement>(`.ggs-appbar-btn[title="${t('remote.appbar.more')}"]`)).not.toBeNull();
		setLocale('en');
		expect(barEl.querySelector<HTMLButtonElement>('.ggs-appbar-btn[title="More Actions"]')).not.toBeNull();
	});

	it("the remote shell's command titles localize through the registry's display path", () => {
		// shell.ts registers the English literals like every registry entry; the palette
		// and the menu items resolve them through trText at display time.
		commands.register({ profiles: ['remote'], id: 'probe.remote.windows', title: 'Windows…', category: 'Remote', run: () => undefined });
		setLocale('zh-cn');
		expect(commands.menuItem('probe.remote.windows').label).toBe('窗口…');
		expect(trText('Live View of the PC Window')).toBe('PC 窗口实时画面');
		expect(trText('Layout Mode (Auto / Phone / Tablet / Desktop)')).toBe('布局模式（自动 / 手机 / 平板 / 桌面）');
	});
});

/** Firefox 115 (the A-level floor) has no `:has()`, and an engine that cannot parse one
 *  selector of a list drops the WHOLE rule — so a `:has()` spelling and its hasFallbacks.ts
 *  class sharing one selector list left the fallback matching nothing on exactly the
 *  engine it exists for. Every `:has()` selector stands in a rule of its own. */
describe(':has() fallbacks', () => {
	it('never shares a selector list with another selector', async () => {
		const { readdirSync, readFileSync, statSync } = await import('node:fs');
		const { join } = await import('node:path');
		const sheets: string[] = [];
		const walk = (dir: string) => {
			for (const name of readdirSync(dir)) {
				const path = join(dir, name);
				if (statSync(path).isDirectory()) walk(path);
				else if (name.endsWith('.css')) sheets.push(path);
			}
		};
		walk('src');
		const mixed: string[] = [];
		for (const sheet of sheets) {
			const text = readFileSync(sheet, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
			for (const match of text.matchAll(/([^{};]+)\{/g)) {
				const selector = match[1].trim();
				if (!selector.includes(':has(')) continue;
				// Top-level commas only: the ones inside :not(…)/:is(…) are one selector's.
				let depth = 0;
				let parts = 1;
				for (const ch of selector) {
					if (ch === '(') depth++;
					else if (ch === ')') depth--;
					else if (ch === ',' && depth === 0) parts++;
				}
				if (parts > 1) mixed.push(`${sheet}: ${selector.replace(/\s+/g, ' ')}`);
			}
		}
		expect(mixed).toEqual([]);
	});
});
