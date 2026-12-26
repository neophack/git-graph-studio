// The desktop window's replica host (docs/ggs-remote-plan.md §22): the one real Git Graph
// Studio frontend of this instance, shown to any number of remote viewers. A viewer's hello
// starts the recorder and earns a snapshot; batches go out to everyone; input comes back
// and is replayed here. A viewer that stops saying hello is forgotten, and with the last
// one the recorder stops — a desktop nobody watches pays nothing. A remote page reload is
// just a new viewer: nothing on the PC restarts, the extension pages (Claude Code's chat)
// keep running in this window whatever the browsers do.
//
// The window wears one UI at a time (§22.5): the first viewer owns it — the window is fitted
// to that viewer only, so two viewers never resize it back and forth — and a viewer whose
// form factor differs from the owner's (a phone beside a desktop browser, or the reverse) is
// told to run its own workbench instead of watching a copy laid out for someone else.
//
// Such a page still shows this window's extension webviews — Claude Code's chat — as live
// copies of their frames (§22.6): its up messages carry the stream (`w`) and land in that
// stream's share (webviewShare.ts), loaded with the first one.

import { remoteMirrorFit, remoteMirrorFocus } from '../../platform/ipc/remote';
import { emit } from '../../platform/ipc/core';
import { DomRecorder } from './recorder';
import { InputReplayer } from './replay';
import { VIEWER_TTL_MS, MIRROR_DOWN, type DownMessage, type UpMessage } from './protocol';
import type { WebviewShare } from './webviewShare';

export interface MirrorHostDeps {
	send(message: DownMessage): void;
	/** Size the PC window for a viewer's viewport (only while the window is hidden). */
	fit(width: number, height: number): void;
	/** The page must believe it has the focus while viewers drive it. */
	focus(enabled: boolean): void;
	now(): number;
	/** Which frame events count as the PC user's own (§9.2's scroll ownership) — passed
	 *  through to every webview stream's share; the browser's trusted ones by default. */
	trusted?: (event: Event) => boolean;
}

/** The window size a viewer's viewport asks for: the desktop workbench at the viewer's
 *  proportions, never below its minimum. A phone never reaches here (docs/remote-client-
 *  plan.md §11): it runs its own workbench, and a window sized for a phone — the old phone
 *  shell — is gone. */
export function fitFor(vw: number, vh: number): { width: number; height: number } {
	const width = Math.max(800, Math.round(vw));
	const height = Math.max(500, Math.round(vw > 0 ? (width * vh) / vw : 760));
	return { width, height };
}

interface Viewer {
	seen: number;
	vw: number;
	vh: number;
}

export class MirrorHost {
	/** In arrival order: the first entry owns the window's size and UI. */
	private readonly viewers = new Map<string, Viewer>();
	private readonly recorder: DomRecorder;
	private readonly replayer: InputReplayer;
	/** The webview streams remote workbenches watch (§22.6), by stream key. */
	private readonly shares = new Map<string, WebviewShare>();
	private shareModule: Promise<typeof import('./webviewShare')> | null = null;
	/** Streams whose viewer said bye while their share module was still loading: the
	 *  pending hello must not replay into a share then — it would register a phantom
	 *  viewer (gone only when the TTL pruned it, the focus emulation and the follow
	 *  polling running to nobody meanwhile). */
	private readonly streamByes = new Set<string>();
	private focused = false;
	private pruneTimer: ReturnType<typeof setInterval> | null = null;

	constructor(
		root: Document,
		private readonly deps: MirrorHostDeps
	) {
		this.recorder = new DomRecorder(root, (ops, seq) => this.deps.send({ k: 'ops', to: '*', seq, ops }));
		this.replayer = new InputReplayer(this.recorder, root);
	}

	get viewerCount(): number {
		return this.viewers.size;
	}

	/** The viewer whose viewport the window follows. */
	private owner(): [string, Viewer] | undefined {
		return this.viewers.entries().next().value;
	}

	private touch(viewer: string): void {
		const entry = this.viewers.get(viewer);
		if (entry) entry.seen = this.deps.now();
	}

	private fitOwner(): void {
		const owner = this.owner();
		if (!owner) return;
		const size = fitFor(owner[1].vw, owner[1].vh);
		this.deps.fit(size.width, size.height);
	}

	/** Whether anyone watches anything here: the focus emulation and the prune timer last
	 *  exactly as long. */
	private watched(): boolean {
		return this.viewers.size > 0 || this.shares.size > 0;
	}

	private settle(): void {
		const watched = this.watched();
		if (watched !== this.focused) {
			this.focused = watched;
			this.deps.focus(watched);
		}
		if (watched) {
			this.armPrune();
		} else if (this.pruneTimer !== null) {
			clearInterval(this.pruneTimer);
			this.pruneTimer = null;
		}
	}

	/** A message for one webview stream: its share, created on the first hello. */
	private receiveStream(message: UpMessage, stream: string): void {
		const share = this.shares.get(stream);
		if (share) {
			share.receive(message);
			if (share.viewerCount === 0) this.shares.delete(stream);
			this.settle();
			return;
		}
		if (message.k !== 'hello') {
			if (message.k === 'bye') this.streamByes.add(stream);
			return;
		}
		// A fresh hello supersedes a bye the same stream sent during an earlier load.
		this.streamByes.delete(stream);
		this.shareModule ??= import('./webviewShare');
		void this.shareModule.then(({ WebviewShare }) => {
			// The viewer left while the module loaded: nobody to serve.
			if (this.streamByes.delete(stream)) return;
			const next = this.shares.get(stream) ?? new WebviewShare(stream, { send: (down) => this.deps.send(down), now: () => this.deps.now(), trusted: this.deps.trusted });
			this.shares.set(stream, next);
			next.receive(message);
			this.settle();
		});
	}

	receive(message: UpMessage): void {
		if (!message || typeof message.from !== 'string') return;
		if (typeof message.w === 'string') {
			this.receiveStream(message, message.w);
			return;
		}
		const known = this.viewers.has(message.from);
		switch (message.k) {
			case 'hello': {
				this.viewers.set(message.from, { seen: this.deps.now(), vw: message.vw, vh: message.vh });
				if (this.owner()![0] === message.from) {
					this.fitOwner();
				}
				if (!known) {
					this.settle();
					this.snapshotTo(message.from);
				}
				return;
			}
			case 'resnap':
				if (!known) return;
				this.touch(message.from);
				this.snapshotTo(message.from);
				return;
			case 'bye':
				this.drop(message.from);
				return;
			default: {
				if (!known) return;
				this.touch(message.from);
				const text = this.replayer.handle(message);
				if (message.k === 'copy') this.deps.send({ k: 'clip', to: message.from, text: text ?? '' });
				// Input changes the page: the next batch should not wait out the throttle (except bare hover).
				if (!(message.k === 'ptr' && message.ev === 'hover')) this.recorder.flush();
			}
		}
	}

	private snapshotTo(viewer: string): void {
		const snap = this.recorder.snapshot();
		this.deps.send({ k: 'snap', to: viewer, ...snap });
	}

	private armPrune(): void {
		if (this.pruneTimer !== null) return;
		this.pruneTimer = setInterval(() => this.prune(), 5000);
	}

	prune(): void {
		const now = this.deps.now();
		for (const [viewer, entry] of [...this.viewers]) if (now - entry.seen > VIEWER_TTL_MS) this.drop(viewer);
		for (const [stream, share] of [...this.shares]) if (!share.prune()) this.shares.delete(stream);
		this.settle();
	}

	private drop(viewer: string): void {
		const wasOwner = this.owner()?.[0] === viewer;
		if (!this.viewers.delete(viewer)) return;
		this.replayer.forget(viewer);
		if (this.viewers.size > 0) {
			// The next viewer inherits the window: it follows that viewer's viewport now.
			if (wasOwner) this.fitOwner();
			return;
		}
		this.recorder.stop();
		this.settle();
	}
}

/** The host wired to the app: batches out as app events (the Relay forwards them to the
 *  browsers), the window fitting and the focus emulation through the backend. */
export function createAppMirrorHost(): MirrorHost {
	let lastFit = '';
	return new MirrorHost(document, {
		send: (message) => void emit(MIRROR_DOWN, message).catch(() => undefined),
		fit: (width, height) => {
			const key = `${width}x${height}`;
			if (key === lastFit) return;
			lastFit = key;
			void remoteMirrorFit(width, height).catch(() => undefined);
		},
		focus: (enabled) => void remoteMirrorFocus(enabled).catch(() => undefined),
		now: () => Date.now()
	});
}
