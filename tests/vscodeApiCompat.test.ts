import { beforeEach, describe, expect, it } from 'vitest';
import { CodeAction, CodeActionKind, CodeLens, EnvironmentVariableMutatorType, Range, TextEdit, Uri, createVscodeApi, serveHostCall, setUriPlatform, type HostBridge, type HostContext } from '../src/hosts/vscodeApi';
import { probeVscodeNamespace } from '../src/hosts/vscodeNamespaceProbe';
import { escapeDataJsonAttributes } from '../src/features/extensions/host/webviews';
import { applyContributions, defaultCustomEditorForFile, matchingCustomEditors, removeContributions } from '../src/features/extensions/contributions';

// `Uri.fsPath` follows the host platform (VS Code's rule) and the fixture paths are POSIX:
// the suite pins that spelling so the watcher's Uris read the same on every OS — the
// default answers the native separators, and on Windows `\tmp\ws\…` failed the batch test.
beforeEach(() => setUriPlatform('linux'));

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
	return { api: createVscodeApi(ctx, bridge), requests, logs, ctx };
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

	it('handles comments.createCommentController statefully without warnings', () => {
		const { api, logs } = makeApi();
		const ctrl = (api.comments as {
			createCommentController: (id: string, label: string) => {
				id: string;
				label: string;
				createCommentThread: (uri: Uri, range: Range, comments: unknown[]) => { canReply: boolean; dispose: () => void };
				dispose: () => void;
			};
		}).createCommentController('antigravity-comments', 'Antigravity');
		expect(ctrl.id).toBe('antigravity-comments');
		const thread = ctrl.createCommentThread(Uri.file('/tmp/ws/a.ts'), new Range(0, 0, 0, 1), [{ body: 'note' }]);
		expect(thread.canReply).toBe(true);
		ctrl.dispose();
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

	it('escapes apostrophes inside single-quoted JSON data-* attributes', () => {
		const html = `<meta id="office-configs" data-config='{"title":"Bob's Report","route":"excel"}'>`;
		const escaped = escapeDataJsonAttributes(html);
		expect(escaped).toBe(`<meta id="office-configs" data-config='{"title":"Bob&#39;s Report","route":"excel"}'>`);

		const selfClosing = `<meta data-config='{"name":"it's"}' id="office-configs" />`;
		expect(escapeDataJsonAttributes(selfClosing)).toBe(`<meta data-config='{"name":"it&#39;s"}' id="office-configs" />`);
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

	it('treats vscode.process as an interop check without logging an unsupported API warning', () => {
		const { api, logs } = makeApi();
		const probed = probeVscodeNamespace(api) as Record<string, unknown>;
		expect(probed['process']).toBeUndefined();
		expect('process' in probed).toBe(false);
		expect(logs.filter((l) => l.message.includes('vscode.process'))).toEqual([]);
	});

	it('exposes VS Code runtime identity on vscode.env and vscode.version', () => {
		const { api } = makeApi();
		expect(api.env.appName).toBe('Visual Studio Code');
		expect(api.env.appVersion).toBe('1.106.0');
		expect(api.env.uriScheme).toBe('vscode');
		expect(api.version).toBe('1.106.0');
	});
});

describe('VS Code parity implementations for formerly degraded APIs', () => {
	it('implements lm tool registry, invokeTool, and chat model providers without warnings', async () => {
		const { api, logs } = makeApi();
		const lm = api.lm as {
			registerTool: (name: string, tool: { invoke: (opts: { input: { x: number } }) => unknown }) => { dispose(): void };
			tools: readonly { name: string }[];
			invokeTool: (name: string, opts: unknown) => Promise<unknown>;
			registerChatModelProvider: (id: string, provider: unknown) => { dispose(): void };
			selectChatModels: (selector?: { vendor?: string; family?: string }) => Promise<{ id: string; sendRequest: (msgs: unknown[]) => Promise<{ text: AsyncIterable<string> }> }[]>;
			onDidChangeChatModels: (listener: () => void) => { dispose(): void };
		};
		let modelChanges = 0;
		lm.onDidChangeChatModels(() => { modelChanges += 1; });

		const toolSub = lm.registerTool('calc', { invoke: (opts) => ({ result: opts.input.x * 2 }) });
		expect(lm.tools.map((t) => t.name)).toEqual(['calc']);
		expect(await lm.invokeTool('calc', { input: { x: 21 } })).toEqual({ result: 42 });
		toolSub.dispose();
		expect(lm.tools).toEqual([]);

		const providerSub = lm.registerChatModelProvider('acme', {
			provideLanguageModelChatInformation: () => [{ id: 'acme-1', name: 'Acme 1', family: 'fast', version: '1.0' }],
			provideLanguageModelChatResponse: (_m: unknown, _msgs: unknown, _opts: unknown, progress: { report: (v: unknown) => void }) => {
				progress.report({ value: 'hello ' });
				progress.report({ value: 'world' });
			}
		});
		expect(modelChanges).toBe(1);
		const models = await lm.selectChatModels({ vendor: 'acme', family: 'fast' });
		expect(models).toHaveLength(1);
		const res = await models[0]!.sendRequest([]);
		let out = '';
		for await (const chunk of res.text) out += chunk;
		expect(out).toBe('hello world');
		providerSub.dispose();
		expect(modelChanges).toBe(2);
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('implements tasks.executeTask (ShellExecution & CustomExecution), taskExecutions, and workspace.registerTaskProvider', async () => {
		const { api, requests, logs } = makeApi();
		const tasks = api.tasks as {
			executeTask: (task: unknown) => Promise<{ task: unknown; terminate: () => void }>;
			fetchTasks: (filter?: { type?: string }) => Promise<unknown[]>;
			taskExecutions: readonly unknown[];
			onDidStartTask: (cb: (e: unknown) => void) => { dispose(): void };
			onDidEndTask: (cb: (e: unknown) => void) => { dispose(): void };
			onDidEndTaskProcess: (cb: (e: { exitCode?: number }) => void) => { dispose(): void };
		};
		const events: string[] = [];
		tasks.onDidStartTask(() => events.push('start'));
		tasks.onDidEndTask(() => events.push('end'));
		tasks.onDidEndTaskProcess((e) => events.push(`exit:${e.exitCode}`));

		// workspace.registerTaskProvider delegates to tasks.registerTaskProvider.
		const wsReg = api.workspace.registerTaskProvider('demo', {
			provideTasks: () => [new api.Task({ type: 'demo' }, api.TaskScope.Workspace, 'build', 'demo', new api.ShellExecution('npm run build'))]
		});
		const fetched = await tasks.fetchTasks({ type: 'demo' });
		expect(fetched).toHaveLength(1);
		const shellExec = await tasks.executeTask(fetched[0]);
		// The task runs in a terminal of its own: the create answers a session id and the
		// command is written into THAT session (never the active terminal hijacked). The
		// write is invoked before executeTask settles (the create resolved inside it).
		expect(requests.some((r) => r.method === 'terminal.write' && r.args[1] === 'npm run build')).toBe(true);
		const taskCreate = requests.find((r) => r.method === 'terminal.create' && (r.args[0] as { name?: string }).name === 'Task: build');
		expect(taskCreate).toBeTruthy();
		expect(requests.some((r) => r.method === 'terminal.send')).toBe(false);
		expect(tasks.taskExecutions).toHaveLength(1);
		shellExec.terminate();
		expect(tasks.taskExecutions).toHaveLength(0);
		wsReg.dispose();

		// CustomExecution drives Pseudoterminal open/write/close lifecycle.
		const closeEmitter = new api.EventEmitter<number>();
		const writeEmitter = new api.EventEmitter<string>();
		const customTask = new api.Task({ type: 'custom' }, api.TaskScope.Workspace, 'custom', 'demo', new api.CustomExecution(async () => ({
			onDidWrite: writeEmitter.event,
			onDidClose: closeEmitter.event,
			open: () => { writeEmitter.fire('ok\n'); closeEmitter.fire(0); },
			close: () => undefined
		})));
		await tasks.executeTask(customTask);
		expect(events).toEqual(['start', 'exit:undefined', 'end', 'start', 'exit:0', 'end']);
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('implements debug providers, startDebugging/stopDebugging, activeDebugSession, and inline adapter events', async () => {
		const { api, logs } = makeApi();
		const debug = api.debug as {
			activeDebugSession: { id: string; type: string; name: string; configuration: Record<string, unknown>; customRequest: (cmd: string, args?: unknown) => Promise<unknown> } | undefined;
			registerDebugConfigurationProvider: (type: string, provider: unknown) => { dispose(): void };
			registerDebugAdapterDescriptorFactory: (type: string, factory: unknown) => { dispose(): void };
			startDebugging: (folder: unknown, config: Record<string, unknown>) => Promise<boolean>;
			stopDebugging: (session?: unknown) => Promise<void>;
			onDidStartDebugSession: (cb: (s: unknown) => void) => { dispose(): void };
			onDidTerminateDebugSession: (cb: (s: unknown) => void) => { dispose(): void };
			onDidReceiveDebugSessionCustomEvent: (cb: (e: { event: string; body?: unknown }) => void) => { dispose(): void };
		};
		const started: unknown[] = [];
		const terminated: unknown[] = [];
		const customEvents: { event: string; body?: unknown }[] = [];
		debug.onDidStartDebugSession((s) => started.push(s));
		debug.onDidTerminateDebugSession((s) => terminated.push(s));
		debug.onDidReceiveDebugSessionCustomEvent((e) => customEvents.push(e));

		const cfgSub = debug.registerDebugConfigurationProvider('node', {
			resolveDebugConfiguration: (_folder: unknown, config: Record<string, unknown>) => ({ ...config, resolved: true })
		});
		const msgEmitter = new api.EventEmitter<unknown>();
		const adapterSub = debug.registerDebugAdapterDescriptorFactory('node', {
			createDebugAdapterDescriptor: () => new api.DebugAdapterInlineImplementation({
				onDidSendMessage: msgEmitter.event,
				handleMessage: (msg: { command?: string }) => {
					if (msg.command === 'ping') msgEmitter.fire({ type: 'event', event: 'pong', body: { ok: true } });
				},
				dispose: () => msgEmitter.dispose()
			})
		});

		expect(await debug.startDebugging(undefined, { type: 'node', name: 'Launch', request: 'launch' })).toBe(true);
		expect(started).toHaveLength(1);
		expect(debug.activeDebugSession?.configuration.resolved).toBe(true);
		await debug.activeDebugSession!.customRequest('ping');
		expect(customEvents).toEqual([{ session: debug.activeDebugSession, event: 'pong', body: { ok: true } }]);

		await debug.stopDebugging(debug.activeDebugSession);
		expect(terminated).toHaveLength(1);
		expect(debug.activeDebugSession).toBeUndefined();
		cfgSub.dispose();
		adapterSub.dispose();
		expect(logs.filter((l) => l.message.includes('unsupported API'))).toEqual([]);
	});

	it('a source control accepts the groups a provider assigns it', () => {
		const { api } = makeApi();
		type Group = { id: string; resourceStates: unknown[]; dispose: () => void };
		const scm = api.scm as unknown as { createSourceControl: (id: string, label: string) => { resourceGroups: Group[]; createResourceGroup: (id: string, label: string) => Group; count: number; dispose: () => void } };
		const sc = scm.createSourceControl('git', 'Git');
		const changes = sc.createResourceGroup('changes', 'Changes');
		const staged = sc.createResourceGroup('index', 'Staged');
		changes.resourceStates = ['a.ts', 'b.ts'];
		// The Git extension's own shape: the provider sets the groups it shows. An
		// accessor with no setter threw on the assignment (strict code) or dropped it.
		sc.resourceGroups = [changes];
		expect(sc.resourceGroups.map((group) => group.id)).toEqual(['changes']);
		expect(sc.count).toBe(2);
		sc.resourceGroups = [staged, changes];
		expect(sc.resourceGroups.map((group) => group.id).sort()).toEqual(['changes', 'index']);
		sc.dispose();
	});

	it('implements tests, scm, chat, notebooks, pty terminal, updateWorkspaceFolders, saveAs, and language features without warnings', async () => {
		const { api, requests, logs } = makeApi();

		// Tests API
		const tests = api.tests as { createTestController: (id: string, label: string) => Record<string, unknown> };
		const ctrl = tests.createTestController('t1', 'Suite') as {
			createTestItem: (id: string, label: string) => Record<string, unknown>;
			items: { add: (item: Record<string, unknown>) => void; size: number };
			createRunProfile: (label: string, kind: number, handler: () => void, isDefault?: boolean) => { isDefault: boolean; onDidChangeDefault: (cb: (v: boolean) => void) => void; dispose: () => void };
			createTestRun: (req: unknown) => { passed: (item: unknown) => void; onDidDispose: (cb: () => void) => void; end: () => void };
			dispose: () => void;
		};
		const item = ctrl.createTestItem('case1', 'Case 1');
		ctrl.items.add(item);
		expect(ctrl.items.size).toBe(1);
		const profile = ctrl.createRunProfile('Run', 1, () => undefined, false);
		let defaultChangedTo: boolean | null = null;
		profile.onDidChangeDefault((v) => { defaultChangedTo = v; });
		profile.isDefault = true;
		expect(defaultChangedTo).toBe(true);
		const run = ctrl.createTestRun(new api.TestRunRequest());
		let runDisposed = false;
		run.onDidDispose(() => { runDisposed = true; });
		run.passed(item);
		run.end();
		expect(runDisposed).toBe(true);
		ctrl.dispose();

		// SCM + Chat
		const scm = api.scm as { createSourceControl: (id: string, label: string) => { inputBox: { value: string }; createResourceGroup: (id: string, label: string) => { dispose: () => void }; dispose: () => void }; inputBox: { value: string } };
		const sc = scm.createSourceControl('git', 'Git');
		sc.inputBox.value = 'feat: parity';
		expect(scm.inputBox.value).toBe('feat: parity');
		sc.createResourceGroup('changes', 'Changes').dispose();
		sc.dispose();

		const chat = api.chat as { createChatParticipant: (id: string) => { id: string; dispose: () => void } };
		const participant = chat.createChatParticipant('assistant');
		expect(participant.id).toBe('assistant');
		participant.dispose();

		// Notebooks API + workspace.openNotebookDocument + window.showNotebookDocument
		const serSub = api.workspace.registerNotebookSerializer('my-nb', {
			deserializeNotebook: () => new api.NotebookData([new api.NotebookCellData(2, 'print(1)', 'python')])
		});
		const nbDoc = await api.workspace.openNotebookDocument('my-nb', { cells: [new api.NotebookCellData(2, '1 + 1', 'python')] });
		const nbEditor = await api.window.showNotebookDocument(nbDoc);
		expect(api.window.activeNotebookEditor).toBe(nbEditor);
		expect(api.workspace.notebookDocuments).toContain(nbDoc);
		const nbCtrl = (api.notebooks as { createNotebookController: (id: string, type: string, label: string) => { createNotebookCellExecution: (cell: Record<string, unknown>) => { start: () => void; replaceOutput: (out: unknown) => Promise<void>; end: (ok: boolean) => void }; dispose: () => void } }).createNotebookController('c1', 'my-nb', 'Python');
		const cell = (nbDoc.cellAt as (i: number) => Record<string, unknown>)(0);
		const cellExec = nbCtrl.createNotebookCellExecution(cell);
		cellExec.start();
		await cellExec.replaceOutput([new api.NotebookCellOutput([api.NotebookCellOutputItem.text('2')])]);
		cellExec.end(true);
		expect((cell.outputs as unknown[]).length).toBe(1);
		nbCtrl.dispose();
		serSub.dispose();

		// Pseudoterminal (`window.createTerminal({ pty })`)
		const ptyInput: string[] = [];
		const ptyClose = new api.EventEmitter<number>();
		const ptyTerm = api.window.createTerminal({
			name: 'Custom PTY',
			pty: {
				onDidClose: ptyClose.event,
				open: () => undefined,
				close: () => undefined,
				handleInput: (data: string) => ptyInput.push(data)
			}
		});
		(ptyTerm.sendText as (t: string) => void)('echo hi');
		expect(ptyInput).toEqual(['echo hi\r']);
		ptyClose.fire(0);
		expect(ptyTerm.exitStatus).toEqual({ code: 0, reason: 2 });

		// workspace.updateWorkspaceFolders
		let folderEvents = 0;
		api.workspace.onDidChangeWorkspaceFolders(() => { folderEvents += 1; });
		expect(api.workspace.updateWorkspaceFolders(1, 0, { uri: Uri.file('/tmp/ws2'), name: 'ws2' })).toBe(true);
		expect(api.workspace.workspaceFolders).toHaveLength(2);
		expect(folderEvents).toBe(1);

		// Language feature registrations & LanguageStatusItem
		const inlaySub = api.languages.registerInlayHintsProvider('typescript', {});
		const statusItem = api.languages.createLanguageStatusItem('ts-status', 'typescript');
		statusItem.text = 'Ready';
		inlaySub.dispose();
		statusItem.dispose();

		// TextEditor.hide() + setEndOfLine
		api.handleHostEvent({ event: 'activeEditorChanged', editor: { path: '/tmp/ws/a.ts', languageId: 'typescript', text: 'a\nb', line: 1, column: 1 } });
		await api.window.activeTextEditor!.edit((builder: { setEndOfLine: (eol: number) => void }) => builder.setEndOfLine(api.EndOfLine.CRLF));
		expect(requests.some((r) => r.method === 'editor.applyEdits')).toBe(true);
		(api.window.activeTextEditor!.hide as () => void)();
		expect(requests.some((r) => r.method === 'tabs.close')).toBe(true);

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

	it('dispatches custom-scheme workspace.fs to registered FileSystemProvider', async () => {
		const { api } = makeApi();
		const bytes = new TextEncoder().encode('vfs-data');
		const sub = api.workspace.registerFileSystemProvider('memfs', {
			readFile: async () => bytes,
			stat: async () => ({ type: 1, ctime: 1, mtime: 2, size: bytes.length }),
			readDirectory: async () => [['a.txt', 1]] as [string, number][]
		});
		const uri = Uri.from({ scheme: 'memfs', path: '/a.txt' });
		expect(await api.workspace.fs.readFile(uri)).toEqual(bytes);
		expect(await api.workspace.fs.stat(uri)).toEqual({ type: 1, ctime: 1, mtime: 2, size: bytes.length });
		expect(await api.workspace.fs.readDirectory(Uri.from({ scheme: 'memfs', path: '/' }))).toEqual([['a.txt', 1]]);
		sub.dispose();
	});

	it('gates createFileSystemWatcher ignoreCreate/ignoreDelete/ignoreChange independently', () => {
		const { api } = makeApi();
		const events: string[] = [];
		const watcher = api.workspace.createFileSystemWatcher('**/*.rs', false, true, false);
		(watcher.onDidCreate as (cb: (u: unknown) => void) => unknown)((u) => events.push(`create:${(u as { fsPath: string }).fsPath}`));
		(watcher.onDidDelete as (cb: (u: unknown) => void) => unknown)((u) => events.push(`delete:${(u as { fsPath: string }).fsPath}`));
		(watcher.onDidChange as (cb: (u: unknown) => void) => unknown)((u) => events.push(`change:${(u as { fsPath: string }).fsPath}`));
		api.handleHostEvent({ event: 'fsChanged', fs: { root: '/tmp/ws', paths: ['src/gone.rs', 'src/main.rs', 'src/new.rs'], created: ['src/new.rs'], deleted: ['src/gone.rs'], gitChanged: false, truncated: false } });
		expect([...events].sort()).toEqual([
			'create:/tmp/ws/src/new.rs',
			'delete:/tmp/ws/src/gone.rs'
		]);
		watcher.dispose();
	});

	it('clears Uri query and fragment on explicit null, replaces DiagnosticCollection.set(entries), and updates env.language dynamically', () => {
		const { api, ctx } = makeApi();
		const base = Uri.parse('file:///tmp/a.ts?foo=1#bar');
		const cleared = base.with({ query: null, fragment: null });
		expect(cleared.query).toBe('');
		expect(cleared.fragment).toBe('');

		const collection = api.languages.createDiagnosticCollection('lint');
		const target = Uri.file('/tmp/a.ts');
		const d1 = { range: new Range(0, 0, 0, 1), message: 'first', severity: 0 };
		const d2 = { range: new Range(1, 0, 1, 2), message: 'second', severity: 1 };
		collection.set([[target, [d1]]]);
		expect(collection.get(target)).toEqual([d1]);
		collection.set([[target, [d2]]]);
		expect(collection.get(target)).toEqual([d2]);
		collection.dispose();

		expect(api.env.language).toBe('en');
		ctx.language = 'zh-cn';
		expect(api.env.language).toBe('zh-cn');
	});
});
