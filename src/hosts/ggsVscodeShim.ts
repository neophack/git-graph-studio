// The `vscode` shim bundle for the pretend Node runtime (`ggs-node`, Boa). Compiled by
// prepare.mjs to `vscode-shim.cjs` (an IIFE assigning `__ggsVscodeShim`), evaluated by
// ggs-node at bootstrap when the package's entry turns out to be a frame program — a real
// VS Code extension `main` that `require`s `vscode`. This is ggs-node hosting the
// package's own program: the same shim the frames and the real-Node host use,
// over a blocking host-request bridge (`__ggsHostRequest`, a Rust native on globalThis
// that writes one `ggs.hostRequest` line and waits for the workbench's answer).
//
// Blocking is correct here, not lazy: the JS thread is single-threaded (Boa), the workbench
// answers over the reader thread, and the extension's own activation is sequential by
// nature. Data crosses as JSON strings at the bridge; everything inside is typed objects.

import { activationContext, createVscodeApi, readLocalDocProvider, rehydrateUris, restoreWireArgs, serveHostCall, UNSERVED_HOST_CALL, Uri, type HostBridge, type HostContext, type VscodeApi } from './vscodeApi';
import { probeVscodeNamespace } from './vscodeNamespaceProbe';

interface ShimGlobal {
	__ggsHostRequest: (method: string, argsJson: string) => string | null;
	/** The interactive class served without holding the JS thread (see `request` below);
	 *  absent on an older sidecar, where the sync bridge stands in. */
	__ggsHostRequestAsync?: (method: string, argsJson: string) => Promise<string | null>;
	/** One-way fire-and-forget host notification (`ggs.hostNotify`) for high-frequency calls
	 *  that need no RPC reply from the workbench. */
	__ggsHostNotify?: (method: string, argsJson: string) => void;
	ggs: { onRequest: (handler: (command: string, args: unknown[]) => void) => void };
	process?: { env?: Record<string, string | undefined> };
	fs?: {
		existsSync?: (path: string) => boolean;
		promises?: {
			readFile: (path: string) => Promise<Uint8Array>;
			writeFile: (path: string, data: Uint8Array) => Promise<void>;
			mkdir: (path: string, options?: { recursive?: boolean }) => Promise<unknown>;
			lstat: (path: string) => Promise<{ isFile(): boolean; isDirectory(): boolean; isSymbolicLink(): boolean; ctimeMs?: number; mtimeMs?: number; size?: number }>;
			stat: (path: string) => Promise<{ isFile(): boolean; isDirectory(): boolean; ctimeMs?: number; mtimeMs?: number; size?: number }>;
			readdir: (path: string, options?: { withFileTypes?: boolean }) => Promise<Array<string | { name: string; isFile(): boolean; isDirectory(): boolean; isSymbolicLink(): boolean }>>;
			rm: (path: string, options?: { recursive?: boolean; force?: boolean }) => Promise<void>;
			rename: (from: string, to: string) => Promise<void>;
			cp?: (from: string, to: string, options?: { recursive?: boolean; force?: boolean; errorOnExist?: boolean }) => Promise<void>;
		};
	};
	vscode?: unknown;
	__ggsVscodeShimInstall?: (args: InstallArgs) => InstalledVscode;
}

/** High-frequency one-way host calls that need no RPC reply round-trip from the workbench.
 *  Sent as `ggs.hostNotify` notifications so Boa's single JS thread never allocates a
 *  pending promise or waits on a reply for streaming webview messages, logs, or status. */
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

interface InstallArgs {
	extensionId: string;
	extensionPath: string;
	workspaceFolders?: string[];
	packageJSON?: Record<string, unknown>;
	/** When true (`ggs-node --preload`), construct the `vscode` API with a placeholder
	 *  context without calling `host.env` so the entry module can evaluate in the
	 *  background; `hydrate(realArgs)` fills in real workspace/settings on `initialize`. */
	preload?: boolean;
}

interface InstalledVscode {
	/** The shim's `vscode` module — stored where `require('vscode')` and the host-event
	 *  pushes (`handleHostEvent`) reach it. */
	api: HostContext extends never ? never : VscodeApi;
	activate: (moduleExports: { activate?: (context: unknown) => unknown }) => Promise<unknown>;
	hydrate: (args: InstallArgs) => void;
}

const shim = globalThis as unknown as ShimGlobal;

function buildNativeFs(): HostBridge['nativeFs'] {
	const fsp = shim.fs?.promises;
	if (!fsp) return undefined;
	const parentOf = (path: string): string => {
		const idx = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
		return idx > 0 ? path.slice(0, idx) : '';
	};
	const joinPath = (dir: string, name: string): string => (dir.endsWith('/') || dir.endsWith('\\') ? `${dir}${name}` : `${dir}/${name}`);
	return {
		readFile: (path) => fsp.readFile(path),
		writeFile: async (path, content) => {
			const parent = parentOf(path);
			if (parent) await fsp.mkdir(parent, { recursive: true }).catch(() => undefined);
			await fsp.writeFile(path, content);
		},
		stat: async (path) => {
			const st = await fsp.lstat(path);
			let type = st.isFile() ? 1 : st.isDirectory() ? 2 : 0;
			if (st.isSymbolicLink()) {
				const target = await fsp.stat(path).catch(() => null);
				type = (target?.isDirectory() ? 2 : target?.isFile() ? 1 : 0) | 64;
			}
			return { type, ctime: Math.floor(st.ctimeMs ?? 0), mtime: Math.floor(st.mtimeMs ?? 0), size: st.size ?? 0 };
		},
		readDirectory: async (path) => {
			const entries = await fsp.readdir(path, { withFileTypes: true });
			return Promise.all(entries.map(async (entry) => {
				if (typeof entry === 'string') {
					const target = await fsp.stat(joinPath(path, entry)).catch(() => null);
					return [entry, target?.isDirectory() ? 2 : target?.isFile() ? 1 : 0] as [string, number];
				}
				if (entry.isSymbolicLink()) {
					const target = await fsp.stat(joinPath(path, entry.name)).catch(() => null);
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
			if (options?.overwrite === false && shim.fs?.existsSync?.(to)) {
				const err = new Error(`EEXIST: file already exists, rename '${from}' -> '${to}'`) as Error & { code?: string };
				err.code = 'EEXIST';
				throw err;
			}
			await fsp.rename(from, to);
		},
		copy: async (from, to, options) => {
			if (typeof fsp.cp === 'function') {
				await fsp.cp(from, to, { recursive: true, force: options?.overwrite !== false, errorOnExist: options?.overwrite === false });
				return;
			}
			const data = await fsp.readFile(from);
			const parent = parentOf(to);
			if (parent) await fsp.mkdir(parent, { recursive: true }).catch(() => undefined);
			await fsp.writeFile(to, data);
		}
	};
}

shim.__ggsVscodeShimInstall = function (args: InstallArgs): InstalledVscode {
	const hostRequest = (method: string, requestArgs: unknown[]): unknown => {
		const raw = shim.__ggsHostRequest(method, JSON.stringify(requestArgs ?? []));
		return raw === null || raw === undefined ? null : JSON.parse(raw);
	};
	const buildContext = (targetArgs: InstallArgs, fetchEnv: boolean): HostContext => {
		const env = (fetchEnv ? (hostRequest('host.env', []) ?? {}) : {}) as Partial<HostContext> & {
			settings?: Record<string, unknown>;
			state?: { global: Record<string, unknown>; workspace: Record<string, unknown> };
		};
		const ownPackageJSON = targetArgs.packageJSON
			?? env.packageJSON
			?? env.extensions?.find((entry) => entry.id.toLowerCase() === targetArgs.extensionId.toLowerCase())?.packageJSON
			?? {};
		return {
			extensionId: targetArgs.extensionId,
			extensionPath: targetArgs.extensionPath,
			workspaceFolders: (targetArgs.workspaceFolders ?? []).map((uri, index) => ({ uri: Uri.file(uri), name: uri.split(/[\\/]/).pop() ?? uri, index })),
			settings: { ...(env.settings ?? {}) },
			language: env.language ?? 'en',
			appVersion: env.appVersion,
			themeKind: env.themeKind,
			webviewResourceBase: env.webviewResourceBase ?? `ggs://localhost/${targetArgs.extensionId}/`,
			state: { global: { ...(env.state?.global ?? {}) }, workspace: { ...(env.state?.workspace ?? {}) } },
			packageJSON: ownPackageJSON,
			// The same context extras the frame host gets (defaults, ~/.ggs storage, the
			// installed list, the log threshold, the platform the host runs on).
			defaults: env.defaults,
			storage: env.storage,
			extensions: env.extensions,
			logLevel: env.logLevel,
			platform: env.platform,
			// The tab layout `window.tabGroups` starts from, and where this process's panel ids begin.
			tabs: env.tabs,
			webviewPanelBase: env.webviewPanelBase
		};
	};
	const context: HostContext = buildContext(args, !args.preload);
	const handlers = new Map<string, (...callArgs: unknown[]) => unknown>();
	const docProviders = new Map<string, { provideTextDocumentContent?: (uri: unknown) => unknown }>();
	const fsProviders = new Map<string, { readFile?: (uri: unknown) => unknown }>();
	/** The runtime's dispatch consults `ggs.onRequest` before the exports-dispatch
	 *  fallback: one dispatcher for the host-call vocabulary — registered commands, and a
	 *  content provider's text the host asks for when a diff or a read-only content tab
	 *  renders a provider-scheme document. The maps it reads are shared, so every
	 *  registration (re)installing this same function stays one live dispatcher. */
	let installed: VscodeApi | null = null;
	const dispatchHostCall = (command: string, commandArgs: unknown[]) => {
		// Tree views, the formatter run and webview views: the shared host-call table (a
		// ggs-node-hosted package's sidebar trees answered nothing before).
		const served = serveHostCall(installed, command, Array.isArray(commandArgs) ? commandArgs : [commandArgs]);
		if (served !== UNSERVED_HOST_CALL) return served;
		if (command === 'docProvider.provide') {
			// The host asks this extension for a provider-scheme document's text. The
			// provider is found by the Uri's scheme - the key it registered under.
			const [uri] = rehydrateUris(Array.isArray(commandArgs) ? commandArgs : [commandArgs]) as [{ scheme?: string }];
			const provider = docProviders.get(String(uri?.scheme ?? ''));
			if (!provider?.provideTextDocumentContent) {
				throw new Error(`no text-document content provider is registered for the ${uri?.scheme} scheme`);
			}
			return provider.provideTextDocumentContent(uri);
		}
		if (command === 'fsProvider.read') {
			// The host asks this extension for a file-system scheme's text (claude-code's
			// change-review diff sides). The answer crosses as a plain string, a thenable
			// settled by the runtime's dispatch.
			const [uri] = rehydrateUris(Array.isArray(commandArgs) ? commandArgs : [commandArgs]) as [{ scheme?: string }];
			const text = readLocalDocProvider(new Map(), uri as never, fsProviders);
			if (text === null) throw new Error(`no file-system provider is registered for the ${uri?.scheme} scheme`);
			return text;
		}
		const handler = handlers.get(command);
		if (!handler) throw new Error(`no handler registered for ${command}`);
		// The wire this call crossed is JSON at both hops (the workbench's invoke, the
		// ggs-ext/1 line): a top-level null placeholder arrives as the undefined the
		// caller passed (`restoreWireArgs` — handlers distinguish, claude-code's
		// editor.open threw on a null one), and a menu's context crosses as Uri-shaped
		// data; the handler receives full Uris, the argument shape VS Code's own command
		// dispatch guarantees. The result returns — the runtime's dispatch settles it
		// into the runCommand answer, a thenable included (an async handler's value
		// waits, as in a frame).
		return handler(...(rehydrateUris(restoreWireArgs(Array.isArray(commandArgs) ? commandArgs : [commandArgs])) as unknown[]));
	};
	const bridge: HostBridge = {
		// High-frequency fire-and-forget calls cross as one-way `ggs.hostNotify` notifications;
		// interactive/reply-bearing calls ride the async native so the JS thread never blocks.
		request: (method, requestArgs) => {
			if (shim.__ggsHostNotify && ONE_WAY_HOST_METHODS.has(method)) {
				shim.__ggsHostNotify(method, JSON.stringify(requestArgs ?? []));
				return Promise.resolve(method === 'webview.postMessage' || method === 'webviewView.postMessage' ? true : undefined);
			}
			return shim.__ggsHostRequestAsync
				? shim.__ggsHostRequestAsync(method, JSON.stringify(requestArgs ?? [])).then(
					(raw) => (raw === null || raw === undefined ? null : JSON.parse(raw)))
				: Promise.resolve(hostRequest(method, requestArgs as unknown[]));
		},
		registerCommandHandler: (id, handler) => {
			handlers.set(id, handler);
			shim.ggs.onRequest(dispatchHostCall);
		},
		registerDocProvider: (scheme, provider) => {
			docProviders.set(scheme, provider);
			shim.ggs.onRequest(dispatchHostCall);
		},
		unregisterDocProvider: (scheme) => docProviders.delete(scheme),
		registerFsProvider: (scheme, provider) => {
			fsProviders.set(scheme, provider);
			shim.ggs.onRequest(dispatchHostCall);
		},
		unregisterFsProvider: (scheme) => fsProviders.delete(scheme),
		// The local answer: this process registered the scheme, so its text never crosses
		// the blocking bridge — the host's `docProvider.read` round-trip would call back
		// into this same parked JS thread and deadlock it for the full host-request
		// timeout (the `vscode.diff` reentry class). The fs-provider schemes answer the
		// same way — claude-code's diff sides live in this process's memory.
		readDocProvider: (uri) => readLocalDocProvider(docProviders, uri, fsProviders),
		nativeFs: buildNativeFs()
	};
	// Only wrap `vscode` in the compatibility-probe Proxy when explicitly requested
	// (`GGS_VSCODE_PROBE=1`); direct object access avoids Proxy trap overhead on Boa.
	const raw = createVscodeApi(context, bridge);
	installed = raw;
	const api = shim.process?.env?.GGS_VSCODE_PROBE === '1' ? probeVscodeNamespace(raw) : raw;
	shim.vscode = api;
	// The dispatcher installs eagerly: a package that registers only a content provider -
	// never a command - must still answer the host's provide call.
	shim.ggs.onRequest(dispatchHostCall);
	return {
		api,
		hydrate: (realArgs: InstallArgs) => {
			const nextContext = buildContext(realArgs, true);
			Object.assign(context, nextContext);
			raw.__hydrateContext(nextContext);
		},
		activate: (moduleExports) => Promise.resolve(moduleExports?.activate?.(activationContext(context, api)))
	};
};
