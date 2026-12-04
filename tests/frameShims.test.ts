// The frame host's Node `fs` shim over a workspace-confined bridge, and the Buffer it
// serves: a file read through `createReadStream` arrives once, in `highWaterMark` chunks
// and a `start` / `end` window alone; the stream waits for its consumer before it flows;
// `truncate` shortens a file both flavours; a write stream's `flags` append or refuse;
// and every Buffer slice answers its own window — the root cause beneath a stream that
// re-emitted the whole file per chunk and a truncate that overran its target.

import { describe, expect, it } from 'vitest';

import { createNodeBuiltins } from '../src/hosts/nodeShims';
import { Buffer, type ShimHost } from '../src/hosts/nodeShims/shared';

type Chunk = Buffer | string;

interface Readable {
	readonly destroyed: boolean;
	on(event: 'data', listener: (chunk: Chunk) => void): Readable;
	on(event: string, listener: (...args: unknown[]) => void): Readable;
	once(event: string, listener: (...args: unknown[]) => void): Readable;
	resume(): Readable;
	pause(): Readable;
	[Symbol.asyncIterator](): AsyncIterable<Chunk>;
}

interface Writable {
	write(chunk: Chunk): boolean;
	end(chunk?: Chunk, callback?: (error?: Error | null) => void): Writable;
	once(event: string, listener: (...args: unknown[]) => void): Writable;
}

interface Fs {
	readFileSync(path: string): Buffer;
	createReadStream(path: string, options?: Record<string, unknown>): Readable;
	createWriteStream(path: string, options?: Record<string, unknown>): Writable;
	truncate(path: string, len?: number, callback?: (error: Error | null) => void): void;
	promises: { truncate(path: string, len?: number): Promise<void> };
}

/** A host whose bridge is an in-memory workspace: `fs.op` read, write, stat and delete. */
function host(initial: Record<string, string> = {}) {
	const files = new Map<string, Uint8Array>();
	for (const [path, text] of Object.entries(initial)) files.set(path, new TextEncoder().encode(text));
	const request = async (method: string, args: unknown[]): Promise<unknown> => {
		if (method !== 'fs.op') return undefined;
		const [op, path, , payload] = args as [string, string, unknown?, string?];
		const bytes = files.get(path);
		switch (op) {
			case 'read':
				return bytes ? { data: btoa(String.fromCharCode(...bytes)) } : null;
			case 'write':
				files.set(path, Uint8Array.from(atob(payload ?? ''), (char) => char.charCodeAt(0)));
				return null;
			case 'stat':
				return bytes ? { type: 1, size: bytes.length } : null;
			case 'delete':
				files.delete(path);
				return null;
			default:
				return null;
		}
	};
	const builtins = createNodeBuiltins({
		nodeEnv: { platform: 'linux', arch: 'x64', homedir: '', tmpdir: '', hostname: 't', release: '', eol: '\n', separator: '/', delimiter: ':' },
		extensionPath: '/x',
		files: {},
		binaries: [],
		blobs: {},
		bridge: { request }
	} as ShimHost);
	const text = (path: string): string => new TextDecoder().decode(files.get(path));
	return { fs: builtins['fs'] as Fs, text };
}

/** Reads a stream to its end: the chunk sizes in order, and the bytes as text. */
function collect(stream: Readable): Promise<{ sizes: number[]; text: string }> {
	return new Promise((resolve, reject) => {
		const sizes: number[] = [];
		const parts: string[] = [];
		stream.on('data', (chunk: Chunk) => {
			sizes.push(chunk.length);
			parts.push(typeof chunk === 'string' ? chunk : chunk.toString());
		});
		stream.once('end', () => resolve({ sizes, text: parts.join('') }));
		stream.once('error', reject);
	});
}

/** Writes a stream to its finish, resolving with the error it raised instead, if any. */
function written(stream: Writable, chunk?: Chunk): Promise<Error | null> {
	return new Promise((resolve) => {
		let failure: Error | null = null;
		stream.once('error', (error: Error) => {
			failure = error;
		});
		stream.once('close', () => resolve(failure));
		stream.end(chunk);
	});
}

const DIGITS = '0123456789';

describe('the frame fs shim', () => {
	it('createReadStream yields the file once, in highWaterMark chunks', async () => {
		const text = DIGITS.repeat(250);
		const { fs } = host({ '/ws/data.txt': text });
		const { sizes, text: read } = await collect(fs.createReadStream('/ws/data.txt', { highWaterMark: 1000 }));
		expect(sizes).toEqual([1000, 1000, 500]);
		expect(read).toBe(text);
	});

	it('createReadStream reads a start / end window alone, and decodes through its encoding', async () => {
		const text = DIGITS.repeat(25);
		const { fs } = host({ '/ws/data.txt': text });
		const window = await collect(fs.createReadStream('/ws/data.txt', { start: 100, end: 109 }));
		expect(window.text).toBe(text.slice(100, 110));
		// A decoded chunk is the text of its bytes: every byte once, two hex characters each.
		const hex = await collect(fs.createReadStream('/ws/data.txt', { encoding: 'hex', highWaterMark: 50 }));
		expect(hex.text).toBe(Buffer.from(text, 'utf8').toString('hex'));
	});

	it('createReadStream waits for its consumer before it flows', async () => {
		const text = DIGITS.repeat(10);
		const { fs } = host({ '/ws/data.txt': text });
		const stream = fs.createReadStream('/ws/data.txt');
		// The create-then-await-then-listen shape: a stream flowing on creation had read
		// the file into no listener.
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect(await collect(stream)).toEqual({ sizes: [text.length], text });
		// The async iterator is a consumer too.
		const chunks: string[] = [];
		for await (const chunk of fs.createReadStream('/ws/data.txt', { highWaterMark: 80 })) chunks.push(typeof chunk === 'string' ? chunk : chunk.toString());
		expect(chunks.join('')).toBe(text);
	});

	it('truncate shortens a file and reports, in the callback and the promise flavour', async () => {
		const { fs, text } = host({ '/ws/log.txt': DIGITS });
		await new Promise<void>((resolve, reject) => fs.truncate('/ws/log.txt', 4, (error) => (error ? reject(error) : resolve())));
		expect(text('/ws/log.txt')).toBe('0123');
		await fs.promises.truncate('/ws/log.txt');
		expect(text('/ws/log.txt')).toBe('');
		// Past the file's end is Node's extension with zeros.
		await fs.promises.truncate('/ws/log.txt', 3);
		expect(text('/ws/log.txt')).toBe('\0\0\0');
	});

	it('createWriteStream appends under the a flags and refuses an existing file under the x flags', async () => {
		const { fs, text } = host({ '/ws/log.txt': 'LINE-1\n' });
		expect(await written(fs.createWriteStream('/ws/log.txt', { flags: 'a' }), 'NEW')).toBeNull();
		expect(text('/ws/log.txt')).toBe('LINE-1\nNEW');
		const refused = await written(fs.createWriteStream('/ws/log.txt', { flags: 'wx' }), 'OVER');
		expect((refused as { code?: string } | null)?.code).toBe('EEXIST');
		expect(text('/ws/log.txt')).toBe('LINE-1\nNEW');
		// `x` over a file that does not exist creates it.
		expect(await written(fs.createWriteStream('/ws/fresh.txt', { flags: 'wx' }), 'FIRST')).toBeNull();
		expect(text('/ws/fresh.txt')).toBe('FIRST');
		// The default still truncates.
		expect(await written(fs.createWriteStream('/ws/log.txt'), 'ONLY')).toBeNull();
		expect(text('/ws/log.txt')).toBe('ONLY');
	});
});

describe('the frame Buffer', () => {
	it('a slice answers its own window, never the whole backing buffer', () => {
		const whole = Buffer.from(DIGITS);
		expect(whole.subarray(2, 5).toString()).toBe('234');
		expect(whole.subarray(-3).toString()).toBe('789');
		expect(whole.subarray(2, 5).subarray(1).toString()).toBe('34');
		expect(whole.slice(1, 4).toString('hex')).toBe('313233');
		expect(whole.toString('utf8', 1, 3)).toBe('12');
		expect(whole.toString('hex', 1, 3)).toBe('3132');
		expect(whole.subarray(2, 5).toString('base64')).toBe('MjM0');
		expect(whole.readUInt8(4)).toBe(52);
		expect(Buffer.concat([whole.subarray(0, 2), whole.subarray(8)]).toString()).toBe('0189');
	});
});
