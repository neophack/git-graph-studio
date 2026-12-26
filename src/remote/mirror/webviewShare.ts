// The PC half of a webview stream (docs/ggs-remote-plan.md §22.6): one extension webview's
// live page in the desktop window — Claude Code's chat — copied into every remote page that
// runs its own workbench and asked for it. Every webview lives in the desktop window
// (ext_routing.rs), so the copy is the conversation itself: a question asked at the PC
// streams into the phone's copy, and the phone's taps and keys are replayed into this very
// page, streaming back on the PC. The recorder and the input replay are the window
// replica's own (recorder.ts, replay.ts), rooted at the frame's document instead of the
// window's; a frame that reloads (`setHtml`) or is replaced (the sidebar rebuilt) restarts
// them, and every viewer gets a fresh snapshot. The page the copy shows is Claude's own,
// composer included (2026-10-16, the owner's direction: the remote Claude uses the original
// UI — no hand-written remote chat UI), so every control in it replays through the same input path.
//
// A webview that embeds an agent iframe (Antigravity) is the one page this cannot read: it
// is staged on the backend's loopback origin (module 12 — the nested page's frame-ancestors
// admits loopback, not about:srcdoc), which is cross-origin to this page. There the same
// recorder and replayer run INSIDE the frame (frameAgent.ts) and only postMessage crosses:
// the frame's own `load` and the follow tick start its agent until it answers, its `ready`
// re-serves every viewer, snapshots and input are requests, batches and clipboards the
// answers (2026-11-28, the owner's report: the remote Antigravity page stayed on "Setting up
// Antigravity server..." — the last same-origin document the workbench could see).

import { DomRecorder, syncMirrorAnimationPolicy } from './recorder';
import { InputReplayer } from './replay';
import { VIEWER_TTL_MS, type DownMessage, type MirrorAgentMessage, type MirrorAgentRequest, type UpMessage } from './protocol';
import { webviewFrameSource } from './webviewFrames';

/** How often a watched stream re-checks its frame (a view resolving, a tab remounting). */
const FOLLOW_MS = 1000;

/** How long the last interaction holds a stream's scroll ownership (§9.2: 3 seconds). */
const SCROLL_LEASE_MS = 3000;

/** A frame whose document is staged on the backend's loopback origin (`ggs-ext`'s
 *  `webview::webview_document`): cross-origin to this page, its mirror runs inside it. */
const LOOPBACK_DOCUMENT = /^http:\/\/127\.0\.0\.1:\d+\/webview\/[0-9a-f]{48}$/;

/** Every share whose stream runs through an in-frame agent, and the one window listener
 *  their answers arrive on: a `message` event from the frame, under the mirror envelope —
 *  the webviews' own protocol (frames.ts) never sees it. */
const agentShares = new Set<WebviewShare>();
const onFrameMessage = (event: MessageEvent): void => {
	const data = event.data as { __ggsWebview?: unknown; kind?: unknown; message?: unknown } | null;
	if (!data || data.__ggsWebview !== true || data.kind !== 'mirror') return;
	for (const share of agentShares) {
		if (share.ownsWindow(event.source)) {
			share.agentMessage(data.message as MirrorAgentMessage);
			return;
		}
	}
};

/** Ancestors kept laid out and focusable while one or more remote viewers watch a
 *  webview whose sidebar view, sidebar, or editor tab is hidden on the PC (reference
 *  counted per element so shared ancestors like #sidebar stay live until the last share
 *  stops). */
const liveHiddenHosts = new Map<HTMLElement, Set<WebviewShare>>();
const LIVE_HOST_SELECTOR = '.ext-container-view, .view, #sidebar, .ext-overlay-host';

/** The in-frame agent of a loopback-staged stream. */
interface Agent {
	frame: HTMLIFrameElement;
	/** The staged document's origin — the only one the mirror's requests may land in. */
	origin: string;
	/** The agent answered `ready`: the document now in the frame carries a started recorder. */
	alive: boolean;
}

/** The events that count as the PC user interacting with this frame (§9.2: wheel, touch,
 *  key). Observed, capture-phase, passive — the page's own handling is untouched. */
const LOCAL_INPUTS = ['wheel', 'pointerdown', 'keydown'] as const;

const LOCAL_OPTS = { capture: true, passive: true } as const;

export interface WebviewShareDeps {
	send(message: DownMessage): void;
	now(): number;
	/** Which events count as the PC user's own input on the frame (§9.2) — the browser's
	 *  trusted ones by default; a test rig may say every event does. */
	trusted?: (event: Event) => boolean;
}

export class WebviewShare {
	private readonly viewers = new Map<string, number>();
	private frame: HTMLIFrameElement | null = null;
	private doc: Document | null = null;
	private recorder: DomRecorder | null = null;
	private replayer: InputReplayer | null = null;
	/** Set while the stream's frame shows a loopback-staged document: the recorder runs in
	 *  the frame, and every viewer's snapshot is a request answered in turn. */
	private agent: Agent | null = null;
	private snapQueue: string[] = [];
	private followTimer: ReturnType<typeof setInterval> | null = null;
	private liveHosts: HTMLElement[] = [];
	private viewerSize: { w: number; h: number } = { w: 420, h: 760 };
	/** The stream's scroll owner (§9.2): who last interacted — `main` (the PC user's own
	 *  wheel, touch or key on this frame) or a viewer id — and when the lease lapses.
	 *  Only the owner's `scroll` replays; another end's scroll is dropped until it holds. */
	private scrollOwner: { who: string; until: number } | null = null;
	/** Each viewer's device label, from its hello — the follow hint names the owner. */
	private readonly viewerDevices = new Map<string, string>();
	private readonly onLoad = () => {
		// The frame shows a new document now: whatever agent it held is gone with the old one.
		if (this.agent) this.agent.alive = false;
		this.snapQueue = [];
		void this.follow();
	};
	/** The PC user's own input on this frame: main takes the scroll ownership outright —
	 *  the real page already scrolled natively, the lease follows reality (§9.2). Only
	 *  trusted events count: the ones the replayer dispatches below are not. */
	private readonly onLocalInput = (event: Event): void => {
		if ((this.deps.trusted ?? ((e) => e.isTrusted))(event)) this.setScrollOwner('main');
	};
	private readonly onVisibilityOrFocus = (): void => this.syncAnimations();

	constructor(
		readonly stream: string,
		private readonly deps: WebviewShareDeps
	) {}

	get viewerCount(): number {
		return this.viewers.size;
	}

	receive(message: UpMessage): void {
		const known = this.viewers.has(message.from);
		switch (message.k) {
			case 'hello':
				this.viewers.set(message.from, this.deps.now());
				if (message.device) this.viewerDevices.set(message.from, message.device);
				if (message.vw > 0 && message.vh > 0) {
					this.viewerSize = {
						w: Math.max(360, Math.min(1280, Math.round(message.vw))),
						h: Math.max(500, Math.min(1200, Math.round(message.vh)))
					};
					this.syncLiveHostSize();
				}
				if (known) return;
				webviewFrameSource()?.ensure(this.stream);
				if (this.followTimer === null) this.followTimer = setInterval(() => void this.follow(), FOLLOW_MS);
				// A document the follow just found snapshots everyone, an unchanged one still
				// owes this new viewer its first picture.
				if (!this.follow()) this.snapshotTo(message.from);
				return;
			case 'resnap':
				if (!known) return;
				this.viewers.set(message.from, this.deps.now());
				this.snapshotTo(message.from);
				return;
			case 'bye':
				this.drop(message.from);
				return;
			default: {
				if (!known) return;
				this.viewers.set(message.from, this.deps.now());
				if (!this.gateScroll(message)) return;
				if (this.agent) {
					// The page is the agent's to replay into; until it answers nothing can.
					if (this.agent.alive) this.post({ op: 'input', message });
					else if (message.k === 'copy') this.deps.send({ k: 'clip', to: message.from, w: this.stream, text: '' });
					return;
				}
				if (!this.replayer || !this.recorder) return;
				this.syncAnimations();
				const text = this.replayer.handle(message);
				if (message.k === 'copy') this.deps.send({ k: 'clip', to: message.from, w: this.stream, text: text ?? '' });
				// Bare hover lets the normal batching window coalesce instead of bursting frames.
				if (!(message.k === 'ptr' && message.ev === 'hover')) this.recorder.flush();
			}
		}
	}

	/** §9.2's scroll ownership. Every input message is an interaction (a bare hover is
	 *  not); the last end to interact owns the stream's scrolling for SCROLL_LEASE_MS,
	 *  renewed by its own further input. Only the owner's `scroll` and `wheel` replay —
	 *  another end's scroll attempt is dropped (nothing transfers while the lease holds)
	 *  and its author is told who holds it, so its copy shows the follow hint. Pointer,
	 *  key and text from a non-owner still replay — clicking a commit row or typing is
	 *  not scrolling — but take ownership only once the lease has lapsed. Answers whether
	 *  the message may replay. */
	private gateScroll(message: UpMessage): boolean {
		if (message.k === 'ptr' && message.ev === 'hover') return true;
		const now = this.deps.now();
		const owner = this.scrollOwner;
		if (owner === null || owner.until <= now || owner.who === message.from) {
			this.setScrollOwner(message.from);
			return true;
		}
		if (message.k === 'scroll' || message.k === 'wheel') {
			this.pushOwn(message.from);
			return false;
		}
		return true;
	}

	/** Take or renew the lease for `who` (`main` or a viewer id); a change of holder is
	 *  broadcast, so every copy shows or clears its follow hint. */
	private setScrollOwner(who: string): void {
		const changed = this.scrollOwner?.who !== who;
		this.scrollOwner = { who, until: this.deps.now() + SCROLL_LEASE_MS };
		if (changed) this.pushOwn('*');
	}

	/** Name the current holder for a viewer's hint (`main` is the PC; a viewer is the
	 *  device label its hello carried, its id when it carried none). */
	private pushOwn(to: string): void {
		const owner = this.scrollOwner;
		if (!owner) return;
		const name = owner.who === 'main' ? 'PC' : this.viewerDevices.get(owner.who) ?? owner.who;
		const ms = Math.max(0, owner.until - this.deps.now());
		this.deps.send({ k: 'own', to, w: this.stream, who: owner.who, name, ms });
	}

	/** Forget viewers gone silent; answers whether anyone still watches. */
	prune(): boolean {
		const now = this.deps.now();
		for (const [viewer, seen] of [...this.viewers]) if (now - seen > VIEWER_TTL_MS) this.drop(viewer);
		return this.viewers.size > 0;
	}

	private drop(viewer: string): void {
		if (!this.viewers.delete(viewer)) return;
		this.replayer?.forget(viewer);
		// The holder left: the lease is vacant (the next interaction anywhere takes it);
		// other copies' hints expire on their own timers.
		if (this.scrollOwner?.who === viewer) this.scrollOwner = null;
		if (this.viewers.size === 0) this.stop();
	}

	stop(): void {
		if (this.followTimer !== null) clearInterval(this.followTimer);
		this.followTimer = null;
		this.frame?.removeEventListener('load', this.onLoad);
		// Before the frame is forgotten: the agent's release is posted into it.
		this.stopAgent();
		this.keepFrameLive(null);
		syncMirrorAnimationPolicy(this.doc, false);
		this.wireVisibilityHooks(false);
		this.frame = null;
		this.wireLocalInput(null);
		this.stopRecording();
		this.doc = null;
		this.scrollOwner = null;
	}

	private stopRecording(): void {
		this.recorder?.stop();
		this.recorder = null;
		this.replayer = null;
	}

	/** Let the frame's agent go: the last viewer left, or the frame shows another page. A
	 *  document that already went (the frame navigated) takes its agent with it — nothing
	 *  is posted into whatever lives there now. */
	private stopAgent(): void {
		if (!this.agent) return;
		if (this.agent.alive) this.post({ op: 'stop' });
		this.agent = null;
		this.snapQueue = [];
		agentShares.delete(this);
	}

	private wireLocalInput(doc: Document | null): void {
		this.doc?.removeEventListener('wheel', this.onLocalInput, LOCAL_OPTS);
		this.doc?.removeEventListener('pointerdown', this.onLocalInput, LOCAL_OPTS);
		this.doc?.removeEventListener('keydown', this.onLocalInput, LOCAL_OPTS);
		if (doc) for (const type of LOCAL_INPUTS) doc.addEventListener(type, this.onLocalInput, LOCAL_OPTS);
	}

	/** Track the stream's current frame and document; a new document restarts the
	 *  recording and re-snapshots every viewer (answers whether it did). */
	private follow(): boolean {
		const frame = webviewFrameSource()?.frameFor(this.stream) ?? null;
		if (frame !== this.frame) {
			this.frame?.removeEventListener('load', this.onLoad);
			frame?.addEventListener('load', this.onLoad);
			this.frame = frame;
		}
		this.keepFrameLive(frame);
		const started = this.startAgent(frame);
		// A staged frame is the agent's alone: its document is not this page's to read.
		if (started || this.agent !== null) return started;
		let doc: Document | null = null;
		try {
			doc = frame?.contentDocument ?? null;
		} catch {
			doc = null;
		}
		if (doc === this.doc) {
			this.syncAnimations();
			return false;
		}
		syncMirrorAnimationPolicy(this.doc, false);
		this.stopRecording();
		// Unwire before the field moves: wireLocalInput removes from this.doc, which must
		// still be the OLD document — a swap to another live frame's document would
		// otherwise leave the wheel/pointer/key listeners armed on it.
		this.wireLocalInput(doc);
		this.doc = doc;
		this.wireVisibilityHooks(doc !== null);
		this.syncAnimations();
		this.makeRecorder(doc);
		for (const viewer of this.viewers.keys()) this.snapshotTo(viewer);
		return true;
	}

	private wireVisibilityHooks(enable: boolean): void {
		if (typeof window === 'undefined' || typeof document === 'undefined') return;
		const op = enable ? 'addEventListener' : 'removeEventListener';
		window[op]('focus', this.onVisibilityOrFocus);
		window[op]('blur', this.onVisibilityOrFocus);
		document[op]('visibilitychange', this.onVisibilityOrFocus);
	}

	private keepFrameLive(frame: HTMLIFrameElement | null): void {
		const next: HTMLElement[] = [];
		for (let up = frame?.parentElement ?? null; up; up = up.parentElement) {
			if (up.matches?.(LIVE_HOST_SELECTOR)) next.push(up);
		}
		for (const prev of this.liveHosts) {
			if (next.includes(prev)) continue;
			const holders = liveHiddenHosts.get(prev);
			holders?.delete(this);
			if (holders && holders.size === 0) {
				liveHiddenHosts.delete(prev);
				prev.classList.remove('mirror-live-hidden');
				prev.style.removeProperty('--mirror-vw');
				prev.style.removeProperty('--mirror-vh');
			}
		}
		for (const host of next) {
			let holders = liveHiddenHosts.get(host);
			if (!holders) {
				holders = new Set();
				liveHiddenHosts.set(host, holders);
			}
			holders.add(this);
			host.classList.add('mirror-live-hidden');
		}
		this.liveHosts = next;
		this.syncLiveHostSize();
	}

	private syncLiveHostSize(): void {
		for (const host of this.liveHosts) {
			host.style.setProperty('--mirror-vw', `${this.viewerSize.w}px`);
			host.style.setProperty('--mirror-vh', `${this.viewerSize.h}px`);
		}
	}

	private syncAnimations(): void {
		if (!this.doc) return;
		const rect = this.frame?.getBoundingClientRect();
		const frameHidden = !rect || rect.width === 0 || rect.height === 0 || Boolean(this.frame?.closest('[data-view-hidden], [data-overlay-hidden], [hidden]'));
		const hostHidden = typeof document !== 'undefined' && (document.hidden || !document.hasFocus());
		syncMirrorAnimationPolicy(this.doc, frameHidden || hostHidden || this.doc.hidden);
	}

	private makeRecorder(doc: Document | null): void {
		this.recorder = doc ? new DomRecorder(doc, (ops, seq) => this.deps.send({ k: 'ops', to: '*', w: this.stream, seq, ops })) : null;
		this.replayer = this.recorder && doc ? new InputReplayer(this.recorder, doc) : null;
	}

	/** A loopback-staged frame's document is cross-origin to this page: the recorder runs
	 *  inside it (frameAgent.ts) and only postMessage reaches it. Starts (or restarts — a
	 *  frame's load, a tick before its answer) the frame's agent and answers whether it
	 *  did: the agent's `ready` then re-serves every viewer, so the caller owes no snapshot.
	 *  An agent already answering, or an ordinary frame (no frame, a srcdoc document —
	 *  which releases any agent this stream held), answers false. */
	private startAgent(frame: HTMLIFrameElement | null): boolean {
		const src = frame?.getAttribute('src') ?? '';
		if (frame === null || !LOOPBACK_DOCUMENT.test(src)) {
			this.stopAgent();
			return false;
		}
		if (this.agent?.frame === frame && this.agent.alive) return false;
		if (this.agent?.frame !== frame) {
			// A staged document has no same-origin half to record.
			this.stopRecording();
			this.wireLocalInput(null);
			this.doc = null;
			this.agent = { frame, origin: new URL(src).origin, alive: false };
			agentShares.add(this);
			// The same listener reference registers once, whichever share adds it first.
			window.addEventListener('message', onFrameMessage);
		}
		this.post({ op: 'start' });
		return true;
	}

	/** Whether a mirror envelope came from this stream's staged frame. */
	ownsWindow(source: MessageEventSource | null): boolean {
		return this.agent !== null && this.frame?.contentWindow === source;
	}

	/** One request for the frame's agent, in the composed boot's own envelope. */
	private post(request: MirrorAgentRequest): void {
		const origin = this.agent?.origin ?? '*';
		this.frame?.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'mirror', ...request }, origin);
	}

	/** The frame's agent answered. */
	agentMessage(message: MirrorAgentMessage): void {
		if (!this.agent) return;
		switch (message.kind) {
			case 'ready':
				if (this.agent.alive) return;
				this.agent.alive = true;
				this.snapQueue = [];
				for (const viewer of this.viewers.keys()) this.snapshotTo(viewer);
				return;
			case 'ops':
				this.deps.send({ k: 'ops', to: '*', w: this.stream, seq: message.seq, ops: message.ops });
				return;
			case 'snap': {
				// Answers come back in the order the requests went: the head of the queue asked.
				const to = this.snapQueue.shift() ?? '*';
				this.deps.send({ k: 'snap', to, w: this.stream, seq: message.seq, root: message.root, doc: message.doc, vp: message.vp, caret: message.caret, focus: message.focus });
				return;
			}
			case 'clip':
				this.deps.send({ k: 'clip', to: message.to, w: this.stream, text: message.text });
				return;
			case 'localInput':
				this.setScrollOwner('main');
				return;
		}
	}

	private snapshotTo(viewer: string): void {
		if (this.agent) {
			// Not answering yet: its `ready` re-serves everyone watching, this viewer among them.
			if (!this.agent.alive) return;
			if (!this.snapQueue.includes(viewer)) {
				this.snapQueue.push(viewer);
				this.post({ op: 'snapshot' });
			}
			return;
		}
		if (!this.recorder) return;
		const snap = this.recorder.snapshot();
		this.deps.send({ k: 'snap', to: viewer, w: this.stream, ...snap });
	}
}
