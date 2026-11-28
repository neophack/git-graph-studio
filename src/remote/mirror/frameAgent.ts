// The mirror's half that runs INSIDE a webview document the workbench cannot read. A webview
// that embeds an agent iframe (Antigravity's panel: `bridge.js` around the `agy` hub's page)
// is staged on the backend's loopback origin — the nested page's frame-ancestors admits
// loopback, not about:srcdoc — and a loopback document is cross-origin to the workbench page,
// where the DOM replica's recorder would otherwise root (2026-11-28, the owner's report: the
// remote Antigravity page stayed on "Setting up Antigravity server..." — the last same-origin
// document the recorder could see). So the recorder and the input replayer run here, in the
// page's own document: the backend serves the page from the nested server's listener, which
// makes the agent iframe same-origin and readable, and only postMessage crosses — the
// composed boot's `__ggsMirrorHost` carries the workbench's requests in (WebviewShare,
// webviewShare.ts) and the batches out.
//
// Bundled to ONE classic script by scripts/mirror-frame-agent.mjs and inlined right after
// the boot. Nothing runs until the workbench says start, and it stops with the last viewer.

import { DomRecorder, syncMirrorAnimationPolicy } from './recorder';
import { InputReplayer } from './replay';
import type { MirrorAgentMessage, MirrorAgentRequest, UpMessage } from './protocol';

interface MirrorHost {
	send(message: MirrorAgentMessage): void;
	onHost(listener: (request: MirrorAgentRequest) => void): void;
}

/** This agent, once wired — a probe or the page can tell it is alive. */
interface AgentSurface {
	version: number;
}

/** The window as this script and the composed boot (webviews.ts) share it: the boot installs
 *  the host ahead of this script, this script leaves the agent behind. Spelled as a local
 *  type — a `declare global` here would widen `Window` for the whole app for two names one
 *  inlined script reads. */
type AgentWindow = Window & {
	__ggsMirrorHost?: MirrorHost;
	__ggsMirrorAgent?: AgentSurface;
};

let recorder: DomRecorder | null = null;
let replayer: InputReplayer | null = null;
let host: MirrorHost | null = null;

/** The events that count as the PC user's own input on this page (§9.2). Observed,
 *  capture-phase, passive — the page's own handling is untouched. */
const LOCAL_INPUTS = ['wheel', 'pointerdown', 'keydown'] as const;
const LOCAL_OPTS = { capture: true, passive: true } as const;
/** Only the browser's trusted events count: what the replayer dispatches here is not. */
const onLocalInput = (event: Event): void => {
	if (event.isTrusted) host?.send({ kind: 'localInput' });
};

function syncAnimations(forceEnable = false): void {
	const disable = !forceEnable && (document.hidden || !document.hasFocus() || window.innerWidth === 0 || window.innerHeight === 0);
	syncMirrorAnimationPolicy(document, disable);
	for (const frame of Array.from(document.querySelectorAll('iframe'))) {
		try {
			syncMirrorAnimationPolicy(frame.contentDocument, disable);
		} catch {
			// Cross-origin frame: skip.
		}
	}
}

const onVisibilityOrFocus = (): void => syncAnimations();

function start(next: MirrorHost): void {
	if (recorder) return;
	host = next;
	syncAnimations();
	window.addEventListener('focus', onVisibilityOrFocus);
	window.addEventListener('blur', onVisibilityOrFocus);
	document.addEventListener('visibilitychange', onVisibilityOrFocus);
	// This page's whole world is loopback (its own origin, the nested agent page's): every
	// loopback URL crosses as the copy's loopback-asset route.
	recorder = new DomRecorder(document, (ops, seq) => host?.send({ kind: 'ops', seq, ops }), { loopback: true });
	replayer = new InputReplayer(recorder, document);
	for (const type of LOCAL_INPUTS) document.addEventListener(type, onLocalInput, LOCAL_OPTS);
}

function stop(): void {
	if (!recorder) return;
	for (const type of LOCAL_INPUTS) document.removeEventListener(type, onLocalInput, LOCAL_OPTS);
	window.removeEventListener('focus', onVisibilityOrFocus);
	window.removeEventListener('blur', onVisibilityOrFocus);
	document.removeEventListener('visibilitychange', onVisibilityOrFocus);
	syncAnimations(true);
	recorder.stop();
	recorder = null;
	replayer = null;
	host = null;
}

function handle(request: MirrorAgentRequest, from: MirrorHost): void {
	switch (request.op) {
		case 'start':
			start(from);
			host?.send({ kind: 'ready' });
			return;
		case 'stop':
			stop();
			return;
		case 'snapshot':
			start(from);
			host?.send({ kind: 'snap', ...recorder!.snapshot() });
			return;
		case 'input': {
			if (!recorder || !replayer || !host) return;
			syncAnimations();
			const text = replayer.handle(request.message as UpMessage);
			if (text !== undefined) host.send({ kind: 'clip', to: request.message.from, text });
			// Input changed the page: the next batch should not wait out the throttle.
			recorder.flush();
			return;
		}
	}
}

/** Without the composed boot's host (a probe loading this script on its own), the same
 *  protocol over the parent directly: the parent alone drives it. */
function fallbackHost(): MirrorHost {
	return {
		send: (message) => window.parent.postMessage({ __ggsWebview: true, kind: 'mirror', message }, '*'),
		onHost: (listener) => {
			window.addEventListener('message', (event) => {
				const data = event.data as { __ggsWebviewHost?: unknown; type?: unknown } | null;
				if (!data || data.__ggsWebviewHost !== true || data.type !== 'mirror' || event.source !== window.parent) return;
				listener(data as MirrorAgentRequest);
			});
		}
	};
}

const agentWindow = window as AgentWindow;
const wired: MirrorHost = agentWindow.__ggsMirrorHost ?? fallbackHost();
wired.onHost((request) => handle(request, wired));
agentWindow.__ggsMirrorAgent = { version: 1 };
