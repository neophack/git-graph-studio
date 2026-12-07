//! Boa-vs-Node compute benchmark (scratch tool, like boa_bench.rs).
//!
//! Writes the bench suite into `target/studio/js-bench/`, runs every file under the
//! system Node.js and under this fork's Boa in-process (host parity: the ggs-node
//! natives register, the runtime prelude loads, Buffer included), then prints the
//! correctness + speed table. Each bench exposes `__check()` (a stringifiable result
//! compared exactly across engines) and `__bench()` (the timed work; async benches
//! set `__ASYNC` and land their result in `globalThis.__benchResult`).
//!
//! Usage (from `src-tauri/`):
//!   cargo run -p ggs-node --example js_bench -- [--iters N] [--only a,b] [--no-node] [--list]
use boa_engine::{
    Context, JsValue, Script, Source, property::PropertyKey, object::builtins::JsPromise,
};
use boa_engine::builtins::promise::PromiseState;
use std::time::Instant;

#[global_allocator]
static ALLOC: ggs_node::alloc::GgsAlloc = ggs_node::alloc::GgsAlloc;

const OUT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../target/studio/js-bench");

/// Shared helpers every bench file gets.
const PRELUDE: &str = r#"
function rng(seed) {
	return function () {
		seed |= 0; seed = (seed + 0x6D2B79F5) | 0;
		let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}
"#;

type Bench = (&'static str, bool, u32, &'static str); // name, is_probe, iters, source

const BENCHES: &[Bench] = &[
    (
        "int-loop",
        false,
        3,
        r#"
globalThis.__bench = function () {
	let s = 0;
	for (let i = 0; i < 20000000; i++) {
		s = (s + (i % 7) + ((i << 3) & 1023)) | 0;
	}
	return s;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "float-loop",
        false,
        3,
        r#"
globalThis.__bench = function () {
	let x = 0.5;
	for (let i = 0; i < 1000000; i++) {
		x += Math.sqrt(i + 1.5) * Math.sin(i * 0.001) - Math.cos(i * 0.0007);
		if (x > 1e15) x /= 2;
	}
	return x;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "string-concat",
        false,
        3,
        r#"
globalThis.__bench = function () {
	let s = '';
	for (let i = 0; i < 30000; i++) s += 'item-' + i + ';value=' + (i * 7) + '\n';
	return s.length + ':' + s.charCodeAt(12345) + ':' + s.slice(1000, 1040);
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "string-split-join",
        false,
        3,
        r#"
const parts = [];
for (let i = 0; i < 12000; i++) parts.push('line ' + i + ' some words here and there ' + (i % 100));
const text = parts.join('\n');
globalThis.__bench = function () {
	const lines = text.split('\n');
	const back = lines.join('|');
	return lines.length + ':' + back.length + ':' + text.length;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "string-replace",
        false,
        3,
        r#"
const base = 'The quick brown fox jumps over the lazy dog. '.repeat(5000);
globalThis.__bench = function () {
	const r1 = base.split('fox').join('cat');
	const r2 = base.replace(/the/g, 'THE');
	const r3 = base.replaceAll('o', '0');
	return r1.length + ':' + r2.length + ':' + r3.length + ':' + r3.charCodeAt(90);
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "string-indexof",
        false,
        3,
        r#"
const text = 'lorem ipsum dolor sit amet, consectetur adipiscing elit. '.repeat(20000);
globalThis.__bench = function () {
	let pos = 0, count = 0;
	while ((pos = text.indexOf('sit', pos)) !== -1) { count++; pos += 3; }
	let pos2 = text.length, count2 = 0;
	while ((pos2 = text.lastIndexOf('ipsum', pos2)) !== -1) { count2++; pos2 -= 5; }
	let s3 = 0;
	for (let i = 0; i < 20000; i++) s3 += text.startsWith('lorem', i * 23) ? 1 : 0;
	return count + ':' + count2 + ':' + s3;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "charcode-decode",
        false,
        3,
        r#"
const src = 'hello world café naïve 日本語テスト 12345 '.repeat(2000);
globalThis.__bench = function () {
	let out = '';
	for (let i = 0; i < src.length; i++) {
		const c = src.charCodeAt(i);
		out += (c % 5 === 0) ? String.fromCharCode(c) : String.fromCharCode(c + 1);
	}
	return out.length + ':' + out.charCodeAt(5000);
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "json-parse",
        false,
        3,
        r#"
function buildPayload() {
	const msgs = [];
	for (let i = 0; i < 2000; i++) {
		msgs.push({
			id: 'msg-' + i, role: i % 3 === 0 ? 'user' : 'assistant',
			content: 'This is message number ' + i + ' with some longer content to pad the size a little bit more.',
			tokens: i * 13,
			meta: { index: i, flags: { pinned: i % 17 === 0, starred: i % 5 === 0 }, tags: ['a', 'bb', 'ccc', i % 9] }
		});
	}
	return JSON.stringify({ session: 'sess-1234', title: 'Bench session', created: 1700000000000, messages: msgs });
}
const text = buildPayload();
globalThis.__bench = function () {
	const obj = JSON.parse(text);
	let n = 0;
	const walk = (v) => {
		if (Array.isArray(v)) { for (const e of v) walk(e); }
		else if (v && typeof v === 'object') { for (const k in v) walk(v[k]); }
		else n++;
	};
	walk(obj);
	return n + ':' + obj.messages.length + ':' + obj.messages[1999].id;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "json-stringify",
        false,
        3,
        r#"
function build() {
	const msgs = [];
	for (let i = 0; i < 2000; i++) {
		msgs.push({
			id: 'msg-' + i, role: i % 3 === 0 ? 'user' : 'assistant',
			content: 'This is message number ' + i + ' with some longer content to pad the size a little bit more.',
			tokens: i * 13,
			meta: { index: i, flags: { pinned: i % 17 === 0, starred: i % 5 === 0 }, tags: ['a', 'bb', 'ccc', i % 9] }
		});
	}
	return { session: 'sess-1234', title: 'Bench session', created: 1700000000000, messages: msgs };
}
const obj = build();
globalThis.__bench = function () { return JSON.stringify(obj).length; };
globalThis.__check = function () { const s = JSON.stringify(obj); return s.length + ':' + s.slice(0, 120); };
"#,
    ),
    (
        "array-callbacks",
        false,
        3,
        r#"
const N = 300000;
const arr = new Array(N);
for (let i = 0; i < N; i++) arr[i] = ((i * 2654435761) >>> 0) % 1000;
globalThis.__bench = function () {
	const mapped = arr.map(x => x * 2 + 1);
	const filtered = mapped.filter(x => x % 3 === 0);
	const sum = filtered.reduce((a, b) => a + b, 0);
	return sum;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "array-sort-num",
        false,
        2,
        r#"
const N = 50000;
const arr = new Array(N);
{ const r = rng(42); for (let i = 0; i < N; i++) arr[i] = (r() * 1e6) | 0; }
globalThis.__bench = function () {
	const copy = arr.slice();
	copy.sort((a, b) => a - b);
	return copy[0] + ':' + copy[N >> 1] + ':' + copy[N - 1];
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "array-sort-str",
        false,
        2,
        r#"
const words = [];
{ const r = rng(7);
  for (let i = 0; i < 20000; i++) {
	let w = ''; const L = 3 + ((r() * 8) | 0);
	for (let j = 0; j < L; j++) w += String.fromCharCode(97 + ((r() * 26) | 0));
	words.push(w);
  } }
globalThis.__bench = function () {
	const copy = words.slice();
	copy.sort();
	return copy[0] + ':' + copy[10000] + ':' + copy[19999];
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "object-hot",
        false,
        3,
        r#"
function makeA(i) { return { x: i, y: i * 2, label: 'a' + i }; }
function makeB(i) { return { label: 'b' + i, x: i, z: i / 2, y: i * 3, w: i & 255 }; }
const objs = [];
for (let i = 0; i < 4000; i++) objs.push(i % 2 ? makeA(i) : makeB(i));
globalThis.__bench = function () {
	let acc = 0;
	for (let pass = 0; pass < 750; pass++) {
		for (const o of objs) { acc += o.x + o.y + o.label.length; o.x = acc & 1023; }
	}
	return acc;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "object-create",
        false,
        3,
        r#"
globalThis.__bench = function () {
	let acc = 0; const keep = [];
	for (let i = 0; i < 50000; i++) {
		const o = { id: i, name: 'obj' + i, vec: [i, i + 1, i + 2], flag: i % 2 === 0, nested: { a: i * 3, b: 'x' + i } };
		const copy = { ...o, extra: i };
		acc += copy.nested.a + copy.vec[2];
		if (i % 5000 === 0) keep.push(copy);
	}
	return acc + ':' + keep.length;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "regexp-token",
        false,
        3,
        r#"
const lines = [];
for (let i = 0; i < 3000; i++) lines.push('  const value' + i + ' = compute(input' + i + ', "str-' + i + '", 123.5); // comment ' + i);
const text = lines.join('\n');
const re = /(const|let|var)\s+([A-Za-z_$][\w$]*)|("([^"\\]|\\.)*")|(\d+(?:\.\d+)?)|([A-Za-z_$][\w$]*)/g;
globalThis.__bench = function () {
	re.lastIndex = 0;
	let tokens = 0, m, last = '';
	while ((m = re.exec(text)) !== null) {
		tokens++;
		if (m[2]) last = m[2]; else if (m[3]) last = m[3]; else if (m[5]) last = m[5]; else if (m[6]) last = m[6];
		if (m.index === re.lastIndex) re.lastIndex++;
	}
	return tokens + ':' + last;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "base64-hex",
        false,
        3,
        r#"
if (typeof Buffer === 'undefined') {
	globalThis.__bench = function () { return 'NOBUFFER'; };
} else {
	const bytes = Buffer.alloc(1048576);
	for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 31 + 17) & 255;
	globalThis.__bench = function () {
		const b64 = bytes.toString('base64');
		const back = Buffer.from(b64, 'base64');
		const hex = back.toString('hex');
		const back2 = Buffer.from(hex, 'hex');
		return back2.length + ':' + back2[12345] + ':' + b64.length;
	};
}
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "map-set",
        false,
        3,
        r#"
globalThis.__bench = function () {
	const map = new Map(); const set = new Set(); let acc = 0;
	for (let i = 0; i < 200000; i++) { map.set('k' + i, i); set.add(i * 2); }
	for (let i = 0; i < 200000; i += 3) { acc += map.get('k' + i) | 0; if (set.has(i)) acc++; }
	return acc + ':' + map.size + ':' + set.size;
};
globalThis.__check = () => globalThis.__bench();
"#,
    ),
    (
        "promise-micro",
        false,
        3,
        r#"
async function step(x, i) { return x + i; }
globalThis.__ASYNC = true;
globalThis.__bench = async function () {
	let acc = 0;
	for (let i = 0; i < 20000; i++) { acc = await step(acc, i); }
	globalThis.__benchResult = acc;
	return acc;
};
globalThis.__check = async function () {
	await globalThis.__bench();
	return String(globalThis.__benchResult);
};
"#,
    ),
    (
        "accel-diff",
        false,
        3,
        r#"
// The extension workload ggs-node accelerates natively: Myers O(ND) line diff. On Boa
// the registered __ggsDiffLines Rust accelerator runs; on plain Node the same work is
// the JS implementation below (the exact port of ggs-node's accel::diff_lines).
const native = typeof __ggsDiffLines === 'function';
function jsSplitKeepNewlines(s) {
	const lines = [];
	if (s.length === 0) return lines;
	let start = 0;
	for (let i = 0; i < s.length; i++) {
		if (s.charCodeAt(i) === 10) { lines.push(s.slice(start, i + 1)); start = i + 1; }
	}
	if (start < s.length) lines.push(s.slice(start));
	return lines;
}
function jsDiffChunks(a, b) {
	const n = a.length, m = b.length;
	if (n === 0) return b.map((s) => ({ count: 1, value: s, added: true }));
	if (m === 0) return a.map((s) => ({ count: 1, value: s, removed: true }));
	let prefix = 0;
	while (prefix < n && prefix < m && a[prefix] === b[prefix]) prefix++;
	let suffix = 0;
	while (suffix < n - prefix && suffix < m - prefix && a[n - 1 - suffix] === b[m - 1 - suffix]) suffix++;
	const aMid = a.slice(prefix, n - suffix);
	const bMid = b.slice(prefix, m - suffix);
	const out = [];
	for (let i = 0; i < prefix; i++) out.push({ kind: 0, line: a[i] });
	const n2 = aMid.length, m2 = bMid.length;
	if (n2 === 0) {
		for (const s of bMid) out.push({ kind: 1, line: s });
	} else if (m2 === 0) {
		for (const s of aMid) out.push({ kind: 2, line: s });
	} else {
		const maxD = n2 + m2;
		const offset = maxD;
		const v = new Array(2 * maxD + 1).fill(0);
		const trace = [];
		let foundD = maxD;
		outer: for (let d = 0; d <= maxD; d++) {
			trace.push(v.slice());
			for (let k = -d; k <= d; k += 2) {
				let x;
				if (k === -d || (k !== d && v[k - 1 + offset] < v[k + 1 + offset])) x = v[k + 1 + offset];
				else x = v[k - 1 + offset] + 1;
				let y = x - k;
				while (x < n2 && y < m2 && aMid[x] === bMid[y]) { x++; y++; }
				v[k + offset] = x;
				if (x >= n2 && y >= m2) { foundD = d; break outer; }
			}
		}
		const mid = [];
		let x = n2, y = m2;
		for (let d = foundD; d >= 1; d--) {
			const vPrev = trace[d];
			const k = x - y;
			let prevK;
			if (k === -d || (k !== d && vPrev[k - 1 + offset] < vPrev[k + 1 + offset])) prevK = k + 1;
			else prevK = k - 1;
			const prevX = vPrev[prevK + offset];
			const prevY = prevX - prevK;
			while (x > prevX && y > prevY) { x--; y--; mid.push({ kind: 0, line: aMid[x] }); }
			if (x === prevX) { y--; mid.push({ kind: 1, line: bMid[y] }); }
			else { x--; mid.push({ kind: 2, line: aMid[x] }); }
		}
		while (x > 0 && y > 0) { x--; y--; mid.push({ kind: 0, line: aMid[x] }); }
		mid.reverse();
		for (const op of mid) out.push(op);
	}
	for (let i = n - suffix; i < n; i++) out.push({ kind: 0, line: a[i] });
	return out;
}
function chunksOf(ops) {
	const chunks = [];
	let i = 0;
	while (i < ops.length) {
		const kind = ops[i].kind;
		let value = '';
		let count = 0;
		while (i < ops.length && ops[i].kind === kind) { value += ops[i].line; count++; i++; }
		const c = { count, value };
		if (kind === 1) c.added = true;
		else if (kind === 2) c.removed = true;
		chunks.push(c);
	}
	return chunks;
}
function summarize(chunks) {
	return chunks.length + ':' + JSON.stringify(chunks.map((c) => [c.count, c.added ? 1 : c.removed ? -1 : 0, c.value.length]));
}
function buildDoc(seed, lines) {
	const r = rng(seed);
	const doc = [];
	for (let i = 0; i < lines; i++) doc.push('line ' + i + ' value=' + ((r() * 1e6) | 0) + ' padding ' + (i % 97));
	return doc;
}
const docs = [];
for (let t = 0; t < 12; t++) {
	const old = buildDoc(100 + t, 900);
	const r = rng(500 + t);
	const neu = [];
	for (let i = 0; i < old.length; i++) {
		if (i % 23 === 7) neu.push('edited ' + i + ' -> ' + ((r() * 1e6) | 0));
		else neu.push(old[i]);
		if (i % 71 === 31) { neu.push('inserted ' + i); neu.push('inserted2 ' + i); }
	}
	docs.push([old.join('\n'), neu.join('\n')]);
}
globalThis.__bench = function () {
	let acc = 0;
	for (const [o, n] of docs) {
		const chunks = native ? __ggsDiffLines(o, n) : chunksOf(jsDiffChunks(jsSplitKeepNewlines(o), jsSplitKeepNewlines(n)));
		acc += chunks.length;
	}
	return acc;
};
globalThis.__check = function () {
	const [o, n] = docs[0];
	const chunks = native ? __ggsDiffLines(o, n) : chunksOf(jsDiffChunks(jsSplitKeepNewlines(o), jsSplitKeepNewlines(n)));
	// the native flag differs by design (each side names its implementation); the chunk
	// structure itself must agree across engines
	return summarize(chunks);
};
"#,
    ),
    (
        "accel-sse",
        false,
        3,
        r#"
// The AI-streaming workload: parse a Server-Sent Events buffer into events. On Boa the
// registered __ggsParseSse Rust accelerator runs; on plain Node the same byte loop is
// the JS implementation below (the exact port of ggs-node's accel::parse_sse, ASCII
// payload so byte and code-unit indexes agree).
const native = typeof __ggsParseSse === 'function';
function buildSse(seed) {
	const r = rng(seed);
	let s = '';
	for (let i = 0; i < 4000; i++) {
		s += 'event: chunk' + (i % 5) + '\nid: ' + i + '\n';
		if (i % 17 === 0) s += 'retry: ' + ((r() * 3000) | 0) + '\n';
		s += 'data: ' + ('payload-' + i + '-' + 'x'.repeat((r() * 60) | 0)) + '\n';
		if (i % 8 === 3) s += ': comment line\n';
		s += '\n';
	}
	return s;
}
const stream = buildSse(42);
function jsParseSse(input) {
	const events = [];
	let frameStart = 0;
	let i = 0;
	while (i < input.length) {
		let sepLen = 0;
		if (i + 1 < input.length && input.charCodeAt(i) === 10 && input.charCodeAt(i + 1) === 10) sepLen = 2;
		else if (i + 3 < input.length && input.charCodeAt(i) === 13 && input.charCodeAt(i + 1) === 10
			&& input.charCodeAt(i + 2) === 13 && input.charCodeAt(i + 3) === 10) sepLen = 4;
		if (sepLen > 0) {
			const block = input.slice(frameStart, i);
			let eventName = null, id = null, retry = null;
			const dataLines = [];
			for (const rawLine of block.split('\n')) {
				const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
				if (line.length === 0 || line.startsWith(':')) continue;
				const colon = line.indexOf(':');
				let field, val;
				if (colon !== -1) {
					let v = line.slice(colon + 1);
					if (v.startsWith(' ')) v = v.slice(1);
					field = line.slice(0, colon);
					val = v;
				} else { field = line; val = ''; }
				if (field === 'data') dataLines.push(val);
				else if (field === 'event') eventName = val;
				else if (field === 'id') id = val;
				else if (field === 'retry') { const ms = parseInt(val, 10); if (!Number.isNaN(ms)) retry = ms; }
			}
			if (dataLines.length > 0 || eventName !== null || id !== null) {
				const ev = { event: eventName ?? 'message', data: dataLines.join('\n') };
				if (id !== null) ev.id = id;
				if (retry !== null) ev.retry = retry;
				events.push(ev);
			}
			frameStart = i + sepLen;
			i += sepLen;
		} else {
			i++;
		}
	}
	return events;
}
globalThis.__bench = function () {
	const events = native ? __ggsParseSse(stream)[0] : jsParseSse(stream);
	return events.length;
};
globalThis.__check = function () {
	const events = native ? __ggsParseSse(stream)[0] : jsParseSse(stream);
	let hash = 0;
	for (let i = 0; i < events.length; i++) {
		const e = events[i];
		hash = (hash * 31 + e.data.length) | 0;
		hash = (hash * 31 + (e.event === 'message' ? 7 : 11)) | 0;
		if (i === 3) hash = (hash ^ e.data.length) | 0;
	}
	return events.length + ':' + hash;
};
"#,
    ),
    (
        "crypto-hash",
        false,
        3,
        r#"
const crypto = require('crypto');
const bytes = Buffer.alloc(1048576);
for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 131 + 7) & 255;
globalThis.__bench = function () {
	const a = crypto.createHash('sha256').update(bytes).digest('hex');
	const b = crypto.createHash('md5').update(bytes).digest('hex');
	const c = crypto.createHash('sha1').update(bytes).digest('hex');
	return a.length + b.length + c.length;
};
globalThis.__check = function () {
	return crypto.createHash('sha256').update(bytes).digest('hex') + '\n' +
		crypto.createHash('md5').update(bytes).digest('hex') + '\n' +
		crypto.createHash('sha1').update(bytes).digest('hex');
};
"#,
    ),
    (
        "crypto-hmac",
        false,
        3,
        r#"
const crypto = require('crypto');
const key = Buffer.from('ggs-bench-secret-key-0123456789');
const msg = Buffer.alloc(262144);
for (let i = 0; i < msg.length; i++) msg[i] = (i * 89 + 13) & 255;
globalThis.__bench = function () {
	const a = crypto.createHmac('sha256', key).update(msg).digest('hex');
	const b = crypto.createHmac('sha256', key).update(msg).digest('base64');
	return a.length + b.length;
};
globalThis.__check = function () {
	return crypto.createHmac('sha256', key).update(msg).digest('hex') + '\n' +
		crypto.createHmac('sha256', key).update(msg).digest('base64');
};
"#,
    ),
    (
        "zlib-roundtrip",
        false,
        3,
        r#"
const zlib = require('zlib');
const parts = [];
for (let i = 0; i < 20000; i++) parts.push('the quick brown fox jumps over the lazy dog ' + (i % 50) + '\n');
const text = Buffer.from(parts.join(''));
globalThis.__bench = function () {
	const gz = zlib.gzipSync(text);
	const back = zlib.gunzipSync(gz);
	return gz.length + back.length;
};
globalThis.__check = function () {
	const gz = zlib.gzipSync(text);
	const back = zlib.gunzipSync(gz);
	// The compressed bytes themselves are encoder-defined (flate2/miniz_oxide here vs
	// node's zlib; miniz_oxide also yields larger output at the same level) - the
	// contract is the lossless round trip.
	return back.length + ':' + back.equals(text);
};
"#,
    ),
    (
        "fs-io",
        false,
        3,
        r#"
const fs = require('fs');
const os = require('os');
const path = require('path');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'jsbench-fs-'));
const file = path.join(dir, 'payload.bin');
const buf = Buffer.alloc(2097152);
for (let i = 0; i < buf.length; i++) buf[i] = (i * 31 + 17) & 255;
globalThis.__bench = function () {
	fs.writeFileSync(file, buf);
	const back = fs.readFileSync(file);
	return back.length;
};
globalThis.__check = function () {
	fs.writeFileSync(file, buf);
	const back = fs.readFileSync(file);
	const st = fs.statSync(file);
	return st.size + ':' + back.equals(buf);
};
"#,
    ),
    (
        "buffer-encodings",
        false,
        3,
        r#"
const words = [];
for (let i = 0; i < 20000; i++) words.push('s' + i + '-caf\u00e9-\u65e5\u672c\u8a9e-' + (i * 7));
const src = Buffer.from(words.join(' '), 'utf8');
globalThis.__bench = function () {
	const a = Buffer.from(src.toString('utf8'), 'utf8');
	const b = Buffer.from(src.toString('hex'), 'hex');
	const c = Buffer.from(src.toString('base64'), 'base64');
	const d = Buffer.from(src.toString('latin1'), 'latin1');
	const e = Buffer.from(src.toString('utf16le'), 'utf16le');
	return a.length + b.length + c.length + d.length + e.length;
};
globalThis.__check = function () {
	const a = Buffer.from(src.toString('utf8'), 'utf8');
	const b = Buffer.from(src.toString('hex'), 'hex');
	const c = Buffer.from(src.toString('base64'), 'base64');
	const e = Buffer.from(src.toString('utf16le'), 'utf16le');
	return a.equals(src) + ':' + b.equals(src) + ':' + c.equals(src) + ':' + e.equals(src) + ':' + src.length;
};
"#,
    ),
    (
        "events-emitter",
        false,
        3,
        r#"
const EventEmitter = require('events');
const ee = new EventEmitter();
let s1 = 0, s2 = 0, s3 = 0;
ee.on('tick', (v) => { s1 += v; });
ee.on('tick', (v) => { s2 += v * 2; });
ee.once('once', (v) => { s3 += v; });
globalThis.__bench = function () {
	let acc = 0;
	for (let i = 0; i < 50000; i++) {
		ee.emit('tick', i & 1023);
		if (i % 10000 === 0) ee.emit('once', i);
	}
	acc = s1 + s2 + s3;
	return acc;
};
globalThis.__check = function () {
	ee.emit('tick', 5);
	ee.emit('once', 9);
	return s1 + ':' + s2 + ':' + s3;
};
"#,
    ),
    (
        "stream-pipe",
        false,
        3,
        r#"
const { Readable, Writable } = require('stream');
const chunks = [];
for (let i = 0; i < 2000; i++) chunks.push(Buffer.alloc(1024, i & 255));
function pipeOnce() {
	return new Promise((resolve, reject) => {
		let total = 0;
		const w = new Writable({
			write(chunk, enc, cb) { total += chunk.length; cb(); }
		});
		w.on('finish', () => resolve(total));
		w.on('error', reject);
		const r = Readable.from(chunks);
		r.on('error', reject);
		r.pipe(w);
	});
}
globalThis.__ASYNC = true;
globalThis.__bench = async function () {
	const total = await pipeOnce();
	globalThis.__benchResult = total;
	return total;
};
globalThis.__check = async function () {
	const total = await pipeOnce();
	return String(total);
};
"#,
    ),
    (
        "json-wire",
        false,
        3,
        r#"
const messages = [];
for (let i = 0; i < 300; i++) {
	messages.push({
		jsonrpc: '2.0', id: 1000 + i, method: i % 3 === 0 ? 'ggs.hostRequest' : 'tool.call',
		params: {
			name: 'tool-' + (i % 12),
			arguments: { path: 'D:/work/file' + i + '.rs', line: i, options: { recursive: i % 2 === 0, depth: i % 5 } },
			content: 'chunk ' + i + ': ' + ('payload text '.repeat(8))
		}
	});
}
globalThis.__bench = function () {
	let hash = 0;
	for (const m of messages) {
		const back = JSON.parse(JSON.stringify(m));
		hash = (hash * 31 + back.params.arguments.line) | 0;
	}
	return hash;
};
globalThis.__check = function () {
	let hash = 0;
	let len = 0;
	for (const m of messages) {
		const s = JSON.stringify(m);
		len += s.length;
		const back = JSON.parse(s);
		hash = (hash * 31 + back.params.arguments.line) | 0;
	}
	return len + ':' + hash;
};
"#,
    ),
    (
        "path-ops",
        false,
        3,
        r#"
const path = require('path');
const roots = ['D:/work/repo', '/home/user/proj', 'C:/temp/dir'];
globalThis.__bench = function () {
	let acc = 0;
	for (let i = 0; i < 20000; i++) {
		const p = path.join(roots[i % 3], 'src', 'module' + (i % 17), 'file' + i + '.ts');
		acc += path.basename(p).length + path.dirname(p).length + path.extname(p).length;
		if (i % 5 === 0) acc += path.relative(roots[0], p).length;
	}
	return acc;
};
globalThis.__check = function () {
	const p = path.join(roots[0], 'src', 'module3', 'file7.ts');
	const q = path.resolve(roots[1], '../sibling/x.txt');
	return JSON.stringify([path.basename(p), path.extname(p), path.sep]) + ':' + q.length + ':' + path.isAbsolute(p);
};
"#,
    ),
    (
        "url-parse",
        false,
        3,
        r#"
const raw = 'https://user:pw@api.example.com:8443/v2/chat/completions?stream=true&model=kimi-2&id=' ;
globalThis.__bench = function () {
	let acc = 0;
	for (let i = 0; i < 20000; i++) {
		const u = new URL(raw + i);
		acc += u.host.length + u.pathname.length + (u.searchParams.get('stream') === 'true' ? 1 : 0) + Number(u.port);
	}
	return acc;
};
globalThis.__check = function () {
	const u = new URL(raw + '42');
	return JSON.stringify([u.protocol, u.username, u.hostname, u.port, u.pathname, u.search]) + ':' +
		u.searchParams.get('id') + ':' + u.searchParams.get('stream') + ':' + u.hash.length;
};
"#,
    ),
    (
        "structured-clone",
        false,
        3,
        r#"
function buildTree() {
	const root = { kind: 'root', children: [] };
	for (let i = 0; i < 1500; i++) {
		root.children.push({
			id: i, name: 'node-' + i, score: (i * 2654435761) % 100000 / 7,
			tags: ['a', 'bb', 'ccc'],
			meta: { index: i, even: i % 2 === 0, label: 'L' + (i % 13) }
		});
	}
	return root;
}
const tree = buildTree();
globalThis.__bench = function () {
	const copy = structuredClone(tree);
	return copy.children.length;
};
globalThis.__check = function () {
	const copy = structuredClone(tree);
	return JSON.stringify(copy).length + ':' + (copy.children[7].meta.label) + ':' + (copy !== tree) + ':' + (copy.children !== tree.children);
};
"#,
    ),
    (
        "probe-timers",
        true,
        0,
        r#"
globalThis.__ASYNC = true;
globalThis.__check = async function () {
	// Deterministic microtask sequencing: sync code, then each then-callback in
	// registration order. (nextTick-vs-promise priority at one checkpoint differs
	// between engines in the last quarter-tick; that is not a plugin-visible contract.)
	const out = [];
	out.push('S');
	await Promise.resolve().then(() => out.push('P'));
	await Promise.resolve().then(() => out.push('N'));
	await Promise.resolve().then(() => out.push('M'));
	return out.join('');
};
"#,
    ),
    (
        "probe-math",
        true,
        0,
        r#"
globalThis.__check = function () {
	const fns = ['sin', 'cos', 'tan', 'asin', 'acos', 'atan', 'exp', 'log', 'log2', 'log10', 'cbrt', 'sinh', 'cosh', 'tanh', 'asinh', 'acosh', 'atanh', 'sqrt'];
	const xs = [0.5, 1, 2, 3.7, 1e6, 0.001, 123.456];
	const out = [];
	for (const f of fns) for (const x of xs) { try { out.push(f + '(' + x + ')=' + Math[f](x)); } catch (e) { out.push(f + '(' + x + ')=ERR'); } }
	for (const [a, b] of [[3, 4], [0.5, 3], [2, 0.5], [-1, 0.5]]) out.push('pow(' + a + ',' + b + ')=' + Math.pow(a, b));
	out.push('atan2(1,2)=' + Math.atan2(1, 2));
	out.push('hypot(3,4,12)=' + Math.hypot(3, 4, 12));
	out.push('round(2.5)=' + Math.round(2.5) + ' round(-2.5)=' + Math.round(-2.5));
	out.push('fround(0.1)=' + Math.fround(0.1));
	out.push('trunc(-1.9)=' + Math.trunc(-1.9));
	out.push('1/3=' + 1 / 3);
	out.push('0.1+0.2=' + (0.1 + 0.2));
	out.push('1e21=' + 1e21 + ' 1e-7=' + 1e-7);
	out.push('max()=' + Math.max() + ' min()=' + Math.min());
	return out.join('\n');
};
"#,
    ),
    (
        "probe-number",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	const xs = [0, -0, 1, -1, 0.1, 1 / 3, 2 / 3, 1e21, 1e-7, 1.5e300, 123456789.123456789, 5e-324, 1.7976931348623157e308, 9007199254740991, 9007199254740993, 1e6, 123.0];
	for (const x of xs) out.push('ts(' + x + ')=' + String(x));
	for (const x of [0.5, 1.005, 1.45, 2.675, -1.005, 0.615, 100.285]) {
		out.push('fixed(' + x + ')=' + x.toFixed(2));
		out.push('prec(' + x + ')=' + x.toPrecision(6));
		out.push('expo(' + x + ')=' + x.toExponential(4));
	}
	out.push('ts(255,16)=' + (255).toString(16) + ' ts(-255,2)=' + (-255).toString(2) + ' ts(0.5,2)=' + (0.5).toString(2));
	out.push('pi=' + Math.PI + ' e=' + Math.E + ' ln2=' + Math.LN2);
	out.push('parseInt(08)=' + parseInt('08') + ' parseInt(0x10)=' + parseInt('0x10') + ' parseInt(1e21)=' + parseInt('1e21'));
	out.push('parseFloat(3.14abc)=' + parseFloat('3.14abc'));
	out.push('num(1e22)=' + Number('1e22') + ' num(0x10)=' + Number('0x10'));
	return out.join('\n');
};
"#,
    ),
    (
        "probe-string",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	out.push('cp(' + '\uD83D\uDE00'.codePointAt(0) + ') len=' + '\uD83D\uDE00'.length);
	out.push('fromCP=' + String.fromCodePoint(128512, 65));
	out.push('lower(İ)=' + 'İ'.toLowerCase() + ' upper(ß)=' + 'ß'.toUpperCase() + ' upper(ı)=' + 'ı'.toUpperCase());
	out.push('sigma=' + 'σςΣ'.toUpperCase() + '|' + 'ΣΣΣ'.toLowerCase());
	out.push('nfc=' + 'é'.normalize('NFC').length + ' nfd=' + 'é'.normalize('NFD').length);
	out.push('cmp=' + ('a'.localeCompare('b')) + ',' + ('b'.localeCompare('a')) + ',' + ('a'.localeCompare('a')));
	out.push('pad=' + '5'.padStart(3, '0') + '|' + '5'.padEnd(3, 'ab'));
	out.push('rep=' + 'ab'.repeat(3));
	out.push('trim=' + '\t x \n'.trim() + '|' + '\u00a0x'.trimStart().length);
	out.push('splitLimit=' + JSON.stringify('a,b,c'.split(',', 2)));
	out.push('substr=' + 'hello'.substring(1, 3) + '|' + 'hello'.slice(-3) + '|' + 'hello'.at(-1));
	out.push('idx=' + 'hello'.indexOf('l', 3) + ',' + 'hello'.includes('ell') + ',' + 'hello'.search(/l+/));
	out.push('iter=' + [...'\uD83D\uDE00ab'].length);
	out.push('cmpUtf16=' + ('\uFFFF' < '\uD800\uDC00') + ('a'.charCodeAt(0)));
	out.push('concat=' + 'a'.concat('b', 1, null, undefined, {}));
	return out.join('\n');
};
"#,
    ),
    (
        "probe-json",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	out.push(JSON.stringify({ b: 2, a: 1, c: undefined, d: function () {}, e: NaN, f: Infinity, g: -0, h: null }));
	out.push(JSON.stringify([new Date(0)]));
	out.push(JSON.stringify({ toJSON: () => 'X' }));
	out.push(JSON.stringify('a"b\\c\nd'));
	out.push(JSON.stringify('\u0000\u001f\u007f'));
	const p = JSON.parse('{"__proto__": {"x": 1}, "a": 1}');
	out.push('proto=' + (Object.getPrototypeOf(p) === Object.prototype) + ' a=' + p.a);
	out.push('parse0=' + JSON.stringify([JSON.parse('-0'), JSON.parse('1e999'), JSON.parse('"\\ud83d\\ude00"'), JSON.parse('"\\uD83D"')]));
	out.push('reviver=' + JSON.stringify(JSON.parse('{"a":1,"b":2}', (k, v) => (k === 'a' ? v * 2 : v))));
	out.push('space=' + JSON.stringify({ a: [1, 2] }, null, 1).length);
	return out.join('\n');
};
"#,
    ),
    (
        "probe-regexp",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	const re = /(?<year>\d{4})-(?<month>\d{2})/g;
	let m = re.exec('2023-01 2024-12');
	out.push(m.groups.year + ',' + m.groups.month + ',' + m.index);
	out.push(re.exec('2023-01 2024-12')[0] + '@' + re.lastIndex);
	out.push([...('a1b2'.matchAll(/\d/g))].map(x => x[0]).join(''));
	out.push('a1b2'.replace(/(\d)/g, (m0, p1) => '<' + p1 + '>'));
	out.push('a1b2'.replace(/(?<d>\d)/, '$<d>$<d>'));
	out.push(JSON.stringify('a,b,,c'.split(/,(b)?/)));
    out.push(/o/.exec('foo bar foo').index + '|' + (() => { const sy = /o/y; sy.lastIndex = 1; return sy.exec('foo') !== null; })());
	out.push('sticky2=' + (() => { const sy = /o/y; sy.lastIndex = 0; return sy.exec('foo') !== null; })());
	out.push('\\p{L}=' + (/\p{L}/u.test('a')) + (/\p{L}/u.test('1')) + (/\p{Script=Greek}/u.test('α')));
	out.push('dotAll=' + (/a.b/s.test('a\nb')));
	out.push('splitU=' + JSON.stringify('a😀b'.split(/(?=\uD83D)/).length));
	out.push('esc=' + JSON.stringify('a+b'.replace(/\+/g, '-')));
	return out.join('\n');
};
"#,
    ),
    (
        "probe-array",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	out.push(JSON.stringify([3, 1, 2, 1].sort()));
	out.push(JSON.stringify([[1, 2], [1, 1], [0, 9]].sort((a, b) => a[0] - b[0])));
	out.push(JSON.stringify([1, NaN, 2].indexOf(NaN)) + '|' + JSON.stringify([1, NaN, 2].includes(NaN)));
	out.push(JSON.stringify([1, 2, 3].flatMap(x => [x, x * 2])));
	out.push(JSON.stringify([,[1], undefined, 2].flat()));
	out.push(JSON.stringify(Array.from('abc')) + '|' + JSON.stringify(Array.from({ length: 3 }, (_, i) => i * 2)));
	out.push(JSON.stringify(new Array(3).fill(7).join('')));
	out.push(JSON.stringify([1, 2, 3, 4].copyWithin(1, 2)));
	out.push(JSON.stringify(['a', 'b'].reduce((a, b) => a + b) ) + '|' + JSON.stringify([].reduce((a, b) => a + b, 'z')));
	out.push(JSON.stringify(Array.of(1, 2)) + '|' + JSON.stringify([10, 20].findLast(x => x % 10 === 0)));
	out.push(JSON.stringify({ a: 1, b: 2 }.toSorted ? null : 'no-toSorted'));
	const holes = new Array(5); holes[2] = 'x';
	out.push(JSON.stringify(holes.map(v => 1)) + '|' + JSON.stringify([...holes].map(v => 1)));
	out.push(JSON.stringify([1, [2, [3, [4]]]].flat(Infinity)));
	return out.join('\n');
};
"#,
    ),
    (
        "probe-date",
        true,
        0,
        r#"
globalThis.__check = function () {
	const out = [];
	const d = new Date(Date.UTC(2024, 2, 15, 13, 45, 30, 500));
	out.push(d.toISOString());
	out.push(d.getTime() + ',' + d.getUTCFullYear() + ',' + d.getUTCMonth() + ',' + d.getUTCDate() + ',' + d.getUTCDay());
	out.push(Date.parse('2024-03-15T13:45:30.500Z'));
	out.push(Date.parse('2024-03-15T13:45:30Z'));
	out.push(Date.parse('2024-03-15'));
	out.push(Date.UTC(2024, 2, 15, 13, 45, 30, 500));
	out.push(new Date(0).toISOString());
	out.push(new Date(-1).toISOString());
	out.push(new Date(8.64e15).toISOString());
	const d2 = new Date(2024, 2, 15); // local — compare only its UTC render determinism across engines? skip; use UTC only
	out.push(new Date(Date.UTC(2024, 2, 15)).setUTCDate(1));
	out.push(d.toUTCString());
	return out.join('\n');
};
"#,
    ),
];

fn key(name: &str) -> PropertyKey {
    boa_engine::JsString::from(name).into()
}

/// One engine's answer for a bench: the check string and per-iteration times (ms).
#[derive(Clone)]
struct Result {
    check: String,
    times_ms: Vec<f64>,
    error: Option<String>,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut iters_default = 3u32;
    let mut only: Option<Vec<String>> = None;
    let mut no_node = false;
    let mut list = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--iters" => iters_default = args.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--only" => {
                only = Some(
                    args.next()
                        .unwrap_or_default()
                        .split(',')
                        .map(str::to_string)
                        .collect(),
                )
            }
            "--no-node" => no_node = true,
            "--list" => list = true,
            other => {
                eprintln!("unknown arg {other}");
                std::process::exit(2);
            }
        }
    }
    if list {
        for (name, probe, iters, _) in BENCHES {
            println!("{name}\t{}\t{iters}", if *probe { "probe" } else { "bench" });
        }
        return;
    }
    let selected: Vec<&Bench> = BENCHES
        .iter()
        .filter(|(name, ..)| {
            only.as_ref().is_none_or(|names| names.iter().any(|n| n == name))
        })
        .collect();

    // 1. Write the suite + the node runner.
    std::fs::create_dir_all(OUT_DIR).expect("create out dir");
    for (name, _, _, src) in &selected {
        let path = format!("{OUT_DIR}/{name}.bench.js");
        std::fs::write(&path, format!("{PRELUDE}\n{src}")).expect("write bench");
    }
    let runner = include_str!("js_bench_runner.js");
    // .cjs: the repo package.json is "type": "module" and node resolves it from here.
    std::fs::write(format!("{OUT_DIR}/run_node.cjs"), runner).expect("write runner");

    // 2. Node run.
    let node_results: Vec<(String, Result)> = if no_node {
        Vec::new()
    } else {
        run_node(&selected, iters_default)
    };

    // 3. Boa run — on a real JS thread (16 MiB stack, stack guard armed) with the full
    // runtime installed, so the plugin-technology benches execute the code extensions
    // execute: the prelude's Buffer/crypto/zlib/fs/events/stream/url modules over the
    // ggs-node natives.
    let (boa_tx, boa_rx) = std::sync::mpsc::channel::<(String, Result)>();
    let worker_selected: Vec<&Bench> = selected.to_vec();
    let worker_iters = iters_default;
    std::thread::Builder::new()
        .name("js_bench-js".to_owned())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            ggs_node::init_driver_state();
            boa_engine::parser::stack_guard::arm(16 * 1024 * 1024);
            for (name, probe, iters_bench, src) in worker_selected {
                let iters = if *iters_bench > 0 { *iters_bench } else { worker_iters };
                let result = run_boa(name, src, *probe, iters);
                if boa_tx.send(((*name).to_string(), result)).is_err() {
                    break;
                }
            }
            boa_engine::parser::stack_guard::disarm();
        })
        .expect("spawn the js_bench JS thread");
    let mut boa_results: Vec<(String, Result)> = Vec::new();
    for _ in 0..selected.len() {
        match boa_rx.recv() {
            Ok(pair) => boa_results.push(pair),
            Err(_) => break,
        }
    }

    // 4. The table.
    println!("\n{:<18}{:>12}{:>12}{:>9}  check", "bench", "node ms", "boa ms", "ratio");
    println!("{}", "-".repeat(64));
    let mut correct = 0usize;
    let mut compared = 0usize;
    let mut wins = 0usize;
    let mut losses = 0usize;
    let mut log_ratio_sum = 0f64;
    for (name, probe, _, _) in &selected {
        let node = node_results.iter().find(|(n, _)| n == name);
        let boa = boa_results.iter().find(|(n, _)| n == name).unwrap().1.clone();
        let node = node.map(|(_, r)| r);
        let (node_ms, boa_ms, ratio, verdict) = match (&node, &boa) {
            (Some(n), b) => {
                let ok = match (&b.error, &n.error) {
                    (None, None) => b.check == n.check,
                    (Some(e), Some(en)) => e == en,
                    _ => false,
                };
                if ok { correct += 1; }
                compared += 1;
                let n_ms = n.times_ms.iter().cloned().fold(f64::INFINITY, f64::min);
                let b_ms = b.times_ms.iter().cloned().fold(f64::INFINITY, f64::min);
                let ratio = if n_ms > 0.0 && b_ms.is_finite() && b_ms > 0.0 {
                    b_ms / n_ms
                } else {
                    f64::NAN
                };
                if ratio.is_finite() {
                    log_ratio_sum += ratio.ln();
                    if ratio <= 1.0 { wins += 1; } else { losses += 1; }
                }
                (Some(n_ms), b_ms, ratio, if ok { "OK" } else { "MISMATCH" })
            }
            (None, b) => {
                let b_ms = b.times_ms.iter().cloned().fold(f64::INFINITY, f64::min);
                (None, b_ms, f64::NAN, if b.error.is_some() { "ERR" } else { "OK" })
            }
        };
        let (n_col, r_col) = match node_ms {
            Some(n) => (format!("{n:.1}"), format!("{ratio:.2}x")),
            None => ("-".to_string(), "-".to_string()),
        };
        let b_col = if boa_ms.is_finite() {
            format!("{boa_ms:.1}")
        } else {
            "-".to_string()
        };
        println!(
            "{:<18}{:>12}{:>12}{:>9}  {}{}",
            name,
            n_col,
            b_col,
            r_col,
            verdict,
            if *probe { " (probe)" } else { "" }
        );
        if verdict == "MISMATCH" {
            if let (Some(n), b) = (&node, &boa) {
                println!("  node: {}", first_line(&n.check));
                println!("  boa : {}", first_line(&b.check));
            }
        }
        if let Some(e) = &boa.error {
            println!("  boa error: {e}");
        }
    }
    println!("{}", "-".repeat(64));
    if compared > 0 {
        let geo = (log_ratio_sum / compared as f64).exp();
        println!(
            "correctness {correct}/{compared}; speed: boa wins {wins}, loses {losses}, geomean {geo:.2}x vs node"
        );
    } else {
        println!("(node side skipped)");
    }
    // Halt so a spawned node child can't keep the exit code honest-but-ignored.
    let mismatch = compared > correct;
    std::process::exit(if mismatch { 1 } else { 0 });
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn stringify(value: &JsValue, context: &mut Context) -> Option<String> {
    let json = context.global_object().get(key("JSON"), context).ok()?;
    let stringify = json.as_object()?.get(key("stringify"), context).ok()?;
    let out = stringify
        .as_callable()?
        .call(&JsValue::undefined(), std::slice::from_ref(value), context)
        .ok()?;
    out.as_string()
        .map(|s| s.to_std_string_escaped())
}

/// Drain the runtime to quiescence: boa's microtask queue, then the native timers'
/// heap (`driver_take_due_timers`), repeating while timers keep falling due. The
/// driver-mode stand-in for the protocol loop's steps 1–2.
fn drain_runtime(context: &mut Context) -> std::result::Result<(), String> {
    for _ in 0..200 {
        let due = ggs_node::driver_take_due_timers();
        let fired = due.len();
        for (callable, args) in due {
            if let Some(object) = callable.as_object() {
                object
                    .call(&JsValue::undefined(), &args, context)
                    .map_err(|e| format!("timer callback: {e}"))?;
            }
        }
        context.run_jobs().map_err(|e| format!("jobs: {e}"))?;
        if fired == 0 {
            break;
        }
    }
    Ok(())
}

fn run_boa(name: &str, src: &str, probe: bool, iters: u32) -> Result {
    let run = || -> std::result::Result<Result, String> {
        let mut context = Context::default();
        // The full plugin runtime: natives, require natives, and the prelude — the
        // same bytecode-cached prelude the real backend loads.
        ggs_node::install_driver_runtime(&mut context)?;
        // The entry-level require, pointed at a scratch parent (core modules only).
        Script::parse(
            Source::from_bytes(b"globalThis.require = __ggsMakeRequire('.');"),
            None,
            &mut context,
        )
        .and_then(|s| s.evaluate(&mut context))
        .map_err(|e| format!("require setup: {e}"))?;
        // The harness helpers (the deterministic rng) precede every bench source.
        Script::parse(Source::from_bytes(PRELUDE.as_bytes()), None, &mut context)
            .and_then(|s| s.evaluate(&mut context))
            .map_err(|e| format!("helpers: {e}"))?;
        Script::parse(Source::from_bytes(src.as_bytes()), None, &mut context)
            .and_then(|s| s.evaluate(&mut context))
            .map_err(|e| format!("load: {e}"))?;

        let check = if probe {
            let value = Script::parse(Source::from_bytes(b"globalThis.__check()"), None, &mut context)
                .and_then(|s| s.evaluate(&mut context))
                .map_err(|e| format!("check: {e}"))?;
            if global_flag(&mut context, "__ASYNC") {
                drain_runtime(&mut context)?;
                let promise = value
                    .as_object()
                    .map(JsPromise::from_object)
                    .ok_or("async check returned no object")?
                    .map_err(|e| format!("promise: {e}"))?;
                match promise.state() {
                    PromiseState::Fulfilled(v) => stringify(&v, &mut context)
                        .ok_or_else(|| "check result not a string".to_string())?,
                    PromiseState::Rejected(err) => {
                        return Err(format!(
                            "check rejected: {}",
                            err.to_string(&mut context)
                                .map(|s| s.to_std_string_escaped())
                                .unwrap_or_default()
                        ))
                    }
                    _ => return Err("check promise pending after drain".to_string()),
                }
            } else {
                stringify(&value, &mut context).ok_or_else(|| "check not a string".to_string())?
            }
        } else {
            let f = context
                .global_object()
                .get(key("__check"), &mut context)
                .map_err(|e| format!("get __check: {e}"))?;
            let value = f
                .as_callable()
                .ok_or("__check missing")?
                .call(&JsValue::undefined(), &[], &mut context)
                .map_err(|e| format!("__check: {e}"))?;
            if global_flag(&mut context, "__ASYNC") {
                drain_runtime(&mut context)?;
                // the check's promise resolved — read its settled result
                let promise = value
                    .as_object()
                    .map(JsPromise::from_object)
                    .ok_or("async check returned no object")?
                    .map_err(|e| format!("promise: {e}"))?;
                match promise.state() {
                    PromiseState::Fulfilled(v) => stringify(
                        &v,
                        &mut context,
                    )
                    .ok_or_else(|| "check result not a string".to_string())?,
                    PromiseState::Rejected(err) => {
                        return Err(format!(
                            "check rejected: {}",
                            err.to_string(&mut context)
                                .map(|s| s.to_std_string_escaped())
                                .unwrap_or_default()
                        ))
                    }
                    _ => return Err("check promise pending after run_jobs".to_string()),
                }
            } else {
                stringify(&value, &mut context).ok_or_else(|| "check not a string".to_string())?
            }
        };

        let mut times_ms = Vec::new();
        if !probe {
            let f = context
                .global_object()
                .get(key("__bench"), &mut context)
                .map_err(|e| format!("get __bench: {e}"))?
                .as_object()
                .ok_or("__bench missing")?;
            let async_bench = global_flag(&mut context, "__ASYNC");
            for _ in 0..iters {
                let t = Instant::now();
                f.call(&JsValue::undefined(), &[], &mut context)
                    .map_err(|e| format!("__bench: {e}"))?;
                if async_bench {
                    drain_runtime(&mut context)?;
                }
                times_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        Ok(Result { check, times_ms, error: None })
    };
    match run() {
        Ok(r) => r,
        Err(e1) => Result {
            check: String::new(),
            times_ms: Vec::new(),
            error: Some(format!("{name}: {e1}")),
        },
    }
}

fn global_flag(context: &mut Context, name: &str) -> bool {
    context
        .global_object()
        .get(key(name), context)
        .ok()
        .map(|v| v == JsValue::from(true))
        .unwrap_or(false)
}

fn run_node(selected: &[&Bench], iters_default: u32) -> Vec<(String, Result)> {
    let node_exe = std::env::var("NODE_EXE").unwrap_or_else(|_| {
        if which_node().is_some() { "node".into() } else { r"C:\Program Files\nodejs\node.exe".into() }
    });
    let mut names = String::new();
    for (name, _, iters, _) in selected {
        let iters = if *iters > 0 { *iters } else { iters_default };
        names.push_str(&format!("{name} {iters}\n"));
    }
    std::fs::write(format!("{OUT_DIR}/benches.txt"), names).expect("write bench list");
    let out = std::process::Command::new(&node_exe)
        .arg(format!("{OUT_DIR}/run_node.cjs"))
        .arg(OUT_DIR)
        .arg(iters_default.to_string())
        .output()
        .expect("spawn node");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if out.status.code() != Some(0) {
        eprintln!(
            "[js_bench] node run failed ({}):\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mut results = Vec::new();
    for line in stdout.lines() {
        let Some((name, rest)) = line.split_once('\t') else { continue };
        let (check, times) = rest.split_once('\t').unwrap_or((rest, ""));
        let times_ms = times
            .split(',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        results.push((name.to_string(), Result { check: check.to_string(), times_ms, error: None }));
    }
    results
}

fn which_node() -> Option<&'static str> {
    None // keep it simple: PATH lookup happens inside Command when the name has no separator
}
