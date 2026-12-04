// The `window` namespace: messages and picks over the host's quick input,
// progress, terminals, output channels, status bar items, webview panels and
// views, tree views, dialogs, the active-editor surface and the theme. The
// StatusBarItem class lives here with the surface it serves.

import { CancellationToken, CancellationTokenSource, Disposable, EventEmitter, silentEvent } from './types/events';
import { Range } from './types/position';
import { Uri, pathOf } from './types/uri';
import { InputBoxValidationSeverity, QuickPickItemKind, StatusBarAlignment, ViewColumn } from './types/enums';
import type { MessageItem, QuickPickItem } from './types/values';
import type { ThemeColor } from './types/values';
import type { HostBridge } from './bridge';
import { plainDecorationOptions } from './util';
import { documentKey } from './documents';
import { WebviewPanel } from './webviews';
import type { TreeDataProvider } from './treeViews';
import { guarded, shimLog } from './shimLog';
import type { ShimState } from './state';

/** A status bar item the extension owns: field writes post to the host, which renders. */
class StatusBarItem {
	private textValue = '';
	private tooltipValue: string | { value?: string } | undefined;
	private commandValue: string | { command: string; title?: string; arguments?: unknown[] } | undefined;
	private visible = false;
	private nameValue: string | undefined;
	private colorValue: string | ThemeColor | undefined;
	private backgroundValue: ThemeColor | undefined;
	accessibilityInformation: { label: string; role?: string } | undefined;

	constructor(private readonly bridge: HostBridge, readonly id: string, readonly alignment: StatusBarAlignment, readonly priority?: number) {}

	get color(): string | ThemeColor | undefined {
		return this.colorValue;
	}

	set color(value: string | ThemeColor | undefined) {
		this.colorValue = value;
		this.push();
	}

	get backgroundColor(): ThemeColor | undefined {
		return this.backgroundValue;
	}

	set backgroundColor(value: ThemeColor | undefined) {
		this.backgroundValue = value;
		this.push();
	}

	get text(): string {
		return this.textValue;
	}

	set text(value: string) {
		this.textValue = value;
		this.push();
	}

	get tooltip(): string | { value?: string } | undefined {
		return this.tooltipValue;
	}

	set tooltip(value: string | { value?: string } | undefined) {
		this.tooltipValue = value;
		this.push();
	}

	/** A command id or VS Code's `Command` object (`{ command, arguments }`). */
	get command(): string | { command: string; title?: string; arguments?: unknown[] } | undefined {
		return this.commandValue;
	}

	set command(value: string | { command: string; title?: string; arguments?: unknown[] } | undefined) {
		this.commandValue = value;
		this.push();
	}

	get name(): string | undefined {
		return this.nameValue;
	}

	set name(value: string | undefined) {
		this.nameValue = value;
		this.push();
	}

	show(): void {
		this.visible = true;
		this.push();
	}

	hide(): void {
		this.visible = false;
		this.push();
	}

	dispose(): void {
		void this.bridge.request('statusbar.dispose', [this.id]);
	}

	private push(): void {
		const tooltip = typeof this.tooltipValue === 'string' ? this.tooltipValue : this.tooltipValue?.value ?? '';
		const command = typeof this.commandValue === 'string' ? this.commandValue : this.commandValue?.command;
		const commandArgs = typeof this.commandValue === 'object' ? (this.commandValue.arguments ?? []) : undefined;
		const color = typeof this.colorValue === 'string' ? this.colorValue : this.colorValue?.id;
		void this.bridge.request('statusbar.set', [this.id, { alignment: this.alignment, priority: this.priority, text: this.textValue, tooltip, command, commandArgs, color, backgroundColor: this.backgroundValue?.id, visible: this.visible }]);
	}
}

export function buildWindow(s: ShimState) {
	/** `showXMessage(message, ...items)` accepts strings or `{title}` items, with an optional
	 *  leading MessageOptions object; the picked entry comes back in the shape it was given. */
	function showMessage(kind: 'info' | 'warning' | 'error', message: string, ...rest: unknown[]): Promise<string | MessageItem | undefined> {
		const items = rest.filter((item): item is string | MessageItem => item !== undefined && item !== null && (typeof item === 'string' || typeof (item as MessageItem).title === 'string'));
		const options = rest[0] !== null && typeof rest[0] === 'object' && typeof (rest[0] as MessageItem).title !== 'string' ? rest[0] as { modal?: boolean; detail?: string } : undefined;
		const text = options?.detail ? `${message} — ${options.detail}` : message;
		return Promise.resolve(s.bridge.request('notify', [kind, text, items.map((item) => (typeof item === 'string' ? item : item.title))])).then((picked) => {
			const title = picked as string | undefined;
			if (title === undefined || title === null) return undefined;
			return items.find((candidate) => (typeof candidate === 'string' ? candidate === title : candidate.title === title)) ?? undefined;
		}) as Promise<string | MessageItem | undefined>;
	}

	type PickEntry = { id: string; label: string; description?: string; detail?: string; picked?: boolean; item: unknown };

	/** The picker entries for a quick pick's items (separators dropped: the host list has
	 *  no separator rows), each with a stable id so duplicate labels stay distinct. */
	function pickEntries(items: unknown[]): PickEntry[] {
		return items
			.filter((item) => typeof item === 'string' || (item !== null && typeof item === 'object' && (item as { kind?: number }).kind !== QuickPickItemKind.Separator))
			.map((item, index) => typeof item === 'string'
				? { id: String(index), label: item, item }
				: { id: String(index), label: String((item as QuickPickItem).label ?? ''), description: (item as QuickPickItem).description, detail: (item as QuickPickItem).detail, picked: (item as QuickPickItem).picked, item });
	}

	/** The picked entry of one host pick (by id; an older host answers the label). */
	function entryFor(entries: PickEntry[], answer: unknown): PickEntry | undefined {
		if (answer === undefined || answer === null) return undefined;
		return entries.find((entry) => entry.id === answer) ?? entries.find((entry) => entry.label === answer);
	}

	/** One single-choice pick through the host's quick input. */
	async function pickOne(entries: PickEntry[], placeholder: string): Promise<PickEntry | undefined> {
		const answer = await s.bridge.request('showQuickPick', [entries.map(({ id, label, description, detail }) => ({ id, label, description, detail })), placeholder]);
		return entryFor(entries, answer);
	}

	/** A multi-select pick: the host's quick input has no checkboxes, so each round toggles
	 *  one item (the list shows ☑/☐) until the user takes the OK row or dismisses. */
	async function pickMany(entries: PickEntry[], placeholder: string): Promise<PickEntry[] | undefined> {
		const chosen = new Set(entries.filter((entry) => entry.picked).map((entry) => entry.id));
		const done = { id: '__ggs_done', label: s.isZh ? '✔ 确定' : '✔ OK' };
		for (;;) {
			const rows = [done, ...entries.map((entry) => ({ id: entry.id, label: `${chosen.has(entry.id) ? '☑' : '☐'} ${entry.label}`, description: entry.description, detail: entry.detail }))];
			const answer = await s.bridge.request('showQuickPick', [rows, placeholder]);
			if (answer === undefined || answer === null) return undefined;
			if (answer === done.id || answer === done.label) return entries.filter((entry) => chosen.has(entry.id));
			const row = rows.find((candidate) => candidate.id === answer || candidate.label === answer);
			if (!row) return undefined;
			if (chosen.has(row.id)) chosen.delete(row.id);
			else chosen.add(row.id);
		}
	}

	/** `window.showQuickPick`: string or object items (or a promise of them); single or
	 *  multi-select; `onDidSelectItem` fires for the pick. */
	async function showQuickPick(items: unknown, options?: { placeHolder?: string; title?: string; canPickMany?: boolean; onDidSelectItem?: (item: unknown) => unknown }, _token?: CancellationToken): Promise<unknown> {
		const list = await Promise.resolve(items as unknown[] | PromiseLike<unknown[]>);
		const entries = pickEntries(Array.isArray(list) ? list : [list]);
		const placeholder = options?.placeHolder ?? options?.title ?? '';
		if (options?.canPickMany) {
			const picked = await pickMany(entries, placeholder);
			return picked?.map((entry) => entry.item);
		}
		const picked = await pickOne(entries, placeholder);
		if (picked && options?.onDidSelectItem) guarded('showQuickPick onDidSelectItem', () => options.onDidSelectItem!(picked.item));
		return picked?.item;
	}

	/** `window.showInputBox`: the host prompt, re-asked with the message while
	 *  `validateInput` (sync or async) rejects the value. */
	async function showInputBox(options: { prompt?: string; value?: string; placeHolder?: string; password?: boolean; title?: string; validateInput?: (value: string) => unknown } = {}): Promise<string | undefined> {
		let value = options.value ?? '';
		let prompt = options.prompt ?? options.title ?? '';
		for (;;) {
			const answer = await s.bridge.request('showInputBox', [prompt, value, { placeHolder: options.placeHolder, password: options.password === true }]);
			if (answer === undefined || answer === null) return undefined;
			const text = String(answer);
			if (!options.validateInput) return text;
			const verdict = await Promise.resolve(guarded('showInputBox validateInput', () => options.validateInput!(text)));
			const message = typeof verdict === 'string' ? verdict : (verdict as { message?: string; severity?: number } | null | undefined)?.message;
			const severity = typeof verdict === 'object' && verdict !== null ? (verdict as { severity?: number }).severity : InputBoxValidationSeverity.Error;
			if (!message || severity === InputBoxValidationSeverity.Info || severity === InputBoxValidationSeverity.Warning) return text;
			value = text;
			prompt = `${options.prompt ?? options.title ?? ''}${options.prompt || options.title ? ' — ' : ''}${message}`;
		}
	}

	/** The hide / dispose halves both object-form modal prompts (createQuickPick,
	 *  createInputBox) share: hide closes an open prompt, dispose tears its emitters down
	 *  whatever state the prompt is in. `state.open` is the prompt's own flag. */
	function promptTeardown(state: { open: boolean }, hide: EventEmitter<void>, emitters: { dispose(): void }[]): { hide(): void; dispose(): void } {
		return {
			hide: () => {
				if (!state.open) return;
				state.open = false;
				hide.fire(undefined);
			},
			dispose: () => {
				state.open = false;
				for (const emitter of emitters) emitter.dispose();
			}
		};
	}

	/** `window.createQuickPick()`: the object form — items (often filled after `show()`,
	 *  with `busy` set meanwhile), selection and the accept / hide events. The host's
	 *  quick input is modal, so `show()` opens it once the items are in hand. */
	function createQuickPick(): Record<string, unknown> {
		const accept = new EventEmitter<void>();
		const hide = new EventEmitter<void>();
		const selection = new EventEmitter<unknown[]>();
		const active = new EventEmitter<unknown[]>();
		const valueChanged = new EventEmitter<string>();
		const buttonTriggered = new EventEmitter<unknown>();
		const itemButtonTriggered = new EventEmitter<unknown>();
		let items: unknown[] = [];
		let itemsArrived: (() => void) | null = null;
		const state = { open: false };
		const pick: Record<string, unknown> = {
			title: undefined, step: undefined, totalSteps: undefined, enabled: true, busy: false,
			ignoreFocusOut: false, placeholder: undefined, canSelectMany: false, matchOnDescription: false,
			matchOnDetail: false, keepScrollPosition: false, value: '', buttons: [], selectedItems: [], activeItems: [],
			get items() {
				return items;
			},
			set items(value: unknown[]) {
				items = value ?? [];
				itemsArrived?.();
				itemsArrived = null;
			},
			onDidAccept: accept.event,
			onDidHide: hide.event,
			onDidChangeSelection: selection.event,
			onDidChangeActive: active.event,
			onDidChangeValue: valueChanged.event,
			onDidTriggerButton: buttonTriggered.event,
			onDidTriggerItemButton: itemButtonTriggered.event,
			show: () => {
				if (state.open) return;
				state.open = true;
				setTimeout(async () => {
					// Wait (bounded) for the items a busy pick is still loading.
					if (items.length === 0) await new Promise<void>((resolve) => {
						itemsArrived = resolve;
						setTimeout(resolve, 15000);
					});
					if (!state.open) return;
					const entries = pickEntries(items);
					const placeholder = String(pick.placeholder ?? pick.title ?? '');
					const picked = pick.canSelectMany ? await pickMany(entries, placeholder) : await pickOne(entries, placeholder).then((entry) => (entry ? [entry] : undefined));
					if (!state.open) return;
					if (picked === undefined) {
						state.open = false;
						hide.fire(undefined);
						return;
					}
					pick.selectedItems = picked.map((entry) => entry.item);
					pick.activeItems = pick.selectedItems;
					active.fire(pick.activeItems as unknown[]);
					selection.fire(pick.selectedItems as unknown[]);
					accept.fire(undefined);
				}, 0);
			},
			...promptTeardown(state, hide, [accept, hide, selection, active, valueChanged, buttonTriggered, itemButtonTriggered])
		};
		return pick;
	}

	/** `window.createInputBox()`: the object form over the same host prompt. */
	function createInputBox(): Record<string, unknown> {
		const accept = new EventEmitter<void>();
		const hide = new EventEmitter<void>();
		const valueChanged = new EventEmitter<string>();
		const buttonTriggered = new EventEmitter<unknown>();
		const state = { open: false };
		const box: Record<string, unknown> = {
			title: undefined, step: undefined, totalSteps: undefined, enabled: true, busy: false, ignoreFocusOut: false,
			value: '', valueSelection: undefined, placeholder: undefined, password: false, prompt: undefined,
			validationMessage: undefined, buttons: [],
			onDidAccept: accept.event,
			onDidHide: hide.event,
			onDidChangeValue: valueChanged.event,
			onDidTriggerButton: buttonTriggered.event,
			show: () => {
				if (state.open) return;
				state.open = true;
				setTimeout(async () => {
					const answer = await s.bridge.request('showInputBox', [String(box.prompt ?? box.title ?? ''), String(box.value ?? ''), { placeHolder: box.placeholder, password: box.password === true }]);
					if (!state.open) return;
					if (answer === undefined || answer === null) {
						state.open = false;
						hide.fire(undefined);
						return;
					}
					box.value = String(answer);
					valueChanged.fire(box.value as string);
					accept.fire(undefined);
				}, 0);
			},
			...promptTeardown(state, hide, [accept, hide, valueChanged, buttonTriggered])
		};
		return box;
	}

	const openTerminals: Record<string, unknown>[] = [];
	let activeTerminalRef: Record<string, unknown> | undefined;
	const terminalOpened = new EventEmitter<Record<string, unknown>>();
	const terminalClosed = new EventEmitter<Record<string, unknown>>();
	const activeTerminalChanged = new EventEmitter<Record<string, unknown> | undefined>();
	const terminalStateChanged = new EventEmitter<Record<string, unknown>>();
	const windowStateChanged = new EventEmitter<{ focused: boolean; active: boolean }>();
	if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
		window.addEventListener('focus', () => windowStateChanged.fire({ focused: true, active: true }));
		window.addEventListener('blur', () => windowStateChanged.fire({ focused: false, active: false }));
	}

	return {
			showInformationMessage: (message: string, ...rest: unknown[]) => showMessage('info', message, ...rest),
			showWarningMessage: (message: string, ...rest: unknown[]) => showMessage('warning', message, ...rest),
			showErrorMessage: (message: string, ...rest: unknown[]) => showMessage('error', message, ...rest),
			showInputBox,
			showQuickPick,
			createQuickPick,
			createInputBox,
			showWorkspaceFolderPick: async (options?: { placeHolder?: string }) => {
				const picked = await pickOne(pickEntries(s.workspaceFolders.map((folder) => ({ label: folder.name, description: folder.uri.fsPath, folder }))), options?.placeHolder ?? '');
				return (picked?.item as { folder?: unknown } | undefined)?.folder;
			},
			withProgress: async <T>(options: { title?: string; location?: unknown; cancellable?: boolean }, task: (progress: { report: (value: { message?: string; increment?: number }) => void }, token: CancellationToken) => T | Promise<T>) => {
				// The cancellable flag rides the begin: the host renders the VS Code-shaped
				// Cancel affordance only for it.
				const id = (await s.bridge.request('progress.begin', [options?.title ?? s.ctx.extensionId, options?.cancellable === true])) as number;
				let fraction = 0;
				// The token resolves through the host: a Cancel click arrives as a
				// progressCancelled push and fires here, flipping isCancellationRequested —
				// claude-code's send/interrupt path stops its in-flight work on it.
				const source = new CancellationTokenSource();
				s.progressCancels.set(id, source);
				try {
					return await task({
						report: (value) => {
							fraction = Math.min(1, fraction + (value?.increment ?? 0) / 100);
							s.send('progress.report', [id, Math.round(fraction * 100), value?.message ?? '']);
						}
					}, source.token);
				} catch (error) {
					shimLog('warn', `withProgress task "${options?.title ?? ''}" failed: ${String(error)}`, error);
					throw error;
				} finally {
					s.progressCancels.delete(id);
					source.dispose();
					s.send('progress.end', [id]);
				}
			},
			/** `window.createTerminal`: supports both standard integrated terminals and
			 *  extension `Pseudoterminal` (`pty`) instances with full open/write/input/close lifecycle. */
			createTerminal: (nameOrOptions?: string | { name?: string; cwd?: string | Uri; env?: Record<string, string | null> | null; shellPath?: string; shellArgs?: string[] | string; pty?: { open?: (dims?: unknown) => void; close?: () => void; handleInput?: (data: string) => void; onDidWrite?: (listener: (data: string) => void) => Disposable; onDidClose?: (listener: (code?: number | void) => void) => Disposable; onDidChangeName?: (listener: (name: string) => void) => Disposable } }, _shellPath?: string, _shellArgs?: string[]) => {
				const options = typeof nameOrOptions === 'object' && nameOrOptions !== null ? nameOrOptions : undefined;
				let name = typeof nameOrOptions === 'string' ? nameOrOptions : options?.name ?? '';
				const pty = options?.pty;
				let disposed = false;
				const ptySubs: Disposable[] = [];
				// No custom pty: the terminal owns a REAL session — the requested cwd, shell
				// executable and environment spawn a shell of its own (VS Code's contract),
				// never the Terminal Shell setting's pick with the options ignored. The
				// session id comes back from `terminal.create`; `sendText` addresses it and
				// `dispose` kills it. A refused spawn is an error on the record: the text is
				// not quietly rerouted into whatever terminal happens to be active.
				let sessionGone = false;
				const requested = {
					name: name || undefined,
					cwd:
						options?.cwd === undefined
							? undefined
							: typeof options.cwd === 'string'
								? options.cwd
								: String((options.cwd as { fsPath?: unknown }).fsPath ?? options.cwd),
					env:
						options?.env && typeof options.env === 'object'
							? Object.entries(options.env as Record<string, string | null>).map(([variable, value]) => ({
									variable,
									value: value === null ? '' : value,
									// VS Code's `null` deletes the variable (wire mutator 4); a
									// string replaces it (1).
									type: value === null ? 4 : 1
								}))
							: undefined,
					shellPath: options?.shellPath,
					shellArgs: options?.shellArgs === undefined ? undefined : Array.isArray(options.shellArgs) ? options.shellArgs : [options.shellArgs]
				};
				const sessionReady: Promise<number | null> = pty
					? Promise.resolve(null) // the frame hosts the pseudoterminal itself
					: Promise.resolve(s.bridge.request('terminal.create', [requested])).then(
							(answer) => {
								const id = (answer as { id?: unknown } | null | undefined)?.id;
								return typeof id === 'number' ? id : null;
							},
							(error) => {
								shimLog('error', `createTerminal(${name || 'Terminal'}) failed: ${String(error)}`);
								return null;
							}
						);
				const writeSession = (text: string, addNewLine: boolean): void => {
					void sessionReady.then((id) => {
						if (id === null || sessionGone) {
							shimLog('error', `sendText(${name || 'Terminal'}): the terminal has no session to write to`);
							return;
						}
						void s.bridge.request('terminal.write', [id, text, addNewLine]).then(undefined, (error) =>
							shimLog('warn', `sendText(${name || 'Terminal'}) failed: ${String(error)}`)
						);
					});
				};
				const closeTerminal = (exitCode = 0, reason = 4) => {
					if (disposed) return;
					disposed = true;
					for (const sub of ptySubs) sub.dispose();
					ptySubs.length = 0;
					terminal.exitStatus = { code: exitCode, reason };
					const idx = openTerminals.indexOf(terminal);
					if (idx !== -1) openTerminals.splice(idx, 1);
					if (activeTerminalRef === terminal) {
						activeTerminalRef = openTerminals[openTerminals.length - 1];
						activeTerminalChanged.fire(activeTerminalRef);
					}
					terminalClosed.fire(terminal);
				};
				const terminal: Record<string, unknown> = {
					get name() { return name; },
					creationOptions: options ?? {},
					processId: sessionReady.then((id) => (id === null ? undefined : id)),
					exitStatus: undefined as { code: number; reason?: number } | undefined,
					state: { isInteractedWith: false },
					shellIntegration: undefined,
					sendText: (text: string, addNewLine = true) => {
						if (!(terminal.state as { isInteractedWith: boolean }).isInteractedWith) {
							(terminal.state as { isInteractedWith: boolean }).isInteractedWith = true;
							terminalStateChanged.fire(terminal);
						}
						if (pty) {
							pty.handleInput?.(addNewLine !== false ? `${text}\r` : text);
							return;
						}
						// VS Code's `sendText(text, addNewLine)`: false writes the text without
						// pressing Enter — the flag must cross, not collapse to a constant.
						writeSession(String(text), addNewLine !== false);
					},
					show: (_preserveFocus?: boolean) => {
						activeTerminalRef = terminal;
						activeTerminalChanged.fire(terminal);
						(terminal.state as { isInteractedWith: boolean }).isInteractedWith = true;
						terminalStateChanged.fire(terminal);
						if (pty) {
							s.flushOutputLines();
							s.send('output.show', [name || 'Terminal']);
						} else {
							s.send('terminal.show', []);
						}
					},
					hide: () => undefined,
					dispose: () => {
						if (disposed) return;
						try { pty?.close?.(); } catch { /* ignore */ }
						if (!pty) {
							sessionGone = true;
							void sessionReady.then((id) => {
								if (id !== null) void s.bridge.request('terminal.kill', [id]).catch(() => undefined);
							});
						}
						closeTerminal(0, 4);
					}
				};
				if (pty) {
					const channelName = name || 'Terminal';
					if (typeof pty.onDidWrite === 'function') {
						ptySubs.push(pty.onDidWrite((chunk) => {
							s.pendingOutputLines.push([channelName, String(chunk)]);
							s.scheduleOutputFlush();
						}));
					}
					if (typeof pty.onDidChangeName === 'function') {
						ptySubs.push(pty.onDidChangeName((nextName) => { name = nextName; }));
					}
					if (typeof pty.onDidClose === 'function') {
						ptySubs.push(pty.onDidClose((code) => closeTerminal(typeof code === 'number' ? code : 0, 2)));
					}
					try { pty.open?.(undefined); } catch (error) { shimLog('warn', `Pseudoterminal open(${name}) failed: ${String(error)}`, error); }
				}
				openTerminals.push(terminal);
				activeTerminalRef = terminal;
				terminalOpened.fire(terminal);
				activeTerminalChanged.fire(terminal);
				return terminal;
			},
			get terminals(): readonly Record<string, unknown>[] {
				return [...openTerminals];
			},
			get activeTerminal(): Record<string, unknown> | undefined {
				return activeTerminalRef;
			},
			/** The Tabs API (`window.tabGroups`, VS Code 1.67): the editor area's real groups
			 *  and tabs, kept current by the host's pushes (tabs.ts) — an extension that replaces
			 *  its tabs left behind by an extension-host restart (Git Graph, 2026-10-22) finds
			 *  them here, and `close` closes them. */
			tabGroups: s.tabGroups.api(),
			createOutputChannel: (name: string, options?: string | { log?: boolean }) => {
				// The `{ log: true }` form (LogOutputChannel): the level-named methods a logging
				// extension binds at activation (`channel.info.bind(channel)`, cspell's logger
				// wrapper above all); every level lands in the channel with its prefix.
				const isLog = typeof options === 'object' && options?.log === true;
				const format = (message: unknown, args: unknown[]) => `${message instanceof Error ? (message.stack ?? message.message) : String(message)}${args.length > 0 ? ' ' + args.map((arg) => (typeof arg === 'string' ? arg : arg instanceof Error ? (arg.stack ?? arg.message) : JSON.stringify(arg))).join(' ') : ''}`;
				const logLine = (level: string, message: unknown, ...args: unknown[]) => {
					s.pendingOutputLines.push([name, `${isLog ? `${new Date().toISOString()} ` : ''}[${level}] ${format(message, args)}\n`]);
					s.scheduleOutputFlush();
				};
				const logLevelChanged = new EventEmitter<number>();
				return {
					name,
					logLevel: 3 as never,
					onDidChangeLogLevel: logLevelChanged.event,
					trace: (message: unknown, ...args: unknown[]) => logLine('trace', message, ...args),
					debug: (message: unknown, ...args: unknown[]) => logLine('debug', message, ...args),
					info: (message: unknown, ...args: unknown[]) => logLine('info', message, ...args),
					warn: (message: unknown, ...args: unknown[]) => logLine('warning', message, ...args),
					error: (message: unknown, ...args: unknown[]) => logLine('error', message, ...args),
					append: (value: string) => {
					s.pendingOutputLines.push([name, String(value)]);
					s.scheduleOutputFlush();
				},
				appendLine: (value: string) => {
					s.pendingOutputLines.push([name, String(value) + '\n']);
					s.scheduleOutputFlush();
				},
				clear: () => { s.flushOutputLines(); s.send('output.clear', [name]); },
				show: (_columnOrPreserveFocus?: unknown, _preserveFocus?: boolean) => { s.flushOutputLines(); s.send('output.show', [name]); },
				hide: () => undefined,
				replace: (value: string) => {
					s.flushOutputLines();
					s.send('output.clear', [name]);
					s.pendingOutputLines.push([name, String(value)]);
					s.scheduleOutputFlush();
				},
					dispose: () => s.send('output.dispose', [name])
				};
			},
			/** `(alignment?, priority?)` or VS Code 1.57's `(id, alignment?, priority?)`. */
			createStatusBarItem: (arg1?: number | string, arg2?: number, arg3?: number) => {
				const alignment = (typeof arg1 === 'number' ? arg1 : arg2) ?? StatusBarAlignment.Left;
				const priority = typeof arg1 === 'number' ? arg2 : arg3;
				const item = new StatusBarItem(s.bridge, `${s.ctx.extensionId}:${++s.statusSeq}`, alignment, priority);
				s.send('statusbar.create', [item.id, alignment]);
				return item;
			},
			/** A transient message: until the timeout, until the thenable settles, or — with
			 *  neither — until the returned Disposable runs (VS Code's three forms). */
			setStatusBarMessage: (text: string, hideAfter?: number | PromiseLike<unknown>) => {
				const item = new StatusBarItem(s.bridge, `${s.ctx.extensionId}:${++s.statusSeq}:msg`, StatusBarAlignment.Left);
				s.send('statusbar.create', [item.id, StatusBarAlignment.Left]);
				item.text = text;
				item.show();
				let gone = false;
				const dispose = () => {
					if (gone) return;
					gone = true;
					item.dispose();
				};
				if (typeof hideAfter === 'number') setTimeout(dispose, Math.max(0, hideAfter));
				else if (hideAfter && typeof (hideAfter as PromiseLike<unknown>).then === 'function') (hideAfter as PromiseLike<unknown>).then(dispose, dispose);
				return new Disposable(dispose);
			},
			createWebviewPanel: (viewType: string, title: string, showOptions?: unknown, options?: Record<string, unknown>, customUri?: string) => {
				const panelId = ++s.webviewSeq;
				const panel = new WebviewPanel(s.bridge, s.ctx, viewType, title, options ?? {}, panelId);
				s.webviewPanels.set(panelId, panel);
				// VS Code's showOptions: a bare ViewColumn or `{ viewColumn, preserveFocus }`. Both
				// ride the create — the host turns the column into a placement (Beside is what an
				// extension's chat panel opens in; claude-code locks the group it lands a new
				// column in right after, exactly as in VS Code) and skips focusing it while
				// preserveFocus holds.
				const column = typeof showOptions === 'number' ? showOptions : (showOptions as { viewColumn?: unknown } | null | undefined)?.viewColumn;
				const preserveFocus = typeof showOptions === 'object' && showOptions !== null && (showOptions as { preserveFocus?: unknown }).preserveFocus === true;
				s.send('webview.create', customUri ? [panelId, viewType, title, column, preserveFocus, customUri] : [panelId, viewType, title, column, preserveFocus]);
				return panel;
			},
			registerWebviewViewProvider: (viewId: string, provider: { resolveWebviewView: (view: unknown, context: unknown, token: unknown) => unknown }, _options?: unknown) => {
				s.webviewViewProviders.set(viewId, provider);
				s.send('webviewView.register', [viewId]);
				if (s.pendingWebviewViewResolves.delete(viewId)) {
					void Promise.resolve().then(() => s.resolveWebviewView(viewId)).catch(() => undefined);
				}
				return new Disposable(() => {
					s.webviewViewProviders.delete(viewId);
					s.pendingWebviewViewResolves.delete(viewId);
					s.pendingWebviewViewVisibility.delete(viewId);
					const existing = s.webviewViews.get(viewId);
					if (existing) {
						s.webviewViews.delete(viewId);
						existing.dispose();
					} else {
						s.send('webviewView.dispose', [viewId]);
					}
				});
			},
			registerWebviewPanelSerializer: (viewType: string, serializer: { deserializeWebviewPanel?: (panel: unknown, state: unknown) => unknown }) => {
				if (typeof serializer?.deserializeWebviewPanel !== 'function') return new Disposable(() => undefined);
				const entry = { deserializeWebviewPanel: serializer.deserializeWebviewPanel.bind(serializer) };
				s.webviewPanelSerializers.set(viewType, entry);
				s.send('webviewSerializer.register', [viewType]);
				return new Disposable(() => {
					if (s.webviewPanelSerializers.get(viewType) === entry) {
						s.webviewPanelSerializers.delete(viewType);
						s.send('webviewSerializer.unregister', [viewType]);
					}
				});
			},
			registerCustomEditorProvider: (viewType: string, provider: { resolveCustomTextEditor?: (document: unknown, panel: unknown, token: unknown) => unknown; openCustomDocument?: (uri: unknown, openContext: unknown, token: unknown) => unknown; resolveCustomEditor?: (document: unknown, panel: unknown, token: unknown) => unknown }, options?: Record<string, unknown>) => {
				s.customEditorProviders.set(viewType, { provider, options });
				s.send('customEditor.register', [viewType]);
				return new Disposable(() => {
					if (s.customEditorProviders.get(viewType)?.provider === provider) {
						s.customEditorProviders.delete(viewType);
						s.send('customEditor.unregister', [viewType]);
					}
				});
			},
			registerUriHandler: (handler: { handleUri: (uri: Uri) => unknown }) => {
				if (typeof handler?.handleUri !== 'function') return new Disposable(() => undefined);
				const first = s.uriHandlers.size === 0;
				s.uriHandlers.add(handler);
				if (first) s.send('uriHandler.register', []);
				return new Disposable(() => {
					s.uriHandlers.delete(handler);
					if (s.uriHandlers.size === 0) s.send('uriHandler.unregister', []);
				});
			},
			registerFileDecorationProvider: (provider: { provideFileDecoration: (uri: unknown, token: unknown) => unknown }, options?: { label?: string }) => {
				// GGS-patch: real file decorations — the explorer's badges/colours ask the
				// providers (see explorerDecorations.ts, the store half; the extension's
				// decoration crosses as its serializable subset: badge letter + colour name).
				const id = `filedeco-${++s.formatterSeq}`;
				s.fileDecorationProviders.set(id, { label: options?.label ?? '', run: provider.provideFileDecoration.bind(provider) });
				s.send('fileDecorations.register', [{ id, label: options?.label ?? '' }]);
				return new Disposable(() => {
					s.fileDecorationProviders.delete(id);
					s.send('fileDecorations.unregister', [{ id }]);
				});
			},
			registerTerminalLinkProvider: (linkProvider: unknown) => {
				s.terminalLinkProviders.add(linkProvider);
				return new Disposable(() => { s.terminalLinkProviders.delete(linkProvider); });
			},
			registerTerminalProfileProvider: (id: string, profileProvider: unknown) => {
				s.terminalProfileProviders.set(id, profileProvider);
				return new Disposable(() => {
					if (s.terminalProfileProviders.get(id) === profileProvider) s.terminalProfileProviders.delete(id);
				});
			},
			registerTerminalQuickFixProvider: (id: string, quickFixProvider: unknown) => {
				s.terminalQuickFixProviders.set(id, quickFixProvider);
				return new Disposable(() => {
					if (s.terminalQuickFixProviders.get(id) === quickFixProvider) s.terminalQuickFixProviders.delete(id);
				});
			},
			registerTreeDataProvider: (viewId: string, treeDataProvider: TreeDataProvider<unknown>) => {
				s.registerTree(viewId, treeDataProvider);
				return new Disposable(() => s.send('treeView.dispose', [viewId]));
			},
			createTextEditorDecorationType: (options?: Record<string, unknown>) => {
				// GGS-patch: real decoration types. The renderable subset of the options
				// crosses to the workbench at creation (see editorDecorations.ts); the rest
				// of the options object is accepted and ignored, as the API shape promises.
				const key = `${s.ctx.extensionId}/${++s.statusSeq}/deco`;
				void s.bridge.request('decoration.type', [{ key, options: plainDecorationOptions(options) }]).catch(() => undefined);
				return {
					key,
					dispose: () => {
						void s.bridge.request('decoration.dispose', [{ key }]).catch(() => undefined);
					}
				} as { key: string; dispose(): void };
			},
			showOpenDialog: async (options?: { canSelectMany?: boolean; defaultUri?: Uri; filters?: Record<string, string[]>; title?: string; canSelectFolders?: boolean }) => {
				const picked = await s.bridge.request('dialog.open', [options ?? {}]) as (string | { fsPath?: string })[] | string | null | undefined;
				const paths = picked === null || picked === undefined ? [] : Array.isArray(picked) ? picked : [picked];
				return paths.length > 0 ? paths.map((entry) => Uri.file(pathOf(entry))) : undefined;
			},
			showSaveDialog: async (options?: { defaultUri?: Uri; filters?: Record<string, string[]>; title?: string }) => {
				const picked = await s.bridge.request('dialog.save', [options ?? {}]) as string | { fsPath?: string } | null | undefined;
				return picked ? Uri.file(pathOf(picked)) : undefined;
			},
			get activeTextEditor(): Record<string, unknown> | undefined {
				return s.activeEditor ? s.makeTextEditorProxy() : undefined;
			},
			get visibleTextEditors(): Record<string, unknown>[] {
				return s.activeEditor ? [s.makeTextEditorProxy()] : [];
			},
			onDidChangeActiveTextEditor: s.activeEditorChangedEmitter.event,
			onDidChangeVisibleTextEditors: s.visibleEditorsChanged.event,
			onDidChangeTextEditorSelection: s.selectionChanged.event,
			onDidChangeTextEditorVisibleRanges: silentEvent(),
			onDidChangeTextEditorOptions: silentEvent(),
			onDidChangeTextEditorViewColumn: silentEvent(),
			get activeColorTheme(): { kind: number } {
				return { kind: s.themeKind };
			},
			onDidChangeActiveColorTheme: s.themeChangedEmitter.event,
			showTextDocument: async (documentOrUri: Record<string, unknown> | Uri | string, columnOrOptions?: number | { selection?: Range; preview?: boolean; preserveFocus?: boolean; viewColumn?: number }) => {
				const options = typeof columnOrOptions === 'object' && columnOrOptions !== null ? columnOrOptions : {};
				const column = typeof columnOrOptions === 'number' ? columnOrOptions : options.viewColumn;
				// A ViewColumn as a placement the host understands: Beside (-2) and the
				// 1-based columns; Active (-1) and the default stay undefined (the active group).
				const placement = column === ViewColumn.Beside ? 'beside' : typeof column === 'number' && column >= 1 ? column : undefined;
				const target = documentOrUri as { uri?: Uri; fileName?: string };
				const uri = documentOrUri instanceof Uri ? documentOrUri : target.uri instanceof Uri ? target.uri : Uri.isUri(target.uri) ? target.uri : undefined;
				if (uri !== undefined && uri.scheme !== 'file' && uri.scheme !== 'untitled') {
					// A provider-scheme document — a package's virtual text (a chat view
					// opening its tool outputs and code blocks this way): the read-only
					// content tab. The shim holds the provider's text from `openTextDocument`;
					// the tab defaults to beside, so the view the link was clicked in (the
					// chat panel) keeps its half of the editor area.
					const remembered = s.documents.get(documentKey(uri.toString()));
					let text: string;
					if (remembered !== undefined) {
						text = remembered.text;
					} else {
						// The same local-first read `openTextDocument` takes — the host
						// round-trip's answer would call back into a ggs-node process
						// parked on this very call.
						const own = s.bridge.readDocProvider?.(uri) ?? null;
						text = own !== null
							? String((await own) ?? '')
							: String(await s.bridge.request('docProvider.read', [uri]).catch((error) => {
								shimLog('warn', `showTextDocument(${uri.toString()}) provider read failed: ${String(error)}`, error);
								return '';
							}) ?? '');
					}
					const title = uri.path.split(/[\\/]/).filter((part) => part !== '').pop() || uri.toString();
					await s.bridge.request('workspace.openContentTab', [title, uri.path, text, placement ?? 'beside']);
					return s.makeTextEditorProxy(uri.toString());
				}
				const path = typeof documentOrUri === 'string' ? documentOrUri : uri !== undefined ? s.hostPathOf(uri) : String(target.fileName ?? '');
				const selection = options.selection;
				await s.bridge.request('workspace.openFile', selection ? [path, selection.start.line + 1, selection.start.character + 1, placement] : [path, undefined, undefined, placement]);
				return s.makeTextEditorProxy(path, placement);
			},
			createTreeView: (viewId: string, options: { treeDataProvider: TreeDataProvider<unknown>; showCollapseAll?: boolean; canSelectMany?: boolean }) => {
				const registration = s.registerTree(viewId, options.treeDataProvider);
				const meta: { title?: string; description?: string; message?: string; badge?: { value: number; tooltip?: string } } = {};
				const pushMeta = () => s.send('treeView.meta', [viewId, meta]);
				return {
					get visible(): boolean {
						return registration.visible;
					},
					get selection(): unknown[] {
						return registration.selection;
					},
					get title(): string | undefined {
						return meta.title;
					},
					set title(value: string | undefined) {
						meta.title = value;
						pushMeta();
					},
					get description(): string | undefined {
						return meta.description;
					},
					set description(value: string | undefined) {
						meta.description = value;
						pushMeta();
					},
					get message(): string | undefined {
						return meta.message;
					},
					set message(value: string | undefined) {
						meta.message = value;
						pushMeta();
					},
					get badge(): { value: number; tooltip?: string } | undefined {
						return meta.badge;
					},
					set badge(value: { value: number; tooltip?: string } | undefined) {
						meta.badge = value;
						pushMeta();
					},
					onDidChangeVisibility: registration.visibilityChanged.event,
					onDidChangeSelection: registration.selectionChanged.event,
					onDidExpandElement: registration.expanded.event,
					onDidCollapseElement: registration.collapsed.event,
					onDidChangeCheckboxState: registration.checkboxChanged.event,
					/** The view shows itself (its section is revealed); the element is not
					 *  scrolled to or selected — the tree has no reveal-by-element yet. */
					reveal: async (_element: unknown, _options?: unknown) => {
						s.send('treeView.reveal', [viewId]);
					},
					dispose: () => {
						s.send('treeView.dispose', [viewId]);
						s.treeRegistrations.delete(viewId);
						registration.visibilityChanged.dispose();
						registration.selectionChanged.dispose();
					}
				};
			},
			get state(): { focused: boolean; active: boolean } {
				// The shim also runs in the real-Node extension host (nodeHost.ts), where no
				// `document` exists — the window simply reports focused there.
				const focused = typeof document === 'undefined' ? true : document.hasFocus();
				return { focused, active: focused };
			},
			onDidChangeWindowState: windowStateChanged.event,
			onDidChangeActiveNotebookEditor: s.activeNotebookEditorChanged.event,
			onDidChangeNotebookEditorSelection: s.notebookEditorSelectionChanged.event,
			onDidChangeNotebookEditorVisibleRanges: s.notebookEditorVisibleRangesChanged.event,
			onDidChangeVisibleNotebookEditors: s.visibleNotebookEditorsChanged.event,
			/** The terminal events: open, close and active-terminal changes for terminals created
			 *  through `window.createTerminal`. */
			onDidOpenTerminal: terminalOpened.event,
			onDidCloseTerminal: terminalClosed.event,
			onDidChangeActiveTerminal: activeTerminalChanged.event,
			onDidChangeTerminalState: terminalStateChanged.event,
			onDidStartTerminalShellExecution: silentEvent() as never,
			onDidEndTerminalShellExecution: silentEvent() as never,
			onDidChangeTerminalShellIntegration: silentEvent() as never,
			get activeNotebookEditor(): Record<string, unknown> | undefined {
				return s.activeNotebookEditor;
			},
			get visibleNotebookEditors(): readonly Record<string, unknown>[] {
				return [...s.notebookEditors];
			},
			get notebookEditors(): readonly Record<string, unknown>[] {
				return [...s.notebookEditors];
			},
			showNotebookDocument: async (document: Record<string, unknown>, options?: { viewColumn?: number; selections?: unknown[]; preserveFocus?: boolean }) => {
				let selections = Array.isArray(options?.selections) ? [...options.selections] : [];
				const visibleRanges: unknown[] = [];
				const editor: Record<string, unknown> = {
					notebook: document,
					get selection() { return selections[0]; },
					set selection(value: unknown) {
						selections = value !== undefined ? [value] : [];
						s.notebookEditorSelectionChanged.fire({ notebookEditor: editor, selections });
					},
					get selections() { return selections; },
					set selections(value: unknown[]) {
						selections = Array.isArray(value) ? [...value] : [];
						s.notebookEditorSelectionChanged.fire({ notebookEditor: editor, selections });
					},
					visibleRanges,
					viewColumn: options?.viewColumn ?? ViewColumn.One,
					revealRange: (range: unknown) => {
						visibleRanges.splice(0, visibleRanges.length, range);
						s.notebookEditorVisibleRangesChanged.fire({ notebookEditor: editor, visibleRanges: [...visibleRanges] });
					}
				};
				s.notebookEditors.push(editor);
				s.activeNotebookEditor = editor;
				s.visibleNotebookEditorsChanged.fire([...s.notebookEditors]);
				s.activeNotebookEditorChanged.fire(editor);
				return editor;
			}
	};
}
