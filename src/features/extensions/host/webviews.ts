import type { WebviewContextMenuReport, WebviewDelivery, WebviewViewRecord } from './sharedTypes';
// The webview surfaces: panels and sidebar views, mirror copies, the per-frontend
// instances (a remote's own phone-sized page of Git Graph, 2026-10-18), html composition
// (with the srcdoc history shield), load watchdogs, session bookkeeping and asset roots.

import { extAssetBase, jsonForScript } from './pages';
import type { ExtensionHost } from './extensionHost';

import { extLog, extLogOnce } from '../extLog';
import { extWebviewDocument, extWebviewHosted } from '../../../platform/ipc/extProcess';
import { hook } from '../../../platform/hooks';
import { el, showContextMenu, type MenuEntry } from '../../../platform/ui/index';
import { extensionViewContributions, menuItems } from '../contributions';
import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';

export const WEBVIEW_OPEN_PENDING_MS = 15_000;

/** A diff a page asks the workbench to open (the editor input's shape minus the kind):
 *  the two sides carry a revision/path/label and whether that side exists. */

/** One webview panel a frame extension created (`window.createWebviewPanel`): the tab-side
 *  record. The workbench opens the tab (`onOpenWebview`); the iframe lives in it and this
 *  host half feeds it HTML and relays messages both ways. */

/** One sidebar webview view (`window.registerWebviewViewProvider`): the section-side
 *  record — the same delivery gate a panel crosses, on the section's mount instead of a
 *  tab's (the sidebar chat is the same claude-code page a tab hosts, and blanks the same
 *  way when its first pushes cross before the section mounts). */

/** The srcdoc history shield — source text the composed boot embeds (and the test
 *  evaluates). An `about:srcdoc` document cannot carry history-entry URLs: a
 *  replaceState/pushState whose URL argument resolves against `about:srcdoc` throws
 *  SecurityError. Real webview apps rewrite their URL — claude-code's chat tracks the
 *  open session as `?session=<id>` — and the throw lands inside its message-processing
 *  effect, whose catch then SKIPS the message ("Skipped a message (system) that failed
 *  to process": a dropped chat message). The shield retries a refused call without the
 *  URL — the state still lands, the document keeps its address — and shields only calls
 *  that carried one: a failure of the state itself keeps throwing. */
export const SRCDOC_HISTORY_SHIM = `(function () {
	var patch = function (name) {
		var orig = History.prototype[name];
		var wrapped = function (state, title, url) {
			if (url === undefined) return orig.call(this, state, title);
			try { return orig.call(this, state, title, url); }
			catch (e) { return orig.call(this, state, title); }
		};
		wrapped.__ggsSrcdocShield = true;
		History.prototype[name] = wrapped;
	};
	patch('replaceState');
	patch('pushState');
})();`;

function webviewBoot(nonce: string | null, fileRoot: string, stateKey: string): string {
	return `<script${nonce ? ` nonce="${nonce}"` : ''}>
(function () {
	${SRCDOC_HISTORY_SHIM}
	if (globalThis._VSCODE_FILE_ROOT === undefined) globalThis._VSCODE_FILE_ROOT = ${jsonForScript(fileRoot)};
	var api = null;
	var storageKey = '__ggs_wv_state:' + ${jsonForScript(stateKey)};
	var state = undefined;
	try {
		var raw = window.sessionStorage && window.sessionStorage.getItem(storageKey);
		if (raw !== null && raw !== undefined) state = JSON.parse(raw);
	} catch (e) {}
	var describeConsoleValue = function (value) {
		if (typeof value === 'string') return value;
		if (value instanceof Error) return value.stack || value.name + ': ' + value.message;
		if (value !== null && typeof value === 'object') {
			var seen = [];
			try {
				var text = JSON.stringify(value, function (key, item) {
					if (/(?:token|password|authorization|secret|api[_-]?key|credential)/i.test(key)) return '<redacted>';
					if (item instanceof Error) return { name: item.name, message: item.message, stack: item.stack };
					if (typeof item === 'bigint') return String(item);
					if (item !== null && typeof item === 'object') {
						if (seen.indexOf(item) !== -1) return '[Circular]';
						seen.push(item);
					}
					return item;
				});
				if (text !== undefined) return text;
			} catch (e) {}
		}
		try { return String(value); } catch (e) { return '<unprintable>'; }
	};
	// A loopback-staged webview's parent is cross-origin: identity comparison and
	// postMessage are safe, but reading parent.console aborts the whole script on
	// WebKit before acquireVsCodeApi is installed.
	// Every console.error crosses as a pageError — a postmessage-rpc "not implemented"
	// probe included (the plugin's page is required to implement its RPC endpoints;
	// the report is never demoted to a debug trace).
	if (window.console && window !== parent) {
		for (let level of ['error', 'warn']) {
			const original = console[level].bind(console);
			console[level] = function () {
				var args = Array.from(arguments);
				parent.postMessage({ __ggsWebview: true, kind: 'pageError', message: { level: level, message: 'console.' + level, source: args.map(describeConsoleValue).join(' ').slice(0, 1800) } }, '*');
				original.apply(null, args);
			};
		}
	}
	window.acquireVsCodeApi = function () {
		if (api) throw new Error('An instance of the vscode API has already been acquired');
		api = {
			postMessage: function (message) { parent.postMessage({ __ggsWebview: true, kind: 'message', message: message }, '*'); },
			getState: function () { return state; },
			setState: function (value) {
				state = value;
				try {
					if (window.sessionStorage) {
						if (value === undefined) window.sessionStorage.removeItem(storageKey);
						else window.sessionStorage.setItem(storageKey, JSON.stringify(value));
					}
				} catch (e) {}
				return value;
			}
		};
		return api;
	};
	window.addEventListener('error', function (event) {
		var resource = event.target && (event.target.src || event.target.href);
		parent.postMessage({ __ggsWebview: true, kind: 'pageError', message: { message: event.message || 'resource load failed', source: event.filename || resource, line: event.lineno, column: event.colno, stack: event.error && event.error.stack } }, '*');
	}, true);
	window.addEventListener('unhandledrejection', function (event) {
		var reason = event.reason;
		parent.postMessage({ __ggsWebview: true, kind: 'pageError', message: { message: 'unhandled rejection', source: String(reason && reason.message || reason), stack: reason && reason.stack } }, '*');
	});
		// The DOM mirror's door into this document (module 19's frameAgent.ts, inlined right
		// after this boot): a webview staged on the backend's loopback origin is cross-origin
		// to the workbench page, so the mirror's recorder runs in HERE and only postMessage
		// crosses. The agent subscribes below; its batches go up under the mirror envelope.
		var mirrorHosts = [];
		window.__ggsMirrorHost = {
			onHost: function (fn) { mirrorHosts.push(fn); },
			send: function (message) { parent.postMessage({ __ggsWebview: true, kind: 'mirror', message: message }, '*'); }
		};
		var messageQueue = [];
		var messageBurst = false;
	var dispatchHostMessage = function (message) {
		window.dispatchEvent(new MessageEvent('message', { data: message, origin: String(window.origin), source: window.parent }));
	};
	var drainHostMessages = function () {
		if (messageQueue.length === 0) {
			messageBurst = false;
			return;
		}
		var batch = messageQueue.splice(0);
		// Keep burst mode active across one more macrotask turn so messages arriving while
		// this batch renders coalesce too and React's scheduler (MessageChannel) always gets
		// a turn between bursts — preventing React #185 on rapid streaming postMessage floods.
		setTimeout(drainHostMessages, 0);
		for (var i = 0; i < batch.length; i++) dispatchHostMessage(batch[i]);
	};
	window.addEventListener('message', function (event) {
		var data = event.data;
		if (data && typeof data.source === 'string' && (data.channel || data.rpcPath)) parent.postMessage({ __ggsWebview: true, kind: 'trace', message: { source: data.source, type: data.type, channel: data.channel, rpcPath: data.rpcPath } }, '*');
		if (!data || data.__ggsWebviewHost !== true) return;
		// The transport envelope is private to this boot: an extension's own message
		// listener (Antigravity's bridge) sees only the unwrapped protocol message.
		event.stopImmediatePropagation();
		// The mirror's requests never reach the page at all, and the parent alone may
		// drive them: a nested page holding this window can post, but is not the parent.
		if (data.type === 'mirror') {
			if (event.source === window.parent) for (var m = 0; m < mirrorHosts.length; m++) mirrorHosts[m](data);
			return;
		}
		// The re-dispatch carries the page's own origin: a synthetic MessageEvent's origin
		// is "" otherwise, and claude-code 2.1.330's client (uUn) drops every host message
		// whose origin is not the page's own — the chat's replies, the sessions list's
		// answers, all of it. The value must be window.origin (the document origin this
		// srcdoc page inherits from the workbench, what the client's gate compares
		// against) — the location-based spelling is "null" for an about:srcdoc URL. The
		// source must be the real parent too: Antigravity rejects source=null before its
		// nested agent can announce ready or serve any RPC.
		if (data.type === 'message') {
			if (messageBurst) {
				messageQueue.push(data.message);
			} else {
				messageBurst = true;
				setTimeout(drainHostMessages, 0);
				dispatchHostMessage(data.message);
			}
		}
		if (data.type === 'theme') {
			// VS Code defines the --vscode-* variables (and the kind class) in every webview
			// document itself; the host pushes its theme here for the same effect. The
			// variables land on the document's inline style too — VS Code writes them there,
			// and package script reads them back through documentElement.style.
			var style = document.getElementById('__ggsTheme');
			if (style && typeof data.css === 'string') style.textContent = data.css;
			if (data.vars) {
				var inline = document.documentElement.style;
				for (var name in data.vars) inline.setProperty(name, data.vars[name]);
			}
			var kind = data.kind === 'vscode-light' ? 'vscode-light' : 'vscode-dark';
			document.documentElement.classList.remove('vscode-dark', 'vscode-light');
			document.documentElement.classList.add(kind);
			document.documentElement.setAttribute('data-vscode-theme-kind', kind);
			if (document.body) {
				document.body.classList.remove('vscode-dark', 'vscode-light');
				document.body.classList.add(kind);
				document.body.setAttribute('data-vscode-theme-kind', kind);
			}
		}
		if (data.type === 'edit') {
			// The workbench menu's Cut / Paste land back where the right-click was: the
			// menu's click moved the focus out of this document, so the field (and a
			// contenteditable's range) the menu opened on is restored first.
			if (menuTarget && typeof menuTarget.focus === 'function') menuTarget.focus();
			if (menuRange) {
				var restore = window.getSelection();
				if (restore) { restore.removeAllRanges(); restore.addRange(menuRange); }
			}
			if (data.action === 'delete') document.execCommand('delete', false);
			else if (data.action === 'insertText') document.execCommand('insertText', false, String(data.text));
		}
	});
	// VS Code's webview context menu: a right-click the page did not claim itself
	// (preventDefault) crosses to the workbench, which shows Cut / Copy / Paste and the
	// extensions' webview/context entries instead of the browser's own menu. The
	// data-vscode-context attributes from the target up merge into the menu's context,
	// the innermost key winning, as VS Code's own webview host does.
	var menuTarget = null;
	var menuRange = null;
	window.addEventListener('contextmenu', function (event) {
		if (event.defaultPrevented) return;
		event.preventDefault();
		var context = {};
		for (var node = event.target; node && node.nodeType === 1; node = node.parentElement) {
			var raw = node.getAttribute('data-vscode-context');
			if (!raw) continue;
			try {
				var parsed = JSON.parse(raw);
				for (var key in parsed) if (!(key in context)) context[key] = parsed[key];
			} catch (e) {}
		}
		var active = document.activeElement;
		var field = active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA') && typeof active.selectionStart === 'number' ? active : null;
		var selection = window.getSelection();
		var text = field ? field.value.slice(field.selectionStart, field.selectionEnd) : (selection ? String(selection) : '');
		var editable = field ? !field.readOnly && !field.disabled : !!(event.target && event.target.isContentEditable);
		menuTarget = field || (editable ? active : null);
		menuRange = !field && selection && selection.rangeCount > 0 ? selection.getRangeAt(0).cloneRange() : null;
		parent.postMessage({ __ggsWebview: true, kind: 'contextmenu', x: event.clientX, y: event.clientY, context: context, selection: text, editable: editable }, '*');
	});
})();
</script>`;}

/** Compose the theme (the active theme's variable definitions and its kind class) and the
 *  bootstrap into a webview document (the `compose_page` rule: inside `<head>` when there
 *  is one, else after `<html>`, else at the very start). VS Code defines `--vscode-*` in
 *  every webview document itself — without the same injection here, every `var(--vscode-…)`
 *  in a package's own CSS is undefined, and widgets (dropdown menus above all) render with
 *  no background at all. */

const CSP_META_CONTENT_ATTR = /(\bcontent=)(["'])([\s\S]*?)\2/i;

/** Ensure the host's injected inline boot/theme scripts can run under a strict page CSP
 *  (e.g. `script-src ${webview.cspSource};` with neither `'unsafe-inline'` nor a page nonce):
 *  when the page declares its own nonce we reuse it; when it allows `'unsafe-inline'` we leave
 *  the policy untouched (adding a nonce would disable `'unsafe-inline'`); otherwise we mint a
 *  boot nonce and allow it in `script-src`. */
function ensureBootScriptCspNonce(html: string, existingNonce: string | null): { html: string; nonce: string | null } {
	if (existingNonce !== null) return { html, nonce: existingNonce };
	let needsScriptNonce = false;
	let needsStyleNonce = false;
	html.replace(CSP_META_TAG, (tag) => {
		const contentMatch = CSP_META_CONTENT_ATTR.exec(tag);
		if (!contentMatch) return tag;
		const directives = contentMatch[3].split(';').map((part) => part.trim()).filter(Boolean);
		const defaultDir = directives.find((d) => /^default-src\b/i.test(d));
		const scriptDir = directives.find((d) => /^script-src\b/i.test(d)) ?? defaultDir;
		const styleDir = directives.find((d) => /^style-src\b/i.test(d)) ?? defaultDir;
		if (scriptDir && !/'unsafe-inline'/i.test(scriptDir)) needsScriptNonce = true;
		if (styleDir && !/'unsafe-inline'/i.test(styleDir)) needsStyleNonce = true;
		return tag;
	});
	if (!needsScriptNonce && !needsStyleNonce) return { html, nonce: null };
	const bootNonce = `ggs-boot-${Math.random().toString(36).slice(2)}${Date.now().toString(36)}`;
	const patched = html.replace(CSP_META_TAG, (tag) => tag.replace(CSP_META_CONTENT_ATTR, (_m, prefix: string, quote: string, policy: string) => {
		const directives = policy.split(';').map((part) => part.trim()).filter(Boolean);
		let patchedScript = false;
		let patchedStyle = false;
		const updated = directives.map((directive) => {
			if (needsScriptNonce && /^script-src\b/i.test(directive)) {
				patchedScript = true;
				return /'unsafe-inline'/i.test(directive) ? directive : `${directive} 'nonce-${bootNonce}'`;
			}
			if (needsStyleNonce && /^style-src\b/i.test(directive)) {
				patchedStyle = true;
				return /'unsafe-inline'/i.test(directive) ? directive : `${directive} 'nonce-${bootNonce}'`;
			}
			return directive;
		});
		const defaultDir = directives.find((d) => /^default-src\b/i.test(d));
		if (needsScriptNonce && !patchedScript && defaultDir && !/'unsafe-inline'/i.test(defaultDir)) {
			const inherited = defaultDir.replace(/^default-src\b/i, '').trim();
			updated.push(`script-src ${inherited ? `${inherited} ` : ''}'nonce-${bootNonce}'`);
		}
		if (needsStyleNonce && !patchedStyle && defaultDir && !/'unsafe-inline'/i.test(defaultDir)) {
			const inherited = defaultDir.replace(/^default-src\b/i, '').trim();
			updated.push(`style-src ${inherited ? `${inherited} ` : ''}'nonce-${bootNonce}'`);
		}
		return `${prefix}${quote}${updated.join('; ')}${quote}`;
	}));
	return { html: patched, nonce: bootNonce };
}

/** JSON inside a single-quoted data attribute must entity-escape its apostrophes. The
 *  DOM decodes them on read, so `JSON.parse(getAttribute(...))` sees the original text. */
export function escapeDataJsonAttributes(html: string): string {
	return html.replace(/(\bdata-[\w-]+=')([\s\S]*?)('(?:\s*\/?>|\s+[\w:-]+=))/g, (whole, prefix: string, value: string, suffix: string) => {
		if (!/^\s*[\[{]/.test(value)) return whole;
		return `${prefix}${value.replace(/'/g, '&#39;')}${suffix}`;
	});
}

/** Remove Chromium-only `interactive-widget=...` from `<meta name="viewport">` tags on
 *  non-Chromium engines (WKWebView/WebKit logs an error for unrecognized viewport keys). */
export function stripUnsupportedViewportKeys(html: string, userAgent = typeof navigator === 'undefined' ? '' : navigator.userAgent): string {
	if (/(?:Chrome|Chromium)\//.test(userAgent) || !/interactive-widget/i.test(html)) return html;
	return html.replace(/<meta\b[^>]*>/gi, (tag) => {
		if (!/\bname\s*=\s*(?:["']viewport["']|viewport\b)/i.test(tag)) return tag;
		return tag.replace(/(\bcontent\s*=\s*)(["'])([\s\S]*?)\2/i, (_m, prefix: string, quote: string, content: string) => {
			const kept = content
				.split(',')
				.map((part) => part.trim())
				.filter((part) => part !== '' && !/^interactive-widget(?:=|$)/i.test(part));
			return `${prefix}${quote}${kept.join(', ')}${quote}`;
		});
	});
}

function composeWebview(html: string, theme: { kind: 'vscode-dark' | 'vscode-light'; css: string; vars: Record<string, string> } | null, fileRoot: string, owner: string, mirrorAgent: string | null = null): string {
	// The extension's own CSP nonce (VS Code's convention: the html declares one nonce and
	// the injected api script reuses it) — without it a `script-src 'nonce-…'` policy
	// blocks the boot and the webview can never speak. When a page sets a strict `script-src`
	// or `style-src` without a nonce or `'unsafe-inline'`, we mint a boot nonce for host tags.
	const existingNonce = /\bnonce=(["'])([A-Za-z0-9+/=_-]+)\1/.exec(html)?.[2] ?? null;
	const { html: preparedHtml, nonce } = ensureBootScriptCspNonce(
		stripUnsupportedViewportKeys(escapeDataJsonAttributes(html)),
		existingNonce
	);
	const themeHead = theme === null
		? ''
		: `<style id="__ggsTheme"${nonce ? ` nonce="${nonce}"` : ''}>${theme.css}</style><script${nonce ? ` nonce="${nonce}"` : ''}>document.documentElement.classList.add('${theme.kind}');document.documentElement.setAttribute('data-vscode-theme-kind','${theme.kind}');var s=document.documentElement.style,v=${jsonForScript(theme.vars)};for(var k in v)s.setProperty(k,v[k]);(function(){var k='${theme.kind}',a=function(){if(!document.body)return false;document.body.classList.remove('vscode-dark','vscode-light');document.body.classList.add(k);document.body.setAttribute('data-vscode-theme-kind',k);return true;};if(!a()){var o=new MutationObserver(function(){if(a())o.disconnect();});o.observe(document.documentElement,{childList:true});document.addEventListener('DOMContentLoaded',function(){a();o.disconnect();},{once:true});}})();</script>`;
	// The mirror's in-frame agent rides only a document staged on the loopback origin
	// (loadFrameDoc), under the boot's own nonce — or 'unsafe-inline', whichever admits the
	// boot admits it.
	const agent = mirrorAgent === null ? '' : `<script${nonce ? ` nonce="${nonce}"` : ''}>${mirrorAgent}</script>`;
	const boot = themeHead + webviewBoot(nonce, fileRoot, owner) + agent;
	// Inject inside <head> right before the first <script> (falling back to before </head>),
	// so <meta charset> and CSP meta tags stay inside HTML5's 1024-byte prescan window while
	// acquireVsCodeApi, the srcdoc history shield, and theme vars still precede every script.
	const headOpen = /<head\b[^>]*>/i.exec(preparedHtml);
	if (headOpen) {
		const headInnerStart = headOpen.index + headOpen[0].length;
		const headClose = /<\/head>/i.exec(preparedHtml.slice(headInnerStart));
		if (headClose) {
			const headCloseIndex = headInnerStart + headClose.index;
			const headInner = preparedHtml.slice(headInnerStart, headCloseIndex);
			const firstScript = /<script\b/i.exec(headInner);
			const cut = firstScript ? headInnerStart + firstScript.index : headCloseIndex;
			return `${preparedHtml.slice(0, cut)}${boot}${preparedHtml.slice(cut)}`;
		}
		return `${preparedHtml.slice(0, headInnerStart)}${boot}${preparedHtml.slice(headInnerStart)}`;
	}
	const at = preparedHtml.indexOf('<html');
	if (at !== -1) {
		const end = preparedHtml.indexOf('>', at);
		const cut = end === -1 ? preparedHtml.length : end + 1;
		return `${preparedHtml.slice(0, cut)}${boot}${preparedHtml.slice(cut)}`;
	}
	return boot + preparedHtml;
}

/** The package-asset roots a webview's HTML can carry from ANOTHER frontend: a backend
 *  extension runs once per instance and bakes its `asWebviewUri` / `cspSource` from the
 *  frontend that served its activation — the desktop's `ggs://localhost/` (or Windows'
 *  `http://ggs.localhost/`), or one remote session's token route
 *  (`…[/u/<link>]/w/<instance>/ggs/<token>/`, its port colon possibly percent-encoded by
 *  an older shim). */

const FOREIGN_ASSET_ROOT = /ggs:\/\/localhost\/|https?:\/\/ggs\.localhost\/|https?:\/\/[^\s"'<>/]+(?:\/u\/[^\s"'<>/]+)?\/w\/[^\s"'<>/]+\/ggs\/[^\s"'<>/]+\//g;

/** The desktop asset origins in their BARE form — no trailing slash — the shape a webview's
 *  CSP carries them in (`webview.cspSource` bakes `style-src http://ggs.localhost
 *  'unsafe-inline'` into the page's meta): the root pass consumes the slashed URL forms,
 *  a policy's source expressions are the bare ones, and a frontend that rewrote the URLs
 *  onto its own route must rewrite the policy with them — or every asset the page then
 *  loads violates it and the browser blocks the lot (the phone's own Git Graph page
 *  rendered unstyled, 2026-10-18: style-src still named the PC's origin while the page's
 *  own stylesheet loaded through the session's token route). Not followed by `/` (the
 *  URL forms), a word, a colon or a dot: a ported or longer host never matches. */
const BARE_DESKTOP_ORIGIN = /(?:ggs:\/\/localhost|https?:\/\/ggs\.localhost)(?![\w/:.])/g;

/** Point every package-asset root in a webview's HTML at THIS frontend's own: the remote
 *  page cannot load `ggs://`, and one user's page must never load through another user's
 *  token (the token is that session's credential). */

const CSP_META_TAG = /<meta\b[^>]*http-equiv=["']?Content-Security-Policy["']?[^>]*>/gi;
const VSCODE_WEBVIEW_CSP_SCHEME = /\bvscode-(?:webview|resource):(?![\w/:.])/g;

export function localizeAssetRoots(html: string): string {
	const rawOwn = hook('assetUrl')('', 'ggs');
	const own = rawOwn.endsWith('/') ? rawOwn : `${rawOwn}/`;
	// The bare-origin pass runs after the root pass, so the slashed URL forms are already
	// rewritten and only the policy's source expressions remain to carry the desktop
	// origin. `own` ends in `/`, which a CSP source may — it scopes the policy to that
	// path, exactly the tree the rewritten assets load from. Extensions that hardcode
	// `vscode-webview:` / `vscode-resource:` in their CSP meta tag also get `own` added
	// so bundled assets load cleanly inside GGS.
	return html
		.replace(FOREIGN_ASSET_ROOT, () => own)
		.replace(BARE_DESKTOP_ORIGIN, () => own)
		.replace(CSP_META_TAG, (tag) => tag.replace(VSCODE_WEBVIEW_CSP_SCHEME, (scheme) => `${scheme} ${own}`));
}

/** Load a webview frame's composed document. Assigning `srcdoc` to a frame whose subtree
 *  is not yet connected to the document (an editor pane still being assembled offscreen)
 *  silently drops the navigation — the panel then sits blank until something reloads it.
 *  The wait for connection is NOT paint-gated: a requestAnimationFrame retry never fires
 *  for a window the platform occludes (observed as the intermittent blank Git Graph and
 *  claude pages on macOS, 2026-09-28), so a MutationObserver attaches the load the
 *  moment the pane joins the document, with a generous timer as the bound. Every step
 *  lands in the extension host log — the intermittent-blank causal chain is read from
 *  there, not guessed. */

interface FrameLoadState {
	generation: number;
	pendingNavigation: boolean;
	crossOrigin: boolean;
	staleDoc: Document | null;
	watchdogTimer: ReturnType<typeof setTimeout> | null;
}

const FRAME_LOAD_STATES = new WeakMap<HTMLIFrameElement, FrameLoadState>();

function cancelFrameWatchdog(frame: HTMLIFrameElement | null | undefined): void {
	if (!frame) return;
	const state = FRAME_LOAD_STATES.get(frame);
	if (state && state.watchdogTimer !== null) {
		clearTimeout(state.watchdogTimer);
		state.watchdogTimer = null;
	}
}

/** Whether a frame currently holds a cross-origin document (a loopback-staged webview on
 *  `http://127.0.0.1:<port>`): WebKit logs a console security error on `frame.contentDocument`
 *  access even inside `try/catch`, so callers must check this before touching `contentDocument`. */
function isCrossOriginFrame(frame: HTMLIFrameElement): boolean {
	if (FRAME_LOAD_STATES.get(frame)?.crossOrigin) return true;
	const src = frame.getAttribute('src');
	if (!src) return false;
	try {
		return new URL(src, window.location.href).origin !== window.location.origin;
	} catch {
		return true;
	}
}

/** Whether a webview document embeds an iframe carrying a one-time bootstrap token (`#t=`),
 *  such as Antigravity's `agy` hub URL: replaying cached HTML on remount reuses the already
 *  consumed token and fails `/auth` with 401 before the re-resolved provider delivers a fresh one. */
function hasOneTimeBootstrapToken(html: string): boolean {
	return /<iframe\b[^>]*#t=[^&"'<\s>]+/i.test(html);
}

/** The DOM mirror's in-frame agent as one script (virtual:mirror-frame-agent — bundled by
 *  scripts/mirror-frame-agent.mjs). Loaded with the first webview that embeds an iframe on
 *  the desktop: a lazy chunk, so the first paint carries none of it; '' when it failed to
 *  load (the document is then staged without it and its remote copy cannot follow it). */
let mirrorAgentSource: Promise<string> | null = null;
/** The container policy every webview frame is born with. WebView2 refuses a document's
 *  script-driven focus until the embedder grants the permission policy
 *  (`focus-without-user-activation`): kimi-code's chat focuses its input from a
 *  setTimeout and the refusal logged exactly there (2026-12-05, the owner's report) —
 *  the caret never lands. Same-origin srcdoc documents are refused like cross-origin
 *  ones, and the explicit `*` source list is load-bearing: an about:srcdoc frame has no
 *  src origin for a bare directive's default to match. The loopback-staged frames swap
 *  this for the wider set below. */
const FRAME_FOCUS_POLICY = 'focus-without-user-activation *';
/** The container policy of a loopback-staged webview frame. Chromium (WebView2) bars a frame
 *  that is cross-origin to its parent from moving focus by script until a real click landed
 *  in it, and the mirror's replayed press into the nested agent page is exactly that; the
 *  clipboard the nested page asks for in its own `allow` is capped by this container's. */
const STAGED_FRAME_POLICY = 'focus-without-user-activation; clipboard-read; clipboard-write';
function mirrorAgent(): Promise<string> {
	mirrorAgentSource ??= import('virtual:mirror-frame-agent')
		.then((module) => module.default)
		.catch((error) => {
			mirrorAgentSource = null;
			extLog('warn', 'host', `the mirror frame agent did not load: ${String(error)}`);
			return '';
		});
	return mirrorAgentSource;
}

export function loadFrameDoc(frame: HTMLIFrameElement, html: string, theme: { kind: 'vscode-dark' | 'vscode-light'; css: string; vars: Record<string, string> } | null, owner: string, fileRoot: string): void {
	// A page that embeds an iframe is staged on the backend's loopback origin (in `assign`)
	// — and that document is cross-origin to this page, so the DOM mirror's recorder for it
	// runs inside the frame: the staged document carries the agent, the srcdoc one does not.
	const staged = hook('session').frontendClass() === 'main' && /<iframe\b/i.test(html);
	const compose = (agent: string | null): string => composeWebview(localizeAssetRoots(html), theme, fileRoot, owner, agent);
	const composed = compose(null);
	const started = performance.now();
	const wasCrossOrigin = isCrossOriginFrame(frame);
	let staleDoc: Document | null = null;
	if (!staged && !wasCrossOrigin) {
		try {
			const current = frame.contentDocument;
			if (current !== null && current.querySelector('script, style, link') !== null) {
				staleDoc = current;
			}
		} catch { /* cross-origin previous document: cannot match a same-origin settle check */ }
	}
	cancelFrameWatchdog(frame);
	const navState: FrameLoadState = {
		generation: (FRAME_LOAD_STATES.get(frame)?.generation ?? 0) + 1,
		pendingNavigation: true,
		crossOrigin: staged,
		staleDoc,
		watchdogTimer: null
	};
	FRAME_LOAD_STATES.set(frame, navState);
	let done = false;
	const finish = (path: string, text: string) => {
		if (done) return;
		done = true;
		extLog('info', 'host', `webview ${owner}: document ${path} (${Math.round(performance.now() - started)} ms, ${text.length} chars)`);
	};
	const assign = () => {
		if (FRAME_LOAD_STATES.get(frame) !== navState) return;
		// A nested agent page checks the OUTER document's origin against its own
		// frame-ancestors policy (Antigravity admits loopback and vscode-webview:,
		// not about:srcdoc). Serve these composed documents from the backend's
		// unguessable loopback route on the desktop — carrying the mirror's in-frame
		// agent, since only code inside that document can read it; a remote browser cannot
		// reach the PC's loopback and keeps the ordinary srcdoc path.
		if (staged) {
			void mirrorAgent()
				.then((agent) => (FRAME_LOAD_STATES.get(frame) !== navState ? null : compose(agent === '' ? null : agent)))
				.then((text) => (text === null ? null : extWebviewDocument(owner, text).then((url) => [text, url] as const)))
				.then((answer) => {
					if (answer === null || FRAME_LOAD_STATES.get(frame) !== navState) return;
					const [text, url] = answer;
					finish('assigned from the loopback document origin', text);
					frame.setAttribute('allow', STAGED_FRAME_POLICY);
					frame.removeAttribute('srcdoc');
					navState.pendingNavigation = false;
					frame.src = url;
					frame.addEventListener('load', () => {
						extLog('info', 'host', `webview ${owner}: load event fired (${Math.round(performance.now() - started)} ms)`);
					}, { once: true });
				}, (error) => {
					if (FRAME_LOAD_STATES.get(frame) !== navState) return;
					extLog('warn', 'host', `webview ${owner}: loopback document failed (${String(error)}) — falling back to srcdoc`);
					finish('assigned as srcdoc after the loopback failure', composed);
					navState.pendingNavigation = false;
					navState.crossOrigin = false;
					frame.removeAttribute('src');
					frame.srcdoc = composed;
					armLoadWatchdog(frame, composed, owner, started, navState);
				});
			return;
		}
		finish(frame.isConnected ? 'assigned' : 'ASSIGNED INTO A DETACHED FRAME (the navigation will drop)', composed);
		navState.pendingNavigation = false;
		frame.removeAttribute('src');
		frame.srcdoc = composed;
		armLoadWatchdog(frame, composed, owner, started, navState);
	};
	if (frame.isConnected) { assign(); return; }
	extLog('info', 'host', `webview ${owner}: mount frame not connected yet — waiting for the pane to attach`);
	const observer = new MutationObserver(() => {
		if (!frame.isConnected) return;
		observer.disconnect();
		clearTimeout(bound);
		assign();
	});
	observer.observe(document.documentElement, { childList: true, subtree: true });
	const bound = setTimeout(() => {
		observer.disconnect();
		extLog('warn', 'host', `webview ${owner}: the pane never attached within 30 s — assigning anyway`);
		assign();
	}, 30_000);
}

/** A srcdoc navigation occasionally wedges in WebView2: the document reaches
 *  `interactive` (its head styles load) and the loader never finishes — observed
 *  stalling forever on a multi-megabyte module script that the same load normally pulls
 *  in ~35 ms. The page then sits blank until something restarts the navigation, so the
 *  watchdog does exactly that — but never a load that is still MOVING: a cold first
 *  parse of a multi-megabyte bundle (claude-code's chat) runs past the check interval
 *  while making progress, and restarting it each tick meant it could never finish —
 *  the intermittent blank chat page. A snapshot that changed since the arm (readyState,
 *  element and script counts) re-arms instead of restarting; only an unchanged,
 *  unfinished document — the wedge, or the dropped navigation's empty about:blank —
 *  restarts, up to three tries. Every decision is logged. */

function armLoadWatchdog(frame: HTMLIFrameElement, composed: string, owner: string, startedAt: number, navState: FrameLoadState, attempt = 1): void {
	if (FRAME_LOAD_STATES.get(frame) !== navState) return;
	if (attempt > 3) {
		extLog('warn', 'host', `webview ${owner}: the navigation never settled after 3 watchdog restarts (${Math.round(performance.now() - startedAt)} ms) — the page may sit blank`);
		return;
	}
	let loaded = false;
	frame.addEventListener('load', () => {
		loaded = true;
		if (FRAME_LOAD_STATES.get(frame) === navState) cancelFrameWatchdog(frame);
		extLog('info', 'host', `webview ${owner}: load event fired (${Math.round(performance.now() - startedAt)} ms)`);
	}, { once: true });
	const snapshot = (): string | null => {
		if (isCrossOriginFrame(frame)) return null;
		try {
			const doc = frame.contentDocument;
			if (doc === null) return null;
			return `${doc.readyState}:${doc.documentElement?.childElementCount ?? 0}:${doc.querySelectorAll('script, style, link').length}`;
		} catch { return null; } // cross-origin document: nothing to inspect
	};
	const baseline = snapshot();
	navState.watchdogTimer = setTimeout(() => {
		navState.watchdogTimer = null;
		if (loaded || FRAME_LOAD_STATES.get(frame) !== navState || isCrossOriginFrame(frame)) return;
		const now = snapshot();
		if (now === null || now !== baseline) {
			// Gone, or a slow load that moved since the arm: keep waiting on the same
			// attempt (the cap below only counts real restarts).
			if (now !== null) {
				extLog('info', 'host', `webview ${owner}: load still moving (${baseline} -> ${now}) — waiting on`);
				armLoadWatchdog(frame, composed, owner, startedAt, navState, attempt);
			}
			return;
		}
		// A completed load of OUR document is done. The document of a dropped navigation
		// — a srcdoc assigned into a detached frame — stays the initial empty about:blank
		// (readyState 'complete', nothing in it), and must re-navigate, not pass as
		// healthy. The composed document always carries the boot script (and its theme
		// style), which an empty about:blank never has.
		let settled = false;
		try {
			const doc = frame.contentDocument;
			settled = doc !== null && doc.readyState === 'complete' && doc.querySelector('script, style, link') !== null;
		} catch {
			extLog('warn', 'host', `webview ${owner}: the loaded document is cross-origin to the host — the watchdog cannot inspect it`);
			return;
		}
		if (settled) {
			extLog('info', 'host', `webview ${owner}: document settled without a load event (${Math.round(performance.now() - startedAt)} ms)`);
			return;
		}
		extLog('warn', 'host', `webview ${owner}: navigation wedged (snapshot ${baseline} unchanged, attempt ${attempt}) — restarting it`);
		frame.srcdoc = '';
		// The re-assign crosses on a timer, not requestAnimationFrame: the retry must
		// not inherit a suspended paint callback from a hidden or occluded pane.
		navState.watchdogTimer = setTimeout(() => {
			navState.watchdogTimer = null;
			if (FRAME_LOAD_STATES.get(frame) !== navState) return;
			frame.srcdoc = composed;
			armLoadWatchdog(frame, composed, owner, startedAt, navState, attempt + 1);
		}, 0);
	}, 4000 * attempt);
}

/** The frame's document is one of OURS and finished: `complete`, and carrying the composed
 *  boot script an empty about:blank never has. Some navigations settle without ever firing
 *  `load` — the watchdog's settle probe exists for that quirk — and the message queue's
 *  delivery gate asks the same question, or such a page would hold its messages forever. */

function frameDocumentSettled(frame: HTMLIFrameElement): boolean {
	const nav = FRAME_LOAD_STATES.get(frame);
	if (nav?.pendingNavigation || isCrossOriginFrame(frame)) return false;
	try {
		const doc = frame.contentDocument;
		if (doc === null || doc === nav?.staleDoc) return false;
		return doc.readyState === 'complete' && doc.querySelector('script, style, link') !== null;
	} catch {
		return false; // cross-origin to the host: nothing to inspect
	}
}

/** The webviews concern of ExtensionHost — assigned onto the prototype by host/index.ts. */
export const webviewsMethods: ThisType<ExtensionHost> = {
	webviewKey(extId: string, panelId: number): string {
		return `${extId}#${panelId}`;
	},

	deliverPendingWebviewMessages(view: WebviewDelivery, owner: string): void {
		if (view.pending.length === 0 || !view.frame) return;
		const queued = view.pending.splice(0);
		extLog('info', 'host', `webview ${owner}: delivering ${queued.length} message(s) held from before the load`);
		for (const message of queued) view.frame.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'message', message }, '*');
	},

	gateWebviewMessage(view: WebviewDelivery, message: unknown, owner: string): void {
		// The load grace queues first: a document that just loaded may still be replaced by
		// the pair's real setHtml, and a push delivered now would burn with it.
		if (view.loadGrace !== null) {
			view.pending.push(message);
			extLog('info', 'host', `webview ${owner}: postMessage held — the load grace is open (${view.pending.length} queued)`);
			return;
		}
		if (view.firstPaintTimer !== null && this.flushFirstPaint(view, owner)) {
			// The flush (re)assigned the document: this message must wait for the fresh
			// load's gate, not post into the navigation now in flight.
			view.pending.push(message);
			extLog('info', 'host', `webview ${owner}: postMessage held — the coalesced document just painted (${view.pending.length} queued)`);
			return;
		}
		if (!view.frame) {
			// The queue exists for the mount race (a surface assembling while the first pushes
			// land — bursts of a few messages). A stream another frontend's own page drives
			// (a per-frontend webview: the phone's Git Graph asking, the backend answering)
			// would otherwise grow it without bound on every frontend whose surface never
			// opens, so past the race's shape the OLDEST go; a page that mounts later asks
			// its own state.
			if (view.pending.length >= 8) {
				view.pending.splice(0, view.pending.length - 7);
				extLogOnce(`pending-capped:${owner}`, 'info', 'host', `webview ${owner}: postMessage queue capped while no page is mounted — the oldest were dropped`);
			}
			view.pending.push(message);
			extLog('info', 'host', `webview ${owner}: postMessage held — the page has not mounted yet (${view.pending.length} queued)`);
			return;
		}
		if (!view.loaded) {
			if (!frameDocumentSettled(view.frame)) {
				view.pending.push(message);
				extLog('info', 'host', `webview ${owner}: postMessage held — the document is still loading (${view.pending.length} queued)`);
				return;
			}
			view.loaded = true; // settled without a load event: this push is the drain
			this.deliverPendingWebviewMessages(view, owner);
		}
		view.frame.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'message', message }, '*');
	},

	mountWebview(extId: string, panelId: number, container: HTMLElement): () => void {
		if (this.sharesWebviews(extId)) {
			// A remote page shows the desktop window's live panel (§22.6). Closing the copy
			// crosses: module 19's sync sees the tab go and closes the PC's real panel (its
			// close reaches the extension, and the backend's dispose mirror clears every
			// remaining copy). Until that mirror lands here the record stays, so the
			// extension's next reveal of the panel opens the copy again.
			const key = this.webviewKey(extId, panelId);
			this.webviewCopies.add(key);
			const dispose = this.mountWebviewCopy(container, hook('webviewStreams')!.panelStream(extId, panelId), extId);
			return () => {
				this.webviewCopies.delete(key);
				dispose();
			};
		}
		const view = this.webviews.get(this.webviewKey(extId, panelId));
		if (!view) extLog('warn', 'host', `webview ${extId}#${panelId}: mounted with no panel record — the tab will sit empty until the extension creates it`);
		const frame = document.createElement('iframe');
		frame.className = 'ext-page-frame';
		frame.title = view?.title ?? 'webview';
		// allow-same-origin: the webview keeps its own storage — a sandbox without it
		// throws SecurityError on the localStorage access every real webview app makes
		// (claude-code's React shell died on exactly that).
		frame.setAttribute('sandbox', 'allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox');
		// The focus grant every page focuses by script under (FRAME_FOCUS_POLICY).
		frame.setAttribute('allow', FRAME_FOCUS_POLICY);
		// Insert first, load through loadFrameDoc: a detached frame (or one inside a pane
		// still being assembled offscreen) drops a srcdoc navigation silently.
		container.appendChild(frame);
		if (view) {
			view.frame = frame;
			this.noteOwnWebviewHosted(extId, hook('webviewStreams')!.panelStream(extId, panelId), true);
			extLog('info', 'host', `webview ${extId}#${panelId}: mounted (${frame.isConnected ? 'connected' : 'detached'})`);
			// The messages that arrived while the tab was still mounting (the initial state
			// among them) deliver once the page's own listeners exist — the load event —
			// never before, or the not-yet-navigated document swallows them.
			frame.addEventListener('load', () => this.armLoadGrace(view, `${extId}#${panelId}`));
			// The mount paints only a document the extension actually delivered: an empty
			// record html (setHtml still in flight) must not boot the bare bootstrap page —
			// its load would open the gate for a document the first setHtml is about to
			// replace, and the empty boot's grace expiring ahead of the coalescing window
			// left the real document unpainted (the intermittent blank page). The section
			// mounts hold to the same rule.
			if (view.html !== '') {
				view.painted = view.html;
				loadFrameDoc(frame, view.html, this.webviewTheme, `${extId}#${panelId}`, this.webviewAssetBase(extId));
			} else {
				extLog('info', 'host', `webview ${extId}#${panelId}: mount defers the first paint — the record has no html yet`);
			}
		}
		return () => {
			this.noteOwnWebviewHosted(extId, hook('webviewStreams')!.panelStream(extId, panelId), false);
			this.webviewClosed(extId, panelId);
		};
	},

	mountWebviewView(viewId: string, extId: string, container: HTMLElement): () => void {
		// A remote page shows the desktop window's live page of the view (§22.6).
		if (this.sharesWebviews(extId)) return this.mountWebviewCopy(container, hook('webviewStreams')!.viewStream(viewId), extId);
		const record = this.ensureWebviewViewRecord(extId, viewId);
		const frame = document.createElement('iframe');
		frame.className = 'ext-page-frame';
		frame.title = `${extId}: ${viewId}`;
		// allow-same-origin: same storage posture as the webview panels.
		frame.setAttribute('sandbox', 'allow-scripts allow-same-origin allow-forms allow-popups allow-popups-to-escape-sandbox');
		// The focus grant every page focuses by script under (FRAME_FOCUS_POLICY).
		frame.setAttribute('allow', FRAME_FOCUS_POLICY);
		// Insert first, load through loadFrameDoc — the same detached-subtree drop.
		container.appendChild(frame);
		record.frame = frame;
		this.noteOwnWebviewHosted(extId, hook('webviewStreams')!.viewStream(viewId), true);
		// The runtime title / description the extension set before the section existed
		// (or on its previous mount) render now.
		this.applyWebviewViewChrome(viewId);
		// The same delivery gate as a panel's: the section's mount races the provider's
		// first pushes exactly the way a tab's mount does.
		frame.addEventListener('load', () => this.armLoadGrace(record, `view:${record.extId}/${viewId}`));
		if (record.html !== '') {
			record.painted = record.html;
			loadFrameDoc(frame, record.html, this.webviewTheme, `view:${record.extId}/${viewId}`, this.webviewAssetBase(record.extId));
		}
		return () => {
			if (this.webviewViews.get(viewId)?.frame === frame) {
				// The section went away (the sidebar rebuilds on any install or uninstall), the
				// frame with it. The record keeps its html for the next mount — the pane fills
				// at once — while every volatile gate (the loaded flag, the grace timers)
				// belonged to the dead frame and resets. The remount must also resolve its
				// provider again: a view marked resolved forever sits blank through every
				// later rebuild, its record answering no document to a frame that no longer
				// exists.
				if (record.loadGrace !== null) clearTimeout(record.loadGrace);
				if (record.firstPaintTimer !== null) clearTimeout(record.firstPaintTimer);
				this.webviewViews.set(viewId, { extId: record.extId, html: hasOneTimeBootstrapToken(record.html) ? '' : record.html, title: record.title, description: record.description, frame: null, pending: [], loaded: false, painted: null, loadGrace: null, firstPaintTimer: null });
				this.resolvedWebviewViews.delete(viewId);
			}
			this.noteOwnWebviewHosted(extId, hook('webviewStreams')!.viewStream(viewId), false);
			frame.remove();
		};
	},

	webviewClosed(extId: string, panelId: number): void {
		const view = this.webviews.get(this.webviewKey(extId, panelId));
		if (!view) return;
		this.webviews.delete(this.webviewKey(extId, panelId));
		this.webviewSessions.delete(this.webviewKey(extId, panelId));
		if (view.loadGrace !== null) clearTimeout(view.loadGrace);
		if (view.firstPaintTimer !== null) clearTimeout(view.firstPaintTimer);
		cancelFrameWatchdog(view.frame);
		view.frame = null;
		extLog('info', 'host', `webview ${extId}#${panelId}: closed`);
		// A panel left behind by an extension-host restart has no object in the live
		// process: its dispose would name nobody's panel (or, with a reused id, the new one's).
		if ((view.generation ?? 0) < (this.webviewGenerations.get(view.extId) ?? 0)) return;
		this.frames.get(view.extId)?.send?.({ type: '__studioExtEvent', event: 'webviewDisposed', panelId });
	},

	resetViewsAfterBackendRestart(extId: string): void {
		const frame = this.frames.get(extId);
		for (const [viewId, record] of [...this.webviewViews]) {
			if (record.extId !== extId) continue;
			this.resolvedWebviewViews.delete(viewId);
			if (!record.frame || !frame) continue;
			this.resolvedWebviewViews.add(viewId);
			void this.callFrame(frame, 'webviewView.resolve', [viewId]).then(
				(resolved) => { if (resolved === false) this.resolvedWebviewViews.delete(viewId); },
				() => this.resolvedWebviewViews.delete(viewId)
			);
		}
	},

	ensureWebviewViewRecord(extId: string, viewId: string): WebviewViewRecord {
		// A view's state can precede its mount (a journal replay on a re-attached
		// frontend, the backend racing the sidebar's first show): the record is created
		// on demand so the html — and the title / description — wait for the section
		// instead of being dropped.
		let record = this.webviewViews.get(viewId);
		if (!record) {
			record = { extId, html: '', frame: null, pending: [], loaded: false, painted: null, loadGrace: null, firstPaintTimer: null };
			this.webviewViews.set(viewId, record);
		}
		return record;
	},

	/** Render a webview view's runtime title / description (`webviewView.setTitle` /
	 *  `setDescription`) on the section header — the surface the view's name lives in.
	 *  The workbench builds the header with the manifest's name; a runtime title
	 *  overrides it live and '' / undefined reverts to the manifest's, remembered on the
	 *  label the first time the override lands. A description renders dimmed beside the
	 *  title, the tree views' header shape, in an element the header carries only once a
	 *  description arrives. Values set before the mount wait in the record; the mount
	 *  calls this to apply them. A mounted frame with no section above it is the view
	 *  sitting in its editor tab ("Open in New Tab", workbench/layout.ts): there the tab
	 *  label carries the title. */
	applyWebviewViewChrome(viewId: string): void {
		const record = this.webviewViews.get(viewId);
		if (!record) return;
		const header = record.frame?.closest('.ext-view-section')?.querySelector('.sidebar-title');
		if (!header) {
			if (record.frame) this.onRenameWebviewViewTab?.(viewId, this.webviewViewTitle(viewId) ?? viewId);
			return;
		}
		const label = header.querySelector<HTMLElement>('.label');
		if (label) {
			if (record.title !== undefined) {
				label.dataset.manifestName ??= label.textContent ?? '';
				label.textContent = record.title;
			} else if (label.dataset.manifestName !== undefined) {
				label.textContent = label.dataset.manifestName;
				delete label.dataset.manifestName;
			}
		}
		let descriptionEl = header.querySelector<HTMLElement>('.ext-tree-title-description');
		if (descriptionEl === null) {
			descriptionEl = el('span', 'ext-tree-title-description');
			(label ?? header).insertAdjacentElement('afterend', descriptionEl);
		}
		descriptionEl.textContent = record.description ?? '';
	},

	setWebviewViewHtml(extId: string, viewId: string, html: string): void {
		const record = this.ensureWebviewViewRecord(extId, viewId);
		record.html = html;
		if (!record.frame) return; // the section mounts later and loads record.html then
		const owner = `view:${record.extId}/${viewId}`;
		const grace = record.loadGrace;
		if (grace !== null) clearTimeout(grace);
		record.loadGrace = null;
		const inGrace = grace !== null;
		if (record.loaded || inGrace) {
			// A settled document (or one inside its load grace) reloads now.
			record.loaded = false;
			record.painted = html;
			loadFrameDoc(record.frame, html, this.webviewTheme, owner, this.webviewAssetBase(record.extId));
			return;
		}
		// First paint pending: the same pair-coalescing a panel gets — one boot of the
		// latest document, the initial state queued behind its load.
		if (record.firstPaintTimer !== null) clearTimeout(record.firstPaintTimer);
		record.firstPaintTimer = window.setTimeout(() => this.flushFirstPaint(record, owner), record.painted === null ? 30 : 200);
	},

	armLoadGrace(view: WebviewDelivery, owner: string): void {
		if (view.frame && FRAME_LOAD_STATES.get(view.frame)?.pendingNavigation) return;
		if (view.loadGrace !== null) clearTimeout(view.loadGrace);
		view.loadGrace = window.setTimeout(() => {
			view.loadGrace = null;
			if (view.firstPaintTimer !== null) return;
			if (view.frame && FRAME_LOAD_STATES.get(view.frame)?.pendingNavigation) return;
			view.loaded = true;
			this.deliverPendingWebviewMessages(view, owner);
		}, 150);
	},

	noteWebviewReady(view: WebviewDelivery, owner: string): void {
		if (view.firstPaintTimer !== null) return;
		if (view.frame && FRAME_LOAD_STATES.get(view.frame)?.pendingNavigation) return;
		if (view.loadGrace !== null) {
			clearTimeout(view.loadGrace);
			view.loadGrace = null;
		}
		if (!view.loaded) {
			view.loaded = true;
			this.deliverPendingWebviewMessages(view, owner);
		}
	},

	flushFirstPaint(record: WebviewDelivery, owner: string): boolean {
		if (record.firstPaintTimer === null) return false;
		record.firstPaintTimer = null;
		if (!record.frame) return false;
		if (record.loaded && record.painted === record.html) return false;
		record.loaded = false;
		record.painted = record.html;
		extLog('info', 'host', `webview ${owner}: the coalescing window paints the latest document (${record.html.length} chars)`);
		loadFrameDoc(record.frame, record.html, this.webviewTheme, owner, this.webviewAssetBase(record.extId));
		return true;
	},

	showWebviewContextMenu(frame: HTMLIFrameElement, webviewId: string, report: WebviewContextMenuReport): void {
		const context = report.context !== null && typeof report.context === 'object' ? (report.context as Record<string, unknown>) : {};
		const text = typeof report.selection === 'string' ? report.selection : '';
		const editable = report.editable === true;
		const edit = (message: { action: 'delete' } | { action: 'insertText'; text: string }) => frame.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'edit', ...message }, '*');
		// The clipboard goes through the plugin: the click that runs the item happened in the
		// workbench, and a browser grants the frame's own execCommand('copy'/'paste') no
		// clipboard access from it.
		const defaults: MenuEntry[] = context.preventDefaultContextMenuItems === true ? [] : [
			{ label: 'Cut', keybinding: 'Ctrl+X', disabled: !editable || text === '', run: () => void writeText(text).then(() => edit({ action: 'delete' }), () => undefined) },
			{ label: 'Copy', keybinding: 'Ctrl+C', disabled: text === '', run: () => void writeText(text).catch(() => undefined) },
			{ label: 'Paste', keybinding: 'Ctrl+V', disabled: !editable, run: () => void readText().then((clip) => { if (clip) edit({ action: 'insertText', text: clip }); }, () => undefined) }
		];
		// VS Code's context keys (`webviewId`, plus every data-vscode-context key) and its
		// command argument (the context with `webview`).
		const contributed = menuItems('webview/context', [{ ...context, webview: webviewId }], { ...context, webviewId });
		const entries: MenuEntry[] = defaults.length > 0 && contributed.length > 0 ? [...defaults, 'separator', ...contributed] : [...defaults, ...contributed];
		if (entries.length === 0) return;
		const rect = frame.getBoundingClientRect();
		showContextMenu(rect.left + (Number(report.x) || 0), rect.top + (Number(report.y) || 0), entries);
	},

	webviewViewFor(source: MessageEventSource | null): { viewId: string; extId: string } | null {
		for (const [viewId, record] of this.webviewViews) {
			if (record.frame?.contentWindow === source) return { viewId, extId: record.extId };
		}
		return null;
	},

	releaseWebview(extId: string, panelId: number): void {
		const key = this.webviewKey(extId, panelId);
		const view = this.webviews.get(key);
		if (!view) return;
		this.webviews.delete(key);
		this.webviewSessions.delete(key);
		if (view.loadGrace !== null) clearTimeout(view.loadGrace);
		if (view.firstPaintTimer !== null) clearTimeout(view.firstPaintTimer);
		cancelFrameWatchdog(view.frame);
		view.frame = null;
		this.onCloseWebviewTab?.(this.webviewTabId(extId, panelId));
		extLog('info', 'host', `webview ${extId}#${panelId}: the desktop window's panel closed — its copy goes`);
	},

	closeWebview(extId: string, panelId: number): void {
		const view = this.webviews.get(this.webviewKey(extId, panelId));
		if (!view) return;
		cancelFrameWatchdog(view.frame);
		// A copy's panel is the desktop window's to dispose: here only the copy goes.
		if (this.sharesWebviews(extId)) {
			this.releaseWebview(extId, panelId);
			return;
		}
		if (this.onCloseWebviewTab) {
			this.onCloseWebviewTab(this.webviewTabId(extId, panelId));
			if (!this.webviews.has(this.webviewKey(extId, panelId))) return; // the tab's disposer already ran
		}
		this.webviewClosed(extId, panelId);
	},

	closeSessionTabs(sessionId: string): number {
		if (!sessionId) return 0;
		const hosting = [...this.webviewSessions].filter(([, hosted]) => hosted === sessionId).map(([key]) => this.webviews.get(key)).filter((view) => view !== undefined);
		for (const view of hosting) this.closeWebview(view.extId, view.panelId);
		return hosting.length;
	},

	webviewAssetBase(extId: string): string {
		const ext = this.installedExts.find((candidate) => candidate.id === extId);
		return ext ? extAssetBase(ext) : `ggs://localhost/${extId}/`;
	},

	async refreshWebviewTheme(): Promise<void> {
		const theme = await this.pageTheme();
		this.webviewTheme = { kind: theme.kind, css: theme.css, vars: theme.vars };
		for (const page of this.pageFrames.values()) {
			page.frame.contentWindow?.postMessage({ __ggsHost: true, type: 'event', event: { kind: 'theme', vars: theme.vars } }, '*');
		}
		for (const view of this.webviews.values()) {
			view.frame?.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'theme', css: theme.css, kind: theme.kind, vars: theme.vars }, '*');
		}
		for (const view of this.webviewViews.values()) {
			view.frame?.contentWindow?.postMessage({ __ggsWebviewHost: true, type: 'theme', css: theme.css, kind: theme.kind, vars: theme.vars }, '*');
		}
	},

	noteWebviewSessionTraffic(extId: string, panelId: number | null, message: unknown): void {
		const envelope = message as { request?: { type?: unknown; sessionId?: unknown; isFarewell?: unknown; panelNoLongerHosts?: unknown }; type?: unknown } | null;
		const request = envelope?.request;
		const type = typeof request?.type === 'string' ? request.type : typeof envelope?.type === 'string' ? envelope.type : '';
		if (type === 'open_in_editor' || type === 'new_conversation_tab') {
			if (typeof request?.sessionId === 'string' && request.sessionId) this.pendingWebviewOpens.set(extId, { sessionId: request.sessionId, at: Date.now() });
			else this.pendingWebviewOpens.delete(extId);
			return;
		}
		if (type === 'update_session_state' && panelId !== null && typeof request?.sessionId === 'string' && request.sessionId) {
			const key = this.webviewKey(extId, panelId);
			if (request.isFarewell === true || request.panelNoLongerHosts === true) {
				if (this.webviewSessions.get(key) === request.sessionId) this.webviewSessions.delete(key);
			} else {
				this.webviewSessions.set(key, request.sessionId);
			}
		}
	},

	webviewTabId(extId: string, panelId: number): string {
		return `webview:${extId}:${panelId}`;
	},

	/** The tab id of a webview view opened in the editor ("Open in New Tab",
	 *  workbench/layout.ts): the view has ONE page, so at most one such tab — its id names
	 *  the view, and never collides with a panel's (`webview:<extId>:<panelId>`). */
	webviewViewTabId(extId: string, viewId: string): string {
		return `webview-view:${extId}:${viewId}`;
	},

	/** A webview view's display title: the runtime title the extension set
	 *  (`webviewView.title`), else the manifest's name — what the editor tab carrying the
	 *  view is labelled by. */
	webviewViewTitle(viewId: string): string | undefined {
		const declared = extensionViewContributions().find((contribution) => contribution.views.some((view) => view.viewId === viewId))?.views.find((view) => view.viewId === viewId);
		return this.webviewViews.get(viewId)?.title ?? declared?.name;
	},

	sharesWebviews(extId: string): boolean {
		return hook('session').frontendClass() === 'remote' && !this.perFrontendWebviews(extId) && this.backendHosted(extId);
	},

	perFrontendWebviews(extId: string): boolean {
		return this.installedExts.find((candidate) => candidate.id === extId)?.perFrontendWebviews === true;
	},

	noteOwnWebviewHosted(extId: string, stream: string, hosted: boolean): void {
		// Only a remote frontend's own page of a per-frontend webview registers: the desktop
		// hosts the served page itself, and a copy's watchers follow the desktop's live page
		// (the backend addresses its traffic to these registrations alone, ext_routing).
		if (hook('session').frontendClass() !== 'remote' || !this.backendHosted(extId)) return;
		void extWebviewHosted(extId, stream, hosted)
			.then((banked) => {
				// The registration is a full wire round trip that can only start after the
				// create mirror opened this page: the backend's own setHtml may have been
				// banked in the gap — addressed to a hosting table this registration had not
				// reached, mirrored nowhere — and the pane above mounted with an empty
				// record. The answer carries that stranded html (2026-10-18: the phone's Git
				// Graph occasionally opened blank); a record a mirror already filled keeps
				// what it has.
				if (hosted && typeof banked === 'string' && banked !== '') this.applyBankedPanelHtml(stream, banked);
			})
			.catch(() => undefined);
	},

	/** Paint a panel record with the html its registration answer carried — only a record
	 *  still waiting for its first document (a mirror raced ahead and delivered one, or a
	 *  newer html, keeps its own). The frame paints at once when its pane is mounted. */
	applyBankedPanelHtml(stream: string, html: string): void {
		const parsed = hook('webviewStreams')?.parseStream(stream) ?? null;
		if (!parsed || !('panelId' in parsed)) return;
		const view = this.webviews.get(this.webviewKey(parsed.extId, parsed.panelId));
		if (!view || view.html !== '') return;
		view.html = html;
		if (view.frame) {
			view.painted = html;
			// Same as every other repaint: the reload drops the old document's listeners, so
			// pushes queue until the new load settles instead of draining into the dying one.
			view.loaded = false;
			loadFrameDoc(view.frame, html, this.webviewTheme, `${parsed.extId}#${parsed.panelId}`, this.webviewAssetBase(parsed.extId));
			extLog('info', 'host', `webview ${parsed.extId}#${parsed.panelId}: the registration answer painted the deferred first document`);
		}
	},

	mountWebviewCopy(container: HTMLElement, stream: string, extId?: string): () => void {
		const bridge = hook('webviewStreams');
		if (!bridge) return () => undefined;
		return bridge.mountCopy(container, stream, extId);
	},

	webviewFrameFor(stream: string): HTMLIFrameElement | null {
		const parsed = hook('webviewStreams')?.parseStream(stream) ?? null;
		if (!parsed) return null;
		if ('view' in parsed) return this.webviewViews.get(parsed.view)?.frame ?? null;
		return this.webviews.get(this.webviewKey(parsed.extId, parsed.panelId))?.frame ?? null;
	},

	ensureWebviewShown(stream: string): void {
		const parsed = hook('webviewStreams')?.parseStream(stream) ?? null;
		if (parsed && 'view' in parsed && !this.resolvedWebviewViews.has(parsed.view)) this.noteViewVisible(parsed.view, true);
	},
};
