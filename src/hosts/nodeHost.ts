// The real-Node extension host: this module compiles to a standalone CommonJS bundle
// (`target/studio/node-host.cjs`, built by prepare.mjs) that a system Node runs as one
// extension's host process — VS Code's own architecture, where an extension host is a
// node process and a `require` of a package's `.node` loads its NAPI addon natively. The
// app spawns `node node-host.cjs <extension-dir>` (ext_process.rs, under the
// `GGS_REAL_NODE=1` opt-in — ggs-node is the default host) and speaks the one wire
// protocol, `ggs-ext/1`, over stdio.
//
// Everything that makes an extension run lives here exactly as in the sandboxed frame:
// the same `vscode` shim (vscodeApi.ts), the same activation context, the same host-call
// vocabulary (`runCommand`, `docProvider.provide`, the tree/webview-view plumbing). Two
// differences define the seam:
//   - the transport is ggs-ext/1, not postMessage: extension→host services cross as
//     `ggs.hostRequest` requests (the app forwards them to the workbench, which serves
//     them through the very same `serve` path the frames use), and host→extension calls
//     arrive as the protocol's requests; host pushes arrive as `ggs.hostEvent`
//     notifications;
//   - `require` is Node's own — a package's `.node` native addon, its ESM, its workers
//     and its `node_modules` all behave exactly as in VS Code. Only `require('vscode')`
//     is intercepted, and — through the loader hooks of nodeHostEsm.ts — the ESM graph's
//     static `import 'vscode'` with it.
//
// stdout is the protocol, as in every backend: the extension's console crosses as `$/log`
// notifications, and package code must not write stdout directly (VS Code's extension
// host has the same rule).

import { createRequire } from 'node:module';
import * as fs from 'node:fs';
import { existsSync, readFileSync } from 'node:fs';
import * as fsp from 'node:fs/promises';
import { EventEmitter } from 'node:events';
import { homedir } from 'node:os';
import { pathToFileURL } from 'node:url';
import { join, resolve } from 'node:path';
import Module from 'node:module';

// Enable Node 22+'s persistent V8 bytecode compile cache as early as possible so
// multi-megabyte extension bundles skip parsing & bytecode generation on warm starts.
try {
	const enableCompileCache = (Module as unknown as { enableCompileCache?: (dir?: string) => unknown }).enableCompileCache;
	if (typeof enableCompileCache === 'function') {
		const cacheDir = process.env.NODE_COMPILE_CACHE || join(process.env.GGS_HOME || join(homedir(), '.ggs'), 'cache', 'v8-compile-cache');
		enableCompileCache(cacheDir);
	}
} catch { /* best effort: older Node or read-only home */ }
import { activationContext, createVscodeApi, readLocalDocProvider, rehydrateUris, restoreWireArgs, serveExtensionHostCall, Uri, type HostBridge, type HostContext, type HostEvent, type VscodeApi } from './vscodeApi';
import { probeVscodeNamespace } from './vscodeNamespaceProbe';
import { VSCODE_ESM_GLOBAL, vscodeEsmHookUrl, vscodeEsmModuleUrl } from './nodeHostEsm';

/* ---------- the wire: newline JSON-RPC on stdio, both directions ---------- */

interface Inbound {
	id?: number;
	method?: string;
	params?: unknown;
	result?: unknown;
	error?: { message?: string } | null;
}

const outboundPending = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void }>();
/** Outbound ids start at one billion: the wire carries both directions' ids on one channel,
 *  and the app's reader matches a response line to whatever request it sent with that id —
 *  a backend request colliding with an outstanding app id would let the host.env answer
 *  resolve the app's `initialize`. The offset keeps the two spaces disjoint. */
let nextOutboundId = 1_000_000_000;

/** Reserve the real stdout writer for the `ggs-ext/1` JSON-RPC wire before redirecting
 *  `process.stdout.write` so extension code or dependencies writing raw text to stdout
 *  can never corrupt the protocol stream. */
const protocolWrite = process.stdout.write.bind(process.stdout);

function writeLine(line: string): void {
	protocolWrite(line);
}

/** High-frequency one-way host calls that need no RPC reply round-trip from the workbench.
 *  Sent as `ggs.hostNotify` notifications, eliminating half of all Tauri IPC invokes and
 *  every reply pipe write/flush on streaming webview messages, logs, and status updates. */
const ONE_WAY_HOST_METHODS = new Set([
	'webview.postMessage',
	'webviewView.postMessage',
	'webview.setTitle',
	'webview.reveal',
	'webviewView.setTitle',
	'webviewView.setDescription',
	'webviewView.show',
	'output.append',
	'output.appendBatch',
	'statusbar.create',
	'statusbar.set',
	'statusbar.dispose',
	'diagnostics.set',
	'progress.report',
	'progress.end',
	'log',
	'treeView.changed',
	'treeView.meta',
	'editor.setDecorations'
]);

/** A request into the app (`ggs.hostRequest`) or one-way notification (`ggs.hostNotify`). */
function hostRequest(method: string, args: unknown[]): Promise<unknown> {
	if (ONE_WAY_HOST_METHODS.has(method)) {
		writeLine(`${JSON.stringify({ jsonrpc: '2.0', method: 'ggs.hostNotify', params: { method, args } })}\n`);
		return Promise.resolve(method === 'webview.postMessage' || method === 'webviewView.postMessage' ? true : undefined);
	}
	return new Promise((resolve, reject) => {
		const id = nextOutboundId++;
		outboundPending.set(id, { resolve, reject });
		writeLine(`${JSON.stringify({ jsonrpc: '2.0', id, method: 'ggs.hostRequest', params: { method, args } })}\n`);
	});
}

/** A notification into the app's backend log — the console mirror's channel. */
function log(level: string, text: string): void {
	writeLine(`${JSON.stringify({ jsonrpc: '2.0', method: '$/log', params: { level, message: `[${level}] ${text}` } })}\n`);
}

/* ---------- direct local filesystem fast-path for `vscode.workspace.fs` ---------- */

const nativeFs: NonNullable<HostBridge['nativeFs']> = {
	readFile: (path) => fsp.readFile(path),
	writeFile: async (path, content) => {
		await fsp.mkdir(resolve(path, '..'), { recursive: true }).catch(() => undefined);
		await fsp.writeFile(path, content);
	},
	stat: async (path) => {
		const st = await fsp.lstat(path);
		let type = st.isFile() ? 1 : st.isDirectory() ? 2 : 0;
		if (st.isSymbolicLink()) {
			const target = await fsp.stat(path).catch(() => null);
			type = (target?.isDirectory() ? 2 : target?.isFile() ? 1 : 0) | 64;
		}
		return { type, ctime: Math.floor(st.ctimeMs), mtime: Math.floor(st.mtimeMs), size: st.size };
	},
	readDirectory: async (path) => {
		const entries = await fsp.readdir(path, { withFileTypes: true });
		return Promise.all(entries.map(async (entry) => {
			if (entry.isSymbolicLink()) {
				const target = await fsp.stat(join(path, entry.name)).catch(() => null);
				const kind = (target?.isDirectory() ? 2 : target?.isFile() ? 1 : 0) | 64;
				return [entry.name, kind] as [string, number];
			}
			const kind = entry.isDirectory() ? 2 : entry.isFile() ? 1 : 0;
			return [entry.name, kind] as [string, number];
		}));
	},
	createDirectory: async (path) => {
		await fsp.mkdir(path, { recursive: true });
	},
	delete: async (path, options) => {
		await fsp.rm(path, { recursive: options?.recursive === true, force: false });
	},
	rename: async (from, to, options) => {
		if (options?.overwrite === false && existsSync(to)) {
			const err = new Error(`EEXIST: file already exists, rename '${from}' -> '${to}'`) as NodeJS.ErrnoException;
			err.code = 'EEXIST';
			throw err;
		}
		await fsp.rename(from, to);
	},
	copy: async (from, to, options) => {
		await fsp.cp(from, to, { recursive: true, force: options?.overwrite !== false, errorOnExist: options?.overwrite === false });
	}
};

/* ---------- the extension's registration surfaces (the frame's handleCall mirrors) ---------- */

const registeredCommands = new Map<string, (...args: unknown[]) => unknown>();
const docProviders = new Map<string, { provideTextDocumentContent?: (uri: unknown) => unknown }>();
const fsProviders = new Map<string, { readFile?: (uri: unknown) => unknown }>();

const bridge: HostBridge = {
	request: (method, args) => hostRequest(method, args as unknown[]),
	registerCommandHandler: (id, handler) => registeredCommands.set(id, handler),
	registerDocProvider: (scheme, provider) => docProviders.set(scheme, provider),
	unregisterDocProvider: (scheme) => docProviders.delete(scheme),
	registerFsProvider: (scheme, provider) => fsProviders.set(scheme, provider),
	unregisterFsProvider: (scheme) => fsProviders.delete(scheme),
	// This process's own registration answers locally; the host round-trip stays the
	// fallback for a scheme another extension registered (where the ggs-node side cannot
	// take the round-trip at all — its answer would reenter the blocked JS thread).
	readDocProvider: (uri) => readLocalDocProvider(docProviders, uri, fsProviders),
	nativeFs
};

let api_: VscodeApi | null = null;
let probed_: VscodeApi | null = null;
let loaded_: { activate?: (context: unknown) => unknown; deactivate?: () => unknown } | null = null;
let context_: HostContext | null = null;
let extContext_: Record<string, unknown> | null = null;
let preloadPromise: Promise<void> | null = null;
let preloadPkg: { main?: string; version?: string; type?: string; contributes?: { commands?: { command: string }[] } } | null = null;
let preloadError: string | null = null;

function runDeactivate(): void {
	try {
		loaded_?.deactivate?.();
	} catch { /* a failing deactivate never blocks disposal or exit */ }
	const subs = extContext_?.subscriptions as { dispose?: () => unknown }[] | undefined;
	if (Array.isArray(subs)) {
		for (let i = subs.length - 1; i >= 0; i -= 1) {
			try { subs[i]?.dispose?.(); } catch { /* best effort */ }
		}
		subs.length = 0;
	}
}

/** The host calls the extension exactly as it calls a frame (extHostBoot.handleCall): the
 *  same verbs, the same argument shapes, answered from the same shim internals — the
 *  shared prelude (vscodeApi's serveExtensionHostCall) over this process's tables. */
function handleCall(method: string, args: unknown[]): unknown {
	return serveExtensionHostCall({
		commands: registeredCommands,
		docProviders,
		fsProviders,
		deactivate: runDeactivate,
		api: api_
	}, method, args);
}

interface InitializeParams {
	extensionId: string;
	extensionPath: string;
	workspaceFolders?: string[];
	/** Optional entry path override when spawned from a pre-warmed standby process. */
	entryOverride?: string;
	/** Optional per-extension environment variables applied before activation in standby mode. */
	env?: Record<string, string>;
}

let initializeParams: InitializeParams | null = null;
/** Resolves once the entry module has loaded and `activate()` has been invoked (sync
 *  registrations flushed). Long-running async `activate()` promises (e.g. Antigravity
 *  starting `agy --hub` or Kimi probing login) are parked on `activationSettled` instead
 *  of blocking the `initialize` handshake and early webview/command dispatch. */
let moduleLoaded: Promise<void> | null = null;
let activationSettled: Promise<void> | null = null;
let activationDone = false;
let activationError: string | null = null;
let declaredCommands: string[] = [];
/** The entry the app passed (`argv[3]`): a derived backend whose command IS the engine
 *  `.node` hosts that binary instead of the manifest's `main`. */
let entryOverride: string | null = null;

function flushRegistrations(): void {
	(globalThis as { __ggsFlushRegistrations?: () => void }).__ggsFlushRegistrations?.();
}

/** Guard `fs.watch` against `EMFILE` / `ENOSPC` / `ENFILE` so a workspace-wide watcher
 *  under macOS's low default fd limit degrades with a warning instead of crashing the
 *  entire extension host with an unhandled FSWatcher `'error'` event. */
function installFsWatchGuard(): void {
	let warnedEmfile = false;
	const warnOnce = (err: unknown) => {
		if (warnedEmfile) return;
		warnedEmfile = true;
		log('warn', `fs.watch hit descriptor limit (${err instanceof Error ? err.message : String(err)}); continuing with degraded file watching`);
	};
	const isWatchLimitError = (err: unknown): boolean => {
		const code = (err as { code?: string } | null)?.code;
		return code === 'EMFILE' || code === 'ENFILE' || code === 'ENOSPC';
	};
	const makeDummyWatcher = () => {
		const dummy = new EventEmitter() as EventEmitter & { close: () => void; ref: () => unknown; unref: () => unknown };
		dummy.close = () => {};
		dummy.ref = () => dummy;
		dummy.unref = () => dummy;
		return dummy;
	};
	const originalWatch = fs.watch;
	const guardedWatch = function (this: unknown, ...args: Parameters<typeof fs.watch>) {
		try {
			const watcher = originalWatch.apply(this, args);
			const origEmit = watcher.emit.bind(watcher);
			watcher.emit = function (event: string | symbol, ...emitArgs: unknown[]) {
				if (event === 'error' && watcher.listenerCount('error') === 0 && isWatchLimitError(emitArgs[0])) {
					warnOnce(emitArgs[0]);
					try { watcher.close(); } catch { /* ignore */ }
					return false;
				}
				return origEmit(event, ...emitArgs);
			} as typeof watcher.emit;
			return watcher;
		} catch (err) {
			if (isWatchLimitError(err)) {
				warnOnce(err);
				return makeDummyWatcher() as unknown as fs.FSWatcher;
			}
			throw err;
		}
	};
	try {
		Object.defineProperty(fs, 'watch', { value: guardedWatch, writable: true, configurable: true });
		// Propagate the patched `fs.watch` to ESM named imports (`import { watch } from 'fs'`).
		(Module as unknown as { syncBuiltinESMExports?: () => void }).syncBuiltinESMExports?.();
	} catch { /* non-configurable in some runtimes; uncaughtException still shields */ }
}

/** Module load + `activate()` kickoff happens once; `initialize` awaits `moduleLoaded`
 *  (fast, ~0.4s on V8) and parks `activate()`'s async tail on `activationSettled` so a
 *  long-running `activate()` never blocks the handshake or early webview resolution. */
function installVscodeHooks(probed: VscodeApi): () => Promise<void> {
	const nodeModule = Module as unknown as { _load: (request: string, parent: unknown, isMain: boolean) => unknown };
	const originalLoad = nodeModule._load.bind(nodeModule);
	nodeModule._load = function (request: string, parent: unknown, isMain: boolean): unknown {
		if (request === 'vscode') return probed;
		return originalLoad(request, parent, isMain);
	};
	(globalThis as unknown as Record<symbol, unknown>)[Symbol.for(VSCODE_ESM_GLOBAL)] = probed;
	let esmHookRegistered = false;
	return async (): Promise<void> => {
		if (esmHookRegistered) return;
		esmHookRegistered = true;
		// Prefer Node 22.15+'s synchronous in-thread `Module.registerHooks()` (~0.02 ms,
		// zero Worker thread) over the async `Module.register()` Worker (~80-120 ms).
		const registerSyncHooks = (Module as unknown as {
			registerHooks?: (hooks: { resolve: (specifier: string, context: unknown, nextResolve: (s: string, c: unknown) => unknown) => unknown }) => unknown;
		}).registerHooks;
		if (typeof registerSyncHooks === 'function') {
			try {
				const shimUrl = vscodeEsmModuleUrl(probed);
				registerSyncHooks({
					resolve(specifier, context, nextResolve) {
						if (specifier === 'vscode') return { url: shimUrl, shortCircuit: true };
						return nextResolve(specifier, context);
					}
				});
				return;
			} catch (error) {
				log('warn', `sync registerHooks failed, falling back to module.register: ${error instanceof Error ? error.message : String(error)}`);
			}
		}
		const registerHooks = (Module as unknown as { register?: (specifier: string, parentURL: string) => void }).register;
		if (typeof registerHooks === 'function') {
			try {
				registerHooks(vscodeEsmHookUrl(probed), pathToFileURL(__filename).href);
				await new Promise((tick) => setImmediate(tick));
			} catch (error) {
				log('warn', `the ESM 'vscode' loader hook could not install: ${error instanceof Error ? error.message : String(error)}`);
			}
		} else {
			log('warn', "this Node has no module.register (20.6+): an ES module entry cannot import 'vscode'");
		}
	};
}

async function loadExtensionEntry(
	mainPath: string,
	isExplicitEsm: boolean,
	ensureEsmHook: () => Promise<void>
): Promise<{ activate?: (context: unknown) => unknown; deactivate?: () => unknown } | null> {
	// Always register the ESM 'vscode' hook before loading: a CJS entry may dynamically
	// `import()` an ESM dependency that imports `'vscode'`.
	await ensureEsmHook();
	let loaded: { activate?: (context: unknown) => unknown; deactivate?: () => unknown } | undefined;
	try {
		if (isExplicitEsm) {
			loaded = (await import(pathToFileURL(mainPath).href)) as typeof loaded;
			if (loaded && typeof loaded.activate !== 'function' && typeof (loaded as { default?: unknown }).default === 'object') {
				loaded = (loaded as { default: typeof loaded }).default;
			}
		} else {
			loaded = createRequire(__filename)(mainPath) as typeof loaded;
		}
	} catch (error) {
		const code = (error as { code?: string })?.code;
		if (code !== 'ERR_REQUIRE_ESM' && code !== 'ERR_REQUIRE_ASYNC_MODULE') throw error;
		await ensureEsmHook();
		loaded = (await import(pathToFileURL(mainPath).href)) as typeof loaded;
		if (loaded && typeof loaded.activate !== 'function' && typeof (loaded as { default?: unknown }).default === 'object') {
			loaded = (loaded as { default: typeof loaded }).default;
		}
	}
	return loaded ?? null;
}

/** Speculatively load and evaluate an extension bundle ahead of `initialize` (`--preload`)
 *  so V8 parsing, compilation, and module initialization overlap with workbench startup. */
function startPreload(extensionDir: string, entryPath: string | null): void {
	preloadPromise = (async () => {
		try {
			const pkg = JSON.parse(readFileSync(join(extensionDir, 'package.json'), 'utf8')) as {
				name?: string;
				publisher?: string;
				main?: string;
				version?: string;
				type?: string;
				contributes?: { commands?: { command: string }[] };
			};
			preloadPkg = pkg;
			declaredCommands = (pkg.contributes?.commands ?? []).map((entry) => entry.command);
			const extId = pkg.publisher && pkg.name ? `${pkg.publisher}.${pkg.name}` : 'extension';
			const context: HostContext = {
				extensionId: extId,
				extensionPath: extensionDir,
				workspaceFolders: [],
				settings: {},
				language: 'en',
				webviewResourceBase: `ggs://localhost/${extId}-${pkg.version ?? '0.0.0'}/`,
				state: { global: {}, workspace: {} },
				packageJSON: pkg as Record<string, unknown>,
				platform: process.platform
			};
			context_ = context;
			const api = createVscodeApi(context, bridge);
			api_ = api;
			// Only wrap `vscode` in the compatibility-probe Proxy when explicitly requested
			// (`GGS_VSCODE_PROBE=1`); direct object access is ~30x faster in V8 hot paths.
			const probed = process.env.GGS_VSCODE_PROBE === '1' ? probeVscodeNamespace(api) : api;
			probed_ = probed;
			const ensureEsmHook = installVscodeHooks(probed);
			const mainPath = entryPath ?? resolve(extensionDir, (pkg.main ?? 'index.js').replace(/^\.\//, ''));
			const isExplicitEsm = pkg.type === 'module' || mainPath.endsWith('.mjs');
			loaded_ = await loadExtensionEntry(mainPath, isExplicitEsm, ensureEsmHook);
		} catch (error) {
			preloadError =
				error instanceof Error && error.stack
					? error.stack.split('\n').slice(0, 6).join('\n')
					: String(error);
		}
	})();
}

function ensureActivated(): Promise<void> {
	if (moduleLoaded) return moduleLoaded;
	const params = initializeParams;
	moduleLoaded = (async () => {
		if (!params) throw new Error('the host sent no initialize handshake');
		// Apply standby-mode cwd, entry override, and per-extension env before loading the package.
		if (params.env) {
			for (const [key, value] of Object.entries(params.env)) process.env[key] = value;
		}
		if (params.entryOverride && entryOverride === null) {
			entryOverride = resolve(params.entryOverride);
		}
		// Overlap `host.env` IPC round-trip with local `package.json` reading or preloaded module.
		const envPromise = hostRequest('host.env', [])
			.then((value) => value as Partial<HostContext> & { settings?: Record<string, unknown>; state?: { global: Record<string, unknown>; workspace: Record<string, unknown> } })
			.catch(() => undefined);
		if (preloadPromise) await preloadPromise;
		const pkg = preloadPkg ?? (JSON.parse(readFileSync(join(params.extensionPath, 'package.json'), 'utf8')) as {
			main?: string;
			version?: string;
			type?: string;
			contributes?: { commands?: { command: string }[] };
		});
		const env = await envPromise;
		const folderPaths = params.workspaceFolders ?? [];
		const workspaceFolders = folderPaths.map((uri, index) => ({ uri: Uri.file(uri), name: uri.split(/[\\/]/).pop() ?? uri, index }));
		const nextContext: HostContext = {
			extensionId: params.extensionId,
			extensionPath: params.extensionPath,
			workspaceFolders,
			settings: { ...(env?.settings ?? {}) },
			language: env?.language ?? 'en',
			appVersion: env?.appVersion,
			themeKind: env?.themeKind,
			webviewResourceBase: env?.webviewResourceBase ?? `ggs://localhost/${params.extensionId}-${pkg.version ?? '0.0.0'}/`,
			state: { global: { ...(env?.state?.global ?? {}) }, workspace: { ...(env?.state?.workspace ?? {}) } },
			packageJSON: pkg as Record<string, unknown>,
			defaults: env?.defaults,
			storage: env?.storage,
			extensions: env?.extensions,
			logLevel: env?.logLevel,
			platform: process.platform,
			tabs: env?.tabs,
			webviewPanelBase: env?.webviewPanelBase
		};
		let context: HostContext;
		let probed: VscodeApi;
		let ensureEsmHook: (() => Promise<void>) | null = null;
		if (api_ && probed_ && context_) {
			api_.__hydrateContext(nextContext);
			context = context_;
			probed = probed_;
		} else {
			context = nextContext;
			context_ = context;
			const api = createVscodeApi(context, bridge);
			api_ = api;
			probed = process.env.GGS_VSCODE_PROBE === '1' ? probeVscodeNamespace(api) : api;
			probed_ = probed;
			ensureEsmHook = installVscodeHooks(probed);
		}
		declaredCommands = (pkg.contributes?.commands ?? []).map((entry) => entry.command);
		try {
			if (preloadError !== null) throw new Error(preloadError);
			if (!preloadPromise) {
				const mainPath = entryOverride ?? resolve(params.extensionPath, (pkg.main ?? 'index.js').replace(/^\.\//, ''));
				const isExplicitEsm = pkg.type === 'module' || mainPath.endsWith('.mjs');
				loaded_ = await loadExtensionEntry(mainPath, isExplicitEsm, ensureEsmHook!);
			}
			// Populate standard VS Code extension-host environment variables before activation.
			if (!process.env.VSCODE_NLS_CONFIG) {
				const lang = context.language || 'en';
				process.env.VSCODE_NLS_CONFIG = JSON.stringify({ locale: lang, osLocale: lang, availableLanguages: {} });
			}
			if (!process.env.VSCODE_CWD) {
				process.env.VSCODE_CWD = folderPaths[0] ?? params.extensionPath;
			}
			const loaded = loaded_ ?? undefined;
			extContext_ = activationContext(context, probed);
			const activateResult = loaded?.activate?.(extContext_);
			// Flush synchronous registrations immediately so commands and webview providers
			// are live even if `activate()`'s async tail awaits external probes or servers.
			flushRegistrations();
			activationSettled = Promise.resolve(activateResult).then(
				(exportsValue) => {
					activationDone = true;
					if (exportsValue !== undefined) api_?.__setExports(exportsValue);
					flushRegistrations();
				},
				(error) => {
					activationDone = true;
					flushRegistrations();
					activationError =
						error instanceof Error && error.stack
							? error.stack.split('\n').slice(0, 6).join('\n')
							: String(error);
					log('error', `activation failed: ${activationError}`);
				}
			);
			// Yield one microtask/tick so fast synchronous-async `activate()` bodies settle
			// before `initialize` answers, without blocking on slow background startup.
			await Promise.race([activationSettled, new Promise<void>((tick) => setImmediate(tick))]);
			flushRegistrations();
			// Persist V8 bytecode compile cache asynchronously after activation so warm
			// startups still hit the cache even if the host is later terminated abruptly.
			setImmediate(() => {
				try {
					const flushCache = (Module as unknown as { flushCompileCache?: () => void }).flushCompileCache;
					if (typeof flushCache === 'function') flushCache();
				} catch { /* best effort */ }
			});
		} catch (error) {
			activationDone = true;
			flushRegistrations();
			activationError =
				error instanceof Error && error.stack
					? error.stack.split('\n').slice(0, 6).join('\n')
					: String(error);
			log('error', `activation failed: ${activationError}`);
		}
	})();
	return moduleLoaded;
}

async function waitForActivationTail(timeoutMs = 15_000): Promise<void> {
	if (activationDone || !activationSettled) return;
	await Promise.race([
		activationSettled,
		new Promise<void>((resolveWait) => setTimeout(resolveWait, timeoutMs))
	]);
}

/* ---------- the protocol loop ---------- */

function answer(id: number, result: unknown): void {
	protocolWrite(`${JSON.stringify({ jsonrpc: '2.0', id, result })}\n`);
}

function answerError(id: number, message: string): void {
	protocolWrite(`${JSON.stringify({ jsonrpc: '2.0', id, error: { code: 1, message } })}\n`);
}

function dispatch(id: number, method: string, params: unknown): void {
	if (method === 'initialize') {
		initializeParams = params as InitializeParams;
		void ensureActivated().then(
			() => answer(id, { capabilities: { commands: declaredCommands }, ...(activationError !== null ? { activationError } : {}) }),
			(error) => answerError(id, String(error))
		);
		return;
	}
	if (method === 'runCommand') {
		// The process shape the app's `ext_process_run` sends: `{command, args}` — the
		// frame call carries the same pair as `[commandId, argsArray]`, normalized here.
		const requestParams = (params ?? {}) as { command?: string; args?: unknown[] };
		void ensureActivated().then(
			async () => {
				const cmd = String(requestParams.command);
				let handler = registeredCommands.get(cmd);
				if (!handler && !activationDone) {
					await waitForActivationTail();
					handler = registeredCommands.get(cmd);
				}
				if (!handler) throw new Error(`no handler registered for ${cmd}`);
				// Top-level null placeholders the ggs-ext/1 line carried come back as the
				// undefined the caller passed (`restoreWireArgs`) — JSON has no undefined,
				// and handlers distinguish (claude-code's `editor.open` threw on a null one).
				return handler(...(rehydrateUris(restoreWireArgs(requestParams.args ?? [])) as unknown[]));
			},
		).then(
			(result) => answer(id, result === undefined ? null : result),
			(error) => answerError(id, String(error))
		);
		return;
	}
	if (method === 'workspaceChanged') {
		applyWorkspaceChanged(params);
		answer(id, null);
		return;
	}
	const args = ((params as { args?: unknown[] } | undefined)?.args ?? []) as unknown[];
	void ensureActivated().then(async () => {
		if (!activationDone) await waitForActivationTail();
		return handleCall(method, args);
	}).then(
		(result) => answer(id, result === undefined ? null : result),
		(error) => answerError(id, String(error))
	);
}

function applyWorkspaceChanged(params: unknown): void {
	const folders = (params as { folders?: string[] } | undefined)?.folders ?? [];
	if (context_) {
		context_.workspaceFolders = folders.map((uri, index) => ({ uri: Uri.file(uri), name: uri.split(/[\\/]/).pop() ?? uri, index }));
	}
	api_?.handleHostEvent({ event: 'workspaceFoldersChanged', folders });
}

function dispatchNotification(method: string, params: unknown): void {
	if (method === 'ggs.hostEvent') {
		api_?.handleHostEvent(params as HostEvent);
		return;
	}
	if (method === 'workspaceChanged') {
		applyWorkspaceChanged(params);
		return;
	}
}

function main(): void {
	const mode = process.argv[2];
	const standby = mode === '--standby';
	const preload = mode === '--preload';
	if (preload) {
		const extensionDir = resolve(process.argv[3] ?? process.cwd());
		entryOverride = process.argv[4] !== undefined ? resolve(process.argv[4]) : null;
		if (!existsSync(join(extensionDir, 'package.json'))) {
			process.stderr.write(`node-host: no package.json under ${extensionDir}\n`);
			process.exit(2);
		}
		startPreload(extensionDir, entryOverride);
	} else if (!standby) {
		const extensionDir = resolve(process.argv[2] ?? process.cwd());
		entryOverride = process.argv[3] !== undefined ? resolve(process.argv[3]) : null;
		if (!existsSync(join(extensionDir, 'package.json'))) {
			process.stderr.write(`node-host: no package.json under ${extensionDir}\n`);
			process.exit(2);
		}
	}

	installFsWatchGuard();

	// Keep the host alive on background watcher/timer errors from third-party extensions
	// (e.g. EMFILE from workspace watchers) instead of killing the entire extension host.
	process.on('uncaughtException', (error) => {
		log('error', `uncaughtException: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`.slice(0, 600));
	});
	process.on('unhandledRejection', (reason) => {
		log('error', `unhandledRejection: ${reason instanceof Error ? (reason.stack ?? reason.message) : String(reason)}`.slice(0, 600));
	});

	// The extension's console crosses as log notifications: the app caps and surfaces them
	// (the Extensions view's status rows read the same trail), and stdout stays protocol.
	// Drop verbose debug/trace chatter when the host log level is info or higher to avoid
	// saturating the stdio JSON-RPC pipe on chatty extensions.
	const levelRank: Record<string, number> = { trace: 0, debug: 1, log: 2, info: 2, dir: 2, warn: 3, error: 4 };
	for (const level of ['log', 'info', 'warn', 'error', 'debug', 'trace', 'dir'] as const) {
		const rank = levelRank[level] ?? 2;
		console[level] = (...args: unknown[]) => {
			const rawMin = context_?.logLevel;
			const minLevel = typeof rawMin === 'number' ? rawMin : typeof rawMin === 'string' ? (levelRank[rawMin] ?? 2) : 2;
			if (rank < minLevel) return;
			log(level, args.map((a) => String(a)).join(' ').slice(0, 400));
		};
	}

	// Redirect direct `process.stdout.write` calls from extension code to `$/log` so
	// third-party packages can never inject non-JSON lines into the `ggs-ext/1` wire.
	process.stdout.write = ((chunk: unknown, encoding?: unknown, cb?: unknown) => {
		const text = typeof chunk === 'string'
			? chunk
			: Buffer.isBuffer(chunk)
				? chunk.toString('utf8')
				: String(chunk);
		const trimmed = text.trim();
		if (trimmed) log('stdout', trimmed.slice(0, 400));
		const callback = typeof encoding === 'function' ? encoding : typeof cb === 'function' ? cb : null;
		if (callback) (callback as () => void)();
		return true;
	}) as typeof process.stdout.write;

	// Direct newline-delimited stdin parser: avoids Node `readline`'s per-chunk regex
	// overhead under high-throughput JSON-RPC streams.
	let stdinBuf = '';
	const handleLine = (line: string): void => {
		if (!line) return;
		let wire: Inbound;
		try {
			wire = JSON.parse(line) as Inbound;
		} catch {
			return;
		}
		if (wire.id !== undefined && wire.method !== undefined) {
			if (wire.method === 'shutdown') {
				runDeactivate();
				answer(wire.id, null);
				process.exit(0);
			}
			dispatch(wire.id, wire.method, wire.params);
			return;
		}
		if (wire.id !== undefined) {
			const pending = outboundPending.get(wire.id);
			if (!pending) return;
			outboundPending.delete(wire.id);
			if (wire.error) pending.reject(new Error(wire.error.message ?? 'host request failed'));
			else pending.resolve(wire.result);
			return;
		}
		if (wire.method === 'exit') process.exit(0);
		if (wire.method !== undefined) dispatchNotification(wire.method, wire.params);
	};
	process.stdin.setEncoding('utf8');
	process.stdin.on('data', (chunk: string) => {
		stdinBuf += chunk;
		let start = 0;
		let nl = stdinBuf.indexOf('\n', start);
		while (nl !== -1) {
			const raw = stdinBuf.slice(start, nl).trim();
			if (raw) handleLine(raw);
			start = nl + 1;
			nl = stdinBuf.indexOf('\n', start);
		}
		stdinBuf = start === 0 ? stdinBuf : stdinBuf.slice(start);
	});
	process.stdin.on('end', () => {
		const tail = stdinBuf.trim();
		if (tail) handleLine(tail);
		process.exit(0);
	});
}

main();
