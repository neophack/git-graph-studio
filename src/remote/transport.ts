// The remote workbench's one connection (docs/ggs-remote-plan.md §6, §9.4): ggs-remote/1
// frames over a binary WebSocket — invokes and their results, Channel messages, events —
// with credit flow control, a heartbeat, leading-edge batching of small uplink frames and
// resume after a dropped network (a phone going to the background, a network change).
import {
	canDeflate,
	CHANNEL_PREFIX,
	COMPRESS_THRESHOLD,
	decodeFrames,
	deflate,
	encodeFrames,
	encodeRawInvoke,
	Enc,
	encOf,
	FLAG,
	type Frame,
	frameJson,
	frameMsgpack,
	HEADER_LEN,
	inflate,
	jsonFrame,
	makeFrame,
	MAX_PAYLOAD,
	msgpackFrame,
	Reassembler,
	splitFrame,
	T
} from './frame';
import { leavingPage } from './backStack';
import { countBytes, frameBytes, nameKey, newTrafficStats, type TrafficStats } from './traffic';

export interface Attached {
	instance: string;
	version: string;
	assetBase: string;
	ggsBase: string;
	frontendId: string;
}

export interface InstanceInfo {
	id: string;
	title: string;
	folders: string[];
	version: string;
	visible: boolean;
	/** The PC window is minimized (docs/remote-client-plan.md §17.4) — its own badge in
	 *  the window lists, beside shown and hidden. Absent from an older daemon's frames. */
	minimized?: boolean;
	remoteSessions: number;
	startedAt: number;
	state: string;
	summary?: { tabs?: { path: string; dirty: boolean; active: boolean }[]; terminals?: number; dirty?: number; scmChanges?: number };
}

export interface Notice {
	kind: string;
	instance?: string;
	stream?: number;
	dirty?: string[];
	message?: string;
}

type Pending = { resolve(value: unknown): void; reject(error: unknown): void; cmd: string };
export type EventHandler = (event: { event: string; id: number; payload: unknown }) => void;

export interface TransportOptions {
	/** The daemon's base path (`/` on the LAN, `/u/<uuid>/` through a Hub). */
	basePath: string;
	instance: string;
	/** Injected for tests; defaults to the real WebSocket. */
	createSocket?: (url: string) => WebSocket;
	/** Injected for tests; defaults to `GET {basePath}api/session`. */
	fetchSession?: () => Promise<{ csrf: string } | null>;
	/** What to do on a terminal close (4401 → login, 4410 → picker). */
	navigate?: (to: 'login' | 'picker', reason: string) => void;
	/** The link dropped and the retry loop took over (frames queue meanwhile) — the
	 *  workbench says so instead of looking merely frozen. */
	onOffline?: () => void;
	/** A retry landed; the queued frames are on their way again. */
	onOnline?: () => void;
	formFactor?: string;
	dataSaver?: boolean;
	/** Injected for tests: how long connect() waits for ATTACHED before giving up. */
	attachTimeoutMs?: number;
}

/** Frames up to this size ride the uplink batch window (§6.4: keystrokes). */
const BATCH_MAX = 512;
const BATCH_WINDOW_MS = 16;
const CREDIT_EVERY = 256 * 1024;
const HEARTBEAT_MS = 20_000;
const HIDDEN_HEARTBEAT_MS = 60_000;
/** The daemon answers a failed ATTACH with NOTICE{kind:'attach-failed'} alone — never
 *  ATTACHED, never CLOSE — so a connect with no answer at all must still give up. */
const ATTACH_TIMEOUT_MS = 30_000;
/** The relay-restart resync's own round deadline: the daemon's ATTACH waits up to 20 s
 *  for the relay to be ready (RELAY_WAIT), and the answer must fit beside it. */
const RESYNC_TIMEOUT_MS = 30_000;
/** How many rounds the resync ladder climbs before standing down — a relay that never
 *  comes back ends here; the next `relay-restarted` notice (or a page reload) re-arms. */
const RESYNC_ATTEMPTS = 5;

export class Transport {
	private ws?: WebSocket;
	private nextStream = 1; // browser-initiated streams are odd
	private readonly pending = new Map<number, Pending>();
	private readonly channels = new Map<number, (message: unknown) => void>();
	private readonly listeners = new Map<number, EventHandler>();
	private readonly listenSpecs = new Map<number, { event: string; target?: unknown }>();
	private readonly muxByKey = new Map<string, { stream: number; handlers: Map<number, EventHandler> }>();
	private readonly subToKey = new Map<number, string>();
	private readonly windowsHandlers = new Set<(list: InstanceInfo[]) => void>();
	private readonly noticeHandlers = new Set<(notice: Notice) => void>();
	private readonly joiner = new Reassembler((reason) => console.warn(`[ggs] remote link: ${reason}`));
	private inflateChain: Promise<void> = Promise.resolve();
	private lastSeq = 0;
	private consumed = 0;
	private sid?: string;
	private csrf = '';
	private attachedInfo?: Attached;
	private attachWaiters: { resolve(info: Attached): void; reject(error: unknown): void }[] = [];
	private batch: Frame[] = [];
	private batchOpen = false;
	private heartbeat?: ReturnType<typeof setInterval>;
	private retryMs = 500;
	private closedForGood = false;
	/** The relay-restart resync (§8.3): a `relay-restarted` notice arms it, one ATTACH
	 *  round trip is the readiness barrier, and the round's ATTACHED replays every live
	 *  LISTEN. `resyncPending` — a restart is waiting on a round; `resyncFlying` — the
	 *  barrier ATTACH is out; `resyncAttempts`/`resyncTimer` — the bounded ladder for a
	 *  round that died unheard (no ATTACHED, no attach-failed). */
	private resyncPending = false;
	private resyncFlying = false;
	private resyncAttempts = 0;
	private resyncTimer: ReturnType<typeof setTimeout> | null = null;
	/** This session's wire accounting (traffic.ts) — totals, per frame type, per command
	 *  and event; the Traffic page renders it live. */
	readonly stats: TrafficStats = newTrafficStats();
	instances: InstanceInfo[] = [];
	/** The PC's recently opened folders, most recent first — every WINDOWS frame carries
	 *  them (the daemon's recent.json), and the Open Folder browser offers them first. */
	recentFolders: string[] = [];

	constructor(private readonly options: TransportOptions) {}

	get attached(): Attached | undefined {
		return this.attachedInfo;
	}

	/** Connect, say HELLO and attach to the instance; resolves with ATTACHED, rejects on
	 *  the daemon's attach-failed notice or a bounded wait with no answer at all.
	 *  The first connect is a retry, not a verdict — a phone still re-attaching to its
	 *  network after a background stint, or the daemon's listener a breath from
	 *  accepting, answers on the second or third try; a 401 that navigates away is
	 *  final and never retried. */
	async connect(): Promise<Attached> {
		let lastError: unknown = new Error('the first connect failed');
		for (let attempt = 0; attempt < 4 && !this.closedForGood; attempt++) {
			if (attempt) await new Promise((r) => setTimeout(r, Math.min(400 * 2 ** attempt, 3200)));
			this.connecting = true;
			try {
				await this.open(false);
			} catch (error) {
				lastError = error;
				continue;
			} finally {
				this.connecting = false;
			}
			if (this.attachedInfo) return this.attachedInfo;
			if (this.closedForGood) break;
			return new Promise<Attached>((resolve, reject) => {
				const fail = (error: unknown) => {
					clearTimeout(timer);
					this.attachWaiters = this.attachWaiters.filter((waiter) => waiter.reject !== fail);
					reject(error);
				};
				const timer = setTimeout(() => fail(new Error('the window did not answer in time')), this.options.attachTimeoutMs ?? ATTACH_TIMEOUT_MS);
				this.attachWaiters.push({
					resolve: (info) => {
						clearTimeout(timer);
						resolve(info);
					},
					reject: fail
				});
			});
		}
		throw lastError;
	}

	allocStream(): number {
		const id = this.nextStream;
		this.nextStream += 2;
		return id;
	}

	/** INVOKE (§6.3): JSON args, or raw bytes with the command in a MessagePack prefix. */
	call(cmd: string, args?: unknown, headers?: Record<string, string>): Promise<unknown> {
		const stream = this.allocStream();
		let frame: Frame;
		if (args instanceof ArrayBuffer || args instanceof Uint8Array) {
			const bytes = args instanceof Uint8Array ? args : new Uint8Array(args);
			frame = makeFrame(T.INVOKE, Enc.Raw, encodeRawInvoke(cmd, bytes, headers), stream);
		} else if (Array.isArray(args) && args.every((n) => typeof n === 'number')) {
			frame = makeFrame(T.INVOKE, Enc.Raw, encodeRawInvoke(cmd, Uint8Array.from(args as number[]), headers), stream);
		} else {
			frame = jsonFrame(T.INVOKE, headers ? { c: cmd, a: args ?? {}, h: headers } : { c: cmd, a: args ?? {} }, stream);
		}
		return new Promise((resolve, reject) => {
			this.pending.set(stream, { resolve, reject, cmd });
			this.send(frame);
		});
	}

	registerChannel(stream: number, handler: (message: unknown) => void): void {
		this.channels.set(stream, handler);
	}

	dropChannel(stream: number): void {
		if (this.channels.delete(stream)) this.send(makeFrame(T.CHAN_CLOSE, Enc.Raw, new Uint8Array(0), stream));
	}

	listen(event: string, handler: EventHandler, target?: unknown): number {
		const key = target === undefined ? event : `${event}\0${JSON.stringify(target)}`;
		const subId = this.allocStream();
		let mux = this.muxByKey.get(key);
		if (!mux) {
			const stream = subId;
			const handlers = new Map<number, EventHandler>();
			mux = { stream, handlers };
			this.muxByKey.set(key, mux);
			this.listeners.set(stream, (evt) => {
				for (const fn of [...handlers.values()]) fn(evt);
			});
			this.listenSpecs.set(stream, { event, target });
			// `saver` rides every LISTEN: the Relay reads it as the coalescing window's tier
			// (data-saver batches merge coarser) and — its mere presence — as a browser that
			// reconstructs event names itself, so event envelopes cross without them.
			this.send(msgpackFrame(T.LISTEN, { event, ...(target === undefined ? {} : { target }), saver: this.options.dataSaver ?? false }, stream));
		}
		mux.handlers.set(subId, handler);
		this.subToKey.set(subId, key);
		return subId;
	}

	unlisten(subId: number): void {
		const key = this.subToKey.get(subId);
		if (key === undefined) {
			this.listeners.delete(subId);
			this.listenSpecs.delete(subId);
			this.send(makeFrame(T.UNLISTEN, Enc.Raw, new Uint8Array(0), subId));
			return;
		}
		this.subToKey.delete(subId);
		const mux = this.muxByKey.get(key);
		if (!mux) return;
		mux.handlers.delete(subId);
		if (mux.handlers.size === 0) {
			this.muxByKey.delete(key);
			this.listeners.delete(mux.stream);
			this.listenSpecs.delete(mux.stream);
			this.send(makeFrame(T.UNLISTEN, Enc.Raw, new Uint8Array(0), mux.stream));
		}
	}

	/** Update the Data Saver coalescing tier on all live event subscriptions. */
	setDataSaver(enabled: boolean): void {
		if (this.options.dataSaver === enabled) return;
		this.options.dataSaver = enabled;
		for (const [stream, spec] of this.listenSpecs) {
			this.send(msgpackFrame(T.LISTEN, { event: spec.event, ...(spec.target === undefined ? {} : { target: spec.target }), saver: enabled }, stream));
		}
	}

	emit(event: string, payload: unknown, target?: unknown): void {
		this.send(jsonFrame(T.EMIT, target === undefined ? { event, payload } : { event, payload, target }));
	}

	onWindows(handler: (list: InstanceInfo[]) => void): () => void {
		this.windowsHandlers.add(handler);
		if (this.instances.length) handler(this.instances);
		return () => this.windowsHandlers.delete(handler);
	}

	onNotice(handler: (notice: Notice) => void): () => void {
		this.noticeHandlers.add(handler);
		return () => this.noticeHandlers.delete(handler);
	}

	/** Control frames of the window switcher (§13). */
	spawn(folder: string | null, visible = false): void {
		this.send(msgpackFrame(T.SPAWN, { folder, visible }));
	}

	closeInstance(instance: string, force = false): void {
		this.send(msgpackFrame(T.INSTANCE_CLOSE, { instance, force }));
	}

	restartInstance(instance: string): void {
		this.send(msgpackFrame(T.INSTANCE_RESTART, { instance }));
	}

	/** Show or hide an instance's desktop window on the PC (§17.4): the remote stays
	 *  attached either way — the window goes away, the instance does not. */
	displayInstance(instance: string, visible: boolean): void {
		this.send(msgpackFrame(T.INSTANCE_DISPLAY, { instance, visible }));
	}

	detach(): void {
		this.send(makeFrame(T.DETACH, Enc.Raw));
	}

	/** Stop for good (navigating away). */
	shutdown(): void {
		this.closedForGood = true;
		this.resyncFlying = false;
		this.resyncPending = false;
		if (this.resyncTimer !== null) {
			clearTimeout(this.resyncTimer);
			this.resyncTimer = null;
		}
		clearInterval(this.heartbeat);
		this.ws?.close(1000);
	}

	// ---- the socket ----

	private wsUrl(): string {
		const base = new URL(this.options.basePath, location.href);
		const url = new URL('ws', base);
		url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
		return url.href;
	}

	private async fetchSession(): Promise<{ csrf: string } | null> {
		if (this.options.fetchSession) return this.options.fetchSession();
		try {
			const response = await fetch(new URL('api/session', new URL(this.options.basePath, location.href)), { credentials: 'same-origin' });
			if (response.status === 401) return null;
			if (!response.ok) throw new Error(`session ${response.status}`);
			return (await response.json()) as { csrf: string };
		} catch (error) {
			throw error instanceof Error ? error : new Error(String(error));
		}
	}

	private async open(resume: boolean): Promise<void> {
		if (this.closedForGood) return;
		const session = await this.fetchSession();
		if (this.closedForGood) return;
		if (!session) {
			this.navigate('login', 'expired');
			return;
		}
		this.csrf = session.csrf;
		const ws = (this.options.createSocket ?? ((url) => new WebSocket(url)))(this.wsUrl());
		ws.binaryType = 'arraybuffer';
		this.ws = ws;
		await new Promise<void>((resolve, reject) => {
			ws.onopen = () => {
				this.sendNow([
					msgpackFrame(T.HELLO, {
						proto: 1,
						client: 'web',
						ver: '1',
						caps: { deflate: canDeflate(), sw: 'serviceWorker' in navigator, clipboard: Boolean(navigator.clipboard) },
						formFactor: this.options.formFactor ?? 'desktop',
						dataSaver: this.options.dataSaver ?? false,
						resume: resume && this.sid ? { sid: this.sid, lastSeq: this.lastSeq } : undefined,
						csrf: this.csrf
					})
				]);
				resolve();
			};
			ws.onerror = () => reject(new Error('websocket error'));
		});
		ws.onmessage = (event) => this.onMessage(event.data as ArrayBuffer);
		ws.onclose = (event) => this.onClose(event.code, event.reason);
		ws.onerror = null;
		this.startHeartbeat();
	}

	private navigate(to: 'login' | 'picker', reason: string): void {
		this.closedForGood = true;
		if (this.options.navigate) return this.options.navigate(to, reason);
		// An overlay's closing release may have a history.back() queued one tick out — the
		// traversal would cancel this replace in flight, stranding the page it must leave.
		leavingPage();
		const base = new URL(this.options.basePath, location.href);
		location.replace(new URL(to === 'login' ? `login?reason=${encodeURIComponent(reason)}` : `windows?reason=${encodeURIComponent(reason)}`, base).href);
	}

	private startHeartbeat(): void {
		clearInterval(this.heartbeat);
		const every = typeof document !== 'undefined' && document.visibilityState === 'hidden' ? HIDDEN_HEARTBEAT_MS : HEARTBEAT_MS;
		this.heartbeat = setInterval(() => this.ping(), every);
	}

	ping(): void {
		this.send(msgpackFrame(T.PING, { ackSeq: this.lastSeq }));
	}

	/** A page that comes back to the foreground checks the link at once (§9.4). */
	onVisibility(visible: boolean): void {
		if (this.closedForGood) return;
		this.startHeartbeat();
		if (!visible) return;
		if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
			void this.reconnect();
			return;
		}
		this.ping();
	}

	private onClose(code: number, reason: string): void {
		clearInterval(this.heartbeat);
		if (this.closedForGood) return;
		// The first connect's own retry loop owns its failures — a second, parallel
		// reconnect here would race it to a second socket on the same session.
		if (this.connecting) return;
		if (code === 4401) return this.navigate('login', reason || 'expired');
		if (code === 4410) return this.navigate('picker', 'instance-exited');
		if (code === 4403 || code === 4409) return this.navigate('login', reason || 'expired');
		void this.reconnect();
	}

	private reconnecting = false;
	/** True while `connect()`'s initial open attempt is in flight (see onClose). */
	private connecting = false;

	private async reconnect(): Promise<void> {
		// One retry loop at a time: a visibility comeback while the drop's own retry sleeps
		// must not open a second socket on the same sid (two sequence spaces corrupt the
		// resume accounting).
		if (this.closedForGood || this.reconnecting) return;
		this.reconnecting = true;
		this.options.onOffline?.();
		const wait = this.retryMs;
		this.retryMs = Math.min(this.retryMs * 2, 8000);
		await new Promise((r) => setTimeout(r, wait));
		let retry = false;
		if (!this.closedForGood) {
			try {
				await this.open(true);
				if (this.closedForGood) {
					// Shutdown raced the retry: the fresh socket must not live.
					this.ws?.close(1000);
				} else {
					this.options.onOnline?.();
				}
			} catch {
				retry = true;
			}
		}
		this.reconnecting = false;
		if (retry && !this.closedForGood) void this.reconnect();
	}

	// ---- the relay-restart resync ----

	/** The relay came up anew (the daemon's `relay-restarted` notice): its per-session
	 *  state — every event subscription this page established with LISTEN frames — died
	 *  with the old process, while this socket survived and the invoke path is stateless,
	 *  so the session looks healthy while receiving no events at all. The PC's opens,
	 *  closes and presence words die at the fresh relay: the workbench sync turns one-way,
	 *  the presence table then expires the PC (its gate shuts besides), and the closes the
	 *  phone forms while alone are recorded and flush late — files the PC re-opened in the
	 *  deaf window close out from under their reader (2026-11-18: the web page's and the
	 *  desktop app's operations fell out of sync, so a re-opened file vanished again). The subscriptions must cross again. */
	private relayRestarted(): void {
		this.resyncPending = true;
		this.resyncAttempts = 0;
		this.resyncSoon();
	}

	/** One round: the barrier ATTACH goes first, never a LISTEN beside it — the daemon's
	 *  attach waits for the new relay to be READY before answering, while relay-bound
	 *  frames sent before that are silently dropped (only invokes answer with an error),
	 *  so a LISTEN sent at notice time could race the relay's own startup and vanish. */
	private resyncSoon(): void {
		if (this.resyncFlying || !this.resyncPending || this.closedForGood) return;
		this.resyncFlying = true;
		this.resyncPending = false;
		this.sendNow([msgpackFrame(T.ATTACH, { instance: this.options.instance })]);
		this.resyncTimer = setTimeout(() => this.resyncRoundEnded(false), RESYNC_TIMEOUT_MS);
	}

	/** The barrier answered (`up`, its ATTACHED) or died (attach-failed, or the round's
	 *  own timeout): up replays every live subscription with its own stream id — the
	 *  events route to the handlers already registered — either way a queued round or a
	 *  bounded retry follows. Replays stay serialized (one round at a time): duplicate
	 *  LISTENs on a live relay would double its events. */
	private resyncRoundEnded(up: boolean): void {
		if (!this.resyncFlying) return;
		this.resyncFlying = false;
		if (this.resyncTimer !== null) {
			clearTimeout(this.resyncTimer);
			this.resyncTimer = null;
		}
		if (this.closedForGood) return;
		if (up) {
			this.resyncAttempts = 0;
			for (const [stream, spec] of this.listenSpecs) {
				this.send(msgpackFrame(T.LISTEN, { event: spec.event, ...(spec.target === undefined ? {} : { target: spec.target }), saver: this.options.dataSaver ?? false }, stream));
			}
		} else if (++this.resyncAttempts >= RESYNC_ATTEMPTS) {
			return; // the ladder stands down; the next notice (or a page reload) re-arms it
		} else {
			this.resyncPending = true;
		}
		if (this.resyncPending) this.resyncSoon();
	}

	// ---- uplink ----

	/** Every uplink frame passes through this chain in send order: compression is
	 *  asynchronous (the platform's CompressionStream), and LISTEN-before-INVOKE,
	 *  keystroke order, EMIT ordering all ride this same sequence — one async step per
	 *  frame, the order the caller made them in. */
	private wireChain: Promise<void> = Promise.resolve();

	private send(frame: Frame): void {
		this.wireChain = this.wireChain.then(() => this.sendWire(frame));
	}

	/** Compress what pays, account for it, then hand it to the batching sender. */
	private async sendWire(frame: Frame): Promise<void> {
		const plain = frame.payload.length;
		const wire =
			frame.payload.length > COMPRESS_THRESHOLD
				? await deflate(frame)
				: frame;
		this.stats.up += wire.payload.length + HEADER_LEN;
		this.stats.upPlain += plain + HEADER_LEN;
		countBytes(this.stats.upByType, frame.type, wire.payload.length + HEADER_LEN);
		if (frame.type === T.INVOKE) countBytes(this.stats.byName, nameKey('invoke', this.pending.get(frame.stream)?.cmd ?? '?'), wire.payload.length + HEADER_LEN);
		else if (frame.type === T.CHAN_CLOSE) countBytes(this.stats.byName, 'channel', wire.payload.length + HEADER_LEN);
		if (wire.payload.length > MAX_PAYLOAD) {
			this.flushBatch();
			this.sendNow(splitFrame(wire, MAX_PAYLOAD));
			return;
		}
		const small = wire.payload.length <= BATCH_MAX && (wire.type === T.INVOKE || wire.type === T.EMIT);
		if (!small) {
			this.flushBatch();
			this.sendNow([wire]);
			return;
		}
		if (!this.batchOpen) {
			// Leading edge: the first keystroke goes at once; the ones that follow within the
			// window share one message (§6.4).
			this.batchOpen = true;
			this.sendNow([wire]);
			setTimeout(() => {
				this.batchOpen = false;
				this.flushBatch();
			}, BATCH_WINDOW_MS);
			return;
		}
		this.batch.push(wire);
	}

	private flushBatch(): void {
		if (!this.batch.length) return;
		const frames = this.batch;
		this.batch = [];
		this.sendNow(frames);
	}

	private sendNow(frames: Frame[]): void {
		if (this.ws && this.ws.readyState === WebSocket.OPEN) this.ws.send(encodeFrames(frames));
		else for (const f of frames) this.queueOffline(f);
	}

	private offline: Frame[] = [];
	private queueOffline(frame: Frame): void {
		// Workload frames wait for the reconnect; control frames are re-derived after it.
		if (frame.type === T.INVOKE || frame.type === T.LISTEN || frame.type === T.UNLISTEN || frame.type === T.EMIT || frame.type === T.CHAN_CLOSE) {
			this.offline.push(frame);
		}
	}

	// ---- downlink ----

	private onMessage(data: ArrayBuffer): void {
		let frames: Frame[];
		try {
			frames = decodeFrames(data);
		} catch {
			return;
		}
		this.stats.down += data.byteLength;
		for (const frame of frames) {
			countBytes(this.stats.downByType, frame.type, frameBytes(frame.payload.length));
			// A compressed frame's plain size is its inflated length, known only after the
			// decode below; the wire size counts here either way.
			if (!(frame.flags & FLAG.COMPRESSED)) this.stats.downPlain += frameBytes(frame.payload.length);
			// Name attribution while the cheap facts are at hand: a RESULT's command is the
			// pending call's own, channel data speaks for itself, an event's name rides the
			// subscription (attributed after its payload decodes, in the chain below).
			if (frame.type === T.RESULT) {
				const cmd = this.pending.get(frame.stream)?.cmd;
				if (cmd) countBytes(this.stats.byName, nameKey('invoke', cmd), frameBytes(frame.payload.length));
			} else if (frame.type === T.CHAN_DATA) {
				countBytes(this.stats.byName, 'channel', frameBytes(frame.payload.length));
			}
			if (frame.seq) {
				this.lastSeq = frame.seq;
				this.consumed += frame.payload.length;
				if (this.consumed >= CREDIT_EVERY) {
					this.sendNow([msgpackFrame(T.CREDIT, { bytes: this.consumed, ackSeq: this.lastSeq })]);
					this.consumed = 0;
				}
			}
			// Inflation is asynchronous: chain it so frames stay in sequence order — and
			// catch, so one bad frame (a corrupt compressed payload, a throwing listener)
			// is dropped instead of rejecting the chain and silently eating every later
			// frame: RESULTs, events, CLOSE. The failed frame's fragment chain is
			// discarded with it — a fragment that did not inflate leaves nothing behind
			// for its message's next fragment to complete into bytes missing a segment,
			// and nothing for the next message on its key to append onto.
			this.inflateChain = this.inflateChain.then(async () => {
				try {
					const whole = frame.flags & FLAG.COMPRESSED ? await inflate(frame) : frame;
					if (frame.flags & FLAG.COMPRESSED) this.stats.downPlain += frameBytes(whole.payload.length);
					if (whole.type === T.EVENT) {
						const spec = this.listenSpecs.get(frame.stream);
						const name = spec?.event ?? safeEventName(whole);
						countBytes(this.stats.byName, nameKey('event', name), frameBytes(frame.payload.length));
					}
					this.dispatch(whole);
				} catch {
					this.joiner.fail(frame);
				}
			});
		}
	}

	private dispatch(raw: Frame): void {
		// Nothing lands after a terminal close — least of all the reattach branch's reload,
		// which would race the navigation the shutdown is part of.
		if (this.closedForGood) return;
		const frame = this.joiner.push(raw);
		if (!frame) return;
		switch (frame.type) {
			case T.HELLO_ACK: {
				const ack = frameMsgpack<{ sid: string; resumed: boolean }>(frame);
				const reattach = !ack.resumed;
				this.sid = ack.sid;
				this.retryMs = 500;
				if (reattach && this.attachedInfo) {
					// The daemon lost this session (resume window passed): what was in flight
					// is gone; reload so every view rebuilds its state from the backend.
					for (const p of this.pending.values()) p.reject(new Error('connection lost'));
					this.pending.clear();
					if (typeof location !== 'undefined' && !this.options.createSocket) location.reload();
					return;
				}
				if (!this.attachedInfo) this.sendNow([msgpackFrame(T.ATTACH, { instance: this.options.instance })]);
				// Frames queued while offline go out now.
				const offline = this.offline;
				this.offline = [];
				if (offline.length) this.sendNow(offline);
				return;
			}
			case T.ATTACHED: {
				this.attachedInfo = frameMsgpack<Attached>(frame);
				for (const waiter of this.attachWaiters.splice(0)) waiter.resolve(this.attachedInfo);
				// A resync round's barrier answered: the relay is up — replay the LISTENs.
				this.resyncRoundEnded(true);
				return;
			}
			case T.RESULT: {
				const pending = this.pending.get(frame.stream);
				if (!pending) return;
				this.pending.delete(frame.stream);
				if (frame.flags & FLAG.ERROR) {
					let message = 'remote call failed';
					try {
						const body = frameJson<{ message?: string }>(frame);
						message = body.message ?? message;
					} catch {
						/* not JSON */
					}
					pending.reject(message);
				} else if (encOf(frame) === Enc.Raw) {
					pending.resolve(frame.payload.buffer.slice(frame.payload.byteOffset, frame.payload.byteOffset + frame.payload.byteLength));
				} else {
					pending.resolve(frame.payload.length ? frameJson(frame) : null);
				}
				return;
			}
			case T.CHAN_DATA: {
				const handler = this.channels.get(frame.stream);
				if (!handler) return;
				// A listener's failure is its own: it must never reject the frame chain and
				// take the session's later frames with it.
				try {
					handler(encOf(frame) === Enc.Raw ? frame.payload.buffer.slice(frame.payload.byteOffset, frame.payload.byteOffset + frame.payload.byteLength) : frameJson(frame));
				} catch {
					/* dropped */
				}
				return;
			}
			case T.CHAN_CLOSE:
				this.channels.delete(frame.stream);
				return;
			case T.EVENT: {
				const handler = this.listeners.get(frame.stream);
				if (!handler) return;
				try {
					// The envelope may omit its own name (the slim one the Relay sends a browser
					// that reconstructs it): the subscription knows the event either way.
					const body = frameJson<{ event?: string; id?: number; payload: unknown }>(frame);
					const spec = this.listenSpecs.get(frame.stream);
					handler({ event: spec?.event ?? body.event ?? '', id: body.id ?? 0, payload: body.payload });
				} catch {
					/* a listener's failure is its own */
				}
				return;
			}
			case T.WINDOWS: {
				const windows = frameMsgpack<{ instances: InstanceInfo[]; recentFolders?: string[] }>(frame);
				this.instances = windows.instances ?? [];
				this.recentFolders = windows.recentFolders ?? [];
				for (const handler of this.windowsHandlers) {
					try {
						handler(this.instances);
					} catch {
						/* a listener's failure is its own */
					}
				}
				return;
			}
			case T.NOTICE: {
				const notice = frameMsgpack<Notice>(frame);
				// The daemon's only answer to a failed ATTACH: settle the connect promise,
				// or boot() waits on the splash forever.
				if (notice.kind === 'attach-failed') {
					for (const waiter of this.attachWaiters.splice(0)) waiter.reject(new Error(notice.message ?? 'the window did not answer in time'));
					// A resync round's barrier died the same way — the ladder retries.
					this.resyncRoundEnded(false);
				}
				if (notice.kind === 'relay-restarted') this.relayRestarted();
				for (const handler of this.noticeHandlers) {
					try {
						handler(notice);
					} catch {
						/* a listener's failure is its own */
					}
				}
				return;
			}
			case T.SPAWNED: {
				const spawned = frameMsgpack<{ instance: string }>(frame);
				for (const handler of this.noticeHandlers) {
					try {
						handler({ kind: 'spawned', instance: spawned.instance });
					} catch {
						/* a listener's failure is its own */
					}
				}
				return;
			}
			case T.PONG:
				return;
			case T.CLOSE: {
				const close = frameMsgpack<{ code: number; reason: string }>(frame);
				if (close.code === 4410) this.navigate('picker', close.reason);
				else if (close.code === 4401) this.navigate('login', close.reason);
				return;
			}
		}
	}
}

/** The daemon base path of a workbench URL: everything before `w/<inst>/v/<ver>/`. */
export function basePathOf(pathname: string): string {
	const match = /^(.*\/)w\/[^/]+\/v\/[^/]+\/[^/]*$/.exec(pathname);
	return match ? match[1] : '/';
}

/** The event name of an EVENT frame's JSON body, for the one attribution that has no
 *  subscription to read — defensive: a body that parses wrong names the misc bucket. */
function safeEventName(frame: Frame): string {
	try {
		const body = frameJson<{ event?: unknown }>(frame);
		return typeof body.event === 'string' ? body.event : 'event';
	} catch {
		return 'event';
	}
}

/** The instance id of a workbench URL. */
export function instanceOf(pathname: string): string | null {
	const match = /\/w\/([^/]+)\/v\/[^/]+\//.exec(pathname);
	return match ? decodeURIComponent(match[1]) : null;
}

export { CHANNEL_PREFIX };
