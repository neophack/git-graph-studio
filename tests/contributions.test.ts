import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { commands } from '../src/platform/commands';
import { closeContextMenu } from '../src/platform/ui/index';
import { applyContributions, commandIconContent, contextUri, evaluateWhen, extensionViewContributions, menuEntriesFor, menuItems, menuSection, normalizeKeybinding, registerContextProvider, removeContributions, resolvedMenuEntries, titleActionButton, type ManifestContributes, type ResolvedCommandEntry, type ResolvedSubmenuEntry } from '../src/features/extensions';
import { saveExtSetting } from '../src/platform/state';
import { click, menuLabels, menuItem, texts } from './helpers';

const manifest: ManifestContributes = {
	commands: [
		{ command: 'git-graph-rs.view', title: '%command.view.title%', category: 'Git Graph RS' },
		{ command: 'git-graph-rs.filterByFile', title: '%command.filter.title%' }
	],
	menus: {
		'explorer/context': [{ command: 'git-graph-rs.filterByFile', when: 'resourceScheme == file' }],
		'editor/context': [{ command: 'git-graph-rs.filterByFile' }, { command: 'git-graph-rs.hidden', when: 'false' }],
		'git.pullpush': [
			{ command: 'git-graph-rs.view', when: 'scmProvider == git', group: '3_push@5' },
			{ command: 'git-graph-rs.filterByFile', when: 'scmProvider == svn' }
		],
		'commandPalette': [{ command: 'git-graph-rs.view', when: 'false' }]
	},
	keybindings: [{ command: 'git-graph-rs.view', key: 'ctrl+shift+g g', when: 'false' }, { command: 'git-graph-rs.filterByFile', key: 'ctrl+alt+f' }]
};

const nls = { 'command.view.title': 'View Git Graph', 'command.filter.title': 'Filter Commits by File' };

describe('keybinding normalization', () => {
	it('maps VS Code spellings onto Studio ones', () => {
		expect(normalizeKeybinding('ctrl+shift+t')).toBe('Ctrl+Shift+T');
		expect(normalizeKeybinding('ctrl+k ctrl+w')).toBe('Ctrl+K Ctrl+W');
		expect(normalizeKeybinding('alt+q')).toBe('Alt+Q');
		expect(normalizeKeybinding('cmd+down')).toBe('Ctrl+Down');
	});
});

describe('manifest contributions', () => {
	beforeEach(() => {
		removeContributions('neophack.git-graph-rs');
	});

	it('registers declared commands with localized titles and keybindings', () => {
		const run: string[] = [];
		applyContributions('neophack.git-graph-rs', manifest, nls, (command) => run.push(command), () => true);
		const view = commands.get('git-graph-rs.view')!;
		expect(view.title).toBe('View Git Graph');
		expect(view.category).toBe('Git Graph RS');
		// The keybinding with when: "false" is skipped; the plain one is normalized.
		expect(view.keybinding).toBeUndefined();
		expect(commands.get('git-graph-rs.filterByFile')!.keybinding).toBe('Ctrl+Alt+F');
		void commands.execute('git-graph-rs.view');
		expect(run).toEqual(['git-graph-rs.view']);
	});

	it('shows menu entries for supported locations, localized, unless when is "false"', () => {
		applyContributions('neophack.git-graph-rs', manifest, nls, () => undefined, () => true);
		const explorer = menuItems('explorer/context');
		expect(explorer.map((item) => item.label)).toEqual(['Filter Commits by File']);
		const editor = menuItems('editor/context');
		expect(editor.map((item) => item.label)).toEqual(['Filter Commits by File']); // when:"false" dropped
		expect(menuSection('explorer/context')).toHaveLength(2); // separator + entry
		expect(menuSection('editor/title/context')).toHaveLength(0);
		// git.pullpush (the sync menu) resolves like any location, `when` narrowing included:
		// the git provider's entry shows, the other provider's does not.
		expect(menuItems('git.pullpush').map((item) => item.label)).toEqual(['View Git Graph']);
	});

	it('hands a menu entry the location\'s context as the command\'s arguments', () => {
		// VS Code's (uri, uris) pair, as paths: the Explorer passes the clicked file and the
		// whole selection; a location that passes nothing runs the command bare.
		const run: { command: string; args?: unknown[] }[] = [];
		applyContributions('neophack.git-graph-rs', manifest, nls, (command, args) => run.push({ command, args }), () => true);
		menuItems('explorer/context', ['C:\\repo\\a.txt', ['C:\\repo\\a.txt', 'C:\\repo\\b.txt']])[0]!.run();
		expect(run).toEqual([{ command: 'git-graph-rs.filterByFile', args: ['C:\\repo\\a.txt', ['C:\\repo\\a.txt', 'C:\\repo\\b.txt']] }]);
		run.length = 0;
		menuItems('explorer/context')[0]!.run();
		expect(run).toEqual([{ command: 'git-graph-rs.filterByFile', args: undefined }]);
	});

	it('disables menu entries whose command cannot run', () => {
		applyContributions('neophack.git-graph-rs', manifest, nls, () => undefined, () => false);
		expect(menuItems('explorer/context')[0]!.disabled).toBe(true);
	});

	it('removeContributions drops the menu entries', () => {
		applyContributions('neophack.git-graph-rs', manifest, nls, () => undefined, () => true);
		removeContributions('neophack.git-graph-rs');
		expect(menuItems('explorer/context')).toHaveLength(0);
	});
});

describe('contextUri: the resource argument a menu command receives', () => {
	it('is the data half of a Uri — the shape that crosses the wire into a frame', () => {
		const uri = contextUri('C:\\repo\\a.txt');
		expect(uri.scheme).toBe('file');
		expect(uri.fsPath).toBe('C:\\repo\\a.txt');
		expect(uri.path).toBe('C:\\repo\\a.txt');
		expect(uri.query).toBe('');
		expect(uri.fragment).toBe('');
		// No methods on the payload itself: they cannot cross a structured clone, and the
		// frame's shim (vscodeApi's rehydrateUris) rebuilds them on arrival.
		expect(Object.prototype.hasOwnProperty.call(uri, 'toString')).toBe(false);
	});
});

describe('a view\'s when clause', () => {
	beforeEach(() => {
		removeContributions('acme.views');
	});

	it('rides the view contribution for the workbench\'s visibility filter', () => {
		applyContributions('acme.views', {
			commands: [],
			viewsContainers: { activitybar: [{ id: 'acme.side', title: 'Acme' }] },
			views: {
				'acme.side': [
					{ id: 'acme.tree', name: 'Tree' },
					{ id: 'acme.gated', name: 'Gated', when: 'config.acme.showGated' }
				]
			},
			configuration: { properties: { 'acme.showGated': { type: 'boolean', default: false } } }
		}, {}, () => undefined, () => true);
		const contribution = extensionViewContributions().find((entry) => entry.extId === 'acme.views')!;
		expect(contribution.views.map((view) => view.viewId)).toEqual(['acme.tree', 'acme.gated']);
		// The clause the workbench evaluates: off by the declared default, on when the
		// stored setting turns it on — Code Spell Checker's experimental regexp view shape.
		expect(evaluateWhen('acme.views', contribution.views[1]!.when)).toBe(false);
		saveExtSetting('acme.views', 'acme.showGated', true);
		expect(evaluateWhen('acme.views', contribution.views[1]!.when)).toBe(true);
		saveExtSetting('acme.views', 'acme.showGated', false);
	});

	it('an unset key in the extension\'s own namespace reads false; a foreign unset key still never narrows', () => {
		// Claude Code's shape: the package is `claude-code`, its commands `claude-vscode.*`,
		// and it sets `claude-code:doesNotSupportSecondarySidebar` only on an old host.
		applyContributions('acme.views', {
			commands: [{ command: 'acme-vscode.open', title: 'Open' }],
			views: { side: [{ id: 'chat', name: 'Chat', when: 'views:oldHost' }, { id: 'list', name: 'List', when: 'acme-vscode.listEnabled' }] }
		}, {}, () => undefined, () => true);
		expect(evaluateWhen('acme.views', 'views:oldHost')).toBe(false);
		expect(evaluateWhen('acme.views', '!views:oldHost')).toBe(true);
		expect(evaluateWhen('acme.views', 'acme-vscode.listEnabled')).toBe(false);
		expect(evaluateWhen('acme.views', 'someOtherTool.flag')).toBe(true);
		registerContextProvider('acme-vscode.listEnabled', () => true);
		expect(evaluateWhen('acme.views', 'acme-vscode.listEnabled')).toBe(true);
	});
});

describe('commandIconContent: the icon a title-bar navigation button carries', () => {
	const flush = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

	it('renders a $(codicon) from the icon font', () => {
		const [glyph] = commandIconContent({ command: 'c', label: 'Open', group: 'navigation', icon: '$(check)' }, 'Open', async () => null);
		expect(glyph!.className).toBe('codicon codicon-check');
	});

	it('loads a light/dark path pair out of the package as an image (dark wins)', async () => {
		const loaded: [string, string][] = [];
		const holder = document.createElement('button');
		holder.append(...commandIconContent(
			{ command: 'c', label: 'Claude Code: Open', group: 'navigation', extId: 'Anthropic.claude-code', icon: { light: 'resources/claude-logo-light.svg', dark: 'resources/claude-logo.svg' } },
			'Claude Code: Open',
			async (extId, relPath) => { loaded.push([extId, relPath]); return 'data:image/svg+xml;base64,PHN2Zy8+'; }
		));
		expect(loaded).toEqual([['Anthropic.claude-code', 'resources/claude-logo.svg']]);
		const image = holder.querySelector('img')!;
		expect(image.getAttribute('width')).toBe('16');
		expect(image.getAttribute('height')).toBe('16');
		await flush();
		expect(image.getAttribute('src')).toContain('base64');
		expect(holder.textContent).toBe('');
	});

	it('keeps the label text when no icon is declared, and falls back to it when the read fails', async () => {
		const none = commandIconContent({ command: 'c', label: 'Open', group: 'navigation' }, 'Open', async () => null);
		expect(none.map((node) => node.textContent)).toEqual(['Open']);
		const holder = document.createElement('button');
		holder.append(...commandIconContent({ command: 'c', label: 'Open', group: 'navigation', extId: 'x.y', icon: { light: 'missing.svg' } }, 'Open', async () => null));
		expect(holder.querySelector('img')).not.toBeNull();
		await flush();
		expect(holder.textContent).toBe('Open');
		expect(holder.querySelector('img')).toBeNull();
	});
});

describe('submenus: the menu a `{ submenu }` placement opens', () => {
	const EXT = 'acme.agent';

	/** Google Antigravity 1.13.0's own shape under a neutral id: a "More Actions..." submenu
	 *  placed in the view title's navigation group beside its New Conversation button, its
	 *  items in three groups, the account row following a context key the extension sets. */
	const manifest = (): ManifestContributes => ({
		commands: [
			{ command: 'acme.startNewConversation', title: 'New Conversation', icon: '$(add)' },
			{ command: 'acme.openSettings', title: 'Open Settings' },
			{ command: 'acme.openChangelog', title: 'Open Changelog' },
			{ command: 'acme.signIn', title: 'Sign In' },
			{ command: 'acme.signOut', title: 'Sign Out' },
			{ command: 'acme.addSelection', title: 'Add Selection to Chat' }
		],
		keybindings: [{ command: 'acme.openSettings', key: 'ctrl+shift+,' }],
		submenus: [
			{ id: 'acme.panelMoreSubmenu', label: 'More Actions...', icon: '$(ellipsis)' },
			{ id: 'acme.editorContextSubmenu', label: 'Acme' }
		],
		menus: {
			'view/title': [
				{ command: 'acme.startNewConversation', group: 'navigation@1', when: 'view == acme.panel' },
				{ submenu: 'acme.panelMoreSubmenu', group: 'navigation@9', when: 'view == acme.panel' }
			],
			'acme.panelMoreSubmenu': [
				{ command: 'acme.openSettings', group: '1_settings@1' },
				{ command: 'acme.openChangelog', group: '2_help@1' },
				{ command: 'acme.signIn', group: '3_account@1', when: '!acme.signedIn' },
				{ command: 'acme.signOut', group: '3_account@1', when: 'acme.signedIn' }
			],
			'editor/context': [{ submenu: 'acme.editorContextSubmenu' }],
			'acme.editorContextSubmenu': [{ command: 'acme.addSelection', when: 'editorHasSelection' }]
		}
	});

	const apply = (run?: (command: string) => void): void => applyContributions(EXT, manifest(), {}, run ?? (() => undefined), () => true);
	const more = (): ResolvedSubmenuEntry => resolvedMenuEntries('view/title', { view: 'acme.panel' }).find((entry): entry is ResolvedSubmenuEntry => entry.kind === 'submenu')!;

	afterEach(() => {
		removeContributions(EXT);
		registerContextProvider('acme.signedIn', () => false);
		closeContextMenu();
	});

	it('is placed under its declared label and icon, as one entry of the group it was placed in', () => {
		apply();
		const entries = resolvedMenuEntries('view/title', { view: 'acme.panel' });
		expect(entries.map((entry) => (entry.kind === 'submenu' ? `submenu ${entry.label}` : entry.command))).toEqual(['acme.startNewConversation', 'submenu More Actions...']);
		expect(more()).toEqual({ kind: 'submenu', submenu: 'acme.panelMoreSubmenu', label: 'More Actions...', group: 'navigation', extId: EXT, icon: '$(ellipsis)' });
		// The placement's own `when` is the view's: in any other view the submenu is not placed.
		expect(resolvedMenuEntries('view/title', { view: 'another.view' })).toEqual([]);
	});

	it('is laid out as VS Code lays a menu out: a separator per group, the keybinding, and the account row the context picks', () => {
		apply();
		const rows = menuEntriesFor(resolvedMenuEntries(more().submenu));
		expect(rows).toEqual([
			{ label: 'Open Settings', keybinding: 'Ctrl+Shift+,', disabled: false, run: expect.any(Function) },
			'separator',
			{ label: 'Open Changelog', keybinding: undefined, disabled: false, run: expect.any(Function) },
			'separator',
			{ label: 'Sign In', keybinding: undefined, disabled: false, run: expect.any(Function) }
		]);
		// The context menu's own form carries no separators — the host menu places its own.
		expect(menuItems('acme.panelMoreSubmenu').map((item) => item.label)).toEqual(['Open Settings', 'Open Changelog', 'Sign In']);
		// The extension signed the user in while the view stood open: the same placement now shows Sign Out.
		registerContextProvider('acme.signedIn', () => true);
		expect(menuItems('acme.panelMoreSubmenu').map((item) => item.label)).toEqual(['Open Settings', 'Open Changelog', 'Sign Out']);
	});

	it('opens inside a context menu as a nested submenu, its items under the menu\'s own context', () => {
		apply();
		// No selection in the editor (the context the editor's menu passes): the submenu has no
		// visible item and is not placed at all — no empty "Acme" row, no separator.
		expect(menuSection('editor/context', undefined, { editorHasSelection: false })).toEqual([]);
		expect(menuSection('editor/context', undefined, { editorHasSelection: true })).toEqual([
			'separator',
			{ label: 'Acme', submenu: [{ label: 'Add Selection to Chat', keybinding: undefined, disabled: false, run: expect.any(Function) }] }
		]);
	});

	it('is not placed while nothing in it is visible, nor when the manifest never declared it, nor when it places itself', () => {
		applyContributions(EXT, {
			commands: [{ command: 'acme.hidden', title: 'Hidden', enablement: 'false' }],
			submenus: [{ id: 'acme.empty', label: 'Empty' }, { id: 'acme.self', label: 'Self' }],
			menus: {
				'view/title': [
					{ submenu: 'acme.empty', group: 'navigation@1' },
					{ submenu: 'acme.neverDeclared', group: 'navigation@2' },
					{ submenu: 'acme.self', group: 'navigation@3' }
				],
				'acme.empty': [{ command: 'acme.unknown', when: 'false' }],
				'acme.self': [{ submenu: 'acme.self' }]
			}
		}, {}, () => undefined, () => true);
		expect(resolvedMenuEntries('view/title', { view: 'acme.panel' })).toEqual([]);
	});

	it('is the title bar\'s own icon button: it opens its items below itself, read afresh at each click', () => {
		const ran: string[] = [];
		apply((command) => ran.push(command));
		const [newChat] = resolvedMenuEntries('view/title', { view: 'acme.panel' }) as [ResolvedCommandEntry, ResolvedSubmenuEntry];
		const newButton = titleActionButton(newChat, undefined, { view: 'acme.panel' })!;
		expect(newButton.className).toBe('action-btn');
		expect(newButton.querySelector('.codicon-add')).not.toBeNull();
		expect(newButton.getAttribute('aria-label')).toBe('New Conversation');
		click(newButton);
		expect(ran).toEqual(['acme.startNewConversation']);

		const moreButton = titleActionButton(more(), undefined, { view: 'acme.panel' })!;
		expect(moreButton.querySelector('.codicon-ellipsis')).not.toBeNull();
		expect(moreButton.getAttribute('aria-label')).toBe('More Actions...');
		expect(document.querySelector('.context-menu')).toBeNull();
		click(moreButton);
		expect(menuLabels()).toEqual(['Open Settings', 'Open Changelog', 'Sign In']);
		expect(texts('.context-menu .keybinding')).toEqual(['Ctrl+Shift+,']);
		expect(document.querySelectorAll('.context-menu .separator')).toHaveLength(2);
		// A row runs its command like any contributed entry.
		click(menuItem('Open Settings'));
		expect(ran).toEqual(['acme.startNewConversation', 'acme.openSettings']);
		expect(document.querySelector('.context-menu')).toBeNull();
		// The account row follows the context at the click, never at the button's build.
		registerContextProvider('acme.signedIn', () => true);
		click(moreButton);
		expect(menuLabels()).toEqual(['Open Settings', 'Open Changelog', 'Sign Out']);
		closeContextMenu();
		// A submenu nothing places a visible item in is no placement at all — the parent menu
		// lists nothing, and a button asked for one answers null (VS Code shows none).
		applyContributions(EXT, {
			commands: [{ command: 'acme.gone', title: 'Gone' }],
			submenus: [{ id: 'acme.gone', label: 'Gone' }],
			menus: { 'view/title': [{ submenu: 'acme.gone', group: 'navigation' }], 'acme.gone': [{ command: 'acme.gone', when: 'false' }] }
		}, {}, () => undefined, () => true);
		expect(resolvedMenuEntries('view/title')).toEqual([]);
		expect(titleActionButton({ kind: 'submenu', submenu: 'acme.gone', label: 'Gone', group: 'navigation', extId: EXT })).toBeNull();
	});
});
