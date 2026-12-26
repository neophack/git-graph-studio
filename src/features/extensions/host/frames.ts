// Frame/RPC plumbing: the per-extension sandbox frames, the real-Node remote handles, the message router and the frame-RPC call path.

import type { FrameHandle, PageFrameHandle, WebviewContextMenuReport, WebviewHandle } from './sharedTypes';
import type { ExtensionHost } from './extensionHost';

import { extProcessInvoke, extProcessPushEvent, extProcessRegistrations, extProcessRun, extProcessStart } from '../../../platform/ipc/extProcess';
import { describeDetail, extLog, levelForConsole } from '../extLog';
import { hook } from '../../../platform/hooks';



const RECOVERY_WINDOW_MS = 60_000;
const RECOVERY_MAX_ATTEMPTS = 3;
const RECOVERY_BACKOFF_MS = [0, 1500, 4000] as const;
const recoveryStates = new WeakMap<ExtensionHost, Map<string, { attempts: number; lastAttemptAt: number }>>();

function recoveryStateFor(host: ExtensionHost, extId: string): { attempts: number; lastAttemptAt: number } {
	let byExt = recoveryStates.get(host);
	if (!byExt) {
		byExt = new Map();
		recoveryStates.set(host, byExt);
	}
	let state = byExt.get(extId);
	if (!state) {
		state = { attempts: 0, lastAttemptAt: 0 };
		byExt.set(extId, state);
	}
	return state;
}

/** The delivery-gate half every webview surface carries — a tabbed panel's record and a
 *  sidebar view's alike: the frame hosting the page, the messages held until the page can
 *  receive them, and whether the frame's current document finished loading. */

/** The frames concern of ExtensionHost — assigned onto the prototype by host/index.ts. */
export const framesMethods: ThisType<ExtensionHost> = {
	backendHosted(extId: string): boolean {
		const ext = this.installedExts.find((candidate) => candidate.id === extId);
		return ext?.capabilities?.backend?.kind === 'node' || (this.nodeHostExe !== null && this.extHasMain.get(extId) === true);
	},

	remoteHandle(extId: string): FrameHandle {
		const existing = this.remoteHandles.get(extId);
		if (existing) return existing;
		const handle: FrameHandle = { remote: true, commandIds: new Set(), pendingCalls: new Set() };
		handle.send = (message) => {
			const data = message as { type?: string; event?: string };
			// `__studioExtEvent` pushes translate one-to-one; the frame-only channels (the
			// child-process events of the frame's own spawns) do not apply — a real-Node
			// extension spawns real processes itself.
			if (data?.type !== '__studioExtEvent') return;
			void extProcessPushEvent(extId, message).catch((error) => {
				if (data.event !== 'webviewViewMessage' && data.event !== 'webviewMessage') return;
				const detail = String(error);
				extLog('warn', extId, `push ${data.event} failed: ${detail}`);
				if (/(?:not running|stdin is closed|broken pipe|epipe)/i.test(detail)) {
					this.recoverDeadBackend(extId, detail);
				}
			});
		};
		handle.call = (method, args) => {
			if (method === 'runCommand') {
				const [command, commandArgs] = args as [string, unknown[] | undefined];
				return extProcessRun(extId, command, commandArgs ?? []);
			}
			return extProcessInvoke(extId, method, args);
		};
		this.remoteHandles.set(extId, handle);
		return handle;
	},

	recoverDeadBackend(extId: string, reason: string): void {
		if (this.recoveringBackends.has(extId)) return;
		const state = recoveryStateFor(this, extId);
		const now = Date.now();
		if (now - state.lastAttemptAt > RECOVERY_WINDOW_MS) {
			state.attempts = 0;
		}
		if (state.attempts >= RECOVERY_MAX_ATTEMPTS) {
			extLog('error', extId, `backend crashed ${state.attempts} times within ${RECOVERY_WINDOW_MS / 1000}s — automatic restart paused to prevent a crash loop`);
			return;
		}
		const delay = RECOVERY_BACKOFF_MS[Math.min(state.attempts, RECOVERY_BACKOFF_MS.length - 1)] ?? 4000;
		state.attempts += 1;
		state.lastAttemptAt = now;
		this.recoveringBackends.add(extId);
		extLog('warn', extId, `backend disconnected (${reason}) — restarting (attempt ${state.attempts}/${RECOVERY_MAX_ATTEMPTS}${delay > 0 ? ` in ${delay} ms` : ''}) and re-resolving views`);
		const run = (): void => {
			void this.ensureNodeHost(extId)
				.then(() => {
					this.resetViewsAfterBackendRestart(extId);
				})
				.catch((error) => {
					extLog('warn', extId, `automatic backend recovery failed: ${String(error)}`);
				})
				.finally(() => {
					this.recoveringBackends.delete(extId);
				});
		};
		if (delay > 0) setTimeout(run, delay);
		else run();
	},

	async ensureNodeHost(extId: string): Promise<void> {
		this.frames.set(extId, this.remoteHandle(extId));
		const startedAt = performance.now();
		try {
			await extProcessStart(extId);
			// The duration is the whole activation (the handshake answers after it) — the
			// number to read against the backend's handshake deadline.
			extLog('info', extId, `extension host process started (${Math.round(performance.now() - startedAt)} ms)`);
		} catch (error) {
			this.frames.delete(extId);
			this.reportActivationFailure(extId, String(error), describeDetail(error));
			throw error;
		}
		// One backend per instance, several frontends: a remote page attaches to a backend
		// the desktop window activated long before, and every registration of that
		// activation (its commands, its `setContext` keys, its view providers) landed there.
		// The backend keeps them (`ext_process_registrations`); replayed here, the page shows
		// the same entries — the Claude Code container, the Git Graph button.
		if (hook('session').frontendClass() === 'remote') await this.replayRegistrations(extId);
	},

	async replayRegistrations(extId: string): Promise<void> {
		const entries = await extProcessRegistrations(extId).catch(() => null);
		for (const entry of entries ?? []) this.applyMirroredState(extId, entry.method, entry.args ?? []);
		if (entries?.length) extLog('info', extId, `replayed ${entries.length} registration(s) of the running backend`);
	},

	applyMirroredState(extId: string, method: string, args: unknown[]): void {
		const handle = this.frames.get(extId) ?? this.remoteHandle(extId);
		this.frames.set(extId, handle);
		// A mirrored create or reveal this frontend's own user caused — they were just
		// interacting with this extension's copy, and the tap's replay into the PC's real
		// page opened the panel (a "new session" tap in the mirrored chat, 2026-10-16: on the
		// phone, claude's newly opened session page never came to the foreground) — is the
		// one create/reveal that may
		// take the foreground: the holds below are K7's "another frontend's act stays in the
		// background", and this act is not another frontend's. The backend cannot say it (a
		// replayed tap reads as the PC user's own input, and `caller` names no one); the
		// copy's input trail is the only witness.
		const ownAct = (method === 'webview.create' || method === 'webview.reveal') && hook('webviewStreams')?.recentCopyInteraction?.(extId) === true;
		// Webview traffic (a per-frontend page's pushes — the phone's Git Graph, 2026-10-18):
		// a frontend showing the stream as a COPY follows the desktop's live page and never
		// applies it, and a frontend whose own page is not mounted drops it — the page asks
		// its own state when it boots, and queueing every push for a surface that may never
		// open grows without bound. A panel's setHtml is the exception: the html waits in
		// the record for the surface's mount (serve holds it), bounded as one string.
		if (method === 'webview.setHtml' || method === 'webview.postMessage' || method === 'webviewView.postMessage') {
			if (this.sharesWebviews(extId)) return;
			if (method !== 'webview.setHtml') {
				const record = method === 'webview.postMessage'
					? this.webviews.get(this.webviewKey(extId, args[0] as number))
					: this.webviewViews.get(args[0] as string);
				if (!record?.frame) return;
			}
		}
		// The own-act reveal cuts THROUGH the page holds, not just past its own: another
		// operation's hold can still be live when the mirrored event lands (a sync apply in
		// flight, a catch-up merge, a close of the stale tab the same click deduplicated) —
		// `revealEditorPage`'s hold gate would eat the pull and the page this user's own tap
		// opened would stay in the background behind a hold that exists to stop REMOTE acts
		// (2026-10-16: on the phone, a tap on claude's new session/history opened a new page
		// that never came to the foreground). This act
		// is the user's own navigation, and that is the one thing no hold gates.
		const revealOwnAct = (): void => (hook('navigation').revealEditorPageUngated ?? hook('navigation').revealEditorPage)();
		if (this.sharesWebviews(extId)) {
			const panelId = args[0] as number;
			switch (method) {
				case 'webview.create': {
					// The own-act create takes the foreground — the tap that caused it was
					// this user's, so the copy's tab activates and (with the hold skipped
					// below) the page comes forward. Any other create keeps the extension's
					// own preserveFocus: the copy joins in exactly the posture the serving
					// frontend's real tab did. Forcing the foreground here would activate
					// this side's copy of a panel the other side opened in the background —
					// each side's fresh-tab suppression then eats the activation on both
					// ends, the open never reaches the other side, and its next activation
					// drags this phone's just-opened page away (2026-10-16: a page opened
					// on the remote side never synced to the PC, so the PC's activation
					// of its page covered it again).
					if (ownAct) {
						const create = [...args];
						create[4] = false;
						args = create;
					}
					break;
				}
				case 'webview.dispose':
					this.releaseWebview(extId, panelId);
					return;
				case 'webview.reveal': {
					// Another frontend's reveal, mirrored here: the tab comes forward, but
					// never the page — a page hold wraps the reveal (its activation is the
					// OTHER side's act, not this user's; 2026-10-16, the files page kept
					// being pushed to the front by other pages — K7, each frontend's layout
					// is its own). Except the reveal
					// this frontend's own copy interaction caused: that one comes forward,
					// ungated — a hold another operation still holds must not keep it back.
					const release = ownAct ? null : hook('navigation').holdPage();
					try {
						const view = this.webviews.get(this.webviewKey(extId, panelId));
						// A copy closed here reopens: the panel itself lives on in the desktop window.
						if (view && !this.webviewCopies.has(this.webviewKey(extId, panelId))) this.onOpenWebview?.(panelId, view.title, extId, undefined, true);
						else if (view) this.onRevealWebviewTab?.(this.webviewTabId(extId, panelId));
						if (ownAct && view) revealOwnAct();
					} finally {
						release?.();
					}
					return;
				}
			}
		}
		// The mirrored serve runs async (the tab opens when the request settles): the page
		// hold rides its whole length, so the create's own activation lands in the
		// background — unless the create is this frontend's own act (ownAct above), whose
		// page pull then rides after the serve, ungated, for the same reason as the reveal's.
		const release = ownAct ? null : hook('navigation').holdPage();
		void this.serveRequest(method, args, extId, handle)
			.then(() => {
				if (ownAct) revealOwnAct();
			})
			.catch((error) => extLog('warn', extId, `mirrored ${method} failed: ${String(error)}`))
			.finally(() => release?.());
	},

	callFrame(handle: FrameHandle, method: string, args: unknown[]): Promise<unknown> {
		// A remote handle (the real-Node extension host): the call crosses ggs-ext/1, and
		// the backend process dying fails it the way a closed frame would.
		if (handle.call) {
			return new Promise((resolve, reject) => {
				const cancel = (error: Error) => {
					handle.pendingCalls.delete(cancel);
					reject(error);
				};
				handle.pendingCalls.add(cancel);
				void handle.call!(method, args).then(
					(value) => {
						handle.pendingCalls.delete(cancel);
						resolve(value);
					},
					(error) => cancel(error instanceof Error ? error : new Error(String(error)))
				);
			});
		}
		return new Promise((resolve, reject) => {
			const id = this.nextCallId++;
			const send = handle.send;
			if (!send) return reject(new Error('extension frame is not loaded'));
			const finish = (event: MessageEvent) => {
				const data = event.data as { type?: string; id?: number; ok?: boolean; result?: unknown };
				if (data?.type === '__studioExtCallResult' && data.id === id) {
					window.removeEventListener('message', finish);
					handle.pendingCalls.delete(cancel);
					if (data.ok) resolve(data.result);
					else reject(data.result);
				}
			};
			const cancel = (error: Error) => {
				window.removeEventListener('message', finish);
				handle.pendingCalls.delete(cancel);
				reject(error);
			};
			handle.pendingCalls.add(cancel);
			window.addEventListener('message', finish);
			send({ type: '__studioExtCall', id, method, args });
		});
	},

	onMessage(event: MessageEvent): void {
		const data = event.data as { type?: string; id?: number; method?: string; args?: unknown[]; ok?: boolean; result?: unknown; extensionId?: string; error?: string; stack?: string; text?: string; kind?: string };
		if (!data || typeof data !== 'object') return;

		// An extension page's RPC (the composed bootstrap's acquireGgsApi): routed by the
		// frame it came from, the same way the logic frames' __studioExtRpc is.
		if ((data as { __ggsPage?: boolean }).__ggsPage === true) {
			const page = this.pageFor(event.source);
			if (!page) return;
			const message = data as { kind?: string; id?: number; method?: string; args?: unknown[], message?: { command?: string, commits?: number } };
			// A page's own render report — the one observation a frame cannot give any other
			// way (its DOM and its console live behind the process boundary). Any page may
			// report; the host only logs, and the automated full-app check reads the trail.
			if (message.kind === 'message' && message.message?.command === '__viewRendered') {
				console.debug(`[ggs] view rendered: ${message.message.commits ?? '?'} commits (${page.pageId})`);
				return;
			}
			if (message.kind === 'message' && message.message?.command === '__viewDiff') {
				const report = message.message as { file?: string; additions?: number; deletions?: number; header?: string };
				console.debug(`[ggs] view diff ready: ${report.file} (+${report.additions ?? 0}/-${report.deletions ?? 0}) ${report.header ?? ''}`);
				return;
			}
			if (message.kind === 'rpc' && typeof message.method === 'string') {
				// The page source is always a Window (a frame), and jsdom's postMessage takes
				// the targetOrigin string form — not the options object the DOM lib offers.
				const pageWindow = event.source as Window | null;
				this.servePageRpc(message.method, message.args ?? [], page).then(
					(result) => pageWindow?.postMessage({ __ggsHost: true, type: 'rpcResult', id: message.id, ok: true, result }, '*'),
					(error) => pageWindow?.postMessage({ __ggsHost: true, type: 'rpcResult', id: message.id, ok: false, result: String(error) }, '*')
				);
			}
			return;
		}

		// A webview panel's or webview view's message (the composed acquireVsCodeApi
		// bootstrap): it belongs to the panel or view whose frame sent it, and crosses to
		// the owning extension's frame.
			if ((data as { __ggsWebview?: boolean }).__ggsWebview === true) {
					const message = data as { kind?: string; message?: unknown };
					if (message.kind === 'trace') {
						const signal = message.message as { source?: string; type?: string; channel?: string; rpcPath?: string };
						extLog('debug', 'host', `webview signal: ${signal.source ?? ''} ${signal.type ?? ''} ${signal.channel ?? ''} ${signal.rpcPath ?? ''}`.trim());
						return;
					}
					if (message.kind === 'pageError') {
						const failure = message.message as { level?: string; message?: string; source?: string; line?: number; column?: number; stack?: string };
						const level = failure.level === 'warn' ? 'warn' : 'error';
						const loc = failure.line || failure.column ? `:${failure.line ?? 0}:${failure.column ?? 0}` : '';
						const detail = `${failure.message ?? ''} ${failure.source ?? ''}${loc}${failure.stack ? ` ${failure.stack}` : ''}`.trim();
						extLog(level, 'host', `webview page ${level}: ${detail}`.slice(0, 2000));
						return;
					}
					if (message.kind === 'contextmenu') {
						// The page's unclaimed right-click: the workbench's webview menu, keyed by
						// the panel's viewType or the view's id (VS Code's `webviewId`).
						const report = data as WebviewContextMenuReport;
						const panel = this.webviewFor(event.source);
						if (panel?.frame) {
							this.showWebviewContextMenu(panel.frame, panel.viewType ?? '', report);
							return;
						}
						const section = this.webviewViewFor(event.source);
						const frame = section ? this.webviewViews.get(section.viewId)?.frame : null;
						if (section && frame) this.showWebviewContextMenu(frame, section.viewId, report);
						return;
					}
					if (message.kind !== 'message') return;
					const view = this.webviewFor(event.source);
				if (view) {
					this.noteWebviewReady(view, `${view.extId}#${view.panelId}`);
					this.noteWebviewSessionTraffic(view.extId, view.panelId, message.message);
					this.noteClaudeTap(view.extId, view.panelId, 'in', message.message);
					this.frames.get(view.extId)?.send?.({ type: '__studioExtEvent', event: 'webviewMessage', panelId: view.panelId, message: message.message });
					return;
				}
				const webView = this.webviewViewFor(event.source);
				if (webView) {
					const record = this.webviewViews.get(webView.viewId);
					if (record) this.noteWebviewReady(record, `view:${webView.extId}/${webView.viewId}`);
					this.noteWebviewSessionTraffic(webView.extId, null, message.message);
					this.frames.get(webView.extId)?.send?.({ type: '__studioExtEvent', event: 'webviewViewMessage', viewId: webView.viewId, message: message.message });
					return;
				}
			// A page that speaks but belongs to no panel: its replies go nowhere and the
			// page usually waits forever — one of the blank-page shapes.
			extLog('warn', 'host', `a webview page sent ${String((message.message as { command?: string } | null)?.command ?? 'a message')} but no panel or view owns its frame — dropped`);
			return;
		}

		if (data.type === '__studioExtBootLog') {
			// The frames' own console, mirrored across the sandbox (their entries never reach
			// the workbench's console otherwise): a package's errors and warnings are
			// anomalies the log keeps; its chatter is debug.
			const handle = this.frameFor(event.source);
			const level = levelForConsole(String((data as { level?: string }).level ?? 'log'));
			extLog(level, handle ? this.extIdFor(handle) : 'frame', `console: ${String(data.text ?? '').slice(0, 2000)}`);
			return;
		}
		if (data.type === '__studioExtActivated') {
			// Lazy activation waits for exactly this; eager activation never set a waiter.
			extLog('info', data.extensionId ?? 'extension', 'activated');
			this.activationWaiters.get(data.extensionId ?? '')?.();
			this.activationWaiters.delete(data.extensionId ?? '');
			return; // activation succeeded; nothing to surface
		}
		if (data.type === '__studioExtActivateFailed') {
			// The failure surfaces as a notification; a lazy activation waiting on it settles
			// rather than hanging its trigger. The stack (when the frame captured one) is the
			// only way to point at the line in a foreign package that tripped.
			this.activationWaiters.get(data.extensionId ?? '')?.();
			this.activationWaiters.delete(data.extensionId ?? '');
			this.reportActivationFailure(data.extensionId ?? 'extension', String(data.error ?? 'unknown error'), typeof data.stack === 'string' ? data.stack : null);
			// The dead frame record must not stay: `ensureActive` answers resolved on it, so
			// every later command of the extension dispatched into a frame with no handler
			// and silently no-oped forever. The teardown (the same pass a deactivate runs,
			// minus asking the dead frame to deactivate) drops the record and its iframe,
			// unregisters what the failed activation managed to register, and the next
			// `ensureActive` re-activates — VS Code's own retry-on-next-trigger shape.
			if (this.frames.has(data.extensionId ?? '')) this.deactivate(data.extensionId ?? '');
			return;
		}

		if (data.type === '__studioExtRpc') {
			const handle = this.frameFor(event.source);
			if (!handle) return;
			const extId = this.extIdFor(handle);
			this.serve(data.method!, data.args ?? [], extId, handle).then(
				(result) => event.source?.postMessage({ type: '__studioExtRpcResult', id: data.id, ok: true, result }, { targetOrigin: '*' }),
				(error) => event.source?.postMessage({ type: '__studioExtRpcResult', id: data.id, ok: false, result: String(error) }, { targetOrigin: '*' })
			);
		}
	},

	frameFor(source: MessageEventSource | null): FrameHandle | null {
		for (const handle of this.frames.values()) {
			if (handle.frame && handle.frame.contentWindow === source) return handle;
		}
		return null;
	},

	pageFor(source: MessageEventSource | null): PageFrameHandle | null {
		for (const page of this.pageFrames.values()) {
			if (page.frame.contentWindow === source) return page;
		}
		return null;
	},

	webviewFor(source: MessageEventSource | null): WebviewHandle | null {
		for (const view of this.webviews.values()) {
			if (view.frame?.contentWindow === source) return view;
		}
		return null;
	},

	extIdFor(handle: FrameHandle): string {
		for (const [id, h] of this.frames) if (h === handle) return id;
		return 'extension';
	},

	extIdForHandle(handle: FrameHandle): string {
		return this.extIdFor(handle);
	},
};
