// The frame-side halves of the webview surfaces: WebviewPanel (an editor tab)
// and WebviewView (a sidebar section). The host owns the tab/section and its
// iframe; these proxy html, title and messages.

import type { HostBridge, HostContext } from './bridge';
import { Disposable, EventEmitter } from './types/events';
import { ViewColumn } from './types/enums';
import { Uri } from './types/uri';

/** Strip the trailing `{extId}-{version}/` segment from `webviewResourceBase` so workspace
 *  files share the exact same origin/prefix (`ggs://localhost/`, `http://ggs.localhost/`,
 *  or a remote session's `/w/<instance>/ggs/<token>/` route). */
function webviewOriginRoot(resourceBase: string): string {
	return resourceBase.replace(/[^/]+\/?$/, '');
}

/** Encode each path segment while keeping `/` separators intact and avoiding trailing or
 *  duplicate slashes (so `${asWebviewUri(dir)}/file` never produces `//`). */
function encodePathSegments(normPath: string): string {
	return normPath
		.replace(/^\/+/, '')
		.replace(/\/+$/, '')
		.split('/')
		.filter((segment) => segment.length > 0)
		.map((segment) => encodeURIComponent(segment))
		.join('/');
}

/** The `asWebviewUri` both webview kinds serve: a package-local path onto the host's
 *  resource base, in package-relative form, and a workspace/storage path outside the
 *  extension directory onto the host's confined `__workspace__/` route on the same origin.
 *  The extension path crosses with the host platform's separators (backslashes on Windows)
 *  while the incoming path is forward-slash normalized — normalize both or the root-prefix
 *  test fails and the whole absolute path is appended to the resource base, a URL nothing serves. */
function webviewUriFor(ctx: HostContext, local: Uri | string): Uri {
	const query = typeof local === 'string' ? '' : (local.query ?? '');
	const fragment = typeof local === 'string' ? '' : (local.fragment ?? '');
	const withSuffix = (base: Uri): Uri => (query || fragment ? base.with({ query, fragment }) : base);
	const path = typeof local === 'string' ? local : local.fsPath;
	const root = ctx.extensionPath.replace(/[\\/]+$/, '').replace(/\\/g, '/');
	const trimmed = path.replace(/[\\/]+$/, '').replace(/\\/g, '/');
	const foldWin = (p: string) => (/^[A-Za-z]:/.test(p) ? p[0]!.toLowerCase() + p.slice(1) : p);
	const rootCmp = foldWin(root);
	if (foldWin(trimmed) === rootCmp) return withSuffix(Uri.parse(ctx.webviewResourceBase.replace(/\/+$/, '')));
	const slashed = path.replace(/\\/g, '/');
	if (foldWin(slashed).startsWith(rootCmp + '/')) {
		return withSuffix(Uri.parse(ctx.webviewResourceBase + encodePathSegments(slashed.slice(root.length + 1))));
	}
	// An absolute filesystem path outside the extension directory (e.g. a workspace PDF,
	// DOCX, XLSX, PPTX, font, or Markdown image): serve via the confined `__workspace__/`
	// route on the same `ggs://` origin.
	if (slashed.startsWith('/') || /^[A-Za-z]:\//.test(slashed)) {
		return withSuffix(Uri.parse(webviewOriginRoot(ctx.webviewResourceBase) + '__workspace__/' + encodePathSegments(slashed)));
	}
	const rel = slashed.replace(/^\.\//, '');
	return withSuffix(Uri.parse(ctx.webviewResourceBase + encodePathSegments(rel)));
}

/** `${cspSource}` composes the page's own CSP directives, so the origin root (covering both
 *  extension assets and `__workspace__/` files) plus `data:` and `blob:` ride along: pages
 *  inlining icon fonts as `data:` URLs (claude-code's codicons) or spawning PDF/HEIC worker
 *  blobs (vscode-office) die under their own CSP without them. (Both webview kinds carry it.) */
function webviewCspSource(ctx: HostContext): string {
	const originRoot = webviewOriginRoot(ctx.webviewResourceBase).replace(/\/+$/, '');
	const base = originRoot || ctx.webviewResourceBase;
	return base + ' data: blob:';
}

/** A live webview panel the extension created; the host owns the tab and the iframe, the
 *  frame-side half only proxies. Disposal arrives as a `webviewDisposed` host event. */
export class WebviewPanel {
	private titleValue: string;
	private htmlValue = '';
	private readonly disposed = new EventEmitter<void>();
	private readonly messages = new EventEmitter<unknown>();
	private readonly viewState = new EventEmitter<{ webviewPanel: unknown }>();
	gone = false;
	/** Built in the constructor body: it closes over the constructor's parameters, which
	 *  field initializers cannot (parameter properties initialize after them). */
	readonly webview: {
		options: Record<string, unknown>;
		html: string;
		postMessage(message: unknown): Promise<boolean>;
		onDidReceiveMessage(listener: (e: unknown) => unknown): Disposable;
		asWebviewUri(local: Uri | string): Uri;
		cspSource: string;
	};

	constructor(private readonly bridge: HostBridge, private readonly ctx: HostContext, readonly viewType: string, title: string, readonly options: Record<string, unknown>, readonly panelId: number) {
		this.titleValue = title;
		const self = this;
		this.webview = {
			options,
			get html(): string {
				return self.htmlValue;
			},
			set html(value: string) {
				self.htmlValue = value;
				void self.bridge.request('webview.setHtml', [self.panelId, value]);
			},
			// Return false immediately if the panel is already disposed locally; otherwise send
			// through the bridge (one-way on native Node hosts, full RPC on frames/tests).
			postMessage: (message: unknown) => (self.gone ? Promise.resolve(false) : bridge.request('webview.postMessage', [panelId, message]).then((verdict) => verdict !== false)) as Promise<boolean>,
			onDidReceiveMessage: this.messages.event,
			asWebviewUri: (local: Uri | string): Uri => webviewUriFor(this.ctx, local),
			cspSource: webviewCspSource(this.ctx)
		};
	}

	get title(): string {
		return this.titleValue;
	}

	set title(value: string) {
		this.titleValue = value;
		void this.bridge.request('webview.setTitle', [this.panelId, value]);
	}

	private activeValue = true;

	get visible(): boolean {
		return !this.gone;
	}

	get active(): boolean {
		return !this.gone && this.activeValue;
	}

	/** The panel's tab became (in)active — VS Code's `onDidChangeViewState`. */
	setActive(active: boolean): void {
		if (this.gone || this.activeValue === active) return;
		this.activeValue = active;
		this.viewState.fire({ webviewPanel: this });
	}

	/** The tab icon an extension assigns (accepted; tabs show the package icon). */
	iconPath: Uri | { light: Uri; dark: Uri } | undefined;
	viewColumn: number | undefined = ViewColumn.One;

	readonly onDidDispose = this.disposed.event;
	readonly onDidChangeViewState = this.viewState.event;

	/** VS Code's `reveal(viewColumn?, preserveFocus?)`: the column places the panel (the
	 *  same showOptions a create takes), preserveFocus reveals without stealing the
	 *  current editor's focus. Both cross to the host, which owns the placement. */
	reveal(viewColumn?: number, preserveFocus?: boolean): void {
		if (this.gone) return;
		if (typeof viewColumn === 'number') this.viewColumn = viewColumn;
		void this.bridge.request('webview.reveal', [this.panelId, viewColumn, preserveFocus === true]);
	}

	dispose(): void {
		if (this.gone) return;
		void this.bridge.request('webview.dispose', [this.panelId]);
		this.close();
	}

	/** The host confirmed the panel is gone (tab closed either way) — fire, exactly once. */
	close(): void {
		if (this.gone) return;
		this.gone = true;
		this.disposed.fire(undefined);
		this.disposed.dispose();
		this.messages.dispose();
		this.viewState.dispose();
	}

	receive(message: unknown): void {
		if (!this.gone) this.messages.fire(message);
	}
}

/** A sidebar webview view (`contributes.views` with `type: "webview"`, resolved through
 *  `registerWebviewViewProvider`): the host owns the section's iframe; this frame-side half
 *  proxies html, title and messages the way WebviewPanel does, plus the visibility events
 *  the sidebar's view switching produces. */
export class WebviewView {
	private titleValue = '';
	private descriptionValue = '';
	private htmlValue = '';
	private readonly messages = new EventEmitter<unknown>();
	private readonly visibilityChanged = new EventEmitter<void>();
	private readonly disposed = new EventEmitter<void>();
	private visibleValue = false;
	/** Set once the provider resolved it (a resolve is deferred to the first show). */
	resolved = false;
	gone = false;
	readonly webview: {
		options: Record<string, unknown>;
		html: string;
		postMessage(message: unknown): Promise<boolean>;
		onDidReceiveMessage(listener: (e: unknown) => unknown): Disposable;
		asWebviewUri(local: Uri | string): Uri;
		cspSource: string;
	};

	constructor(private readonly bridge: HostBridge, private readonly ctx: HostContext, readonly viewType: string, options: Record<string, unknown>) {
		const self = this;
		this.webview = {
			options,
			get html(): string {
				return self.htmlValue;
			},
			set html(value: string) {
				self.htmlValue = value;
				void self.bridge.request('webviewView.setHtml', [self.viewType, value]);
			},
			postMessage: (message: unknown) => (self.gone ? Promise.resolve(false) : bridge.request('webviewView.postMessage', [viewType, message]).then((verdict) => verdict !== false)) as Promise<boolean>,
			onDidReceiveMessage: this.messages.event,
			asWebviewUri: (local: Uri | string): Uri => webviewUriFor(this.ctx, local),
			cspSource: webviewCspSource(this.ctx)
		};
	}

	get title(): string {
		return this.titleValue;
	}

	set title(value: string) {
		this.titleValue = value;
		void this.bridge.request('webviewView.setTitle', [this.viewType, value]);
	}

	/** Send the current page again (a second frontend resolving the same view). */
	republish(): void {
		if (this.htmlValue !== '') void this.bridge.request('webviewView.setHtml', [this.viewType, this.htmlValue]);
	}

	get description(): string | undefined {
		return this.descriptionValue;
	}

	set description(value: string | undefined) {
		this.descriptionValue = value ?? '';
		void this.bridge.request('webviewView.setDescription', [this.viewType, this.descriptionValue]);
	}

	get visible(): boolean {
		return this.visibleValue;
	}

	/** The badge is an inert setter-accepting field: the sidebar sections do not render one. */
	badge: { text: string; tooltip?: string; command?: string } | undefined;

	readonly onDidChangeVisibility = this.visibilityChanged.event;

	/** VS Code's WebviewView carries it like a panel does; a provider that wires its cleanup
	 *  here (Claude Code's sessions list) threw "not a callable function" without it. */
	readonly onDidDispose = this.disposed.event;

	show(): void {
		// The section lives in the sidebar already; VS Code's show reveals it there.
		void this.bridge.request('webviewView.show', [this.viewType]);
	}

	dispose(): void {
		if (this.gone) return;
		void this.bridge.request('webviewView.dispose', [this.viewType]);
		this.close();
	}

	/** The host tore down the view's frame (re-resolving a fresh view): fire onDidDispose
	 *  locally without echoing a dispose request back to the host. */
	close(): void {
		if (this.gone) return;
		this.gone = true;
		this.disposed.fire();
		this.messages.dispose();
		this.visibilityChanged.dispose();
		this.disposed.dispose();
	}

	/** The host pushed the view's visibility (its sidebar section selected or not). */
	setVisible(visible: boolean): void {
		if (this.visibleValue === visible) return;
		this.visibleValue = visible;
		this.visibilityChanged.fire(undefined);
	}

	receive(message: unknown): void {
		if (!this.gone) this.messages.fire(message);
	}
}
