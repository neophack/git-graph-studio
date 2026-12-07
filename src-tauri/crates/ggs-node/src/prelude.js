// The pretend Node runtime's JavaScript half: the pieces that are far shorter in JS than in
// Rust — console, EventEmitter, Buffer, timers, util.format, `process`, and the two
// compatibility stubs (`vscode`, the frame host's API) — layered over the `__ggs*` native
// functions `builtins.rs` registers. Everything here runs before the package's own entry,
// in the same global object; nothing here is the package's protocol (that is `ggs`, also
// assembled below over its natives).

/* ---------- Symbol.dispose / Symbol.asyncDispose ----------
 * Explicit resource management's well-known symbols, which Boa does not define. Bundlers
 * lower `using` to a helper that looks up `Symbol.dispose || Symbol.for("Symbol.dispose")`
 * while the disposables themselves are written `{ [Symbol.dispose]() {} }`: without the
 * symbol those land under the key "undefined" and every `using` throws "Object not
 * disposable" (claude-code's transcript reads did). The registry symbols are the ones the
 * helpers already fall back to, so both sides agree. */
for (const name of ['dispose', 'asyncDispose']) {
	if (typeof Symbol[name] !== 'symbol') {
		Object.defineProperty(Symbol, name, { value: Symbol.for(`Symbol.${name}`), writable: false, enumerable: false, configurable: false });
	}
}

/* ---------- console: everything is stderr (stdout is the ggs-ext/1 protocol) ---------- */
(() => {
	const emit = (level, args) => {
		try {
			__ggsEmitLog(level, util.format(...args));
		} catch {
			/* a log must never take the runtime down */
		}
	};
	const make = (level) => (...args) => emit(level, args);
	globalThis.console = {
		log: make('log'),
		info: make('info'),
		warn: make('warn'),
		error: make('error'),
		debug: make('debug'),
		trace: make('debug'),
		assert(cond, ...args) {
			if (!cond) throw new Error(`Assertion failed: ${util.format(...args)}`);
		}
	};
})();

/* ---------- the standard-library gaps Boa leaves: Date's locale methods ---------- */
/* Boa 0.20 answers Date's toLocale* family with a `Function Unimplemented` throw, and
   package code written against Node calls them freely (git-graph-rs formats its commit
   search's pick details with `new Date(...).toLocaleString()`). Each one the native
   implementation cannot serve is replaced by the shape of the non-locale method Boa does
   implement — not a localised rendering, but a string where the throw was. */
(() => {
	const day = (date) => date.toDateString();
	const clock = (date) => date.toTimeString().slice(0, 8);
	const shapes = {
		toLocaleString: (date) => `${day(date)}, ${clock(date)}`,
		toLocaleDateString: day,
		toLocaleTimeString: clock
	};
	for (const [name, shape] of Object.entries(shapes)) {
		try {
			new Date(0)[name]();
		} catch {
			Date.prototype[name] = function () {
				return shape(this);
			};
		}
	}
})();

/* ---------- the standard-library gaps Boa leaves: Intl ---------- */
/* Boa (0.21, as vendored) ships no Intl at all, and bundle code written against Node
   references it freely at module scope (a grapheme truncation helper constructs
   `Intl.Segmenter` before any function runs — the reference alone killed kimi-code's
   evaluation). Not localised anything: Segmenter segments by code point (grapheme
   clusters degrade, the truncation still terminates), DateTimeFormat answers the local
   clock (or UTC) as the parts its options ask for. Defining `Intl` turns every
   `typeof Intl !== 'undefined'` feature check true, so the constructors such checks
   reach for next — NumberFormat, Collator, PluralRules — exist too, in their plainest
   en-US form, instead of failing as "not a constructor". */
(() => {
	if (typeof globalThis.Intl !== 'undefined') return;
	const pad2 = (value) => String(value).padStart(2, '0');
	class Segmenter {
		constructor(locale, options = {}) {
			this.locale = locale;
			this.granularity = options.granularity ?? 'grapheme';
		}
		segment(value) {
			const text = String(value);
			const word = this.granularity === 'word';
			if (!word) {
				// Lazy code-point iterator: avoids materializing O(N) segment objects when
				// callers break early (e.g. Kimi's `truncate(text, max)`).
				return {
					*[Symbol.iterator]() {
						let index = 0;
						for (const segment of text) {
							yield { segment, index, input: text };
							index += segment.length;
						}
					},
					containing(at = 0) {
						const pos = Math.trunc(Number(at)) || 0;
						if (pos < 0 || pos >= text.length) return undefined;
						let index = 0;
						for (const segment of text) {
							if (pos >= index && pos < index + segment.length) {
								return { segment, index, input: text };
							}
							index += segment.length;
						}
						return undefined;
					}
				};
			}
			const pieces = text.split(/(\s+|[^\p{L}\p{N}_\s]+)/u).filter((part) => part !== '');
			let index = 0;
			const parts = pieces.map((segment) => {
				const part = { segment, index, input: text };
				part.isWordLike = /[\p{L}\p{N}_]/u.test(segment);
				index += segment.length;
				return part;
			});
			// A Segments object: iterable any number of times, plus `containing(index)`.
			return {
				[Symbol.iterator]: () => parts[Symbol.iterator](),
				containing: (at = 0) => parts.find((part) => at >= part.index && at < part.index + part.segment.length)
			};
		}
		resolvedOptions() {
			return { locale: this.locale ?? 'en-US', granularity: this.granularity };
		}
	}
	const timeZoneName = () => {
		const offset = -new Date().getTimezoneOffset();
		if (offset === 0) return 'UTC';
		const sign = offset > 0 ? '+' : '-';
		const minutes = Math.abs(offset);
		return `UTC${sign}${pad2(Math.floor(minutes / 60))}:${pad2(minutes % 60)}`;
	};
	// Only the zone names that really are UTC: the local zone's own `UTC+08:00` spelling
	// (what resolvedOptions answers, and callers hand back) must keep the local clock.
	const isUtcZone = (zone) => /^(utc|gmt|z|etc\/(utc|gmt|uct|zulu|universal)|universal|zulu)$/i.test(String(zone ?? ''));
	class DateTimeFormat {
		constructor(locale, options = {}) {
			this.locale = locale;
			this.options = { ...options };
		}
		resolvedOptions() {
			return { locale: this.locale ?? 'en-US', calendar: 'gregory', numberingSystem: 'latn', timeZone: timeZoneName(), ...this.options };
		}
		formatToParts(date) {
			const moment = date === undefined ? new Date() : date instanceof Date ? date : new Date(date);
			const options = this.options;
			const utc = isUtcZone(options.timeZone);
			const pick = (local, universal) => (utc ? moment[universal]() : moment[local]());
			const wantsTime = options.hour !== undefined || options.minute !== undefined || options.second !== undefined || options.timeStyle !== undefined;
			const wantsDate = options.year !== undefined || options.month !== undefined || options.day !== undefined || options.dateStyle !== undefined || !wantsTime;
			// `2-digit` pads (a year keeps its last two); `numeric` — the default — does not.
			const field = (style, value) => (style === '2-digit' ? pad2(value % 100) : String(value));
			const parts = [];
			const literal = (value) => parts.push({ type: 'literal', value });
			if (wantsDate) {
				parts.push({ type: 'month', value: field(options.month, pick('getMonth', 'getUTCMonth') + 1) });
				literal('/');
				parts.push({ type: 'day', value: field(options.day, pick('getDate', 'getUTCDate')) });
				literal('/');
				parts.push({ type: 'year', value: field(options.year, pick('getFullYear', 'getUTCFullYear')) });
			}
			if (wantsTime) {
				if (wantsDate) literal(', ');
				const hours = pick('getHours', 'getUTCHours');
				const twelve = options.hour12 === true || (options.hour12 === undefined && options.hourCycle !== 'h23' && options.hourCycle !== 'h24');
				parts.push({ type: 'hour', value: field(options.hour, twelve ? hours % 12 || 12 : hours) });
				literal(':');
				parts.push({ type: 'minute', value: pad2(pick('getMinutes', 'getUTCMinutes')) });
				if (options.second !== undefined || options.timeStyle !== undefined) {
					literal(':');
					parts.push({ type: 'second', value: pad2(pick('getSeconds', 'getUTCSeconds')) });
				}
				if (twelve) {
					literal(' ');
					parts.push({ type: 'dayPeriod', value: hours < 12 ? 'AM' : 'PM' });
				}
			}
			return parts;
		}
		format(date) {
			return this.formatToParts(date)
				.map((part) => part.value)
				.join('');
		}
	}
	class NumberFormat {
		constructor(locale, options = {}) {
			this.locale = locale;
			this.options = { ...options };
		}
		resolvedOptions() {
			return { locale: this.locale ?? 'en-US', numberingSystem: 'latn', style: 'decimal', ...this.options };
		}
		format(value) {
			const number = Number(value);
			if (!Number.isFinite(number)) return String(number);
			const { minimumFractionDigits: min = 0, useGrouping = true } = this.options;
			const max = this.options.maximumFractionDigits ?? Math.max(min, 3);
			let text = number.toFixed(Math.min(20, Math.max(min, max)));
			// Trailing zeros past the minimum go, as Intl drops them.
			if (max > min && text.includes('.')) text = text.replace(new RegExp(`0{1,${max - min}}$`), '').replace(/\.$/, '');
			if (useGrouping === false) return text;
			const [whole, fraction] = text.split('.');
			const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
			return fraction === undefined ? grouped : `${grouped}.${fraction}`;
		}
		formatToParts(value) {
			return [{ type: 'integer', value: this.format(value) }];
		}
	}
	class Collator {
		constructor(locale, options = {}) {
			this.locale = locale;
			this.options = { ...options };
			// A bound function, as Intl's own: `array.sort(collator.compare)` works.
			this.compare = (left, right) => {
				let a = String(left);
				let b = String(right);
				if (this.options.sensitivity === 'base' || this.options.sensitivity === 'accent') {
					a = a.toLowerCase();
					b = b.toLowerCase();
				}
				if (this.options.numeric) {
					const chunk = /(\d+|\D+)/g;
					const as = a.match(chunk) ?? [];
					const bs = b.match(chunk) ?? [];
					for (let i = 0; i < Math.min(as.length, bs.length); i++) {
						const numeric = /^\d/.test(as[i]) && /^\d/.test(bs[i]);
						const order = numeric ? Number(as[i]) - Number(bs[i]) : as[i] < bs[i] ? -1 : as[i] > bs[i] ? 1 : 0;
						if (order !== 0) return Math.sign(order);
					}
					return Math.sign(as.length - bs.length);
				}
				return a < b ? -1 : a > b ? 1 : 0;
			};
		}
		resolvedOptions() {
			return { locale: this.locale ?? 'en-US', usage: 'sort', sensitivity: 'variant', ...this.options };
		}
	}
	class PluralRules {
		constructor(locale, options = {}) {
			this.locale = locale;
			this.options = { ...options };
		}
		select(value) {
			const number = Math.abs(Number(value));
			if (this.options.type === 'ordinal') {
				const tens = number % 100;
				if (tens < 11 || tens > 13) {
					if (number % 10 === 1) return 'one';
					if (number % 10 === 2) return 'two';
					if (number % 10 === 3) return 'few';
				}
				return 'other';
			}
			return number === 1 ? 'one' : 'other';
		}
		resolvedOptions() {
			return { locale: this.locale ?? 'en-US', type: 'cardinal', ...this.options };
		}
	}
	const supportedLocalesOf = (locales) => (locales === undefined ? [] : [].concat(locales).map(String));
	// ECMA-402 §11/12/10: DateTimeFormat, NumberFormat, and Collator construct an instance
	// when invoked as plain functions without `new`; Segmenter and PluralRules require `new`.
	const callableCtor = (Cls) => {
		function Wrapper(locale, options) {
			return new Cls(locale, options);
		}
		Wrapper.prototype = Cls.prototype;
		Cls.prototype.constructor = Wrapper;
		Wrapper.supportedLocalesOf = supportedLocalesOf;
		return Wrapper;
	};
	const DateTimeFormatCtor = callableCtor(DateTimeFormat);
	const NumberFormatCtor = callableCtor(NumberFormat);
	const CollatorCtor = callableCtor(Collator);
	for (const ctor of [Segmenter, PluralRules]) ctor.supportedLocalesOf = supportedLocalesOf;
	globalThis.Intl = {
		Segmenter,
		DateTimeFormat: DateTimeFormatCtor,
		NumberFormat: NumberFormatCtor,
		Collator: CollatorCtor,
		PluralRules,
		getCanonicalLocales: supportedLocalesOf
	};
})();

/* ---------- util: format, inspect, promisify, inherits ---------- */
(() => {
	const formatValue = (value) => {
		if (typeof value === 'string') return value;
		if (value instanceof Error) return value.stack || String(value);
		try {
			return JSON.stringify(value, null, 2) ?? String(value);
		} catch {
			return String(value);
		}
	};
	const format = (f, ...args) => {
		if (typeof f !== 'string') return [f, ...args].map(formatValue).join(' ');
		let out = '';
		let argIndex = 0;
		for (let i = 0; i < f.length; i += 1) {
			const ch = f[i];
			if (ch !== '%' || i + 1 >= f.length || argIndex >= args.length) {
				out += ch;
				continue;
			}
			const spec = f[i + 1];
			const value = args[argIndex];
			let consumed = true;
			switch (spec) {
				case 's': out += String(value); break;
				case 'd': case 'i': out += String(Math.trunc(Number(value))); break;
				case 'f': out += String(Number(value)); break;
				case 'j': case 'o': case 'O': out += formatValue(value); break;
				case '%': out += '%'; consumed = false; break;
				default: out += ch + spec; consumed = false;
			}
			if (consumed) argIndex += 1;
			i += 1;
		}
		for (; argIndex < args.length; argIndex += 1) out += (out.endsWith(' ') ? '' : ' ') + formatValue(args[argIndex]);
		return out;
	};
	Object.assign(globalThis.util = {}, {
		format,
		inspect: (value) => formatValue(value),
		promisify(fn) {
			// A function's own promisified form wins (`exec` resolving `{ stdout, stderr }`).
			const own = fn?.[Symbol.for('nodejs.util.promisify.custom')];
			if (typeof own === 'function') return own;
			const promisified = (...args) =>
				new Promise((resolve, reject) => {
					fn(...args, (error, result) => (error ? reject(error) : resolve(result)));
				});
			promisified.original = fn;
			return promisified;
		},
		inherits(ctor, superCtor) {
			Object.setPrototypeOf(ctor.prototype, superCtor.prototype);
		},
		deprecate(fn, message) {
			return fn;
		},
		callbackify(fn) {
			return (...args) => {
				const cb = args.pop();
				fn(...args).then(
					(result) => cb(null, result),
					(error) => cb(error)
				);
			};
		}
	});
})();

/* ---------- EventEmitter + process ---------- */
(() => {
	/* A plain constructor function, not a class: pre-class libraries subclass it the
	 * Node way — `EventEmitter.call(this)` + `util.inherits(Child, EventEmitter)` — and a
	 * class constructor throws when called without `new`. The listener table is created on
	 * first use too, so a subclass that never calls the constructor still works. */
	function EventEmitter() {
		if (this && typeof this === 'object') this._events = new Map();
	}
	const table = (emitter) => {
		if (!(emitter._events instanceof Map)) emitter._events = new Map();
		return emitter._events;
	};
	Object.assign(EventEmitter.prototype, {
		on(event, fn) {
			this._add(event, fn, false, false);
			return this;
		},
		addListener(event, fn) {
			return this.on(event, fn);
		},
		once(event, fn) {
			this._add(event, fn, true, false);
			return this;
		},
		prependListener(event, fn) {
			this._add(event, fn, false, true);
			return this;
		},
		prependOnceListener(event, fn) {
			this._add(event, fn, true, true);
			return this;
		},
		off(event, fn) {
			return this.removeListener(event, fn);
		},
		removeListener(event, fn) {
			const events = table(this);
			const list = events.get(event);
			if (!list) return this;
			const at = list.findIndex(([wrapped, original]) => wrapped === fn || original === fn);
			if (at >= 0) list.splice(at, 1);
			if (list.length === 0) events.delete(event);
			return this;
		},
		removeAllListeners(event) {
			if (event === undefined) table(this).clear();
			else table(this).delete(event);
			return this;
		},
		emit(event, ...args) {
			const list = table(this).get(event);
			if (!list || list.length === 0) {
				if (event === 'error') throw args[0] instanceof Error ? args[0] : new Error(`Unhandled error. (${String(args[0])})`);
				return false;
			}
			/* GGS-patch (2026-12-07): snapshot the wrapped callables once - the old walk
			 * spread the list into pairs and destructured per element, two allocations
			 * and an iterator per emit, and hot emitters (kimi's response pump) paid it
			 * on every tick. A `once` wrapper still removes its entry mid-emit; the
			 * snapshot keeps that walk stable exactly like node's copied handler array. */
			const snapshot = new Array(list.length);
			for (let i = 0; i < list.length; i++) snapshot[i] = list[i][0];
			for (let i = 0; i < snapshot.length; i++) snapshot[i].apply(this, args);
			return true;
		},
		listenerCount(event) {
			return table(this).get(event)?.length ?? 0;
		},
		listeners(event) {
			return (table(this).get(event) ?? []).map(([, original]) => original);
		},
		rawListeners(event) {
			return (table(this).get(event) ?? []).map(([wrapped]) => wrapped);
		},
		eventNames() {
			return [...table(this).keys()];
		},
		setMaxListeners() {
			return this;
		},
		getMaxListeners() {
			return EventEmitter.defaultMaxListeners;
		},
		_add(event, fn, once, prepend) {
			if (typeof fn !== 'function') throw new TypeError('listener must be a function');
			const events = table(this);
			// Node announces every addition before it lands.
			if (events.has('newListener') && event !== 'newListener') this.emit('newListener', event, fn);
			const emitter = this;
			const wrapped = once
				? function (...args) {
					emitter.removeListener(event, wrapped);
					return fn.apply(this, args);
				}
				: fn;
			const list = events.get(event) ?? [];
			if (prepend) list.unshift([wrapped, fn]);
			else list.push([wrapped, fn]);
			events.set(event, list);
		}
	});
	EventEmitter.EventEmitter = EventEmitter;
	EventEmitter.defaultMaxListeners = 10;
	EventEmitter.errorMonitor = Symbol('events.errorMonitor');
	EventEmitter.captureRejections = false;
	EventEmitter.setMaxListeners = () => {};
	EventEmitter.listenerCount = (emitter, event) => emitter.listenerCount(event);
	/* `events.once(emitter, name)`: the promise of the next emission's arguments. */
	EventEmitter.once = (emitter, event) =>
		new Promise((resolve, reject) => {
			const onEvent = (...args) => {
				if (event !== 'error') emitter.removeListener('error', onError);
				resolve(args);
			};
			const onError = (error) => {
				emitter.removeListener(event, onEvent);
				reject(error);
			};
			emitter.once(event, onEvent);
			if (event !== 'error') emitter.once('error', onError);
		});
	globalThis.EventEmitter = EventEmitter;

	const meta = __ggsProcessMeta();
	const process = new EventEmitter();
	Object.assign(process, {
		argv: meta.argv,
		env: meta.env,
		pid: meta.pid,
		platform: meta.platform,
		arch: meta.arch,
		version: meta.version,
		versions: {
			node: String(meta.version).replace(/^v/, ''),
			v8: '12.4.254.21-node.21',
			uv: '1.49.1',
			zlib: '1.3.0.1-motley',
			brotli: '1.1.0',
			ares: '1.34.2',
			modules: '127',
			nghttp2: '1.63.0',
			napi: '9',
			llhttp: '9.2.1',
			openssl: '3.0.15',
			unicode: '15.1',
			icu: '74.2',
			electron: '34.3.2',
			chrome: '132.0.6834.210'
		},
		execPath: meta.execPath,
		cwd: __ggsProcessCwd,
		exit(code) {
			throw new __GgsExitError(code ?? 0);
		},
		nextTick(fn, ...args) {
			if (typeof fn !== 'function') throw new TypeError('nextTick needs a function');
			Promise.resolve().then(() => fn(...args));
		},
		umask: () => 0o022,
		chdir: (dir) => {
			if (typeof dir !== 'string' || dir.length === 0) throw new TypeError('process.chdir: directory must be a non-empty string');
			try {
				__ggsProcessChdir(dir);
			} catch (err) {
				const match = /^(E[A-Z]+): /.exec(String(err?.message ?? err));
				if (match && err && typeof err === 'object') err.code = match[1];
				throw err;
			}
		},
		hrtime: {
			bigint: () => BigInt(Math.round(__ggsProcessNow() * 1e6))
		},
		/* Node's process.kill: signal 0 probes liveness (true when the pid exists, an
		 * ESRCH-coded error when it does not), a named signal terminates. The engines
		 * this runtime hosts re-verify their lock files' holders through it (kimi-code's
		 * minidb `db.lock`) — without it every liveness answer read as "alive", every
		 * shard write failed, and the session index never persisted (2026-12-05). */
		kill(pid, signal = 'SIGTERM') {
			const [ok, code] = __ggsProcessKill(pid, String(signal));
			if (!ok) {
				const message = code === 'ESRCH' ? 'kill ESRCH: No such process'
					: code === 'EPERM' ? 'kill EPERM: Operation not permitted'
					: `kill ${code}: Unknown error`;
				const error = new Error(message);
				error.code = code;
				error.errno = code === 'ESRCH' ? -3 : code === 'EPERM' ? -1 : 0;
				error.syscall = 'kill';
				throw error;
			}
			return true;
		},
		stdout: { write: (chunk) => { console.log(String(chunk)); return true; }, isTTY: false },
		stderr: { write: (chunk) => { console.error(String(chunk)); return true; }, isTTY: false },
		browser: false
	});
	globalThis.process = process;
	globalThis.__GgsExitError = class extends Error {
		constructor(code) {
			super(`process.exit(${code})`);
			this.code = code;
			this.__ggsExit = true;
		}
	};
})();

/* ---------- timers ---------- */
(() => {
	/* Node returns a Timeout/Immediate handle, not the browser's numeric id. The extension
	 * host owns the process lifetime, so ref/unref changes only the handle's observable
	 * state; clear still reaches the native id, and numeric coercion keeps legacy callers. */
	class GgsTimer {
		constructor(id) {
			this.id = id;
			this.referenced = true;
		}
		ref() {
			this.referenced = true;
			return this;
		}
		unref() {
			this.referenced = false;
			return this;
		}
		hasRef() {
			return this.referenced;
		}
		close() {
			__ggsClearTimeout(this.id);
			return this;
		}
		valueOf() {
			return this.id;
		}
		[Symbol.toPrimitive]() {
			return this.id;
		}
	}
	const timerId = (value) => value instanceof GgsTimer ? value.id : Number(value);
	globalThis.setTimeout = (fn, ms, ...args) => new GgsTimer(__ggsSetTimeout(fn, Number(ms) || 0, false, args));
	globalThis.setInterval = (fn, ms, ...args) => new GgsTimer(__ggsSetTimeout(fn, Number(ms) || 1, true, args));
	globalThis.clearTimeout = (id) => { if (id !== undefined && id !== null) __ggsClearTimeout(timerId(id)); };
	globalThis.clearInterval = globalThis.clearTimeout;
	globalThis.setImmediate = (fn, ...args) => new GgsTimer(__ggsSetTimeout(fn, 0, false, args));
	globalThis.clearImmediate = globalThis.clearTimeout;
	globalThis.queueMicrotask = (fn) => Promise.resolve().then(fn);
})();

/* ---------- crypto: createHash over the Rust digest (md5 / sha1 / sha256) ---------- */
(() => {
	const partsToBytes = (parts) => {
		let length = 0;
		for (const part of parts) length += part.length;
		const out = new Uint8Array(length);
		let at = 0;
		for (const part of parts) {
			out.set(part, at);
			at += part.length;
		}
		return out;
	};
	const asBytes = (data) => {
		if (typeof data === 'string') return new Uint8Array(__ggsUtf8Encode(data));
		if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
		return new Uint8Array(0);
	};
	const HEX = '0123456789abcdef';
	const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
	globalThis.crypto = {
		createHash(algorithm) {
			const parts = [];
			const hash = new globalThis.EventEmitter();
			hash.writable = true;
			hash.writableEnded = false;
			hash.writableFinished = false;
			hash.destroyed = false;
			hash.update = function (data, inputEncoding) {
				if (typeof data === 'string' && inputEncoding && inputEncoding !== 'utf8' && inputEncoding !== 'utf-8') {
					parts.push(new Uint8Array(globalThis.__ggsBufferClass.from(data, inputEncoding)));
				} else {
					parts.push(asBytes(data));
				}
				return this;
			};
			hash.write = function (chunk, encoding, callback) {
				const cb = typeof encoding === 'function' ? encoding : callback;
				const enc = typeof encoding === 'string' ? encoding : undefined;
				this.update(chunk, enc);
				if (typeof cb === 'function') Promise.resolve().then(() => cb(null));
				return true;
			};
			hash.end = function (chunk, encoding, callback) {
				const cb = typeof chunk === 'function' ? chunk : typeof encoding === 'function' ? encoding : callback;
				if (chunk !== undefined && chunk !== null && typeof chunk !== 'function') {
					this.update(chunk, typeof encoding === 'string' ? encoding : undefined);
				}
				this.writableEnded = true;
				this.writableFinished = true;
				Promise.resolve().then(() => {
					this.emit('finish');
					this.emit('close');
					if (typeof cb === 'function') cb(null);
				});
				return this;
			};
			hash.destroy = function (error) {
				if (this.destroyed) return this;
				this.destroyed = true;
				Promise.resolve().then(() => {
					if (error) this.emit('error', error);
					this.emit('close');
				});
				return this;
			};
			hash.digest = function (encoding) {
				const hex = __ggsDigestHex(String(algorithm), partsToBytes(parts));
				if (encoding === 'hex') return hex;
				const bytes = new Uint8Array(__ggsHexDecode(hex));
				if (encoding === 'base64') return __ggsBase64Encode(bytes, false);
				if (encoding === 'base64url') return __ggsBase64Encode(bytes, true);
				if (encoding === 'binary' || encoding === 'latin1') return __ggsLatin1Decode(bytes);
				const digest = new globalThis.__ggsBufferClass(bytes);
				return encoding === undefined || encoding === 'buffer' ? digest : digest.toString(encoding);
			};
			return hash;
		},
		// The random surfaces, over the OS generator (`__ggsRandomBytes`): Node's
		// randomBytes (sync, or with a callback), randomUUID (RFC 4122 v4) and the Web
		// Crypto getRandomValues — uuid-class libraries call them at module load.
		randomBytes(size, callback) {
			const bytes = new globalThis.__ggsBufferClass(new Uint8Array(__ggsRandomBytes(Number(size) || 0)));
			if (typeof callback === 'function') {
				Promise.resolve().then(() => callback(null, bytes));
				return undefined;
			}
			return bytes;
		},
		randomFillSync(target) {
			const view = new Uint8Array(target.buffer, target.byteOffset, target.byteLength);
			view.set(new Uint8Array(__ggsRandomBytes(view.length)));
			return target;
		},
		randomInt(min, max) {
			if (max === undefined) {
				max = min;
				min = 0;
			}
			const word = new Uint32Array(new Uint8Array(__ggsRandomBytes(4)).buffer)[0];
			return min + (word % Math.max(1, max - min));
		},
		randomUUID() {
			const b = new Uint8Array(__ggsRandomBytes(16));
			b[6] = (b[6] & 0x0f) | 0x40;
			b[8] = (b[8] & 0x3f) | 0x80;
			let hex = '';
			for (const byte of b) hex += HEX[byte >> 4] + HEX[byte & 15];
			return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
		},
		getRandomValues(target) {
			if (!ArrayBuffer.isView(target)) throw new TypeError('crypto.getRandomValues needs a typed array');
			if (target.byteLength > 65536) throw new RangeError('crypto.getRandomValues: at most 65536 bytes per call');
			return this.randomFillSync(target);
		}
	};
	globalThis.crypto.webcrypto = { getRandomValues: (target) => globalThis.crypto.getRandomValues(target) };
	// getHashes — the digests createHash actually answers (the SRI layer of every fetch-era
	// SDK filters its algorithm set through this, so the honest short list beats a wide
	// one whose tail would throw).
	globalThis.crypto.getHashes = () => ['md5', 'sha1', 'sha224', 'sha256', 'sha384', 'sha512'];

	// GGS-patch: createHmac and hkdfSync over the Rust natives (ggs-codec's HMAC-SHA256),
	// in Node's shapes — the only digest both serves is sha256, which is what the pairing
	// and frame-key derivations of Claude Remote ask for; other algorithms throw honestly.
	globalThis.crypto.createHmac = (algorithm, key) => {
		const algo = String(algorithm).toLowerCase().replace(/-/g, '');
		if (algo !== 'sha1' && algo !== 'sha256' && algo !== 'sha512') {
			throw new Error('Unknown HMAC digest ' + algorithm);
		}
		const keyBytes = asBytes(key);
		const parts = [];
		return {
			update(data, inputEncoding) {
				if (typeof data === 'string' && inputEncoding && inputEncoding !== 'utf8' && inputEncoding !== 'utf-8') {
					parts.push(new Uint8Array(globalThis.__ggsBufferClass.from(data, inputEncoding)));
				} else {
					parts.push(asBytes(data));
				}
				return this;
			},
			digest(encoding) {
				const bytes = new Uint8Array(__ggsHmacBytes(algo, keyBytes, partsToBytes(parts)));
				if (encoding === 'hex') return __ggsHexEncode(bytes);
				if (encoding === 'base64') return __ggsBase64Encode(bytes, false);
				if (encoding === 'base64url') return __ggsBase64Encode(bytes, true);
				if (encoding === 'latin1' || encoding === 'binary') return __ggsLatin1Decode(bytes);
				const buf = new globalThis.__ggsBufferClass(bytes);
				if (encoding === undefined || encoding === 'buffer') return buf;
				return buf.toString(encoding);
			}
		};
	};
	globalThis.crypto.hkdfSync = (digest, ikm, salt, info, length) => {
		if (String(digest).toLowerCase().replace(/-/g, '') !== 'sha256') {
			throw new Error('Invalid digest');
		}
		return __ggsHkdfSha256(asBytes(ikm), asBytes(salt), asBytes(info), Number(length) || 0);
	};

	// GGS-patch: pbkdf2 + createCipheriv/createDecipheriv('aes-*-gcm') over the Rust
	// natives (aes-gcm for the cipher, ggs-codec's PBKDF2 for the KDF), in Node's own
	// shapes: bytes cross as typed
	// arrays (no base64 hop — a few hundred KB through the old string codec never
	// finished), `update` answers its output as it goes (GCM is a counter-mode stream:
	// code that keeps only `update`'s result works, Node's GCM `final` answers nothing),
	// input/output encodings are honoured, and AAD/keys are read at their own byte
	// offsets (a small `Buffer.from(string)` is a view into a shared pool). Other
	// algorithms throw honestly.
	{
		// A view of the caller's bytes (a string in the given encoding), and an owned
		// copy for what the cipher keeps past the call.
		const viewOf = (data, encoding) => {
			if (typeof data === 'string') return Buffer.from(data, encoding || 'utf8');
			if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
			if (data instanceof ArrayBuffer) return new Uint8Array(data);
			throw new TypeError('The "data" argument must be of type string or an instance of Buffer, TypedArray, or DataView.');
		};
		const copyOf = (data, encoding) => Uint8Array.from(viewOf(data, encoding));
		const rendered = (bytes, encoding) => (encoding && encoding !== 'buffer' ? bytes.toString(encoding) : bytes);
		const pbkdf2Sync = (password, salt, iterations, keylen, digest) => {
			if (typeof digest !== 'string') throw new TypeError('The "digest" argument must be of type string');
			return Buffer.from(globalThis.__ggsPbkdf2(viewOf(password), viewOf(salt), iterations, keylen, digest));
		};
		const pbkdf2 = (password, salt, iterations, keylen, digest, callback) => {
			if (typeof callback !== 'function') throw new TypeError('The "callback" argument must be of type function');
			let key = null;
			let failure = null;
			try { key = pbkdf2Sync(password, salt, iterations, keylen, digest); } catch (error) { failure = error; }
			setTimeout(() => callback(failure, key), 0);
		};
		const parseCipher = (algo) => {
			const match = /^aes-(128|192|256)-(gcm|cbc|ctr)$/i.exec(String(algo));
			return match ? { bits: Number(match[1]), mode: match[2].toLowerCase() } : null;
		};
		const AUTH_FAILED = 'Unsupported state or unable to authenticate data';
		const Cipher = class {
			constructor(bits, mode, key, iv, decrypt) {
				this._key = copyOf(key);
				if (this._key.length * 8 !== bits) throw new RangeError('Invalid key length');
				this._iv = copyOf(iv);
				const expectedIv = mode === 'gcm' ? 12 : 16;
				if (this._iv.length !== expectedIv) {
					throw new Error(`aes-${mode}: requires a ${expectedIv}-byte IV`);
				}
				this._mode = mode;
				this._decrypt = decrypt;
				this._autoPadding = true;
				this._offset = 0;
				this._kept = [];
				this._aad = new Uint8Array(0);
				this._tag = null;
				this._done = false;
			}
			setAAD(aad) {
				if (this._mode !== 'gcm' || this._done || this._offset > 0) throw new Error(AUTH_FAILED);
				this._aad = copyOf(aad);
				return this;
			}
			setAutoPadding(autoPadding = true) {
				this._autoPadding = Boolean(autoPadding);
				return this;
			}
			setAuthTag(tag) {
				if (this._mode !== 'gcm' || !this._decrypt || this._done) throw new Error('Invalid state for operation setAuthTag');
				this._tag = copyOf(tag);
				return this;
			}
			getAuthTag() {
				if (this._mode !== 'gcm' || this._decrypt || !this._done) throw new Error('Invalid state for operation getAuthTag');
				return Buffer.from(this._tag);
			}
			update(data, inputEncoding, outputEncoding) {
				if (this._done) throw new Error(AUTH_FAILED);
				const input = copyOf(data, inputEncoding);
				if (this._mode === 'gcm') {
					const output = Buffer.from(globalThis.__ggsAesGcmCtr(this._key, this._iv, this._offset, input));
					this._offset += input.length;
					this._kept.push(input);
					return rendered(output, outputEncoding);
				}
				if (this._mode === 'ctr') {
					const output = Buffer.from(globalThis.__ggsAesCtr(this._key, this._iv, this._offset, input));
					this._offset += input.length;
					return rendered(output, outputEncoding);
				}
				this._kept.push(input);
				return rendered(Buffer.alloc(0), outputEncoding);
			}
			final(outputEncoding) {
				if (this._done) throw new Error(AUTH_FAILED);
				this._done = true;
				if (this._mode === 'ctr') {
					return rendered(Buffer.alloc(0), outputEncoding);
				}
				const kept = Buffer.concat(this._kept);
				this._kept = [];
				if (this._mode === 'cbc') {
					const out = Buffer.from(globalThis.__ggsAesCbc(this._key, this._iv, kept, this._decrypt, this._autoPadding));
					return rendered(out, outputEncoding);
				}
				if (this._decrypt) {
					if (!this._tag) throw new Error(AUTH_FAILED);
					globalThis.__ggsAesGcmOpen(this._key, this._iv, kept, this._tag, this._aad);
				} else {
					const sealed = new Uint8Array(globalThis.__ggsAesGcmSeal(this._key, this._iv, kept, this._aad));
					this._tag = sealed.slice(sealed.length - 16);
				}
				return rendered(Buffer.alloc(0), outputEncoding);
			}
		};
		globalThis.crypto.createCipheriv = (algo, key, iv) => {
			const spec = parseCipher(algo);
			if (!spec) throw new Error(`createCipheriv: unsupported cipher '${algo}' (supported: aes-128/192/256-gcm/cbc/ctr)`);
			return new Cipher(spec.bits, spec.mode, key, iv, false);
		};
		globalThis.crypto.createDecipheriv = (algo, key, iv) => {
			const spec = parseCipher(algo);
			if (!spec) throw new Error(`createDecipheriv: unsupported cipher '${algo}' (supported: aes-128/192/256-gcm/cbc/ctr)`);
			return new Cipher(spec.bits, spec.mode, key, iv, true);
		};
		globalThis.crypto.getCiphers = () => [
			'aes-128-gcm', 'aes-192-gcm', 'aes-256-gcm',
			'aes-128-cbc', 'aes-192-cbc', 'aes-256-cbc',
			'aes-128-ctr', 'aes-192-ctr', 'aes-256-ctr'
		];
		globalThis.crypto.pbkdf2Sync = pbkdf2Sync;
		globalThis.crypto.pbkdf2 = pbkdf2;
	}
})();

/* ---------- url: the URL class and the classic resolve, parsing-only ---------- */
(() => {
	class URLSearchParams {
		constructor(init, onChange) {
			this._pairs = [];
			this._onChange = typeof onChange === 'function' ? onChange : null;
			if (init === undefined || init === null) return;
			if (init instanceof URLSearchParams) {
				for (const [k, v] of init._pairs) this._pairs.push([k, v]);
			} else if (typeof init === 'object') {
				if (typeof init[Symbol.iterator] === 'function') {
					for (const entry of init) {
						const pair = Array.from(entry);
						if (pair.length !== 2) throw new TypeError('URLSearchParams: each sequence entry must have 2 elements');
						this._pairs.push([String(pair[0]), String(pair[1])]);
					}
				} else {
					for (const [k, v] of Object.entries(init)) this._pairs.push([String(k), String(v)]);
				}
			} else {
				const text = String(init);
				if (text.length === 0) return;
				const raw = text.startsWith('?') ? text.slice(1) : text;
				const decode = (part) => {
					const spaced = part.replace(/\+/g, ' ');
					try {
						return decodeURIComponent(spaced);
					} catch {
						return spaced.replace(/%([0-9a-fA-F]{2})/g, (_, hex) => String.fromCharCode(parseInt(hex, 16)));
					}
				};
				for (const pair of raw.split('&')) {
					if (!pair) continue;
					const at = pair.indexOf('=');
					const key = at === -1 ? pair : pair.slice(0, at);
					const value = at === -1 ? '' : pair.slice(at + 1);
					this._pairs.push([decode(key), decode(value)]);
				}
			}
		}
		append(key, value) {
			this._pairs.push([String(key), String(value)]);
			if (this._onChange) this._onChange();
		}
		set(key, value) {
			const k = String(key);
			const v = String(value);
			let replaced = false;
			const next = [];
			for (const pair of this._pairs) {
				if (pair[0] === k) {
					if (!replaced) {
						next.push([k, v]);
						replaced = true;
					}
				} else {
					next.push(pair);
				}
			}
			if (!replaced) next.push([k, v]);
			this._pairs = next;
			if (this._onChange) this._onChange();
		}
		delete(key, value) {
			const k = String(key);
			if (value === undefined) this._pairs = this._pairs.filter(([name]) => name !== k);
			else {
				const v = String(value);
				this._pairs = this._pairs.filter(([name, val]) => name !== k || val !== v);
			}
			if (this._onChange) this._onChange();
		}
		get(key) { const found = this._pairs.find(([k]) => k === String(key)); return found === undefined ? null : found[1]; }
		getAll(key) { return this._pairs.filter(([k]) => k === String(key)).map(([, value]) => value); }
		has(key, value) {
			const k = String(key);
			return value === undefined
				? this._pairs.some(([name]) => name === k)
				: this._pairs.some(([name, val]) => name === k && val === String(value));
		}
		sort() {
			this._pairs.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
			if (this._onChange) this._onChange();
		}
		get size() { return this._pairs.length; }
		entries() { return this._pairs[Symbol.iterator](); }
		keys() { return this._pairs.map(([key]) => key)[Symbol.iterator](); }
		values() { return this._pairs.map(([, value]) => value)[Symbol.iterator](); }
		[Symbol.iterator]() { return this.entries(); }
		forEach(visitor, thisArg) { this._pairs.forEach(([k, v]) => visitor.call(thisArg, v, k, this)); }
		toString() {
			const encode = (text) => encodeURIComponent(String(text))
				.replace(/[!'()~]/g, (ch) => '%' + ch.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0'))
				.replace(/%20/g, '+');
			return this._pairs.map(([k, v]) => encode(k) + '=' + encode(v)).join('&');
		}
	}
	class URL {
		constructor(input, base) {
			input = String(input);
			const nativeParts = __ggsUrlParse(input, base === undefined ? undefined : String(base));
			let rawSearch = '';
			let rawHash = '';
			if (nativeParts !== null) {
				this.protocol = nativeParts.protocol;
				this.host = nativeParts.host;
				Object.defineProperty(this, '__authority', { value: nativeParts.hasAuthority, enumerable: false });
				this.hostname = nativeParts.hostname;
				this.port = nativeParts.port;
				this.username = nativeParts.username;
				this.password = nativeParts.password;
				this.pathname = nativeParts.pathname;
				rawSearch = nativeParts.search;
				rawHash = nativeParts.hash;
			} else {
				if (base !== undefined && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(input)) {
					input = URL._resolve(String(base), input);
				}
				const match = /^([a-zA-Z][a-zA-Z0-9+.-]*:)?(\/\/([^/?#]*))?([^?#]*)(\?([^#]*))?(#(.*))?/.exec(input) || [];
				this.protocol = match[1] ?? '';
				this.host = match[3] ?? '';
				Object.defineProperty(this, '__authority', { value: match[2] !== undefined || this.protocol === 'file:', enumerable: false });
				const authority = this.host;
				const at = authority.lastIndexOf('@');
				const hostPart = at === -1 ? authority : authority.slice(at + 1);
				const colon = hostPart.lastIndexOf(':');
				this.hostname = colon === -1 ? hostPart : hostPart.slice(0, colon);
				this.port = colon === -1 ? '' : hostPart.slice(colon + 1);
				this.username = at === -1 ? '' : authority.slice(0, at).split(':')[0] ?? '';
				this.password = at === -1 ? '' : (authority.slice(0, at).split(':')[1] ?? '');
				this.pathname = match[4] ?? '';
				rawSearch = match[6] !== undefined ? '?' + match[6] : '';
				rawHash = match[8] !== undefined ? '#' + match[8] : '';
			}
			let searchValue = '';
			const syncSearchFromParams = () => {
				const serialized = this.searchParams.toString();
				searchValue = serialized ? '?' + serialized : '';
			};
			Object.defineProperty(this, 'search', {
				enumerable: true,
				configurable: true,
				get: () => searchValue,
				set: (value) => {
					const text = String(value ?? '');
					const stripped = text.startsWith('?') ? text.slice(1) : text;
					searchValue = stripped ? '?' + stripped : '';
					this.searchParams = new URLSearchParams(stripped, syncSearchFromParams);
				}
			});
			this.search = rawSearch;
			let hashValue = '';
			Object.defineProperty(this, 'hash', {
				enumerable: true,
				configurable: true,
				get: () => hashValue,
				set: (value) => {
					const text = String(value);
					hashValue = text === '' || text === '#' ? '' : text.startsWith('#') ? text : '#' + text;
				}
			});
			this.hash = rawHash;
		}
		get origin() {
			return this.protocol + '//' + this.host;
		}
		get href() {
			return this.toString();
		}
		toString() {
			return this.protocol + (this.host || this.__authority ? '//' + this.host : '') + this.pathname + this.search + this.hash;
		}
		toJSON() {
			return this.toString();
		}
		static _resolve(base, relative) {
			const match = /^([a-zA-Z][a-zA-Z0-9+.-]*:)?(\/\/([^/?#]*))?([^?#]*)(\?[^#]*)?(#.*)?/.exec(base) || [];
			if (relative.startsWith('//')) return (match[1] ?? '') + relative;
			if (relative.startsWith('/')) return (match[1] ?? '') + (match[2] ?? '') + relative;
			const dir = (match[4] ?? '').replace(/[^/]*$/, '');
			return (match[1] ?? '') + (match[2] ?? '') + dir + relative;
		}
	}
	globalThis.url = {
		URL,
		URLSearchParams,
		resolve: (from, to) => URL._resolve(from, to),
		pathToFileURL(path) {
			return new URL('file:///' + String(path).replace(/\\/g, '/').replace(/^\/+/, ''));
		},
		fileURLToPath(urlValue) {
			const href = typeof urlValue === 'string' ? urlValue : String(urlValue);
			return decodeURIComponent(href.replace(/^file:\/\/\//, '').replace(/\//g, '\\'));
		}
	};
})();

/* ---------- http / https: the server surfaces inert, the sockets honest ----------
 * `createServer` must answer an object (the git extension builds its askpass server at
 * DataSource construction — a throw there would kill the activation); it never listens,
 * so nothing ever asks. The request surfaces throw at call time: the packages this
 * runtime hosts handle a synchronous throw of `https.get` exactly like a failed request
 * (their own comments say so), and an honest throw beats a silent hang. */
(() => {
	const inertServer = () => ({
		listen() { },
		on() { return this; },
		close() { },
		address() { return null; }
	});
	const unavailable = (name) => () => {
		throw new Error(`network sockets are not available in the ggs-node runtime (${name})`);
	};
	const module = (scheme) => ({
		createServer: (handler) => inertServer(),
		request: unavailable(`${scheme}.request`),
		get: unavailable(`${scheme}.get`),
		Agent: function Agent() { },
		globalAgent: {}
	});
	globalThis.http = module('http');
	globalThis.https = module('https');
})();

/* ---------- Buffer ---------- */
(() => {
	const HEX = '0123456789abcdef';
	const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
	class Buffer extends Uint8Array {
		static isBuffer(value) {
			return value instanceof Buffer;
		}
		static from(value, encodingOrOffset, length) {
			if (typeof value === 'string') return Buffer._fromString(value, encodingOrOffset ?? 'utf8');
			if (ArrayBuffer.isView(value)) {
				const bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
				const out = new Buffer(bytes.length);
				out.set(bytes);
				return out;
			}
			// Node's `Buffer.from(arrayBuffer[, byteOffset[, length]])` — the shape the natives
			// hand child-process output in; without it every pipe chunk threw and was lost.
			if (value instanceof ArrayBuffer) {
				const offset = Number(encodingOrOffset) || 0;
				const count = length === undefined ? value.byteLength - offset : Number(length);
				const out = new Buffer(count);
				out.set(new Uint8Array(value, offset, count));
				return out;
			}
			if (Array.isArray(value) || value instanceof Uint8Array) {
				const out = new Buffer(value.length);
				out.set(value);
				return out;
			}
			throw new TypeError('Buffer.from: unsupported source');
		}
		static alloc(size, fill = 0) {
			const out = new Buffer(Number(size) || 0);
			if (typeof fill === 'string') {
				const pattern = Buffer._fromString(fill, 'utf8');
				for (let i = 0; i < out.length; i += 1) out[i] = pattern[i % pattern.length];
			} else {
				out.fill(Number(fill) || 0);
			}
			return out;
		}
		static allocUnsafe(size) {
			return new Buffer(Number(size) || 0);
		}
		static concat(list, totalLength) {
			if (!list || list.length === 0) {
				const n = Number(totalLength);
				return new Buffer(Number.isFinite(n) && n > 0 ? Math.floor(n) : 0);
			}
			return new Buffer(new Uint8Array(__ggsBufferConcat(list, totalLength)));
		}
		static byteLength(value, encoding = 'utf8') {
			if (typeof value === 'string') return Buffer._fromString(value, encoding).length;
			if (value && value.byteLength !== undefined) return value.byteLength;
			return 0;
		}
		static _fromString(text, encoding) {
			switch (String(encoding).toLowerCase()) {
				case 'utf8': case 'utf-8': {
					// The Rust side owns multi-byte correctness (Boa strings are UTF-16).
					return new Buffer(new Uint8Array(__ggsUtf8Encode(text)));
				}
				case 'ascii': case 'latin1': case 'binary': {
					return new Buffer(new Uint8Array(__ggsLatin1Encode(text)));
				}
				case 'hex': {
					return new Buffer(new Uint8Array(__ggsHexDecode(text)));
				}
				case 'ucs2': case 'ucs-2': case 'utf16le': case 'utf-16le': {
					return new Buffer(new Uint8Array(__ggsUtf16LeEncode(text)));
				}
				case 'base64': case 'base64url': {
					// Both alphabets decode, as in Node (base64url's - and _ are + and /), natively:
					// the per-character JS loop was the slow half of every sealed message.
					return Buffer.from(__ggsBase64Decode(text));
				}
				default:
					throw new TypeError(`Unknown encoding: ${encoding}`);
			}
		}
		toString(encoding = 'utf8', start = 0, end = this.length) {
			const bytes = this.subarray(start, end);
			encoding = String(encoding ?? 'utf8').toLowerCase();
			switch (encoding) {
				case 'ucs2': case 'ucs-2': case 'utf16le': case 'utf-16le': {
					return __ggsUtf16LeDecode(bytes);
				}
				case 'utf8': case 'utf-8':
					// Lossy decode on the Rust side — exact Node `from_utf8_lossy` parity.
					return __ggsUtf8Decode(bytes);
				case 'ascii': case 'latin1': case 'binary': {
					return __ggsLatin1Decode(bytes);
				}
				case 'hex': {
					return __ggsHexEncode(bytes);
				}
				case 'base64': case 'base64url': {
					// Native: the per-character `out +=` loop was quadratic on the interpreter's flat
					// strings — a few hundred KB never finished. base64url is its own alphabet (RFC
					// 4648 §5, unpadded) — PKCE challenges, JWTs, sealed envelopes.
					return __ggsBase64Encode(bytes, encoding === 'base64url');
				}
				default:
					throw new TypeError(`Unknown encoding: ${encoding}`);
			}
		}
		toJSON() {
			return { type: 'Buffer', data: [...this] };
		}
		equals(other) {
			if (!ArrayBuffer.isView(other)) throw new TypeError('The "otherBuffer" argument must be an instance of Buffer or Uint8Array.');
			return __ggsBufferEquals(this, other);
		}
		/* Node's `buf.copy(target[, targetStart[, sourceStart[, sourceEnd]]])`: the bytes
		 * copied are the answer; streaming consumers (the extension machinery's chunk
		 * capture) call it on every `data` chunk. */
		copy(target, targetStart = 0, sourceStart = 0, sourceEnd = this.length) {
			if (!target || target.set === undefined) throw new TypeError('Buffer.copy: target must be a Buffer or Uint8Array');
			let at = Number(targetStart) || 0;
			let from = Number(sourceStart) || 0;
			let to = sourceEnd === undefined || sourceEnd === null ? this.length : Number(sourceEnd);
			if (from < 0) from = 0;
			if (to > this.length) to = this.length;
			if (at < 0 || at >= target.length || from >= to) return 0;
			const count = Math.min(to - from, target.length - at);
			if (count <= 0) return 0;
			target.set(this.subarray(from, from + count), at);
			return count;
		}
		/* Node's `slice` is a view (`subarray`), never the TypedArray copy. */
		slice(start, end) {
			return this.subarray(start, end);
		}
		/* `buf.write(string[, offset[, length]][, encoding])` → bytes written. */
		write(string, offset, length, encoding) {
			if (typeof offset === 'string') {
				encoding = offset;
				offset = 0;
				length = undefined;
			} else if (typeof length === 'string') {
				encoding = length;
				length = undefined;
			}
			const at = Number(offset) || 0;
			const bytes = Buffer._fromString(String(string), encoding ?? 'utf8');
			const count = Math.max(0, Math.min(bytes.length, this.length - at, length === undefined ? Infinity : Number(length)));
			this.set(bytes.subarray(0, count), at);
			return count;
		}
		fill(value, offset = 0, end = this.length, encoding) {
			if (typeof offset === 'string') {
				encoding = offset;
				offset = 0;
				end = this.length;
			}
			if (typeof value === 'string') {
				const pattern = value.length === 1 && (encoding === undefined || encoding === 'utf8') && value.charCodeAt(0) < 128 ? null : Buffer._fromString(value, encoding ?? 'utf8');
				if (pattern === null) return Uint8Array.prototype.fill.call(this, value.charCodeAt(0), offset, end);
				if (pattern.length === 0) return Uint8Array.prototype.fill.call(this, 0, offset, end);
				for (let at = offset; at < end; at += 1) this[at] = pattern[(at - offset) % pattern.length];
				return this;
			}
			if (ArrayBuffer.isView(value)) {
				const pattern = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
				for (let at = offset; at < end; at += 1) this[at] = pattern[(at - offset) % pattern.length];
				return this;
			}
			return Uint8Array.prototype.fill.call(this, Number(value) & 255, offset, end);
		}
		/* indexOf / lastIndexOf / includes take a byte, a string or a Buffer, like Node. */
		indexOf(value, byteOffset = 0, encoding) {
			if (typeof byteOffset === 'string') { encoding = byteOffset; byteOffset = 0; }
			const needle = typeof value === 'number'
				? new Uint8Array([value & 255])
				: typeof value === 'string'
					? Buffer._fromString(value, encoding ?? 'utf8')
					: new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
			return __ggsBufferIndexOf(this, needle, Number(byteOffset) || 0, false);
		}
		lastIndexOf(value, byteOffset = this.length - 1, encoding) {
			if (typeof byteOffset === 'string') { encoding = byteOffset; byteOffset = this.length - 1; }
			const needle = typeof value === 'number'
				? new Uint8Array([value & 255])
				: typeof value === 'string'
					? Buffer._fromString(value, encoding ?? 'utf8')
					: new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
			return __ggsBufferIndexOf(this, needle, Number(byteOffset), true);
		}
		includes(value, byteOffset, encoding) {
			return this.indexOf(value, byteOffset, encoding) !== -1;
		}
		compare(target, targetStart = 0, targetEnd = target.length, sourceStart = 0, sourceEnd = this.length) {
			const a = this.subarray(sourceStart, sourceEnd);
			const b = target.subarray(targetStart, targetEnd);
			return __ggsBufferCompare(a, b);
		}
		static compare(a, b) {
			return Buffer.prototype.compare.call(a, b);
		}
		static isEncoding(encoding) {
			return ['utf8', 'utf-8', 'hex', 'base64', 'base64url', 'ascii', 'latin1', 'binary', 'ucs2', 'ucs-2', 'utf16le', 'utf-16le'].includes(String(encoding).toLowerCase());
		}
		static allocUnsafeSlow(size) {
			return Buffer.alloc(size);
		}
		swap16() {
			this.set(new Uint8Array(__ggsBufferSwap(this, 2)));
			return this;
		}
		swap32() {
			this.set(new Uint8Array(__ggsBufferSwap(this, 4)));
			return this;
		}
		swap64() {
			this.set(new Uint8Array(__ggsBufferSwap(this, 8)));
			return this;
		}
		__view() {
			return new DataView(this.buffer, this.byteOffset, this.byteLength);
		}
		/* Variable-width integers (1–6 bytes), Node's readUIntBE / writeIntLE family. */
		readUIntBE(offset, byteLength) {
			let value = 0;
			for (let at = 0; at < byteLength; at += 1) value = value * 256 + this.__byte(offset + at);
			return value;
		}
		readUIntLE(offset, byteLength) {
			let value = 0;
			for (let at = byteLength - 1; at >= 0; at -= 1) value = value * 256 + this.__byte(offset + at);
			return value;
		}
		readIntBE(offset, byteLength) {
			const value = this.readUIntBE(offset, byteLength);
			const limit = 2 ** (8 * byteLength - 1);
			return value >= limit ? value - limit * 2 : value;
		}
		readIntLE(offset, byteLength) {
			const value = this.readUIntLE(offset, byteLength);
			const limit = 2 ** (8 * byteLength - 1);
			return value >= limit ? value - limit * 2 : value;
		}
		writeUIntBE(value, offset, byteLength) {
			let rest = Number(value);
			for (let at = byteLength - 1; at >= 0; at -= 1) {
				this.__put(offset + at, rest % 256);
				rest = Math.floor(rest / 256);
			}
			return offset + byteLength;
		}
		writeUIntLE(value, offset, byteLength) {
			let rest = Number(value);
			for (let at = 0; at < byteLength; at += 1) {
				this.__put(offset + at, rest % 256);
				rest = Math.floor(rest / 256);
			}
			return offset + byteLength;
		}
		writeIntBE(value, offset, byteLength) {
			return this.writeUIntBE(value < 0 ? value + 2 ** (8 * byteLength) : value, offset, byteLength);
		}
		writeIntLE(value, offset, byteLength) {
			return this.writeUIntLE(value < 0 ? value + 2 ** (8 * byteLength) : value, offset, byteLength);
		}
		__byte(at) {
			if (at < 0 || at >= this.length) throw Object.assign(new RangeError(`The value of "offset" is out of range. It must be >= 0 and <= ${this.length - 1}. Received ${at}`), { code: 'ERR_OUT_OF_RANGE' });
			return this[at];
		}
		__put(at, byte) {
			if (at < 0 || at >= this.length) throw Object.assign(new RangeError(`The value of "offset" is out of range. It must be >= 0 and <= ${this.length - 1}. Received ${at}`), { code: 'ERR_OUT_OF_RANGE' });
			this[at] = byte;
		}
	}
	/* The fixed-width reads and writes, generated over DataView: readUInt8 … readDoubleBE,
	 * the BigInt 64-bit pair, and the lower-case `readUint…` aliases Node also carries. */
	{
		const kinds = [
			['UInt8', 'Uint8', 1], ['Int8', 'Int8', 1],
			['UInt16', 'Uint16', 2], ['Int16', 'Int16', 2],
			['UInt32', 'Uint32', 4], ['Int32', 'Int32', 4],
			['Float', 'Float32', 4], ['Double', 'Float64', 8],
			['BigUInt64', 'BigUint64', 8], ['BigInt64', 'BigInt64', 8]
		];
		const range = (buffer, offset, width) => {
			if (buffer.length < width) {
				throw Object.assign(new RangeError('Attempt to access memory outside buffer bounds'), { code: 'ERR_BUFFER_OUT_OF_BOUNDS' });
			}
			if (!Number.isInteger(offset) || offset < 0 || offset + width > buffer.length) {
				throw Object.assign(new RangeError(`The value of "offset" is out of range. It must be >= 0 and <= ${buffer.length - width}. Received ${offset}`), { code: 'ERR_OUT_OF_RANGE' });
			}
		};
		for (const [name, view, width] of kinds) {
			const endians = width === 1 ? [['', false]] : [['BE', false], ['LE', true]];
			for (const [suffix, little] of endians) {
				const read = function (offset = 0) {
					range(this, offset, width);
					return this.__view()[`get${view}`](offset, little);
				};
				const write = function (value, offset = 0) {
					range(this, offset, width);
					this.__view()[`set${view}`](offset, view.startsWith('Big') ? BigInt(value) : Number(value), little);
					return offset + width;
				};
				Buffer.prototype[`read${name}${suffix}`] = read;
				Buffer.prototype[`write${name}${suffix}`] = write;
				if (name.startsWith('UInt') || name.startsWith('BigUInt')) {
					const alias = name.replace('UInt', 'Uint');
					Buffer.prototype[`read${alias}${suffix}`] = read;
					Buffer.prototype[`write${alias}${suffix}`] = write;
				}
			}
		}
		Buffer.prototype.readUintBE = Buffer.prototype.readUIntBE;
		Buffer.prototype.readUintLE = Buffer.prototype.readUIntLE;
		Buffer.prototype.writeUintBE = Buffer.prototype.writeUIntBE;
		Buffer.prototype.writeUintLE = Buffer.prototype.writeUIntLE;
	}
	globalThis.Buffer = Buffer;
	globalThis.__ggsBufferClass = Buffer;
})();

/* ---------- fs surface over the Rust module (binary results arrive as ArrayBuffers) ---------- */
(() => {
	const raw = globalThis.__ggsFs;
	const encodingOf = (options, fallback) => {
		if (options === undefined) return fallback;
		if (options === null) return 'buffer';
		if (typeof options === 'string') return options;
		if (typeof options === 'object') {
			if (options.encoding === null) return 'buffer';
			if (typeof options.encoding === 'string') return options.encoding;
		}
		return fallback;
	};
	const asBuffer = (arrayBuffer) => new globalThis.__ggsBufferClass(new Uint8Array(arrayBuffer));
	/* Node's error shape: the natives answer `CODE: path: <OS message>` (the code from the
	 * OS error kind); callers branch on `error.code`, ENOENT above all. */
	const withCode = (error) => {
		if (error && typeof error === 'object' && error.code === undefined) {
			const match = /^(E[A-Z]+): /.exec(String(error.message));
			error.code = match ? match[1] : 'EIO';
		}
		return error;
	};
	const coded = (work) => (...args) => {
		try {
			return work(...args);
		} catch (error) {
			throw withCode(error);
		}
	};
	/* Every truncate's `len` is Node's: an integer of at least 0, anything else
	 * ERR_OUT_OF_RANGE. Read as `Number(len) || 0` before, a NaN length emptied the file
	 * and `4.9` read as 4 where Node refuses both. */
	const truncateLength = (len) => {
		if (typeof len !== 'number' || !Number.isInteger(len) || len < 0) {
			const error = new RangeError(`The value of "len" is out of range. It must be an integer. Received ${String(len)}`);
			error.code = 'ERR_OUT_OF_RANGE';
			throw error;
		}
		return len;
	};
	/* A Stats object: the fields plus the predicate methods Node code calls. `{ bigint: true }`
	 * answers the numeric fields as BigInts, as Node does. `dev` / `ino` carry the file's
	 * real identity (Windows: the volume serial + NTFS file index; Unix: stat's own pair),
	 * so a path's lstat and its open handle's stat compare equal — the identity check
	 * claude-code's transcript probe makes — while two DIFFERENT files never do (the
	 * constant 0 both once answered made kimi-code's minidb treat every file as every
	 * other: its recovery anchors and WAL marks decide by `dev:ino`, and a wedged anchor
	 * stalled a chat mid-send). A filesystem that cannot answer the index falls back to 0
	 * exactly as before. */
	class GgsStats {
		constructor(raw, asBigInt) {
			const kind = raw.kind;
			this._kind = kind;
			this._mtimeMs = raw.mtimeMs;
			this._ctimeMs = raw.ctimeMs;
			this._birthtimeMs = raw.birthtimeMs;
			if (asBigInt) {
				this.dev = BigInt(Math.trunc(raw.dev ?? 0)); this.ino = BigInt(Math.trunc(raw.ino ?? 0));
				this.nlink = 1n; this.uid = 0n; this.gid = 0n;
				this.size = BigInt(Math.trunc(raw.size));
				this.mtimeMs = BigInt(Math.trunc(raw.mtimeMs));
				this.ctimeMs = BigInt(Math.trunc(raw.ctimeMs));
				this.birthtimeMs = BigInt(Math.trunc(raw.birthtimeMs));
				this.atimeMs = this.mtimeMs;
				this.mode = BigInt(kind === 'dir' ? 0o40755 : kind === 'symlink' ? 0o120777 : 0o100644);
			} else {
				this.dev = raw.dev ?? 0; this.ino = raw.ino ?? 0; this.nlink = 1; this.uid = 0; this.gid = 0;
				this.size = raw.size;
				this.mtimeMs = raw.mtimeMs;
				this.ctimeMs = raw.ctimeMs;
				this.birthtimeMs = raw.birthtimeMs;
				this.atimeMs = raw.mtimeMs;
				this.mode = kind === 'dir' ? 0o40755 : kind === 'symlink' ? 0o120777 : 0o100644;
			}
		}
		get mtime() { return new Date(this._mtimeMs); }
		get ctime() { return new Date(this._ctimeMs); }
		get birthtime() { return new Date(this._birthtimeMs); }
		get atime() { return new Date(this._mtimeMs); }
		isFile() { return this._kind === 'file'; }
		isDirectory() { return this._kind === 'dir'; }
		isSymbolicLink() { return this._kind === 'symlink'; }
		isBlockDevice() { return false; }
		isCharacterDevice() { return false; }
		isFIFO() { return false; }
		isSocket() { return false; }
	}
	class GgsDirent {
		constructor(name, kind) { this.name = name; this._kind = kind; }
		isFile() { return this._kind === 'file'; }
		isDirectory() { return this._kind === 'dir'; }
		isSymbolicLink() { return this._kind === 'symlink'; }
		isBlockDevice() { return false; }
		isCharacterDevice() { return false; }
		isFIFO() { return false; }
		isSocket() { return false; }
	}
	const toStats = (raw, options) => new GgsStats(raw, Boolean(options && options.bigint));
	/* Stats reads honour Node's `throwIfNoEntry: false`: a missing path answers undefined. */
	const statOf = (path, options, lstat) => {
		try {
			return toStats(raw.stat(path, lstat), options);
		} catch (error) {
			withCode(error);
			if (options && options.throwIfNoEntry === false && error.code === 'ENOENT') return undefined;
			throw error;
		}
	};
	const fs = {
		/* The open flags carry win32's values (Node's own there); O_NOFOLLOW / O_NONBLOCK are
		 * absent, as on win32, so a caller's `?? 0` leaves them out. */
		constants: {
			...raw.constants,
			O_RDONLY: 0,
			O_WRONLY: 1,
			O_RDWR: 2,
			O_APPEND: 8,
			O_CREAT: 256,
			O_TRUNC: 512,
			O_EXCL: 1024
		},
		/* No encoding answers a Buffer, as Node does - claude-code's transcript parser walks
		 * the bytes (`indexOf(10)`, `toString('utf-8', from, to)`) and read none from a
		 * string. */
		readFileSync(path, options) {
			const encoding = encodingOf(options, 'buffer');
			const binary = encoding === 'buffer' || encoding === null;
			const result = binary ? asBuffer(raw.readFileSyncBytes(path)) : raw.readFileSync(path, encoding);
			return result;
		},
		/* `flag` as Node reads it: 'wx' / 'ax' refuse an existing path (EEXIST - the
		 * exclusive create atomic writers stage their temp files with), 'a' appends. */
		writeFileSync(path, data, options) {
			const encoding = encodingOf(options, 'utf8');
			const flag = options && typeof options === 'object' && typeof options.flag === 'string' ? options.flag : 'w';
			if (flag.includes('x') && raw.existsSync(path)) {
				throw Object.assign(new Error(`EEXIST: file already exists, open '${path}'`), { code: 'EEXIST' });
			}
			if (flag[0] === 'a') {
				if (!raw.existsSync(path)) raw.writeFileSync(path, '', 'utf8');
				const bytes = typeof data === 'string' ? globalThis.__ggsBufferClass.from(data, encoding) : data;
				raw.writeRangeBytes(path, bytes, null);
				return;
			}
			if (typeof data === 'string') return raw.writeFileSync(path, data, encoding);
			return raw.writeFileSyncBytes(path, ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : data);
		},
		appendFileSync: (path, data, options) => raw.appendFileSync(path, String(data), encodingOf(options, 'utf8')),
		existsSync: (path) => raw.existsSync(path),
		accessSync: (path) => raw.accessSync(path),
		mkdirSync: (path, options) => raw.mkdirSync(path, Boolean(options && options.recursive)),
		readdirSync(path, options) {
			const withTypes = Boolean(options && typeof options === 'object' && options.withFileTypes);
			const entries = withTypes ? raw.readdirDirents(path) : raw.readdir(path);
			return withTypes ? entries.map((entry) => new GgsDirent(entry.name, entry.kind)) : entries;
		},
		statSync: (path, options) => statOf(path, options, false),
		lstatSync: (path, options) => statOf(path, options, true),
		rmSync: (path, options) => raw.rmSync(path, Boolean(options && options.recursive), Boolean(options && options.force)),
		rmdirSync: (path) => raw.rmSync(path, true, false),
		unlinkSync: (path) => raw.unlinkSync(path),
		renameSync: (from, to) => raw.renameSync(from, to),
		copyFileSync: (from, to) => raw.copyFileSync(from, to),
		linkSync: (existingPath, newPath) => raw.linkSync(existingPath, newPath),
		realpathSync: (path) => raw.realpathSync(path),
		readlinkSync: (path) => raw.readlinkSync(path),
		truncateSync: (path, len = 0) => raw.truncateSync(path, truncateLength(len)),
		utimesSync(path, atime, mtime) {
			const millis = (value) => value instanceof Date ? value.getTime() : Number(value) * 1000;
			raw.utimesSync(path, millis(atime), millis(mtime));
		},
		mkdtempSync(prefix) {
			const base = String(prefix ?? '');
			for (let attempt = 0; attempt < 32; attempt += 1) {
				const suffix = globalThis.crypto.randomBytes(6).toString('hex').slice(0, 6);
				const candidate = base + suffix;
				try {
					raw.mkdirSync(candidate, false);
					return candidate;
				} catch (error) {
					if (!String(error).includes('EEXIST')) throw error;
				}
			}
			throw new Error(`EEXIST: could not create temporary directory for '${base}'`);
		},
		// Permission bits mean nothing to the platform surfaces this runtime serves; the
		// callback-style no-op keeps the extension's own activation flow (the askpass
		// helper scripts, never executed here) running.
		chmod(path, mode, callback) {
			if (typeof callback === 'function') queueMicrotask(() => callback(null));
		},
		chmodSync() { },
		createWriteStream(path, options) {
			const settings = typeof options === 'string' ? { encoding: options } : { ...(options ?? {}) };
			const flags = settings.flags ?? 'w';
			const { Writable } = globalThis.__ggsBuiltins.stream;
			let fd = null;
			let closed = false;
			const closeFd = () => {
				if (closed) return;
				closed = true;
				if (fd !== null) {
					const handle = fd;
					fd = null;
					try { fs.closeSync(handle); } catch { /* closing an already-closed fd */ }
				}
			};
			const stream = new Writable({
				write(chunk, encoding, callback) {
					try {
						if (fd === null) fd = fs.openSync(String(path), flags);
						const data = typeof chunk === 'string'
							? globalThis.__ggsBufferClass.from(chunk, encoding || settings.encoding || 'utf8')
							: chunk;
						fs.writeSync(fd, data);
						callback();
					} catch (error) {
						closeFd();
						callback(withCode(error));
					}
				},
				final(callback) {
					try {
						if (fd === null && !closed) fd = fs.openSync(String(path), flags);
						closeFd();
						callback();
					} catch (error) {
						closeFd();
						callback(withCode(error));
					}
				}
			});
			stream.path = path;
			const origDestroy = stream.destroy.bind(stream);
			stream.destroy = (error) => {
				closeFd();
				return origDestroy(error);
			};
			stream.close = (cb) => {
				closeFd();
				if (typeof cb === 'function') Promise.resolve().then(() => cb(null));
			};
			Promise.resolve().then(() => {
				if (closed || stream.destroyed || fd !== null) return;
				try {
					fd = fs.openSync(String(path), flags);
					stream.emit('open', fd);
					stream.emit('ready');
				} catch (error) {
					stream.destroy(withCode(error));
				}
			});
			return stream;
		}
	};
	for (const name of Object.keys(fs)) {
		if (typeof fs[name] === 'function') fs[name] = coded(fs[name]);
	}
	fs.realpathSync.native = fs.realpathSync;

	/* fd-based I/O (hex views page through big files, claude-code probes and appends its
	 * transcripts): an fd names a path plus its open mode, every read or write is a ranged
	 * native call, so a file is never loaded whole. A read without a position continues
	 * where the last one ended, as on a real descriptor. */
	const descriptors = new Map();
	let nextDescriptor = 100;
	const descriptorOf = (fd) => {
		const entry = descriptors.get(fd);
		if (entry === undefined) throw Object.assign(new Error('bad file descriptor'), { code: 'EBADF' });
		return entry;
	};
	const pathOf = (fd) => descriptorOf(fd).path;
	/* Node's flags, as a string ('r', 'a+', 'wx', ...) or O_* bits, to what the open means. */
	const openMode = (flags) => {
		const c = fs.constants;
		if (typeof flags === 'number') {
			const access = flags & 3;
			return {
				readable: access !== c.O_WRONLY,
				writable: access !== c.O_RDONLY,
				append: (flags & c.O_APPEND) !== 0,
				create: (flags & c.O_CREAT) !== 0,
				truncate: (flags & c.O_TRUNC) !== 0,
				exclusive: (flags & c.O_EXCL) !== 0
			};
		}
		const mode = flags === undefined || flags === null ? 'r' : String(flags);
		const kind = mode[0];
		if (kind !== 'r' && kind !== 'w' && kind !== 'a') {
			throw Object.assign(new Error(`EINVAL: invalid flags '${mode}'`), { code: 'EINVAL' });
		}
		const plus = mode.includes('+');
		return {
			readable: kind === 'r' || plus,
			writable: kind !== 'r' || plus,
			append: kind === 'a',
			create: kind !== 'r',
			truncate: kind === 'w',
			exclusive: mode.includes('x')
		};
	};
	fs.openSync = coded((path, flags) => {
		const mode = openMode(flags);
		const exists = raw.existsSync(path);
		if (exists && mode.exclusive && mode.create) {
			throw Object.assign(new Error(`EEXIST: file already exists, open '${path}'`), { code: 'EEXIST' });
		}
		if (!exists && !mode.create) raw.accessSync(path);
		if ((!exists && mode.create) || (exists && mode.truncate && mode.writable)) raw.writeFileSync(path, '', 'utf8');
		if (exists && raw.stat(path, false).kind === 'dir' && mode.writable) {
			throw Object.assign(new Error(`EISDIR: illegal operation on a directory, open '${path}'`), { code: 'EISDIR' });
		}
		const fd = nextDescriptor++;
		descriptors.set(fd, { path, ...mode, position: 0 });
		return fd;
	});
	fs.closeSync = (fd) => {
		descriptors.delete(fd);
	};
	fs.readSync = coded((fd, buffer, offset, length, position) => {
		const entry = descriptorOf(fd);
		if (!entry.readable) throw Object.assign(new Error('EBADF: bad file descriptor, read'), { code: 'EBADF' });
		// Node's options-object form: readSync(fd, buffer, { offset, length, position }).
		if (offset !== null && typeof offset === 'object') ({ offset, length, position } = offset);
		const at = offset ?? 0;
		const count = length ?? (buffer.length - at);
		const from = typeof position === 'number' || typeof position === 'bigint' ? Number(position) : entry.position;
		const bytes = new Uint8Array(raw.readRangeBytes(entry.path, from, count));
		buffer.set(bytes, at);
		if (!(typeof position === 'number' || typeof position === 'bigint')) entry.position = from + bytes.length;
		return bytes.length;
	});
	/* writeSync(fd, buffer[, offset[, length[, position]]]) or writeSync(fd, string[, position[, encoding]]). */
	// GGS-patch: fsync/fdatasync as successful no-ops — this runtime's writeSync already
	// lands every write on the file (no buffered descriptor to flush), which is the whole
	// of what fsync promises. Kimi Code's chunks import it by name; a missing export was
	// a module load failure.
	fs.fsyncSync = (fd) => {
		descriptorOf(fd);
		return undefined;
	};
	fs.fdatasyncSync = fs.fsyncSync;
	fs.writeSync = coded((fd, data, offset, length, position) => {
		const entry = descriptorOf(fd);
		if (!entry.writable) throw Object.assign(new Error('EBADF: bad file descriptor, write'), { code: 'EBADF' });
		let bytes;
		if (typeof data === 'string') {
			position = offset;
			bytes = globalThis.__ggsBufferClass.from(data, typeof length === 'string' ? length : 'utf8');
		} else {
			const view = ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
			const at = offset ?? 0;
			bytes = view.subarray(at, at + (length ?? (view.length - at)));
		}
		// Append mode writes at the end whatever the position, as O_APPEND does.
		const explicit = typeof position === 'number' || typeof position === 'bigint';
		const target = entry.append ? null : explicit ? Number(position) : entry.position;
		const written = raw.writeRangeBytes(entry.path, bytes, target);
		if (!entry.append && !explicit) entry.position += written;
		return written;
	});
	fs.fstatSync = coded((fd, options) => fs.statSync(pathOf(fd), options));
	fs.ftruncateSync = coded((fd, len = 0) => raw.truncateSync(pathOf(fd), truncateLength(len)));

	/* createReadStream: an EventEmitter paging the file through ranged reads, one chunk per
	 * macrotask, honouring start/end/highWaterMark, pause/resume and destroy. */
	fs.createReadStream = (path, options) => {
		const settings = typeof options === 'string' ? { encoding: options } : { ...(options ?? {}) };
		const stream = new globalThis.EventEmitter();
		const chunk = settings.highWaterMark ?? 64 * 1024;
		let position = settings.start ?? 0;
		const end = settings.end === undefined ? Infinity : settings.end + 1;
		let paused = false;
		let done = false;
		stream.readable = true;
		stream.path = path;
		stream[Symbol.asyncIterator] = async function* () {
			const pending = [];
			let ended = false;
			let failure = null;
			let wake = null;
			const notify = () => {
				if (wake) wake();
				wake = null;
			};
			stream.on('data', (chunk) => {
				pending.push(chunk);
				notify();
			});
			stream.once('end', () => {
				ended = true;
				notify();
			});
			stream.once('error', (error) => {
				failure = error;
				notify();
			});
			try {
				while (true) {
					if (pending.length > 0) {
						yield pending.shift();
						continue;
					}
					if (failure !== null) throw failure;
					if (ended) return;
					await new Promise((resolve) => (wake = resolve));
				}
			} finally {
				if (!done) stream.destroy();
			}
		};
		const pump = () => {
			if (done || paused) return;
			try {
				const want = Math.min(chunk, end - position);
				const bytes = want > 0 ? new Uint8Array(raw.readRangeBytes(path, position, want)) : new Uint8Array(0);
				if (bytes.length === 0) {
					done = true;
					stream.readable = false;
					stream.emit('end');
					stream.emit('close');
					return;
				}
				position += bytes.length;
				const buffer = new globalThis.__ggsBufferClass(bytes);
				stream.emit('data', settings.encoding ? buffer.toString(settings.encoding) : buffer);
				setTimeout(pump, 0);
			} catch (error) {
				done = true;
				stream.emit('error', withCode(error));
				stream.emit('close');
			}
		};
		stream.pause = () => {
			paused = true;
			return stream;
		};
		stream.resume = () => {
			if (paused) {
				paused = false;
				setTimeout(pump, 0);
			}
			return stream;
		};
		stream.destroy = () => {
			if (!done) {
				done = true;
				stream.emit('close');
			}
			return stream;
		};
		stream.close = stream.destroy;
		stream.setEncoding = (encoding) => {
			settings.encoding = encoding;
			return stream;
		};
		stream.pipe = (target) => {
			stream.on('data', (data) => target.write(data));
			stream.on('end', () => {
				if (typeof target.end === 'function') target.end();
			});
			return target;
		};
		setTimeout(pump, 0);
		return stream;
	};

	/* GGS-patch: the stream CONSTRUCTORS as named exports — Kimi Code 0.11's checksum
	 * chunk imports `{ ReadStream, fstatSync, lstatSync }` from 'node:fs' and asks
	 * `body instanceof ReadStream`, and an ESM named import is an export check over this
	 * surface's own keys, so a missing class was a module load failure ("could not find
	 * export 'ReadStream'" — the activation the whole plugin lost), not a missing
	 * feature. The classes are what the two factories above build: every stream they
	 * return answers `instanceof` against its class, and `new fs.ReadStream(path,
	 * options)` / `new fs.WriteStream(path, options)` build working streams the way the
	 * factories do (Node's own shape). FileReadStream / FileWriteStream are Node's legacy
	 * aliases of the same two. */
	const withStreamClass = (stream, ctor) => {
		// The class's prototype adopts the built stream's base (Writable for the write
		// side, whose stream module assembles later in the prelude than this block runs),
		// so an instance keeps its whole EventEmitter / Readable / Writable surface under
		// the new identity.
		const base = Object.getPrototypeOf(stream);
		if (Object.getPrototypeOf(ctor.prototype) !== base) {
			Object.setPrototypeOf(ctor.prototype, base);
		}
		Object.setPrototypeOf(stream, ctor.prototype);
		return stream;
	};
	const buildReadStream = fs.createReadStream;
	class ReadStream extends globalThis.EventEmitter {
		constructor(path, options) {
			super();
			// A constructor may return an object in place of the `this` it built: the
			// factory's pump rides out under the class's identity.
			return withStreamClass(buildReadStream(path, options), ReadStream);
		}
	}
	fs.ReadStream = ReadStream;
	fs.createReadStream = (path, options) => new ReadStream(path, options);
	const buildWriteStream = fs.createWriteStream;
	class WriteStream {
		constructor(path, options) {
			return withStreamClass(buildWriteStream(path, options), WriteStream);
		}
	}
	fs.WriteStream = WriteStream;
	fs.createWriteStream = (path, options) => new WriteStream(path, options);
	fs.FileReadStream = ReadStream;
	fs.FileWriteStream = WriteStream;

	/* The callback forms: the sync call, answered on a microtask as (error, result), the
	 * way Node's own callback API reports. */
	const callbackForm = (sync) => (...args) => {
		const callback = typeof args[args.length - 1] === 'function' ? args.pop() : () => { };
		let result;
		try {
			result = sync(...args);
		} catch (error) {
			queueMicrotask(() => callback(withCode(error)));
			return;
		}
		queueMicrotask(() => callback(null, result));
	};
	for (const name of ['readFile', 'writeFile', 'appendFile', 'stat', 'lstat', 'fstat', 'readdir', 'mkdir',
		'unlink', 'rename', 'copyFile', 'link', 'rm', 'rmdir', 'realpath', 'readlink', 'mkdtemp', 'access', 'open', 'close', 'utimes', 'truncate', 'ftruncate']) {
		fs[name] = callbackForm(fs[`${name}Sync`]);
	}
	fs.fsync = callbackForm(fs.fsyncSync);
	fs.fdatasync = callbackForm(fs.fdatasyncSync);
	fs.realpath.native = fs.realpath;
	fs.read = (fd, buffer, offset, length, position, callback) => {
		try {
			const count = fs.readSync(fd, buffer, offset, length, position);
			queueMicrotask(() => callback(null, count, buffer));
		} catch (error) {
			queueMicrotask(() => callback(error, 0, buffer));
		}
	};
	fs.write = (fd, data, ...rest) => {
		const callback = typeof rest[rest.length - 1] === 'function' ? rest.pop() : () => { };
		try {
			const count = fs.writeSync(fd, data, ...rest);
			queueMicrotask(() => callback(null, count, data));
		} catch (error) {
			queueMicrotask(() => callback(error, 0, data));
		}
	};
	fs.exists = (path, callback) => {
		const present = raw.existsSync(path);
		queueMicrotask(() => callback(present));
	};
	const promise = {};
	/* Promise forms: a synchronous throw becomes the rejection, never an escape. */
	const promised = (sync) => (...args) => new Promise((resolve) => resolve(sync(...args)));
	for (const name of ['mkdir', 'stat', 'lstat', 'unlink', 'rename', 'link', 'realpath', 'readlink', 'mkdtemp', 'chmod', 'truncate']) {
		promise[name] = promised(fs[`${name}Sync`]);
	}
	promise.readFile = promised(fs.readFileSync);
	promise.writeFile = promised(fs.writeFileSync);
	promise.appendFile = promised(fs.appendFileSync);
	promise.readdir = promised(fs.readdirSync);
	promise.rm = promised(fs.rmSync);
	promise.copyFile = promised(fs.copyFileSync);
	promise.access = (path) => new Promise((resolve, reject) => {
		try {
			fs.accessSync(path);
			resolve(undefined);
		} catch (error) {
			reject(error);
		}
	});
	/* FileHandle — `fs.promises.open`'s answer over the descriptors above: stat, positional
	 * read / write, readFile / writeFile / appendFile, a read stream (readline iterates it)
	 * and close. */
	class FileHandle {
		constructor(fd) {
			this.fd = fd;
		}
		stat(options) {
			return promised(fs.fstatSync)(this.fd, options);
		}
		read(buffer, offset, length, position) {
			return promised(() => {
				if (buffer === undefined || (buffer !== null && typeof buffer === 'object' && !ArrayBuffer.isView(buffer))) {
					const options = buffer ?? {};
					buffer = options.buffer ?? globalThis.__ggsBufferClass.alloc(16384);
					({ offset, length, position } = options);
				}
				const bytesRead = fs.readSync(this.fd, buffer, offset, length, position);
				return { bytesRead, buffer };
			})();
		}
		write(data, ...rest) {
			return promised(() => ({ bytesWritten: fs.writeSync(this.fd, data, ...rest), buffer: data }))();
		}
		readFile(options) {
			return promised(() => fs.readFileSync(pathOf(this.fd), options))();
		}
		writeFile(data, options) {
			return promised(() => {
				if (descriptorOf(this.fd).append) {
					const bytes = typeof data === 'string' ? globalThis.__ggsBufferClass.from(data, encodingOf(options, 'utf8')) : data;
					raw.writeRangeBytes(pathOf(this.fd), bytes, null);
					return;
				}
				return fs.writeFileSync(pathOf(this.fd), data, options);
			})();
		}
		appendFile(data, options) {
			return promised(() => {
				const bytes = typeof data === 'string' ? globalThis.__ggsBufferClass.from(data, encodingOf(options, 'utf8')) : data;
				raw.writeRangeBytes(pathOf(this.fd), bytes, null);
			})();
		}
		/* Permission bits and ownership mean nothing to the platform surfaces this runtime
		 * serves (the module's chmod is the same no-op); an atomic writer re-applying a
		 * mode must not fail on them. */
		chmod() {
			return Promise.resolve();
		}
		chown() {
			return Promise.resolve();
		}
		utimes(atime, mtime) {
			return promised(() => fs.utimesSync(pathOf(this.fd), atime, mtime))();
		}
		truncate(length = 0) {
			return promised(() => raw.truncateSync(pathOf(this.fd), truncateLength(length)))();
		}
		sync() {
			return Promise.resolve();
		}
		datasync() {
			return Promise.resolve();
		}
		createReadStream(options) {
			return fs.createReadStream(pathOf(this.fd), options);
		}
		close() {
			fs.closeSync(this.fd);
			return Promise.resolve();
		}
	}
	if (Symbol.asyncDispose) FileHandle.prototype[Symbol.asyncDispose] = FileHandle.prototype.close;
	promise.open = (path, flags) => promised(() => new FileHandle(fs.openSync(path, flags ?? 'r')))();
	// GGS-patch: `cp` (recursive copy, Node 16.7+) and `utimes` — Kimi Code's
	// fs/promises imports named them; a missing export was a module load failure.
	promise.cp = async (source, destination, options = {}) => {
		const copy = (from, to) => {
			const stat = fs.statSync(from);
			if (stat.isDirectory()) {
				fs.mkdirSync ? fs.mkdirSync(to) : fs.mkdir(to);
				for (const entry of fs.readdirSync(from)) copy(from + '/' + entry, to + '/' + entry);
				return;
			}
			fs.writeFileSync(to, fs.readFileSync(from));
		};
		try {
			fs.statSync(destination);
		} catch {
			fs.mkdirSync ? fs.mkdirSync(destination) : fs.mkdir(destination);
		}
		copy(String(source), String(destination));
	};
	promise.utimes = promised(fs.utimesSync);
	promise.constants = fs.constants;
	fs.promises = promise;
	// GGS-patch: the watch family as no-ops — an ESM `import { unwatchFile } from 'fs'`
	// (Kimi Code's chunks) is an EXPORT check, and a missing named export is a module
	// load failure, not a missing feature. The no-op keeps the import honest: watching
	// degrades to nothing, the runtime's own workspace watcher already pushes changes.
	fs.watchFile = (filename, listener) => {
		if (typeof listener === 'function') {
			let current = null;
			try { current = fs.statSync(filename); } catch { try { listener({ exists: false }); } catch {} }
			if (current) { try { listener({ exists: true, mtime: current.mtime, size: current.size }); } catch {} }
		}
		return fs.StatWatcher ? new fs.StatWatcher() : {};
	};
	fs.unwatchFile = (filename, listener) => undefined;
	const fsWatchers = new Map();
	globalThis.__ggsFsWatchers = fsWatchers;
	fs.watch = (filename, options, listener) => {
		if (typeof options === 'function') { listener = options; options = {}; }
		options = typeof options === 'string' ? { encoding: options } : (options ?? {});
		const target = String(filename);
		const watcher = new globalThis.EventEmitter();
		if (typeof listener === 'function') watcher.on('change', listener);
		let closed = false;
		const interval = Math.max(100, Number(options.interval) || 1000);
		const id = raw.watchStart(target, interval);
		fsWatchers.set(id, (event, data) => {
			if (closed || event !== 'fs_change' || !data) return;
			watcher.emit('change', data.eventType, data.filename);
		});
		watcher.close = () => {
			if (closed) return;
			closed = true;
			fsWatchers.delete(id);
			raw.watchStop(id);
			watcher.emit('close');
		};
		watcher.ref = () => watcher;
		watcher.unref = () => watcher;
		return watcher;
	};
	globalThis.fs = fs;
	delete globalThis.__ggsFs;
})();

/* ---------- child_process over the Rust spawner ----------
 * Node's shapes over the native spawn: a ChildProcess EventEmitter whose stdin is a real
 * Writable and whose stdout / stderr are real Readables (pipe, readline, async iteration,
 * `stdin.on('error')` — what SDKs driving a CLI over stdio lean on), `spawn` / `exit` /
 * `close` in Node's order (close after both output streams ended), a failed spawn as an
 * async `error` with Node's code (ENOENT) rather than a throw, and exec / execFile
 * asynchronous on top of it — never blocking the runtime's one JS thread. The *Sync
 * forms stay synchronous, and throw on a failed exit as Node's do. */
(() => {
	const native = {
		spawn: globalThis.__ggsChildProcessSpawn,
		spawnSync: globalThis.__ggsChildProcessSpawnSync
	};
	const streams = () => globalThis.__ggsBuiltins.stream;
	const shellWords = (command) =>
		process.platform === 'win32' ? ['cmd.exe', '/d', '/s', '/c', command] : ['/bin/sh', '-c', command];
	const stdioModes = (options) => {
		const stdio = options?.stdio;
		const list = typeof stdio === 'string' ? [stdio, stdio, stdio] : Array.isArray(stdio) ? stdio : [];
		return [0, 1, 2].map((at) => (list[at] === undefined || list[at] === null ? 'pipe' : list[at]));
	};
	const errorCode = (text) => {
		if (/os error 2\b|not found|cannot find|no such file|系统找不到/i.test(text)) return 'ENOENT';
		if (/os error (5|13)\b|denied|拒绝访问/i.test(text)) return 'EACCES';
		return 'EIO';
	};
	const spawnFailure = (error, file, spawnargs) => {
		const code = errorCode(String(error?.message ?? error));
		return Object.assign(new Error(`spawn ${file} ${code}`), { code, errno: code === 'ENOENT' ? -2 : -13, syscall: `spawn ${file}`, path: file, spawnargs: spawnargs.slice(1) });
	};
	const toBytes = (chunk, encoding) => (typeof chunk === 'string' ? Buffer.from(chunk, encoding || 'utf8') : chunk);

	class ChildProcess extends EventEmitter {
		constructor() {
			super();
			this.pid = undefined;
			this.stdin = null;
			this.stdout = null;
			this.stderr = null;
			this.stdio = [null, null, null];
			this.exitCode = null;
			this.signalCode = null;
			this.killed = false;
			this.connected = false;
			this.spawnfile = undefined;
			this.spawnargs = [];
			this.__raw = null;
			this.__signal = null;
		}
		kill(signal = 'SIGTERM') {
			if (this.__raw === null || this.exitCode !== null || this.signalCode !== null) return false;
			this.__signal = typeof signal === 'string' ? signal : 'SIGTERM';
			try {
				this.__raw.kill(signal);
			} catch {
				return false;
			}
			this.killed = true;
			return true;
		}
		ref() {
			return this;
		}
		unref() {
			return this;
		}
		disconnect() { }
		send() {
			return false;
		}
	}

	function spawn(file, args, options) {
		if (!Array.isArray(args)) {
			options = args;
			args = [];
		}
		options = options ?? {};
		const { Readable, Writable } = streams();
		const child = new ChildProcess();
		let command = String(file);
		let argv = args.map(String);
		child.spawnfile = command;
		child.spawnargs = [command, ...argv];
		if (options.shell) {
			const line = [command, ...argv].join(' ');
			const words = typeof options.shell === 'string'
				? [options.shell, ...(process.platform === 'win32' ? ['/d', '/s', '/c'] : ['-c']), line]
				: shellWords(line);
			command = words[0];
			argv = words.slice(1);
		}
		const [inMode, outMode, errMode] = stdioModes(options);
		const piped = (mode) => mode === 'pipe' || mode === 'overlapped';
		const stdout = new Readable({ read() { } });
		const stderr = new Readable({ read() { } });
		let raw;
		try {
			raw = native.spawn(command, argv, { ...options, shell: false });
		} catch (error) {
			// Node reports a failed spawn asynchronously, on the child — the streams exist
			// (so `child.stdout.on(...)` right after spawn works) and end at once.
			const failure = spawnFailure(error, String(file), child.spawnargs);
			child.stdout = piped(outMode) ? stdout : null;
			child.stderr = piped(errMode) ? stderr : null;
			child.stdin = piped(inMode) ? new Writable({ write: (_chunk, _encoding, callback) => callback() }) : null;
			child.stdio = [child.stdin, child.stdout, child.stderr];
			queueMicrotask(() => {
				child.emit('error', failure);
				stdout.push(null);
				stderr.push(null);
				child.emit('close', -2, null);
			});
			return child;
		}
		child.__raw = raw;
		child.pid = raw.pid;
		raw.stdout.on('data', (chunk) => stdout.push(chunk));
		raw.stderr.on('data', (chunk) => stderr.push(chunk));
		const ended = [stdout, stderr].map((stream) => new Promise((resolve) => stream.once('end', resolve)));
		const stdin = new Writable({
			write(chunk, encoding, callback) {
				try {
					raw.stdin.write(toBytes(chunk, encoding));
					callback();
				} catch (error) {
					callback(Object.assign(new Error(`write EPIPE: ${error?.message ?? error}`), { code: 'EPIPE', errno: -32, syscall: 'write' }));
				}
			},
			final(callback) {
				try {
					raw.stdin.end();
				} catch { }
				callback();
			}
		});
		child.stdin = piped(inMode) ? stdin : null;
		if (!piped(inMode)) {
			try {
				raw.stdin.end();
			} catch { }
		}
		// Output a caller did not pipe still drains (the pipe must not fill and stall
		// the child); it is just not surfaced.
		child.stdout = piped(outMode) ? stdout : null;
		child.stderr = piped(errMode) ? stderr : null;
		if (!piped(outMode)) stdout.resume();
		if (!piped(errMode)) stderr.resume();
		child.stdio = [child.stdin, child.stdout, child.stderr];
		raw.on('exit', (code) => {
			child.exitCode = code;
			if (code === null) child.signalCode = child.__signal ?? 'SIGTERM';
			stdout.push(null);
			stderr.push(null);
			child.emit('exit', child.exitCode, child.signalCode);
			Promise.all(ended).then(() => child.emit('close', child.exitCode, child.signalCode));
		});
		let timer = null;
		if (Number(options.timeout) > 0) {
			timer = setTimeout(() => child.kill(options.killSignal ?? 'SIGTERM'), Number(options.timeout));
			child.once('exit', () => clearTimeout(timer));
		}
		const signal = options.signal;
		if (signal) {
			const onAbort = () => {
				child.kill(options.killSignal ?? 'SIGTERM');
				child.emit('error', Object.assign(new Error('The operation was aborted'), { name: 'AbortError', code: 'ABORT_ERR', cause: signal.reason }));
			};
			if (signal.aborted) queueMicrotask(onAbort);
			else {
				signal.addEventListener?.('abort', onAbort, { once: true });
				child.once('exit', () => signal.removeEventListener?.('abort', onAbort));
			}
		}
		queueMicrotask(() => child.emit('spawn'));
		return child;
	}

	/** Node's exec / execFile: output collected, `callback(error, stdout, stderr)` on close,
	 *  the ChildProcess returned at once. */
	function execFile(file, args, options, callback) {
		if (typeof args === 'function') {
			callback = args;
			args = [];
			options = undefined;
		} else if (!Array.isArray(args)) {
			callback = typeof options === 'function' ? options : callback;
			options = args;
			args = [];
		} else if (typeof options === 'function') {
			callback = options;
			options = undefined;
		}
		options = options ?? {};
		const encoding = options.encoding === undefined ? 'utf8' : options.encoding;
		const maxBuffer = options.maxBuffer ?? 1024 * 1024;
		const child = spawn(file, args, { ...options, stdio: 'pipe' });
		const out = [];
		const err = [];
		let size = 0;
		let failure = null;
		const collect = (target) => (chunk) => {
			size += chunk.length;
			if (size > maxBuffer && failure === null) {
				failure = Object.assign(new RangeError('stdout maxBuffer length exceeded'), { code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER' });
				child.kill();
				return;
			}
			target.push(chunk);
		};
		child.stdout.on('data', collect(out));
		child.stderr.on('data', collect(err));
		child.on('error', (error) => {
			if (failure === null) failure = error;
		});
		child.on('close', (code, signal) => {
			const render = (bytes) => (encoding === 'buffer' || encoding === null ? bytes : bytes.toString(encoding));
			const stdout = render(Buffer.concat(out));
			const stderr = render(Buffer.concat(err));
			let error = failure;
			const cmd = [file, ...args].join(' ');
			if (error === null && (code !== 0 || signal !== null)) {
				error = Object.assign(new Error(`Command failed: ${cmd}\n${Buffer.concat(err).toString()}`), { code, killed: child.killed, signal, cmd });
			}
			if (error !== null) {
				error.stdout = stdout;
				error.stderr = stderr;
				error.cmd ??= cmd;
			}
			if (typeof callback === 'function') callback(error, stdout, stderr);
		});
		return child;
	}
	function exec(command, options, callback) {
		if (typeof options === 'function') {
			callback = options;
			options = undefined;
		}
		const words = typeof options?.shell === 'string'
			? [options.shell, ...(process.platform === 'win32' ? ['/d', '/s', '/c'] : ['-c']), String(command)]
			: shellWords(String(command));
		const child = execFile(words[0], words.slice(1), { ...(options ?? {}), shell: false }, callback);
		child.spawnargs = [words[0], ...words.slice(1)];
		return child;
	}
	// util.promisify(exec / execFile) resolves `{ stdout, stderr }`, as Node defines it.
	const custom = Symbol.for('nodejs.util.promisify.custom');
	const promisified = (run) => (...args) => {
		let child;
		const promise = new Promise((resolve, reject) => {
			child = run(...args, (error, stdout, stderr) => (error ? reject(Object.assign(error, { stdout, stderr })) : resolve({ stdout, stderr })));
		});
		promise.child = child;
		return promise;
	};
	Object.defineProperty(execFile, custom, { value: promisified(execFile) });
	Object.defineProperty(exec, custom, { value: promisified(exec) });

	function spawnSync(file, args, options) {
		if (!Array.isArray(args)) {
			options = args;
			args = [];
		}
		options = options ?? {};
		let command = String(file);
		let argv = args.map(String);
		if (options.shell) {
			const words = shellWords([command, ...argv].join(' '));
			command = words[0];
			argv = words.slice(1);
		}
		const encoding = options.encoding;
		let done;
		try {
			done = native.spawnSync(command, argv, { ...options, shell: false });
		} catch (error) {
			// Node answers a failed spawnSync with `error`, never a throw.
			done = { status: null, signal: null, stdoutBytes: [], stderrBytes: [], error: spawnFailure(error, String(file), [String(file), ...argv]) };
		}
		const render = (bytes) => {
			const buffer = Buffer.from(bytes ?? []);
			return encoding && encoding !== 'buffer' ? buffer.toString(encoding) : buffer;
		};
		done.stdout = render(done.stdoutBytes);
		done.stderr = render(done.stderrBytes);
		done.output = [null, done.stdout, done.stderr];
		done.pid = done.pid ?? 0;
		done.signal = done.signal ?? null;
		delete done.stdoutBytes;
		delete done.stderrBytes;
		if (done.error === null) delete done.error;
		return done;
	}
	function execFileSync(file, args, options) {
		if (!Array.isArray(args)) {
			options = args;
			args = [];
		}
		const done = spawnSync(file, args, options);
		if (done.error) throw done.error;
		if (done.status !== 0) {
			const cmd = [file, ...args].join(' ');
			throw Object.assign(new Error(`Command failed: ${cmd}\n${Buffer.from(done.stderr ?? '').toString()}`), { status: done.status, signal: done.signal, stdout: done.stdout, stderr: done.stderr, output: done.output, pid: done.pid, cmd });
		}
		return done.stdout;
	}
	function execSync(command, options) {
		const words = shellWords(String(command));
		return execFileSync(words[0], words.slice(1), options);
	}
	function fork(modulePath, args, options) {
		if (!Array.isArray(args)) {
			options = args;
			args = [];
		}
		options = options ?? {};
		const { Worker } = globalThis.__ggsBuiltins.worker_threads;
		const { Readable } = streams();
		const child = new ChildProcess();
		child.connected = true;
		child.spawnfile = process.execPath;
		child.spawnargs = [process.execPath, String(modulePath), ...args.map(String)];
		child.stdout = options.silent ? new Readable({ read() {} }) : null;
		child.stderr = options.silent ? new Readable({ read() {} }) : null;
		child.stdio = [null, child.stdout, child.stderr, null];
		const resolved = globalThis.__ggsResolve(options.cwd ?? process.cwd(), String(modulePath));
		const bootstrapScript = [
			"const { parentPort, workerData } = require('worker_threads');",
			"process.argv = [process.execPath, workerData.modulePath, ...(workerData.args || [])];",
			"process.connected = true;",
			"process.send = (msg, _h, _o, cb) => {",
			"  if (typeof _h === 'function') cb = _h; else if (typeof _o === 'function') cb = _o;",
			"  if (!process.connected) { if (cb) cb(new Error('IPC channel closed')); return false; }",
			"  parentPort.postMessage({ __ggsIpc: true, payload: msg });",
			"  if (cb) queueMicrotask(() => cb(null)); return true;",
			"};",
			"process.disconnect = () => {",
			"  if (!process.connected) return; process.connected = false;",
			"  parentPort.postMessage({ __ggsIpcDisconnect: true }); parentPort.close(); process.emit('disconnect');",
			"};",
			"parentPort.on('message', (ev) => {",
			"  if (ev && ev.__ggsIpcDisconnect) { process.connected = false; parentPort.close(); process.emit('disconnect'); return; }",
			"  if (ev && ev.__ggsIpc) process.emit('message', ev.payload);",
			"});",
			"require(workerData.modulePath);"
		].join('\n');
		const worker = new Worker(bootstrapScript, {
			eval: true,
			workerData: { modulePath: resolved, args: args.map(String) }
		});
		child.pid = worker.threadId;
		child.send = (message, _sendHandle, _opts, callback) => {
			if (typeof _sendHandle === 'function') callback = _sendHandle;
			else if (typeof _opts === 'function') callback = _opts;
			if (!child.connected) {
				const err = Object.assign(new Error('Channel closed'), { code: 'ERR_IPC_CHANNEL_CLOSED' });
				if (typeof callback === 'function') queueMicrotask(() => callback(err));
				return false;
			}
			worker.postMessage({ __ggsIpc: true, payload: message });
			if (typeof callback === 'function') queueMicrotask(() => callback(null));
			return true;
		};
		child.disconnect = () => {
			if (!child.connected) return;
			child.connected = false;
			worker.postMessage({ __ggsIpcDisconnect: true });
			child.emit('disconnect');
		};
		child.kill = (signal = 'SIGTERM') => {
			if (child.exitCode !== null) return false;
			child.killed = true;
			child.connected = false;
			child.signalCode = typeof signal === 'string' ? signal : 'SIGTERM';
			worker.terminate();
			return true;
		};
		worker.on('online', () => child.emit('spawn'));
		worker.on('message', (envelope) => {
			if (envelope && envelope.__ggsIpcDisconnect) {
				if (child.connected) { child.connected = false; child.emit('disconnect'); }
				return;
			}
			if (envelope && envelope.__ggsIpc) child.emit('message', envelope.payload);
		});
		worker.on('error', (err) => child.emit('error', err));
		worker.on('exit', (code) => {
			child.connected = false;
			child.exitCode = code;
			if (child.stdout) child.stdout.push(null);
			if (child.stderr) child.stderr.push(null);
			child.emit('exit', code, child.signalCode);
			child.emit('close', code, child.signalCode);
		});
		return child;
	}
	const childProcess = {
		ChildProcess,
		spawn,
		spawnSync,
		exec,
		execFile,
		execSync,
		execFileSync,
		fork
	};
	globalThis.child_process = childProcess;
	delete globalThis.__ggsChildProcess;
})();

/* ---------- `vscode`: the frame host's API, named plainly when touched in-process ---------- */
(() => {
	globalThis.vscode = new Proxy({}, {
		get() {
			throw new Error(
				"require('vscode') is the workbench frame host's API, not this process's — the ggs-node " +
				'runtime runs the package\'s process side; register `ggs.onRequest` for backend commands'
			);
		}
	});
})();

/* ---------- the ggs API: how a package's code speaks the backend protocol ---------- */
(() => {
	globalThis.ggs = {
		onRequest(handler) {
			if (typeof handler !== 'function') throw new TypeError('ggs.onRequest needs a function');
			__ggsOnRequest(handler);
		},
		onWorkspaceChanged(handler) {
			if (typeof handler !== 'function') throw new TypeError('ggs.onWorkspaceChanged needs a function');
			__ggsOnWorkspaceChanged(handler);
		},
		log(...args) {
			console.log(...args);
		},
		env: {}
	};
})();

/* ---------- the web globals Boa 0.20 leaves out ----------
 * Node exposes these on the global object and libraries reach for them unguarded
 * (TextDecoder in every parser that reads bytes, URL in every path↔URL conversion,
 * structuredClone for option copies, AbortController in every cancellable API). Each is
 * installed only where the engine has none of its own. */
(() => {
	const define = (name, value) => {
		if (typeof globalThis[name] === 'undefined') globalThis[name] = value;
	};
	class TextEncoder {
		get encoding() {
			return 'utf-8';
		}
		encode(input = '') {
			return new Uint8Array(__ggsUtf8Encode(String(input)));
		}
		encodeInto(input, target) {
			const bytes = this.encode(input);
			const written = Math.min(bytes.length, target.length);
			target.set(bytes.subarray(0, written));
			return { read: String(input).length, written };
		}
	}
	class TextDecoder {
		constructor(label = 'utf-8', options = {}) {
			const normalized = String(label).toLowerCase();
			if (!['utf-8', 'utf8', 'unicode-1-1-utf-8'].includes(normalized)) {
				throw new RangeError(`the ggs-node TextDecoder decodes utf-8 only (asked for ${label})`);
			}
			this.encoding = 'utf-8';
			this.fatal = Boolean(options.fatal);
			this.ignoreBOM = Boolean(options.ignoreBOM);
			// The streaming state: the incomplete UTF-8 sequence the last `{stream: true}`
			// chunk ended inside, and whether the stream's start (its BOM) is behind us.
			this.__pending = null;
			this.__started = false;
		}
		decode(input, options = {}) {
			const stream = Boolean(options && options.stream);
			let bytes =
				input === undefined || input === null
					? new Uint8Array(0)
					: ArrayBuffer.isView(input)
						? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
						: new Uint8Array(input);
			if (this.__pending) {
				const joined = new Uint8Array(this.__pending.length + bytes.length);
				joined.set(this.__pending);
				joined.set(bytes, this.__pending.length);
				bytes = joined;
				this.__pending = null;
			}
			if (stream) {
				// A chunk boundary can split a multi-byte character (a network read cuts
				// anywhere): hold its lead bytes back for the next chunk instead of
				// decoding them to U+FFFD.
				let lead = bytes.length - 1;
				while (lead >= 0 && lead > bytes.length - 4 && (bytes[lead] & 0xc0) === 0x80) lead--;
				if (lead >= 0) {
					const byte = bytes[lead];
					const width = byte >= 0xf0 ? 4 : byte >= 0xe0 ? 3 : byte >= 0xc0 ? 2 : 1;
					if (width > bytes.length - lead) {
						this.__pending = bytes.slice(lead);
						bytes = bytes.subarray(0, lead);
					}
				}
			}
			let text = bytes.length > 0 ? __ggsUtf8Decode(bytes) : '';
			if (!this.__started && text.length > 0) {
				this.__started = true;
				if (!this.ignoreBOM && text.charCodeAt(0) === 0xfeff) text = text.slice(1);
			}
			// A plain decode() ends the stream: the next one starts over, BOM included.
			if (!stream) this.__started = false;
			return text;
		}
	}
	define('TextEncoder', TextEncoder);
	define('TextDecoder', TextDecoder);

	const clone = (value, seen) => {
		if (value === null || typeof value !== 'object') {
			if (typeof value === 'function' || typeof value === 'symbol') throw new Error(`${String(value)} could not be cloned`);
			return value;
		}
		if (seen.has(value)) return seen.get(value);
		let out;
		if (value instanceof Date) out = new Date(value.getTime());
		else if (value instanceof RegExp) out = new RegExp(value.source, value.flags);
		else if (ArrayBuffer.isView(value)) out = new value.constructor(value);
		else if (value instanceof ArrayBuffer) out = value.slice(0);
		else if (value instanceof Map) {
			out = new Map();
			seen.set(value, out);
			for (const [k, v] of value) out.set(clone(k, seen), clone(v, seen));
			return out;
		} else if (value instanceof Set) {
			out = new Set();
			seen.set(value, out);
			for (const v of value) out.add(clone(v, seen));
			return out;
		} else if (value instanceof Error) {
			out = new value.constructor(value.message);
			out.stack = value.stack;
		} else {
			out = Array.isArray(value) ? [] : {};
			seen.set(value, out);
			for (const k of Object.keys(value)) out[k] = clone(value[k], seen);
			return out;
		}
		seen.set(value, out);
		return out;
	};
	define('structuredClone', (value) => {
		const [ok, result] = __ggsStructuredClone(value);
		return ok ? result : clone(value, new Map());
	});

	class EventTarget {
		constructor() {
			this.__listeners = new Map();
		}
		addEventListener(type, listener, options) {
			if (!listener) return;
			const list = this.__listeners.get(type) ?? [];
			list.push({ listener, once: Boolean(options && options.once) });
			this.__listeners.set(type, list);
		}
		removeEventListener(type, listener) {
			const list = this.__listeners.get(type);
			if (list) this.__listeners.set(type, list.filter((entry) => entry.listener !== listener));
		}
		dispatchEvent(event) {
			const list = [...(this.__listeners.get(event.type) ?? [])];
			try {
				event.target = event.currentTarget = this;
			} catch {
				/* a frozen event keeps its own target */
			}
			for (const entry of list) {
				if (entry.once) this.removeEventListener(event.type, entry.listener);
				if (typeof entry.listener === 'function') entry.listener.call(this, event);
				else entry.listener.handleEvent(event);
			}
			const handler = this['on' + event.type];
			if (typeof handler === 'function') handler.call(this, event);
			return !event.defaultPrevented;
		}
	}
	class Event {
		constructor(type, init = {}) {
			this.type = String(type);
			this.bubbles = Boolean(init.bubbles);
			this.cancelable = Boolean(init.cancelable);
			this.defaultPrevented = false;
			this.timeStamp = Date.now();
		}
		preventDefault() {
			if (this.cancelable) this.defaultPrevented = true;
		}
		stopPropagation() { }
		stopImmediatePropagation() { }
	}
	class AbortSignal extends EventTarget {
		constructor() {
			super();
			this.aborted = false;
			this.reason = undefined;
			this.onabort = null;
		}
		throwIfAborted() {
			if (this.aborted) throw this.reason;
		}
		static abort(reason) {
			const controller = new AbortController();
			controller.abort(reason);
			return controller.signal;
		}
		static timeout(ms) {
			const controller = new AbortController();
			setTimeout(() => controller.abort(abortError('The operation was aborted due to timeout', 'TimeoutError')), ms);
			return controller.signal;
		}
		static any(signals) {
			const controller = new AbortController();
			for (const signal of signals) {
				if (signal.aborted) {
					controller.abort(signal.reason);
					break;
				}
				signal.addEventListener('abort', () => controller.abort(signal.reason), { once: true });
			}
			return controller.signal;
		}
	}
	const abortError = (message, name = 'AbortError') => {
		const error = new Error(message);
		error.name = name;
		error.code = 'ABORT_ERR';
		return error;
	};
	class AbortController {
		constructor() {
			this.signal = new AbortSignal();
		}
		abort(reason) {
			if (this.signal.aborted) return;
			this.signal.aborted = true;
			this.signal.reason = reason === undefined ? abortError('This operation was aborted') : reason;
			this.signal.dispatchEvent(new Event('abort'));
		}
	}
	define('EventTarget', EventTarget);
	define('Event', Event);
	define('AbortSignal', AbortSignal);
	define('AbortController', AbortController);

	// DOMException (Node has it global; Boa does not): the name, the message, the legacy
	// code table, and `instanceof Error` — AbortError is what cancellable APIs reject with.
	const DOM_CODES = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9, InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19, AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
	class DOMException extends Error {
		#name;
		constructor(message = '', options = 'Error') {
			super(String(message));
			const named = typeof options === 'object' && options !== null;
			this.#name = named ? String(options.name ?? 'Error') : String(options);
			if (named && 'cause' in options) Object.defineProperty(this, 'cause', { value: options.cause, writable: true, configurable: true });
		}
		get name() {
			return this.#name;
		}
		get code() {
			return DOM_CODES[this.#name] ?? 0;
		}
	}
	define('DOMException', DOMException);

	// FinalizationRegistry (Boa 0.21 has none; claude-code constructs one at load to drop
	// abort listeners of collected signals). The spec lets an implementation never run
	// cleanup callbacks — this one never does, but keeps the observable contract: the
	// argument checks, and `unregister` answering whether a token had registrations.
	const canBeHeldWeakly = (value) =>
		(typeof value === 'object' && value !== null) || typeof value === 'function' || typeof value === 'symbol';
	class FinalizationRegistry {
		#tokens = new WeakMap();
		constructor(cleanup) {
			if (typeof cleanup !== 'function') throw new TypeError('FinalizationRegistry: cleanup must be callable');
		}
		register(target, heldValue, unregisterToken) {
			if (!canBeHeldWeakly(target)) throw new TypeError('FinalizationRegistry.prototype.register: invalid target');
			if (Object.is(target, heldValue)) throw new TypeError('FinalizationRegistry.prototype.register: target and holdings must not be same');
			if (unregisterToken !== undefined) {
				if (!canBeHeldWeakly(unregisterToken) || typeof unregisterToken === 'symbol') throw new TypeError('FinalizationRegistry.prototype.register: invalid unregister token');
				this.#tokens.set(unregisterToken, true);
			}
		}
		unregister(unregisterToken) {
			if (!canBeHeldWeakly(unregisterToken) || typeof unregisterToken === 'symbol') throw new TypeError('FinalizationRegistry.prototype.unregister: invalid unregister token');
			return this.#tokens.delete(unregisterToken);
		}
		get [Symbol.toStringTag]() {
			return 'FinalizationRegistry';
		}
	}
	define('FinalizationRegistry', FinalizationRegistry);

	const started = __ggsProcessNow();
	define('performance', {
		now: () => __ggsProcessNow() - started,
		timeOrigin: Date.now() - (__ggsProcessNow() - started),
		mark() { },
		measure() { },
		getEntriesByName: () => [],
		toJSON() {
			return { timeOrigin: this.timeOrigin };
		}
	});

	define('btoa', (input) => __ggsBtoa(String(input)));
	define('atob', (input) => __ggsAtob(String(input)));
})();

/* ---------- the smaller core modules ----------
 * Everything `require('<core name>')` answers beyond the natively built set in
 * `builtins/mod.rs`: registered here by name in `__ggsBuiltins`, which the Rust registry
 * consults for any core name it does not build itself — so `import 'node:assert'` and
 * `require('assert')` reach the same object. */
(() => {
	// GGS-patch: `buffer.Blob` / `buffer.File` (Node 18+): the minimal slice packages
	// actually use — construction from byte-ish parts, size, type, arrayBuffer, text,
	// slice. Kimi Code's chunks import Blob/File by name; a missing export was a module
	// load failure.
	if (typeof globalThis.Blob !== 'function') {
		globalThis.Blob = class Blob {
			constructor(parts = [], options = {}) {
				const bytes = [];
				for (const part of parts) {
					if (part instanceof Uint8Array) bytes.push(...part);
					else if (part instanceof globalThis.Blob) bytes.push(...new Uint8Array(part._bytes));
					else if (typeof part === 'string') {
						const text = new TextEncoder().encode(part);
						bytes.push(...text);
					} else if (part && typeof part === 'object' && part[Symbol.iterator]) {
						for (const byte of part) bytes.push(Number(byte) & 0xff);
					}
				}
				this._bytes = Uint8Array.from(bytes);
				this.type = typeof options.type === 'string' ? options.type : '';
			}
			get size() { return this._bytes.length; }
			arrayBuffer() { return Promise.resolve(this._bytes.buffer.slice(this._bytes.byteOffset, this._bytes.byteOffset + this._bytes.byteLength)); }
			text() { return Promise.resolve(new TextDecoder().decode(this._bytes)); }
			slice(start = 0, end = this._bytes.length, contentType = '') {
				const from = Math.max(0, start < 0 ? this._bytes.length + start : start);
				const to = Math.min(this._bytes.length, end < 0 ? this._bytes.length + end : end);
				const copy = new globalThis.Blob([], { type: contentType });
				copy._bytes = this._bytes.slice(from, Math.max(from, to));
				return copy;
			}
			stream() {
				const bytes = this._bytes;
				let offset = 0;
				const CHUNK = 65536;
				return new globalThis.ReadableStream({
					pull(controller) {
						if (offset >= bytes.length) {
							controller.close();
							return;
						}
						const end = Math.min(offset + CHUNK, bytes.length);
						controller.enqueue(bytes.slice(offset, end));
						offset = end;
					}
				});
			}
		};
		globalThis.File = class File extends globalThis.Blob {
			constructor(parts, name, options = {}) {
				super(parts, options);
				this.name = String(name);
				this.lastModified = Number(options.lastModified ?? Date.now());
			}
		};
	}
	if (typeof globalThis.Buffer !== 'undefined' && !globalThis.Buffer.Blob) {
		globalThis.Buffer.Blob = globalThis.Blob;
		globalThis.Buffer.File = globalThis.File;
	}
	const builtins = (globalThis.__ggsBuiltins = Object.create(null));
	const path = __ggsRequire('', 'path');

	/* dns / dns/promises — the lookup over the runtime's native resolver (the same
	 * getaddrinfo `net.connect` uses); the record-type resolves answer empty (a package
	 * probing MX/TXT records gets "no records", not a crash), lookupService is the one
	 * honest refusal. Kimi Code's `node:dns/promises` import was the case this covers. */
	const dnsLookupNative = (host) => {
		const parsed = JSON.parse(globalThis.__ggsDnsLookup(String(host)));
		if (!parsed.ok) {
			const error = new Error(parsed.message);
			error.code = parsed.code;
			error.errno = parsed.code;
			error.hostname = host;
			throw error;
		}
		return parsed.addrs;
	};
	const dnsResolveIp = (host, family) => {
		const addresses = dnsLookupNative(host).filter((addr) => addr.family === family).map((addr) => addr.address);
		if (addresses.length === 0) {
			const error = new Error('getaddrinfo ' + host + ' ENOTFOUND');
			error.code = 'ENOTFOUND';
			error.hostname = host;
			throw error;
		}
		return addresses;
	};
	const makeDns = (promises) => {
		const lookup = (host, options, callback) => {
			let all = false;
			let family = 0;
			let cb = callback;
			if (typeof options === 'function') { cb = options; }
			else if (typeof options === 'number') { family = options; }
			else if (options && typeof options === 'object') { all = options.all === true; family = options.family || 0; }
			const run = () => {
				const addrs = dnsLookupNative(host).filter((addr) => family === 0 || addr.family === family);
				if (all) return addrs;
				if (addrs.length === 0) { const e = new Error('getaddrinfo ' + host + ' ENOTFOUND'); e.code = 'ENOTFOUND'; throw e; }
				return addrs[0];
			};
			if (promises || typeof cb !== 'function') {
				return Promise.resolve().then(run);
			}
			try {
				const result = run();
				if (all) cb(null, result);
				else cb(null, result.address, result.family);
			} catch (error) { cb(error); }
		};
		const refuse = (name) => () => { const e = new Error(name + ' is not supported by this runtime'); e.code = 'ENOSYS'; if (promises) return Promise.reject(e); throw e; };
		const emptyResolve = () => (host, callback) => {
			if (typeof callback === 'function') { callback(null, []); return; }
			return Promise.resolve([]);
		};
		const moduleObject = {
			lookup,
			resolve4: (host, callback) => { const r = () => dnsResolveIp(host, 4); if (typeof callback === 'function') { try { callback(null, r()); } catch (e) { callback(e); } return; } return Promise.resolve().then(r); },
			resolve6: (host, callback) => { const r = () => dnsResolveIp(host, 6); if (typeof callback === 'function') { try { callback(null, r()); } catch (e) { callback(e); } return; } return Promise.resolve().then(r); },
			resolveCaa: emptyResolve(),
			resolveMx: emptyResolve(),
			resolveNs: emptyResolve(),
			resolvePtr: emptyResolve(),
			resolveSrv: emptyResolve(),
			resolveTxt: emptyResolve(),
			resolveSoa: emptyResolve(),
			resolveNaptr: emptyResolve(),
			lookupService: refuse('lookupService'),
			resolveAny: emptyResolve()
		};
		moduleObject.Resolver = class Resolver {
			constructor() {}
			cancel() {}
		};
		moduleObject.Resolver.prototype.resolve4 = moduleObject.resolve4;
		moduleObject.Resolver.prototype.resolve6 = moduleObject.resolve6;
		return moduleObject;
	};
	builtins.dns = makeDns(false);
	builtins['dns/promises'] = makeDns(true);

	/* os — `platform()` is a function in Node (the native half answers the string; fast-glob
	 * calls `os.platform()` at load), plus the members libraries probe for sizing and
	 * identity. */
	const os = __ggsRequire('', 'os');
	const platformName = typeof os.platform === 'function' ? os.platform() : String(os.platform);
	os.platform = () => platformName;
	Object.assign(os, {
		availableParallelism: () => os.cpus().length || 1,
		totalmem: () => 8 * 1024 * 1024 * 1024,
		freemem: () => 4 * 1024 * 1024 * 1024,
		loadavg: () => [0, 0, 0],
		uptime: () => performance.now() / 1000,
		version: () => os.type(),
		machine: () => (typeof os.arch === 'function' ? os.arch() : String(os.arch)) === 'arm64' ? 'arm64' : 'x86_64',
		// No networkInterfaces here: the os builtin answers the real interface list
		// (if-addrs) — a pairing QR needs the machine's true LAN addresses.
		userInfo: () => {
			const homedir = os.homedir();
			return { username: process.env.USERNAME || process.env.USER || '', uid: -1, gid: -1, shell: process.env.SHELL || null, homedir };
		},
		devNull: platformName === 'win32' ? '\\\\.\\nul' : '/dev/null',
		constants: { signals: { SIGINT: 2, SIGTERM: 15, SIGKILL: 9, SIGHUP: 1 }, errno: {}, priority: {} },
		getPriority: () => 0,
		setPriority() { }
	});

	/* path — `parse` / `format` over the native half, and a real `path.posix` on Windows
	 * (libraries build forward-slash paths with it — globs, ignore files, URLs — and the
	 * native win32 join would hand them backslashes). */
	const parseWith = (p, dirname, basename, extname, root) => {
		const text = String(p);
		const base = basename(text);
		const ext = extname(text);
		const dir = text.includes('/') || text.includes('\\') ? dirname(text) : '';
		return { root: root(text), dir, base, ext, name: ext ? base.slice(0, -ext.length) : base };
	};
	const formatWith = (sep) => (parts) => {
		const dir = parts.dir || parts.root || '';
		const base = parts.base || (parts.name || '') + (parts.ext ? (parts.ext.startsWith('.') ? '' : '.') + parts.ext : '');
		if (!dir) return base;
		return dir === parts.root ? dir + base : dir + sep + base;
	};
	const posix = (() => {
		const normalizeParts = (parts, absolute) => {
			const out = [];
			for (const part of parts) {
				if (!part || part === '.') continue;
				if (part === '..') {
					if (out.length > 0 && out[out.length - 1] !== '..') out.pop();
					else if (!absolute) out.push('..');
				} else out.push(part);
			}
			return out;
		};
		const normalize = (p) => {
			const text = String(p);
			if (text === '') return '.';
			const absolute = text.startsWith('/');
			const trailing = text.endsWith('/');
			let body = normalizeParts(text.split('/'), absolute).join('/');
			if (!body && !absolute) body = '.';
			if (body && trailing) body += '/';
			return (absolute ? '/' : '') + body;
		};
		const cwd = () => process.cwd().replace(/\\/g, '/').replace(/^[A-Za-z]:/, '');
		const resolve = (...parts) => {
			let resolved = '';
			for (let i = parts.length - 1; i >= 0 && !resolved.startsWith('/'); i -= 1) {
				const part = String(parts[i]);
				if (part) resolved = resolved ? part + '/' + resolved : part;
			}
			if (!resolved.startsWith('/')) resolved = cwd() + '/' + resolved;
			const body = normalizeParts(resolved.split('/'), true).join('/');
			return '/' + body;
		};
		const dirname = (p) => {
			const text = String(p).replace(/\/+$/, '') || (String(p).startsWith('/') ? '/' : '');
			const at = text.lastIndexOf('/');
			if (at < 0) return '.';
			if (at === 0) return '/';
			return text.slice(0, at);
		};
		const basename = (p, ext) => {
			const text = String(p).replace(/\/+$/, '');
			let base = text.slice(text.lastIndexOf('/') + 1);
			if (ext && base.endsWith(ext) && base !== ext) base = base.slice(0, -ext.length);
			return base;
		};
		const extname = (p) => {
			const base = basename(p);
			const at = base.lastIndexOf('.');
			return at <= 0 ? '' : base.slice(at);
		};
		const relative = (from, to) => {
			const a = resolve(from).split('/').filter(Boolean);
			const b = resolve(to).split('/').filter(Boolean);
			let common = 0;
			while (common < a.length && common < b.length && a[common] === b[common]) common += 1;
			return [...Array(a.length - common).fill('..'), ...b.slice(common)].join('/');
		};
		const module = {
			sep: '/',
			delimiter: ':',
			normalize,
			join: (...parts) => normalize(parts.filter((part) => String(part) !== '').join('/') || '.'),
			resolve,
			dirname,
			basename,
			extname,
			relative,
			isAbsolute: (p) => String(p).startsWith('/'),
			toNamespacedPath: (p) => p,
			parse: (p) => parseWith(p, dirname, basename, extname, (text) => (text.startsWith('/') ? '/' : '')),
			format: formatWith('/')
		};
		module.posix = module;
		return module;
	})();
	path.parse = (p) => parseWith(p, path.dirname, path.basename, path.extname, (text) => (/^[A-Za-z]:[\\/]/.test(text) ? text.slice(0, 3) : /^[\\/]/.test(text) ? text[0] : /^[A-Za-z]:/.test(text) ? text.slice(0, 2) : ''));
	path.format = formatWith(path.sep);
	path.toNamespacedPath = (p) => p;
	path.matchesGlob = undefined;
	if (path.sep === '\\') {
		path.posix = posix;
		posix.win32 = path;
	}

	/* url — a path⇄URL pair that is right on both platforms (percent-encoding, drive
	 * letters, UNC hosts), and the WHATWG classes on the global object as Node has them. */
	const windows = process.platform === 'win32';
	const encodePathChars = (text) => encodeURI(text).replace(/[?#]/g, encodeURIComponent);
	url.pathToFileURL = (input) => {
		let resolved = path.resolve(String(input));
		if (String(input).endsWith('/') || (windows && String(input).endsWith('\\'))) resolved += '/';
		if (windows) {
			resolved = resolved.replace(/\\/g, '/');
			if (resolved.startsWith('//')) {
				// UNC: \\server\share\x → file://server/share/x
				const [host, ...rest] = resolved.slice(2).split('/');
				return new url.URL('file://' + host + encodePathChars('/' + rest.join('/')));
			}
			return new url.URL('file:///' + encodePathChars(resolved));
		}
		return new url.URL('file://' + encodePathChars(resolved));
	};
	url.fileURLToPath = (input) => {
		const parsed = typeof input === 'string' ? new url.URL(input) : input;
		if (parsed.protocol !== 'file:') throw new TypeError('The URL must be of scheme file');
		const pathname = decodeURIComponent(parsed.pathname);
		if (windows) {
			const local = pathname.replace(/\//g, '\\');
			if (parsed.hostname) return '\\\\' + parsed.hostname + local;
			return local.replace(/^\\([A-Za-z]:)/, '$1');
		}
		return pathname;
	};
	url.format = (value) => (typeof value === 'string' ? value : String(value.href ?? value));
	url.parse = (text) => {
		const parsed = new url.URL(text, 'x-relative:/');
		const relative = parsed.protocol === 'x-relative:';
		return {
			protocol: relative ? null : parsed.protocol,
			host: parsed.host || null,
			hostname: parsed.hostname || null,
			port: parsed.port || null,
			pathname: parsed.pathname,
			search: parsed.search || null,
			query: parsed.search ? parsed.search.slice(1) : null,
			hash: parsed.hash || null,
			href: String(text),
			path: parsed.pathname + parsed.search
		};
	};
	if (typeof globalThis.URL === 'undefined') globalThis.URL = url.URL;
	if (typeof globalThis.URLSearchParams === 'undefined') globalThis.URLSearchParams = url.URLSearchParams;

	/* module — createRequire is the ESM world's way into CommonJS. */
	const builtinModules = ['assert', 'assert/strict', 'async_hooks', 'buffer', 'child_process', 'console', 'constants', 'crypto', 'diagnostics_channel', 'dns', 'events', 'fs', 'fs/promises', 'http', 'http2', 'https', 'module', 'net', 'os', 'path', 'path/posix', 'path/win32', 'perf_hooks', 'process', 'querystring', 'readline', 'stream', 'stream/promises', 'stream/web', 'string_decoder', 'timers', 'timers/promises', 'tls', 'tty', 'url', 'util', 'util/types', 'v8', 'vm', 'worker_threads', 'zlib'];
	const createRequire = (from) => {
		let file = from instanceof url.URL ? url.fileURLToPath(from) : String(from);
		if (file.startsWith('file:')) file = url.fileURLToPath(file);
		const dir = /[\\/]$/.test(file) ? file : path.dirname(file);
		return __ggsMakeRequire(dir);
	};
	function Module(id = '') {
		this.id = id;
		this.exports = {};
	}
	Object.assign(Module, {
		createRequire,
		builtinModules,
		isBuiltin: (name) => builtinModules.includes(String(name).replace(/^node:/, '')),
		register() { },
		syncBuiltinESMExports() { },
		_extensions: { '.js': null, '.json': null, '.node': null },
		_cache: {},
		_resolveFilename: (request, parent) => __ggsResolve(parent && parent.filename ? path.dirname(parent.filename) : process.cwd(), request)
	});
	Module.Module = Module;
	builtins.module = Module;

	/* assert — the strict comparisons the libraries' invariants call. */
	class AssertionError extends Error {
		constructor(options = {}) {
			super(options.message ?? `${String(options.actual)} ${options.operator ?? '=='} ${String(options.expected)}`);
			this.name = 'AssertionError';
			this.code = 'ERR_ASSERTION';
			this.actual = options.actual;
			this.expected = options.expected;
			this.operator = options.operator;
			this.generatedMessage = options.message === undefined;
		}
	}
	const fail = (message, fallback) => {
		if (message instanceof Error) throw message;
		throw new AssertionError({ message: message ?? fallback });
	};
	const deepEqual = (a, b, strict) => {
		if (strict ? Object.is(a, b) : a == b) return true;
		if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
		if (strict && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
		if (a instanceof Date && b instanceof Date) return a.getTime() === b.getTime();
		if (a instanceof Map && b instanceof Map) {
			if (a.size !== b.size) return false;
			for (const [k, v] of a) if (!b.has(k) || !deepEqual(v, b.get(k), strict)) return false;
			return true;
		}
		if (a instanceof Set && b instanceof Set) {
			if (a.size !== b.size) return false;
			for (const v of a) if (!b.has(v)) return false;
			return true;
		}
		const keysA = Object.keys(a);
		const keysB = Object.keys(b);
		if (keysA.length !== keysB.length) return false;
		return keysA.every((k) => Object.prototype.hasOwnProperty.call(b, k) && deepEqual(a[k], b[k], strict));
	};
	const matchesError = (error, expected) => {
		if (expected === undefined) return true;
		if (typeof expected === 'function') {
			if (expected.prototype !== undefined && error instanceof expected) return true;
			if (Error.isPrototypeOf(expected) || expected === Error) return false;
			return expected(error) === true;
		}
		if (expected instanceof RegExp) return expected.test(String(error && error.message !== undefined ? error.message : error));
		if (typeof expected === 'object') return Object.keys(expected).every((k) => deepEqual(error[k], expected[k], true) || (expected[k] instanceof RegExp && expected[k].test(error[k])));
		return true;
	};
	const makeAssert = (strict) => {
		const assert = (value, message) => {
			if (!value) fail(message, 'The expression evaluated to a falsy value');
		};
		Object.assign(assert, {
			AssertionError,
			ok: assert,
			fail: (message) => fail(message, 'Failed'),
			equal: (a, b, message) => (strict ? Object.is(a, b) : a == b) || fail(message, `${String(a)} == ${String(b)}`),
			notEqual: (a, b, message) => !(strict ? Object.is(a, b) : a == b) || fail(message, `${String(a)} != ${String(b)}`),
			strictEqual: (a, b, message) => Object.is(a, b) || fail(message, `Expected values to be strictly equal: ${String(a)} !== ${String(b)}`),
			notStrictEqual: (a, b, message) => !Object.is(a, b) || fail(message, `Expected "actual" to be strictly unequal to: ${String(b)}`),
			deepEqual: (a, b, message) => deepEqual(a, b, strict) || fail(message, 'Expected values to be loosely deep-equal'),
			deepStrictEqual: (a, b, message) => deepEqual(a, b, true) || fail(message, 'Expected values to be strictly deep-equal'),
			notDeepEqual: (a, b, message) => !deepEqual(a, b, strict) || fail(message, 'Expected "actual" not to be loosely deep-equal'),
			notDeepStrictEqual: (a, b, message) => !deepEqual(a, b, true) || fail(message, 'Expected "actual" not to be strictly deep-equal'),
			match: (text, pattern, message) => pattern.test(text) || fail(message, `The input did not match the regular expression ${String(pattern)}`),
			doesNotMatch: (text, pattern, message) => !pattern.test(text) || fail(message, `The input was expected to not match ${String(pattern)}`),
			ifError: (value) => {
				if (value !== null && value !== undefined) throw value;
			},
			throws(fn, expected, message) {
				try {
					fn();
				} catch (error) {
					if (!matchesError(error, expected)) throw error;
					return;
				}
				fail(typeof expected === 'string' ? expected : message, 'Missing expected exception.');
			},
			doesNotThrow(fn) {
				fn();
			},
			async rejects(promiseOrFn, expected, message) {
				try {
					await (typeof promiseOrFn === 'function' ? promiseOrFn() : promiseOrFn);
				} catch (error) {
					if (!matchesError(error, expected)) throw error;
					return;
				}
				fail(typeof expected === 'string' ? expected : message, 'Missing expected rejection.');
			},
			async doesNotReject(promiseOrFn) {
				await (typeof promiseOrFn === 'function' ? promiseOrFn() : promiseOrFn);
			}
		});
		return assert;
	};
	builtins.assert = makeAssert(false);
	builtins.assert.strict = makeAssert(true);
	builtins.assert.strict.strict = builtins.assert.strict;
	builtins['assert/strict'] = builtins.assert.strict;

	/* util — the rest of Node's surface over the prelude's format/inspect. */
	const types = {
		isPromise: (v) => v instanceof Promise,
		isDate: (v) => v instanceof Date,
		isRegExp: (v) => v instanceof RegExp,
		isMap: (v) => v instanceof Map,
		isSet: (v) => v instanceof Set,
		isNativeError: (v) => v instanceof Error,
		isUint8Array: (v) => v instanceof Uint8Array,
		isTypedArray: (v) => ArrayBuffer.isView(v) && !(v instanceof DataView),
		isArrayBuffer: (v) => v instanceof ArrayBuffer,
		isAnyArrayBuffer: (v) => v instanceof ArrayBuffer,
		isArrayBufferView: (v) => ArrayBuffer.isView(v),
		isAsyncFunction: (v) => typeof v === 'function' && v.constructor && v.constructor.name === 'AsyncFunction',
		isGeneratorFunction: (v) => typeof v === 'function' && v.constructor && /GeneratorFunction$/.test(v.constructor.name),
		isBoxedPrimitive: (v) => v instanceof Number || v instanceof String || v instanceof Boolean,
		isProxy: () => false
	};
	util.types = types;
	util.inspect.custom = Symbol.for('nodejs.util.inspect.custom');
	util.inspect.defaultOptions = {};
	util.isDeepStrictEqual = (a, b) => deepEqual(a, b, true);
	util.TextEncoder = TextEncoder;
	util.TextDecoder = TextDecoder;
	util.debuglog = () => {
		const log = () => { };
		log.enabled = false;
		return log;
	};
	util.debug = util.debuglog;
	util.stripVTControlCharacters = (text) => String(text).replace(/\u001b\[[0-9;]*[A-Za-z]/g, '');
	util.styleText = (_format, text) => String(text);
	util.toUSVString = (text) => String(text);
	util.isArray = Array.isArray;
	util.promisify.custom = Symbol.for('nodejs.util.promisify.custom');
	const inherits = util.inherits;
	util.inherits = (ctor, superCtor) => {
		inherits(ctor, superCtor);
		Object.defineProperty(ctor, 'super_', { value: superCtor, writable: true, configurable: true });
	};
	builtins['util/types'] = types;

	/* v8 — the facts libraries probe, never an engine. */
	builtins.v8 = {
		getHeapStatistics: () => ({ total_heap_size: 0, used_heap_size: 0, heap_size_limit: 4 * 1024 * 1024 * 1024, total_available_size: 4 * 1024 * 1024 * 1024 }),
		getHeapSpaceStatistics: () => [],
		setFlagsFromString() { },
		serialize: (value) => Buffer.from(JSON.stringify(value)),
		deserialize: (bytes) => JSON.parse(Buffer.from(bytes).toString()),
		cachedDataVersionTag: () => 0,
		startupSnapshot: { isBuildingSnapshot: () => false, addSerializeCallback() { }, addDeserializeCallback() { }, setDeserializeMainFunction() { } }
	};

	/* vm — evaluation in this realm (a sandboxed context is not modelled). */
	builtins.vm = {
		runInThisContext: (code) => (0, eval)(String(code)),
		runInNewContext: (code, sandbox = {}) => new Function(...Object.keys(sandbox), `return eval(${JSON.stringify(String(code))})`)(...Object.values(sandbox)),
		createContext: (sandbox = {}) => sandbox,
		isContext: () => true,
		Script: class Script {
			constructor(code) {
				this.code = String(code);
			}
			runInThisContext() {
				return (0, eval)(this.code);
			}
			runInNewContext(sandbox) {
				return builtins.vm.runInNewContext(this.code, sandbox);
			}
		}
	};

	/* tty / worker_threads / perf_hooks / async_hooks / diagnostics_channel — the
	 * single-threaded, non-terminal answers (stdout is the protocol, never a TTY). */
	builtins.tty = {
		isatty: () => false,
		ReadStream: function ReadStream() { },
		WriteStream: function WriteStream() { }
	};
	builtins.worker_threads = {
		isMainThread: true,
		parentPort: null,
		workerData: null,
		threadId: 0,
		resourceLimits: {},
		Worker: function Worker() {
			throw new Error('worker threads are not available in the ggs-node runtime');
		},
		get MessageChannel() { return globalThis.MessageChannel; },
		get MessagePort() { return globalThis.MessagePort; }
	};
	(() => {
		const perfEntries = [];
		const observers = new Set();
		const notifyObservers = (entry) => {
			for (const obs of [...observers]) {
				if (obs.__types.includes(entry.entryType)) {
					const list = {
						getEntries: () => [entry],
						getEntriesByName: (n, t) => (entry.name === n && (!t || entry.entryType === t) ? [entry] : []),
						getEntriesByType: (t) => (entry.entryType === t ? [entry] : [])
					};
					try { obs.__cb(list, obs); } catch {}
				}
			}
		};
		const perf = globalThis.performance;
		perf.mark = (name, options = {}) => {
			const startTime = typeof options?.startTime === 'number' ? options.startTime : perf.now();
			const entry = { name: String(name), entryType: 'mark', startTime, duration: 0, detail: options?.detail ?? null };
			perfEntries.push(entry);
			notifyObservers(entry);
			return entry;
		};
		perf.measure = (name, startOrOptions, endMark) => {
			let startTime = 0;
			let endTime = perf.now();
			let detail = null;
			const findMark = (m) => {
				if (typeof m === 'number') return m;
				for (let i = perfEntries.length - 1; i >= 0; i--) {
					if (perfEntries[i].entryType === 'mark' && perfEntries[i].name === m) return perfEntries[i].startTime;
				}
				return 0;
			};
			if (startOrOptions && typeof startOrOptions === 'object') {
				detail = startOrOptions.detail ?? null;
				if (startOrOptions.start !== undefined) startTime = findMark(startOrOptions.start);
				if (startOrOptions.end !== undefined) endTime = findMark(startOrOptions.end);
				else if (typeof startOrOptions.duration === 'number') endTime = startTime + startOrOptions.duration;
			} else {
				if (startOrOptions !== undefined) startTime = findMark(startOrOptions);
				if (endMark !== undefined) endTime = findMark(endMark);
			}
			const entry = { name: String(name), entryType: 'measure', startTime, duration: endTime - startTime, detail };
			perfEntries.push(entry);
			notifyObservers(entry);
			return entry;
		};
		perf.getEntries = () => [...perfEntries];
		perf.getEntriesByName = (name, type) => perfEntries.filter((e) => e.name === name && (!type || e.entryType === type));
		perf.getEntriesByType = (type) => perfEntries.filter((e) => e.entryType === type);
		perf.clearMarks = (name) => {
			for (let i = perfEntries.length - 1; i >= 0; i--) {
				if (perfEntries[i].entryType === 'mark' && (name === undefined || perfEntries[i].name === name)) perfEntries.splice(i, 1);
			}
		};
		perf.clearMeasures = (name) => {
			for (let i = perfEntries.length - 1; i >= 0; i--) {
				if (perfEntries[i].entryType === 'measure' && (name === undefined || perfEntries[i].name === name)) perfEntries.splice(i, 1);
			}
		};
		perf.timerify = (fn) => function (...args) {
			const t0 = perf.now();
			try { return fn.apply(this, args); }
			finally {
				const entry = { name: fn.name || 'anonymous', entryType: 'function', startTime: t0, duration: perf.now() - t0 };
				perfEntries.push(entry);
				notifyObservers(entry);
			}
		};
		class PerformanceObserver {
			constructor(cb) {
				if (typeof cb !== 'function') throw new TypeError('PerformanceObserver callback must be a function');
				this.__cb = cb;
				this.__types = [];
			}
			observe(options = {}) {
				this.__types = options.entryTypes ? [...options.entryTypes] : (options.type ? [options.type] : []);
				observers.add(this);
			}
			disconnect() { observers.delete(this); }
			takeRecords() { return []; }
			static supportedEntryTypes = ['mark', 'measure', 'function', 'gc', 'node'];
		}
		const monitorEventLoopDelay = () => ({
			enable() { return true; },
			disable() { return true; },
			reset() {},
			percentile: () => 0,
			min: 0, max: 0, mean: 0, stddev: 0, exceeds: 0, count: 0
		});
		builtins.perf_hooks = {
			performance: perf,
			PerformanceObserver,
			monitorEventLoopDelay,
			constants: { NODE_PERFORMANCE_GC_MAJOR: 1, NODE_PERFORMANCE_GC_MINOR: 2, NODE_PERFORMANCE_GC_INCREMENTAL: 4, NODE_PERFORMANCE_GC_WEAKCB: 8 }
		};
	})();
	(() => {
		const alsInstances = new Set();
		let activeAlsCount = 0;
		let asyncPatched = false;
		const captureSnapshot = () => {
			if (activeAlsCount === 0) return null;
			const snap = [];
			for (const inst of alsInstances) {
				if (inst.__hasStore) snap.push([inst, inst.__store]);
			}
			return snap.length > 0 ? snap : null;
		};
		const runWithSnapshot = (snap, fn, thisArg, args) => {
			if (!snap) return fn.apply(thisArg, args);
			const prev = snap.map(([inst]) => [inst, inst.__hasStore, inst.__store]);
			for (const [inst, val] of snap) {
				if (!inst.__hasStore) activeAlsCount += 1;
				inst.__hasStore = true;
				inst.__store = val;
			}
			try {
				return fn.apply(thisArg, args);
			} finally {
				for (const [inst, had, val] of prev) {
					if (inst.__hasStore && !had) activeAlsCount -= 1;
					else if (!inst.__hasStore && had) activeAlsCount += 1;
					inst.__hasStore = had;
					inst.__store = val;
				}
			}
		};
		const wrapFn = (fn) => {
			if (typeof fn !== 'function' || activeAlsCount === 0) return fn;
			const snap = captureSnapshot();
			if (!snap) return fn;
			return function (...args) {
				return runWithSnapshot(snap, fn, this, args);
			};
		};
		const ensureAsyncPatched = () => {
			if (asyncPatched) return;
			asyncPatched = true;
			const origThen = Promise.prototype.then;
			Promise.prototype.then = function (onFulfilled, onRejected) {
				if (activeAlsCount === 0) return origThen.call(this, onFulfilled, onRejected);
				return origThen.call(this, wrapFn(onFulfilled), wrapFn(onRejected));
			};
			const origSetTimeout = globalThis.setTimeout;
			globalThis.setTimeout = (fn, ms, ...args) => origSetTimeout(wrapFn(fn), ms, ...args);
			const origSetInterval = globalThis.setInterval;
			globalThis.setInterval = (fn, ms, ...args) => origSetInterval(wrapFn(fn), ms, ...args);
			const origSetImmediate = globalThis.setImmediate;
			globalThis.setImmediate = (fn, ...args) => origSetImmediate(wrapFn(fn), ...args);
			const origQueueMicrotask = globalThis.queueMicrotask;
			globalThis.queueMicrotask = (fn) => origQueueMicrotask(wrapFn(fn));
			const origNextTick = process.nextTick;
			process.nextTick = (fn, ...args) => origNextTick(wrapFn(fn), ...args);
		};
		class AsyncLocalStorage {
			constructor() {
				this.__store = undefined;
				this.__hasStore = false;
				alsInstances.add(this);
			}
			getStore() { return this.__hasStore ? this.__store : undefined; }
			run(store, fn, ...args) {
				ensureAsyncPatched();
				const prevHas = this.__hasStore;
				const prevVal = this.__store;
				if (!prevHas) activeAlsCount += 1;
				this.__hasStore = true;
				this.__store = store;
				try { return fn(...args); }
				finally {
					if (!prevHas) activeAlsCount -= 1;
					this.__hasStore = prevHas;
					this.__store = prevVal;
				}
			}
			enterWith(store) {
				ensureAsyncPatched();
				if (!this.__hasStore) activeAlsCount += 1;
				this.__hasStore = true;
				this.__store = store;
			}
			exit(fn, ...args) {
				const prevHas = this.__hasStore;
				const prevVal = this.__store;
				if (prevHas) activeAlsCount -= 1;
				this.__hasStore = false;
				this.__store = undefined;
				try { return fn(...args); }
				finally {
					if (prevHas) activeAlsCount += 1;
					this.__hasStore = prevHas;
					this.__store = prevVal;
				}
			}
			disable() {
				if (this.__hasStore) activeAlsCount -= 1;
				this.__hasStore = false;
				this.__store = undefined;
			}
			static bind(fn) { ensureAsyncPatched(); return wrapFn(fn); }
			static snapshot() {
				ensureAsyncPatched();
				const snap = captureSnapshot();
				return (fn, ...args) => runWithSnapshot(snap, fn, undefined, args);
			}
		}
		class AsyncResource {
			constructor(type) {
				this.type = String(type ?? 'AsyncResource');
				this.__snap = captureSnapshot();
			}
			runInAsyncScope(fn, thisArg, ...args) { return runWithSnapshot(this.__snap, fn, thisArg, args); }
			bind(fn, thisArg) {
				const self = this;
				return function (...args) { return self.runInAsyncScope(fn, thisArg ?? this, ...args); };
			}
			static bind(fn, _type, thisArg) { return new AsyncResource(_type).bind(fn, thisArg); }
			asyncId() { return 1; }
			triggerAsyncId() { return 0; }
			emitDestroy() { return this; }
		}
		builtins.async_hooks = {
			AsyncLocalStorage,
			AsyncResource,
			createHook: () => ({ enable() { return this; }, disable() { return this; } }),
			executionAsyncId: () => 1,
			triggerAsyncId: () => 0,
			executionAsyncResource: () => ({})
		};
	})();
	const diagChannels = new Map();
	class DiagnosticsChannel {
		constructor(name) { this.name = name; this._subscribers = new Set(); this._stores = []; }
		get hasSubscribers() { return this._subscribers.size > 0; }
		subscribe(fn) { if (typeof fn === 'function') this._subscribers.add(fn); }
		unsubscribe(fn) { return this._subscribers.delete(fn); }
		publish(message) { for (const fn of [...this._subscribers]) fn(message, this.name); }
		bindStore(store, transform) { this._stores.push({ store, transform }); }
		unbindStore(store) {
			const i = this._stores.findIndex((s) => s.store === store);
			if (i !== -1) { this._stores.splice(i, 1); return true; }
			return false;
		}
		runStores(context, fn, thisArg, ...args) {
			let run = () => fn.apply(thisArg, args);
			for (let i = this._stores.length - 1; i >= 0; i--) {
				const { store, transform } = this._stores[i];
				const next = run;
				run = () => store.run(transform ? transform(context) : context, next);
			}
			return run();
		}
	}
	const channel = (name) => {
		let ch = diagChannels.get(name);
		if (!ch) { ch = new DiagnosticsChannel(name); diagChannels.set(name, ch); }
		return ch;
	};
	builtins.diagnostics_channel = {
		Channel: DiagnosticsChannel,
		channel,
		hasSubscribers: (name) => Boolean(diagChannels.get(name)?.hasSubscribers),
		subscribe: (name, fn) => channel(name).subscribe(fn),
		unsubscribe: (name, fn) => Boolean(diagChannels.get(name)?.unsubscribe(fn)),
		tracingChannel: (name) => {
			const base = typeof name === 'string' ? name : (name?.name ?? 'tracing');
			const tc = {
				start: channel(`tracing:${base}:start`),
				end: channel(`tracing:${base}:end`),
				asyncStart: channel(`tracing:${base}:asyncStart`),
				asyncEnd: channel(`tracing:${base}:asyncEnd`),
				error: channel(`tracing:${base}:error`),
				get hasSubscribers() { return tc.start.hasSubscribers || tc.end.hasSubscribers || tc.asyncStart.hasSubscribers || tc.asyncEnd.hasSubscribers || tc.error.hasSubscribers; },
				subscribe(subs) { for (const k of ['start', 'end', 'asyncStart', 'asyncEnd', 'error']) if (subs?.[k]) tc[k].subscribe(subs[k]); },
				unsubscribe(subs) { let ok = true; for (const k of ['start', 'end', 'asyncStart', 'asyncEnd', 'error']) if (subs?.[k]) ok = tc[k].unsubscribe(subs[k]) && ok; return ok; },
				traceSync(fn, ctx = {}, thisArg, ...args) {
					tc.start.publish(ctx);
					try { const r = fn.apply(thisArg, args); ctx.result = r; return r; }
					catch (err) { ctx.error = err; tc.error.publish(ctx); throw err; }
					finally { tc.end.publish(ctx); }
				},
				tracePromise(fn, ctx = {}, thisArg, ...args) {
					tc.start.publish(ctx);
					let p;
					try { p = fn.apply(thisArg, args); }
					catch (err) { ctx.error = err; tc.error.publish(ctx); tc.end.publish(ctx); throw err; }
					tc.end.publish(ctx);
					return Promise.resolve(p).then(
						(r) => { ctx.result = r; tc.asyncStart.publish(ctx); tc.asyncEnd.publish(ctx); return r; },
						(err) => { ctx.error = err; tc.error.publish(ctx); tc.asyncStart.publish(ctx); tc.asyncEnd.publish(ctx); throw err; }
					);
				}
			};
			return tc;
		}
	};

	/* string_decoder — multi-byte sequences split across chunks are held back. */
	class StringDecoder {
		constructor(encoding = 'utf8') {
			this.encoding = String(encoding).toLowerCase().replace('-', '');
			this.pending = new Uint8Array(0);
		}
		write(chunk) {
			if (typeof chunk === 'string') return chunk;
			const incoming = ArrayBuffer.isView(chunk) ? new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength) : new Uint8Array(chunk);
			if (this.encoding !== 'utf8') return Buffer.from(incoming).toString(this.encoding);
			const bytes = new Uint8Array(this.pending.length + incoming.length);
			bytes.set(this.pending);
			bytes.set(incoming, this.pending.length);
			// Hold back an incomplete trailing sequence (at most 3 bytes).
			let cut = bytes.length;
			for (let back = 1; back <= Math.min(3, bytes.length); back += 1) {
				const byte = bytes[bytes.length - back];
				if ((byte & 0xc0) === 0x80) continue;
				const need = byte >= 0xf0 ? 4 : byte >= 0xe0 ? 3 : byte >= 0xc0 ? 2 : 1;
				if (need > back) cut = bytes.length - back;
				break;
			}
			this.pending = bytes.slice(cut);
			return __ggsUtf8Decode(bytes.subarray(0, cut));
		}
		end(chunk) {
			const head = chunk === undefined ? '' : this.write(chunk);
			const rest = this.pending.length > 0 ? __ggsUtf8Decode(this.pending) : '';
			this.pending = new Uint8Array(0);
			return head + rest;
		}
	}
	builtins.string_decoder = { StringDecoder };

	/* querystring — the classic form codec. */
	const qsEscape = (text) => encodeURIComponent(text);
	const qsUnescape = (text) => {
		try {
			return decodeURIComponent(text.replace(/\+/g, ' '));
		} catch {
			return text;
		}
	};
	builtins.querystring = {
		escape: qsEscape,
		unescape: qsUnescape,
		parse(text, sep = '&', eq = '=') {
			const out = {};
			for (const pair of String(text ?? '').split(sep)) {
				if (!pair) continue;
				const at = pair.indexOf(eq);
				const k = qsUnescape(at < 0 ? pair : pair.slice(0, at));
				const v = at < 0 ? '' : qsUnescape(pair.slice(at + eq.length));
				if (k in out) out[k] = [].concat(out[k], v);
				else out[k] = v;
			}
			return out;
		},
		stringify(object, sep = '&', eq = '=') {
			return Object.entries(object ?? {})
				.flatMap(([k, v]) => (Array.isArray(v) ? v : [v]).map((item) => qsEscape(k) + eq + qsEscape(item ?? '')))
				.join(sep);
		}
	};
	builtins.querystring.decode = builtins.querystring.parse;
	builtins.querystring.encode = builtins.querystring.stringify;

	/* timers/promises */
	builtins['timers/promises'] = {
		setTimeout: (ms, value) => new Promise((resolve) => setTimeout(() => resolve(value), ms)),
		setImmediate: (value) => new Promise((resolve) => setImmediate(() => resolve(value))),
		async *setInterval(ms, value) {
			while (true) {
				await new Promise((resolve) => setTimeout(resolve, ms));
				yield value;
			}
		},
		scheduler: { wait: (ms) => new Promise((resolve) => setTimeout(resolve, ms)), yield: () => new Promise((resolve) => setImmediate(resolve)) }
	};

	/* net / tls / dns — the pure helpers real, the sockets an honest call-time throw
	 * (the same line `http` draws). */
	const noSockets = (name) => () => {
		throw new Error(`network sockets are not available in the ggs-node runtime (${name})`);
	};
	const isIPv4 = (text) => /^(25[0-5]|2[0-4]\d|1?\d?\d)(\.(25[0-5]|2[0-4]\d|1?\d?\d)){3}$/.test(String(text));
	const isIPv6 = (text) => /^[0-9a-fA-F:]+$/.test(String(text)) && String(text).includes(':');
	builtins.net = {
		isIP: (text) => (isIPv4(text) ? 4 : isIPv6(text) ? 6 : 0),
		isIPv4,
		isIPv6,
		// GGS-patch: BlockList (Node 18+; Kimi Code's chunks import it by name) over the
		// IPv4 range check — v6 entries compare textually, which covers the
		// allow-list/deny-list uses a chat extension puts one to.
		BlockList: class BlockList {
			constructor() { this.ranges = []; }
			addAddress(address, type) { this.addSubnet(address, type === 'IPv6' ? 128 : 32, type); }
			addSubnet(address, prefix, type) {
				const cidr = typeof address === 'string' && String(prefix) !== '' && !address.includes('/') ? `${address}/${prefix}` : String(address);
				const [network, bitsRaw] = cidr.split('/');
				const bits = Number(bitsRaw ?? (isIPv6(network) ? 128 : 32));
				this.ranges.push({ network, bits, v6: isIPv6(network) });
			}
			check(address) {
				for (const range of this.ranges) {
					if (range.v6 !== isIPv6(String(address))) continue;
					if (!range.v6) {
						const net = range.network.split('.').map(Number);
						const probe = String(address).split('.').map(Number);
						if (probe.length !== 4 || net.length !== 4) continue;
						const bits = Math.min(32, range.bits);
						const full = Math.floor(bits / 8);
						let match = true;
						for (let i = 0; i < full && match; i++) match = net[i] === probe[i];
						if (match && bits % 8 !== 0) {
							const mask = 0xff << (8 - bits % 8);
							match = (net[full] & mask) === (probe[full] & mask);
						}
						if (match) return true;
					} else if (range.network === String(address)) {
						return true;
					}
				}
				return false;
			}
		},
		connect: noSockets('net.connect'),
		createConnection: noSockets('net.createConnection'),
		createServer: noSockets('net.createServer'),
		Socket: function Socket() {
			throw new Error('network sockets are not available in the ggs-node runtime (net.Socket)');
		}
	};
	builtins.tls = { connect: noSockets('tls.connect'), createServer: noSockets('tls.createServer'), rootCertificates: [] };
	// GGS-patch: dns has a REAL implementation now (the `makeDns` assembly beside the
	// builtins table above — the native resolver `net.connect` uses); this late
	// no-socket placeholder would have overwritten it. The line stays only to keep the
	// diff honest: it is the leftover of the honest-throw era, superseded.
	if (!builtins.dns) builtins.dns = { lookup: noSockets('dns.lookup'), resolve: noSockets('dns.resolve'), promises: { lookup: noSockets('dns.promises.lookup') } };

	/* zlib — the compression transforms need a codec the runtime does not carry; every
	 * entry is an honest call-time throw, the constants real (a bundle that requires
	 * this module only touches it inside its own HTTP paths). */
	const noZlib = (name) => () => {
		throw new Error(`compression is not available in the ggs-node runtime (${name})`);
	};
	builtins.zlib = {
		createGzip: noZlib('zlib.createGzip'),
		createGunzip: noZlib('zlib.createGunzip'),
		createDeflate: noZlib('zlib.createDeflate'),
		createInflate: noZlib('zlib.createInflate'),
		createDeflateRaw: noZlib('zlib.createDeflateRaw'),
		createInflateRaw: noZlib('zlib.createInflateRaw'),
		createUnzip: noZlib('zlib.createUnzip'),
		createBrotliCompress: noZlib('zlib.createBrotliCompress'),
		createBrotliDecompress: noZlib('zlib.createBrotliDecompress'),
		gzip: noZlib('zlib.gzip'),
		gunzip: noZlib('zlib.gunzip'),
		deflate: noZlib('zlib.deflate'),
		inflate: noZlib('zlib.inflate'),
		gzipSync: noZlib('zlib.gzipSync'),
		gunzipSync: noZlib('zlib.gunzipSync'),
		deflateSync: noZlib('zlib.deflateSync'),
		inflateSync: noZlib('zlib.inflateSync'),
		crc32: noZlib('zlib.crc32'),
		constants: { Z_NO_COMPRESSION: 0, Z_BEST_SPEED: 1, Z_BEST_COMPRESSION: 9, Z_DEFAULT_COMPRESSION: -1, Z_DEFAULT_STRATEGY: 0 }
	};

	/* http2 is wired below after nativeRoutes + Duplex/http are defined. */

	/* constants — the historical `require('constants')` bag; the modules that really
	 * use constants (fs, os, crypto, zlib) carry their own. */
	builtins.constants = {};

	/* readline — line splitting over any readable emitter with prompt, write, pause/resume & question. */
	const makeReadline = (isPromises) => ({
		createInterface(options) {
			const opts = options && typeof options === 'object' && options.input !== undefined ? options : { input: options };
			const input = opts.input;
			const output = opts.output;
			const rl = new EventEmitter();
			let buffered = '';
			let closed = false;
			let paused = false;
			let promptStr = typeof opts.prompt === 'string' ? opts.prompt : '> ';
			const pendingLines = [];
			rl.line = '';
			rl.cursor = 0;
			const emitLine = (line) => {
				rl.line = '';
				rl.cursor = 0;
				rl.emit('line', line);
			};
			const flushLines = () => {
				while (!paused && pendingLines.length > 0 && !closed) {
					emitLine(pendingLines.shift());
				}
			};
			const close = () => {
				if (closed) return;
				closed = true;
				if (buffered.length > 0) {
					const tail = buffered;
					buffered = '';
					emitLine(tail);
				}
				rl.emit('close');
			};
			const onData = (chunk) => {
				if (closed) return;
				buffered += typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8');
				const [lines, rest] = __ggsSplitLines(buffered);
				buffered = rest;
				rl.line = buffered;
				rl.cursor = buffered.length;
				for (let i = 0; i < lines.length; i += 1) {
					if (paused) pendingLines.push(lines[i]);
					else emitLine(lines[i]);
				}
			};
			input && input.on && input.on('data', onData);
			input && input.on && input.on('end', close);
			input && input.on && input.on('close', close);
			rl.close = () => {
				input && input.removeListener && input.removeListener('data', onData);
				close();
			};
			rl.setPrompt = (prompt) => { promptStr = String(prompt ?? ''); };
			rl.getPrompt = () => promptStr;
			rl.prompt = () => {
				if (paused) rl.resume();
				if (output && typeof output.write === 'function' && promptStr) output.write(promptStr);
			};
			rl.question = (query, optionsOrCb, maybeCb) => {
				const cb = typeof optionsOrCb === 'function' ? optionsOrCb : maybeCb;
				if (output && typeof output.write === 'function' && query) output.write(String(query));
				if (isPromises || typeof cb !== 'function') {
					return new Promise((resolve) => rl.once('line', resolve));
				}
				rl.once('line', cb);
			};
			rl.pause = () => {
				if (!paused) {
					paused = true;
					input && input.pause && input.pause();
					rl.emit('pause');
				}
				return rl;
			};
			rl.resume = () => {
				if (paused) {
					paused = false;
					input && input.resume && input.resume();
					rl.emit('resume');
					flushLines();
				}
				return rl;
			};
			rl.write = (data, key) => {
				if (closed) return;
				if (paused) rl.resume();
				if (key && typeof key === 'object') {
					if (key.ctrl && key.name === 'c') { rl.emit('SIGINT'); return; }
					if (key.ctrl && key.name === 'd') { rl.close(); return; }
					if (key.name === 'return' || key.name === 'enter') { onData('\n'); return; }
				}
				if (data !== undefined && data !== null) onData(String(data));
			};
			rl[Symbol.asyncIterator] = async function* () {
				const lines = [];
				let wake = null;
				let done = false;
				rl.on('line', (line) => {
					lines.push(line);
					wake && wake();
				});
				rl.once('close', () => {
					done = true;
					wake && wake();
				});
				while (true) {
					if (lines.length > 0) {
						yield lines.shift();
						continue;
					}
					if (done) return;
					await new Promise((resolve) => (wake = resolve));
					wake = null;
				}
			};
			return rl;
		},
		clearLine: () => true,
		cursorTo: () => true,
		moveCursor: () => true,
		emitKeypressEvents() { }
	});
	builtins.readline = makeReadline(false);
	builtins['readline/promises'] = makeReadline(true);

	/* stream — Readable / Writable / Duplex / Transform / PassThrough with the behaviour
	 * packages lean on (the frame host's `nodeShims/stream.ts`, the same model): flowing
	 * reads, pipe, the `_write` callback protocol, `_transform`/`_flush`, object mode, async
	 * iteration, `Readable.from`, `finished` and `pipeline`. Backpressure is not modelled —
	 * every write reports it may continue. */
	const tick = (fn) => void Promise.resolve().then(fn);
	const toText = (chunk, encoding) => (typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString(encoding));
	class Readable extends EventEmitter {
		constructor(options = {}) {
			super();
			this.readable = true;
			this.readableEnded = false;
			this.destroyed = false;
			this.readableObjectMode = Boolean(options.objectMode ?? options.readableObjectMode);
			this.readableFlowing = null;
			this.__queue = [];
			this.__ended = false;
			this.__encoding = options.encoding;
			this.__reading = false;
			if (options.read) this._read = options.read;
			if (options.destroy) this._destroy = options.destroy;
			// Node's autoDestroy (the default since v14): a finished Readable destroys itself
			// after 'end', so 'close' follows — consumers wait on it (stdout collectors).
			this.__autoDestroy = options.autoDestroy !== false;
		}
		_read() { }
		push(chunk, encoding) {
			if (chunk === null) {
				this.__ended = true;
				this.__drain();
				return false;
			}
			if (typeof chunk === 'string' && !this.readableObjectMode && this.__encoding === undefined) chunk = Buffer.from(chunk, encoding);
			this.__queue.push(chunk);
			this.__drain();
			return true;
		}
		unshift(chunk) {
			this.__queue.unshift(chunk);
		}
		setEncoding(encoding) {
			this.__encoding = encoding;
			return this;
		}
		read() {
			if (this.__queue.length === 0) {
				this.__pull();
				return null;
			}
			return this.__decode(this.__queue.shift());
		}
		on(event, listener) {
			super.on(event, listener);
			this.__noteListener(event);
			return this;
		}
		addListener(event, listener) {
			return this.on(event, listener);
		}
		once(event, listener) {
			super.once(event, listener);
			this.__noteListener(event);
			return this;
		}
		__noteListener(event) {
			if (event === 'data' && this.readableFlowing !== false) this.resume();
			if (event === 'readable') tick(() => this.__pull());
		}
		pause() {
			this.readableFlowing = false;
			return this;
		}
		resume() {
			this.readableFlowing = true;
			tick(() => {
				this.__drain();
				this.__pull();
			});
			return this;
		}
		isPaused() {
			return this.readableFlowing === false;
		}
		pipe(destination, options) {
			const onDrain = () => this.resume();
			this.on('data', (chunk) => {
				if (destination.write(chunk) === false) {
					this.pause();
					destination.once && destination.once('drain', onDrain);
				}
			});
			if (!options || options.end !== false) this.once('end', () => void destination.end());
			destination.emit && destination.emit('pipe', this);
			return destination;
		}
		unpipe() {
			return this;
		}
		destroy(error) {
			if (this.destroyed) return this;
			this.destroyed = true;
			// Boa drops the `tick` a callback nested here closes over (the scheduled close
			// never ran — stdout collectors waiting on 'close' hung): the close is its own
			// method, reached through an explicit receiver.
			const stream = this;
			this._destroy(error ?? null, function (finalError) {
				stream.__emitClose(finalError);
			});
			return this;
		}
		__emitClose(finalError) {
			const stream = this;
			Promise.resolve().then(function () {
				if (finalError) stream.emit('error', finalError);
				stream.emit('close');
			});
		}
		_destroy(error, callback) {
			callback(error);
		}
		async *[Symbol.asyncIterator]() {
			const pending = [];
			let done = false;
			let failure = null;
			let wake = null;
			const notify = () => {
				if (wake) wake();
				wake = null;
			};
			this.on('data', (chunk) => {
				pending.push(chunk);
				notify();
			});
			this.once('end', () => {
				done = true;
				notify();
			});
			this.once('error', (error) => {
				failure = error;
				notify();
			});
			while (true) {
				if (pending.length > 0) {
					yield pending.shift();
					continue;
				}
				if (failure !== null) throw failure;
				if (done) return;
				await new Promise((resolve) => (wake = resolve));
			}
		}
		static from(iterable, options = {}) {
			const stream = new Readable({ objectMode: true, ...options });
			tick(async () => {
				try {
					if (typeof iterable === 'string' || ArrayBuffer.isView(iterable)) stream.push(iterable);
					else for await (const item of iterable) {
						if (stream.destroyed) return;
						stream.push(item);
					}
					if (!stream.destroyed) stream.push(null);
				} catch (error) {
					stream.destroy(error);
				}
			});
			return stream;
		}
		static fromWeb(readableStream, options = {}) {
			const stream = new Readable({ objectMode: false, ...options });
			const reader = readableStream.getReader();
			let pumping = false;
			stream._read = () => {
				if (pumping || stream.destroyed || stream.__ended) return;
				pumping = true;
				(async () => {
					try {
						while (!stream.destroyed && !stream.__ended) {
							const { value, done } = await reader.read();
							if (done) {
								stream.push(null);
								break;
							}
							if (value !== undefined && value !== null) {
								const chunk = Buffer.isBuffer(value)
									? value
									: ArrayBuffer.isView(value)
										? Buffer.from(value.buffer, value.byteOffset, value.byteLength)
										: value;
								stream.push(chunk);
							}
						}
					} catch (error) {
						stream.destroy(error);
					} finally {
						pumping = false;
					}
				})();
			};
			stream._destroy = (error, callback) => {
				Promise.resolve(reader.cancel(error)).then(() => callback(error), () => callback(error));
			};
			return stream;
		}
		__decode(chunk) {
			if (this.__encoding !== undefined && !this.readableObjectMode && typeof chunk !== 'string') return toText(chunk, this.__encoding);
			return chunk;
		}
		__drain() {
			if (this.readableFlowing === true) {
				while (this.__queue.length > 0 && this.readableFlowing === true) this.emit('data', this.__decode(this.__queue.shift()));
			} else if (this.__queue.length > 0 && this.listenerCount('readable') > 0) {
				this.emit('readable');
			}
			if (this.__ended && this.__queue.length === 0 && !this.readableEnded) {
				this.readableEnded = true;
				this.readable = false;
				tick(() => {
					this.emit('end');
					// A Duplex closes on its own terms (its write side may still be open).
					if (this.__autoDestroy && !this.__isWritable) this.destroy();
				});
			}
		}
		__pull() {
			if (this.__ended || this.__reading || this.destroyed) return;
			this.__reading = true;
			tick(() => {
				this.__reading = false;
				if (!this.__ended) this._read();
			});
		}
	}
	const writableMethods = {
		write(chunk, encoding, callback) {
			const done = typeof encoding === 'function' ? encoding : callback;
			const enc = typeof encoding === 'string' ? encoding : 'utf8';
			if (this.writableEnded) {
				const error = new Error('write after end');
				tick(() => (done ? done(error) : this.emit('error', error)));
				return false;
			}
			const chunkSize = this.writableObjectMode ? 1 : (chunk && typeof chunk.length === 'number' ? chunk.length : 1);
			this.writableLength += chunkSize;
			const belowWatermark = this.writableLength < this.writableHighWaterMark;
			if (!belowWatermark) this.writableNeedDrain = true;
			this.__pendingWrites += 1;
			this.__writeImpl(chunk, enc, (error) => {
				this.__pendingWrites -= 1;
				this.writableLength = Math.max(0, this.writableLength - chunkSize);
				if (error) this.emit('error', error);
				if (done) done(error ?? null);
				if (this.__pendingWrites === 0 && (this.writableNeedDrain || this.writableLength < this.writableHighWaterMark)) {
					this.writableNeedDrain = false;
					this.emit('drain');
				}
				if (this.writableEnded && this.__pendingWrites === 0) this.__finishOnce();
			});
			return belowWatermark;
		},
		end(chunk, encoding, callback) {
			const done = typeof chunk === 'function' ? chunk : typeof encoding === 'function' ? encoding : callback;
			if (chunk !== undefined && chunk !== null && typeof chunk !== 'function') this.write(chunk, typeof encoding === 'string' ? encoding : undefined);
			if (done) this.once('finish', done);
			this.writableEnded = true;
			if (this.__pendingWrites === 0) this.__finishOnce();
			return this;
		},
		cork() { },
		uncork() { },
		setDefaultEncoding() {
			return this;
		}
	};
	const installWritable = (target, options) => {
		target.writable = true;
		target.__isWritable = true;
		target.writableEnded = false;
		target.writableFinished = false;
		target.writableObjectMode = Boolean(options.objectMode ?? options.writableObjectMode);
		target.writableHighWaterMark = Number(options.highWaterMark ?? options.writableHighWaterMark ?? (target.writableObjectMode ? 16 : 16384));
		target.writableLength = 0;
		target.writableNeedDrain = false;
		target.__pendingWrites = 0;
		target.__writeImpl = (chunk, encoding, callback) => (options.write ? options.write.call(target, chunk, encoding, callback) : target._write(chunk, encoding, callback));
		const finalImpl = (callback) => (options.final ? options.final.call(target, callback) : target._final(callback));
		let finishing = false;
		target.__finishOnce = () => {
			if (finishing) return;
			finishing = true;
			finalImpl((error) => {
				if (error) {
					target.emit('error', error);
					return;
				}
				target.writableFinished = true;
				tick(() => {
					target.emit('finish');
					target.emit('close');
				});
			});
		};
	};
	class Writable extends EventEmitter {
		constructor(options = {}) {
			super();
			this.destroyed = false;
			installWritable(this, options);
		}
		_write(_chunk, _encoding, callback) {
			callback();
		}
		_final(callback) {
			callback();
		}
		destroy(error) {
			if (this.destroyed) return this;
			this.destroyed = true;
			tick(() => {
				if (error) this.emit('error', error);
				this.emit('close');
			});
			return this;
		}
	}
	Object.assign(Writable.prototype, writableMethods);
	class Duplex extends Readable {
		constructor(options = {}) {
			super(options);
			installWritable(this, options);
		}
		_write(_chunk, _encoding, callback) {
			callback();
		}
		_final(callback) {
			callback();
		}
	}
	Object.assign(Duplex.prototype, writableMethods);
	class Transform extends Duplex {
		constructor(options = {}) {
			super(options);
			if (options.transform) this._transform = options.transform;
			if (options.flush) this._flush = options.flush;
		}
		_transform(chunk, _encoding, callback) {
			callback(null, chunk);
		}
		_flush(callback) {
			callback();
		}
		_write(chunk, encoding, callback) {
			this._transform(chunk, encoding, (error, data) => {
				if (data !== undefined && data !== null) this.push(data);
				callback(error ?? null);
			});
		}
		_final(callback) {
			this._flush((error, data) => {
				if (data !== undefined && data !== null) this.push(data);
				this.push(null);
				callback(error ?? null);
			});
		}
	}
	class PassThrough extends Transform { }
	const finished = (stream, options, callback) => {
		const done = typeof options === 'function' ? options : callback;
		let called = false;
		const once = (error) => {
			if (called) return;
			called = true;
			done(error);
		};
		stream.once('end', () => once());
		stream.once('finish', () => once());
		stream.once('error', (error) => once(error));
		return () => undefined;
	};
	const pipeline = (...streams) => {
		const callback = typeof streams[streams.length - 1] === 'function' ? streams.pop() : undefined;
		const rawList = Array.isArray(streams[0]) ? streams[0] : streams;
		const list = rawList.map((entry, index) => {
			if (entry && typeof entry.pipe === 'function') return entry;
			if (entry && (typeof entry.write === 'function' || typeof entry.end === 'function') && index === rawList.length - 1) return entry;
			if (entry && (typeof entry[Symbol.asyncIterator] === 'function' || typeof entry[Symbol.iterator] === 'function')) {
				return Readable.from(entry);
			}
			return entry;
		});
		for (let at = 0; at < list.length - 1; at += 1) list[at].pipe(list[at + 1]);
		const last = list[list.length - 1];
		let failed = false;
		const fail = (error) => {
			if (failed) return;
			failed = true;
			for (const stream of list) {
				if (stream && typeof stream.destroy === 'function') stream.destroy();
			}
			if (callback) callback(error);
		};
		for (const stream of list) {
			if (stream && typeof stream.once === 'function') stream.once('error', fail);
		}
		finished(last, (error) => {
			if (!failed && callback) callback(error);
		});
		return last;
	};
	const streamPromises = {
		finished: (stream) => new Promise((resolve, reject) => finished(stream, (error) => (error ? reject(error) : resolve()))),
		pipeline: (...streams) => new Promise((resolve, reject) => pipeline(...streams, (error) => (error ? reject(error) : resolve())))
	};
	function Stream(options) {
		EventEmitter.call(this, options);
	}
	Object.setPrototypeOf(Stream.prototype, EventEmitter.prototype);
	Object.setPrototypeOf(Stream, EventEmitter);
	Object.assign(Stream, { Stream, Readable, Writable, Duplex, Transform, PassThrough, finished, pipeline, promises: streamPromises });
	builtins.stream = Stream;
	builtins['stream/promises'] = streamPromises;

	/* ---------- net / http / https / fetch over real sockets (builtins/net.rs) ----------
	 * Real TCP: a listener's accept thread and each socket's reader and writer threads
	 * report through `__ggsNativeEvent(id, event, data, bytes)`, routed here by id. The
	 * http server is HTTP/1.1 over those sockets — keep-alive, chunked bodies, `upgrade`
	 * handed to the owner with the raw socket (what `ws` builds a WebSocket server on).
	 * The client side (`http(s).request`, `fetch`) rides the native ureq client: TLS and
	 * the system proxy included, the body streamed as it arrives. */
	const nativeRoutes = new Map();
	globalThis.__ggsNativeEvent = (id, event, data, bytes) => {
		const route = nativeRoutes.get(id) ?? globalThis.__ggsFsWatchers?.get(id);
		if (route) route(event, data, bytes);
	};
	const netError = (info) => Object.assign(new Error(info?.message ?? 'socket error'), { code: info?.code ?? 'EIO', syscall: info?.syscall, errno: -1 });
	const nativeThrow = (error) => {
		// `listen` throws "CODE|message" (see net.rs) — back into a Node-shaped error.
		const text = String(error?.message ?? error);
		const bar = text.indexOf('|');
		return bar > 0 ? netError({ code: text.slice(0, bar), message: text.slice(bar + 1) }) : netError({ message: text });
	};
	const toBytes = (chunk, encoding) => {
		if (typeof chunk === 'string') return Buffer.from(chunk, encoding || 'utf8');
		if (chunk instanceof ArrayBuffer) return new Uint8Array(chunk);
		if (ArrayBuffer.isView(chunk)) return new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
		return Buffer.from(String(chunk));
	};

	class Socket extends Duplex {
		constructor(options = {}) {
			super({});
			this.__id = null;
			this.__closedOnce = false;
			this.__timeoutMs = 0;
			this.__timer = null;
			this.connecting = false;
			this.pending = true;
			this.allowHalfOpen = Boolean(options.allowHalfOpen);
			this.bytesRead = 0;
			this.bytesWritten = 0;
			this.remoteAddress = undefined;
			this.remotePort = undefined;
			this.remoteFamily = undefined;
			this.localAddress = undefined;
			this.localPort = undefined;
			// A socket's finish is its half-close, never its close: close comes from the
			// reader thread once the connection is really gone.
			this.__finishOnce = () => {
				if (this.writableFinished) return;
				this._final(() => {
					this.writableFinished = true;
					tick(() => this.emit('finish'));
				});
			};
		}
		get readyState() {
			if (this.connecting) return 'opening';
			if (this.readable && this.writable && !this.writableEnded) return 'open';
			if (this.readable) return 'readOnly';
			return this.writable && !this.writableEnded ? 'writeOnly' : 'closed';
		}
		__attach(id, info) {
			this.__id = id;
			this.__endpoints(info);
			this.pending = false;
			nativeRoutes.set(id, (event, data, bytes) => this.__onNative(event, data, bytes));
		}
		__endpoints(info) {
			if (!info) return;
			for (const name of ['remoteAddress', 'remotePort', 'remoteFamily', 'localAddress', 'localPort']) {
				if (info[name] !== undefined && info[name] !== null) this[name] = info[name];
			}
		}
		__onNative(event, data, bytes) {
			switch (event) {
				case 'connect':
					this.connecting = false;
					this.pending = false;
					this.__endpoints(data);
					this.__touch();
					this.emit('connect');
					this.emit('ready');
					break;
				case 'data':
					this.bytesRead += bytes.length;
					this.__touch();
					this.push(bytes);
					break;
				case 'end':
					this.push(null);
					if (!this.allowHalfOpen && !this.writableEnded) this.end();
					break;
				case 'error':
					this.destroy(netError(data));
					break;
				case 'close':
					nativeRoutes.delete(this.__id);
					this.__closed(Boolean(data?.hadError));
					break;
			}
		}
		__closed(hadError) {
			if (this.__closedOnce) return;
			this.__closedOnce = true;
			this.destroyed = true;
			this.readable = false;
			this.writable = false;
			this.__clearTimer();
			tick(() => this.emit('close', hadError));
		}
		connect(...args) {
			let options = {};
			let listener;
			if (typeof args[0] === 'object' && args[0] !== null) {
				options = args[0];
				listener = args[1];
			} else {
				options = { port: args[0], host: typeof args[1] === 'string' ? args[1] : undefined };
				listener = typeof args[1] === 'function' ? args[1] : args[2];
			}
			if (typeof listener === 'function') this.once('connect', listener);
			if (options.path !== undefined) {
				tick(() => this.destroy(netError({ code: 'ENOTSUP', message: `connect ENOTSUP ${options.path}: IPC sockets are not available in the ggs-node runtime` })));
				return this;
			}
			this.connecting = true;
			if (options.timeout) this.setTimeout(options.timeout);
			const id = __ggsNetConnect(String(options.host ?? 'localhost'), Number(options.port));
			this.__attach(id, null);
			this.pending = true;
			return this;
		}
		_write(chunk, encoding, callback) {
			if (this.destroyed) return callback(netError({ code: 'EPIPE', message: 'This socket has been ended by the other party' }));
			const bytes = toBytes(chunk, encoding);
			this.bytesWritten += bytes.length;
			this.__touch();
			if (this.__id !== null) __ggsNetWrite(this.__id, bytes);
			callback();
		}
		_final(callback) {
			if (this.__id !== null) __ggsNetEnd(this.__id);
			callback();
		}
		destroy(error) {
			if (this.destroyed) return this;
			this.destroyed = true;
			const attached = this.__id !== null;
			if (attached) __ggsNetDestroy(this.__id);
			if (error) tick(() => this.emit('error', error));
			// A connected socket's reader reports the close; one that never got a
			// connection (or is still dialing) closes here.
			if (!attached || this.connecting) {
				if (attached) nativeRoutes.delete(this.__id);
				this.__closed(Boolean(error));
			}
			return this;
		}
		destroySoon() {
			this.end();
		}
		resetAndDestroy() {
			return this.destroy();
		}
		setNoDelay(flag = true) {
			if (this.__id !== null) __ggsNetSetNoDelay(this.__id, Boolean(flag));
			return this;
		}
		setKeepAlive() {
			return this;
		}
		setTimeout(ms, callback) {
			this.__timeoutMs = Number(ms) || 0;
			if (typeof callback === 'function') {
				if (this.__timeoutMs === 0) this.removeListener('timeout', callback);
				else this.once('timeout', callback);
			}
			this.__touch();
			return this;
		}
		__clearTimer() {
			if (this.__timer !== null) clearTimeout(this.__timer);
			this.__timer = null;
		}
		__touch() {
			this.__clearTimer();
			if (this.__timeoutMs > 0 && !this.destroyed) this.__timer = setTimeout(() => this.emit('timeout'), this.__timeoutMs);
		}
		address() {
			return this.localPort === undefined ? {} : { address: this.localAddress, family: this.remoteFamily ?? 'IPv4', port: this.localPort };
		}
		ref() {
			return this;
		}
		unref() {
			return this;
		}
	}

	class Server extends EventEmitter {
		constructor(options, listener) {
			super();
			if (typeof options === 'function') listener = options;
			if (typeof listener === 'function') this.on('connection', listener);
			this.__id = null;
			this.__address = null;
			this.__sockets = new Set();
			this.maxConnections = undefined;
		}
		get listening() {
			return this.__id !== null;
		}
		listen(...args) {
			let port = 0;
			let host;
			let callback = typeof args[args.length - 1] === 'function' ? args.pop() : undefined;
			if (typeof args[0] === 'object' && args[0] !== null) {
				port = args[0].port ?? 0;
				host = args[0].host;
				if (args[0].path !== undefined) {
					tick(() => this.emit('error', netError({ code: 'ENOTSUP', message: `listen ENOTSUP ${args[0].path}: IPC servers are not available in the ggs-node runtime` })));
					return this;
				}
			} else if (typeof args[0] === 'string' && !/^\d+$/.test(args[0])) {
				tick(() => this.emit('error', netError({ code: 'ENOTSUP', message: `listen ENOTSUP ${args[0]}: IPC servers are not available in the ggs-node runtime` })));
				return this;
			} else {
				port = args[0] ?? 0;
				if (typeof args[1] === 'string') host = args[1];
			}
			if (callback) this.once('listening', callback);
			let info;
			try {
				info = __ggsNetListen(host === undefined ? '0.0.0.0' : String(host), Number(port) || 0);
			} catch (error) {
				tick(() => this.emit('error', nativeThrow(error)));
				return this;
			}
			this.__id = info.id;
			this.__address = { address: info.address, family: info.family, port: info.port };
			nativeRoutes.set(info.id, (event, data) => {
				if (event !== 'connection') return;
				const socket = new Socket();
				socket.__attach(data.socket, data);
				this.__sockets.add(socket);
				socket.once('close', () => this.__sockets.delete(socket));
				this.emit('connection', socket);
			});
			tick(() => this.emit('listening'));
			return this;
		}
		address() {
			return this.__address;
		}
		close(callback) {
			if (this.__id === null) {
				if (typeof callback === 'function') tick(() => callback(Object.assign(new Error('Server is not running.'), { code: 'ERR_SERVER_NOT_RUNNING' })));
				return this;
			}
			nativeRoutes.delete(this.__id);
			__ggsNetCloseServer(this.__id);
			this.__id = null;
			if (typeof callback === 'function') this.once('close', callback);
			tick(() => this.emit('close'));
			return this;
		}
		getConnections(callback) {
			tick(() => callback(null, this.__sockets.size));
			return this;
		}
		ref() {
			return this;
		}
		unref() {
			return this;
		}
	}

	const net = builtins.net;
	const createConnection = (...args) => new Socket(typeof args[0] === 'object' && args[0] !== null ? args[0] : {}).connect(...args);
	Object.assign(net, {
		Socket,
		Stream: Socket,
		Server,
		createServer: (options, listener) => new Server(options, listener),
		connect: createConnection,
		createConnection
	});

	/* http — the server over net.Server; the client over the native request. */
	const STATUS_CODES = {
		100: 'Continue', 101: 'Switching Protocols', 200: 'OK', 201: 'Created', 202: 'Accepted', 204: 'No Content',
		206: 'Partial Content', 301: 'Moved Permanently', 302: 'Found', 303: 'See Other', 304: 'Not Modified',
		307: 'Temporary Redirect', 308: 'Permanent Redirect', 400: 'Bad Request', 401: 'Unauthorized', 403: 'Forbidden',
		404: 'Not Found', 405: 'Method Not Allowed', 406: 'Not Acceptable', 408: 'Request Timeout', 409: 'Conflict',
		410: 'Gone', 411: 'Length Required', 413: 'Payload Too Large', 415: 'Unsupported Media Type', 426: 'Upgrade Required',
		429: 'Too Many Requests', 500: 'Internal Server Error', 501: 'Not Implemented', 502: 'Bad Gateway',
		503: 'Service Unavailable', 504: 'Gateway Timeout'
	};
	const METHODS = ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'PATCH', 'POST', 'PUT', 'CONNECT', 'TRACE'];
	/** Raw header pairs → Node's `headers` object: lower-cased names, `set-cookie` an
	 *  array, other repeats joined with ", ". */
	const headerObject = (pairs) => {
		const headers = {};
		for (const [rawName, value] of pairs) {
			const name = rawName.toLowerCase();
			if (name === 'set-cookie') (headers[name] ??= []).push(value);
			else if (headers[name] === undefined) headers[name] = value;
			else headers[name] += ', ' + value;
		}
		return headers;
	};

	class IncomingMessage extends Readable {
		constructor(socket) {
			super({});
			this.socket = socket;
			this.connection = socket;
			this.headers = {};
			this.rawHeaders = [];
			this.trailers = {};
			this.rawTrailers = [];
			this.method = undefined;
			this.url = '';
			this.statusCode = undefined;
			this.statusMessage = undefined;
			this.httpVersion = '1.1';
			this.httpVersionMajor = 1;
			this.httpVersionMinor = 1;
			this.complete = false;
			this.aborted = false;
		}
		setTimeout(ms, callback) {
			this.socket?.setTimeout?.(ms, callback);
			return this;
		}
	}

	/** Find `\r\n\r\n` (or `\r\n` when `double` is false) in `bytes` from `from`. */
	const findBreak = (bytes, from, double) => __ggsFindCrlf(bytes, from, Boolean(double));
	const joinBytes = (a, b) => {
		if (a.length === 0) return b;
		const out = new Buffer(a.length + b.length);
		out.set(a, 0);
		out.set(b, a.length);
		return out;
	};

	class ServerResponse extends Writable {
		constructor(req, socket, keepAlive) {
			super({});
			this.req = req;
			this.socket = socket;
			this.connection = socket;
			this.statusCode = 200;
			this.statusMessage = undefined;
			this.headersSent = false;
			this.finished = false;
			this.sendDate = true;
			this.__headers = new Map();
			this.__keepAlive = keepAlive;
			this.__chunked = false;
			this.__noBody = false;
		}
		setHeader(name, value) {
			if (this.headersSent) throw Object.assign(new Error('Cannot set headers after they are sent to the client'), { code: 'ERR_HTTP_HEADERS_SENT' });
			this.__headers.set(String(name).toLowerCase(), [String(name), value]);
			return this;
		}
		appendHeader(name, value) {
			const current = this.getHeader(name);
			if (current === undefined) return this.setHeader(name, value);
			return this.setHeader(name, [].concat(current, value));
		}
		getHeader(name) {
			return this.__headers.get(String(name).toLowerCase())?.[1];
		}
		getHeaders() {
			const out = {};
			for (const [key, [, value]] of this.__headers) out[key] = value;
			return out;
		}
		getHeaderNames() {
			return [...this.__headers.keys()];
		}
		hasHeader(name) {
			return this.__headers.has(String(name).toLowerCase());
		}
		removeHeader(name) {
			this.__headers.delete(String(name).toLowerCase());
		}
		writeHead(status, message, headers) {
			if (typeof message !== 'string') {
				headers = message;
				message = undefined;
			}
			this.statusCode = Number(status);
			if (message !== undefined) this.statusMessage = message;
			if (Array.isArray(headers)) {
				if (Array.isArray(headers[0])) for (const [name, value] of headers) this.setHeader(name, value);
				else for (let at = 0; at + 1 < headers.length; at += 2) this.setHeader(headers[at], headers[at + 1]);
			} else if (headers) {
				for (const [name, value] of Object.entries(headers)) if (value !== undefined) this.setHeader(name, value);
			}
			this.__sendHead();
			return this;
		}
		flushHeaders() {
			this.__sendHead();
		}
		writeContinue() {
			this.socket.write('HTTP/1.1 100 Continue\r\n\r\n', 'latin1');
		}
		addTrailers() { }
		setTimeout(ms, callback) {
			this.socket?.setTimeout?.(ms, callback);
			return this;
		}
		__sendHead(bodyLength) {
			if (this.headersSent) return;
			this.headersSent = true;
			const headers = this.__headers;
			const status = this.statusCode;
			const noBody = status === 204 || status === 304 || (status >= 100 && status < 200);
			if (this.sendDate && !headers.has('date')) headers.set('date', ['Date', new Date().toUTCString()]);
			const encoding = String(headers.get('transfer-encoding')?.[1] ?? '');
			if (/chunked/i.test(encoding)) this.__chunked = true;
			else if (!noBody && !headers.has('content-length')) {
				if (bodyLength !== undefined) headers.set('content-length', ['Content-Length', String(bodyLength)]);
				else {
					headers.set('transfer-encoding', ['Transfer-Encoding', 'chunked']);
					this.__chunked = true;
				}
			}
			const connection = headers.get('connection')?.[1];
			if (connection === undefined) {
				if (status !== 101) headers.set('connection', ['Connection', this.__keepAlive ? 'keep-alive' : 'close']);
			} else if (/close/i.test(String(connection))) this.__keepAlive = false;
			let head = `HTTP/1.1 ${status} ${this.statusMessage ?? STATUS_CODES[status] ?? 'Unknown'}\r\n`;
			for (const [, [name, value]] of headers) {
				for (const one of Array.isArray(value) ? value : [value]) head += `${name}: ${one}\r\n`;
			}
			this.socket.write(head + '\r\n', 'utf8');
			this.__noBody = noBody || this.req?.method === 'HEAD';
		}
		write(chunk, encoding, callback) {
			const done = typeof encoding === 'function' ? encoding : callback;
			if (this.finished) {
				const error = Object.assign(new Error('write after end'), { code: 'ERR_STREAM_WRITE_AFTER_END' });
				tick(() => (done ? done(error) : this.emit('error', error)));
				return false;
			}
			this.__sendHead();
			const bytes = toBytes(chunk, typeof encoding === 'string' ? encoding : undefined);
			if (!this.__noBody && bytes.length > 0) {
				if (this.__chunked) {
					this.socket.write(bytes.length.toString(16) + '\r\n', 'latin1');
					this.socket.write(bytes);
					this.socket.write('\r\n', 'latin1');
				} else this.socket.write(bytes);
			}
			if (done) tick(() => done(null));
			return true;
		}
		end(chunk, encoding, callback) {
			if (typeof chunk === 'function') {
				callback = chunk;
				chunk = undefined;
			} else if (typeof encoding === 'function') {
				callback = encoding;
				encoding = undefined;
			}
			if (this.finished) {
				if (typeof callback === 'function') tick(callback);
				return this;
			}
			if (!this.headersSent) {
				const bytes = chunk === undefined || chunk === null ? new Uint8Array(0) : toBytes(chunk, encoding);
				this.__sendHead(bytes.length);
				if (!this.__noBody && bytes.length > 0) {
					if (this.__chunked) this.write(bytes);
					else this.socket.write(bytes);
				}
			} else if (chunk !== undefined && chunk !== null) this.write(chunk, encoding);
			if (this.__chunked && !this.__noBody) this.socket.write('0\r\n\r\n', 'latin1');
			this.finished = true;
			this.writableEnded = true;
			tick(() => {
				this.writableFinished = true;
				this.emit('finish');
				if (typeof callback === 'function') callback();
				this.emit('close');
			});
			return this;
		}
	}

	/** One connection's HTTP/1.1 server loop: parse a request head, frame its body
	 *  (Content-Length or chunked), answer in order (the next request waits for the
	 *  current response to finish), and hand an Upgrade over with the raw socket. */
	const serveHttp = (server, socket) => {
		let buffer = new Uint8Array(0);
		let busy = false;
		let body = null; // { req, remaining, chunked, chunkLeft, trailer }
		const onData = (chunk) => {
			buffer = joinBytes(buffer, chunk);
			pump();
		};
		const fail = (status) => {
			try {
				socket.write(`HTTP/1.1 ${status} ${STATUS_CODES[status]}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`, 'latin1');
			} catch { }
			socket.end();
		};
		const pump = () => {
			while (true) {
				if (body !== null) {
					if (!pumpBody()) return;
					continue;
				}
				if (busy) return;
				const end = findBreak(buffer, 0, true);
				if (end < 0) {
					if (buffer.length > 80 * 1024) fail(431);
					return;
				}
				const head = Buffer.from(buffer.subarray(0, end)).toString('latin1');
				buffer = buffer.subarray(end + 4);
				const lines = head.split('\r\n');
				const requestLine = /^([A-Z]+) (\S+) HTTP\/(\d)\.(\d)$/.exec(lines[0]);
				if (!requestLine) return fail(400);
				const req = new IncomingMessage(socket);
				req.method = requestLine[1];
				req.url = requestLine[2];
				req.httpVersionMajor = Number(requestLine[3]);
				req.httpVersionMinor = Number(requestLine[4]);
				req.httpVersion = `${req.httpVersionMajor}.${req.httpVersionMinor}`;
				const pairs = [];
				for (const line of lines.slice(1)) {
					const colon = line.indexOf(':');
					if (colon <= 0) continue;
					const name = line.slice(0, colon).trim();
					const value = line.slice(colon + 1).trim();
					pairs.push([name, value]);
					req.rawHeaders.push(name, value);
				}
				req.headers = headerObject(pairs);
				const connection = String(req.headers.connection ?? '');
				const upgrade = req.headers.upgrade !== undefined && /\bupgrade\b/i.test(connection);
				const event = req.method === 'CONNECT' ? 'connect' : upgrade ? 'upgrade' : null;
				if (event !== null && server.listenerCount(event) > 0) {
					// The socket is the owner's now (a WebSocket server takes it over).
					socket.removeListener('data', onData);
					const rest = Buffer.from(buffer);
					buffer = new Uint8Array(0);
					req.complete = true;
					req.push(null);
					server.emit(event, req, socket, rest);
					return;
				}
				const keepAlive = req.httpVersionMinor >= 1 ? !/\bclose\b/i.test(connection) : /\bkeep-alive\b/i.test(connection);
				const res = new ServerResponse(req, socket, keepAlive);
				busy = true;
				res.once('finish', () => {
					busy = false;
					if (!res.__keepAlive) socket.end();
					else tick(pump);
				});
				const chunked = /\bchunked\b/i.test(String(req.headers['transfer-encoding'] ?? ''));
				const length = Number(req.headers['content-length'] ?? 0) || 0;
				if (chunked || length > 0) body = { req, remaining: length, chunked, chunkLeft: -1, trailer: false };
				else {
					req.complete = true;
					req.push(null);
				}
				if (/100-continue/i.test(String(req.headers.expect ?? '')) && server.listenerCount('checkContinue') > 0) server.emit('checkContinue', req, res);
				else {
					if (/100-continue/i.test(String(req.headers.expect ?? ''))) res.writeContinue();
					server.emit('request', req, res);
				}
			}
		};
		/** Feed the current request's body; true when it completed (the loop continues). */
		const pumpBody = () => {
			const { req } = body;
			if (!body.chunked) {
				if (buffer.length === 0) return false;
				const take = Math.min(body.remaining, buffer.length);
				req.push(Buffer.from(buffer.subarray(0, take)));
				buffer = buffer.subarray(take);
				body.remaining -= take;
				if (body.remaining > 0) return false;
			} else {
				while (true) {
					if (body.trailer) {
						const end = findBreak(buffer, 0, false);
						if (end < 0) return false;
						const line = Buffer.from(buffer.subarray(0, end)).toString('latin1');
						buffer = buffer.subarray(end + 2);
						if (line === '') break;
						continue;
					}
					if (body.chunkLeft < 0) {
						const end = findBreak(buffer, 0, false);
						if (end < 0) return false;
						const size = parseInt(Buffer.from(buffer.subarray(0, end)).toString('latin1'), 16);
						buffer = buffer.subarray(end + 2);
						if (!Number.isFinite(size)) {
							fail(400);
							return false;
						}
						if (size === 0) {
							body.trailer = true;
							continue;
						}
						body.chunkLeft = size;
					}
					if (body.chunkLeft > 0) {
						if (buffer.length === 0) return false;
						const take = Math.min(body.chunkLeft, buffer.length);
						req.push(Buffer.from(buffer.subarray(0, take)));
						buffer = buffer.subarray(take);
						body.chunkLeft -= take;
						if (body.chunkLeft > 0) return false;
					}
					if (buffer.length < 2) return false;
					buffer = buffer.subarray(2); // the chunk's CRLF
					body.chunkLeft = -1;
				}
			}
			req.complete = true;
			req.push(null);
			body = null;
			return true;
		};
		socket.on('data', onData);
		socket.on('error', (error) => server.emit('clientError', error, socket));
	};

	class HttpServer extends Server {
		constructor(options, listener) {
			if (typeof options === 'function') {
				listener = options;
				options = {};
			}
			super();
			this.timeout = 0;
			this.keepAliveTimeout = 5000;
			this.headersTimeout = 60000;
			this.requestTimeout = 300000;
			this.maxHeadersCount = null;
			if (typeof listener === 'function') this.on('request', listener);
			this.on('connection', (socket) => serveHttp(this, socket));
		}
		setTimeout(ms, callback) {
			this.timeout = Number(ms) || 0;
			if (typeof callback === 'function') this.on('timeout', callback);
			return this;
		}
		closeAllConnections() {
			for (const socket of this.__sockets) socket.destroy();
		}
		closeIdleConnections() { }
	}

	/* The client: `http(s).request` / `get` over `__ggsHttpRequest`. The request body
	 * is collected and sent at `end()`; the response streams. */
	class Agent extends EventEmitter {
		constructor(options = {}) {
			super();
			this.options = options;
			this.keepAlive = Boolean(options.keepAlive);
			this.maxSockets = options.maxSockets ?? Infinity;
			this.sockets = {};
			this.requests = {};
			this.freeSockets = {};
		}
		destroy() { }
	}
	const requestSpec = (defaultProtocol, args) => {
		let url;
		let options = {};
		let callback;
		for (const arg of args) {
			if (typeof arg === 'function') callback = arg;
			else if (typeof arg === 'string' || arg instanceof URL) url = String(arg);
			else if (arg && typeof arg === 'object') options = { ...options, ...arg };
		}
		if (url === undefined) {
			const protocol = options.protocol ?? defaultProtocol;
			const host = options.hostname ?? (options.host ? String(options.host).replace(/:\d+$/, '') : 'localhost');
			const port = options.port ? `:${options.port}` : '';
			url = `${protocol}//${host.includes(':') && !host.startsWith('[') ? `[${host}]` : host}${port}${options.path ?? '/'}`;
		}
		return { url, options, callback };
	};
	class ClientRequest extends Writable {
		constructor(defaultProtocol, args) {
			super({});
			const { url, options, callback } = requestSpec(defaultProtocol, args);
			this.__url = url;
			this.method = String(options.method ?? 'GET').toUpperCase();
			this.path = options.path ?? new URL(url).pathname;
			this.host = options.hostname ?? options.host;
			this.protocol = defaultProtocol;
			this.__headers = new Map();
			this.__chunks = [];
			this.__id = null;
			this.__timeoutMs = options.timeout ?? 0;
			this.__timer = null;
			this.__signal = options.signal;
			this.aborted = false;
			this.destroyed = false;
			this.finished = false;
			this.headersSent = false;
			this.reusedSocket = false;
			const headers = options.headers;
			if (Array.isArray(headers)) for (let at = 0; at + 1 < headers.length; at += 2) this.setHeader(headers[at], headers[at + 1]);
			else if (headers) for (const [name, value] of Object.entries(headers)) if (value !== undefined) this.setHeader(name, value);
			if (options.auth && !this.hasHeader('authorization')) this.setHeader('Authorization', 'Basic ' + Buffer.from(String(options.auth)).toString('base64'));
			if (typeof callback === 'function') this.once('response', callback);
			if (this.__signal) {
				if (this.__signal.aborted) tick(() => this.destroy(this.__abortError()));
				else this.__signal.addEventListener?.('abort', () => this.destroy(this.__abortError()));
			}
			// Libraries wait for 'socket' to arm their own timeouts; the native client
			// has no socket object, so a stand-in carries the calls they make on it.
			this.socket = Object.assign(new EventEmitter(), {
				setTimeout: (ms, cb) => this.setTimeout(ms, cb),
				setNoDelay: () => undefined,
				setKeepAlive: () => undefined,
				destroy: (error) => this.destroy(error),
				ref: () => undefined,
				unref: () => undefined,
				remoteAddress: undefined
			});
			this.connection = this.socket;
			tick(() => this.emit('socket', this.socket));
		}
		__abortError() {
			return Object.assign(new Error('The operation was aborted'), { name: 'AbortError', code: 'ABORT_ERR' });
		}
		setHeader(name, value) {
			this.__headers.set(String(name).toLowerCase(), [String(name), value]);
			return this;
		}
		getHeader(name) {
			return this.__headers.get(String(name).toLowerCase())?.[1];
		}
		getHeaders() {
			const out = {};
			for (const [key, [, value]] of this.__headers) out[key] = value;
			return out;
		}
		getHeaderNames() {
			return [...this.__headers.keys()];
		}
		hasHeader(name) {
			return this.__headers.has(String(name).toLowerCase());
		}
		removeHeader(name) {
			this.__headers.delete(String(name).toLowerCase());
		}
		flushHeaders() { }
		setNoDelay() { }
		setSocketKeepAlive() { }
		setTimeout(ms, callback) {
			this.__timeoutMs = Number(ms) || 0;
			if (typeof callback === 'function') this.once('timeout', callback);
			this.__arm();
			return this;
		}
		__arm() {
			if (this.__timer !== null) clearTimeout(this.__timer);
			this.__timer = null;
			if (this.__timeoutMs > 0 && this.__id !== null && !this.destroyed) this.__timer = setTimeout(() => this.emit('timeout'), this.__timeoutMs);
		}
		write(chunk, encoding, callback) {
			const done = typeof encoding === 'function' ? encoding : callback;
			this.__chunks.push(toBytes(chunk, typeof encoding === 'string' ? encoding : undefined));
			if (done) tick(() => done(null));
			return true;
		}
		end(chunk, encoding, callback) {
			if (typeof chunk === 'function') {
				callback = chunk;
				chunk = undefined;
			} else if (typeof encoding === 'function') {
				callback = encoding;
				encoding = undefined;
			}
			if (this.finished) return this;
			if (chunk !== undefined && chunk !== null) this.write(chunk, encoding);
			this.finished = true;
			this.writableEnded = true;
			this.headersSent = true;
			if (typeof callback === 'function') this.once('finish', callback);
			if (this.destroyed) return this;
			let total = 0;
			for (const part of this.__chunks) total += part.length;
			const body = new Buffer(total);
			let at = 0;
			for (const part of this.__chunks) {
				body.set(part, at);
				at += part.length;
			}
			const headers = [];
			for (const [, [name, value]] of this.__headers) for (const one of Array.isArray(value) ? value : [value]) headers.push([name, String(one)]);
			let response = null;
			this.__id = __ggsHttpRequest({ method: this.method, url: this.__url, headers }, total > 0 || !['GET', 'HEAD'].includes(this.method) ? body : undefined);
			this.__arm();
			nativeRoutes.set(this.__id, (event, data, bytes) => {
				this.__arm();
				if (event === 'response') {
					response = new IncomingMessage(this.socket);
					response.statusCode = data.status;
					response.statusMessage = data.statusText || STATUS_CODES[data.status] || '';
					response.headers = headerObject(data.headers);
					response.rawHeaders = data.headers.flat();
					response.req = this;
					this.res = response;
					this.emit('response', response);
				} else if (event === 'data') {
					response?.push(bytes);
				} else if (event === 'end') {
					nativeRoutes.delete(this.__id);
					this.__timeoutMs = 0;
					this.__arm();
					if (response) {
						response.complete = true;
						response.push(null);
					}
					tick(() => this.emit('close'));
				} else if (event === 'error') {
					nativeRoutes.delete(this.__id);
					this.__timeoutMs = 0;
					this.__arm();
					this.destroy(netError(data));
				}
			});
			tick(() => this.emit('finish'));
			return this;
		}
		abort() {
			if (this.aborted) return;
			this.aborted = true;
			this.emit('abort');
			this.destroy();
		}
		destroy(error) {
			if (this.destroyed) return this;
			this.destroyed = true;
			if (this.__id !== null) {
				__ggsHttpAbort(this.__id);
				nativeRoutes.delete(this.__id);
			}
			if (this.__timer !== null) clearTimeout(this.__timer);
			const response = this.res;
			tick(() => {
				if (error) {
					if (response && !response.complete) {
						response.aborted = true;
						response.destroy(error);
					} else this.emit('error', error);
				} else if (response && !response.complete) {
					response.aborted = true;
					response.emit('aborted');
					response.destroy();
				}
				this.emit('close');
			});
			return this;
		}
	}
	const httpModule = (protocol) => {
		const request = (...args) => new ClientRequest(protocol, args);
		const get = (...args) => {
			const req = request(...args);
			req.end();
			return req;
		};
		const globalAgent = new Agent({ keepAlive: true });
		const createServer = protocol === 'https:'
			? (options, listener) => {
				if (typeof options === 'function') { listener = options; options = {}; }
				const server = builtins.tls.createServer(options ?? {});
				server.timeout = 0;
				server.keepAliveTimeout = 5000;
				server.headersTimeout = 60000;
				server.requestTimeout = 300000;
				server.maxHeadersCount = null;
				if (typeof listener === 'function') server.on('request', listener);
				server.on('secureConnection', (socket) => serveHttp(server, socket));
				return server;
			}
			: (options, listener) => new HttpServer(options, listener);
		return {
			Agent,
			globalAgent,
			ClientRequest,
			IncomingMessage,
			OutgoingMessage: Writable,
			Server: HttpServer,
			ServerResponse,
			STATUS_CODES,
			METHODS,
			maxHeaderSize: 16384,
			createServer,
			request,
			get,
			validateHeaderName: (name) => {
				if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(String(name))) throw Object.assign(new TypeError(`Header name must be a valid HTTP token ["${name}"]`), { code: 'ERR_INVALID_HTTP_TOKEN' });
			},
			validateHeaderValue: (name, value) => {
				if (value === undefined) throw Object.assign(new TypeError(`Invalid value "undefined" for header "${name}"`), { code: 'ERR_HTTP_INVALID_HEADER_VALUE' });
			}
		};
	};
	globalThis.http = httpModule('http:');
	globalThis.https = httpModule('https:');

	/* fetch — WHATWG's shape over the same native client: Headers, Request, Response and a
	 * streaming body (a ReadableStream where the engine has none of its own). */
	if (typeof globalThis.ReadableStream === 'undefined') {
		class ReadableStreamDefaultReader {
			constructor(stream) {
				this.__stream = stream;
				stream.__locked = true;
				this.closed = stream.__closed.promise;
			}
			read() {
				return this.__stream.__read();
			}
			releaseLock() {
				this.__stream.__locked = false;
			}
			cancel(reason) {
				return this.__stream.cancel(reason);
			}
		}
		class ReadableStream {
			constructor(source = {}) {
				this.__queue = [];
				this.__waiters = [];
				this.__done = false;
				this.__error = null;
				this.__locked = false;
				this.__source = source;
				let settle;
				this.__closed = { promise: new Promise((resolve) => (settle = resolve)), settle };
				const controller = {
					enqueue: (chunk) => {
						if (this.__done) return;
						const waiter = this.__waiters.shift();
						if (waiter) waiter.resolve({ value: chunk, done: false });
						else this.__queue.push(chunk);
					},
					close: () => {
						if (this.__done) return;
						this.__done = true;
						for (const waiter of this.__waiters.splice(0)) waiter.resolve({ value: undefined, done: true });
						this.__closed.settle();
					},
					error: (error) => {
						if (this.__done) return;
						this.__done = true;
						this.__error = error;
						for (const waiter of this.__waiters.splice(0)) waiter.reject(error);
						this.__closed.settle();
					},
					get desiredSize() {
						return 1;
					}
				};
				this.__controller = controller;
				try {
					const started = source.start?.(controller);
					if (started && typeof started.then === 'function') started.catch((error) => controller.error(error));
				} catch (error) {
					controller.error(error);
				}
			}
			get locked() {
				return this.__locked;
			}
			__read() {
				if (this.__queue.length > 0) return Promise.resolve({ value: this.__queue.shift(), done: false });
				if (this.__error !== null) return Promise.reject(this.__error);
				if (this.__done) return Promise.resolve({ value: undefined, done: true });
				const pending = new Promise((resolve, reject) => this.__waiters.push({ resolve, reject }));
				if (this.__source.pull) {
					try {
						const pulled = this.__source.pull(this.__controller);
						if (pulled && typeof pulled.then === 'function') pulled.catch((error) => this.__controller.error(error));
					} catch (error) {
						this.__controller.error(error);
					}
				}
				return pending;
			}
			getReader() {
				if (this.__locked) throw new TypeError('ReadableStream is locked');
				return new ReadableStreamDefaultReader(this);
			}
			cancel(reason) {
				this.__queue.length = 0;
				this.__controller.close();
				return Promise.resolve(this.__source.cancel?.(reason));
			}
			async *[Symbol.asyncIterator]() {
				const reader = this.getReader();
				try {
					while (true) {
						const { value, done } = await reader.read();
						if (done) return;
						yield value;
					}
				} finally {
					reader.releaseLock();
				}
			}
			async pipeTo(destination, options = {}) {
				const writer = destination.getWriter ? destination.getWriter() : destination;
				try {
					for await (const chunk of this) await writer.write(chunk);
				} catch (error) {
					// The source failed: the destination hears it (a TransformStream's readable
					// errors with it) instead of waiting for a close that never comes.
					if (!options.preventAbort) await writer.abort?.(error);
					throw error;
				}
				if (!options.preventClose) await writer.close?.();
			}
			// `source.pipeThrough(new TextDecoderStream()).pipeThrough(parser)` — the shape
			// every SSE client is written in: pipe into the pair's writable, hand back its
			// readable. A pipe failure surfaces on that readable, so the promise is not left
			// rejecting unobserved.
			pipeThrough(transform, options) {
				this.pipeTo(transform.writable, options).catch(() => {});
				return transform.readable;
			}
			tee() {
				const chunks = [];
				const reader = this.getReader();
				const branch = () => {
					let at = 0;
					return new ReadableStream({
						pull: async (controller) => {
							while (at >= chunks.length) {
								const { value, done } = await reader.read();
								if (done) return controller.close();
								chunks.push(value);
							}
							controller.enqueue(chunks[at++]);
						}
					});
				};
				return [branch(), branch()];
			}
			static from(iterable) {
				const iterator = (iterable[Symbol.asyncIterator] ?? iterable[Symbol.iterator]).call(iterable);
				return new ReadableStream({
					pull: async (controller) => {
						const { value, done } = await iterator.next();
						if (done) controller.close();
						else controller.enqueue(value);
					}
				});
			}
		}
		globalThis.ReadableStream = ReadableStream;
		globalThis.ReadableStreamDefaultReader = ReadableStreamDefaultReader;
	}
	/* WritableStream / TransformStream / TextDecoderStream — Node 18's other web-stream
	 * globals, over the same shapes. Marketplace bundles subclass TransformStream for
	 * their SSE parsers (the MCP SDK's EventSourceParserStream) and take the pair as
	 * globals, so each answer with the WHATWG constructor surface: start / transform /
	 * flush with a controller, and a writer on the writable side. */
	if (typeof globalThis.WritableStream === 'undefined') {
		class WritableStreamDefaultWriter {
			constructor(stream) {
				this.__stream = stream;
				stream.__locked = true;
			}
			// `await writer.ready` before each write is the WHATWG idiom; the queue below
			// already orders writes, so readiness is the stream not having failed.
			get ready() {
				return this.__stream.__error === undefined ? Promise.resolve() : Promise.reject(this.__stream.__error);
			}
			get closed() {
				return this.__stream.__closed;
			}
			get desiredSize() {
				return this.__stream.__error === undefined ? 1 : null;
			}
			write(chunk) {
				return this.__stream.__write(chunk);
			}
			close() {
				return this.__stream.__close();
			}
			abort(reason) {
				return this.__stream.abort(reason);
			}
			releaseLock() {
				this.__stream.__locked = false;
			}
		}
		class WritableStream {
			constructor(underlying = {}) {
				this.__locked = false;
				this.__underlying = underlying;
				this.__error = undefined;
				let settleClosed;
				this.__closed = new Promise((resolve, reject) => (settleClosed = { resolve, reject }));
				this.__closed.catch(() => {});
				this.__settleClosed = settleClosed;
				this.__controller = {
					error: (error) => this.__fail(error),
					signal: new AbortController().signal
				};
				// Writes run one at a time, in order, each after the previous settled (the
				// WHATWG sink contract — an async `write` never sees two chunks at once).
				this.__chain = Promise.resolve();
				try {
					const started = underlying.start?.(this.__controller);
					if (started && typeof started.then === 'function') {
						this.__chain = started.then(
							() => {},
							(error) => this.__fail(error)
						);
					}
				} catch (error) {
					this.__fail(error);
				}
			}
			get locked() {
				return this.__locked;
			}
			getWriter() {
				if (this.__locked) throw new TypeError('WritableStream is locked');
				return new WritableStreamDefaultWriter(this);
			}
			__fail(error) {
				if (this.__error !== undefined) return;
				this.__error = error ?? new Error('the stream errored');
				this.__settleClosed.reject(this.__error);
			}
			__enqueue(step) {
				const run = this.__chain.then(() => {
					if (this.__error !== undefined) throw this.__error;
					return step();
				});
				this.__chain = run.then(
					() => {},
					(error) => this.__fail(error)
				);
				return run;
			}
			__write(chunk) {
				return this.__enqueue(() => this.__underlying.write?.(chunk, this.__controller));
			}
			__close() {
				return this.__enqueue(async () => {
					await this.__underlying.close?.();
					this.__settleClosed.resolve();
				});
			}
			abort(reason) {
				this.__fail(reason);
				return Promise.resolve(this.__underlying.abort?.(reason));
			}
			close() {
				if (this.__locked) return Promise.reject(new TypeError('WritableStream is locked'));
				return this.__close();
			}
		}
		globalThis.WritableStream = WritableStream;
		globalThis.WritableStreamDefaultWriter = WritableStreamDefaultWriter;
	}
	if (typeof globalThis.TransformStream === 'undefined') {
		class TransformStream {
			constructor(transformer = {}, writableStrategy, readableStrategy) {
				void writableStrategy;
				void readableStrategy;
				let readableController = null;
				this.readable = new globalThis.ReadableStream({
					start: (controller) => {
						readableController = controller;
					}
				});
				let writable = null;
				const controller = {
					enqueue: (chunk) => readableController.enqueue(chunk),
					// terminate: the readable ends, and the writable stops taking chunks.
					terminate: () => {
						readableController.close();
						writable?.__fail(new TypeError('the TransformStream was terminated'));
					},
					error: (error) => {
						readableController.error(error);
						writable?.__fail(error);
					},
					get desiredSize() {
						return 1;
					}
				};
				// start runs before the first chunk: the writable's start awaits it.
				let started;
				try {
					started = transformer.start?.(controller);
				} catch (error) {
					controller.error(error);
				}
				writable = new globalThis.WritableStream({
					start: () => started,
					write: async (chunk) => {
						if (transformer.transform) await transformer.transform(chunk, controller);
						else controller.enqueue(chunk);
					},
					close: async () => {
						if (transformer.flush) await transformer.flush(controller);
						readableController.close();
					},
					abort: (reason) => readableController.error(reason)
				});
				this.writable = writable;
			}
		}
		globalThis.TransformStream = TransformStream;
	}
	if (typeof globalThis.TextDecoderStream === 'undefined') {
		class TextDecoderStream {
			constructor(encoding = 'utf-8', options = {}) {
				this.__encodingLabel = String(encoding);
				// One decoder for the whole stream, in `stream: true` mode: a character split
				// across two chunks is held back until its tail arrives.
				const decoder = new TextDecoder(encoding, options);
				const pair = new globalThis.TransformStream({
					transform: (chunk, controller) => {
						const text = decoder.decode(chunk, { stream: true });
						if (text) controller.enqueue(text);
					},
					flush: (controller) => {
						const text = decoder.decode();
						if (text) controller.enqueue(text);
					}
				});
				this.readable = pair.readable;
				this.writable = pair.writable;
			}
			get encoding() {
				return this.__encodingLabel;
			}
		}
		globalThis.TextDecoderStream = TextDecoderStream;
	}
	if (typeof globalThis.TextEncoderStream === 'undefined') {
		class TextEncoderStream {
			constructor() {
				const encoder = new TextEncoder();
				const pair = new globalThis.TransformStream({
					transform: (chunk, controller) => controller.enqueue(encoder.encode(String(chunk)))
				});
				this.readable = pair.readable;
				this.writable = pair.writable;
			}
			get encoding() {
				return 'utf-8';
			}
		}
		globalThis.TextEncoderStream = TextEncoderStream;
	}
	// Node's `stream/web` module re-exports the same constructors the globals carry;
	// packages such as vscode-office import the node: spelling at module evaluation.
	builtins['stream/web'] = {
		ReadableStream: globalThis.ReadableStream,
		ReadableStreamDefaultReader: globalThis.ReadableStreamDefaultReader,
		WritableStream: globalThis.WritableStream,
		WritableStreamDefaultWriter: globalThis.WritableStreamDefaultWriter,
		TransformStream: globalThis.TransformStream,
		TextEncoderStream: globalThis.TextEncoderStream,
		TextDecoderStream: globalThis.TextDecoderStream,
		ByteLengthQueuingStrategy: globalThis.ByteLengthQueuingStrategy,
		CountQueuingStrategy: globalThis.CountQueuingStrategy
	};
	/* MessageChannel / MessagePort — Node 15's globals, and unguarded bare references in
	 * the webidl layer of every fetch-era SDK (undici's type assertions run at module
	 * evaluation, so a missing global kills the whole bundle). A real linked pair over the
	 * event loop: postMessage clones into the peer's queue and delivers on a later turn
	 * (never inside the sender's call — schedulers post to themselves and rely on that),
	 * to `onmessage`, `addEventListener('message')` and Node's `on('message')` alike. */
	if (typeof globalThis.MessagePort === 'undefined') {
		const later = typeof globalThis.setImmediate === 'function' ? globalThis.setImmediate : (fn) => setTimeout(fn, 0);
		class MessagePort extends globalThis.EventTarget {
			constructor() {
				super();
				this.__queue = [];
				this.__peer = null;
				this.__started = false;
				this.__scheduled = false;
				this.__onmessage = null;
				this.onmessageerror = null;
			}
			// Assigning onmessage starts the port, as in the DOM.
			get onmessage() {
				return this.__onmessage;
			}
			set onmessage(handler) {
				this.__onmessage = handler;
				if (typeof handler === 'function') this.start();
			}
			addEventListener(type, listener, options) {
				super.addEventListener(type, listener, options);
				if (type === 'message') this.start();
			}
			// Node's EventEmitter face: the listener takes the message itself.
			on(type, listener) {
				const wrapped = (event) => listener(type === 'message' ? event.data : event);
				listener.__ggsPortWrapper = wrapped;
				this.addEventListener(type, wrapped);
				return this;
			}
			once(type, listener) {
				const wrapped = (event) => listener(type === 'message' ? event.data : event);
				listener.__ggsPortWrapper = wrapped;
				this.addEventListener(type, wrapped, { once: true });
				return this;
			}
			off(type, listener) {
				this.removeEventListener(type, listener.__ggsPortWrapper ?? listener);
				return this;
			}
			ref() {
				return this;
			}
			unref() {
				return this;
			}
			postMessage(message, transfer) {
				void transfer;
				const other = this.__peer;
				if (!other) return;
				other.__queue.push(structuredClone(message));
				other.__schedule();
			}
			start() {
				this.__started = true;
				this.__schedule();
			}
			close() {
				const peer = this.__peer;
				this.__peer = null;
				this.__queue.length = 0;
				if (peer) peer.__peer = null;
			}
			__schedule() {
				if (!this.__started || this.__scheduled || this.__queue.length === 0) return;
				this.__scheduled = true;
				later(() => {
					this.__scheduled = false;
					// One turn delivers what was queued when it began; later posts get theirs.
					for (const data of this.__queue.splice(0)) {
						const event = new Event('message');
						event.data = data;
						this.dispatchEvent(event);
					}
				});
			}
		}
		class MessageChannel {
			constructor() {
				this.port1 = new MessagePort();
				this.port2 = new MessagePort();
				this.port1.__peer = this.port2;
				this.port2.__peer = this.port1;
			}
		}
		globalThis.MessagePort = MessagePort;
		globalThis.MessageChannel = MessageChannel;
	}
	if (typeof globalThis.Headers === 'undefined') {
		class Headers {
			constructor(init) {
				this.__map = new Map();
				if (init instanceof Headers) init.forEach((value, name) => this.append(name, value));
				else if (Array.isArray(init)) for (const [name, value] of init) this.append(name, value);
				else if (init && typeof init === 'object') {
					if (typeof init[Symbol.iterator] === 'function') for (const [name, value] of init) this.append(name, value);
					else for (const [name, value] of Object.entries(init)) this.append(name, value);
				}
			}
			append(name, value) {
				const key = String(name).toLowerCase();
				const list = this.__map.get(key);
				if (list) list.push(String(value));
				else this.__map.set(key, [String(value)]);
			}
			set(name, value) {
				this.__map.set(String(name).toLowerCase(), [String(value)]);
			}
			get(name) {
				const list = this.__map.get(String(name).toLowerCase());
				if (!list) return null;
				return String(name).toLowerCase() === 'set-cookie' ? list.join(', ') : list.join(', ');
			}
			getSetCookie() {
				return [...(this.__map.get('set-cookie') ?? [])];
			}
			has(name) {
				return this.__map.has(String(name).toLowerCase());
			}
			delete(name) {
				this.__map.delete(String(name).toLowerCase());
			}
			forEach(visitor, self) {
				for (const [name, value] of this.entries()) visitor.call(self, value, name, this);
			}
			*entries() {
				for (const key of [...this.__map.keys()].sort()) yield [key, this.get(key)];
			}
			*keys() {
				for (const [key] of this.entries()) yield key;
			}
			*values() {
				for (const [, value] of this.entries()) yield value;
			}
			[Symbol.iterator]() {
				return this.entries();
			}
		}
		globalThis.Headers = Headers;
	}
	if (typeof globalThis.FormData === 'undefined') {
		let nextBoundary = 0;
		const quoted = (value) => String(value).replace(/["\r\n]/g, '');
		class FormData {
			constructor() {
				this.__entries = [];
				this.__boundary = `----ggs-formdata-${(++nextBoundary).toString(16)}`;
			}
			get [Symbol.toStringTag]() {
				return 'FormData';
			}
			append(name, value, filename) {
				const blob = value instanceof globalThis.Blob;
				this.__entries.push({
					name: String(name),
					value: blob ? value : String(value),
					filename: blob ? String(filename ?? value.name ?? 'blob') : undefined,
					type: blob ? value.type || 'application/octet-stream' : undefined
				});
			}
			delete(name) {
				const key = String(name);
				this.__entries = this.__entries.filter((entry) => entry.name !== key);
			}
			get(name) {
				const key = String(name);
				return this.__entries.find((entry) => entry.name === key)?.value ?? null;
			}
			getAll(name) {
				const key = String(name);
				return this.__entries.filter((entry) => entry.name === key).map((entry) => entry.value);
			}
			has(name) {
				const key = String(name);
				return this.__entries.some((entry) => entry.name === key);
			}
			set(name, value, filename) {
				this.delete(name);
				this.append(name, value, filename);
			}
			forEach(visitor, self) {
				for (const [name, value] of this.entries()) visitor.call(self, value, name, this);
			}
			*entries() {
				for (const entry of this.__entries) yield [entry.name, entry.value];
			}
			*keys() {
				for (const entry of this.__entries) yield entry.name;
			}
			*values() {
				for (const entry of this.__entries) yield entry.value;
			}
			[Symbol.iterator]() {
				return this.entries();
			}
			async __bytes() {
				const parts = [];
				const text = (value) => parts.push(new TextEncoder().encode(value));
				for (const entry of this.__entries) {
					text(`--${this.__boundary}\r\nContent-Disposition: form-data; name="${quoted(entry.name)}"`);
					if (entry.filename !== undefined) text(`; filename="${quoted(entry.filename)}"`);
					text('\r\n');
					if (entry.type !== undefined) text(`Content-Type: ${entry.type}\r\n`);
					text('\r\n');
					if (entry.value instanceof globalThis.Blob) parts.push(new Uint8Array(await entry.value.arrayBuffer()));
					else text(entry.value);
					text('\r\n');
				}
				text(`--${this.__boundary}--\r\n`);
				return Buffer.concat(parts.map((part) => Buffer.from(part)));
			}
		}
		globalThis.FormData = FormData;
	}
	const bodyBytes = async (body) => {
		if (body === undefined || body === null) return undefined;
		if (body instanceof globalThis.FormData) return body.__bytes();
		if (typeof body === 'string') return Buffer.from(body, 'utf8');
		if (body instanceof URLSearchParams) return Buffer.from(body.toString(), 'utf8');
		if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return toBytes(body);
		if (typeof body.arrayBuffer === 'function') return new Uint8Array(await body.arrayBuffer());
		if (typeof body.getReader === 'function' || typeof body[Symbol.asyncIterator] === 'function') {
			const parts = [];
			for await (const chunk of body) parts.push(toBytes(chunk));
			return Buffer.concat(parts);
		}
		return Buffer.from(String(body), 'utf8');
	};
	const bodyContentType = (body) => {
		if (body instanceof globalThis.FormData) return `multipart/form-data; boundary=${body.__boundary}`;
		if (typeof body === 'string') return 'text/plain;charset=UTF-8';
		if (body instanceof URLSearchParams) return 'application/x-www-form-urlencoded;charset=UTF-8';
		return null;
	};
	class Body {
		__initBody(body) {
			this.__body = body;
			this.bodyUsed = false;
		}
		get body() {
			if (this.__body === null || this.__body === undefined) return null;
			if (this.__body instanceof ReadableStream) return this.__body;
			const bytes = this.__body;
			this.__body = new ReadableStream({
				start: async (controller) => {
					controller.enqueue(await bodyBytes(bytes));
					controller.close();
				}
			});
			return this.__body;
		}
		async arrayBuffer() {
			const bytes = await this.__consume();
			return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
		}
		async bytes() {
			return new Uint8Array(await this.__consume());
		}
		async text() {
			return Buffer.from(await this.__consume()).toString('utf8');
		}
		async json() {
			return JSON.parse(await this.text());
		}
		async blob() {
			const bytes = await this.__consume();
			if (typeof Blob === 'function') return new Blob([bytes], { type: this.headers.get('content-type') ?? '' });
			return { size: bytes.length, type: this.headers.get('content-type') ?? '', arrayBuffer: async () => bytes.buffer, text: async () => Buffer.from(bytes).toString('utf8') };
		}
		async formData() {
			throw new TypeError('Response.formData is not available in the ggs-node runtime');
		}
		async __consume() {
			if (this.bodyUsed) throw new TypeError('Body is unusable: Body has already been read');
			this.bodyUsed = true;
			const body = this.__body;
			if (body === null || body === undefined) return new Uint8Array(0);
			if (!(body instanceof ReadableStream)) return (await bodyBytes(body)) ?? new Uint8Array(0);
			const parts = [];
			const reader = body.getReader();
			while (true) {
				const { value, done } = await reader.read();
				if (done) break;
				parts.push(toBytes(value));
			}
			return Buffer.concat(parts);
		}
	}
	if (typeof globalThis.Request === 'undefined') {
		class Request extends Body {
			constructor(input, init = {}) {
				super();
				const base = input instanceof Request ? input : null;
				this.url = base ? base.url : String(input);
				this.method = String(init.method ?? base?.method ?? 'GET').toUpperCase();
				this.headers = new Headers(init.headers ?? base?.headers);
				this.signal = init.signal ?? base?.signal ?? null;
				this.redirect = init.redirect ?? base?.redirect ?? 'follow';
				this.credentials = init.credentials ?? 'same-origin';
				this.mode = init.mode ?? 'cors';
				this.cache = init.cache ?? 'default';
				this.keepalive = Boolean(init.keepalive);
				this.__initBody(init.body ?? base?.__body ?? null);
				const type = bodyContentType(init.body);
				if (type && !this.headers.has('content-type')) this.headers.set('content-type', type);
			}
			clone() {
				return new Request(this);
			}
		}
		globalThis.Request = Request;
	}
	if (typeof globalThis.Response === 'undefined') {
		class Response extends Body {
			constructor(body = null, init = {}) {
				super();
				this.status = init.status ?? 200;
				this.statusText = init.statusText ?? '';
				this.headers = new Headers(init.headers);
				this.url = init.url ?? '';
				this.redirected = Boolean(init.redirected);
				this.type = 'default';
				this.__initBody(body);
				const type = bodyContentType(body);
				if (type && !this.headers.has('content-type')) this.headers.set('content-type', type);
			}
			get ok() {
				return this.status >= 200 && this.status < 300;
			}
			clone() {
				if (this.bodyUsed) throw new TypeError('Response.clone: Body has already been consumed');
				const body = this.body;
				let copy = null;
				if (body) {
					const [a, b] = body.tee();
					this.__body = a;
					copy = b;
				}
				return new Response(copy, { status: this.status, statusText: this.statusText, headers: this.headers, url: this.url });
			}
			static json(value, init = {}) {
				const headers = new Headers(init.headers);
				if (!headers.has('content-type')) headers.set('content-type', 'application/json');
				return new Response(JSON.stringify(value), { ...init, headers });
			}
			static error() {
				const response = new Response(null, { status: 0 });
				response.type = 'error';
				return response;
			}
			static redirect(url, status = 302) {
				return new Response(null, { status, headers: { location: String(url) } });
			}
		}
		globalThis.Response = Response;
	}
	if (typeof globalThis.fetch === 'undefined') {
		globalThis.fetch = (input, init = {}) => new Promise((resolve, reject) => {
			let request;
			try {
				request = input instanceof Request && Object.keys(init).length === 0 ? input : new Request(input instanceof Request ? input : String(input instanceof URL ? input.href : input), init);
			} catch (error) {
				reject(new TypeError(String(error?.message ?? error)));
				return;
			}
			const signal = request.signal;
			const abortError = () => (signal?.reason instanceof Error ? signal.reason : new DOMException('This operation was aborted', 'AbortError'));
			if (signal?.aborted) {
				reject(abortError());
				return;
			}
			bodyBytes(request.__body).then((body) => {
				const headers = [];
				request.headers.forEach((value, name) => headers.push([name, value]));
				if (!request.headers.has('user-agent')) headers.push(['user-agent', 'node']);
				if (!request.headers.has('accept')) headers.push(['accept', '*/*']);
				let controller = null;
				let settled = false;
				const id = __ggsHttpRequest({ method: request.method, url: request.url, headers, redirect: request.redirect }, body);
				const onAbort = () => {
					__ggsHttpAbort(id);
					nativeRoutes.delete(id);
					const error = abortError();
					if (!settled) {
						settled = true;
						reject(error);
					} else controller?.error(error);
				};
				signal?.addEventListener?.('abort', onAbort, { once: true });
				nativeRoutes.set(id, (event, data, bytes) => {
					if (event === 'response') {
						const stream = new ReadableStream({
							start: (c) => {
								controller = c;
							},
							cancel: () => {
								__ggsHttpAbort(id);
								nativeRoutes.delete(id);
							}
						});
						const response = new Response(request.method === 'HEAD' || [101, 204, 205, 304].includes(data.status) ? null : stream, { status: data.status, statusText: data.statusText, headers: data.headers, url: data.url, redirected: Boolean(data.redirected) });
						settled = true;
						resolve(response);
					} else if (event === 'data') {
						// The chunk arrives as its own fresh Buffer (one per event), so it
						// enqueues directly — a `new Uint8Array(bytes)` here copied every
						// byte a second time, and a streamed response pays it per chunk.
						controller?.enqueue(bytes);
					} else if (event === 'end') {
						nativeRoutes.delete(id);
						signal?.removeEventListener?.('abort', onAbort);
						controller?.close();
					} else if (event === 'error') {
						nativeRoutes.delete(id);
						signal?.removeEventListener?.('abort', onAbort);
						const error = new TypeError('fetch failed', { cause: netError(data) });
						if (!settled) {
							settled = true;
							reject(error);
						} else controller?.error(error);
					}
				});
			}, reject);
		});
	}

	/* ---------- node:http2 over h2_net.rs (h2 + tokio-rustls) ---------- */
	(() => {
		const h2Constants = {
			NGHTTP2_SESSION_SERVER: 0,
			NGHTTP2_SESSION_CLIENT: 1,
			NGHTTP2_STREAM_STATE_IDLE: 1,
			NGHTTP2_STREAM_STATE_OPEN: 2,
			NGHTTP2_STREAM_STATE_RESERVED_LOCAL: 3,
			NGHTTP2_STREAM_STATE_RESERVED_REMOTE: 4,
			NGHTTP2_STREAM_STATE_HALF_CLOSED_LOCAL: 5,
			NGHTTP2_STREAM_STATE_HALF_CLOSED_REMOTE: 6,
			NGHTTP2_STREAM_STATE_CLOSED: 7,
			NGHTTP2_NO_ERROR: 0,
			NGHTTP2_PROTOCOL_ERROR: 1,
			NGHTTP2_INTERNAL_ERROR: 2,
			NGHTTP2_FLOW_CONTROL_ERROR: 3,
			NGHTTP2_SETTINGS_TIMEOUT: 4,
			NGHTTP2_STREAM_CLOSED: 5,
			NGHTTP2_FRAME_SIZE_ERROR: 6,
			NGHTTP2_REFUSED_STREAM: 7,
			NGHTTP2_CANCEL: 8,
			NGHTTP2_COMPRESSION_ERROR: 9,
			NGHTTP2_CONNECT_ERROR: 10,
			NGHTTP2_ENHANCE_YOUR_CALM: 11,
			NGHTTP2_INADEQUATE_SECURITY: 12,
			NGHTTP2_HTTP_1_1_REQUIRED: 13,
			NGHTTP2_ERR_FRAME_SIZE_ERROR: -522,
			NGHTTP2_FLAG_NONE: 0,
			NGHTTP2_FLAG_END_STREAM: 1,
			NGHTTP2_FLAG_END_HEADERS: 4,
			NGHTTP2_FLAG_ACK: 1,
			NGHTTP2_FLAG_PADDED: 8,
			NGHTTP2_FLAG_PRIORITY: 32,
			DEFAULT_SETTINGS_HEADER_TABLE_SIZE: 4096,
			DEFAULT_SETTINGS_ENABLE_PUSH: 1,
			DEFAULT_SETTINGS_MAX_CONCURRENT_STREAMS: 4294967295,
			DEFAULT_SETTINGS_INITIAL_WINDOW_SIZE: 65535,
			DEFAULT_SETTINGS_MAX_FRAME_SIZE: 16384,
			DEFAULT_SETTINGS_MAX_HEADER_LIST_SIZE: 65535,
			HTTP2_HEADER_STATUS: ':status',
			HTTP2_HEADER_METHOD: ':method',
			HTTP2_HEADER_AUTHORITY: ':authority',
			HTTP2_HEADER_SCHEME: ':scheme',
			HTTP2_HEADER_PATH: ':path',
			HTTP2_HEADER_PROTOCOL: ':protocol',
			HTTP2_HEADER_ACCEPT_ENCODING: 'accept-encoding',
			HTTP2_HEADER_ACCEPT_LANGUAGE: 'accept-language',
			HTTP2_HEADER_ACCEPT_RANGES: 'accept-ranges',
			HTTP2_HEADER_ACCEPT: 'accept',
			HTTP2_HEADER_ACCESS_CONTROL_ALLOW_CREDENTIALS: 'access-control-allow-credentials',
			HTTP2_HEADER_ACCESS_CONTROL_ALLOW_HEADERS: 'access-control-allow-headers',
			HTTP2_HEADER_ACCESS_CONTROL_ALLOW_METHODS: 'access-control-allow-methods',
			HTTP2_HEADER_ACCESS_CONTROL_ALLOW_ORIGIN: 'access-control-allow-origin',
			HTTP2_HEADER_ACCESS_CONTROL_EXPOSE_HEADERS: 'access-control-expose-headers',
			HTTP2_HEADER_ACCESS_CONTROL_MAX_AGE: 'access-control-max-age',
			HTTP2_HEADER_ACCESS_CONTROL_REQUEST_HEADERS: 'access-control-request-headers',
			HTTP2_HEADER_ACCESS_CONTROL_REQUEST_METHOD: 'access-control-request-method',
			HTTP2_HEADER_AGE: 'age',
			HTTP2_HEADER_ALLOW: 'allow',
			HTTP2_HEADER_AUTHORIZATION: 'authorization',
			HTTP2_HEADER_CACHE_CONTROL: 'cache-control',
			HTTP2_HEADER_CONNECTION: 'connection',
			HTTP2_HEADER_CONTENT_DISPOSITION: 'content-disposition',
			HTTP2_HEADER_CONTENT_ENCODING: 'content-encoding',
			HTTP2_HEADER_CONTENT_LANGUAGE: 'content-language',
			HTTP2_HEADER_CONTENT_LENGTH: 'content-length',
			HTTP2_HEADER_CONTENT_LOCATION: 'content-location',
			HTTP2_HEADER_CONTENT_MD5: 'content-md5',
			HTTP2_HEADER_CONTENT_RANGE: 'content-range',
			HTTP2_HEADER_CONTENT_TYPE: 'content-type',
			HTTP2_HEADER_COOKIE: 'cookie',
			HTTP2_HEADER_DATE: 'date',
			HTTP2_HEADER_ETAG: 'etag',
			HTTP2_HEADER_EXPECT: 'expect',
			HTTP2_HEADER_EXPIRES: 'expires',
			HTTP2_HEADER_FROM: 'from',
			HTTP2_HEADER_HOST: 'host',
			HTTP2_HEADER_IF_MATCH: 'if-match',
			HTTP2_HEADER_IF_MODIFIED_SINCE: 'if-modified-since',
			HTTP2_HEADER_IF_NONE_MATCH: 'if-none-match',
			HTTP2_HEADER_IF_RANGE: 'if-range',
			HTTP2_HEADER_IF_UNMODIFIED_SINCE: 'if-unmodified-since',
			HTTP2_HEADER_KEEP_ALIVE: 'keep-alive',
			HTTP2_HEADER_LAST_MODIFIED: 'last-modified',
			HTTP2_HEADER_LINK: 'link',
			HTTP2_HEADER_LOCATION: 'location',
			HTTP2_HEADER_MAX_FORWARDS: 'max-forwards',
			HTTP2_HEADER_ORIGIN: 'origin',
			HTTP2_HEADER_PRAGMA: 'pragma',
			HTTP2_HEADER_PROXY_AUTHENTICATE: 'proxy-authenticate',
			HTTP2_HEADER_PROXY_AUTHORIZATION: 'proxy-authorization',
			HTTP2_HEADER_RANGE: 'range',
			HTTP2_HEADER_REFERER: 'referer',
			HTTP2_HEADER_REFRESH: 'refresh',
			HTTP2_HEADER_RETRY_AFTER: 'retry-after',
			HTTP2_HEADER_SERVER: 'server',
			HTTP2_HEADER_SET_COOKIE: 'set-cookie',
			HTTP2_HEADER_STRICT_TRANSPORT_SECURITY: 'strict-transport-security',
			HTTP2_HEADER_TE: 'te',
			HTTP2_HEADER_TRAILER: 'trailer',
			HTTP2_HEADER_TRANSFER_ENCODING: 'transfer-encoding',
			HTTP2_HEADER_UPGRADE: 'upgrade',
			HTTP2_HEADER_USER_AGENT: 'user-agent',
			HTTP2_HEADER_VARY: 'vary',
			HTTP2_HEADER_VIA: 'via',
			HTTP2_HEADER_WWW_AUTHENTICATE: 'www-authenticate',
			HTTP_STATUS_CONTINUE: 100,
			HTTP_STATUS_SWITCHING_PROTOCOLS: 101,
			HTTP_STATUS_OK: 200,
			HTTP_STATUS_CREATED: 201,
			HTTP_STATUS_ACCEPTED: 202,
			HTTP_STATUS_NO_CONTENT: 204,
			HTTP_STATUS_MOVED_PERMANENTLY: 301,
			HTTP_STATUS_FOUND: 302,
			HTTP_STATUS_NOT_MODIFIED: 304,
			HTTP_STATUS_TEMPORARY_REDIRECT: 307,
			HTTP_STATUS_PERMANENT_REDIRECT: 308,
			HTTP_STATUS_BAD_REQUEST: 400,
			HTTP_STATUS_UNAUTHORIZED: 401,
			HTTP_STATUS_FORBIDDEN: 403,
			HTTP_STATUS_NOT_FOUND: 404,
			HTTP_STATUS_METHOD_NOT_ALLOWED: 405,
			HTTP_STATUS_INTERNAL_SERVER_ERROR: 500,
			HTTP_STATUS_BAD_GATEWAY: 502,
			HTTP_STATUS_SERVICE_UNAVAILABLE: 503,
			HTTP_STATUS_GATEWAY_TIMEOUT: 504
		};
		const sensitiveHeaders = Symbol('nodejs.http2.sensitiveHeaders');
		const getDefaultSettings = () => ({
			headerTableSize: 4096,
			enablePush: true,
			initialWindowSize: 65535,
			maxFrameSize: 16384,
			maxConcurrentStreams: 4294967295,
			maxHeaderListSize: 65535,
			enableConnectProtocol: false
		});
		const SETTING_IDS = [
			[1, 'headerTableSize'],
			[2, 'enablePush'],
			[3, 'maxConcurrentStreams'],
			[4, 'initialWindowSize'],
			[5, 'maxFrameSize'],
			[6, 'maxHeaderListSize'],
			[8, 'enableConnectProtocol']
		];
		const getPackedSettings = (settings = {}) => {
			const entries = [];
			for (const [id, key] of SETTING_IDS) {
				if (settings[key] !== undefined) {
					const val = typeof settings[key] === 'boolean' ? (settings[key] ? 1 : 0) : Number(settings[key]);
					entries.push([id, val]);
				}
			}
			const buf = Buffer.alloc(entries.length * 6);
			entries.forEach(([id, val], idx) => {
				buf.writeUInt16BE(id, idx * 6);
				buf.writeUInt32BE(val >>> 0, idx * 6 + 2);
			});
			return buf;
		};
		const getUnpackedSettings = (buf) => {
			const b = Buffer.isBuffer(buf) ? buf : Buffer.from(buf);
			const out = {};
			for (let i = 0; i + 6 <= b.length; i += 6) {
				const id = b.readUInt16BE(i);
				const val = b.readUInt32BE(i + 2);
				const found = SETTING_IDS.find(([sid]) => sid === id);
				if (found) {
					const key = found[1];
					out[key] = key === 'enablePush' || key === 'enableConnectProtocol' ? val !== 0 : val;
				}
			}
			return out;
		};

		const h2HeaderObject = (pairs) => {
			const obj = Object.create(null);
			for (const [rawName, val] of pairs) {
				const name = String(rawName).toLowerCase();
				if (name === 'set-cookie') (obj[name] ??= []).push(String(val));
				else if (obj[name] === undefined) obj[name] = name === ':status' ? Number(val) : val;
				else obj[name] = `${obj[name]}, ${val}`;
			}
			return obj;
		};
		const h2HeaderPairs = (headers = {}) => {
			const pairs = [];
			for (const [k, v] of Object.entries(headers)) {
				if (v === undefined) continue;
				if (Array.isArray(v)) for (const item of v) pairs.push([k, String(item)]);
				else pairs.push([k, String(v)]);
			}
			return pairs;
		};

		class Http2Stream extends Duplex {
			constructor(session) {
				super({});
				this.session = session;
				this.id = undefined;
				this.rstCode = 0;
				this.closed = false;
				this.aborted = false;
				this.headersSent = false;
				this.sentHeaders = {};
				this.sentTrailers = undefined;
				this.__nativeId = null;
			}
			setTimeout(ms, callback) {
				if (typeof callback === 'function' && Number(ms) > 0) {
					const timer = setTimeout(() => { if (!this.closed) this.emit('timeout'); }, Number(ms));
					this.once('close', () => clearTimeout(timer));
				}
				return this;
			}
			priority() { }
			ref() { return this; }
			unref() { return this; }
		}

		class ClientHttp2Stream extends Http2Stream {
			constructor(session, nativeId, sentHeaders, endStream) {
				super(session);
				this.__nativeId = nativeId;
				this.id = nativeId;
				this.sentHeaders = sentHeaders;
				this.headersSent = true;
				if (endStream) {
					this.writableEnded = true;
					this.writableFinished = true;
				}
				nativeRoutes.set(nativeId, (event, data, bytes) => this.__onNative(event, data, bytes));
			}
			__onNative(event, data, bytes) {
				switch (event) {
					case 'response': {
						const hdrs = h2HeaderObject(data.headers);
						this.emit('response', hdrs, 0);
						this.emit('headers', hdrs, 0);
						break;
					}
					case 'data':
						this.push(Buffer.from(bytes));
						break;
					case 'trailers': {
						const tr = h2HeaderObject(data.headers);
						this.emit('trailers', tr, 0);
						break;
					}
					case 'end':
						this.push(null);
						break;
					case 'error':
						this.destroy(netError(data));
						break;
					case 'close':
						nativeRoutes.delete(this.__nativeId);
						if (!this.closed) {
							this.closed = true;
							this.destroyed = true;
							this.emit('close');
						}
						break;
				}
			}
			_write(chunk, encoding, callback) {
				if (this.closed || this.destroyed) return callback(netError({ code: 'ERR_HTTP2_STREAM_CANCEL', message: 'stream closed' }));
				__ggsH2StreamWrite(this.__nativeId, toBytes(chunk, encoding));
				callback();
			}
			_final(callback) {
				if (!this.closed) __ggsH2StreamEnd(this.__nativeId);
				callback();
			}
			close(code = 0, callback) {
				if (typeof code === 'function') { callback = code; code = 0; }
				if (typeof callback === 'function') this.once('close', callback);
				if (!this.closed) {
					this.rstCode = Number(code) || 0;
					__ggsH2StreamClose(this.__nativeId, this.rstCode);
					this.closed = true;
					this.destroyed = true;
					nativeRoutes.delete(this.__nativeId);
					tick(() => this.emit('close'));
				}
				return this;
			}
		}

		class ServerHttp2Stream extends Http2Stream {
			constructor(session, nativeId) {
				super(session);
				this.__nativeId = nativeId;
				this.id = nativeId;
				this.__wantTrailers = false;
				nativeRoutes.set(nativeId, (event, data, bytes) => this.__onNative(event, data, bytes));
			}
			__onNative(event, _data, bytes) {
				if (event === 'data') this.push(Buffer.from(bytes));
				else if (event === 'end') this.push(null);
				else if (event === 'close') {
					nativeRoutes.delete(this.__nativeId);
					if (!this.closed) {
						this.closed = true;
						this.destroyed = true;
						this.emit('close');
					}
				}
			}
			respond(headers = {}, options = {}) {
				if (this.headersSent) throw Object.assign(new Error('Response headers already sent'), { code: 'ERR_HTTP2_HEADERS_SENT' });
				this.headersSent = true;
				const status = Number(headers[':status'] ?? 200);
				this.sentHeaders = { ...headers, ':status': status };
				this.__wantTrailers = Boolean(options.waitForTrailers);
				const endStream = Boolean(options.endStream);
				__ggsH2ServerRespond(this.__nativeId, status, h2HeaderPairs(headers), endStream);
				if (endStream) {
					this.writableEnded = true;
					this.writableFinished = true;
				}
			}
			sendTrailers(headers = {}) {
				this.sentTrailers = { ...headers };
				__ggsH2ServerTrailers(this.__nativeId, h2HeaderPairs(headers));
			}
			additionalHeaders(headers = {}) {
				this.sentTrailers = { ...headers };
				__ggsH2ServerTrailers(this.__nativeId, h2HeaderPairs(headers));
			}
			_write(chunk, encoding, callback) {
				if (!this.headersSent) this.respond({ ':status': 200 });
				__ggsH2ServerWrite(this.__nativeId, toBytes(chunk, encoding));
				callback();
			}
			_final(callback) {
				if (!this.headersSent) this.respond({ ':status': 200 }, { endStream: true });
				else if (this.__wantTrailers && this.listenerCount('wantTrailers') > 0) {
					this.emit('wantTrailers');
					if (!this.sentTrailers) __ggsH2ServerEnd(this.__nativeId);
				} else {
					__ggsH2ServerEnd(this.__nativeId);
				}
				callback();
			}
			close(code = 0, callback) {
				if (typeof code === 'function') { callback = code; code = 0; }
				if (typeof callback === 'function') this.once('close', callback);
				if (!this.closed) {
					this.rstCode = Number(code) || 0;
					__ggsH2ServerCloseStream(this.__nativeId, this.rstCode);
					this.closed = true;
					this.destroyed = true;
					nativeRoutes.delete(this.__nativeId);
					tick(() => this.emit('close'));
				}
				return this;
			}
		}

		class ClientHttp2Session extends EventEmitter {
			constructor(authority, options = {}) {
				super();
				const u = new URL(authority);
				this.__authorityUrl = u;
				this.encrypted = u.protocol === 'https:';
				this.alpnProtocol = 'h2';
				this.closed = false;
				this.destroyed = false;
				this.connecting = true;
				this.originSet = [u.origin];
				this.localSettings = getDefaultSettings();
				this.remoteSettings = getDefaultSettings();
				this.__pingCallbacks = new Map();
				this.__nextPingId = 1;
				this.__id = __ggsH2Connect(u.href, options);
				nativeRoutes.set(this.__id, (event, data, bytes) => this.__onNative(event, data, bytes));
			}
			__onNative(event, data, bytes) {
				switch (event) {
					case 'connect':
						this.connecting = false;
						this.alpnProtocol = data?.alpnProtocol ?? 'h2';
						this.emit('connect', this, null);
						this.emit('remoteSettings', this.remoteSettings);
						break;
					case 'ping': {
						const cb = this.__pingCallbacks.get(data.callbackId);
						this.__pingCallbacks.delete(data.callbackId);
						if (cb) cb(data.ok ? null : new Error('ping failed'), data.rtt ?? 0, Buffer.from(bytes ?? []));
						break;
					}
					case 'error':
						this.emit('error', netError(data));
						break;
					case 'close':
						nativeRoutes.delete(this.__id);
						if (!this.closed) {
							this.closed = true;
							this.destroyed = true;
							this.emit('close');
						}
						break;
				}
			}
			request(headers = {}, options = {}) {
				if (this.closed || this.destroyed) throw Object.assign(new Error('The session has been destroyed'), { code: 'ERR_HTTP2_INVALID_SESSION' });
				const method = String(headers[':method'] ?? 'GET').toUpperCase();
				const path = String(headers[':path'] ?? '/');
				const scheme = String(headers[':scheme'] ?? this.__authorityUrl.protocol.replace(/:$/, ''));
				const authority = String(headers[':authority'] ?? this.__authorityUrl.host);
				const endStream = options.endStream !== undefined ? Boolean(options.endStream) : (method === 'GET' || method === 'HEAD');
				const streamId = __ggsH2Request(this.__id, {
					method,
					path,
					scheme,
					authority,
					headers: h2HeaderPairs(headers),
					endStream
				});
				return new ClientHttp2Stream(this, streamId, headers, endStream);
			}
			ping(payload, callback) {
				if (typeof payload === 'function') { callback = payload; payload = undefined; }
				const bytes = payload === undefined ? Buffer.alloc(8) : toBytes(payload);
				const cbId = this.__nextPingId++;
				if (typeof callback === 'function') this.__pingCallbacks.set(cbId, callback);
				return __ggsH2SessionPing(this.__id, cbId, bytes);
			}
			settings(settings, callback) {
				Object.assign(this.localSettings, settings ?? {});
				if (typeof callback === 'function') tick(() => callback(null, this.localSettings, 0));
				return this;
			}
			setTimeout(ms, callback) {
				if (typeof callback === 'function' && Number(ms) > 0) {
					const timer = setTimeout(() => { if (!this.closed) this.emit('timeout'); }, Number(ms));
					this.once('close', () => clearTimeout(timer));
				}
				return this;
			}
			close(callback) {
				if (typeof callback === 'function') this.once('close', callback);
				if (!this.closed) __ggsH2SessionClose(this.__id, false);
				return this;
			}
			destroy(error) {
				if (error) tick(() => this.emit('error', error));
				if (!this.closed) {
					__ggsH2SessionClose(this.__id, true);
					this.closed = true;
					this.destroyed = true;
					nativeRoutes.delete(this.__id);
					tick(() => this.emit('close'));
				}
				return this;
			}
			ref() { return this; }
			unref() { return this; }
		}

		class Http2Server extends EventEmitter {
			constructor(options = {}, listener) {
				super();
				if (typeof options === 'function') { listener = options; options = {}; }
				this.__options = options ?? {};
				this.__id = null;
				this.__address = null;
				if (typeof listener === 'function') this.on('request', listener);
			}
			get listening() { return this.__id !== null; }
			listen(...args) {
				let port = 0;
				let host;
				const callback = typeof args[args.length - 1] === 'function' ? args.pop() : undefined;
				if (typeof args[0] === 'object' && args[0] !== null) {
					port = args[0].port ?? 0;
					host = args[0].host;
				} else {
					port = args[0] ?? 0;
					if (typeof args[1] === 'string') host = args[1];
				}
				if (callback) this.once('listening', callback);
				let info;
				try {
					info = __ggsH2Listen({
						host: host ?? '0.0.0.0',
						port: Number(port) || 0,
						cert: this.__options.cert ? String(this.__options.cert) : undefined,
						key: this.__options.key ? String(this.__options.key) : undefined
					});
				} catch (err) {
					tick(() => this.emit('error', nativeThrow(err)));
					return this;
				}
				this.__id = info.id;
				this.__address = { address: info.address, family: info.family, port: info.port };
				nativeRoutes.set(info.id, (event, data) => {
					if (event !== 'stream') return;
					const hdrs = h2HeaderObject(data.headers);
					const stream = new ServerHttp2Stream(this, data.streamId);
					this.emit('stream', stream, hdrs, 0);
					if (this.listenerCount('request') > 0) {
						const req = new IncomingMessage(stream);
						req.httpVersion = '2.0';
						req.httpVersionMajor = 2;
						req.httpVersionMinor = 0;
						req.method = hdrs[':method'] ?? 'GET';
						req.url = hdrs[':path'] ?? '/';
						req.headers = hdrs;
						req.stream = stream;
						stream.on('data', (c) => req.push(c));
						stream.on('end', () => { req.complete = true; req.push(null); });
						const res = new Writable({
							write(chunk, enc, cb) { stream.write(chunk, enc, cb); },
							final(cb) { stream.end(cb); }
						});
						res.statusCode = 200;
						res.stream = stream;
						res.__hdrs = Object.create(null);
						res.setHeader = (k, v) => { res.__hdrs[String(k).toLowerCase()] = v; return res; };
						res.writeHead = (code, h = {}) => { res.statusCode = code; Object.assign(res.__hdrs, h); stream.respond({ ':status': res.statusCode, ...res.__hdrs }); return res; };
						const origWrite = res.write.bind(res);
						res.write = (c, e, cb) => { if (!stream.headersSent) stream.respond({ ':status': res.statusCode, ...res.__hdrs }); return origWrite(c, e, cb); };
						const origEnd = res.end.bind(res);
						res.end = (c, e, cb) => { if (!stream.headersSent) stream.respond({ ':status': res.statusCode, ...res.__hdrs }); return origEnd(c, e, cb); };
						this.emit('request', req, res);
					}
				});
				tick(() => this.emit('listening'));
				return this;
			}
			address() { return this.__address; }
			setTimeout() { return this; }
			close(callback) {
				if (this.__id === null) {
					if (typeof callback === 'function') tick(() => callback());
					return this;
				}
				nativeRoutes.delete(this.__id);
				__ggsH2CloseServer(this.__id);
				this.__id = null;
				if (typeof callback === 'function') this.once('close', callback);
				tick(() => this.emit('close'));
				return this;
			}
			ref() { return this; }
			unref() { return this; }
		}

		builtins.http2 = {
			constants: h2Constants,
			sensitiveHeaders,
			getDefaultSettings,
			getPackedSettings,
			getUnpackedSettings,
			Http2Session: ClientHttp2Session,
			ClientHttp2Session,
			Http2Stream,
			ClientHttp2Stream,
			ServerHttp2Stream,
			Http2Server,
			connect(authority, options, listener) {
				if (typeof options === 'function') { listener = options; options = {}; }
				const session = new ClientHttp2Session(String(authority), options ?? {});
				if (typeof listener === 'function') session.once('connect', listener);
				return session;
			},
			createServer(options, onRequestHandler) {
				return new Http2Server(options, onRequestHandler);
			},
			createSecureServer(options, onRequestHandler) {
				return new Http2Server(options, onRequestHandler);
			}
		};
	})();

	/* tls — full native TLS client/server sockets backed by tokio-rustls. */
	(() => {
		class TLSSocket extends Duplex {
			constructor(nativeId, meta = {}) {
				super();
				this.__id = nativeId;
				this.encrypted = true;
				this.authorized = meta.authorized ?? true;
				this.authorizationError = null;
				this.alpnProtocol = meta.alpnProtocol ?? false;
				this.servername = meta.servername ?? '';
				this.localAddress = meta.localAddress ?? '127.0.0.1';
				this.localPort = meta.localPort ?? 0;
				this.remoteAddress = meta.remoteAddress;
				this.remotePort = meta.remotePort;
				this.connecting = Boolean(meta.connecting);
				this.__closed = false;
				nativeRoutes.set(nativeId, (event, data, bytes) => this.__onNative(event, data, bytes));
			}
			__onNative(event, data, bytes) {
				switch (event) {
					case 'secureConnect':
						this.connecting = false;
						this.authorized = Boolean(data?.authorized ?? true);
						this.alpnProtocol = data?.alpnProtocol ?? false;
						if (data?.localAddress) this.localAddress = data.localAddress;
						if (data?.localPort) this.localPort = data.localPort;
						if (data?.remoteAddress) this.remoteAddress = data.remoteAddress;
						if (data?.remotePort) this.remotePort = data.remotePort;
						this.emit('connect');
						this.emit('secureConnect');
						break;
					case 'data':
						this.push(Buffer.from(bytes));
						break;
					case 'end':
						this.push(null);
						break;
					case 'error':
						this.destroy(netError(data));
						break;
					case 'close':
						nativeRoutes.delete(this.__id);
						if (!this.__closed) {
							this.__closed = true;
							this.destroyed = true;
							this.emit('close', false);
						}
						break;
				}
			}
			_write(chunk, encoding, callback) {
				if (this.__closed || this.destroyed) return callback(netError({ code: 'EPIPE', message: 'TLS socket closed' }));
				__ggsTlsWrite(this.__id, toBytes(chunk, encoding));
				callback();
			}
			_final(callback) {
				if (!this.__closed) __ggsTlsEnd(this.__id);
				callback();
			}
			_destroy(error, callback) {
				if (!this.__closed) {
					this.__closed = true;
					nativeRoutes.delete(this.__id);
					__ggsTlsDestroy(this.__id);
				}
				callback(error);
			}
			address() { return { address: this.localAddress, family: 'IPv4', port: this.localPort }; }
			getProtocol() { return 'TLSv1.3'; }
			getPeerCertificate() { return {}; }
			getCipher() { return { name: 'TLS_AES_256_GCM_SHA384', standardName: 'TLS_AES_256_GCM_SHA384', version: 'TLSv1.3' }; }
			setNoDelay() { return this; }
			setKeepAlive() { return this; }
			setTimeout(ms, cb) {
				if (typeof cb === 'function' && Number(ms) > 0) {
					const t = setTimeout(() => { if (!this.__closed) this.emit('timeout'); }, Number(ms));
					this.once('close', () => clearTimeout(t));
				}
				return this;
			}
			ref() { return this; }
			unref() { return this; }
		}

		class TlsServer extends EventEmitter {
			constructor(options = {}, listener) {
				super();
				if (typeof options === 'function') { listener = options; options = {}; }
				this.__options = options ?? {};
				this.__id = null;
				this.__address = null;
				this.__sockets = new Set();
				if (typeof listener === 'function') this.on('secureConnection', listener);
			}
			get listening() { return this.__id !== null; }
			listen(...args) {
				let port = 0;
				let host;
				const callback = typeof args[args.length - 1] === 'function' ? args.pop() : undefined;
				if (typeof args[0] === 'object' && args[0] !== null) { port = args[0].port ?? 0; host = args[0].host; }
				else { port = args[0] ?? 0; if (typeof args[1] === 'string') host = args[1]; }
				if (callback) this.once('listening', callback);
				let info;
				try {
					info = __ggsTlsListen({
						host: host ?? '0.0.0.0',
						port: Number(port) || 0,
						cert: this.__options.cert ? String(this.__options.cert) : undefined,
						key: this.__options.key ? String(this.__options.key) : undefined,
						ALPNProtocols: Array.isArray(this.__options.ALPNProtocols) ? this.__options.ALPNProtocols.map(String) : undefined
					});
				} catch (err) {
					tick(() => this.emit('error', nativeThrow(err)));
					return this;
				}
				this.__id = info.id;
				this.__address = { address: info.address, family: info.family, port: info.port };
				nativeRoutes.set(info.id, (event, data) => {
					if (event !== 'secureConnection') return;
					const sock = new TLSSocket(data.socketId, {
						authorized: true,
						alpnProtocol: data.alpnProtocol ?? false,
						localAddress: data.localAddress,
						localPort: data.localPort,
						remoteAddress: data.remoteAddress,
						remotePort: data.remotePort,
						connecting: false
					});
					this.__sockets.add(sock);
					sock.once('close', () => this.__sockets.delete(sock));
					this.emit('secureConnection', sock);
				});
				tick(() => this.emit('listening'));
				return this;
			}
			address() { return this.__address; }
			setTimeout(ms, cb) { this.timeout = Number(ms) || 0; if (typeof cb === 'function') this.on('timeout', cb); return this; }
			closeAllConnections() { for (const s of this.__sockets) s.destroy(); }
			closeIdleConnections() { }
			close(callback) {
				if (this.__id === null) { if (typeof callback === 'function') tick(() => callback()); return this; }
				nativeRoutes.delete(this.__id);
				__ggsTlsCloseServer(this.__id);
				this.__id = null;
				if (typeof callback === 'function') this.once('close', callback);
				tick(() => this.emit('close'));
				return this;
			}
			ref() { return this; }
			unref() { return this; }
		}

		builtins.tls = {
			TLSSocket,
			Server: TlsServer,
			DEFAULT_MIN_VERSION: 'TLSv1.2',
			DEFAULT_MAX_VERSION: 'TLSv1.3',
			rootCertificates: [],
			createSecureContext: (options = {}) => ({ context: { ...options } }),
			connect(...args) {
				let options = {};
				let callback;
				if (typeof args[0] === 'number' || typeof args[0] === 'string') {
					options.port = Number(args[0]);
					if (typeof args[1] === 'string') { options.host = args[1]; options = { ...options, ...(typeof args[2] === 'object' ? args[2] : {}) }; callback = typeof args[2] === 'function' ? args[2] : args[3]; }
					else if (typeof args[1] === 'object' && args[1] !== null) { options = { ...args[1], port: options.port }; callback = args[2]; }
					else if (typeof args[1] === 'function') { callback = args[1]; }
				} else if (typeof args[0] === 'object' && args[0] !== null) {
					options = { ...args[0] };
					callback = typeof args[1] === 'function' ? args[1] : undefined;
				}
				const host = options.host ?? 'localhost';
				const port = Number(options.port ?? 443);
				const servername = options.servername ?? host;
				const id = __ggsTlsConnect({
					host,
					port,
					servername,
					rejectUnauthorized: options.rejectUnauthorized !== false,
					ALPNProtocols: Array.isArray(options.ALPNProtocols) ? options.ALPNProtocols.map(String) : undefined
				});
				const socket = new TLSSocket(id, { servername, connecting: true, authorized: options.rejectUnauthorized !== false });
				if (typeof callback === 'function') socket.once('secureConnect', callback);
				return socket;
			},
			createServer(options, listener) {
				return new TlsServer(options, listener);
			}
		};
	})();

	/* zlib — full native gzip / deflate / deflateRaw / unzip / brotli / crc32 over flate2 + brotli + crc32fast. */
	(() => {
		const zlibConstants = {
			Z_NO_FLUSH: 0, Z_PARTIAL_FLUSH: 1, Z_SYNC_FLUSH: 2, Z_FULL_FLUSH: 3, Z_FINISH: 4, Z_BLOCK: 5,
			Z_OK: 0, Z_STREAM_END: 1, Z_NEED_DICT: 2, Z_ERRNO: -1, Z_STREAM_ERROR: -2, Z_DATA_ERROR: -3, Z_MEM_ERROR: -4, Z_BUF_ERROR: -5, Z_VERSION_ERROR: -6,
			Z_NO_COMPRESSION: 0, Z_BEST_SPEED: 1, Z_BEST_COMPRESSION: 9, Z_DEFAULT_COMPRESSION: -1,
			Z_FILTERED: 1, Z_HUFFMAN_ONLY: 2, Z_RLE: 3, Z_FIXED: 4, Z_DEFAULT_STRATEGY: 0,
			BROTLI_OPERATION_PROCESS: 0, BROTLI_OPERATION_FLUSH: 1, BROTLI_OPERATION_FINISH: 2, BROTLI_OPERATION_EMIT_METADATA: 3,
			BROTLI_PARAM_QUALITY: 1, BROTLI_DEFAULT_QUALITY: 11, BROTLI_MIN_QUALITY: 0, BROTLI_MAX_QUALITY: 11
		};
		const levelOf = (options) => {
			if (!options || typeof options !== 'object') return -1;
			if (typeof options.level === 'number') return options.level;
			if (options.params && typeof options.params[zlibConstants.BROTLI_PARAM_QUALITY] === 'number') return options.params[zlibConstants.BROTLI_PARAM_QUALITY];
			return -1;
		};
		const runSync = (op, input, options) => Buffer.from(__ggsZlibTransform(op, toBytes(input), levelOf(options)));
		const runAsync = (op, input, options, cb) => {
			if (typeof options === 'function') { cb = options; options = undefined; }
			tick(() => {
				try {
					const out = runSync(op, input, options);
					if (typeof cb === 'function') cb(null, out);
				} catch (err) {
					if (typeof cb === 'function') cb(nativeThrow(err));
				}
			});
		};
		class ZlibTransform extends Transform {
			constructor(op, options = {}) {
				super(options);
				this.__op = op;
				this.__options = options ?? {};
				this.__chunks = [];
				this.bytesWritten = 0;
			}
			_transform(chunk, encoding, callback) {
				const bytes = toBytes(chunk, encoding);
				this.bytesWritten += bytes.length;
				this.__chunks.push(Buffer.from(bytes));
				callback();
			}
			_flush(callback) {
				try {
					const combined = Buffer.concat(this.__chunks);
					this.__chunks = [];
					const out = runSync(this.__op, combined, this.__options);
					if (out.length > 0) this.push(out);
					callback();
				} catch (err) {
					callback(nativeThrow(err));
				}
			}
			flush(_kind, cb) {
				if (typeof _kind === 'function') cb = _kind;
				if (typeof cb === 'function') tick(cb);
			}
			close(cb) {
				this.destroy();
				if (typeof cb === 'function') tick(cb);
			}
		}
		const makeClass = (op) => class extends ZlibTransform { constructor(options) { super(op, options); } };
		const Gzip = makeClass('gzip');
		const Gunzip = makeClass('gunzip');
		const Deflate = makeClass('deflate');
		const Inflate = makeClass('inflate');
		const DeflateRaw = makeClass('deflateRaw');
		const InflateRaw = makeClass('inflateRaw');
		const Unzip = makeClass('unzip');
		const BrotliCompress = makeClass('brotliCompress');
		const BrotliDecompress = makeClass('brotliDecompress');
		builtins.zlib = {
			constants: zlibConstants,
			...zlibConstants,
			Gzip, Gunzip, Deflate, Inflate, DeflateRaw, InflateRaw, Unzip, BrotliCompress, BrotliDecompress,
			createGzip: (o) => new Gzip(o),
			createGunzip: (o) => new Gunzip(o),
			createDeflate: (o) => new Deflate(o),
			createInflate: (o) => new Inflate(o),
			createDeflateRaw: (o) => new DeflateRaw(o),
			createInflateRaw: (o) => new InflateRaw(o),
			createUnzip: (o) => new Unzip(o),
			createBrotliCompress: (o) => new BrotliCompress(o),
			createBrotliDecompress: (o) => new BrotliDecompress(o),
			gzip: (b, o, cb) => runAsync('gzip', b, o, cb),
			gunzip: (b, o, cb) => runAsync('gunzip', b, o, cb),
			deflate: (b, o, cb) => runAsync('deflate', b, o, cb),
			inflate: (b, o, cb) => runAsync('inflate', b, o, cb),
			deflateRaw: (b, o, cb) => runAsync('deflateRaw', b, o, cb),
			inflateRaw: (b, o, cb) => runAsync('inflateRaw', b, o, cb),
			unzip: (b, o, cb) => runAsync('unzip', b, o, cb),
			brotliCompress: (b, o, cb) => runAsync('brotliCompress', b, o, cb),
			brotliDecompress: (b, o, cb) => runAsync('brotliDecompress', b, o, cb),
			gzipSync: (b, o) => runSync('gzip', b, o),
			gunzipSync: (b, o) => runSync('gunzip', b, o),
			deflateSync: (b, o) => runSync('deflate', b, o),
			inflateSync: (b, o) => runSync('inflate', b, o),
			deflateRawSync: (b, o) => runSync('deflateRaw', b, o),
			inflateRawSync: (b, o) => runSync('inflateRaw', b, o),
			unzipSync: (b, o) => runSync('unzip', b, o),
			brotliCompressSync: (b, o) => runSync('brotliCompress', b, o),
			brotliDecompressSync: (b, o) => runSync('brotliDecompress', b, o),
			crc32: (data, value = 0) => __ggsZlibCrc32(toBytes(data), Number(value) || 0)
		};
	})();

	/* worker_threads.Worker — real multi-threaded OS worker threads with parentPort messaging. */
	(() => {
		let workerParentPort = null;
		globalThis.__ggsInitWorkerContext = (meta) => {
			builtins.worker_threads.isMainThread = false;
			builtins.worker_threads.threadId = meta.threadId;
			builtins.worker_threads.workerData = meta.workerData;
			const port = new EventEmitter();
			port.__closed = false;
			port.__refed = true;
			port.postMessage = (value) => {
				if (!port.__closed) __ggsParentPortPostMessage(meta.workerId, value);
			};
			port.close = () => {
				if (!port.__closed) {
					port.__closed = true;
					nativeRoutes.delete(1);
					__ggsParentPortClose(meta.workerId);
					tick(() => port.emit('close'));
				}
			};
			port.ref = () => { port.__refed = true; return port; };
			port.unref = () => { port.__refed = false; return port; };
			port.start = () => {};
			nativeRoutes.set(1, (event, data) => {
				if (event === 'message') port.emit('message', data);
			});
			workerParentPort = port;
			builtins.worker_threads.parentPort = port;
		};
		globalThis.__ggsWorkerKeepAlive = () => {
			if (!workerParentPort || workerParentPort.__closed || !workerParentPort.__refed) return false;
			return workerParentPort.listenerCount('message') > 0;
		};
		globalThis.__ggsEvalWorkerScript = (script, cwd) => {
			const baseDir = cwd || process.cwd();
			const filename = path.join(baseDir, '[worker eval]');
			const req = builtins.module.createRequire(filename);
			const mod = { exports: {} };
			new Function('require', 'module', 'exports', '__filename', '__dirname', script)(req, mod, mod.exports, filename, baseDir);
		};

		class Worker extends EventEmitter {
			constructor(filename, options = {}) {
				super();
				const script = filename instanceof URL ? fileURLToPath(filename) : String(filename);
				const info = __ggsWorkerSpawn({
					script,
					eval: Boolean(options?.eval),
					workerData: options?.workerData ?? null,
					cwd: process.cwd()
				});
				this.__id = info.id;
				this.threadId = info.threadId;
				this.__exited = false;
				this.__exitPromise = new Promise((resolve) => { this.__resolveExit = resolve; });
				nativeRoutes.set(this.__id, (event, data) => {
					if (event === 'online') this.emit('online');
					else if (event === 'message') this.emit('message', data);
					else if (event === 'error') this.emit('error', new Error(data?.message ?? 'worker error'));
					else if (event === 'exit') {
						nativeRoutes.delete(this.__id);
						if (!this.__exited) {
							this.__exited = true;
							const code = Number(data?.code ?? 0);
							this.__resolveExit(code);
							this.emit('exit', code);
						}
					}
				});
			}
			postMessage(value) {
				if (!this.__exited) __ggsWorkerPostMessage(this.__id, value);
			}
			terminate() {
				if (!this.__exited) __ggsWorkerTerminate(this.__id);
				return this.__exitPromise;
			}
			ref() { return this; }
			unref() { return this; }
		}
		builtins.worker_threads.Worker = Worker;
	})();

	/* Global WebSocket (Node 22 built-in, RFC 6455 client over net.connect / tls.connect). */
	if (typeof globalThis.WebSocket === 'undefined') {
		const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
		const makeWsFrame = (opcode, payloadBuf) => {
			const len = payloadBuf.length;
			const mask = crypto.randomBytes(4);
			let header;
			if (len < 126) {
				header = Buffer.alloc(6);
				header[0] = 0x80 | (opcode & 0x0f);
				header[1] = 0x80 | len;
				mask.copy(header, 2);
			} else if (len < 65536) {
				header = Buffer.alloc(8);
				header[0] = 0x80 | (opcode & 0x0f);
				header[1] = 0x80 | 126;
				header.writeUInt16BE(len, 2);
				mask.copy(header, 4);
			} else {
				header = Buffer.alloc(14);
				header[0] = 0x80 | (opcode & 0x0f);
				header[1] = 0x80 | 127;
				header.writeUInt32BE(0, 2);
				header.writeUInt32BE(len >>> 0, 6);
				mask.copy(header, 10);
			}
			const masked = Buffer.alloc(len);
			for (let i = 0; i < len; i++) masked[i] = payloadBuf[i] ^ mask[i & 3];
			return Buffer.concat([header, masked]);
		};

		class WebSocket extends EventTarget {
			static CONNECTING = 0;
			static OPEN = 1;
			static CLOSING = 2;
			static CLOSED = 3;
			constructor(url, protocols) {
				super();
				const u = new URL(String(url));
				if (u.protocol !== 'ws:' && u.protocol !== 'wss:') {
					throw new SyntaxError(`The URL's scheme must be either 'ws' or 'wss'. '${u.protocol}' is not allowed.`);
				}
				this.url = u.href;
				this.readyState = 0;
				this.bufferedAmount = 0;
				this.extensions = '';
				this.protocol = '';
				this.binaryType = 'blob';
				this.onopen = null;
				this.onmessage = null;
				this.onerror = null;
				this.onclose = null;
				this.CONNECTING = 0; this.OPEN = 1; this.CLOSING = 2; this.CLOSED = 3;
				const protoList = Array.isArray(protocols) ? protocols : (typeof protocols === 'string' ? [protocols] : []);
				const isTls = u.protocol === 'wss:';
				const host = u.hostname;
				const port = Number(u.port || (isTls ? 443 : 80));
				const path = (u.pathname || '/') + (u.search || '');
				const key = crypto.randomBytes(16).toString('base64');
				const expectedAccept = crypto.createHash('sha1').update(key + WS_GUID).digest('base64');
				const sock = isTls
					? builtins.tls.connect({ host, port, servername: host, rejectUnauthorized: false })
					: builtins.net.connect({ host, port });
				this.__sock = sock;
				let handshakeDone = false;
				let buf = Buffer.alloc(0);
				let fragOpcode = 0;
				let fragChunks = [];

				const fire = (type, init = {}) => {
					const ev = Object.assign(new Event(type), init);
					this.dispatchEvent(ev);
				};
				const finishClose = (code = 1000, reason = '', wasClean = true) => {
					if (this.readyState === 3) return;
					this.readyState = 3;
					fire('close', { code, reason, wasClean });
				};
				const sendHandshake = () => {
					const lines = [
						`GET ${path} HTTP/1.1`,
						`Host: ${u.host}`,
						'Upgrade: websocket',
						'Connection: Upgrade',
						`Sec-WebSocket-Key: ${key}`,
						'Sec-WebSocket-Version: 13'
					];
					if (protoList.length) lines.push(`Sec-WebSocket-Protocol: ${protoList.join(', ')}`);
					sock.write(lines.join('\r\n') + '\r\n\r\n');
				};
				sock.once(isTls ? 'secureConnect' : 'connect', sendHandshake);
				sock.on('error', (err) => {
					fire('error', { error: err, message: err?.message ?? String(err) });
					finishClose(1006, '', false);
				});
				sock.on('close', () => finishClose(1006, '', false));
				sock.on('data', (chunk) => {
					buf = Buffer.concat([buf, Buffer.from(chunk)]);
					if (!handshakeDone) {
						const sep = buf.indexOf('\r\n\r\n');
						if (sep === -1) return;
						const head = buf.subarray(0, sep).toString('utf8');
						buf = buf.subarray(sep + 4);
						const lines = head.split('\r\n');
						if (!lines[0] || !lines[0].includes('101')) {
							fire('error', { message: `WebSocket handshake failed: ${lines[0] ?? 'invalid response'}` });
							sock.destroy();
							return;
						}
						const hdrs = Object.create(null);
						for (let i = 1; i < lines.length; i++) {
							const idx = lines[i].indexOf(':');
							if (idx > 0) hdrs[lines[i].slice(0, idx).trim().toLowerCase()] = lines[i].slice(idx + 1).trim();
						}
						if (hdrs['sec-websocket-accept'] && hdrs['sec-websocket-accept'] !== expectedAccept) {
							fire('error', { message: 'WebSocket Sec-WebSocket-Accept mismatch' });
							sock.destroy();
							return;
						}
						this.protocol = hdrs['sec-websocket-protocol'] ?? '';
						handshakeDone = true;
						this.readyState = 1;
						fire('open');
					}
					while (buf.length >= 2) {
						const b0 = buf[0];
						const b1 = buf[1];
						const fin = (b0 & 0x80) !== 0;
						const opcode = b0 & 0x0f;
						const masked = (b1 & 0x80) !== 0;
						let payloadLen = b1 & 0x7f;
						let offset = 2;
						if (payloadLen === 126) {
							if (buf.length < 4) return;
							payloadLen = buf.readUInt16BE(2);
							offset = 4;
						} else if (payloadLen === 127) {
							if (buf.length < 10) return;
							payloadLen = buf.readUInt32BE(6);
							offset = 10;
						}
						if (masked) offset += 4;
						if (buf.length < offset + payloadLen) return;
						let payload = Buffer.from(buf.subarray(offset, offset + payloadLen));
						if (masked) {
							const m = buf.subarray(offset - 4, offset);
							for (let i = 0; i < payload.length; i++) payload[i] ^= m[i & 3];
						}
						buf = buf.subarray(offset + payloadLen);
						if (opcode === 0x9) {
							sock.write(makeWsFrame(0xA, payload));
						} else if (opcode === 0xA) {
							// pong
						} else if (opcode === 0x8) {
							const code = payload.length >= 2 ? payload.readUInt16BE(0) : 1005;
							const reason = payload.length > 2 ? payload.subarray(2).toString('utf8') : '';
							if (this.readyState === 1) {
								this.readyState = 2;
								sock.write(makeWsFrame(0x8, payload.subarray(0, 2)));
							}
							sock.end();
							finishClose(code, reason, true);
							return;
						} else {
							const effOpcode = opcode === 0 ? fragOpcode : opcode;
							if (!fin) {
								if (opcode !== 0) fragOpcode = opcode;
								fragChunks.push(payload);
							} else {
								if (fragChunks.length) {
									fragChunks.push(payload);
									payload = Buffer.concat(fragChunks);
									fragChunks = [];
									fragOpcode = 0;
								}
								const data = effOpcode === 1
									? payload.toString('utf8')
									: (this.binaryType === 'arraybuffer'
										? payload.buffer.slice(payload.byteOffset, payload.byteOffset + payload.byteLength)
										: new Blob([payload]));
								fire('message', { data, origin: u.origin });
							}
						}
					}
				});
			}
			send(data) {
				if (this.readyState !== 1) throw new Error('WebSocket is not open');
				if (typeof data === 'string') {
					this.__sock.write(makeWsFrame(0x1, Buffer.from(data, 'utf8')));
				} else {
					this.__sock.write(makeWsFrame(0x2, Buffer.from(toBytes(data))));
				}
			}
			close(code = 1000, reason = '') {
				if (this.readyState === 2 || this.readyState === 3) return;
				this.readyState = 2;
				const reasonBytes = Buffer.from(String(reason), 'utf8');
				const payload = Buffer.alloc(2 + reasonBytes.length);
				payload.writeUInt16BE(Number(code) || 1000, 0);
				reasonBytes.copy(payload, 2);
				try { this.__sock.write(makeWsFrame(0x8, payload)); } catch { }
				setTimeout(() => { if (this.readyState !== 3) this.__sock.end(); }, 250);
			}
		}
		globalThis.WebSocket = WebSocket;
	}

	/* path/posix and path/win32 — the one honest platform implementation. */
	builtins['path/posix'] = path.posix;
	builtins['path/win32'] = path;

	/* process — the members the libraries read beyond the prelude's core. */
	process.features = { inspector: false, ipv6: true, tls: true, typescript: false };
	process.noDeprecation = false;
	process.throwDeprecation = false;
	process.release = { name: 'node', lts: 'Jod' };
	process.config = { variables: {} };
	process.execArgv = [];
	process.exitCode = undefined;
	process.title = 'node';
	process.emitWarning = (warning, type) => {
		const text = warning instanceof Error ? `${warning.name}: ${warning.message}` : `${type ?? 'Warning'}: ${String(warning)}`;
		console.warn(text);
	};
	process.memoryUsage = Object.assign(() => ({ rss: 0, heapTotal: 0, heapUsed: 0, external: 0, arrayBuffers: 0 }), { rss: () => 0 });
	// cpuUsage — telemetry collectors sample it at construction (kimi-code's metrics
	// sink); the honest zeros shape like memoryUsage's.
	process.cpuUsage = (previous) => {
		void previous;
		return { user: 0, system: 0 };
	};
	process.uptime = () => performance.now() / 1000;
	process.hrtime = Object.assign(
		(previous) => {
			const now = __ggsProcessNow();
			const seconds = Math.floor(now / 1000);
			const nanos = Math.round((now - seconds * 1000) * 1e6);
			if (!previous) return [seconds, nanos];
			let ds = seconds - previous[0];
			let dn = nanos - previous[1];
			if (dn < 0) {
				ds -= 1;
				dn += 1e9;
			}
			return [ds, dn];
		},
		{ bigint: process.hrtime.bigint }
	);
	process.getuid = process.getuid ?? (() => 0);
	process.getgid = process.getgid ?? (() => 0);
	process.stdin = process.stdin ?? Object.assign(new Readable(), { isTTY: false, fd: 0 });
	process.stdout.fd = 1;
	process.stderr.fd = 2;
	process.stdout.on = process.stdout.on ?? (() => process.stdout);
	process.stderr.on = process.stderr.on ?? (() => process.stderr);
	process.binding = (name) => {
		throw new Error(`process.binding('${name}') is not available in the ggs-node runtime`);
	};

	/* The `import.meta` members a module's code reads — installed by the ESM loader
	 * (`esm.rs`) on first access, with the module's own path. */
	globalThis.__ggsInitImportMeta = (meta, filename) => {
		meta.url = url.pathToFileURL(filename).href;
		meta.filename = filename;
		meta.dirname = path.dirname(filename);
		meta.resolve = (specifier) => {
			if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(specifier) && !/^[A-Za-z]:[\\/]/.test(specifier)) return specifier;
			return url.pathToFileURL(__ggsResolve(meta.dirname, specifier)).href;
		};
	};
})();

globalThis.global = globalThis;

/* The per-module `require` factory the Rust loader calls: the parent directory is bound
 * into a closure, so a function a module exports and runs later still requires from home.
 * `cache` is per-runtime (the Rust side holds the real one) and kept for shape. */
globalThis.__ggsMakeRequire = (parentDir) => {
	const req = (specifier) => __ggsRequire(parentDir, specifier);
	req.resolve = (specifier) => __ggsResolve(parentDir, specifier);
	req.cache = {};
	req.extensions = { '.js': null, '.json': null, '.node': null };
	return req;
};

/* The EventEmitter maker the Rust child-process module uses for a child's own emitter and
 * its stdout/stderr streams. */
globalThis.__ggsNewEmitter = () => new EventEmitter();

globalThis.__ggsBufferClass = globalThis.__ggsBufferClass ?? globalThis.Buffer;
