import { describe, expect, it } from 'vitest';
import { CodeAction, CodeActionKind, CodeLens, EnvironmentVariableMutatorType, Range, TextEdit, Uri, createVscodeApi, serveHostCall, type HostBridge, type HostContext } from '../src/hosts/vscodeApi';
import { applyContributions, defaultCustomEditorForFile, matchingCustomEditors, removeContributions } from '../src/features/extensions/contributions';

function makeApi() {
	const requests: { method: string; args: unknown[] }[] = [];
	const logs: { level: string; message: string }[] = [];
	let nextTerminalId = 700;
	const bridge: HostBridge = {
		request: async (method, args) => {
			requests.push({ method, args });
			if (method === 'log') {
				logs.push({ level: String(args[0]), message: String(args[1]) });
				return undefined;
			}
			if (method === 'workspace.readText') {
				return { text: 'hello world\n', languageId: 'markdown' };
			}
			// A `terminal.create` answers the session id the caller writes to (the
			// extension terminal and the task terminal both speak through it).
			if (method === 'terminal.create') {
				return { id: ++nextTerminalId };
			}
			return undefined;
		},
		registerCommandHandler: () => undefined
	};
	const ctx: HostContext = {
		extensionId: 'Google.google-antigravity',
		extensionPath: '/tmp/ext',
		workspaceFolders: [{ uri: Uri.file('/tmp/ws'), name: 'ws', index: 0 }],
		settings: {},
		language: 'en',
		webviewResourceBase: 'ggs://localhost/Google.google-antigravity/',
		state: { global: {}, workspace: {} }
	};
	return { api: createVscodeApi(ctx, bridge), requests, logs };
}

describe('Kimi & Antigravity VS Code API compatibility', () => {
	it('handles window.registerUriHandler without unsupported warnings', async () => {
		const { api, requests, logs } = makeApi();
		const received: { scheme: string; authority: string; path: string; query: string; raw: string }[] = [];
		const sub = api.window.registerUriHandler({
			handleUri: (uri: Uri) => {
				received.push({ scheme: uri.scheme, authority: uri.authority, path: uri.path, query: uri.query, raw: uri.toString(true) });
			}
		});
		expect(requests.some((r) => r.method === 'uriHandler.register')).toBe(true);
		const handled = await serveHostCall(api, 'uriHandler.handle', ['ggs://Google.google-antigravity/auth?code=abc']);
		expect(handled).toBe(true);
		expect(received).toEqual([{
			scheme: 'ggs',
			authority: 'Google.google-antigravity',
			path: '/auth',
			query: 'code=abc',
			raw: 'ggs://google.google-antigravity/auth?code=abc'
		}]);
		sub.dispose();
		expect(requests.some((r) => r.method === 'uriHandler.unregister')).toBe(true);
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('handles window.registerCustomEditorProvider for text and custom documents without warnings', async () => {
		const { api, requests, logs } = makeApi();
		let resolvedTextDoc: unknown = null;
		let resolvedPanelHtml = '';
		const sub1 = api.window.registerCustomEditorProvider('antigravity.artifactEditor', {
			resolveCustomTextEditor: (doc, panel) => {
				resolvedTextDoc = doc;
				(panel as { webview: { html: string } }).webview.html = '<h1>Artifact</h1>';
				resolvedPanelHtml = (panel as { webview: { html: string } }).webview.html;
			}
		});
		let customDisposed = false;
		const sub2 = api.window.registerCustomEditorProvider('jetski.settingsEditor', {
			openCustomDocument: (uri) => ({ uri, dispose: () => { customDisposed = true; } }),
			resolveCustomEditor: (_doc, panel) => {
				(panel as { webview: { html: string } }).webview.html = '<h1>Settings</h1>';
			}
		});
		expect(requests.some((r) => r.method === 'customEditor.register' && r.args[0] === 'antigravity.artifactEditor')).toBe(true);
		expect(requests.some((r) => r.method === 'customEditor.register' && r.args[0] === 'jetski.settingsEditor')).toBe(true);

		const ok1 = await serveHostCall(api, 'customEditor.open', ['antigravity.artifactEditor', Uri.file('/tmp/ws/plan.md')]);
		expect(ok1).toBe(true);
		expect((resolvedTextDoc as { getText: () => string }).getText()).toBe('hello world\n');
		expect(resolvedPanelHtml).toBe('<h1>Artifact</h1>');

		const ok2 = await serveHostCall(api, 'customEditor.open', ['jetski.settingsEditor', Uri.file('/tmp/ws/settings.json')]);
		expect(ok2).toBe(true);
		expect(customDisposed).toBe(false);

		sub1.dispose();
		sub2.dispose();
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('handles languages.registerCodeLensProvider including resolveCodeLens without warnings', async () => {
		const { api, requests, logs } = makeApi();
		const sub = api.languages.registerCodeLensProvider({ language: 'typescript' }, {
			provideCodeLenses: () => [new CodeLens(new Range(0, 0, 0, 10))],
			resolveCodeLens: (lens) => {
				(lens as CodeLens).command = { title: 'Run', command: 'antigravity.run', arguments: [1] };
				return lens;
			}
		});
		const reg = requests.find((r) => r.method === 'languages.registerCodeLens');
		expect(reg).toBeDefined();
		const id = (reg!.args[0] as { id: string }).id;
		const lenses = await serveHostCall(api, 'codeLens.run', [id, { path: '/tmp/ws/a.ts', languageId: 'typescript', text: 'const x = 1;' }]) as { command?: { title: string; command: string } }[];
		expect(lenses).toHaveLength(1);
		expect(lenses[0]!.command?.title).toBe('Run');
		expect(lenses[0]!.command?.command).toBe('antigravity.run');
		sub.dispose();
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('handles workspace.onWillSaveTextDocument with waitUntil edits without warnings', async () => {
		const { api, requests, logs } = makeApi();
		const sub = api.workspace.onWillSaveTextDocument((event) => {
			event.waitUntil(Promise.resolve([TextEdit.insert(new Range(0, 0, 0, 0).start, '// header\n')]));
		});
		expect(requests.some((r) => r.method === 'workspace.willSaveRegister')).toBe(true);
		const edits = await serveHostCall(api, 'document.willSave', ['/tmp/ws/a.ts', 'typescript', 'const a = 1;', 1]) as { startLine: number; newText: string }[];
		expect(edits).toEqual([{ startLine: 1, startCharacter: 0, endLine: 1, endCharacter: 0, newText: '// header\n' }]);
		sub.dispose();
		expect(requests.some((r) => r.method === 'workspace.willSaveUnregister')).toBe(true);
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});


	it('serializes WorkspaceConfiguration without leaking HostContext or HostBridge internals', () => {
		const bridge: HostBridge = { request: async () => undefined, registerCommandHandler: () => undefined };
		const ctx: HostContext = {
			extensionId: 'cweijan.vscode-office',
			extensionPath: "/Users/o'neil/.ggs/extensions/cweijan.vscode-office-4.2.3",
			workspaceFolders: [{ uri: Uri.file('/tmp/ws'), name: 'ws', index: 0 }],
			settings: { 'vscode-office.editorTheme': 'One Dark' },
			defaults: { 'vscode-office.editorTheme': 'Auto', 'vscode-office.editMode': 'wysiwyg', 'other.key': "don't leak" },
			language: 'en',
			webviewResourceBase: 'ggs://localhost/cweijan.vscode-office-4.2.3/',
			state: { global: {}, workspace: {} }
		};
		const api = createVscodeApi(ctx, bridge);
		const cfg = api.workspace.getConfiguration('vscode-office');
		expect(Object.keys(cfg).sort()).toEqual(['editMode', 'editorTheme']);
		const json = JSON.stringify({ route: 'excel', config: cfg });
		expect(json).not.toContain('extensionPath');
		expect(json).not.toContain("o'neil");
		expect(json).not.toContain("don't leak");
		expect(JSON.parse(json)).toEqual({ route: 'excel', config: { editorTheme: 'One Dark', editMode: 'wysiwyg' } });
	});


	it('matches file:-prefixed customEditor filenamePattern selectors and ignores remote schemes', () => {
		const extId = 'test.office-selector';
		applyContributions(extId, {
			customEditors: [
				{
					viewType: 'test.officeViewer',
					displayName: 'Office Viewer',
					selector: [
						{ filenamePattern: 'file:/**/*.docx' },
						{ filenamePattern: 'vscode-vfs:/**/*.docx' },
						{ filenamePattern: '*.xlsx' }
					]
				},
				{
					viewType: 'test.remoteOnly',
					displayName: 'Remote Only',
					selector: [{ filenamePattern: 'vscode-remote:/**/*.md' }]
				}
			]
		}, {}, () => undefined, () => true);
		try {
			expect(defaultCustomEditorForFile('/Users/nn/docs/report.docx')?.viewType).toBe('test.officeViewer');
			expect(defaultCustomEditorForFile('C:\\Users\\nn\\report.docx')?.viewType).toBe('test.officeViewer');
			expect(defaultCustomEditorForFile('/Users/nn/docs/sheet.xlsx')?.viewType).toBe('test.officeViewer');
			expect(matchingCustomEditors('/Users/nn/docs/readme.md').some((e) => e.viewType === 'test.remoteOnly')).toBe(false);
		} finally {
			removeContributions(extId);
		}
	});

	it('syncs EnvironmentVariableCollection mutations to the host without warnings', () => {
		const { api, requests, logs } = makeApi();
		api.__environment.replace('CLAUDE_CODE_SSE_PORT', '54321');
		api.__environment.append('PATH', ':/extra/bin');
		api.__environment.prepend('PATH', '/front/bin:');
		const envSets = requests.filter((r) => r.method === 'envCollection.set');
		expect(envSets).toHaveLength(3);
		expect(envSets[2]!.args[0]).toEqual([
			{ variable: 'CLAUDE_CODE_SSE_PORT', value: '54321', type: EnvironmentVariableMutatorType.Replace },
			{ variable: 'PATH', value: '/front/bin:', type: EnvironmentVariableMutatorType.Prepend }
		]);
		api.__environment.delete('CLAUDE_CODE_SSE_PORT');
		api.__environment.clear();
		const latest = requests.filter((r) => r.method === 'envCollection.set').at(-1);
		expect(latest!.args[0]).toEqual([]);
		expect(logs.filter((l) => l.level === 'warn')).toEqual([]);
	});

	it('handles languages.registerCodeActionsProvider including resolveCodeAction without warnings', async () => {
		const { api, requests, logs } = makeApi();
		const sub = api.languages.registerCodeActionsProvider({ language: 'typescript' }, {
			provideCodeActions: () => [
				new CodeAction('Fix with Claude', CodeActionKind.QuickFix),
				{ title: 'Ask Claude', command: 'claude-vscode.ask', arguments: ['selection'] }
			],
			resolveCodeAction: (action) => {
				(action as CodeAction).command = { title: 'Fix', command: 'claude-vscode.fix' };
				return action;
			}
		});
		const reg = requests.find((r) => r.method === 'languages.registerCodeAction');
		expect(reg).toBeDefined();
		const id = (reg!.args[0] as { id: string }).id;
		const actions = await serveHostCall(api, 'codeActions.run', [
			id,
			{ path: '/tmp/ws/a.ts', languageId: 'typescript', text: 'const x = 1;' },
			{ start: { line: 0, character: 0 }, end: { line: 0, character: 5 } }
		]) as { title: string; kind?: string; command?: { command: string } }[];
		expect(actions).toHaveLength(2);
		expect(actions[0]!.title).toBe('Fix with Claude');
		expect(actions[0]!.kind).toBe('quickfix');
		expect(actions[0]!.command?.command).toBe('claude-vscode.fix');
		expect(actions[1]!.command?.command).toBe('claude-vscode.ask');
		sub.dispose();
		expect(requests.some((r) => r.method === 'languages.unregisterCodeAction')).toBe(true);
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});


	it('createFileSystemWatcher fires create/delete/change with the batch kinds', async () => {
		const { api, logs } = makeApi();
		const events: string[] = [];
		const watcher = api.workspace.createFileSystemWatcher('**/*.rs');
		(watcher.onDidCreate as (cb: (u: unknown) => void) => unknown)((u) => events.push(`create:${(u as { fsPath: string }).fsPath}`));
		(watcher.onDidDelete as (cb: (u: unknown) => void) => unknown)((u) => events.push(`delete:${(u as { fsPath: string }).fsPath}`));
		(watcher.onDidChange as (cb: (u: unknown) => void) => unknown)((u) => events.push(`change:${(u as { fsPath: string }).fsPath}`));
		// The batch names its kinds (the OS watch's own classification): the creation and
		// the removal fire their own events, the plain write a change — never everything
		// collapsed into changes.
		api.handleHostEvent({ event: 'fsChanged', fs: { root: '/tmp/ws', paths: ['src/gone.rs', 'src/main.rs', 'src/new.rs'], created: ['src/new.rs'], deleted: ['src/gone.rs'], gitChanged: false, truncated: false } });
		// The batch coalesces and sorts its paths, so the events walk it in that order —
		// the kinds are what the assertion reads, not the arrival order.
		expect([...events].sort()).toEqual([
			'change:/tmp/ws/src/main.rs',
			'create:/tmp/ws/src/new.rs',
			'delete:/tmp/ws/src/gone.rs'
		]);
		watcher.dispose();
		expect(logs.filter((l) => l.message.includes('creations and deletions'))).toEqual([]);
	});
});
