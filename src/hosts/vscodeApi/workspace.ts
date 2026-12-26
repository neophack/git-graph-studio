// The `workspace` namespace: folders, configuration (the WorkspaceConfiguration
// class), the document table surface (openTextDocument, watchers, save), the
// provider registrations, applyEdit and the confined filesystem.

import { CancellationTokenNone, Disposable, EventEmitter, silentEvent, CancellationToken } from './types/events';
import { Uri, pathOf, rehydrateUris } from './types/uri';
import { RelativePattern, WorkspaceEdit, FileSystemError } from './types/values';
import { ConfigurationTarget } from './types/enums';
import { applyTextEditsToText } from './bridge';
import type { HostBridge, HostContext, SerializableTextEdit } from './bridge';
import { configurationChangeEvent } from './configuration';
import { documentKey, documentView, isInsideFolder } from './documents';
import { decodeBase64, encodeBase64, watcherGlobMatches } from './util';
import { makeNotebookDocument } from './inert';
import { shimLog } from './shimLog';
import type { ShimState } from './state';

const configInternals = new WeakMap<
	WorkspaceConfiguration,
	{ ctx: HostContext; bridge: HostBridge; section: string; onChanged?: (keys: string[]) => void }
>();

class WorkspaceConfiguration {
	[key: string]: unknown;
	constructor(ctx: HostContext, bridge: HostBridge, section: string, onChanged?: (keys: string[]) => void) {
		// Store host plumbing off the instance so `JSON.stringify(config)` and `Object.keys(config)`
		// expose only the section's own settings, matching VS Code's WorkspaceConfiguration
		// (extensions such as vscode-office embed `JSON.stringify({ config: getConfiguration(...) })`
		// inside a single-quoted HTML data attribute; leaking `ctx` bloats it and breaks parsing).
		configInternals.set(this, { ctx, bridge, section, onChanged });
		// VS Code's configuration object carries the section's values as properties too.
		for (const leaf of this.leafKeys(section)) {
			const rest = section === '' ? leaf : leaf.slice(section.length + 1);
			const head = rest.split('.')[0]!;
			if (head === '' || head in this || ['get', 'has', 'update', 'inspect'].includes(head)) continue;
			Object.defineProperty(this, head, { enumerable: true, configurable: true, get: () => this.get(head) });
		}
	}

	private key(setting: string): string {
		const { section } = configInternals.get(this)!;
		return section === '' ? setting : setting === '' ? section : `${section}.${setting}`;
	}

	/** Every defined key under a prefix (defaults and overrides alike). */
	private leafKeys(prefix: string): string[] {
		const { ctx } = configInternals.get(this)!;
		const keys = new Set([...Object.keys(ctx.defaults ?? {}), ...Object.keys(ctx.settings)]);
		return [...keys].filter((key) => prefix === '' || key === prefix || key.startsWith(`${prefix}.`));
	}

	private valueOf(full: string): unknown {
		const { ctx } = configInternals.get(this)!;
		if (full in ctx.settings) return ctx.settings[full];
		if (ctx.defaults && full in ctx.defaults) return ctx.defaults[full];
		// A sub-section: assemble it from its leaves (deep copies — VS Code's are frozen).
		const leaves = this.leafKeys(full).filter((key) => key !== full);
		if (leaves.length === 0) return undefined;
		const out: Record<string, unknown> = {};
		for (const leaf of leaves) {
			const path = leaf.slice(full.length + 1).split('.');
			let node = out;
			for (const part of path.slice(0, -1)) node = (node[part] = typeof node[part] === 'object' && node[part] !== null ? node[part] : {}) as Record<string, unknown>;
			node[path[path.length - 1]!] = structuredCopy(this.valueOf(leaf));
		}
		return out;
	}

	get<T = unknown>(setting: string, defaultValue?: T): T {
		const value = this.valueOf(this.key(setting));
		return (value === undefined ? defaultValue : structuredCopy(value)) as T;
	}

	has(setting: string): boolean {
		return this.valueOf(this.key(setting)) !== undefined;
	}

	async update(setting: string, value: unknown, _target?: ConfigurationTarget | boolean | null, _overrideInLanguage?: boolean): Promise<void> {
		const { ctx, bridge, onChanged } = configInternals.get(this)!;
		const key = this.key(setting);
		const changed = JSON.stringify(ctx.settings[key]) !== JSON.stringify(value);
		if (value === undefined) delete ctx.settings[key];
		else ctx.settings[key] = value;
		await bridge.request('settings.update', [ctx.extensionId, key, value]);
		// VS Code fires `onDidChangeConfiguration` for the extension's own update too. The
		// host's `configChanged` push that follows diffs against the value written above and
		// finds nothing, so the event fires here or never (git-graph-rs's `enableLog`
		// toggle never reached its logger before).
		if (changed) onChanged?.([key]);
	}

	/** Where a value comes from: its default and the (single, global-scope) override. */
	inspect<T = unknown>(setting: string): { key: string; defaultValue?: T; globalValue?: T; workspaceValue?: T; workspaceFolderValue?: T; defaultLanguageValue?: T; globalLanguageValue?: T; workspaceLanguageValue?: T; workspaceFolderLanguageValue?: T; languageIds?: string[] } | undefined {
		// Always an object: a package reads `inspect(key).globalValue` for keys it declared
		// (ms-python migrates settings that way), and a key this host has no default for yet
		// must read as "unset", not crash the activation.
		const { ctx } = configInternals.get(this)!;
		const key = this.key(setting);
		const defaultValue = ctx.defaults?.[key] as T | undefined;
		const globalValue = ctx.settings[key] as T | undefined;
		return { key, defaultValue: structuredCopy(defaultValue), globalValue: structuredCopy(globalValue), workspaceValue: undefined, workspaceFolderValue: undefined };
	}
}

/** A deep copy of a JSON-shaped value (a configuration object an extension may mutate). */
function structuredCopy<T>(value: T): T {
	if (value === null || typeof value !== 'object') return value;
	try {
		return typeof structuredClone === 'function' ? structuredClone(value) : (JSON.parse(JSON.stringify(value)) as T);
	} catch {
		try {
			return JSON.parse(JSON.stringify(value)) as T;
		} catch {
			return value;
		}
	}
}

export function buildWorkspace(s: ShimState) {
	/** Map a host fs failure onto VS Code's `FileSystemError` codes (extensions test
	 *  `error.code === 'FileNotFound'`). */
	function fsError(error: unknown, uri: Uri | string): FileSystemError {
		const text = String(error);
		const target = typeof uri === 'string' ? uri : uri.toString();
		if (/not found|cannot find|no such file|os error 2\b|os error 3\b/i.test(text)) return FileSystemError.FileNotFound(target);
		if (/already exists|os error 80\b|os error 183\b/i.test(text)) return FileSystemError.FileExists(target);
		if (/is a directory|os error 21\b/i.test(text)) return FileSystemError.FileIsADirectory(target);
		if (/not a directory|os error 20\b|os error 267\b/i.test(text)) return FileSystemError.FileNotADirectory(target);
		if (/denied|permission|outside the workspace|os error 5\b|os error 13\b/i.test(text)) return FileSystemError.NoPermissions(`${target}: ${text}`);
		return FileSystemError.Unavailable(`${target}: ${text}`);
	}

	const fsOp = async (name: string, uri: Uri | string, to?: Uri | string, data?: string): Promise<unknown> => {
		try {
			return await s.bridge.request('fs.op', [name, s.hostPathOf(uri), to === undefined ? undefined : s.hostPathOf(to), data]);
		} catch (error) {
			const mapped = fsError(error, uri);
			// A missing file is an ordinary answer (extensions probe for configs); anything
			// else is an anomaly worth the log.
			if (mapped.code !== 'FileNotFound') shimLog('warn', `workspace.fs.${name}(${s.hostPathOf(uri)}) failed: ${String(error)}`);
			throw mapped;
		}
	};

	const localFsProviders = new Map<string, {
		readFile?: (uri: unknown) => unknown;
		writeFile?: (uri: unknown, content: Uint8Array, options?: unknown) => unknown;
		readDirectory?: (uri: unknown) => unknown;
		createDirectory?: (uri: unknown) => unknown;
		delete?: (uri: unknown, options?: unknown) => unknown;
		rename?: (uri: unknown, to: unknown, options?: unknown) => unknown;
		copy?: (uri: unknown, to: unknown, options?: unknown) => unknown;
		stat?: (uri: unknown) => unknown;
	}>();
	const isLocalFileUri = (uri: Uri | string): boolean => typeof uri === 'string' || uri.scheme === 'file';
	const schemeOf = (uri: Uri | string): string => (typeof uri === 'string' ? 'file' : uri.scheme);
	const toUriObj = (uri: Uri | string): Uri => (typeof uri === 'string' ? Uri.file(uri) : uri);
	const fsProviderFor = (uri: Uri | string) => (isLocalFileUri(uri) ? undefined : localFsProviders.get(schemeOf(uri)));
	const runNativeFs = async <T>(name: string, uri: Uri | string, fn: () => Promise<T>): Promise<T> => {
		try {
			return await fn();
		} catch (error) {
			const mapped = fsError(error, uri);
			if (mapped.code !== 'FileNotFound') shimLog('warn', `workspace.fs.${name}(${s.hostPathOf(uri)}) failed: ${String(error)}`);
			throw mapped;
		}
	};
	const fileSystem = {
		readFile: async (uri: Uri | string) => {
			const provider = fsProviderFor(uri);
			if (provider?.readFile) {
				const raw = await Promise.resolve(provider.readFile(toUriObj(uri)));
				return raw instanceof Uint8Array ? raw : new Uint8Array((raw as ArrayLike<number>) ?? []);
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				return runNativeFs('read', uri, () => s.bridge.nativeFs!.readFile(s.hostPathOf(uri)));
			}
			return decodeBase64(((await fsOp('read', uri)) as { data: string }).data);
		},
		writeFile: async (uri: Uri | string, content: Uint8Array) => {
			const bytes = content instanceof Uint8Array ? content : new Uint8Array(content ?? []);
			const provider = fsProviderFor(uri);
			if (provider?.writeFile) {
				await Promise.resolve(provider.writeFile(toUriObj(uri), bytes, { create: true, overwrite: true }));
				return;
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				await runNativeFs('write', uri, () => s.bridge.nativeFs!.writeFile(s.hostPathOf(uri), bytes));
				return;
			}
			await fsOp('write', uri, undefined, encodeBase64(bytes));
		},
		// `access`: F_OK semantics — a readable stat answers, a missing path rejects.
		access: async (uri: Uri | string) => {
			const provider = fsProviderFor(uri);
			if (provider?.stat) {
				await Promise.resolve(provider.stat(toUriObj(uri)));
				return undefined;
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				await runNativeFs('stat', uri, () => s.bridge.nativeFs!.stat(s.hostPathOf(uri)));
				return undefined;
			}
			await fsOp('stat', uri);
			return undefined;
		},
		readDirectory: async (uri: Uri | string) => {
			const provider = fsProviderFor(uri);
			if (provider?.readDirectory) {
				return (await Promise.resolve(provider.readDirectory(toUriObj(uri)))) as [string, number][];
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				return runNativeFs('list', uri, () => s.bridge.nativeFs!.readDirectory(s.hostPathOf(uri)));
			}
			return (((await fsOp('list', uri)) as { name: string; type?: number; kind?: number }[]).map((entry) => [entry.name, entry.type ?? entry.kind ?? 0])) as [string, number][];
		},
		createDirectory: (uri: Uri | string) => {
			const provider = fsProviderFor(uri);
			if (provider?.createDirectory) {
				return Promise.resolve(provider.createDirectory(toUriObj(uri))).then(() => undefined);
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				return runNativeFs('mkdir', uri, () => s.bridge.nativeFs!.createDirectory(s.hostPathOf(uri)));
			}
			return fsOp('mkdir', uri).then(() => undefined);
		},
		delete: (uri: Uri | string, options?: { recursive?: boolean; useTrash?: boolean }) => {
			const provider = fsProviderFor(uri);
			if (provider?.delete) {
				return Promise.resolve(provider.delete(toUriObj(uri), options ?? { recursive: false })).then(() => undefined);
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				return runNativeFs('delete', uri, () => s.bridge.nativeFs!.delete(s.hostPathOf(uri), options));
			}
			return fsOp('delete', uri).then(() => undefined);
		},
		rename: (uri: Uri | string, to: Uri | string, options?: { overwrite?: boolean }) => {
			const provider = fsProviderFor(uri);
			if (provider?.rename && !isLocalFileUri(to) && schemeOf(to) === schemeOf(uri)) {
				return Promise.resolve(provider.rename(toUriObj(uri), toUriObj(to), options ?? { overwrite: false })).then(() => undefined);
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri) && isLocalFileUri(to)) {
				return runNativeFs('rename', uri, () => s.bridge.nativeFs!.rename(s.hostPathOf(uri), s.hostPathOf(to), options));
			}
			return fsOp('rename', uri, to).then(() => undefined);
		},
		copy: async (uri: Uri | string, to: Uri | string, options?: { overwrite?: boolean }) => {
			const provider = fsProviderFor(uri);
			if (provider?.copy && !isLocalFileUri(to) && schemeOf(to) === schemeOf(uri)) {
				await Promise.resolve(provider.copy(toUriObj(uri), toUriObj(to), options ?? { overwrite: false }));
				return;
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri) && isLocalFileUri(to)) {
				await runNativeFs('copy', uri, () => s.bridge.nativeFs!.copy(s.hostPathOf(uri), s.hostPathOf(to), options));
				return;
			}
			const data = await fileSystem.readFile(uri);
			await fileSystem.writeFile(to, data);
		},
		isWritableFileSystem: (scheme: string) => scheme === 'file' || Boolean(localFsProviders.get(scheme)?.writeFile),
		stat: async (uri: Uri | string) => {
			const provider = fsProviderFor(uri);
			if (provider?.stat) {
				return await Promise.resolve(provider.stat(toUriObj(uri)));
			}
			if (s.bridge.nativeFs && isLocalFileUri(uri)) {
				return runNativeFs('stat', uri, () => s.bridge.nativeFs!.stat(s.hostPathOf(uri)));
			}
			const stat = (await fsOp('stat', uri)) as { type: number; size: number; mtime: number; ctime?: number };
			return { type: stat.type, ctime: stat.ctime ?? stat.mtime, mtime: stat.mtime, size: stat.size, permissions: undefined };
		}
	};

	/** One WorkspaceEdit (the class, or the plain `{ changes }` / LSP `documentChanges`
	 *  shapes a converted edit arrives in) as an ordered operation list. */
	function workspaceEditOperations(edit: unknown): ({ kind: 'text'; path: string; edits: SerializableTextEdit[] } | { kind: 'create' | 'delete'; path: string; options?: Record<string, unknown> } | { kind: 'rename'; path: string; to: string; options?: Record<string, unknown> })[] {
		const out: ReturnType<typeof workspaceEditOperations> = [];
		const pushText = (path: string, edits: SerializableTextEdit[]) => {
			const last = out[out.length - 1];
			if (last?.kind === 'text' && last.path === path) last.edits.push(...edits);
			else if (edits.length > 0) out.push({ kind: 'text', path, edits });
		};
		const uriPath = (value: unknown): string => {
			if (typeof value === 'string') return s.hostPathOf(Uri.parse(value));
			return s.hostPathOf(value instanceof Uri ? value : (rehydrateUris(value) as Uri));
		};
		if (edit instanceof WorkspaceEdit) {
			for (const operation of edit._operations) {
				if (operation.kind === 'text') pushText(s.hostPathOf(operation.uri), s.serializeEdits([operation.edit]));
				else if (operation.kind === 'rename') out.push({ kind: 'rename', path: s.hostPathOf(operation.uri), to: s.hostPathOf(operation.newUri), options: operation.options });
				else out.push({ kind: operation.kind, path: s.hostPathOf(operation.uri), options: operation.options as Record<string, unknown> | undefined });
			}
			return out;
		}
		const plain = (edit ?? {}) as { changes?: Record<string, unknown[]>; documentChanges?: unknown[] };
		for (const change of plain.documentChanges ?? []) {
			const entry = change as { textDocument?: { uri?: unknown }; edits?: unknown[]; kind?: string; uri?: unknown; oldUri?: unknown; newUri?: unknown; options?: Record<string, unknown> };
			if (entry.textDocument) pushText(uriPath(entry.textDocument.uri), s.serializeEdits(entry.edits ?? []));
			else if (entry.kind === 'rename') out.push({ kind: 'rename', path: uriPath(entry.oldUri), to: uriPath(entry.newUri), options: entry.options });
			else if (entry.kind === 'create' || entry.kind === 'delete') out.push({ kind: entry.kind, path: uriPath(entry.uri), options: entry.options });
		}
		for (const [uri, edits] of Object.entries(plain.changes ?? {})) pushText(uriPath(uri), s.serializeEdits(edits ?? []));
		return out;
	}

	/** `workspace.applyEdit`: every operation in order — open editors take their text edits
	 *  through CodeMirror; closed files are read, spliced and written back through
	 *  `workspace.fs`; file operations run through the same confined filesystem. The answer
	 *  is whether every operation applied (a failure is logged with its cause). */
	async function applyWorkspaceEdit(edit: unknown): Promise<boolean> {
		try {
			for (const operation of workspaceEditOperations(edit)) {
				if (operation.kind === 'text') {
					const applied = await s.bridge.request('editor.applyEdits', [operation.path, operation.edits]);
					if (applied === true) continue;
					const read = (await fsOp('read', operation.path)) as { data: string };
					const after = applyTextEditsToText(new TextDecoder().decode(decodeBase64(read.data)), operation.edits);
					await fsOp('write', operation.path, undefined, encodeBase64(new TextEncoder().encode(after)));
					const known = s.documents.get(documentKey(operation.path));
					if (known) {
						const remembered = s.rememberDocument(operation.path, after, known.languageId);
						if (remembered.changed) s.fireDocumentChange(remembered.state, remembered.previous);
					}
				} else if (operation.kind === 'create') {
					const exists = await fsOp('stat', operation.path).then(() => true, () => false);
					if (exists && operation.options?.ignoreIfExists) continue;
					if (exists && !operation.options?.overwrite) throw FileSystemError.FileExists(operation.path);
					const targetUri = Uri.file(operation.path);
					s.filesWillCreate.fire({ token: CancellationTokenNone, files: [targetUri], waitUntil: () => undefined });
					const contents = operation.options?.contents instanceof Uint8Array ? operation.options.contents : new Uint8Array();
					await fsOp('write', operation.path, undefined, encodeBase64(contents));
					s.filesCreated.fire({ files: [targetUri] });
				} else if (operation.kind === 'delete') {
					const exists = await fsOp('stat', operation.path).then(() => true, () => false);
					if (!exists && operation.options?.ignoreIfNotExists) continue;
					const targetUri = Uri.file(operation.path);
					s.filesWillDelete.fire({ token: CancellationTokenNone, files: [targetUri], waitUntil: () => undefined });
					await fsOp('delete', operation.path);
					s.filesDeleted.fire({ files: [targetUri] });
				} else if ('to' in operation) {
					const oldUri = Uri.file(operation.path);
					const newUri = Uri.file(operation.to);
					s.filesWillRename.fire({ token: CancellationTokenNone, files: [{ oldUri, newUri }], waitUntil: () => undefined });
					await fsOp('rename', operation.path, operation.to);
					s.filesRenamed.fire({ files: [{ oldUri, newUri }] });
				}
			}
			return true;
		} catch (error) {
			shimLog('error', `workspace.applyEdit failed: ${String(error)}`, error);
			return false;
		}
	}

	/** The folder list as a WorkspaceFolder array (VS Code answers undefined for none). */
	const foldersOrUndefined = () => (s.workspaceFolders.length > 0 ? s.workspaceFolders : undefined);
	const folderFor = (uriOrPath?: Uri | string) => {
		const path = uriOrPath === undefined ? undefined : pathOf(uriOrPath as Uri | string);
		if (path === undefined || path === '') return undefined;
		// The deepest containing folder wins (nested folders in a multi-root workspace).
		return [...s.workspaceFolders].sort((a, b) => b.uri.fsPath.length - a.uri.fsPath.length).find((folder) => isInsideFolder(path, folder.uri.fsPath));
	};

	return {
			get workspaceFolders() {
				return foldersOrUndefined();
			},
			onDidChangeWorkspaceFolders: s.workspaceFoldersChanged.event,
			/** Workspace trust: everything the frame runs is the user's own installed package. */
			isTrusted: true,
			onDidGrantWorkspaceTrust: silentEvent() as never,
			workspaceFile: undefined,
			getWorkspaceFolder: (uriOrPath?: Uri | string) => folderFor(uriOrPath),
			get rootPath(): string | undefined {
				return s.workspaceFolders[0]?.uri.fsPath;
			},
			get name(): string | undefined {
				return s.workspaceFolders.length === 0 ? undefined : s.workspaceFolders.length > 1 ? `${s.workspaceFolders[0]!.name} (Workspace)` : s.workspaceFolders[0]!.name;
			},
			updateWorkspaceFolders: (start: number, deleteCount: number | undefined | null, ...foldersToAdd: { uri: Uri; name?: string }[]) => {
				if (start < 0 || start > s.workspaceFolders.length) return false;
				const delCount = Math.max(0, Math.min(deleteCount ?? 0, s.workspaceFolders.length - start));
				const existingKeys = new Set(s.workspaceFolders.map((f) => documentKey(f.uri.fsPath).toLowerCase()));
				const removed = s.workspaceFolders.slice(start, start + delCount);
				for (const r of removed) existingKeys.delete(documentKey(r.uri.fsPath).toLowerCase());
				const added: { uri: Uri; name: string; index: number }[] = [];
				for (const entry of foldersToAdd) {
					if (!entry?.uri) continue;
					const uri = entry.uri instanceof Uri ? entry.uri : Uri.file(pathOf(entry.uri));
					const key = documentKey(uri.fsPath).toLowerCase();
					if (existingKeys.has(key)) continue;
					existingKeys.add(key);
					const name = entry.name || uri.fsPath.split(/[\/]/).filter(Boolean).pop() || uri.fsPath;
					added.push({ uri, name, index: 0 });
				}
				s.workspaceFolders.splice(start, delCount, ...added);
				s.workspaceFolders.forEach((folder, idx) => { folder.index = idx; });
				if (added.length > 0 || removed.length > 0) {
					s.workspaceFoldersChanged.fire({ added, removed });
				}
				return true;
			},
			getConfiguration: (() => {
				const configCache = new Map<string, WorkspaceConfiguration>();
				const clearCache = () => configCache.clear();
				s.clearConfigCache = clearCache;
				s.configurationChanged.event(clearCache);
				return (section = '', _scope?: unknown) => {
					const key = section ?? '';
					let cached = configCache.get(key);
					if (!cached) {
						cached = new WorkspaceConfiguration(s.ctx, s.bridge, key, (keys) => {
							configCache.clear();
							s.configurationChanged.fire(configurationChangeEvent(keys));
						});
						configCache.set(key, cached);
					}
					return cached;
				};
			})(),
			onDidChangeConfiguration: s.configurationChanged.event,
			/** The provider object stays in the frame; the host remembers which frame answers the
			 *  scheme, and its `vscode.open` / `vscode.diff` call back here for the text. */
			registerTextDocumentContentProvider: (scheme: string, provider: unknown) => {
				s.bridge.registerDocProvider?.(scheme, provider as { provideTextDocumentContent?: (uri: unknown) => unknown });
				s.send('docProvider.register', [scheme]);
				return new Disposable(() => {
					s.bridge.unregisterDocProvider?.(scheme);
					s.send('docProvider.unregister', [scheme]);
				});
			},
			/** The read half is served: the provider parks in this frame and the host
			 *  remembers the scheme, its `vscode.open` / `vscode.diff` asking the text back
			 *  through `fsProvider.read` (claude-code's change-review diffs stage both sides
			 *  in its in-memory `_claude_*_fs_*` schemes). watch and the directory members
			 *  stay the extension's own — the host never enumerates a package's VFS. */
			registerFileSystemProvider: (scheme: string, provider: unknown, _options?: unknown) => {
				const readable = (provider ?? {}) as { readFile?: (uri: unknown) => unknown };
				localFsProviders.set(scheme, readable as never);
				s.bridge.registerFsProvider?.(scheme, readable);
				s.send('fsProvider.register', [scheme]);
				return new Disposable(() => {
					if (localFsProviders.get(scheme) === readable) localFsProviders.delete(scheme);
					s.bridge.unregisterFsProvider?.(scheme);
					s.send('fsProvider.unregister', [scheme]);
				});
			},
			registerNotebookSerializer: (notebookType: string, serializer: { deserializeNotebook?: (content: Uint8Array, token: unknown) => unknown; serializeNotebook?: (data: unknown, token: unknown) => unknown }, options?: unknown) => {
				const entry = { serializer, options };
				s.notebookSerializers.set(notebookType, entry);
				return new Disposable(() => {
					if (s.notebookSerializers.get(notebookType) === entry) s.notebookSerializers.delete(notebookType);
				});
			},
			openNotebookDocument: async (uriOrType: Uri | string, content?: { cells?: unknown[]; metadata?: Record<string, unknown> }) => {
				if (typeof uriOrType === 'string') {
					const uri = Uri.from({ scheme: 'untitled', path: `Untitled-${++s.untitledSeq}.${uriOrType}` });
					const doc = makeNotebookDocument(uri, uriOrType, content ?? { cells: [] });
					s.notebookDocuments.set(uri.toString(), doc);
					s.notebookDocumentOpened.fire(doc);
					return doc;
				}
				const uri = uriOrType instanceof Uri ? uriOrType : (rehydrateUris(uriOrType) as Uri);
				const key = uri.toString();
				const existing = s.notebookDocuments.get(key);
				if (existing) return existing;
				let notebookType = 'jupyter-notebook';
				let data: { cells?: unknown[]; metadata?: Record<string, unknown> } = { cells: [] };
				const bytes = await fileSystem.readFile(uri).catch(() => new Uint8Array());
				const firstSerializer = s.notebookSerializers.entries().next().value as [string, { serializer: { deserializeNotebook?: (c: Uint8Array, t: unknown) => unknown } }] | undefined;
				if (firstSerializer && typeof firstSerializer[1].serializer.deserializeNotebook === 'function') {
					notebookType = firstSerializer[0];
					const parsed = await Promise.resolve(firstSerializer[1].serializer.deserializeNotebook(bytes, CancellationTokenNone));
					if (parsed && typeof parsed === 'object') data = parsed as typeof data;
				}
				const doc = makeNotebookDocument(uri, notebookType, data);
				s.notebookDocuments.set(key, doc);
				s.notebookDocumentOpened.fire(doc);
				return doc;
			},
			registerTaskProvider: (type: string, provider: unknown) => {
				const reg = s.tasksApi?.registerTaskProvider as ((t: string, p: unknown) => Disposable) | undefined;
				return reg ? reg(type, provider) : new Disposable(() => undefined);
			},
			onDidSaveTextDocument: s.documentSaved.event,
			onDidChangeTextDocument: s.documentChanged.event,
			onWillSaveTextDocument: (listener: (event: { document: Record<string, unknown>; reason: number; waitUntil: (thenable: PromiseLike<unknown>) => void }) => unknown, thisArgs?: unknown, disposables?: { dispose(): unknown }[]) => {
				const first = s.willSaveListeners.size === 0;
				const entry = { listener, thisArgs };
				s.willSaveListeners.add(entry);
				if (first) s.send('workspace.willSaveRegister', []);
				const disposable = new Disposable(() => {
					s.willSaveListeners.delete(entry);
					if (s.willSaveListeners.size === 0) s.send('workspace.willSaveUnregister', []);
				});
				disposables?.push(disposable);
				return disposable;
			},
			onDidOpenTextDocument: s.documentOpened.event,
			onDidCloseTextDocument: s.documentClosed.event,
			onDidCreateFiles: s.filesCreated.event,
			onDidDeleteFiles: s.filesDeleted.event,
			onDidRenameFiles: s.filesRenamed.event,
			onWillCreateFiles: s.filesWillCreate.event,
			onWillDeleteFiles: s.filesWillDelete.event,
			onWillRenameFiles: s.filesWillRename.event,
			onDidOpenNotebookDocument: s.notebookDocumentOpened.event,
			onDidCloseNotebookDocument: s.notebookDocumentClosed.event,
			onDidSaveNotebookDocument: s.notebookDocumentSaved.event,
			onDidChangeNotebookDocument: s.notebookDocumentChanged.event,
			/** The document for a Uri / path — read without opening an editor (VS Code's
			 *  contract: `showTextDocument` opens one). The in-memory `{ content }` form
			 *  answers an untitled document. */
			openTextDocument: async (uriPathOrOptions?: Uri | string | { content?: string; language?: string }) => {
				if (uriPathOrOptions === undefined || (uriPathOrOptions !== null && typeof uriPathOrOptions === 'object' && !(uriPathOrOptions instanceof Uri) && !Uri.isUri(uriPathOrOptions) && typeof (uriPathOrOptions as { fsPath?: unknown }).fsPath !== 'string')) {
					const options = (uriPathOrOptions ?? {}) as { content?: string; language?: string };
					const name = `Untitled-${++s.untitledSeq}`;
					const { state } = s.rememberDocument(name, options.content ?? '', options.language ?? 'plaintext', Uri.from({ scheme: 'untitled', path: name }));
					s.documentOpened.fire(documentView(state, async () => false));
					return documentView(state, async () => false);
				}
				const uri = typeof uriPathOrOptions === 'string' ? Uri.file(uriPathOrOptions) : (rehydrateUris(uriPathOrOptions) as Uri);
				if (uri.scheme !== 'file') {
					// A provider scheme. This side's own registration answers first — a
					// ggs-node package's blocking s.bridge must not take the host round-trip,
					// whose answer calls back into this same parked JS thread (the
					// `vscode.diff` reentry deadlock class). Another extension's scheme
					// falls to the host's global provider lookup, as before.
					const own = s.bridge.readDocProvider?.(uri) ?? null;
					let text: unknown;
					try {
						text = own !== null ? await own : await s.bridge.request('docProvider.read', [uri]);
					} catch (error) {
						shimLog('warn', `openTextDocument(${uri.toString()}) failed: ${String(error)}`, error);
						throw error;
					}
					const { state } = s.rememberDocument(uri.toString(), String(text ?? ''), 'plaintext', uri);
					return documentView(state, async () => false);
				}
				const path = s.hostPathOf(uri);
				const known = s.documents.get(documentKey(path));
				if (known) return s.makeTextDocument(path);
				let read: { text?: string; languageId?: string } | null = null;
				try {
					read = (await s.bridge.request('workspace.readText', [path])) as { text?: string; languageId?: string } | null;
				} catch (error) {
					shimLog('warn', `openTextDocument(${path}) failed: ${String(error)}`, error);
					throw fsError(error, uri);
				}
				const { state, opened } = s.rememberDocument(path, read?.text ?? '', read?.languageId ?? '');
				if (opened) s.documentOpened.fire(documentView(state, () => s.saveDocument(path)));
				return s.makeTextDocument(path);
			},
			applyEdit: (edit: unknown, _metadata?: unknown) => applyWorkspaceEdit(edit),
			asRelativePath: (pathOrUri: string | Uri, includeWorkspaceFolder?: boolean) => {
				const path = typeof pathOrUri === 'string' ? pathOrUri : pathOrUri.fsPath;
				const folder = folderFor(path);
				if (!folder) return path;
				const relative = documentKey(path).slice(documentKey(folder.uri.fsPath).replace(/\/+$/, '').length).replace(/^\//, '');
				const withFolder = includeWorkspaceFolder ?? s.workspaceFolders.length > 1;
				return withFolder && s.workspaceFolders.length > 1 ? `${folder.name}/${relative}` : relative;
			},
			createFileSystemWatcher: (pattern: unknown, ignoreCreate = false, ignoreChange = false, ignoreDelete = false) => {
				// A string pattern watches the first workspace folder (an absolute one carries
				// its own base); a RelativePattern carries its base (a repository, typically).
				const asObject = pattern !== null && typeof pattern === 'object' ? pattern as { baseUri?: Uri; base?: unknown; pattern?: unknown } : null;
				let baseRaw = asObject !== null
					? (asObject.baseUri ? asObject.baseUri.fsPath : typeof asObject.base === 'string' ? asObject.base : pathOf(asObject.base as Uri))
					: (s.workspaceFolders[0]?.uri.fsPath ?? '');
				let glob = String((asObject !== null ? asObject.pattern : pattern) ?? '**');
				if (asObject === null && /^([A-Za-z]:)?[\\/]/.test(glob)) {
					// An absolute string pattern: split at the first wildcard segment.
					const segments = glob.replace(/\\/g, '/').split('/');
					const firstWild = segments.findIndex((segment) => /[*?{[]/.test(segment));
					const cut = firstWild === -1 ? segments.length - 1 : firstWild;
					baseRaw = segments.slice(0, cut).join('/');
					glob = segments.slice(cut).join('/') || '**';
				}
				const base = documentKey(baseRaw).replace(/\/+$/, '').toLowerCase();
				const changed = new EventEmitter<Uri>();
				const created = new EventEmitter<Uri>();
				const deleted = new EventEmitter<Uri>();
				const fire = (emitter: EventEmitter<Uri>, absolute: string) => emitter.fire(Uri.file(absolute));
				// The frame's own saves count too (VS Code's watcher sees them).
				const saveSub = s.documentSaved.event((document) => {
					if (ignoreChange) return;
					const fileName = String((document as { fileName?: string }).fileName ?? '');
					const normalized = documentKey(fileName).toLowerCase();
					if (normalized.startsWith(base + '/') && watcherGlobMatches(glob, normalized.slice(base.length + 1))) fire(changed, fileName);
				});
				// The host's watcher batches: every changed working-tree path under the base
				// fires, and the batch names its kinds — a creation fires onDidCreate, a
				// removal onDidDelete, the remaining paths onDidChange (VS Code's three
				// events, each carrying its own kind). A `.git/` change fires the
				// pattern-matched HEAD event.
				const fsSub = s.fsChanged.event((batch) => {
					if (ignoreCreate && ignoreDelete && ignoreChange) return;
					const root = documentKey(batch.root).replace(/\/+$/, '').toLowerCase();
					if (!base.startsWith(root) && !root.startsWith(base)) return;
					const createdSet = new Set(batch.created ?? []);
					const deletedSet = new Set(batch.deleted ?? []);
					const plain: string[] = [];
					for (const relative of batch.paths) {
						const full = `${root}/${relative}`;
						if (base !== '' && !full.startsWith(base + '/')) continue;
						const rest = full.slice(base === '' ? root.length + 1 : base.length + 1);
						if (!watcherGlobMatches(glob, rest)) continue;
						const absolute = `${batch.root.replace(/[\\/]+$/, '')}/${relative}`;
						if (createdSet.has(relative)) {
							if (!ignoreCreate) fire(created, absolute);
						} else if (deletedSet.has(relative)) {
							if (!ignoreDelete) fire(deleted, absolute);
						} else if (!ignoreChange) {
							plain.push(absolute);
						}
					}
					if (!ignoreChange) {
						for (const absolute of plain) fire(changed, absolute);
						if (batch.gitChanged && watcherGlobMatches(glob, '.git/HEAD')) fire(changed, `${batch.root.replace(/[\\/]+$/, '')}/.git/HEAD`);
					}
				});
				return {
					ignoreCreateEvents: ignoreCreate,
					ignoreChangeEvents: ignoreChange,
					ignoreDeleteEvents: ignoreDelete,
					onDidChange: changed.event,
					onDidCreate: created.event,
					onDidDelete: deleted.event,
					dispose: () => {
						saveSub.dispose();
						fsSub.dispose();
						changed.dispose();
						created.dispose();
						deleted.dispose();
					}
				};
			},
			/** `findFiles(include, exclude?, maxResults?)`: a glob or a RelativePattern, over
			 *  every open folder (or the pattern's base), the exclude glob applied here. */
			findFiles: async (include: string | RelativePattern | { baseUri?: Uri; base?: unknown; pattern?: string }, exclude?: string | RelativePattern | null, maxResults?: number, _token?: CancellationToken) => {
				const relative = include !== null && typeof include === 'object';
				const glob = relative ? String((include as { pattern?: string }).pattern ?? '**') : String(include ?? '**');
				const base = relative ? ((include as { baseUri?: Uri }).baseUri?.fsPath ?? pathOf((include as { base?: Uri }).base)) : undefined;
				const found = (await s.bridge.request('fs.op', ['find', glob, base])) as (string | { root: string; path: string })[];
				const excludeGlob = exclude === null || exclude === undefined ? undefined : typeof exclude === 'string' ? exclude : exclude.pattern;
				const firstRoot = s.workspaceFolders[0]?.uri.fsPath ?? '';
				const out: Uri[] = [];
				for (const entry of found ?? []) {
					const root = typeof entry === 'string' ? firstRoot : entry.root;
					const rel = typeof entry === 'string' ? entry : entry.path;
					if (excludeGlob && watcherGlobMatches(excludeGlob.replace(/^\*\*\//, '**/'), rel)) continue;
					out.push(Uri.file(root === '' ? rel : `${root.replace(/[\\/]+$/, '')}/${rel}`));
					if (maxResults !== undefined && out.length >= maxResults) break;
				}
				return out;
			},
			save: async (uri: Uri) => ((await s.saveDocument(s.hostPathOf(uri))) ? uri : undefined),
			saveAs: async (uri: Uri) => {
				const picked = await s.bridge.request('dialog.save', [{ defaultUri: uri }]) as string | { fsPath?: string } | null | undefined;
				if (!picked) return undefined;
				const dest = Uri.file(pathOf(picked));
				const known = s.documents.get(documentKey(s.hostPathOf(uri)));
				const bytes = known !== undefined
					? new TextEncoder().encode(known.text)
					: await fileSystem.readFile(uri).catch(() => new Uint8Array());
				await fileSystem.writeFile(dest, bytes);
				return dest;
			},
			saveAll: async (_includeUntitled?: boolean) => {
				let all = true;
				for (const state of s.documents.values()) if (state.uri.scheme === 'file') all = (await s.saveDocument(state.path)) && all;
				return all;
			},
			get textDocuments(): Record<string, unknown>[] {
				return [...s.documents.values()].map((state) => documentView(state, () => s.saveDocument(state.path)));
			},
			get notebookDocuments(): readonly Record<string, unknown>[] {
				return [...s.notebookDocuments.values()];
			},
			decode: async (content: Uint8Array) => new TextDecoder().decode(content),
			encode: async (content: string) => new TextEncoder().encode(content),
			/** The file services over the host's `ext_fs` command (bytes cross as base64;
			 *  every path is confined to the open folders, the extension's own directory and
			 *  its storage there). */
			fs: fileSystem
	};
}
