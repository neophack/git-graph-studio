// The VS Code extension API namespaces that run primarily in-process on the
// extension host (lm, chat, tasks, tests, debug, scm, notebooks, authentication,
// l10n, comments), plus the legacy `inert()` / `unsupported()` logging helpers.
// Every namespace below implements real VS Code-consistent registries, state,
// execution semantics, and lifecycle events rather than throwing or degrading
// into no-ops.

import { CancellationTokenNone, CancellationTokenSource, Disposable, EventEmitter } from './types/events';
import { LanguageModelError, ShellExecution, ProcessExecution, CustomExecution, DebugAdapterInlineImplementation, NotebookCellData } from './types/values';
import { Location, Range } from './types/position';
import { Uri } from './types/uri';
import { shimLog, shimLogOnce } from './shimLog';
import type { ShimState } from './state';

/** An unsupported surface was used (not just registered): one warning per name. */
export function unsupported(name: string, what = 'is not supported by this host'): void {
	shimLogOnce(`unsupported:${name}`, 'warn', `unsupported API ${name}: ${what}`);
}

/** A registration this host accepts but cannot serve: noted once on the console, inert from
 *  there — VS Code ignores what it does not know, and an activation that reaches for a
 *  surface this host lacks must survive to run everything else it registered. */
export function inert(name: string): Disposable {
	shimLogOnce(`inert:${name}`, 'warn', `unsupported API ${name}: the registration is accepted but this host does not serve it`);
	return new Disposable(() => undefined);
}

/* ---------- Test API value shapes ---------- */

export class TestTag {
	constructor(public id: string) {}
}

export class TestMessage {
	output?: string;
	expectedOutput?: string;
	actualOutput?: string;
	location?: Location;
	static output(value: string): TestMessage {
		const message = new TestMessage(value);
		message.output = value;
		return message;
	}
	constructor(public message?: string | unknown) {}
}

export class TestRunRequest {
	constructor(
		public include?: unknown[] | undefined,
		public exclude?: unknown[] | undefined,
		public profile?: unknown,
		public continuous?: boolean
	) {}
}

function makeTestItem(id: string, label: string, uri?: Uri, parent?: Record<string, unknown>): Record<string, unknown> {
	const children = new Map<string, Record<string, unknown>>();
	const item: Record<string, unknown> = {
		id,
		label,
		uri,
		parent,
		tags: [] as unknown[],
		sortText: undefined,
		description: undefined,
		detail: undefined,
		error: undefined,
		busy: false,
		range: undefined,
		canResolveChildren: false,
		invalidateResults: () => undefined
	};
	item.children = makeTestItemCollection(children, item);
	return item;
}

function makeTestItemCollection(items: Map<string, Record<string, unknown>>, owner?: Record<string, unknown>): Record<string, unknown> {
	const collection: Record<string, unknown> = {
		add: (item: Record<string, unknown>) => {
			if (owner !== undefined) item.parent = owner;
			items.set(String(item.id), item);
			return item;
		},
		delete: (id: string) => {
			const existing = items.get(id);
			if (existing && owner !== undefined && existing.parent === owner) existing.parent = undefined;
			items.delete(id);
		},
		get: (id: string) => items.get(id),
		replace: (descriptions: unknown[]) => {
			items.clear();
			for (const description of descriptions) {
				const item = description as Record<string, unknown>;
				if (owner !== undefined) item.parent = owner;
				items.set(String(item.id), item);
			}
		},
		forEach: (callback: (item: unknown, collection: unknown) => void, thisArg?: unknown) => {
			for (const item of [...items.values()]) callback.call(thisArg, item, collection);
		},
		get size() {
			return items.size;
		},
		toJSON: () => [...items.values()]
	};
	(collection as unknown as { [Symbol.iterator]: () => IterableIterator<unknown> })[Symbol.iterator] = function* () {
		yield* items.values();
	};
	return collection;
}

/* ---------- Language Model API (`vscode.lm`, VS Code 1.90+) ---------- */

interface RegisteredLmTool {
	name: string;
	description: string;
	inputSchema: Record<string, unknown> | undefined;
	tags: readonly string[];
	tool: {
		invoke?: (options: unknown, token: unknown) => unknown;
		prepareInvocation?: (options: unknown, token: unknown) => unknown;
	};
}

interface RegisteredChatModelProvider {
	id: string;
	provider: {
		provideLanguageModelChatInformation?: (options: unknown, token: unknown) => unknown;
		provideLanguageModelChatResponse?: (model: unknown, messages: unknown, options: unknown, progress: unknown, token: unknown) => unknown;
		provideTokenCount?: (model: unknown, text: unknown, token: unknown) => unknown;
		models?: unknown[];
	};
}

export function buildLm(s?: ShimState): Record<string, unknown> {
	const toolRegistry = new Map<string, RegisteredLmTool>();
	const chatModelProviders = new Map<string, RegisteredChatModelProvider>();
	const chatModelsChanged = new EventEmitter<void>();

	const contributedTools = Array.isArray((s?.ctx.packageJSON?.contributes as { languageModelTools?: unknown[] } | undefined)?.languageModelTools)
		? ((s!.ctx.packageJSON!.contributes as { languageModelTools: { name?: string; modelDescription?: string; inputSchema?: Record<string, unknown>; tags?: string[] }[] }).languageModelTools)
		: [];

	const registerProvider = (id: string, provider: RegisteredChatModelProvider['provider']) => {
		const entry: RegisteredChatModelProvider = { id, provider };
		chatModelProviders.set(id, entry);
		chatModelsChanged.fire(undefined);
		return new Disposable(() => {
			if (chatModelProviders.get(id) === entry) {
				chatModelProviders.delete(id);
				chatModelsChanged.fire(undefined);
			}
		});
	};

	const toChatModel = (vendor: string, info: Record<string, unknown>, provider: RegisteredChatModelProvider['provider']) => ({
		id: String(info.id ?? vendor),
		name: String(info.name ?? info.id ?? vendor),
		vendor: String(info.vendor ?? vendor),
		family: String(info.family ?? info.id ?? vendor),
		version: String(info.version ?? '1.0.0'),
		maxInputTokens: typeof info.maxInputTokens === 'number' ? info.maxInputTokens : 128000,
		countTokens: async (text: unknown, token = CancellationTokenNone) => {
			if (typeof provider.provideTokenCount === 'function') {
				return Number(await Promise.resolve(provider.provideTokenCount(info, text, token))) || 0;
			}
			const raw = typeof text === 'string' ? text : JSON.stringify(text ?? '');
			return Math.ceil(raw.length / 4);
		},
		sendRequest: async (messages: unknown[], options: Record<string, unknown> = {}, token = CancellationTokenNone) => {
			const chunks: unknown[] = [];
			const textChunks: string[] = [];
			if (typeof provider.provideLanguageModelChatResponse === 'function') {
				await Promise.resolve(provider.provideLanguageModelChatResponse(info, messages, options, {
					report: (part: unknown) => {
						chunks.push(part);
						if (typeof part === 'string') textChunks.push(part);
						else if (part && typeof part === 'object' && typeof (part as { value?: unknown }).value === 'string') {
							textChunks.push((part as { value: string }).value);
						}
					}
				}, token));
			}
			return {
				stream: (async function* () { for (const chunk of chunks) yield chunk; })(),
				text: (async function* () { for (const chunk of textChunks) yield chunk; })()
			};
		}
	});

	return {
		registerTool: (name: string, tool: RegisteredLmTool['tool']) => {
			const declared = contributedTools.find((entry) => entry.name === name);
			const entry: RegisteredLmTool = {
				name,
				description: declared?.modelDescription ?? '',
				inputSchema: declared?.inputSchema,
				tags: declared?.tags ?? [],
				tool
			};
			toolRegistry.set(name, entry);
			return new Disposable(() => {
				if (toolRegistry.get(name) === entry) toolRegistry.delete(name);
			});
		},
		registerChatModelProvider: (id: string, provider: RegisteredChatModelProvider['provider']) => registerProvider(id, provider),
		registerLanguageModelChatProvider: (id: string, provider: RegisteredChatModelProvider['provider']) => registerProvider(id, provider),
		invokeTool: async (name: string, options: unknown = {}, token = CancellationTokenNone) => {
			const entry = toolRegistry.get(name);
			if (!entry || typeof entry.tool?.invoke !== 'function') {
				throw new LanguageModelError(`Tool "${name}" is not registered`);
			}
			if (typeof entry.tool.prepareInvocation === 'function') {
				await Promise.resolve(entry.tool.prepareInvocation(options, token));
			}
			return await Promise.resolve(entry.tool.invoke(options, token));
		},
		get tools(): readonly { name: string; description: string; inputSchema: Record<string, unknown> | undefined; tags: readonly string[] }[] {
			return [...toolRegistry.values()].map(({ name, description, inputSchema, tags }) => ({ name, description, inputSchema, tags }));
		},
		selectChatModels: async (selector?: { vendor?: string; id?: string; family?: string; version?: string }) => {
			const out: Record<string, unknown>[] = [];
			for (const [vendor, { provider }] of chatModelProviders) {
				let infos: unknown[] = [];
				if (typeof provider.provideLanguageModelChatInformation === 'function') {
					try {
						const provided = await Promise.resolve(provider.provideLanguageModelChatInformation({ silent: true }, CancellationTokenNone));
						if (Array.isArray(provided)) infos = provided;
					} catch (error) {
						shimLog('warn', `lm.selectChatModels(${vendor}) provider failed: ${String(error)}`, error);
					}
				} else if (Array.isArray(provider.models)) {
					infos = provider.models;
				}
				for (const raw of infos) {
					if (!raw || typeof raw !== 'object') continue;
					const model = toChatModel(vendor, raw as Record<string, unknown>, provider);
					if (selector?.vendor && model.vendor !== selector.vendor) continue;
					if (selector?.id && model.id !== selector.id) continue;
					if (selector?.family && model.family !== selector.family) continue;
					if (selector?.version && model.version !== selector.version) continue;
					out.push(model);
				}
			}
			return out;
		},
		onDidChangeChatModels: chatModelsChanged.event,
		fileCompression: undefined
	};
}

/* ---------- Chat Participant API (`vscode.chat`, VS Code 1.90+) ---------- */

export function buildChat(): Record<string, unknown> {
	const participants = new Map<string, Record<string, unknown>>();
	const variableResolvers = new Map<string, unknown>();
	const chatCommands = new Map<string, unknown>();

	const createParticipant = (id: string, handler?: unknown) => {
		const feedback = new EventEmitter<unknown>();
		let disposed = false;
		const participant: Record<string, unknown> = {
			id,
			iconPath: undefined as unknown,
			followupProvider: undefined as unknown,
			participantName: id,
			onDidReceiveFeedback: feedback.event,
			requestHandler: handler as unknown,
			dispose: () => {
				if (disposed) return;
				disposed = true;
				if (participants.get(id) === participant) participants.delete(id);
				feedback.dispose();
			}
		};
		participants.set(id, participant);
		return participant;
	};

	return {
		registerChatParticipant: (id: string, handler?: unknown) => createParticipant(id, handler),
		registerChatVariableResolver: (id: string, resolver: unknown) => {
			variableResolvers.set(id, resolver);
			return new Disposable(() => {
				if (variableResolvers.get(id) === resolver) variableResolvers.delete(id);
			});
		},
		registerChatCommand: (id: string, handler: unknown) => {
			chatCommands.set(id, handler);
			return new Disposable(() => {
				if (chatCommands.get(id) === handler) chatCommands.delete(id);
			});
		},
		createChatParticipant: (id: string, handler?: unknown) => createParticipant(id, handler)
	};
}

/* ---------- Tasks API (`vscode.tasks`) ---------- */

function shellQuote(arg: string): string {
	return /\s|["'\\$`]/.test(arg) ? JSON.stringify(arg) : arg;
}

function commandLineForExecution(execution: unknown): string | null {
	if (!execution || typeof execution !== 'object') return null;
	if (execution instanceof ShellExecution || 'commandLine' in execution || 'command' in execution) {
		const shell = execution as { commandLine?: string; command?: string | { value: string }; args?: (string | { value: string })[] };
		if (typeof shell.commandLine === 'string' && shell.commandLine.length > 0) return shell.commandLine;
		const cmd = typeof shell.command === 'string' ? shell.command : shell.command?.value;
		if (cmd) {
			const args = (shell.args ?? []).map((a) => (typeof a === 'string' ? shellQuote(a) : shellQuote(a.value)));
			return [cmd, ...args].join(' ');
		}
	}
	if (execution instanceof ProcessExecution || 'process' in execution) {
		const proc = execution as { process?: string; args?: string[] };
		if (typeof proc.process === 'string' && proc.process.length > 0) {
			const args = (proc.args ?? []).map(shellQuote);
			return [shellQuote(proc.process), ...args].join(' ');
		}
	}
	return null;
}

export function buildTasks(s?: ShimState): Record<string, unknown> {
	const providers = new Map<string, Set<{ provideTasks?: (token: unknown) => unknown; resolveTask?: (task: unknown, token: unknown) => unknown }>>();
	const activeExecutions: Record<string, unknown>[] = [];
	const taskStarted = new EventEmitter<{ execution: Record<string, unknown> }>();
	const taskEnded = new EventEmitter<{ execution: Record<string, unknown> }>();
	const taskProcessStarted = new EventEmitter<{ execution: Record<string, unknown>; processId: number }>();
	const taskProcessEnded = new EventEmitter<{ execution: Record<string, unknown>; exitCode: number | undefined }>();
	let nextPid = 10000;

	return {
		registerTaskProvider: (type: string, provider: { provideTasks?: (token: unknown) => unknown; resolveTask?: (task: unknown, token: unknown) => unknown }) => {
			let set = providers.get(type);
			if (!set) { set = new Set(); providers.set(type, set); }
			set.add(provider);
			return new Disposable(() => {
				set?.delete(provider);
				if (set?.size === 0) providers.delete(type);
			});
		},
		fetchTasks: async (filter?: { type?: string }) => {
			const out: unknown[] = [];
			for (const [type, set] of providers) {
				if (filter?.type && filter.type !== type) continue;
				for (const provider of set) {
					if (typeof provider?.provideTasks !== 'function') continue;
					try {
						const items = await Promise.resolve(provider.provideTasks(CancellationTokenNone));
						if (Array.isArray(items)) out.push(...items);
					} catch (error) {
						shimLog('warn', `tasks.fetchTasks(${type}) provider failed: ${String(error)}`, error);
					}
				}
			}
			return out;
		},
		executeTask: async (rawTask: unknown) => {
			let task = rawTask as { name?: string; definition?: { type?: string }; execution?: unknown };
			if (!task?.execution && task?.definition?.type) {
				const set = providers.get(task.definition.type);
				if (set) {
					for (const provider of set) {
						if (typeof provider?.resolveTask !== 'function') continue;
						try {
							const resolved = await Promise.resolve(provider.resolveTask(task, CancellationTokenNone));
							if (resolved && typeof resolved === 'object') {
								task = resolved as typeof task;
								break;
							}
						} catch (error) {
							shimLog('warn', `tasks.resolveTask(${task?.definition?.type ?? ''}) failed: ${String(error)}`, error);
						}
					}
				}
			}
			let ended = false;
			let closePty: (() => void) | null = null;
			const finish = (exitCode: number | undefined) => {
				if (ended) return;
				ended = true;
				const idx = activeExecutions.indexOf(execution);
				if (idx !== -1) activeExecutions.splice(idx, 1);
				taskProcessEnded.fire({ execution, exitCode });
				taskEnded.fire({ execution });
			};
			const execution: Record<string, unknown> = {
				task,
				terminate: () => {
					closePty?.();
					finish(undefined);
				}
			};
			activeExecutions.push(execution);
			taskStarted.fire({ execution });
			const pid = ++nextPid;
			taskProcessStarted.fire({ execution, processId: pid });

			const exec = task?.execution;
			if (exec instanceof CustomExecution || (exec && typeof exec === 'object' && typeof (exec as { callback?: unknown }).callback === 'function')) {
				try {
					const pty = await Promise.resolve((exec as { callback: (def: unknown) => unknown }).callback(task.definition ?? {})) as {
						open?: (dims?: unknown) => void;
						close?: () => void;
						onDidWrite?: (listener: (data: string) => void) => Disposable;
						onDidClose?: (listener: (code?: number | void) => void) => Disposable;
					} | undefined;
					if (pty) {
						const channelName = `Task: ${task?.name || 'Custom'}`;
						const writeSub = typeof pty.onDidWrite === 'function'
							? pty.onDidWrite((chunk) => {
								if (s) {
									s.pendingOutputLines.push([channelName, String(chunk)]);
									s.scheduleOutputFlush();
								}
							})
							: undefined;
						const closeSub = typeof pty.onDidClose === 'function'
							? pty.onDidClose((code) => {
								writeSub?.dispose();
								closeSub?.dispose();
								finish(typeof code === 'number' ? code : 0);
							})
							: undefined;
						closePty = () => {
							writeSub?.dispose();
							closeSub?.dispose();
							try { pty.close?.(); } catch { /* ignore */ }
						};
						pty.open?.(undefined);
					}
				} catch (error) {
					shimLog('warn', `tasks.executeTask(${task?.name ?? ''}) custom execution failed: ${String(error)}`, error);
					finish(1);
				}
			} else {
				const cmdLine = commandLineForExecution(exec);
				if (cmdLine && s) {
					// A ShellExecution runs in a terminal of its own (VS Code's shape): a real
					// session named for the task, the command written into that session, and
					// `terminate` killing it — never the active terminal hijacked.
					const taskName = task?.name || 'Task';
					const sessionId = await Promise.resolve(s.bridge.request('terminal.create', [{ name: `Task: ${taskName}` }])).then(
						(answer) => ((answer as { id?: unknown } | null | undefined)?.id === undefined ? null : Number((answer as { id: unknown }).id)),
						(error) => {
							shimLog('error', `tasks.executeTask(${taskName}) could not open its terminal: ${String(error)}`);
							return null;
						}
					);
					if (sessionId !== null) {
						closePty = () => {
							void s.bridge.request('terminal.kill', [sessionId]).catch(() => undefined);
						};
						void s.bridge
							.request('terminal.write', [sessionId, cmdLine, true])
							.then(undefined, (error) => shimLog('warn', `tasks.executeTask(${taskName}) failed: ${String(error)}`));
					} else {
						finish(1);
					}
				}
			}
			return execution;
		},
		get taskExecutions(): readonly Record<string, unknown>[] {
			return [...activeExecutions];
		},
		onDidStartTask: taskStarted.event,
		onDidEndTask: taskEnded.event,
		onDidStartTaskProcess: taskProcessStarted.event,
		onDidEndTaskProcess: taskProcessEnded.event
	};
}

/* ---------- Testing API (`vscode.tests`, VS Code 1.59+) ---------- */

export function buildTests(s?: ShimState): Record<string, unknown> {
	const controllers = new Map<string, Record<string, unknown>>();
	return {
		createTestController: (id: string, label?: string) => {
			const items = new Map<string, Record<string, unknown>>();
			const collection = makeTestItemCollection(items);
			const profiles = new Set<Record<string, unknown>>();
			const results = new Map<string, { state: number; duration?: number; messages?: unknown[] }>();
			let disposed = false;

			const invalidate = (target?: unknown) => {
				if (!target) {
					results.clear();
					return;
				}
				const list = Array.isArray(target) ? target : [target];
				for (const item of list) {
					const itemId = (item as { id?: string } | null)?.id;
					if (itemId !== undefined) results.delete(itemId);
				}
			};

			const controller: Record<string, unknown> = {
				id,
				label: label ?? id,
				items: collection,
				refreshHandler: undefined as unknown,
				resolveHandler: undefined as unknown,
				invalidateTestResults: (target?: unknown) => invalidate(target),
				createTestItem: (itemId: string, itemLabel: string, uri?: Uri) => {
					const item = makeTestItem(itemId, itemLabel, uri);
					item.invalidateResults = () => results.delete(itemId);
					return item;
				},
				createRunProfile: (profileLabel: string, kind: unknown, runHandler: unknown, isDefault = false, tag?: unknown, supportsContinuousRun = false) => {
					const defaultChanged = new EventEmitter<boolean>();
					let currentDefault = isDefault === true;
					const profile: Record<string, unknown> = {
						label: profileLabel,
						kind,
						runHandler,
						tag,
						supportsContinuousRun,
						configureHandler: undefined as unknown,
						get isDefault(): boolean {
							return currentDefault;
						},
						set isDefault(value: boolean) {
							const next = Boolean(value);
							if (currentDefault !== next) {
								currentDefault = next;
								defaultChanged.fire(next);
							}
						},
						onDidChangeDefault: defaultChanged.event,
						dispose: () => {
							profiles.delete(profile);
							defaultChanged.dispose();
						}
					};
					profiles.add(profile);
					return profile;
				},
				createTestRun: (request: unknown, name?: string, persist = true) => {
					const tokenSource = new CancellationTokenSource();
					const runDisposed = new EventEmitter<void>();
					const coverage: unknown[] = [];
					let ended = false;
					const record = (test: { id?: string }, state: number, message?: unknown, duration?: number) => {
						if (ended || !test?.id) return;
						const messages = message === undefined ? undefined : Array.isArray(message) ? message : [message];
						results.set(test.id, { state, duration, messages });
					};
					return {
						name: name ?? label ?? id,
						request,
						token: tokenSource.token,
						isPersisted: persist !== false,
						onDidDispose: runDisposed.event,
						enqueued: (test: { id?: string }) => record(test, 1),
						started: (test: { id?: string }) => record(test, 2),
						passed: (test: { id?: string }, duration?: number) => record(test, 3, undefined, duration),
						failed: (test: { id?: string }, message: unknown, duration?: number) => record(test, 4, message, duration),
						skipped: (test: { id?: string }) => record(test, 5),
						errored: (test: { id?: string }, message: unknown, duration?: number) => record(test, 6, message, duration),
						appendOutput: (output: string, _location?: unknown, _test?: unknown) => {
							if (ended || !s) return;
							s.pendingOutputLines.push([`Test: ${label ?? id}`, String(output)]);
							s.scheduleOutputFlush();
						},
						addCoverage: (fileCoverage: unknown) => {
							if (!ended) coverage.push(fileCoverage);
						},
						end: () => {
							if (ended) return;
							ended = true;
							tokenSource.cancel();
							tokenSource.dispose();
							runDisposed.fire(undefined);
							runDisposed.dispose();
						}
					};
				},
				dispose: () => {
					if (disposed) return;
					disposed = true;
					if (controllers.get(id) === controller) controllers.delete(id);
					for (const profile of [...profiles]) (profile.dispose as () => void)();
					profiles.clear();
					items.clear();
					results.clear();
				}
			};
			controllers.set(id, controller);
			return controller;
		}
	};
}

/* ---------- Debug API (`vscode.debug`) ---------- */

export function buildDebug(s?: ShimState): Record<string, unknown> {
	const breakpoints: unknown[] = [];
	const breakpointsChanged = new EventEmitter<{ added: readonly unknown[]; removed: readonly unknown[]; changed: readonly unknown[] }>();
	const sessionStarted = new EventEmitter<Record<string, unknown>>();
	const sessionTerminated = new EventEmitter<Record<string, unknown>>();
	const activeSessionChanged = new EventEmitter<Record<string, unknown> | undefined>();
	const customEventReceived = new EventEmitter<{ session: Record<string, unknown>; event: string; body?: unknown }>();
	const activeStackItemChanged = new EventEmitter<unknown>();

	const configProviders = new Map<string, Set<Record<string, unknown>>>();
	const adapterFactories = new Map<string, Set<Record<string, unknown>>>();
	const trackerFactories = new Map<string, Set<Record<string, unknown>>>();
	const visualizationProviders = new Map<string, unknown>();

	const activeSessions = new Map<string, { session: Record<string, unknown>; trackers: Record<string, unknown>[]; adapter?: { dispose?: () => void } }>();
	let activeSessionRef: Record<string, unknown> | undefined;
	let activeStackItemRef: unknown;
	let sessionSeq = 0;

	const registerInSet = (map: Map<string, Set<Record<string, unknown>>>, key: string, item: Record<string, unknown>) => {
		let set = map.get(key);
		if (!set) { set = new Set(); map.set(key, set); }
		set.add(item);
		return new Disposable(() => {
			set?.delete(item);
			if (set?.size === 0) map.delete(key);
		});
	};

	const terminateOne = (sessionId: string) => {
		const entry = activeSessions.get(sessionId);
		if (!entry) return;
		activeSessions.delete(sessionId);
		for (const tracker of entry.trackers) {
			try { (tracker.onWillStopSession as (() => void) | undefined)?.(); } catch { /* ignore */ }
		}
		try { entry.adapter?.dispose?.(); } catch { /* ignore */ }
		if (activeSessionRef === entry.session) {
			const remaining = [...activeSessions.values()];
			activeSessionRef = remaining.length > 0 ? remaining[remaining.length - 1]!.session : undefined;
			activeSessionChanged.fire(activeSessionRef);
		}
		sessionTerminated.fire(entry.session);
	};

	return {
		get activeDebugSession(): Record<string, unknown> | undefined {
			return activeSessionRef;
		},
		get activeStackItem(): unknown {
			return activeStackItemRef;
		},
		activeDebugConsole: {
			append: (value: string) => {
				if (!s) return;
				s.pendingOutputLines.push(['Debug Console', String(value)]);
				s.scheduleOutputFlush();
			},
			appendLine: (value: string) => {
				if (!s) return;
				s.pendingOutputLines.push(['Debug Console', String(value) + '\n']);
				s.scheduleOutputFlush();
			}
		},
		get breakpoints(): readonly unknown[] {
			return [...breakpoints];
		},
		registerDebugConfigurationProvider: (type: string, provider: Record<string, unknown>, _triggerKind?: unknown) =>
			registerInSet(configProviders, type, provider ?? {}),
		registerDebugAdapterDescriptorFactory: (type: string, factory: Record<string, unknown>) =>
			registerInSet(adapterFactories, type, factory ?? {}),
		registerDebugAdapterTrackerFactory: (type: string, factory: Record<string, unknown>) =>
			registerInSet(trackerFactories, type, factory ?? {}),
		registerDebugVisualizationProvider: (id: string, provider: unknown) => {
			visualizationProviders.set(id, provider);
			return new Disposable(() => {
				if (visualizationProviders.get(id) === provider) visualizationProviders.delete(id);
			});
		},
		startDebugging: async (folder: unknown, nameOrConfiguration: string | Record<string, unknown>, parentSessionOrOptions?: unknown) => {
			let config: Record<string, unknown> | undefined = typeof nameOrConfiguration === 'string'
				? { name: nameOrConfiguration, type: '', request: 'launch' }
				: nameOrConfiguration ? { ...nameOrConfiguration } : undefined;
			if (!config) return false;

			const type = String(config.type ?? '');
			const providers = [...(configProviders.get(type) ?? []), ...(configProviders.get('*') ?? [])];
			for (const provider of providers) {
				if (typeof provider.resolveDebugConfiguration === 'function') {
					const resolved = await Promise.resolve((provider.resolveDebugConfiguration as (f: unknown, c: unknown, t: unknown) => unknown)(folder, config, CancellationTokenNone));
					if (resolved === null || resolved === undefined) return false;
					config = resolved as Record<string, unknown>;
				}
			}
			for (const provider of providers) {
				if (typeof provider.resolveDebugConfigurationWithSubstitutedVariables === 'function') {
					const resolved = await Promise.resolve((provider.resolveDebugConfigurationWithSubstitutedVariables as (f: unknown, c: unknown, t: unknown) => unknown)(folder, config, CancellationTokenNone));
					if (resolved === null || resolved === undefined) return false;
					config = resolved as Record<string, unknown>;
				}
			}

			const sessionId = `debug-${++sessionSeq}`;
			const parentSession = parentSessionOrOptions && typeof parentSessionOrOptions === 'object' && 'id' in parentSessionOrOptions
				? parentSessionOrOptions
				: (parentSessionOrOptions as { parentSession?: unknown } | undefined)?.parentSession;
			let inlineImpl: { handleMessage?: (msg: unknown) => void; onDidSendMessage?: (cb: (msg: unknown) => void) => Disposable; dispose?: () => void } | undefined;

			const session: Record<string, unknown> = {
				id: sessionId,
				type: String(config.type ?? type),
				name: String(config.name ?? type ?? sessionId),
				workspaceFolder: folder,
				configuration: config,
				parentSession,
				customRequest: async (command: string, args?: unknown) => {
					if (inlineImpl && typeof inlineImpl.handleMessage === 'function') {
						inlineImpl.handleMessage({ type: 'request', command, arguments: args });
					}
					return undefined;
				},
				getDebugProtocolBreakpoint: async (_breakpoint: unknown) => undefined
			};

			const trackers: Record<string, unknown>[] = [];
			const trackerSet = [...(trackerFactories.get(String(session.type)) ?? []), ...(trackerFactories.get('*') ?? [])];
			for (const factory of trackerSet) {
				if (typeof factory.createDebugAdapterTracker === 'function') {
					const tracker = await Promise.resolve((factory.createDebugAdapterTracker as (sess: unknown) => unknown)(session));
					if (tracker && typeof tracker === 'object') {
						trackers.push(tracker as Record<string, unknown>);
						try { (tracker as { onWillStartSession?: () => void }).onWillStartSession?.(); } catch { /* ignore */ }
					}
				}
			}

			const factories = adapterFactories.get(String(session.type));
			if (factories) {
				for (const factory of factories) {
					if (typeof factory.createDebugAdapterDescriptor !== 'function') continue;
					const descriptor = await Promise.resolve((factory.createDebugAdapterDescriptor as (sess: unknown, exe: unknown) => unknown)(session, undefined));
					if (descriptor instanceof DebugAdapterInlineImplementation && descriptor.implementation && typeof descriptor.implementation === 'object') {
						inlineImpl = descriptor.implementation as typeof inlineImpl;
						if (typeof inlineImpl?.onDidSendMessage === 'function') {
							inlineImpl.onDidSendMessage((msg: unknown) => {
								const m = msg as { type?: string; event?: string; body?: unknown } | null;
								if (m?.type === 'event' && typeof m.event === 'string') {
									customEventReceived.fire({ session, event: m.event, body: m.body });
								}
							});
						}
					}
					break;
				}
			}

			activeSessions.set(sessionId, { session, trackers, adapter: inlineImpl });
			activeSessionRef = session;
			sessionStarted.fire(session);
			activeSessionChanged.fire(session);
			return true;
		},
		stopDebugging: async (session?: { id?: string }) => {
			if (session?.id) {
				terminateOne(session.id);
				return;
			}
			for (const id of [...activeSessions.keys()]) terminateOne(id);
		},
		addBreakpoints: (added: readonly unknown[]) => {
			const fresh = (added ?? []).filter((bp) => !breakpoints.includes(bp));
			if (fresh.length === 0) return;
			breakpoints.push(...fresh);
			breakpointsChanged.fire({ added: fresh, removed: [], changed: [] });
		},
		removeBreakpoints: (removed: readonly unknown[]) => {
			const gone: unknown[] = [];
			for (const bp of removed ?? []) {
				const idx = breakpoints.indexOf(bp);
				if (idx !== -1) { breakpoints.splice(idx, 1); gone.push(bp); }
			}
			if (gone.length > 0) breakpointsChanged.fire({ added: [], removed: gone, changed: [] });
		},
		asDebugSourceUri: (source: { path?: string }) => Uri.file(String(source?.path ?? '')),
		onDidStartDebugSession: sessionStarted.event,
		onDidTerminateDebugSession: sessionTerminated.event,
		onDidChangeActiveDebugSession: activeSessionChanged.event,
		onDidReceiveDebugSessionCustomEvent: customEventReceived.event,
		onDidChangeBreakpoints: breakpointsChanged.event,
		onDidChangeActiveStackItem: activeStackItemChanged.event
	};
}

/* ---------- Source Control API (`vscode.scm`) ---------- */

export function buildScm(): Record<string, unknown> {
	const defaultInputBox = { value: '', placeholder: '', enabled: true, visible: true };
	const controllers = new Set<Record<string, unknown>>();
	return {
		get inputBox() {
			const first = controllers.values().next().value as { inputBox?: typeof defaultInputBox } | undefined;
			return first?.inputBox ?? defaultInputBox;
		},
		createSourceControl: (id: string, label: string, rootUri?: Uri) => {
			const groups = new Set<Record<string, unknown>>();
			let explicitCount: number | undefined;
			let disposed = false;
			const sc: Record<string, unknown> = {
				id,
				label,
				rootUri,
				inputBox: { value: '', placeholder: '', enabled: true, visible: true, validateInput: undefined as unknown },
				get count(): number {
					if (explicitCount !== undefined) return explicitCount;
					let total = 0;
					for (const g of groups) total += Array.isArray(g.resourceStates) ? g.resourceStates.length : 0;
					return total;
				},
				set count(v: number | undefined) { explicitCount = v; },
				get resourceGroups(): readonly Record<string, unknown>[] { return [...groups]; },
				// `scm.resourceGroups = [group, …]` is how a provider sets its groups (the
				// Git extension's own shape): the groups named replace the set. An accessor
				// with no setter threw here — before the getter existed the assignment
				// stored a plain property.
				set resourceGroups(next: readonly Record<string, unknown>[] | undefined) {
					const named = new Set<Record<string, unknown>>(Array.isArray(next) ? next : []);
					for (const group of [...groups]) {
						if (!named.has(group)) groups.delete(group);
					}
					for (const group of named) groups.add(group);
				},
				quickDiffProvider: undefined as unknown,
				commitTemplate: undefined as string | undefined,
				acceptInputCommand: undefined as unknown,
				statusBarCommands: undefined as unknown,
				actionButton: undefined as unknown,
				createResourceGroup: (groupId: string, groupLabel: string) => {
					let states: unknown[] = [];
					const group: Record<string, unknown> = {
						id: groupId,
						label: groupLabel,
						hideWhenEmpty: false,
						get resourceStates(): unknown[] { return states; },
						set resourceStates(next: unknown[]) { states = Array.isArray(next) ? [...next] : []; },
						dispose: () => {
							groups.delete(group);
						}
					};
					groups.add(group);
					return group;
				},
				dispose: () => {
					if (disposed) return;
					disposed = true;
					for (const group of [...groups]) (group.dispose as () => void)();
					groups.clear();
					controllers.delete(sc);
				}
			};
			controllers.add(sc);
			return sc;
		}
	};
}

/* ---------- Notebooks API (`vscode.notebooks`) ---------- */

export function buildNotebooks(s?: ShimState): Record<string, unknown> {
	const controllers = new Map<string, Record<string, unknown>>();
	const cellStatusBarProviders = new Map<string, Set<unknown>>();
	const rendererChannels = new Map<string, { emitter: EventEmitter<{ editor: unknown; message: unknown }> }>();

	const normalizeOutputs = (out: unknown): unknown[] => (Array.isArray(out) ? [...out] : out ? [out] : []);

	return {
		createNotebookController: (id: string, notebookType: string, label: string, handler?: unknown) => {
			const selectedChanged = new EventEmitter<{ notebook: unknown; selected: boolean }>();
			const affinities = new Map<unknown, number>();
			let executionCounter = 0;
			let disposed = false;

			const controller: Record<string, unknown> = {
				id,
				notebookType,
				label,
				description: undefined as string | undefined,
				detail: undefined as string | undefined,
				supportedLanguages: [] as string[],
				supportsExecutionOrder: false,
				executeHandler: handler as unknown,
				interruptHandler: undefined as unknown,
				onDidChangeSelectedNotebooks: selectedChanged.event,
				createNotebookCellExecution: (cell: Record<string, unknown>) => {
					const tokenSource = new CancellationTokenSource();
					let started = false;
					let ended = false;
					let order = controller.supportsExecutionOrder ? ++executionCounter : undefined;
					const targetCell = cell ?? { outputs: [] as unknown[] };
					if (!Array.isArray(targetCell.outputs)) targetCell.outputs = [];
					const summary: { executionOrder?: number; timing?: { startTime: number; endTime: number }; success?: boolean } = {};
					targetCell.executionSummary = summary;
					const setOutputs = (next: unknown[], target?: Record<string, unknown>) => {
						const c = target ?? targetCell;
						c.outputs = next;
						if (s && c.notebook) {
							s.notebookDocumentChanged.fire({ notebook: c.notebook, metadata: undefined, contentChanges: [], cellChanges: [{ cell: c, outputs: next }] });
						}
					};
					return {
						cell: targetCell,
						token: tokenSource.token,
						get executionOrder(): number | undefined { return order; },
						set executionOrder(value: number | undefined) {
							order = value;
							summary.executionOrder = value;
						},
						start: (startTime?: number) => {
							if (started || ended) return;
							started = true;
							const t = startTime ?? Date.now();
							summary.timing = { startTime: t, endTime: t };
							if (order !== undefined) summary.executionOrder = order;
						},
						end: (success?: boolean, endTime?: number) => {
							if (ended) return;
							ended = true;
							summary.success = success;
							const t = endTime ?? Date.now();
							summary.timing = { startTime: summary.timing?.startTime ?? t, endTime: t };
							tokenSource.dispose();
						},
						clearOutput: async (target?: Record<string, unknown>) => {
							setOutputs([], target);
						},
						replaceOutput: async (out: unknown, target?: Record<string, unknown>) => {
							setOutputs(normalizeOutputs(out), target);
						},
						appendOutput: async (out: unknown, target?: Record<string, unknown>) => {
							const c = target ?? targetCell;
							const prev = Array.isArray(c.outputs) ? c.outputs : [];
							setOutputs([...prev, ...normalizeOutputs(out)], c);
						},
						replaceOutputItems: async (items: unknown, output: { items?: unknown[] }) => {
							if (output) output.items = normalizeOutputs(items);
						},
						appendOutputItems: async (items: unknown, output: { items?: unknown[] }) => {
							if (output) output.items = [...(output.items ?? []), ...normalizeOutputs(items)];
						}
					};
				},
				updateNotebookAffinity: (notebook: unknown, affinity: number) => {
					affinities.set(notebook, affinity);
				},
				dispose: () => {
					if (disposed) return;
					disposed = true;
					if (controllers.get(id) === controller) controllers.delete(id);
					affinities.clear();
					selectedChanged.dispose();
				}
			};
			controllers.set(id, controller);
			return controller;
		},
		registerNotebookCellStatusBarItemProvider: (notebookType: string, provider: unknown) => {
			let set = cellStatusBarProviders.get(notebookType);
			if (!set) { set = new Set(); cellStatusBarProviders.set(notebookType, set); }
			set.add(provider);
			return new Disposable(() => {
				set?.delete(provider);
				if (set?.size === 0) cellStatusBarProviders.delete(notebookType);
			});
		},
		createRendererMessaging: (rendererId: string) => {
			let channel = rendererChannels.get(rendererId);
			if (!channel) {
				channel = { emitter: new EventEmitter<{ editor: unknown; message: unknown }>() };
				rendererChannels.set(rendererId, channel);
			}
			return {
				onDidReceiveMessage: channel.emitter.event,
				postMessage: async (message: unknown, editor?: unknown) => {
					channel!.emitter.fire({ editor: editor ?? s?.activeNotebookEditor, message });
					return true;
				}
			};
		}
	};
}

/** Build a VS Code `NotebookDocument` view over serialized notebook data. */
export function makeNotebookDocument(uri: Uri, notebookType: string, data: { cells?: unknown[]; metadata?: Record<string, unknown> }): Record<string, unknown> {
	const rawCells = Array.isArray(data?.cells) ? data.cells : [];
	const doc: Record<string, unknown> = {
		uri,
		notebookType,
		version: 1,
		isDirty: false,
		isUntitled: uri.scheme === 'untitled',
		isClosed: false,
		metadata: data?.metadata ?? {},
		cellCount: rawCells.length,
		getCells: () => cells,
		cellAt: (index: number) => cells[index],
		save: async () => true
	};
	const cells = rawCells.map((raw, index) => {
		const cellData = raw as NotebookCellData | { kind?: number; value?: string; languageId?: string; outputs?: unknown[]; metadata?: Record<string, unknown> };
		const text = String(cellData?.value ?? '');
		const cellUri = uri.with({ fragment: `cell-${index}` });
		return {
			index,
			notebook: doc,
			kind: cellData?.kind ?? 2,
			document: {
				uri: cellUri,
				fileName: cellUri.fsPath,
				languageId: cellData?.languageId ?? 'plaintext',
				version: 1,
				isDirty: false,
				isUntitled: false,
				isClosed: false,
				lineCount: text.split('\n').length,
				getText: () => text,
				save: async () => true
			},
			metadata: cellData?.metadata ?? {},
			outputs: Array.isArray(cellData?.outputs) ? [...cellData.outputs] : [],
			executionSummary: undefined as unknown
		};
	});
	return doc;
}

/* ---------- Authentication API (`vscode.authentication`) ---------- */

export function buildAuthentication(): Record<string, unknown> {
	type AuthProvider = {
		onDidChangeSessions?: (listener: (e: unknown) => unknown) => Disposable;
		getSessions: (scopes?: readonly string[], options?: unknown) => Promise<readonly { id: string; accessToken: string; account: { id: string; label: string }; scopes: readonly string[] }[]>;
		createSession: (scopes: readonly string[], options?: unknown) => Promise<{ id: string; accessToken: string; account: { id: string; label: string }; scopes: readonly string[] }>;
		removeSession: (sessionId: string) => Promise<void>;
	};
	const providers = new Map<string, { label: string; provider: AuthProvider }>();
	const sessionsChanged = new EventEmitter<{ provider: { id: string; label: string } }>();
	return {
		registerAuthenticationProvider: (id: string, label: string, provider: AuthProvider) => {
			providers.set(id, { label, provider });
			const sub = typeof provider?.onDidChangeSessions === 'function'
				? provider.onDidChangeSessions(() => sessionsChanged.fire({ provider: { id, label } }))
				: undefined;
			return new Disposable(() => {
				sub?.dispose();
				if (providers.get(id)?.provider === provider) providers.delete(id);
			});
		},
		getSession: async (providerId: string, scopes: readonly string[], options?: { createIfNone?: boolean; forceNewSession?: unknown; clearSessionPreference?: boolean; silent?: boolean; account?: { id: string } }) => {
			const entry = providers.get(providerId);
			if (!entry) {
				if (options?.createIfNone || options?.forceNewSession) {
					throw new Error(`No authentication provider registered for "${providerId}"`);
				}
				return undefined;
			}
			const existing = (await entry.provider.getSessions(scopes, options)) ?? [];
			const matched = options?.account
				? existing.find((session) => session.account?.id === options.account?.id)
				: existing[0];
			if (matched && !options?.forceNewSession) return matched;
			if (options?.createIfNone || options?.forceNewSession) return entry.provider.createSession(scopes, options);
			return undefined;
		},
		getAccounts: async (providerId: string) => {
			const entry = providers.get(providerId);
			if (!entry) return [] as never[];
			const sessions = (await entry.provider.getSessions(undefined)) ?? [];
			const seen = new Map<string, { id: string; label: string }>();
			for (const session of sessions) if (session.account && !seen.has(session.account.id)) seen.set(session.account.id, session.account);
			return [...seen.values()];
		},
		onDidChangeSessions: sessionsChanged.event
	};
}

/* ---------- Localization API (`vscode.l10n`) ---------- */

export function buildL10n(s?: ShimState): Record<string, unknown> {
	const bundle: Record<string, string> | undefined = (s?.ctx as { l10nBundle?: Record<string, string> } | undefined)?.l10nBundle;

	return {
		/** `t(message, ...args)`, `t(message, { named })` and the `{ message, args }` form. */
		t: (message: string | { message: string; args?: unknown[] | Record<string, unknown>; comment?: string | string[] }, ...args: unknown[]): string => {
			const raw = typeof message === 'string' ? message : message.message;
			let text = bundle && raw in bundle ? bundle[raw]! : raw;
			const values = typeof message === 'string'
				? (args.length === 1 && args[0] !== null && typeof args[0] === 'object' && !Array.isArray(args[0]) ? args[0] : args)
				: message.args ?? [];
			if (Array.isArray(values)) {
				return text.replace(/\{(\d+)\}/g, (all, index: string) => (values[Number(index)] === undefined ? all : String(values[Number(index)])));
			}
			for (const [key, value] of Object.entries(values as Record<string, unknown>)) {
				text = text.split(`{${key}}`).join(String(value));
			}
			return text;
		},
		bundle,
		get uri(): Uri | undefined {
			const dir = typeof s?.ctx.packageJSON?.l10n === 'string' ? s.ctx.packageJSON.l10n : undefined;
			if (!dir || !s?.ctx.extensionPath) return undefined;
			const lang = (s.ctx.language || '').trim();
			const file = lang && !/^en(-us)?$/i.test(lang) ? `bundle.l10n.${lang.toLowerCase()}.json` : 'bundle.l10n.json';
			return Uri.file(`${s.ctx.extensionPath.replace(/[\\/]+$/, '')}/${dir.replace(/^\.?[\\/]/, '')}/${file}`);
		}
	};
}

/* ---------- Comments API (`vscode.comments`) ---------- */

export function buildComments(): Record<string, unknown> {
	const controllers = new Map<string, Record<string, unknown>>();
	const threadsChanged = new EventEmitter<{ added: readonly Record<string, unknown>[]; removed: readonly Record<string, unknown>[]; changed: readonly Record<string, unknown>[] }>();
	return {
		onDidChangeCommentThreads: threadsChanged.event,
		createCommentController: (id: string, label: string) => {
			const threads = new Set<Record<string, unknown>>();
			const controller: Record<string, unknown> = {
				id,
				label,
				commentingRangeProvider: undefined as unknown,
				options: {} as Record<string, unknown>,
				reactionHandler: undefined as unknown,
				get threads(): readonly Record<string, unknown>[] { return [...threads]; },
				createCommentThread: (uri: Uri, range: Range, comments: unknown[]) => {
					let currentComments = [...(comments ?? [])];
					const thread: Record<string, unknown> = {
						uri,
						range,
						get comments(): unknown[] { return currentComments; },
						set comments(next: unknown[]) {
							currentComments = Array.isArray(next) ? [...next] : [];
							threadsChanged.fire({ added: [], removed: [], changed: [thread] });
						},
						collapsibleState: 0,
						canReply: true,
						contextValue: undefined as string | undefined,
						label: undefined as string | undefined,
						state: undefined as unknown,
						dispose: () => {
							if (threads.delete(thread)) threadsChanged.fire({ added: [], removed: [thread], changed: [] });
						}
					};
					threads.add(thread);
					threadsChanged.fire({ added: [thread], removed: [], changed: [] });
					return thread;
				},
				dispose: () => {
					for (const thread of [...threads]) (thread.dispose as () => void)();
					threads.clear();
					controllers.delete(id);
				}
			};
			controllers.set(id, controller);
			return controller;
		}
	};
}
