// The Node `fs` builtin over the workspace-confined host bridge: dirent shaping,
// path resolution, streaming read/write and the callback/promise forms.

import { Buffer, encoder, type ShimHost } from './shared';
import { callThrowsFn } from './shared';
import { bufferToBase64, decodeBase64ToBuffer } from './crypto';
import { EventEmitter } from './events';

export function extensionRelative(path: string, host: ShimHost): string | null {
	const normalized = path.replace(/\\/g, '/').replace(/^\.\//, '');
	const root = host.extensionPath.replace(/[\\/]+$/, '').replace(/\\/g, '/').toLowerCase();
	if (normalized.toLowerCase().startsWith(root.toLowerCase() + '/')) {
		return normalized.slice(root.length + 1);
	}
	if (!normalized.startsWith('/') && !/^[a-zA-Z]:/.test(normalized)) return normalized;
	return null;
}

/** Node's optional-options calling convention: the callback is the last function argument,
 *  the options (an encoding string or an object) whatever sits before it. Every callback
 *  flavour of `fs` accepts `(path, cb)` and `(path, options, cb)` alike. */
function optionsAndCallback<T extends (...args: never[]) => unknown>(args: unknown[]): { options: Record<string, unknown>; callback: T | undefined } {
	const callbackAt = args.findIndex((arg) => typeof arg === 'function');
	const callback = callbackAt === -1 ? undefined : (args[callbackAt] as T);
	const raw = callbackAt === -1 ? args[0] : args[callbackAt - 1];
	const options = typeof raw === 'string' ? { encoding: raw } : raw !== null && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
	return { options, callback };
}

/** A `fs.Dirent` (`readdir(path, { withFileTypes: true })`). */
function makeDirent(name: string, isDirectory: boolean, parentPath: string): Record<string, unknown> {
	return {
		name,
		parentPath,
		path: parentPath,
		isFile: () => !isDirectory,
		isDirectory: () => isDirectory,
		isSymbolicLink: () => false,
		isBlockDevice: () => false,
		isCharacterDevice: () => false,
		isFIFO: () => false,
		isSocket: () => false
	};
}

/** Every map key under a directory (the directory listing a synchronous `readdir` answers). */
function directoryEntries(dir: string, host: ShimHost): string[] | undefined {
	const prefix = dir === '' ? '' : dir.replace(/\/+$/, '') + '/';
	const names = new Set<string>();
	let any = false;
	for (const key of [...Object.keys(host.files), ...host.binaries]) {
		if (key.startsWith(prefix) && key.length > prefix.length) {
			any = true;
			names.add(key.slice(prefix.length).split('/')[0]!);
		}
	}
	return any ? [...names] : undefined;
}

/** Is this package-relative path one of the package's binary native modules? (Compared
 *  case-insensitively: the install sits on a case-insensitive filesystem on Windows.) */
function isBinary(rel: string, host: ShimHost): boolean {
	const folded = rel.toLowerCase();
	return host.binaries.some((candidate) => candidate.toLowerCase() === folded);
}

function fsError(code: string, message: string): Error {
	const error = new Error(`${code}: ${message}`);
	(error as { code?: string }).code = code;
	(error as { errno?: number }).errno = code === 'ENOENT' ? -2 : -13;
	return error;
}

export function makeFs(host: ShimHost) {
	const mapFile = (path: string): string | undefined => {
		const rel = extensionRelative(path, host);
		return rel === null ? undefined : host.files[rel] ?? host.files[rel.replace(/^\/+/, '')!];
	};
	const blobAt = (path: string): string | undefined => {
		const rel = extensionRelative(path, host);
		return rel === null ? undefined : host.blobs?.[rel];
	};
	// `realpath`: the code map carries no symlinks, so the honest resolution of a package
	// path is its own absolute spelling; anything else is Node's ENOENT. `.native` is the
	// same function — there is no libuv binding here to differ from it, and
	// `fs.realpath.native(...)` must answer (ms-python's path discovery reads it).
	const realpathValue = (path: string): string => {
		const rel = extensionRelative(path, host);
		if (rel !== null && (rel === '' || host.files[rel] !== undefined || isBinary(rel, host) || host.blobs?.[rel] !== undefined || directoryEntries(rel, host) !== undefined)) {
			return host.extensionPath.replace(/[\\/]+$/, '') + (rel === '' ? '' : '/' + rel);
		}
		throw fsError('ENOENT', `no such file or directory, realpath '${path}'`);
	};
	const realpath = ((path: string, cb?: (error: Error | null, resolved?: string) => void): unknown => {
		if (typeof cb === 'function') {
			try {
				cb(null, realpathValue(path));
			} catch (error) {
				cb(error as Error);
			}
			return undefined;
		}
		return new Promise<string>((resolve, reject) => {
			try {
				resolve(realpathValue(path));
			} catch (error) {
				reject(error);
			}
		});
	}) as never;
	(realpath as { native: unknown }).native = realpath;

	const fs = {
		readFileSync: (path: string, encoding?: string | { encoding?: string }): string | Buffer => {
			const text = mapFile(path);
			if (text === undefined) {
				const blob = blobAt(path);
				if (blob !== undefined) return Buffer.from(blob, 'base64');
				throw fsError('ENOENT', `no such file or directory, open '${path}'`);
			}
			const enc = typeof encoding === 'string' ? encoding : encoding?.encoding;
			return enc === undefined || enc === 'buffer' ? Buffer.from(encoder.encode(text)) : text;
		},
		existsSync: (path: string): boolean => {
			const rel = extensionRelative(path, host);
			if (rel !== null) {
				if (host.files[rel] !== undefined) return true;
				if (isBinary(rel, host)) return true;
				if (host.blobs?.[rel] !== undefined) return true;
				return directoryEntries(rel, host) !== undefined;
			}
			return false;
		},
		statSync: (path: string) => {
			const rel = extensionRelative(path, host);
			if (rel === null) throw fsError('ENOENT', `no such file or directory, stat '${path}'`);
			const isDir = rel === '' || directoryEntries(rel, host) !== undefined;
			const text = host.files[rel];
			const binary = !isDir && text === undefined && isBinary(rel, host);
			if (!isDir && text === undefined && !binary) throw fsError('ENOENT', `no such file or directory, stat '${path}'`);
			const size = text === undefined ? 0 : encoder.encode(text).length;
			const stats = {
				isFile: () => !isDir,
				isDirectory: () => isDir,
				isBlockDevice: () => false,
				isCharacterDevice: () => false,
				isSymbolicLink: () => false,
				isFIFO: () => false,
				isSocket: () => false,
				size,
				blksize: 4096,
				blocks: Math.ceil(size / 512),
				atimeMs: 0, mtimeMs: 0, ctimeMs: 0, birthtimeMs: 0,
				atime: new Date(0), mtime: new Date(0), ctime: new Date(0), birthtime: new Date(0),
				dev: 0, ino: 0, mode: isDir ? 0o40755 : 0o100644, nlink: 1, uid: 0, gid: 0, rdev: 0
			};
			return stats;
		},
		lstatSync: (path: string) => fs.statSync(path),
		realpathSync: (path: string): string => realpathValue(path),
		realpath,
		readdirSync: (path: string, options?: string | { withFileTypes?: boolean }): unknown[] => {
			const rel = extensionRelative(path, host);
			const names = rel === null ? undefined : directoryEntries(rel, host);
			if (names === undefined) throw fsError('ENOENT', `no such file or directory, scandir '${path}'`);
			if (typeof options === 'object' && options?.withFileTypes) {
				const base = rel === '' ? '' : `${rel}/`;
				return names.map((name) => makeDirent(name, directoryEntries(`${base}${name}`, host) !== undefined, path));
			}
			return names;
		},
		/** The callback flavours: a package file answers synchronously from the map; a
		 *  workspace path goes through the bridge (confined there, as VS Code confines
		 *  `workspace.fs` to the open folders). `(path, cb)` and `(path, options, cb)`. */
		readdir: (path: string, ...rest: unknown[]) => {
			const { options, callback } = optionsAndCallback<(error: Error | null, names?: unknown[]) => void>(rest);
			const cb = callback ?? (() => undefined);
			const rel = extensionRelative(path, host);
			if (rel !== null && directoryEntries(rel, host) !== undefined) {
				cb(null, fs.readdirSync(path, options as { withFileTypes?: boolean }));
				return;
			}
			void host.bridge.request('fs.op', ['list', path]).then(
				(answer) => {
					const entries = (answer as { name: string; type?: number; kind?: number }[]) ?? [];
					cb(null, options.withFileTypes ? entries.map((entry) => makeDirent(entry.name, (entry.type ?? entry.kind) === 2, path)) : entries.map((entry) => entry.name));
				},
				(error) => cb(fsError('ENOENT', String(error)))
			);
		},
		lstat: (path: string, ...rest: unknown[]) => fs.stat(path, ...rest),
		access: (path: string, modeOrCb: number | ((error: Error | null) => void), maybeCb?: (error: Error | null) => void) => {
			const cb = typeof modeOrCb === 'function' ? modeOrCb : maybeCb;
			if (!cb) return;
			fs.stat(path, (error: Error | null) => cb(error ?? null));
		},
		stat: (path: string, ...rest: unknown[]) => {
			const cb = optionsAndCallback<(error: Error | null, stats?: unknown) => void>(rest).callback ?? (() => undefined);
			try {
				cb(null, fs.statSync(path));
			} catch {
				void host.bridge.request('fs.op', ['stat', path]).then(
					(answer) => {
						const stat = answer as { type: number; size: number } | null | undefined;
						// A null answer (a missing path, or a bridge without the op) is Node's
						// ENOENT: the callback fires with the error, never a throw — a package
						// probing an absent file must not die on an unhandled rejection.
						if (!stat) {
							cb(fsError('ENOENT', `stat: no such file or directory, ${path}`));
							return;
						}
						cb(null, {
							isFile: () => stat.type === 1,
							isDirectory: () => stat.type === 2,
							isSymbolicLink: () => stat.type === 64,
							isBlockDevice: () => false, isCharacterDevice: () => false, isFIFO: () => false, isSocket: () => false,
							size: stat.size, blksize: 4096, blocks: Math.ceil(stat.size / 512),
							atimeMs: 0, mtimeMs: 0, ctimeMs: 0, birthtimeMs: 0,
							atime: new Date(0), mtime: new Date(0), ctime: new Date(0), birthtime: new Date(0),
							dev: 0, ino: 0, mode: stat.type === 2 ? 0o40755 : 0o100644, nlink: 1, uid: 0, gid: 0, rdev: 0
						});
					},
					(error) => cb(fsError('ENOENT', String(error)))
				);
			}
		},
		readFile: (path: string, ...rest: unknown[]) => {
			// The encoding arrives as a string or as `{ encoding }` (Node takes both).
			const { options, callback } = optionsAndCallback<(error: Error | null, data?: unknown) => void>(rest);
			const cb = callback ?? (() => undefined);
			const encoding = typeof options.encoding === 'string' ? options.encoding : undefined;
			const text = mapFile(path);
			if (text === undefined) {
				// Not in the map: an extension-dir file the preload skipped, or a workspace
				// file — the host bridge reads workspace files (confined there, as in VS Code).
				void host.bridge.request('fs.op', ['read', path]).then(
					(answer) => {
						// No answer (a bridge without the op, a vanished file) is Node's ENOENT.
						const data = (answer as { data?: string } | null | undefined)?.data;
						if (typeof data !== 'string') cb(fsError('ENOENT', `no such file or directory, open '${path}'`));
						else cb(null, decodeBase64ToBuffer(data, encoding));
					},
					(error) => cb(fsError('ENOENT', String(error)))
				);
				return;
			}
			cb(null, encoding === undefined ? Buffer.from(encoder.encode(text)) : text);
		},
		writeFile: (path: string, data: unknown, ...rest: unknown[]) => {
			const cb = optionsAndCallback<(error: Error | null) => void>(rest).callback ?? (() => undefined);
			void host.bridge.request('fs.op', ['write', path, undefined, bufferToBase64(data)]).then(
				() => cb(null),
				(error) => cb(fsError('EACCES', `cannot write '${path}' here: ${String(error)}`))
			);
		},
		mkdir: (path: string, ...rest: unknown[]) => {
			const cb = optionsAndCallback<(error: Error | null) => void>(rest).callback ?? (() => undefined);
			void host.bridge.request('fs.op', ['mkdir', path]).then(() => cb(null), (error) => cb(fsError('EACCES', String(error))));
		},
		// The executable bit git hooks and shipped helper scripts need; the backend sets it
		// inside the workspace (and answers silently on platforms without a mode).
		chmod: (path: string, mode: number, cb?: (error: Error | null) => void) => {
			void host.bridge.request('fs.op', ['chmod', path, mode.toString(8)]).then(
				() => cb?.(null),
				(error) => cb?.(fsError('EACCES', `cannot chmod '${path}': ${String(error)}`))
			);
		},
		chmodSync: (path: string, _mode?: number): void => {
			// Files inside the preload map are the extension's own install copy; a mode flip
			// there is inert in this host and stays silent, the Node-noop-on-Windows shape.
			void path;
		},
		/** The map has no directories to create; an existing directory (any file beneath
		 *  it) succeeds silently — the `if (!existsSync(dir)) mkdirSync(dir)` shape every
		 *  activation-time setup uses — and anything else fails with its reason. */
		mkdirSync: (path: string, options?: { recursive?: boolean }): void => {
			const rel = extensionRelative(path, host);
			if (rel !== null && (rel === '' || directoryEntries(rel, host) !== undefined)) return;
			if (options?.recursive === true) return;
			throw fsError('EACCES', `cannot create directory '${path}' in this extension host`);
		},
		appendFile: (path: string, data: unknown, ...rest: unknown[]) => {
			const cb = optionsAndCallback<(error: Error | null) => void>(rest).callback ?? (() => undefined);
			// The current contents (the map's copy, else the workspace file), then the data.
			const existing = mapFile(path);
			const write = (text: string) => void host.bridge.request('fs.op', ['write', path, undefined, bufferToBase64(text + (typeof data === 'string' ? data : new TextDecoder().decode(data as Uint8Array)))]).then(() => cb(null), (error) => cb(fsError('EACCES', String(error))));
			if (existing !== undefined) {
				write(existing);
				return;
			}
			void host.bridge.request('fs.op', ['read', path]).then(
				(answer) => {
					const data = (answer as { data?: string } | null | undefined)?.data;
					write(typeof data === 'string' ? new TextDecoder().decode(Uint8Array.from(atob(data), (char) => char.charCodeAt(0))) : '');
				},
				() => write('')
			);
		},
		unlink: (path: string, cb: (error: Error | null) => void) => void host.bridge.request('fs.op', ['delete', path]).then(() => cb(null), (error) => cb(error as Error)),
		rmdir: (path: string, cb: (error: Error | null) => void) => void host.bridge.request('fs.op', ['delete', path]).then(() => cb(null), (error) => cb(error as Error)),
		/** `rm`/`rmdirSync`/`rmSync`: the modern removal spellings — `rmdirSync` is read
		 *  off the fs object and `.bind`-ed at module-eval time (ms-python's temp layer),
		 *  so the names must exist as functions even before any call. */
		rm: (path: string, optionsOrCb?: { recursive?: boolean; force?: boolean } | ((error: Error | null) => void), maybeCb?: (error: Error | null) => void) => {
			const cb = typeof optionsOrCb === 'function' ? optionsOrCb : maybeCb ?? (() => undefined);
			void host.bridge.request('fs.op', ['delete', path]).then(() => cb(null), (error) => cb(error as Error));
		},
		rmSync: (path: string, _options?: { recursive?: boolean; force?: boolean }): void => {
			void host.bridge.request('fs.op', ['delete', path]);
		},
		rmdirSync: (path: string): void => {
			void host.bridge.request('fs.op', ['delete', path]);
		},
		copyFile: (from: string, to: string, cb: (error: Error | null) => void) => {
			const text = mapFile(from);
			if (text === undefined) return void cb(fsError('ENOENT', `no such file or directory, copy '${from}'`));
			void host.bridge.request('fs.op', ['write', to, undefined, bufferToBase64(text)]).then(() => cb(null), (error) => cb(error as Error));
		},
		createReadStream: (path: string, options?: string | { start?: number; end?: number; highWaterMark?: number; encoding?: string }) => {
			const opts = typeof options === 'string' ? { encoding: options } : (options ?? {});
			const chunkSize = Math.max(1, Number(opts.highWaterMark) || 64 * 1024);
			const start = Math.max(0, Number(opts.start) || 0);
			const end = opts.end === undefined ? Infinity : Number(opts.end);
			let encoding = opts.encoding;
			const stream = new EventEmitter() as EventEmitter & Record<PropertyKey, unknown>;
			stream.readable = true;
			stream.path = path;
			stream.destroyed = false;
			// A readable starts paused, as Node's does: nothing flows until a consumer asks —
			// a `data` listener (a `pipe`'s, the async iterator's), or `resume()`. A stream
			// that flowed on creation read the file into no listener for every
			// create-then-await-then-listen shape.
			let flowing = false;
			let done = false;
			let dataBytes: Uint8Array | null = null;
			let offset = 0;
			const pump = () => {
				if (done || !flowing || !dataBytes) return;
				if (offset >= dataBytes.length) {
					done = true;
					stream.readable = false;
					stream.emit('end');
					stream.emit('close');
					return;
				}
				const next = Math.min(offset + chunkSize, dataBytes.length);
				const slice = new Buffer(dataBytes.subarray(offset, next));
				offset = next;
				stream.emit('data', encoding ? slice.toString(encoding) : slice);
				setTimeout(pump, 0);
			};
			const flow = () => {
				if (done || flowing) return;
				flowing = true;
				setTimeout(pump, 0);
			};
			// `on` is `addListener` in this EventEmitter, so the worker is captured once,
			// before the overrides below route every subscription through it.
			const add = stream.addListener.bind(stream) as (event: string | symbol, listener: (...args: unknown[]) => unknown) => typeof stream;
			const addOnce = stream.once.bind(stream) as typeof add;
			const prepend = stream.prependListener.bind(stream) as typeof add;
			const prependOnce = stream.prependOnceListener.bind(stream) as typeof add;
			const subscribe = (attach: typeof add) => (event: string | symbol, listener: (...args: unknown[]) => unknown) => {
				attach(event, listener);
				if (event === 'data') flow();
				return stream;
			};
			stream.on = stream.addListener = subscribe(add) as typeof stream.on;
			stream.once = subscribe(addOnce) as typeof stream.once;
			stream.prependListener = subscribe(prepend) as typeof stream.prependListener;
			stream.prependOnceListener = subscribe(prependOnce) as typeof stream.prependOnceListener;
			stream.pause = () => { flowing = false; return stream; };
			stream.resume = () => { flow(); return stream; };
			stream.destroy = (err?: Error) => {
				if (!done) {
					done = true;
					stream.destroyed = true;
					stream.readable = false;
					if (err) stream.emit('error', err);
					stream.emit('close');
				}
				return stream;
			};
			stream.close = stream.destroy;
			stream.setEncoding = (enc: string) => { encoding = enc; return stream; };
			stream.pipe = (dest: { write: (d: unknown) => void; end?: () => void }) => {
				stream.on('data', (chunk: unknown) => dest.write(chunk));
				stream.once('end', () => dest.end?.());
				return dest;
			};
			stream[Symbol.asyncIterator] = async function* () {
				const queue: unknown[] = [];
				let ended = false;
				let failure: unknown = null;
				let wake: (() => void) | null = null;
				const signal = () => { if (wake) { const w = wake; wake = null; w(); } };
				stream.on('data', (c: unknown) => { queue.push(c); signal(); });
				stream.once('end', () => { ended = true; signal(); });
				stream.once('error', (e: unknown) => { failure = e; signal(); });
				while (true) {
					if (queue.length > 0) { yield queue.shift(); continue; }
					if (failure !== null) throw failure;
					if (ended) return;
					await new Promise<void>((resolve) => { wake = resolve; });
				}
			};
			queueMicrotask(() => {
				if (done) return;
				fs.readFile(path, (error: Error | null, raw?: unknown) => {
					if (done) return;
					if (error) {
						done = true;
						stream.emit('error', error);
						stream.emit('close');
						return;
					}
					// A plain view over the bytes read: the window below is a native slice, never
					// the Buffer class's own.
					const full = raw instanceof Uint8Array ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : encoder.encode(String(raw ?? ''));
					const stop = Number.isFinite(end) ? Math.min(full.length, end + 1) : full.length;
					dataBytes = full.subarray(Math.min(start, full.length), Math.max(start, stop));
					stream.emit('open', 0);
					stream.emit('ready');
					// A consumer that asked before the read landed is flowing already.
					if (flowing) setTimeout(pump, 0);
				});
			});
			return stream;
		},
		createWriteStream: (path: string, options?: string | { encoding?: string; flags?: string }) => {
			const opts = typeof options === 'string' ? { encoding: options } : (options ?? {});
			const defaultEnc = opts.encoding ?? 'utf8';
			// Node's flag string, read as the letters present: `w` (the default) truncates,
			// `a` appends to what the file holds, `x` fails on an existing file.
			const flags = String(opts.flags ?? 'w');
			const stream = new EventEmitter() as EventEmitter & Record<string, unknown>;
			const parts: Uint8Array[] = [];
			let ended = false;
			stream.writable = true;
			stream.path = path;
			stream.bytesWritten = 0;
			stream.write = (chunk: unknown, encOrCb?: string | ((err?: Error | null) => void), maybeCb?: (err?: Error | null) => void) => {
				const cb = typeof encOrCb === 'function' ? encOrCb : maybeCb;
				const bytes = typeof chunk === 'string'
					? Buffer.from(chunk, typeof encOrCb === 'string' ? encOrCb : defaultEnc)
					: chunk instanceof Uint8Array ? chunk : encoder.encode(String(chunk ?? ''));
				parts.push(new Uint8Array(bytes));
				stream.bytesWritten = (stream.bytesWritten as number) + bytes.length;
				if (typeof cb === 'function') queueMicrotask(() => cb(null));
				return true;
			};
			const finish = (cb: (() => void) | undefined, prefix: Uint8Array) => {
				const total = prefix.length + parts.reduce((n, p) => n + p.length, 0);
				const merged = new Uint8Array(total);
				merged.set(prefix, 0);
				let at = prefix.length;
				for (const p of parts) { merged.set(p, at); at += p.length; }
				fs.writeFile(path, merged, (err: Error | null) => {
					if (err) {
						stream.emit('error', err);
						cb?.();
					} else { stream.emit('finish'); cb?.(); }
					stream.emit('close');
				});
			};
			const fail = (error: Error, cb: (() => void) | undefined) => {
				stream.emit('error', error);
				cb?.();
				stream.emit('close');
			};
			stream.end = (chunk?: unknown, encOrCb?: string | (() => void), maybeCb?: () => void) => {
				if (ended) return stream;
				const cb = (typeof chunk === 'function' ? chunk : typeof encOrCb === 'function' ? encOrCb : maybeCb) as (() => void) | undefined;
				if (chunk !== undefined && chunk !== null && typeof chunk !== 'function') {
					(stream.write as (c: unknown, e?: string) => void)(chunk, typeof encOrCb === 'string' ? encOrCb : undefined);
				}
				ended = true;
				const empty = new Uint8Array(0);
				if (flags.includes('x')) {
					// Exclusive creation: a file already there is Node's EEXIST, left as it was.
					fs.stat(path, (error: Error | null) => {
						if (!error) fail(fsError('EEXIST', `file already exists, open '${path}'`), cb);
						else finish(cb, empty);
					});
				} else if (flags.includes('a')) {
					fs.readFile(path, (error: Error | null, existing?: unknown) => {
						const prefix = !error && existing instanceof Uint8Array ? new Uint8Array(existing.buffer, existing.byteOffset, existing.byteLength) : empty;
						finish(cb, prefix);
					});
				} else {
					finish(cb, empty);
				}
				return stream;
			};
			stream.destroy = () => { ended = true; stream.emit('close'); return stream; };
			stream.close = stream.destroy;
			queueMicrotask(() => { stream.emit('open', 0); stream.emit('ready'); });
			return stream;
		},
		truncate: (path: string, lenOrCb?: number | ((error: Error | null) => void), maybeCb?: (error: Error | null) => void) => {
			const len = typeof lenOrCb === 'number' ? Math.max(0, Math.floor(lenOrCb)) : 0;
			const cb = typeof lenOrCb === 'function' ? lenOrCb : maybeCb ?? (() => undefined);
			fs.readFile(path, (error: Error | null, raw?: unknown) => {
				if (error) return cb(error);
				const src = raw instanceof Uint8Array ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength) : encoder.encode(String(raw ?? ''));
				const out = new Uint8Array(len);
				out.set(src.subarray(0, Math.min(src.length, len)));
				fs.writeFile(path, out, cb);
			});
		},
		/** File descriptors need real file handles the sandboxed frame has not got: an `open`
		 *  fails at call time with the reason (a binary viewer built on `fs.read` degrades,
		 *  an activation that never opens one does not notice). */
		open: callThrowsFn('fs.open') as never,
		read: callThrowsFn('fs.read') as never,
		close: callThrowsFn('fs.close') as never,
		fstat: callThrowsFn('fs.fstat') as never,
		/** A watch needs the host's file-event stream, which this frame does not receive;
		 *  the watcher answers nothing rather than failing the subscribe (VS Code's own
		 *  `createFileSystemWatcher` is the API extension code should prefer, and the shim
		 *  serves that). */
		watch: ((_target: unknown, _listenerOrOptions?: unknown) => ({
			close: () => undefined,
			add: () => undefined,
			unwatch: () => undefined,
			on: () => ({ close: () => undefined }),
			addListener: () => ({ close: () => undefined })
		})) as never,
		watchFile: (() => {
			const noop = () => ({ removeListener: () => undefined, close: () => undefined });
			return (target: unknown, listener: unknown) => {
				if (typeof listener === 'function') {
					// A registered callback that never fires is the honest degradation of "the
					// frame receives no file events"; firing it falsely would be worse.
				}
				return noop();
			};
		})() as never,
		unwatchFile: (): void => undefined,
		constants: {
			F_OK: 0, R_OK: 4, W_OK: 2, X_OK: 1,
			O_RDONLY: 0, O_WRONLY: 1, O_RDWR: 2, O_CREAT: 64, O_EXCL: 128, O_TRUNC: 512,
			O_APPEND: 1024, O_SYNC: 4096, O_DIRECTORY: 65536, O_NOFOLLOW: 131072
		},
		promises: null as unknown
	};
	(fs.realpathSync as unknown as { native: unknown }).native = fs.realpathSync;
	fs.promises = {
		access: (path: string, _mode?: number) =>
			new Promise<void>((resolve, reject) => {
				fs.stat(path, (error: Error | null) => (error ? reject(error) : resolve()));
			}),
		realpath: (path: string) => new Promise<string>((resolve, reject) => {
			try {
				resolve(realpathValue(path));
			} catch (error) {
				reject(error);
			}
		}),
		readFile: (path: string, options?: string | { encoding?: string }) => new Promise<unknown>((resolve, reject) => fs.readFile(path, options ?? {}, (error: Error | null, data?: unknown) => (error ? reject(error) : resolve(data)))),
		writeFile: (path: string, data: unknown, _options?: unknown) => new Promise<void>((resolve, reject) => fs.writeFile(path, data, (error: Error | null) => (error ? reject(error) : resolve()))),
		appendFile: (path: string, data: unknown, _options?: unknown) => new Promise<void>((resolve, reject) => fs.appendFile(path, data, (error: Error | null) => (error ? reject(error) : resolve()))),
		// Package files answer from the map, workspace paths through the bridge — the same
		// two-tier lookup as the callback flavours (the promise forms read the map alone
		// before, so a workspace directory or file always rejected).
		stat: (path: string, _options?: unknown) => new Promise<unknown>((resolve, reject) => fs.stat(path, (error: Error | null, stats?: unknown) => (error ? reject(error) : resolve(stats)))),
		lstat: (path: string, _options?: unknown) => new Promise<unknown>((resolve, reject) => fs.stat(path, (error: Error | null, stats?: unknown) => (error ? reject(error) : resolve(stats)))),
		readdir: (path: string, options?: string | { withFileTypes?: boolean }) => new Promise<unknown>((resolve, reject) => fs.readdir(path, options ?? {}, (error: Error | null, names?: unknown[]) => (error ? reject(error) : resolve(names)))),
		mkdir: (path: string, _options?: unknown) => new Promise<void>((resolve, reject) => fs.mkdir(path, (error: Error | null) => (error ? reject(error) : resolve()))),
		unlink: (path: string) => new Promise<void>((resolve, reject) => fs.unlink(path, (error) => (error ? reject(error) : resolve()))),
		truncate: (path: string, len = 0) => new Promise<void>((resolve, reject) => fs.truncate(path, len, (error: Error | null) => (error ? reject(error) : resolve())))
	};
	return fs;
}

