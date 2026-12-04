// The Node `crypto` subset the frame serves: the digests (md5/sha1/sha256) the
// gravatar-class callers need, random fill and Hash — pure TypeScript.

import { Buffer, encodeString, encoder } from './shared';
import { callThrowsFn } from './shared';

export function bufferToBase64(data: unknown): string {
	if (typeof data === 'string') {
		let binary = '';
		const bytes = encoder.encode(data);
		for (let at = 0; at < bytes.length; at += 0x8000) binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
		return btoa(binary);
	}
	const bytes = data as Uint8Array;
	let binary = '';
	for (let at = 0; at < bytes.length; at += 0x8000) binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
	return btoa(binary);
}

export function decodeBase64ToBuffer(base64: string, encoding?: string): unknown {
	let binary = '';
	try {
		binary = atob(base64);
	} catch {
		binary = base64;
	}
	const bytes = new Uint8Array(binary.length);
	for (let at = 0; at < binary.length; at++) bytes[at] = binary.charCodeAt(at);
	if (encoding === undefined) return new Buffer(bytes);
	return new TextDecoder(encoding === 'utf-8' ? 'utf-8' : encoding).decode(bytes);
}

/* ---------- crypto: what can be real (random bytes), and honest failures elsewhere ---------- */

/** Fill a byte view from Web Crypto in 64 KiB slices (its per-call ceiling). */
function fillRandom(bytes: Uint8Array): Uint8Array {
	for (let at = 0; at < bytes.length; at += 65536) crypto.getRandomValues(bytes.subarray(at, Math.min(bytes.length, at + 65536)));
	return bytes;
}

export const cryptoShim = {
	getRandomValues: (array: Uint8Array) => crypto.getRandomValues(array),
	// Node's randomBytes: sync or with a callback, any size (Web Crypto caps one draw at
	// 64 KiB, so larger requests fill in slices).
	randomBytes: (size: number, callback?: (error: Error | null, bytes: Buffer) => void): Buffer | undefined => {
		const bytes = fillRandom(new Uint8Array(Math.max(0, Number(size) || 0)));
		if (typeof callback === 'function') {
			queueMicrotask(() => callback(null, new Buffer(bytes)));
			return undefined;
		}
		return new Buffer(bytes);
	},
	randomFillSync: (buffer: Uint8Array): Uint8Array => fillRandom(new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength)) && buffer,
	randomInt: (min: number, max?: number): number => {
		const [low, high] = max === undefined ? [0, min] : [min, max];
		const word = new Uint32Array(1);
		crypto.getRandomValues(word);
		return low + (word[0]! % Math.max(1, high - low));
	},
	/** RFC 4122 v4 — built here: an opaque-origin sandboxed frame is not a secure context,
	 *  where the browser's own `crypto.randomUUID` is absent. */
	randomUUID: (): string => {
		const b = fillRandom(new Uint8Array(16));
		b[6] = (b[6]! & 0x0f) | 0x40;
		b[8] = (b[8]! & 0x3f) | 0x80;
		const hex = [...b].map((byte) => byte.toString(16).padStart(2, '0')).join('');
		return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
	},
	timingSafeEqual: (a: Uint8Array, b: Uint8Array): boolean => {
		if (a.length !== b.length) throw new RangeError('Buffers must be the same length');
		let diff = 0;
		for (let at = 0; at < a.length; at++) diff |= a[at]! ^ b[at]!;
		return diff === 0;
	},
	webcrypto: crypto as unknown,
	subtle: crypto.subtle,
	/** The digest hashes a package's own URLs and signatures need (gravatar's md5 et al) —
	 *  synchronous, like Node's, so they are implemented here rather than bridged. */
	getHashes: (): string[] => ['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512'],
	createHash: (algorithm: string) => new Hash(algorithm),
	createHmac: (algorithm: string, key: string | Uint8Array | Buffer) => new Hmac(algorithm, key),
	createCipheriv: callThrowsFn('crypto.createCipheriv'),
	createDecipheriv: callThrowsFn('crypto.createDecipheriv'),
	createSign: callThrowsFn('crypto.createSign'),
	createVerify: callThrowsFn('crypto.createVerify')
};

/** `crypto.createHash(algorithm)` — md5, sha1 and sha256 over the accumulated data,
 *  digested as hex, base64, latin1 (Node's `binary`) or a Buffer. The one-shot helpers
 *  (`hash.update(...).update(...).digest(...)`) chain exactly as Node's do. */
class Hash {
	private blocks: Uint8Array[] = [];
	private size = 0;
	constructor(private readonly algorithm: string) {}

	update(data: string | Uint8Array | Buffer, inputEncoding?: string): this {
		const bytes = typeof data === 'string' ? encodeString(data, inputEncoding ?? 'utf8') : new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
		if (bytes.length > 0) {
			this.blocks.push(new Uint8Array(bytes));
			this.size += bytes.length;
		}
		return this;
	}

	digest(encoding: string = 'buffer'): string | Uint8Array {
		const all = new Uint8Array(this.size);
		let at = 0;
		for (const block of this.blocks) {
			all.set(block, at);
			at += block.length;
		}
		const digest = computeDigest(this.algorithm, all);
		return formatDigest(digest, encoding);
	}
}

/** `crypto.createHmac(algorithm, key)` — RFC 2104 HMAC over md5/sha1/sha224/sha256/sha384/sha512. */
class Hmac {
	private readonly blocks: Uint8Array[] = [];
	private size = 0;
	private readonly keyBytes: Uint8Array;
	constructor(private readonly algorithm: string, key: string | Uint8Array | Buffer) {
		this.keyBytes = typeof key === 'string' ? encodeString(key, 'utf8') : new Uint8Array(key.buffer, key.byteOffset, key.byteLength);
	}

	update(data: string | Uint8Array | Buffer, inputEncoding?: string): this {
		const bytes = typeof data === 'string' ? encodeString(data, inputEncoding ?? 'utf8') : new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
		if (bytes.length > 0) {
			this.blocks.push(new Uint8Array(bytes));
			this.size += bytes.length;
		}
		return this;
	}

	digest(encoding: string = 'buffer'): string | Uint8Array {
		const name = this.algorithm.toLowerCase().replace(/-/g, '');
		const blockSize = name === 'sha384' || name === 'sha512' ? 128 : 64;
		let k = this.keyBytes;
		if (k.length > blockSize) k = computeDigest(this.algorithm, k);
		const ipad = new Uint8Array(blockSize + this.size);
		const opad = new Uint8Array(blockSize);
		for (let i = 0; i < blockSize; i++) {
			const kb = i < k.length ? k[i]! : 0;
			ipad[i] = kb ^ 0x36;
			opad[i] = kb ^ 0x5c;
		}
		let at = blockSize;
		for (const b of this.blocks) { ipad.set(b, at); at += b.length; }
		const inner = computeDigest(this.algorithm, ipad);
		const outer = new Uint8Array(blockSize + inner.length);
		outer.set(opad, 0);
		outer.set(inner, blockSize);
		return formatDigest(computeDigest(this.algorithm, outer), encoding);
	}
}

function computeDigest(algorithm: string, all: Uint8Array): Uint8Array {
	const name = algorithm.toLowerCase().replace(/-/g, '');
	if (name === 'md5') return md5(all);
	if (name === 'sha1') return sha1(all);
	if (name === 'sha256' || name === 'sha224') return sha256(all, name === 'sha224');
	if (name === 'sha512' || name === 'sha384') return sha512(all, name === 'sha384');
	throw new Error(`digest method '${algorithm}' is not supported by this extension host (md5, sha1, sha224, sha256, sha384, sha512 are)`);
}

function formatDigest(digest: Uint8Array, encoding: string): string | Uint8Array {
	if (encoding === 'hex') return toHex(digest);
	if (encoding === 'base64') return base64Bytes(digest);
	if (encoding === 'base64url') return base64Bytes(digest).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
	if (encoding === 'buffer') return new Buffer(digest);
	let out = '';
	for (const byte of digest) out += String.fromCharCode(byte);
	return out;
}

function toHex(bytes: Uint8Array): string {
	let out = '';
	for (const byte of bytes) out += byte.toString(16).padStart(2, '0');
	return out;
}

function base64Bytes(bytes: Uint8Array): string {
	let binary = '';
	for (const byte of bytes) binary += String.fromCharCode(byte);
	return btoa(binary);
}

/** MD5 (RFC 1321) — gravatar and friends. */
function md5(message: Uint8Array): Uint8Array {
	const s = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
		5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
		4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
		6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
	const K = new Int32Array(64);
	for (let i = 0; i < 64; i++) K[i] = Math.floor(Math.abs(Math.sin(i + 1)) * 4294967296);
	const padded = new Uint8Array((((message.length + 8) >> 6) + 1) * 64);
	padded.set(message);
	padded[message.length] = 0x80;
	const bitLength = message.length * 8;
	const view = new DataView(padded.buffer);
	view.setUint32(padded.length - 8, bitLength >>> 0, true);
	view.setUint32(padded.length - 4, Math.floor(bitLength / 4294967296), true);
	let a0 = 0x67452301, b0 = 0xefcdab89, c0 = 0x98badcfe, d0 = 0x10325476;
	const rotl = (x: number, c: number) => (x << c) | (x >>> (32 - c));
	for (let chunk = 0; chunk < padded.length; chunk += 64) {
		const M = new Int32Array(16);
		for (let i = 0; i < 16; i++) M[i] = view.getInt32(chunk + i * 4, true);
		let A = a0, B = b0, C = c0, D = d0;
		for (let i = 0; i < 64; i++) {
			let F: number, g: number;
			if (i < 16) { F = (B & C) | (~B & D); g = i; }
			else if (i < 32) { F = (D & B) | (~D & C); g = (5 * i + 1) % 16; }
			else if (i < 48) { F = B ^ C ^ D; g = (3 * i + 5) % 16; }
			else { F = C ^ (B | ~D); g = (7 * i) % 16; }
			F = (F + A + K[i]! + M[g]!) | 0;
			A = D;
			D = C;
			C = B;
			B = (B + rotl(F, s[i]!)) | 0;
		}
		a0 = (a0 + A) | 0;
		b0 = (b0 + B) | 0;
		c0 = (c0 + C) | 0;
		d0 = (d0 + D) | 0;
	}
	const out = new Uint8Array(16);
	const outView = new DataView(out.buffer);
	outView.setInt32(0, a0, true);
	outView.setInt32(4, b0, true);
	outView.setInt32(8, c0, true);
	outView.setInt32(12, d0, true);
	return out;
}

/** SHA-1 (FIPS 180-4) — the short signatures. */
function sha1(message: Uint8Array): Uint8Array {
	const padded = new Uint8Array((((message.length + 8) >> 6) + 1) * 64);
	padded.set(message);
	padded[message.length] = 0x80;
	const bitLength = message.length * 8;
	const view = new DataView(padded.buffer);
	view.setUint32(padded.length - 8, Math.floor(bitLength / 4294967296));
	view.setUint32(padded.length - 4, bitLength >>> 0);
	let h0 = 0x67452301, h1 = 0xefcdab89, h2 = 0x98badcfe, h3 = 0x10325476, h4 = 0xc3d2e1f0;
	const rotl = (x: number, c: number) => (x << c) | (x >>> (32 - c));
	const w = new Int32Array(80);
	for (let chunk = 0; chunk < padded.length; chunk += 64) {
		for (let i = 0; i < 16; i++) w[i] = view.getInt32(chunk + i * 4);
		for (let i = 16; i < 80; i++) w[i] = rotl(w[i - 3]! ^ w[i - 8]! ^ w[i - 14]! ^ w[i - 16]!, 1);
		let a = h0, b = h1, c = h2, d = h3, e = h4;
		for (let i = 0; i < 80; i++) {
			let f: number, k: number;
			if (i < 20) { f = (b & c) | (~b & d); k = 0x5a827999; }
			else if (i < 40) { f = b ^ c ^ d; k = 0x6ed9eba1; }
			else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8f1bbcdc; }
			else { f = b ^ c ^ d; k = 0xca62c1d6; }
			const temp = (rotl(a, 5) + f + e + k + w[i]!) | 0;
			e = d;
			d = c;
			c = rotl(b, 30);
			b = a;
			a = temp;
		}
		h0 = (h0 + a) | 0;
		h1 = (h1 + b) | 0;
		h2 = (h2 + c) | 0;
		h3 = (h3 + d) | 0;
		h4 = (h4 + e) | 0;
	}
	const out = new Uint8Array(20);
	const outView = new DataView(out.buffer);
	outView.setInt32(0, h0);
	outView.setInt32(4, h1);
	outView.setInt32(8, h2);
	outView.setInt32(12, h3);
	outView.setInt32(16, h4);
	return out;
}

/** SHA-256 (FIPS 180-4); sha224 shares the schedule with a shorter cut. */
function sha256(message: Uint8Array, sha224 = false): Uint8Array {
	const K = [
		0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
		0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
		0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
		0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
		0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
		0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
		0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
		0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2];
	const H = sha224
		? [0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939, 0xffc00b31, 0x68581511, 0x64f98fa7, 0xbefa4fa4]
		: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
	const padded = new Uint8Array((((message.length + 8) >> 6) + 1) * 64);
	padded.set(message);
	padded[message.length] = 0x80;
	const bitLength = message.length * 8;
	const view = new DataView(padded.buffer);
	view.setUint32(padded.length - 8, Math.floor(bitLength / 4294967296));
	view.setUint32(padded.length - 4, bitLength >>> 0);
	const rotr = (x: number, c: number) => (x >>> c) | (x << (32 - c));
	const w = new Int32Array(64);
	for (let chunk = 0; chunk < padded.length; chunk += 64) {
		for (let i = 0; i < 16; i++) w[i] = view.getInt32(chunk + i * 4);
		for (let i = 16; i < 64; i++) {
			const s0 = rotr(w[i - 15]!, 7) ^ rotr(w[i - 15]!, 18) ^ (w[i - 15]! >>> 3);
			const s1 = rotr(w[i - 2]!, 17) ^ rotr(w[i - 2]!, 19) ^ (w[i - 2]! >>> 10);
			w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) | 0;
		}
		const v = [...H];
		for (let i = 0; i < 64; i++) {
			const S1 = rotr(v[4]!, 6) ^ rotr(v[4]!, 11) ^ rotr(v[4]!, 25);
			const ch = (v[4]! & v[5]!) ^ (~v[4]! & v[6]!);
			const temp1 = (v[7]! + S1 + ch + K[i]! + w[i]!) | 0;
			const S0 = rotr(v[0]!, 2) ^ rotr(v[0]!, 13) ^ rotr(v[0]!, 22);
			const maj = (v[0]! & v[1]!) ^ (v[0]! & v[2]!) ^ (v[1]! & v[2]!);
			const temp2 = (S0 + maj) | 0;
			v[7] = v[6]!;
			v[6] = v[5]!;
			v[5] = v[4]!;
			v[4] = (v[3]! + temp1) | 0;
			v[3] = v[2]!;
			v[2] = v[1]!;
			v[1] = v[0]!;
			v[0] = (temp1 + temp2) | 0;
		}
		for (let i = 0; i < 8; i++) H[i] = (H[i]! + v[i]!) | 0;
	}
	const out = new Uint8Array(sha224 ? 28 : 32);
	const outView = new DataView(out.buffer);
	for (let i = 0; i < (sha224 ? 7 : 8); i++) outView.setInt32(i * 4, H[i]!);
	return out;
}

/** SHA-512 & SHA-384 (FIPS 180-4) using 64-bit BigInt arithmetic. */
function sha512(message: Uint8Array, sha384 = false): Uint8Array {
	const MASK = 0xffffffffffffffffn;
	const K = [
		0x428a2f98d728ae22n, 0x7137449123ef65cdn, 0xb5c0fbcfec4d3b2fn, 0xe9b5dba58189dbbcn,
		0x3956c25bf348b538n, 0x59f111f1b605d019n, 0x923f82a4af194f9bn, 0xab1c5ed5da6d8118n,
		0xd807aa98a3030242n, 0x12835b0145706fben, 0x243185be4ee4b28cn, 0x550c7dc3d5ffb4e2n,
		0x72be5d74f27b896fn, 0x80deb1fe3b1696b1n, 0x9bdc06a725c71235n, 0xc19bf174cf692694n,
		0xe49b69c19ef14ad2n, 0xefbe4786384f25e3n, 0x0fc19dc68b8cd5b5n, 0x240ca1cc77ac9c65n,
		0x2de92c6f592b0275n, 0x4a7484aa6ea6e483n, 0x5cb0a9dcbd41fbd4n, 0x76f988da831153b5n,
		0x983e5152ee66dfabn, 0xa831c66d2db43210n, 0xb00327c898fb213fn, 0xbf597fc7beef0ee4n,
		0xc6e00bf33da88fc2n, 0xd5a79147930aa725n, 0x06ca6351e003826fn, 0x142929670a0e6e70n,
		0x27b70a8546d22ffcn, 0x2e1b21385c26c926n, 0x4d2c6dfc5ac42aedn, 0x53380d139d95b3dfn,
		0x650a73548baf63den, 0x766a0abb3c77b2a8n, 0x81c2c92e47edaee6n, 0x92722c851482353bn,
		0xa2bfe8a14cf10364n, 0xa81a664bbc423001n, 0xc24b8b70d0f89791n, 0xc76c51a30654be30n,
		0xd192e819d6ef5218n, 0xd69906245565a910n, 0xf40e35855771202an, 0x106aa07032bbd1b8n,
		0x19a4c116b8d2d0c8n, 0x1e376c085141ab53n, 0x2748774cdf8eeb99n, 0x34b0bcb5e19b48a8n,
		0x391c0cb3c5c95a63n, 0x4ed8aa4ae3418acbn, 0x5b9cca4f7763e373n, 0x682e6ff3d6b2b8a3n,
		0x748f82ee5defb2fcn, 0x78a5636f43172f60n, 0x84c87814a1f0ab72n, 0x8cc702081a6439ecn,
		0x90befffa23631e28n, 0xa4506cebde82bde9n, 0xbef9a3f7b2c67915n, 0xc67178f2e372532bn,
		0xca273eceea26619cn, 0xd186b8c721c0c207n, 0xeada7dd6cde0eb1en, 0xf57d4f7fee6ed178n,
		0x06f067aa72176fban, 0x0a637dc5a2c898a6n, 0x113f9804bef90daen, 0x1b710b35131c471bn,
		0x28db77f523047d84n, 0x32caab7b40c72493n, 0x3c9ebe0a15c9bebcn, 0x431d67c49c100d4cn,
		0x4cc5d4becb3e42b6n, 0x597f299cfc657e2an, 0x5fcb6fab3ad6faecn, 0x6c44198c4a475817n
	];
	const H = sha384
		? [0xcbbb9d5dc1059ed8n, 0x629a292a367cd507n, 0x9159015a3070dd17n, 0x152fecd8f70e5939n, 0x67332667ffc00b31n, 0x8eb44a8768581511n, 0xdb0c2e0d64f98fa7n, 0x47b5481dbefa4fa4n]
		: [0x6a09e667f3bcc908n, 0xbb67ae8584caa73bn, 0x3c6ef372fe94f82bn, 0xa54ff53a5f1d36f1n, 0x510e527fade682d1n, 0x9b05688c2b3e6c1fn, 0x1f83d9abfb41bd6bn, 0x5be0cd19137e2179n];
	const totalBlocks = (((message.length + 16) >> 7) + 1);
	const padded = new Uint8Array(totalBlocks * 128);
	padded.set(message);
	padded[message.length] = 0x80;
	const view = new DataView(padded.buffer);
	const bitLen = BigInt(message.length) * 8n;
	view.setBigUint64(padded.length - 16, bitLen >> 64n, false);
	view.setBigUint64(padded.length - 8, bitLen & MASK, false);
	const rotr = (x: bigint, n: bigint) => ((x >> n) | (x << (64n - n))) & MASK;
	const w = new Array<bigint>(80);
	for (let chunk = 0; chunk < padded.length; chunk += 128) {
		for (let i = 0; i < 16; i++) w[i] = view.getBigUint64(chunk + i * 8, false);
		for (let i = 16; i < 80; i++) {
			const s0 = rotr(w[i - 15]!, 1n) ^ rotr(w[i - 15]!, 8n) ^ (w[i - 15]! >> 7n);
			const s1 = rotr(w[i - 2]!, 19n) ^ rotr(w[i - 2]!, 61n) ^ (w[i - 2]! >> 6n);
			w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) & MASK;
		}
		let [a, b, c, d, e, f, g, h] = H as [bigint, bigint, bigint, bigint, bigint, bigint, bigint, bigint];
		for (let i = 0; i < 80; i++) {
			const S1 = rotr(e, 14n) ^ rotr(e, 18n) ^ rotr(e, 41n);
			const ch = (e & f) ^ ((~e & MASK) & g);
			const temp1 = (h + S1 + ch + K[i]! + w[i]!) & MASK;
			const S0 = rotr(a, 28n) ^ rotr(a, 34n) ^ rotr(a, 39n);
			const maj = (a & b) ^ (a & c) ^ (b & c);
			const temp2 = (S0 + maj) & MASK;
			h = g; g = f; f = e; e = (d + temp1) & MASK;
			d = c; c = b; b = a; a = (temp1 + temp2) & MASK;
		}
		const next = [a, b, c, d, e, f, g, h];
		for (let i = 0; i < 8; i++) H[i] = (H[i]! + next[i]!) & MASK;
	}
	const out = new Uint8Array(sha384 ? 48 : 64);
	const outView = new DataView(out.buffer);
	for (let i = 0; i < (sha384 ? 6 : 8); i++) outView.setBigUint64(i * 8, H[i]!, false);
	return out;
}

/* ---------- os and the process global ---------- */

