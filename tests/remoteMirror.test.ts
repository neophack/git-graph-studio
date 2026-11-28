// Remote Access, the DOM replica (module 19, docs/ggs-remote-plan.md §22): the PC window's
// recorder against the browser's viewer — the snapshot and every mutation kind landing in
// the copy, URLs crossing as tokens, a sequence gap asking for a fresh snapshot — the
// input replay on the PC (a tap as a full press-release-click, keys and text into the
// focused editable, a select's value), and the host's viewer lifecycle (hello earns a
// snapshot and a fit, a silent viewer is forgotten and the recorder stops with the last),
// and which UI a page runs (§22.5): the first viewer owns the window, a viewer of the other
// form factor — or a phone while the PC user has the window on screen — runs its own; and
// a page that runs its own still shows the PC's one live page of an extension webview
// (§22.6): the frame's stream copied into a fluid viewer, its input replayed into the frame.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DomRecorder } from '../src/remote/mirror/recorder';
import { MirrorViewer } from '../src/remote/mirror/viewer';
import { InputReplayer, keyCodeFor } from '../src/remote/mirror/replay';
import { MirrorHost, fitFor } from '../src/remote/mirror/host';
import { isSpecialKey, ViewerInput } from '../src/remote/mirror/viewerInput';
import { modeUrl, requestedMode } from '../src/remote/mirror/uiMode';
import { coarsePointer } from '../src/remote/responsive';
import { APP_TOKEN, GGS_TOKEN, LOOPBACK_ASSET, canonicalize, canonicalizeCss, localizeTokens, panelStream, viewStream, type DownMessage, type MirrorAgentMessage, type MirrorOp, type UpMessage } from '../src/remote/mirror/protocol';
import { parseStream, setWebviewFrameSource } from '../src/remote/mirror/webviewFrames';
import { WebviewShare } from '../src/remote/mirror/webviewShare';
import { mountScrollHint, mountWebviewCopy } from '../src/remote/mirror/webviewCopy';
import { noteCopyInteraction, recentCopyInteraction, resetCopyInteractions } from '../src/remote/mirror/copyInteraction';
import { setRemoteEnv } from '../src/remote/session';

/** A PC document of its own, so the copy and the original never share a tree. */
function pcDocument(body: string): Document {
	const doc = document.implementation.createHTMLDocument('pc');
	doc.body.innerHTML = body;
	return doc;
}

interface Rig {
	pc: Document;
	recorder: DomRecorder;
	viewer: MirrorViewer;
	host: HTMLElement;
	resnaps: number;
	sent: DownMessage[];
	copy(): Document;
}

function rig(body: string): Rig {
	const pc = pcDocument(body);
	const host = document.createElement('div');
	document.body.appendChild(host);
	const state = { resnaps: 0 };
	const sent: DownMessage[] = [];
	let viewer: MirrorViewer;
	const recorder = new DomRecorder(pc, (ops, seq) => {
		const message: DownMessage = { k: 'ops', to: '*', seq, ops };
		sent.push(message);
		viewer.receive(message);
	});
	viewer = new MirrorViewer(host, 'remote/1', {
		appBase: 'https://phone.example/w/i/v/1/main/',
		ggsBase: 'https://phone.example/w/i/ggs/tok/',
		resnap: () => state.resnaps++
	});
	const snap = recorder.snapshot();
	viewer.receive({ k: 'snap', to: 'remote/1', ...snap });
	return {
		pc,
		recorder,
		viewer,
		host,
		sent,
		get resnaps() {
			return state.resnaps;
		},
		copy: () => viewer.root!
	};
}

/** The copy's body markup, the base styles the viewer adds excluded. */
function bodyOf(doc: Document): string {
	return doc.body.innerHTML;
}

afterEach(() => {
	document.body.innerHTML = '';
});

describe('the replica protocol', () => {
	it('turns app and package roots into tokens and back', () => {
		const app = 'http://tauri.localhost/';
		expect(canonicalize('/assets/index-1.css', 'http://tauri.localhost/index.html', app)).toBe(`${APP_TOKEN}assets/index-1.css`);
		expect(canonicalize('ggs://localhost/pkg/webview/index.css', 'about:srcdoc', app)).toBe(`${GGS_TOKEN}pkg/webview/index.css`);
		expect(canonicalize('http://ggs.localhost/pkg/a.png', 'about:srcdoc', app)).toBe(`${GGS_TOKEN}pkg/a.png`);
		expect(canonicalize('ggs://localhost/__workspace__/Users/u/repo//img/a.png?v=1', 'about:srcdoc', app)).toBe(`${GGS_TOKEN}__workspace__/Users/u/repo/img/a.png?v=1`);
		// Even if appRoot is mistakenly a ggs origin, ggs:// URLs always map to GGS_TOKEN, never APP_TOKEN.
		expect(canonicalize('ggs://localhost/pkg/dist/index.css', 'ggs://localhost/__workspace__/repo/', 'ggs://localhost/')).toBe(`${GGS_TOKEN}pkg/dist/index.css`);
		expect(canonicalize('data:image/png;base64,AA', app, app)).toBe('data:image/png;base64,AA');
		expect(canonicalizeCss('a{background:url(/theme/x.svg)}', 'http://tauri.localhost/', app)).toBe(`a{background:url("${APP_TOKEN}theme/x.svg")}`);
		expect(localizeTokens(`${APP_TOKEN}a.css ${GGS_TOKEN}b.js`, 'https://p/main/', 'https://p/ggs/t/')).toBe('https://p/main/a.css https://p/ggs/t/b.js');
	});

	it('spells a loopback-staged page\'s own world as the copy\'s loopback-asset route — and nothing else does (the in-frame agent\'s recorder alone)', () => {
		// A webview staged on http://127.0.0.1:<port>/ is cross-origin to the workbench; the
		// recorder that runs inside it (frameAgent.ts) sees its own package files and the nested
		// agent page's as loopback URLs. Each crosses under the package token with its port in
		// the path: the remote page already owns that route, and the PC answers the path off
		// the listener that owns the port — never another loopback server's.
		const staged = 'http://127.0.0.1:43110/';
		expect(canonicalize('/jetbox.css', `${staged}?extensionView=true`, staged, true)).toBe(`${GGS_TOKEN}${LOOPBACK_ASSET}43110/jetbox.css`);
		expect(canonicalize('http://127.0.0.1:63783/api/x?id=2', staged, staged, true)).toBe(`${GGS_TOKEN}${LOOPBACK_ASSET}63783/api/x?id=2`);
		expect(canonicalize('http://localhost:43110/font.woff2', staged, staged, true)).toBe(`${GGS_TOKEN}${LOOPBACK_ASSET}43110/font.woff2`);
		expect(canonicalizeCss('.brand{background:url("/logo.svg")}', `${staged}jetbox.css`, staged, true)).toBe(`.brand{background:url("${GGS_TOKEN}${LOOPBACK_ASSET}43110/logo.svg")}`);
		// The same URLs in an ordinary recorder (the workbench window, a srcdoc webview) keep
		// the audit's rule: a loopback origin the page does not own is foreign, and drops.
		expect(canonicalize('http://127.0.0.1:43110/jetbox.css', 'http://tauri.localhost/', 'http://tauri.localhost/')).toBe('');
		// The loopback form changes nothing else: app and package roots as before, foreign
		// origins still dropped, bytes still kept.
		expect(canonicalize('https://attacker.example/x.gif', staged, staged, true)).toBe('');
		expect(canonicalize('data:image/png;base64,AA', staged, staged, true)).toBe('data:image/png;base64,AA');
		expect(canonicalize('javascript:alert(1)', staged, staged, true)).toBe('');
		expect(localizeTokens(`${GGS_TOKEN}${LOOPBACK_ASSET}43110/jetbox.css`, 'https://p/main/', 'https://p/ggs/t/')).toBe('https://p/ggs/t/__loopback__/43110/jetbox.css');
	});

	it('drops foreign absolute URLs — a copy never loads an origin the PC page did not control', () => {
		const app = 'http://tauri.localhost/';
		expect(canonicalize('https://attacker.example/x.gif?d=secret', 'http://tauri.localhost/', app)).toBe('');
		expect(canonicalize('http://tracker.example/pixel.png', 'http://tauri.localhost/', app)).toBe('');
		// The copy's sandbox carries allow-scripts (WebKit's listener rule, viewer.ts), so a
		// javascript: URL is the one form that would execute in it: dropped like any foreign origin.
		expect(canonicalize('javascript:alert(1)', 'http://tauri.localhost/', app)).toBe('');
		expect(canonicalizeCss('a{background:url(https://evil.example/bg.css)}', 'http://tauri.localhost/', app)).toBe('a{background:url("")}');
		// The token roots and data: URLs keep crossing as before.
		expect(canonicalize('/assets/a.css', 'http://tauri.localhost/', app)).toBe(`${APP_TOKEN}assets/a.css`);
		expect(canonicalize('data:image/png;base64,AA', app, app)).toBe('data:image/png;base64,AA');
	});

	it('sizes a hidden PC window to the viewer, never below the desktop minimum (§11: the phone-sized fit is gone)', () => {
		expect(fitFor(1600, 900)).toEqual({ width: 1600, height: 900 });
		// A phone never mirrors (it runs its own workbench); an explicit phone-width viewer
		// still gets the desktop floor, the copy scales down on its screen.
		expect(fitFor(390, 844)).toEqual({ width: 800, height: Math.round((800 * 844) / 390) });
		expect(fitFor(700, 300)).toEqual({ width: 800, height: 500 });
	});

	it('sends special keys as keys and characters as text', () => {
		const key = (key: string, mods: Partial<{ ctrlKey: boolean; metaKey: boolean; altKey: boolean }> = {}) => isSpecialKey({ key, ctrlKey: false, metaKey: false, altKey: false, ...mods });
		expect(key('Enter')).toBe(true);
		expect(key('ArrowUp')).toBe(true);
		expect(key('a')).toBe(false);
		expect(key('p', { ctrlKey: true })).toBe(true);
		// AltGr arrives as Ctrl+Alt on Windows: a character, typed as text.
		expect(key('@', { ctrlKey: true, altKey: true })).toBe(false);
		expect(key('Process')).toBe(false);
		expect(key('Shift')).toBe(false);
		expect(keyCodeFor('Enter')).toBe(13);
		expect(keyCodeFor('a')).toBe(65);
		expect(keyCodeFor('F5')).toBe(116);
	});
});

describe('the recorder and the viewer', () => {
	it('copies the snapshot, without scripts or event attributes', () => {
		const r = rig('<div id="a" class="x" onclick="evil()"><span>hello</span><script>boom()</script></div>');
		const copy = r.copy();
		expect(copy.getElementById('a')?.className).toBe('x');
		expect(copy.getElementById('a')?.hasAttribute('onclick')).toBe(false);
		expect(copy.querySelector('span')?.textContent).toBe('hello');
		// The copy's frame runs scripts (WebKit's listener rule): a script element never
		// stands in it at all, only its inert placeholder.
		expect(copy.querySelector('script')).toBeNull();
		expect(copy.querySelector('ggs-inert')?.textContent).toBe('');
	});

	it('never lets script reach the script-running copy — SVG scripts, late-filled scripts, folded javascript: URLs, handler ops', () => {
		const r = rig('<div id="root"><svg id="g"><script>svgBoom()</script></svg><a id="l" href="#">x</a></div>');
		const copy = r.copy();
		// An SVG script's nodeName is lower-case; the recorder's upper-case test missed it
		// and its code crossed intact.
		expect(copy.querySelector('script')).toBeNull();
		expect(copy.body.innerHTML).not.toContain('svgBoom');
		// The common injection shape: the element first, its code after.
		const late = r.pc.createElement('script');
		r.pc.getElementById('root')!.appendChild(late);
		r.recorder.flush();
		late.textContent = 'lateBoom()';
		r.recorder.flush();
		expect(copy.body.innerHTML).not.toContain('lateBoom');
		// URL parsing folds `java\tscript:` back into `javascript:`.
		r.pc.getElementById('l')!.setAttribute('href', 'java\tscript:alert(1)');
		r.recorder.flush();
		expect(copy.getElementById('l')!.getAttribute('href') ?? '').toBe('');
		expect(canonicalize(' java\nscript:alert(1)', 'http://tauri.localhost/', 'http://tauri.localhost/')).toBe('');
		// The viewer's own lock: a handler or a script URL arriving on the wire is refused
		// even if a recorder ever let it through.
		const id = (r.recorder as unknown as { ids: Map<Node, number> }).ids.get(r.pc.getElementById('l')!)!;
		r.viewer.receive({ k: 'ops', to: '*', seq: r.sent.length + 1, ops: [
			{ o: 'attr', i: id, k: 'onclick', v: 'boom()' },
			{ o: 'attr', i: id, k: 'href', v: 'javascript:boom()' }
		] } as DownMessage);
		expect(copy.getElementById('l')!.hasAttribute('onclick')).toBe(false);
		expect(copy.getElementById('l')!.getAttribute('href') ?? '').toBe('');
	});

	it('hides the PC window’s own controls — a remote page has no window to drive', () => {
		const r = rig('<div class="titlebar"><div class="window-controls"><div class="window-control close"></div></div></div>');
		const copy = r.copy();
		const controls = copy.querySelector('.window-controls')!;
		expect(copy.defaultView!.getComputedStyle(controls).display).toBe('none');
	});

	it('sandboxes the copy with allow-scripts beside allow-same-origin — WebKit blocks the viewer’s own listeners on the copy without it (2026-10-17: Safari 的 Claude 页面输入框不能输入、new session 点击没反应 — every listener this page registers on a sandboxed document is that document’s own script execution in WebKit, and only Chromium runs them)', () => {
		const r = rig('<button id="b">x</button><iframe></iframe>');
		const root = r.host.querySelector('iframe')!;
		expect(root.getAttribute('sandbox')).toBe('allow-same-origin allow-scripts');
		const nested = r.copy().querySelector('iframe')!;
		expect(nested.getAttribute('sandbox')).toBe('allow-same-origin allow-scripts');
	});

	it('follows additions, removals, moves, text and attribute changes', () => {
		const r = rig('<ul id="list"><li id="one">1</li><li id="two">2</li></ul><p id="p">old</p>');
		const list = r.pc.getElementById('list')!;
		const three = r.pc.createElement('li');
		three.id = 'three';
		three.innerHTML = '<b>3</b>';
		list.appendChild(three);
		list.insertBefore(r.pc.getElementById('two')!, r.pc.getElementById('one'));
		r.pc.getElementById('p')!.firstChild!.nodeValue = 'new';
		r.pc.getElementById('p')!.setAttribute('data-state', 'busy');
		r.recorder.flush();
		expect(bodyOf(r.copy())).toBe(bodyOf(r.pc));
		r.pc.getElementById('one')!.remove();
		r.pc.getElementById('p')!.removeAttribute('data-state');
		r.recorder.flush();
		expect(bodyOf(r.copy())).toBe(bodyOf(r.pc));
		expect(r.resnaps).toBe(0);
	});

	it('keeps a node added and filled in the same batch whole', () => {
		const r = rig('<div id="root"></div>');
		const box = r.pc.createElement('section');
		r.pc.getElementById('root')!.appendChild(box);
		box.innerHTML = '<h1>Title</h1><p>Body</p>';
		box.appendChild(r.pc.createTextNode('tail'));
		r.recorder.flush();
		expect(bodyOf(r.copy())).toBe(bodyOf(r.pc));
	});

	it('mirrors the caret — a phone typing into the copy sees where it lands', () => {
		const r = rig('<textarea id="composer" class="chat-input">hello</textarea>');
		const pcBox = r.pc.getElementById('composer') as HTMLTextAreaElement;
		const copyBox = r.copy().getElementById('composer') as HTMLTextAreaElement;
		// Nothing focused yet: no caret op, no bar in the copy.
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).toBeNull();

		// The PC's composer takes focus (the tap's replay put it there): the caret op
		// crosses with the selection, and the copy grows a blinking bar. jsdom leaves a
		// detached document's activeElement alone on focus() — set it as the browser would.
		Object.defineProperty(r.pc, 'activeElement', { value: pcBox, configurable: true });
		pcBox.setSelectionRange(2, 2);
		r.recorder.flush();
		expect(copyBox.value).toBe('hello');
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();

		// Typing moves it (a later value + caret batch re-positions the same bar).
		pcBox.value = 'hello world';
		pcBox.setSelectionRange(11, 11);
		r.recorder.flush();
		const bar = r.copy().querySelector('.mirror-caret')!;
		expect(r.copy().querySelectorAll('.mirror-caret').length).toBe(1);
		expect(bar.style.height).toMatch(/px$/);
		// Pinned to the document's origin: an absolutely positioned box without top/left sits
		// at its STATIC position, and the bar is the body's last flow child — on a page whose
		// root stands in normal flow (Kimi Code's h-screen column) that is one viewport below
		// the top-left, and every caret landed a screen too low (2026-11-28: kimi 远程输入框看不到光标).
		// jsdom has no layout, so the pin is what the copy's own sheet declares.
		expect(r.copy().defaultView!.getComputedStyle(bar).position).toBe('absolute');
		expect(r.copy().defaultView!.getComputedStyle(bar).top).toBe('0px');
		expect(r.copy().defaultView!.getComputedStyle(bar).left).toBe('0px');

		// Focus leaves the editable: the bar goes away.
		Object.defineProperty(r.pc, 'activeElement', { value: r.pc.body, configurable: true });
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).toBeNull();
	});

	it('mirrors a contenteditable caret through its text node', () => {
		const r = rig('<div id="editor" contenteditable="true">hi<span>there</span></div>');
		const editor = r.pc.getElementById('editor')!;
		Object.defineProperty(r.pc, 'activeElement', { value: editor, configurable: true });
		const text = editor.firstChild as Text;
		// A detached document has no window selection in jsdom — the browser's is stubbed
		// as the recorder reads it (anchorNode/anchorOffset of the live one).
		const selection = { anchorNode: text, anchorOffset: 1 };
		Object.defineProperty(r.pc, 'getSelection', { value: () => selection, configurable: true });
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();
	});

	it('mirrors the caret of an EMPTY contenteditable — the Claude composer before its first character', () => {
		// Claude Code's composer is [role="textbox"][contenteditable]; focused empty, its
		// selection anchors on the editable itself (an element, offset 0) — the case that
		// once crossed as "no caret", so typing into the fresh composer showed no cursor.
		const r = rig('<div id="composer" contenteditable="true" role="textbox"></div>');
		const composer = r.pc.getElementById('composer')!;
		Object.defineProperty(r.pc, 'activeElement', { value: composer, configurable: true });
		const selection = { anchorNode: composer, anchorOffset: 0 };
		Object.defineProperty(r.pc, 'getSelection', { value: () => selection, configurable: true });
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();
		// Text arrives: the anchor becomes a text node and the bar survives the change.
		composer.textContent = 'hi';
		selection.anchorNode = composer.firstChild as Text;
		selection.anchorOffset = 2;
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();
		// The text is deleted again: the anchor returns to the element, the bar stays.
		composer.textContent = '';
		selection.anchorNode = composer;
		selection.anchorOffset = 0;
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();
		// Focus leaves the editable: the bar goes away.
		Object.defineProperty(r.pc, 'activeElement', { value: r.pc.body, configurable: true });
		r.recorder.flush();
		expect(r.copy().querySelector('.mirror-caret')).toBeNull();
	});

	it('paints the caret in the page’s own caret-color — Claude’s composer types in transparent text, and a bar in the text colour was invisible (2026-10-13: 有橙色框但是没有光标)', () => {
		const r = rig('<style>#composer{color:rgba(0, 0, 0, 0);caret-color:rgb(1, 2, 3)}#plain{color:rgb(4, 5, 6)}</style><div id="composer" contenteditable="true" role="textbox"></div><div id="plain" contenteditable="true"></div>');
		const composer = r.pc.getElementById('composer')!;
		Object.defineProperty(r.pc, 'activeElement', { value: composer, configurable: true });
		const selection = { anchorNode: composer as Node, anchorOffset: 0 };
		Object.defineProperty(r.pc, 'getSelection', { value: () => selection, configurable: true });
		r.recorder.flush();
		const bar = r.copy().querySelector('.mirror-caret') as HTMLElement;
		expect(bar.style.background).toBe('rgb(1, 2, 3)');
		// The copy still shows no native caret of its own: the hiding sheet is back on.
		expect(r.copy().defaultView!.getComputedStyle(r.copy().getElementById('composer')!).getPropertyValue('caret-color')).toMatch(/^(?:transparent|rgba\(0, 0, 0, 0\))$/);
		// No caret-color of its own: the text colour paints it, as the PC's engine does.
		const plain = r.pc.getElementById('plain')!;
		Object.defineProperty(r.pc, 'activeElement', { value: plain, configurable: true });
		selection.anchorNode = plain;
		r.recorder.flush();
		expect((r.copy().querySelector('.mirror-caret') as HTMLElement).style.background).toBe('rgb(4, 5, 6)');
	});

	it('keeps the caret that lands in a text node the same batch adds — the poll’s earlier read (the node not yet known: “no caret”) never overrides the flush’s own', () => {
		const r = rig('<div id="composer" contenteditable="true" role="textbox"></div>');
		const composer = r.pc.getElementById('composer')!;
		Object.defineProperty(r.pc, 'activeElement', { value: composer, configurable: true });
		const selection = { anchorNode: composer as Node, anchorOffset: 0 };
		Object.defineProperty(r.pc, 'getSelection', { value: () => selection, configurable: true });
		r.recorder.flush();
		// The first character typed: a fresh text node holds the caret before any flush.
		composer.textContent = 'h';
		selection.anchorNode = composer.firstChild!;
		selection.anchorOffset = 1;
		(r.recorder as unknown as { poll(): void }).poll();
		const carets = r.sent.flatMap((message) => (message.k === 'ops' ? message.ops : [])).filter((op) => op.o === 'caret');
		expect(carets.at(-1)).toMatchObject({ o: 'caret', ci: expect.any(Number), co: 1 });
		expect(r.copy().querySelector('.mirror-caret')).not.toBeNull();
	});

	it('tells the page where the mirrored caret is — the keyboard proxy rides it, and the IME with it', () => {
		const points: ({ x: number; y: number; h: number } | null)[] = [];
		const pc = pcDocument('<textarea id="composer">hi</textarea>');
		const host = document.createElement('div');
		document.body.appendChild(host);
		let viewer: MirrorViewer;
		const recorder = new DomRecorder(pc, (ops, seq) => viewer.receive({ k: 'ops', to: '*', seq, ops }));
		viewer = new MirrorViewer(host, 'remote/1', {
			appBase: 'https://p/main/',
			ggsBase: 'https://p/ggs/t/',
			resnap: () => undefined,
			onCaret: (point) => points.push(point)
		});
		viewer.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });
		const box = pc.getElementById('composer') as HTMLTextAreaElement;
		Object.defineProperty(pc, 'activeElement', { value: box, configurable: true });
		box.setSelectionRange(1, 1);
		recorder.flush();
		const point = points[points.length - 1];
		expect(point).not.toBeNull();
		expect(Number.isFinite(point!.x)).toBe(true);
		expect(Number.isFinite(point!.y)).toBe(true);
		expect(point!.h).toBeGreaterThanOrEqual(10);
		// Focus leaves the editable: the position is withdrawn.
		Object.defineProperty(pc, 'activeElement', { value: pc.body, configurable: true });
		recorder.flush();
		expect(points[points.length - 1]).toBeNull();
	});

	it('positions the keyboard proxy at the caret it is told', () => {
		const page = document.implementation.createHTMLDocument('phone');
		const input = new ViewerInput({ idOf: () => 1 } as unknown as MirrorViewer, () => undefined, page);
		const proxy = page.querySelector('textarea.mirror-proxy') as HTMLTextAreaElement;
		input.caretAt({ x: 40.6, y: 90.2, h: 22 });
		expect(proxy.style.left).toBe('41px');
		expect(proxy.style.top).toBe('90px');
		expect(proxy.style.height).toBe('22px');
		expect(proxy.style.bottom).toBe('auto');
		// Below a line's height the proxy keeps a sane box for the IME to anchor to.
		input.caretAt({ x: 0, y: 0, h: 8 });
		expect(proxy.style.height).toBe('18px');
		input.caretAt(null);
		expect(proxy.style.left).toBe('');
		expect(proxy.style.top).toBe('');
		expect(proxy.style.height).toBe('');
		expect(proxy.style.bottom).toBe('');
	});

	it('carries the caret and focus a snapshot finds — a viewer attaching after the PC focused the input sees both at once (2026-10-13: neither crossed again, so a fresh copy showed an input the PC held focused with no cursor and no focus styles)', () => {
		const pc = pcDocument('<style>.box:focus-within{color:rgb(255, 0, 0)}</style><div class="box"><textarea id="composer">hello</textarea></div>');
		const host = document.createElement('div');
		document.body.appendChild(host);
		const viewer = new MirrorViewer(host, 'remote/9', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined });
		const recorder = new DomRecorder(pc, () => undefined);
		const box = pc.getElementById('composer') as HTMLTextAreaElement;
		// The PC held the input focused before any viewer attached.
		Object.defineProperty(pc, 'activeElement', { value: box, configurable: true });
		box.setSelectionRange(2, 2);
		const snap = recorder.snapshot();
		expect(snap.caret).toMatchObject({ i: expect.any(Number), s: 2, e: 2 });
		expect(snap.focus).toEqual([{ i: expect.any(Number) }]);
		viewer.receive({ k: 'snap', to: 'remote/9', ...snap });
		expect(viewer.root!.querySelector('.mirror-caret')).not.toBeNull();
		const copyBox = viewer.root!.querySelector('.box')!;
		expect(copyBox.classList.contains('mirror-focus-within')).toBe(true);
		expect(viewer.root!.getElementById('composer')!.classList.contains('mirror-focus')).toBe(true);
	});

	it('mirrors the focused element through the page’s own :focus CSS — the copy paints nothing on top of it (2026-10-13, the owner’s direction)', () => {
		const r = rig('<style>.box:focus-within{color:rgb(255, 0, 0)}#go:focus{color:rgb(0, 0, 255)}</style><div class="box"><div id="go" tabindex="0">go</div></div>');
		const go = r.pc.getElementById('go')!;
		Object.defineProperty(r.pc, 'activeElement', { value: go, configurable: true });
		r.recorder.flush();
		const focusOp = r.sent.flatMap((message) => (message.k === 'ops' ? message.ops : [])).find((op) => op.o === 'focus');
		expect(focusOp).toMatchObject({ o: 'focus', f: [{ i: expect.any(Number) }] });
		const copy = r.copy();
		const copyGo = copy.getElementById('go')!;
		expect(copyGo.classList.contains('mirror-focus')).toBe(true);
		expect(copy.querySelector('.box')!.classList.contains('mirror-focus-within')).toBe(true);
		// The page's own rules, mirrored onto the marker classes beside themselves, paint
		// the copy exactly as the PC's engine paints them.
		const selectors = Array.from(copy.styleSheets).flatMap((sheet) => Array.from(sheet.cssRules, (rule) => (rule as CSSStyleRule).selectorText));
		expect(selectors).toContain('.box.mirror-focus-within');
		expect(selectors).toContain('#go.mirror-focus');
		expect(copy.defaultView!.getComputedStyle(copy.querySelector('.box')!).color).toBe('rgb(255, 0, 0)');
		expect(copy.defaultView!.getComputedStyle(copyGo).color).toBe('rgb(0, 0, 255)');
		// The page rewrites the focused wrapper's class attribute (a React re-render): the
		// markers are wiped by the attribute op and put back after the batch.
		copy.querySelector('.box')!;
		r.pc.querySelector('.box')!.setAttribute('class', 'box busy');
		r.recorder.flush();
		const rewritten = r.copy().querySelector('.box')!;
		expect(rewritten.className).toBe('box busy mirror-focus-within');
		// Focus leaves: the markers go, and the box's own colour returns.
		Object.defineProperty(r.pc, 'activeElement', { value: r.pc.body, configurable: true });
		r.recorder.flush();
		const settled = r.copy().querySelector('.box')!;
		expect(settled.classList.contains('mirror-focus-within')).toBe(false);
		expect(r.copy().defaultView!.getComputedStyle(settled).color).not.toBe('rgb(255, 0, 0)');
	});

	it('re-derives the focus rules of a frame refilled by a doc op once its late sheet loads — the refill’s document.open() erased the load listener and the reloaded chat’s focus border never showed', () => {
		const outer = document.createElement('iframe');
		document.body.appendChild(outer);
		const pc = outer.contentDocument!;
		pc.body.innerHTML = '<iframe id="wv"></iframe>';
		const wv = pc.getElementById('wv') as HTMLIFrameElement;
		wv.contentDocument!.body.innerHTML = '<div class="box"><div id="composer" contenteditable="true">hi</div></div>';
		const host = document.createElement('div');
		document.body.appendChild(host);
		let viewer: MirrorViewer;
		const recorder = new DomRecorder(pc, (ops, seq) => viewer.receive({ k: 'ops', to: '*', seq, ops }));
		viewer = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined });
		viewer.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });
		const copyDoc = viewer.root!.querySelector('iframe')!.contentDocument!;
		// Chromium's document.open() erases the document's listeners (measured); jsdom keeps
		// them, so the refill must be seen re-attaching its hook, not merely keeping one.
		const hooks = vi.spyOn(copyDoc, 'addEventListener');
		// The webview reloads: the recorder ships its document whole and the copy refills
		// the very same frame document.
		wv.dispatchEvent(new Event('load'));
		expect(viewer.root!.querySelector('iframe')!.contentDocument).toBe(copyDoc);
		expect(copyDoc.querySelector('.box')).not.toBeNull();
		expect(hooks).toHaveBeenCalledWith('load', expect.any(Function), true);
		// The page's stylesheet lands after the refill (a <link> finishing its load).
		const sheet = copyDoc.createElement('style');
		sheet.textContent = '.box:focus-within{color:rgb(255, 0, 0)}';
		copyDoc.head.appendChild(sheet);
		sheet.dispatchEvent(new Event('load'));
		const selectors = Array.from(copyDoc.styleSheets).flatMap((s) => Array.from(s.cssRules, (rule) => (rule as CSSStyleRule).selectorText));
		expect(selectors).toContain('.box.mirror-focus-within');
		recorder.stop();
		viewer.dispose();
		host.remove();
		outer.remove();
	});

	it('carries form values that no observer reports', () => {
		const r = rig('<input id="q" value="a"><input id="c" type="checkbox">');
		(r.pc.getElementById('q') as HTMLInputElement).value = 'typed';
		(r.pc.getElementById('c') as HTMLInputElement).checked = true;
		r.recorder.flush();
		expect((r.copy().getElementById('q') as HTMLInputElement).value).toBe('typed');
		expect((r.copy().getElementById('c') as HTMLInputElement).checked).toBe(true);
	});

	it('rewrites the PC asset URLs onto the viewer routes', () => {
		const pc = pcDocument('');
		const link = pc.createElement('link');
		link.rel = 'stylesheet';
		link.setAttribute('href', 'ggs://localhost/anthropic.claude-code/webview/index.css');
		pc.head.appendChild(link);
		const host = document.createElement('div');
		document.body.appendChild(host);
		const viewer = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/t/', resnap: () => undefined });
		const recorder = new DomRecorder(pc, () => undefined);
		viewer.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });
		expect(viewer.root!.querySelector('link')?.getAttribute('href')).toBe('https://p/ggs/t/anthropic.claude-code/webview/index.css');
	});

	it('keeps ggs:// package & workspace assets on the ggs route and strips <base href> when a webview declares <base href="ggs://...">', () => {
		const pc = pcDocument('<img id="pic" src="images/diagram.png"><link id="dup" rel="stylesheet" href="ggs://localhost/__workspace__/Users/u/repo//style.css">');
		const base = pc.createElement('base');
		base.setAttribute('href', 'ggs://localhost/__workspace__/Users/u/repo/');
		const distCss = pc.createElement('link');
		distCss.id = 'dist-css';
		distCss.rel = 'stylesheet';
		distCss.setAttribute('href', 'ggs://localhost/some.ext-1.0.0/resource/dist/index.css');
		const mainCss = pc.createElement('link');
		mainCss.id = 'main-css';
		mainCss.rel = 'stylesheet';
		mainCss.setAttribute('href', 'ggs://localhost/some.ext-1.0.0/resource/index.css');
		pc.head.append(distCss, mainCss, base);
		const host = document.createElement('div');
		document.body.appendChild(host);
		const viewer = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/v/1/main/', ggsBase: 'https://p/ggs/t/', resnap: () => undefined });
		const recorder = new DomRecorder(pc, () => undefined);
		viewer.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });
		const copy = viewer.root!;
		// Extension stylesheets must route through ggsBase, NEVER appBase (/v/<ver>/main/...).
		expect(copy.getElementById('dist-css')?.getAttribute('href')).toBe('https://p/ggs/t/some.ext-1.0.0/resource/dist/index.css');
		expect(copy.getElementById('main-css')?.getAttribute('href')).toBe('https://p/ggs/t/some.ext-1.0.0/resource/index.css');
		// Relative workspace URLs resolved against the PC's <base> route through ggsBase too.
		expect(copy.getElementById('pic')?.getAttribute('src')).toBe('https://p/ggs/t/__workspace__/Users/u/repo/images/diagram.png');
		// Duplicate slashes in ggs:// paths are collapsed so remote asset routes accept them.
		expect(copy.getElementById('dup')?.getAttribute('href')).toBe('https://p/ggs/t/__workspace__/Users/u/repo/style.css');
		// <base href> is stripped in the copy so it cannot hijack #fragments or relative URLs.
		expect(copy.querySelector('base')?.hasAttribute('href')).toBe(false);
	});

	it('drops a copied content-security policy, which would govern the viewer', () => {
		const pc = pcDocument('');
		const meta = pc.createElement('meta');
		meta.setAttribute('http-equiv', 'Content-Security-Policy');
		meta.setAttribute('content', "default-src 'none'");
		pc.head.appendChild(meta);
		const recorder = new DomRecorder(pc, () => undefined);
		const snap = recorder.snapshot();
		const head = snap.doc.html.k!.find((node) => node.n === 'head')!;
		const copied = head.k!.find((node) => node.n === 'meta')!;
		expect(copied.a).toBeUndefined();
	});

	it('asks for a fresh snapshot when a batch went missing, and ignores another viewer’s', () => {
		const r = rig('<p id="p">x</p>');
		const before = bodyOf(r.copy());
		r.viewer.receive({ k: 'snap', to: 'remote/2', seq: 99, root: 1, doc: { d: 1, html: { i: 1, t: 'e', n: 'html' }, adopted: '' }, vp: { w: 1, h: 1 } });
		expect(bodyOf(r.copy())).toBe(before);
		const gap: MirrorOp[] = [{ o: 'text', i: 12345, v: 'never' }];
		r.viewer.receive({ k: 'ops', to: '*', seq: 50, ops: gap });
		expect(r.resnaps).toBe(1);
		// Until the new snapshot lands, batches are not applied.
		r.pc.getElementById('p')!.textContent = 'later';
		r.recorder.flush();
		expect(r.copy().getElementById('p')?.textContent).toBe('x');
		r.viewer.receive({ k: 'snap', to: 'remote/1', ...r.recorder.snapshot() });
		expect(r.copy().getElementById('p')?.textContent).toBe('later');
	});

	it('stops observing when stopped, and starts clean', () => {
		const r = rig('<p id="p">x</p>');
		r.recorder.stop();
		r.pc.getElementById('p')!.textContent = 'unseen';
		const count = r.sent.length;
		r.recorder.flush();
		expect(r.sent.length).toBe(count);
		expect(r.recorder.active).toBe(false);
	});

	it('hooks a frame’s load listener ONCE across stop/start cycles — the host stops the recorder with the last viewer and restarts it on the next hello, and N cycles stacked N listeners, each firing its own whole-document serialization per load', () => {
		const outer = document.createElement('iframe');
		document.body.appendChild(outer);
		const pc = outer.contentDocument!;
		pc.body.innerHTML = '<iframe id="wv"></iframe>';
		const wv = pc.getElementById('wv') as HTMLIFrameElement;
		wv.contentDocument!.body.innerHTML = '<p>frame</p>';
		const sent: MirrorOp[][] = [];
		const recorder = new DomRecorder(pc, (ops) => sent.push(ops));
		// Three detach/attach cycles (host.ts's stop on the last bye, snapshot on the hello).
		for (let cycle = 0; cycle < 3; cycle += 1) {
			recorder.stop();
			recorder.snapshot();
		}
		sent.length = 0;
		wv.dispatchEvent(new Event('load'));
		const docOps = sent.flat().filter((op) => op.o === 'doc');
		expect(docOps).toHaveLength(1);
		recorder.stop();
		outer.remove();
	});

	it('crosses a same-count CSSOM rule edit — a count-only compare left the copy’s CSS silently diverged (and the next snapshot’s re-seeded base poisoned every later delta)', () => {
		// jsdom creates a sheet only in a document with a browsing context: the PC side is
		// a connected frame's document (the pattern the frame tests above use).
		const outer = document.createElement('iframe');
		document.body.appendChild(outer);
		const pc = outer.contentDocument!;
		pc.body.innerHTML = '<style id="gen"></style><p id="p">x</p>';
		const host = document.createElement('div');
		document.body.appendChild(host);
		let resnaps = 0;
		let viewer: MirrorViewer;
		const recorder = new DomRecorder(pc, (ops, seq) => viewer.receive({ k: 'ops', to: '*', seq, ops }));
		viewer = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => resnaps++ });
		viewer.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });
		const style = pc.getElementById('gen') as HTMLStyleElement;
		const sheet = style.sheet!;
		sheet.insertRule('#p { color: red; }', 0);
		recorder.flush();
		const copyStyle = viewer.root!.getElementById('gen') as HTMLStyleElement;
		expect(copyStyle.textContent).toContain('red');
		// A net-zero delete+insert: the rule count never moves, the text does.
		sheet.deleteRule(0);
		sheet.insertRule('#p { color: blue; }', 0);
		recorder.flush();
		expect(copyStyle.textContent).toContain('blue');
		expect(resnaps).toBe(0);
		recorder.stop();
		viewer.dispose();
		host.remove();
		outer.remove();
	});
});

describe('the input replay', () => {
	function replayRig(body: string) {
		const pc = pcDocument(body);
		// Replay needs a live window: the PC tree is mounted into the test's own document.
		document.body.innerHTML = body;
		const recorder = new DomRecorder(document, () => undefined);
		recorder.snapshot();
		const replayer = new InputReplayer(recorder, document);
		void pc;
		const id = (selector: string) => recorder.idOf(document.querySelector(selector)!)!;
		const send = (message: Record<string, unknown>) => replayer.handle({ from: 'remote/1', ...message } as UpMessage);
		return { recorder, replayer, id, send };
	}

	it('replays a tap as press, release and click, focusing what it lands on', () => {
		const { id, send } = replayRig('<button id="b">Go</button><input id="i">');
		const seen: string[] = [];
		const button = document.getElementById('b')!;
		for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) button.addEventListener(type, () => seen.push(type));
		send({ k: 'ptr', ev: 'down', b: 0, m: 0, d: 1, i: id('#b'), fx: 0.5, fy: 0.5 });
		send({ k: 'ptr', ev: 'up', b: 0, m: 0, d: 1, i: id('#b'), fx: 0.5, fy: 0.5 });
		expect(seen.filter((type) => !type.startsWith('pointer'))).toEqual(['mousedown', 'mouseup', 'click']);
		send({ k: 'ptr', ev: 'down', b: 0, m: 0, d: 1, i: id('#i'), fx: 0.5, fy: 0.5 });
		expect(document.activeElement?.id).toBe('i');
	});

	it('opens a context menu on a long press', () => {
		const { id, send } = replayRig('<div id="row">row</div>');
		const menu = vi.fn();
		document.getElementById('row')!.addEventListener('contextmenu', menu);
		send({ k: 'ptr', ev: 'ctx', b: 2, m: 0, d: 1, i: id('#row'), fx: 0.1, fy: 0.1 });
		expect(menu).toHaveBeenCalledTimes(1);
	});

	it('types text and keys into the focused field', () => {
		const { send } = replayRig('<input id="i">');
		const input = document.getElementById('i') as HTMLInputElement;
		input.focus();
		const keys: string[] = [];
		input.addEventListener('keydown', (event) => keys.push(`${event.key}:${(event as KeyboardEvent).keyCode}${event.ctrlKey ? '+ctrl' : ''}`));
		const typed = vi.fn();
		input.addEventListener('input', typed);
		send({ k: 'text', v: 'hi' });
		expect(input.value).toBe('hi');
		expect(typed).toHaveBeenCalled();
		send({ k: 'key', key: 'Enter', code: 'Enter', m: 0 });
		send({ k: 'key', key: 'p', code: 'KeyP', m: 1 });
		expect(keys).toEqual(['Enter:13', 'p:80+ctrl']);
	});

	it('sets a select’s value with the events a page listens for', () => {
		const { id, send } = replayRig('<select id="s"><option value="a">A</option><option value="b">B</option></select>');
		const changed = vi.fn();
		document.getElementById('s')!.addEventListener('change', changed);
		send({ k: 'sel', i: id('#s'), v: 'b' });
		expect((document.getElementById('s') as HTMLSelectElement).value).toBe('b');
		expect(changed).toHaveBeenCalledTimes(1);
	});

	it('answers a copy with the focused field’s selection', () => {
		const { send } = replayRig('<input id="i" value="hello world">');
		const input = document.getElementById('i') as HTMLInputElement;
		input.focus();
		input.setSelectionRange(0, 5);
		expect(send({ k: 'copy' })).toBe('hello');
	});
});


describe('the host', () => {
	it('greets a viewer with a snapshot and a fit, and forgets a silent one', () => {
		document.body.innerHTML = '<p>pc</p>';
		const sent: DownMessage[] = [];
		const fit = vi.fn();
		const focus = vi.fn();
		let now = 0;
		const host = new MirrorHost(document, { send: (message) => sent.push(message), fit, focus, now: () => now });
		host.receive({ k: 'hello', from: 'remote/7', vw: 390, vh: 844, touch: true });
		expect(sent[0]).toMatchObject({ k: 'snap', to: 'remote/7' });
		// The desktop floor applies to every viewer (§11: no phone-sized window any more).
		expect(fit).toHaveBeenCalledWith(800, Math.round((800 * 844) / 390));
		expect(focus).toHaveBeenCalledWith(true);
		expect(host.viewerCount).toBe(1);
		// A repeated hello is a keepalive, not a second snapshot.
		host.receive({ k: 'hello', from: 'remote/7', vw: 390, vh: 844, touch: true });
		expect(sent.filter((message) => message.k === 'snap')).toHaveLength(1);
		// Input from a viewer the host does not know is ignored.
		host.receive({ k: 'text', from: 'remote/9', v: 'x' });
		now = 60_000;
		host.prune();
		expect(host.viewerCount).toBe(0);
		expect(focus).toHaveBeenLastCalledWith(false);
	});

	it('lets a reloaded page simply join again', () => {
		document.body.innerHTML = '<p id="p">pc</p>';
		const sent: DownMessage[] = [];
		const host = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => 0 });
		host.receive({ k: 'hello', from: 'remote/1', vw: 1200, vh: 800, touch: false });
		host.receive({ k: 'bye', from: 'remote/1' });
		host.receive({ k: 'hello', from: 'remote/2', vw: 1200, vh: 800, touch: false });
		const snaps = sent.filter((message) => message.k === 'snap');
		expect(snaps.map((message) => message.to)).toEqual(['remote/1', 'remote/2']);
	});
});

describe('one window, one UI', () => {
	it('pins a switch in the URL so a reload keeps it', () => {
		const page = 'https://pc:47615/w/abc/v/1/?frontend=1#x';
		expect(requestedMode(new URL(page).search)).toBe('frontend');
		const live = modeUrl(page, 'mirror');
		expect(requestedMode(new URL(live).search)).toBe('mirror');
		expect(new URL(live).searchParams.has('frontend')).toBe(false);
		expect(requestedMode('')).toBe('auto');
	});

	it('fits the window to its first viewer only; later viewers share the copy (§11: the own-UI redirect is gone)', () => {
		document.body.innerHTML = '<p>pc</p>';
		const sent: DownMessage[] = [];
		const fit = vi.fn();
		const host = new MirrorHost(document, { send: (message) => sent.push(message), fit, focus: () => undefined, now: () => 0 });
		host.receive({ k: 'hello', from: 'remote/1', vw: 1200, vh: 800, touch: false });
		expect(fit).toHaveBeenLastCalledWith(1200, 800);
		// A differently-sized viewer joining: no refit, no redirect — it watches the copy.
		host.receive({ k: 'hello', from: 'remote/2', vw: 1440, vh: 900, touch: false });
		expect(fit).toHaveBeenCalledTimes(1);
		// The owner leaves: the next viewer inherits the window.
		host.receive({ k: 'bye', from: 'remote/1' });
		expect(fit).toHaveBeenLastCalledWith(1440, 900);
	});
});

describe('webview streams (§22.6)', () => {
	afterEach(() => setWebviewFrameSource(null));

	it('names a view or a panel, and reads the name back', () => {
		expect(parseStream(viewStream('claudeVSCodeSidebar'))).toEqual({ view: 'claudeVSCodeSidebar' });
		expect(parseStream(panelStream('Anthropic.claude-code', 3))).toEqual({ extId: 'Anthropic.claude-code', panelId: 3 });
		expect(parseStream('panel:broken')).toBeNull();
		expect(parseStream('other:x')).toBeNull();
	});

	it('a copy\'s input trail marks this frontend\'s own act — fresh within the window, stale beyond it, keyed per extension', () => {
		// The trail a mirrored create reads (2026-10-16: the phone's Claude opening a new
		// session page that never came to the foreground): the tap crossed from here, so
		// within the window the panel it opened is this user's own act and may take the
		// foreground.
		resetCopyInteractions();
		expect(recentCopyInteraction('Anthropic.claude-code')).toBe(false);
		noteCopyInteraction('Anthropic.claude-code');
		expect(recentCopyInteraction('Anthropic.claude-code')).toBe(true);
		expect(recentCopyInteraction('acme.other')).toBe(false);
		const now = vi.spyOn(Date, 'now');
		try {
			now.mockReturnValue(Date.now() + 8_001);
			expect(recentCopyInteraction('Anthropic.claude-code')).toBe(false);
		} finally {
			now.mockRestore();
		}
	});

	it('a mounted copy notes the inputs it replays under its extension — the hello is housekeeping, not input', () => {
		resetCopyInteractions();
		const emitted: { k?: string }[] = [];
		setRemoteEnv({
			transport: {
				emit: (_name: string, payload: { k?: string }) => void emitted.push(payload),
				listen: () => () => undefined,
				unlisten: () => undefined
			} as never,
			attached: { frontendId: 'remote/5', assetBase: 'https://p/main/', ggsBase: 'https://p/ggs/' } as never,
			basePath: '/'
		});
		try {
			const pane = document.createElement('div');
			document.body.appendChild(pane);
			const dispose = mountWebviewCopy(pane, viewStream('chat'), 'Anthropic.claude-code');
			expect(emitted.some((message) => message.k === 'hello')).toBe(true);
			expect(recentCopyInteraction('Anthropic.claude-code')).toBe(false);
			// Typing into the copy's keyboard proxy crosses as text — the input trail gains it.
			const proxy = pane.querySelector<HTMLTextAreaElement>('textarea.mirror-proxy')!;
			proxy.value = 'hi';
			proxy.dispatchEvent(new Event('input', { bubbles: true }));
			expect(emitted.some((message) => message.k === 'text')).toBe(true);
			expect(recentCopyInteraction('Anthropic.claude-code')).toBe(true);
			dispose();
			pane.remove();
		} finally {
			setRemoteEnv(undefined);
			resetCopyInteractions();
		}
	});

	it('copies the PC frame into a fluid viewer live, and replays the copy’s typing into the frame', async () => {
		// The desktop window's chat frame: the one live page of the conversation.
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const pcDoc = frame.contentDocument!;
		pcDoc.body.innerHTML = '<div id="log"><p>first answer</p></div><textarea id="ask"></textarea>';
		const ensure = vi.fn();
		const stream = viewStream('chat');
		setWebviewFrameSource({ frameFor: (key) => (key === stream ? frame : null), ensure });
		const sent: DownMessage[] = [];
		const focus = vi.fn();
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus, now: () => 0 });
		// The remote page's copy, and a whole-window viewer that must ignore the stream.
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		const copy = new MirrorViewer(pane, 'remote/3', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined, stream, fluid: true });
		const windowViewer = new MirrorViewer(document.createElement('div'), 'remote/3', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined });
		pc.receive({ k: 'hello', from: 'remote/3', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		expect(ensure).toHaveBeenCalledWith(stream);
		expect(focus).toHaveBeenCalledWith(true);
		const deliver = () => {
			for (const message of sent.splice(0)) {
				copy.receive(message);
				windowViewer.receive(message);
			}
		};
		deliver();
		expect(copy.root?.getElementById('log')?.textContent).toBe('first answer');
		expect(windowViewer.root).toBeNull();
		// The fluid copy fills its pane instead of scaling the PC's size.
		const copyFrame = pane.querySelector('iframe')!;
		expect(copyFrame.style.width).toBe('100%');
		expect(copyFrame.getAttribute('scrolling')).toBeNull();
		// The PC's page streams on: the copy follows.
		pcDoc.getElementById('log')!.insertAdjacentHTML('beforeend', '<p>streaming…</p>');
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'ops')).toBe(true));
		deliver();
		expect(copy.root?.getElementById('log')?.textContent).toBe('first answerstreaming…');
		// The remote user taps the ask field and types: it lands in the PC's frame.
		const askId = copy.idOf(copy.root!.getElementById('ask')!)!;
		pc.receive({ k: 'ptr', from: 'remote/3', w: stream, ev: 'down', b: 0, m: 0, d: 1, i: askId, fx: 0.5, fy: 0.5 });
		pc.receive({ k: 'ptr', from: 'remote/3', w: stream, ev: 'up', b: 0, m: 0, d: 1, i: askId, fx: 0.5, fy: 0.5 });
		pc.receive({ k: 'text', from: 'remote/3', w: stream, v: 'why?' });
		expect((pcDoc.getElementById('ask') as HTMLTextAreaElement).value).toBe('why?');
		// The page leaving ends the stream and, with nobody watching, the focus emulation.
		pc.receive({ k: 'bye', from: 'remote/3', w: stream });
		expect(focus).toHaveBeenLastCalledWith(false);
	});

	it('a remote tap into the frame’s composer focuses it on the PC, and the copy shows the page’s own focus styles (2026-10-13: 远程点击后 PC 有光标和红边、副本没有)', async () => {
		// The desktop window's chat frame: Claude Code's composer shape — a contenteditable
		// inside a wrapper whose :focus-within rule draws the border.
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const pcDoc = frame.contentDocument!;
		pcDoc.head.innerHTML = '<style>.box:focus-within{color:rgb(255, 0, 0)}</style>';
		pcDoc.body.innerHTML = '<div class="box"><div id="composer" contenteditable="true" role="textbox">hi</div></div>';
		const stream = viewStream('chat');
		setWebviewFrameSource({ frameFor: (key) => (key === stream ? frame : null), ensure: () => undefined });
		const sent: DownMessage[] = [];
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => 0 });
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		const copy = new MirrorViewer(pane, 'remote/3', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined, stream, fluid: true });
		pc.receive({ k: 'hello', from: 'remote/3', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		const deliver = () => {
			for (const message of sent.splice(0)) copy.receive(message);
		};
		deliver();
		// The phone taps the composer: the replay focuses the PC's editable…
		const composerId = copy.idOf(copy.root!.getElementById('composer')!)!;
		pc.receive({ k: 'ptr', from: 'remote/3', w: stream, ev: 'down', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		pc.receive({ k: 'ptr', from: 'remote/3', w: stream, ev: 'up', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		expect(pcDoc.activeElement).toBe(pcDoc.getElementById('composer'));
		// …and the focus op crosses, so the copy wears the markers and the page's own rule
		// paints the wrapper exactly as the PC's engine paints it there.
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'ops' && message.ops.some((op) => op.o === 'focus'))).toBe(true));
		deliver();
		const box = copy.root!.querySelector('.box')!;
		expect(copy.root!.getElementById('composer')!.classList.contains('mirror-focus')).toBe(true);
		expect(box.classList.contains('mirror-focus-within')).toBe(true);
		const selectors = Array.from(copy.root!.styleSheets).flatMap((sheet) => Array.from(sheet.cssRules, (rule) => (rule as CSSStyleRule).selectorText));
		expect(selectors).toContain('.box.mirror-focus-within');
		expect(copy.root!.defaultView!.getComputedStyle(box).color).toBe('rgb(255, 0, 0)');
		copy.dispose();
		pane.remove();
		pc.receive({ k: 'bye', from: 'remote/3', w: stream });
	});

	it('recovers the copy when its pane re-parents and the frame is reborn empty — a device-class switch must not blank the chat (2026-10-16: 切换窗口尺寸后 Claude 页面空白)', async () => {
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const pcDoc = frame.contentDocument!;
		pcDoc.body.innerHTML = '<div id="log"><p>answer</p></div>';
		const stream = viewStream('chat');
		setWebviewFrameSource({ frameFor: () => frame, ensure: () => undefined });
		const sent: DownMessage[] = [];
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => 0 });
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		let copy: MirrorViewer;
		const resnaps: number[] = [];
		copy = new MirrorViewer(pane, 'remote/3', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => { resnaps.push(resnaps.length); pc.receive({ k: 'resnap', from: 'remote/3', w: stream }); }, stream, fluid: true });
		pc.receive({ k: 'hello', from: 'remote/3', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		const deliver = () => {
			for (const message of sent.splice(0)) copy.receive(message);
		};
		deliver();
		expect(copy.root?.getElementById('log')?.textContent).toBe('answer');
		// The device-class switch: the layout host detaches the workbench part (the copy's
		// pane rides inside it) and re-attaches it into the next arrangement. A browser
		// discards the frame's browsing context on the detach and reborns it empty on the
		// attach; jsdom keeps the document, so the rebirth is emulated — a fresh empty
		// document under the same element, then the load its initial navigation fires.
		pcDoc.getElementById('log')!.insertAdjacentHTML('beforeend', '<p>streaming…</p>');
		const parent = pane.parentElement!;
		const copyFrame = pane.querySelector('iframe')!;
		parent.removeChild(pane);
		Object.defineProperty(copyFrame, 'contentDocument', { value: document.implementation.createHTMLDocument(), configurable: true });
		parent.appendChild(pane);
		copyFrame.dispatchEvent(new Event('load'));
		expect(resnaps).toHaveLength(1);
		// The PC answers the resnap with a snapshot, and the copy rebuilds whole — the
		// conversation is back, carrying what streamed meanwhile, not a blank pane.
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		deliver();
		expect(copy.root?.getElementById('log')?.textContent).toBe('answerstreaming…');
		copy.dispose();
		pane.remove();
		pc.receive({ k: 'bye', from: 'remote/3', w: stream });
	});

	it('re-snapshots every viewer when the frame loads a new document', async () => {
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		frame.contentDocument!.body.innerHTML = '<p>old</p>';
		let current: HTMLIFrameElement = frame;
		const stream = panelStream('acme.chat', 1);
		setWebviewFrameSource({ frameFor: () => current, ensure: () => undefined });
		const sent: DownMessage[] = [];
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => 0 });
		pc.receive({ k: 'hello', from: 'remote/4', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.filter((message) => message.k === 'snap')).toHaveLength(1));
		// The tab remounted: a new frame element with a new document.
		const next = document.createElement('iframe');
		document.body.appendChild(next);
		next.contentDocument!.body.innerHTML = '<p>new</p>';
		current = next;
		await vi.waitFor(() => expect(sent.filter((message) => message.k === 'snap')).toHaveLength(2), { timeout: 3000 });
		const last = sent.filter((message) => message.k === 'snap').at(-1)!;
		expect(last).toMatchObject({ to: 'remote/4', w: stream });
		pc.receive({ k: 'bye', from: 'remote/4', w: stream });
	});

	it('a bye arriving while the stream’s share module loads leaves no phantom viewer behind', async () => {
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		frame.contentDocument!.body.innerHTML = '<p>chat</p>';
		const stream = viewStream('chat');
		setWebviewFrameSource({ frameFor: () => frame, ensure: () => undefined });
		const sent: DownMessage[] = [];
		const focus = vi.fn();
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus, now: () => 0 });
		// The hello parks inside the dynamic import; the bye lands before it resolves.
		pc.receive({ k: 'hello', from: 'remote/8', w: stream, vw: 390, vh: 700, touch: true });
		pc.receive({ k: 'bye', from: 'remote/8', w: stream });
		await new Promise((resolve) => setTimeout(resolve, 100));
		// Without the guard the stale hello replayed here: a share with a viewer nobody
		// watches — a snapshot sent, the focus emulation on until the TTL pruned it.
		expect(sent.some((message) => message.k === 'snap')).toBe(false);
		expect(focus).not.toHaveBeenCalled();
		// A later hello joins normally (its bye was consumed, not latched).
		pc.receive({ k: 'hello', from: 'remote/8', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		expect(focus).toHaveBeenCalledWith(true);
		pc.receive({ k: 'bye', from: 'remote/8', w: stream });
	});

	// jsdom lays nothing out: a scroller's metrics are stubbed per element, the scrollTop
	// setter recording what the code under test scrolled to (the yank under test, the sync).
	function stubScroller(el: HTMLElement, metrics: { top?: number; height?: number; view?: number }): { top(): number; grow(to: number): void } {
		let top = metrics.top ?? 0;
		let height = metrics.height ?? 5000;
		const view = metrics.view ?? 700;
		Object.defineProperty(el, 'scrollTop', { configurable: true, get: () => top, set: (value: number) => { top = value; } });
		Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => height });
		Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => view });
		return { top: () => top, grow: (to: number) => { height = to; } };
	}

	/** A fluid copy of `body` over a host's share, with the copy's #scroller stubbed from
	 * `copyMetrics` while its document fills (the moment the end-scan runs). */
	async function fluidRig(body: string, copyMetrics: { top?: number; height?: number; view?: number }, pcMetrics?: { top?: number; height?: number; view?: number }) {
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		frame.contentDocument!.body.innerHTML = body;
		const pcScroller = frame.contentDocument!.getElementById('scroller') as HTMLElement;
		if (pcMetrics) stubScroller(pcScroller, pcMetrics);
		const stream = viewStream('graph');
		setWebviewFrameSource({ frameFor: () => frame, ensure: () => undefined });
		const sent: DownMessage[] = [];
		const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => 0 });
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		let copyScroller: HTMLElement | null = null;
		let grow: (to: number) => void = () => undefined;
		const reports: Array<[number, number, boolean]> = [];
		const copy = new MirrorViewer(pane, 'remote/5', {
			appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined, stream, fluid: true,
			onScroll: (id, fraction, end) => reports.push([id, fraction, end]),
			onDocument: (doc) => {
				const el = doc.getElementById('scroller');
				if (el) {
					grow = stubScroller(el, copyMetrics).grow;
					copyScroller = el;
				}
			}
		});
		pc.receive({ k: 'hello', from: 'remote/5', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		const deliver = () => {
			for (const message of sent.splice(0)) copy.receive(message);
		};
		deliver();
		return { pc, copy, pane, frame, sent, deliver, reports, grow, scroller: () => copyScroller!, pcScroller };
	}

	it('leaves a virtualized list copy at the PC’s offset — never dragged into its unrendered end', async () => {
		// git-graph-rs renders the viewport plus a buffer, spacers standing in for the rest:
		// the copy must stay where the PC's page is, not be dragged to the bottom spacer.
		const rig = await fluidRig('<div id="scroller" style="overflow-y: auto"><div id="rows">r</div></div>', { top: 0, height: 5000, view: 700 });
		expect(rig.scroller().style.overflowY).toBe('auto');
		expect(rig.scroller().scrollTop).toBe(0);
		// The batch past the end-scan's window must not drag it either.
		rig.frame.contentDocument!.getElementById('rows')!.insertAdjacentHTML('beforeend', '<p>more</p>');
		await new Promise((resolve) => setTimeout(resolve, 1100));
		await vi.waitFor(() => expect(rig.sent.some((message) => message.k === 'ops')).toBe(true));
		rig.deliver();
		expect(rig.scroller().scrollTop).toBe(0);
		rig.copy.dispose();
		rig.pane.remove();
		rig.pc.receive({ k: 'bye', from: 'remote/5', w: viewStream('graph') });
	});

	it('still pins a chat scroller the copy restored at its end, following its growth', async () => {
		const rig = await fluidRig('<div id="scroller" style="overflow-y: auto"><div id="log"><p>answer</p></div></div>', { top: 4800, height: 5000, view: 200 });
		// The end-scan opens on the first batch past its window: a scroller that sits at its
		// end (a chat read from its latest message) is pinned there.
		const pcLog = rig.frame.contentDocument!.getElementById('log')!;
		pcLog.insertAdjacentHTML('beforeend', '<p>x</p>');
		await new Promise((resolve) => setTimeout(resolve, 1100));
		await vi.waitFor(() => expect(rig.sent.some((message) => message.k === 'ops')).toBe(true));
		rig.deliver();
		expect(rig.scroller().scrollTop).toBe(5000);
		// The content grows: the pinned scroller follows to the new end.
		rig.grow(6000);
		pcLog.insertAdjacentHTML('beforeend', '<p>streaming…</p>');
		await vi.waitFor(() => expect(rig.sent.some((message) => message.k === 'ops')).toBe(true));
		rig.deliver();
		expect(rig.copy.root?.getElementById('log')?.textContent).toBe('answerxstreaming…');
		expect(rig.scroller().scrollTop).toBe(6000);
		rig.copy.dispose();
		rig.pane.remove();
		rig.pc.receive({ k: 'bye', from: 'remote/5', w: viewStream('graph') });
	});

	it('reports a fluid copy’s scroll, and the PC renders the window there', async () => {
		const rig = await fluidRig('<div id="scroller" style="overflow-y: auto"><div id="rows">r</div></div>', { top: 1000, height: 5000, view: 1000 }, { height: 8000, view: 1000 });
		// The phone scrolls its own layout of the list: the position travels as a fraction.
		rig.scroller().dispatchEvent(new Event('scroll'));
		await vi.waitFor(() => expect(rig.reports.length).toBe(1));
		const [id, fraction, end] = rig.reports[0];
		expect(fraction).toBeCloseTo(0.25);
		expect(end).toBe(false);
		// The PC puts its own scroller at the same fraction of its range — a virtualized list
		// renders the rows the viewer is looking at.
		rig.pc.receive({ k: 'scroll', from: 'remote/5', w: viewStream('graph'), i: id, f: fraction });
		expect(rig.pcScroller.scrollTop).toBe(1750);
		rig.pc.receive({ k: 'scroll', from: 'remote/5', w: viewStream('graph'), i: id, f: fraction, e: 1 });
		expect(rig.pcScroller.scrollTop).toBe(7000);
		rig.copy.dispose();
		rig.pane.remove();
		rig.pc.receive({ k: 'bye', from: 'remote/5', w: viewStream('graph') });
	});

	it('a programmatic end-pin never reports a scroll — the copy’s own pin must not seize the PC’s scroll ownership (§9.2), while the viewer’s real scroll still does', async () => {
		const rig = await fluidRig('<div id="scroller" style="overflow-y: auto"><div id="log"><p>answer</p></div></div>', { top: 4800, height: 5000, view: 200 });
		// The end-scan opens on the first batch past its window (the mount's own layout pass
		// consumed the first scan): the scroller sitting at its end is pinned — a write the
		// copy applies to itself, which a browser answers with a scroll event (jsdom fires
		// none — dispatched by hand below).
		const pcLog = rig.frame.contentDocument!.getElementById('log')!;
		pcLog.insertAdjacentHTML('beforeend', '<p>x</p>');
		await new Promise((resolve) => setTimeout(resolve, 1100));
		await vi.waitFor(() => expect(rig.sent.some((message) => message.k === 'ops')).toBe(true));
		rig.deliver();
		expect(rig.scroller().scrollTop).toBe(5000);
		rig.scroller().dispatchEvent(new Event('scroll'));
		await new Promise((resolve) => setTimeout(resolve, 150)); // past SCROLL_REPORT_MS
		expect(rig.reports).toHaveLength(0);
		// The content grows and the pin follows: still the copy's own write, still no report.
		rig.grow(6000);
		pcLog.insertAdjacentHTML('beforeend', '<p>streaming…</p>');
		await vi.waitFor(() => expect(rig.sent.some((message) => message.k === 'ops')).toBe(true));
		rig.deliver();
		expect(rig.scroller().scrollTop).toBe(6000);
		rig.scroller().dispatchEvent(new Event('scroll'));
		await new Promise((resolve) => setTimeout(resolve, 150));
		expect(rig.reports).toHaveLength(0);
		// The viewer's own scroll reports exactly as before.
		rig.scroller().scrollTop = 3000;
		rig.scroller().dispatchEvent(new Event('scroll'));
		await vi.waitFor(() => expect(rig.reports).toHaveLength(1));
		expect(rig.reports[0][1]).toBeCloseTo(3000 / 5800);
		expect(rig.reports[0][2]).toBe(false);
		rig.copy.dispose();
		rig.pane.remove();
		rig.pc.receive({ k: 'bye', from: 'remote/5', w: viewStream('graph') });
	});

	// §9.2's scroll ownership. The clock is the rig's own: a lease is advanced by moving it.
	describe('scroll ownership (§9.2)', () => {
		/** A graph frame over a host's share with a movable clock, its PC scroller stubbed
		 *  (height 8000, view 1000 — fraction 0.5 is top 3500) and a button to click. */
		async function ownRig() {
			const frame = document.createElement('iframe');
			document.body.appendChild(frame);
			const pcDoc = frame.contentDocument!;
			pcDoc.body.innerHTML = '<div id="scroller" style="overflow-y: auto"><button id="row">commit</button></div>';
			const pcScroller = pcDoc.getElementById('scroller') as HTMLElement;
			stubScroller(pcScroller, { height: 8000, view: 1000 });
			let clicked = 0;
			pcDoc.getElementById('row')!.addEventListener('click', () => { clicked += 1; });
			const stream = viewStream('graph');
			setWebviewFrameSource({ frameFor: () => frame, ensure: () => undefined });
			const sent: DownMessage[] = [];
			let clock = 10_000;
			// jsdom cannot forge `isTrusted`, so the rig's events all count as the PC user's.
			const pc = new MirrorHost(document, { send: (message) => sent.push(message), fit: () => undefined, focus: () => undefined, now: () => clock, trusted: () => true });
			// A copy of the stream, to read the node ids the way a viewer names them (the
			// copy's ids ARE the PC's — that is the mirror's premise).
			const pane = document.createElement('div');
			document.body.appendChild(pane);
			const copy = new MirrorViewer(pane, 'remote/5', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined, stream, fluid: true });
			pc.receive({ k: 'hello', from: 'remote/5', w: stream, vw: 390, vh: 700, touch: true, device: 'phone-portrait' });
			await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
			for (const message of sent.splice(0)) copy.receive(message);
			const scrollerId = copy.idOf(copy.root!.getElementById('scroller')!)!;
			const rowId = copy.idOf(copy.root!.getElementById('row')!)!;
			const scroll = (f: number) => pc.receive({ k: 'scroll', from: 'remote/5', w: stream, i: scrollerId, f });
			/** The PC user's own wheel on the frame — the rig's `trusted` hook counts it as
			 *  the PC user's (jsdom cannot forge `isTrusted`, which the real host reads). */
			const pcWheel = () => {
				pcDoc.dispatchEvent(new Event('wheel'));
			};
			const owns = () => sent.filter((message): message is Extract<DownMessage, { k: 'own' }> => message.k === 'own');
			return {
				pc, sent, frame, pcScroller, scroll, pcWheel, owns,
				clicks: () => clicked,
				rowId: () => rowId,
				advance: (ms: number) => { clock += ms; },
				stop: () => {
					copy.dispose();
					pane.remove();
					pc.receive({ k: 'bye', from: 'remote/5', w: stream });
				}
			};
		}

		it('a lone viewer’s scroll drives the panel — today’s behavior unchanged', async () => {
			const rig = await ownRig();
			try {
				rig.scroll(0.5);
				expect(rig.pcScroller.scrollTop).toBe(3500);
				rig.scroll(0.75);
				expect(rig.pcScroller.scrollTop).toBe(5250);
			} finally {
				rig.stop();
			}
		});

		it('the PC user’s wheel owns the panel: the remote’s scroll is dropped and told who holds', async () => {
			const rig = await ownRig();
			try {
				rig.pcWheel();
				// The change is broadcast: every copy learns main holds.
				expect(rig.owns().at(-1)).toMatchObject({ k: 'own', to: '*', who: 'main', name: 'PC' });
				rig.scroll(0.5);
				expect(rig.pcScroller.scrollTop).toBe(0);
				// The dropped scroll is answered to its author alone, with the lease left.
				const told = rig.owns().at(-1)!;
				expect(told).toMatchObject({ to: 'remote/5', who: 'main', name: 'PC' });
				expect(told.ms).toBeGreaterThan(0);
				expect(told.ms).toBeLessThanOrEqual(3000);
			} finally {
				rig.stop();
			}
		});

		it('ownership transfers three seconds after the holder’s last interaction', async () => {
			const rig = await ownRig();
			try {
				rig.scroll(0.5);
				expect(rig.pcScroller.scrollTop).toBe(3500);
				rig.pcWheel();
				rig.scroll(0.75);
				expect(rig.pcScroller.scrollTop).toBe(3500); // still main’s panel
				rig.advance(3001);
				rig.scroll(0.75);
				expect(rig.pcScroller.scrollTop).toBe(5250);
				expect(rig.owns().at(-1)).toMatchObject({ to: '*', who: 'remote/5', name: 'phone-portrait' });
			} finally {
				rig.stop();
			}
		});

		it('a non-owner’s tap still replays during the lease, and does not take ownership', async () => {
			const rig = await ownRig();
			try {
				rig.pcWheel();
				rig.pc.receive({ k: 'ptr', from: 'remote/5', w: viewStream('graph'), ev: 'down', b: 0, m: 0, d: 1, i: rig.rowId(), fx: 0.5, fy: 0.5 });
				rig.pc.receive({ k: 'ptr', from: 'remote/5', w: viewStream('graph'), ev: 'up', b: 0, m: 0, d: 1, i: rig.rowId(), fx: 0.5, fy: 0.5 });
				expect(rig.clicks()).toBe(1);
				// The click was not a scroll: main still holds, and the next scroll still drops.
				rig.scroll(0.5);
				expect(rig.pcScroller.scrollTop).toBe(0);
				expect(rig.owns().at(-1)).toMatchObject({ who: 'main' });
			} finally {
				rig.stop();
			}
		});

		it('the PC user’s wheel takes the panel back from a scrolling remote', async () => {
			const rig = await ownRig();
			try {
				rig.scroll(0.5);
				expect(rig.pcScroller.scrollTop).toBe(3500);
				rig.pcWheel();
				rig.scroll(0.75);
				expect(rig.pcScroller.scrollTop).toBe(3500); // the remote cannot yank the PC’s view
			} finally {
				rig.stop();
			}
		});

		it('the follow hint pill names the owner and clears when the ownership comes home', async () => {
			const host = document.createElement('div');
			host.className = 'webview-copy';
			document.body.appendChild(host);
			const hint = mountScrollHint(host, 'remote/5');
			hint.receive({ k: 'own', to: 'remote/5', w: 'view:graph', who: 'main', name: 'PC', ms: 3000 });
			const pill = host.querySelector<HTMLElement>('.scroll-follow-hint')!;
			expect(pill.textContent).toBe('Scrolling follows the PC');
			hint.receive({ k: 'own', to: '*', w: 'view:graph', who: 'remote/9', name: 'tablet-landscape', ms: 3000 });
			expect(host.querySelector('.scroll-follow-hint')!.textContent).toBe('Scrolling follows a tablet');
			hint.receive({ k: 'own', to: '*', w: 'view:graph', who: 'remote/5', name: '', ms: 3000 });
			expect(host.querySelector('.scroll-follow-hint')).toBeNull();
			hint.dispose();
			host.remove();
		});
	});
});

// A webview that embeds an agent iframe (Antigravity) is staged on the backend's loopback
// origin — cross-origin to the workbench page, where the recorder would otherwise root — so
// the mirror's recorder and replayer run INSIDE the frame (frameAgent.ts) and only postMessage
// crosses. 2026-11-28, the owner's report: the remote Antigravity page stayed on "Setting up
// Antigravity server...", the last same-origin document the workbench could see.
describe('a loopback-staged webview — the mirror runs inside the frame', () => {
	const TOKEN = 'ab'.repeat(24);
	const ORIGIN = 'http://127.0.0.1:43110';
	const STAGED = `${ORIGIN}/webview/${TOKEN}`;
	const stream = viewStream('antigravity.panel');
	afterEach(() => setWebviewFrameSource(null));

	/** The frame's answer, as the composed boot would deliver it to the workbench window. */
	const answer = (window_: Window, message: MirrorAgentMessage) =>
		window.dispatchEvent(new MessageEvent('message', { data: { __ggsWebview: true, kind: 'mirror', message }, source: window_ }));

	it('hands the stream to the agent inside the frame: started until it answers, snapshots on request, input forwarded, let go with the last viewer', () => {
		// jsdom cannot hold a cross-origin document: the frame is an attached one whose
		// `src` reads the staged URL and whose window takes the mirror's envelopes.
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const win = frame.contentWindow!;
		const realGet = frame.getAttribute.bind(frame);
		vi.spyOn(frame, 'getAttribute').mockImplementation((name: string) => (name === 'src' ? STAGED : realGet(name)));
		const posted: Array<[unknown, string]> = [];
		win.postMessage = ((data: unknown, origin: string) => { posted.push([data, origin]); }) as never;
		setWebviewFrameSource({ frameFor: (key) => (key === stream ? frame : null), ensure: () => undefined });
		const sent: DownMessage[] = [];
		const share = new WebviewShare(stream, { send: (message) => sent.push(message), now: () => 0 });
		const requests = () => posted.map(([envelope]) => (envelope as { op: string }).op);
		const snap = (seq: number): MirrorAgentMessage => ({ kind: 'snap', seq, root: 7, doc: { d: 7, html: { i: 8, t: 'e', n: 'html' }, adopted: '' }, vp: { w: 420, h: 760 } });
		// §9.2's ownership notes ride along with every input; the stream's own answers are
		// read without them.
		const crossing = () => sent.filter((message) => message.k !== 'own');

		share.receive({ k: 'hello', from: 'remote/1', w: stream, vw: 390, vh: 700, touch: true });
		// The agent is told to start, into its document's origin alone; nothing crosses to a
		// viewer until it answers.
		expect(posted).toEqual([[{ __ggsWebviewHost: true, type: 'mirror', op: 'start' }, ORIGIN]]);
		expect(sent).toEqual([]);
		// Before the answer the page is nobody's to replay into; a copy answers empty rather than hanging.
		share.receive({ k: 'text', from: 'remote/1', w: stream, v: 'hi' });
		share.receive({ k: 'copy', from: 'remote/1', w: stream });
		expect(crossing()).toEqual([{ k: 'clip', to: 'remote/1', w: stream, text: '' }]);
		expect(requests()).toEqual(['start']);
		// A follow tick asks again until the frame's agent answers…
		(share as unknown as { follow(): boolean }).follow();
		expect(requests()).toEqual(['start', 'start']);
		// …and its ready serves every viewer: a snapshot is a request, its answer goes back to the asker.
		answer(win, { kind: 'ready' });
		expect(requests()).toEqual(['start', 'start', 'snapshot']);
		expect(crossing()).toEqual([{ k: 'clip', to: 'remote/1', w: stream, text: '' }]);
		answer(win, { kind: 'ops', seq: 4, ops: [{ o: 'vp', w: 420, h: 760 }] });
		expect(crossing()[1]).toEqual({ k: 'ops', to: '*', w: stream, seq: 4, ops: [{ o: 'vp', w: 420, h: 760 }] });
		answer(win, snap(4));
		expect(crossing()[2]).toMatchObject({ k: 'snap', to: 'remote/1', w: stream, seq: 4, root: 7 });
		// An agent that answers is asked nothing new by a tick or a re-attach — a re-attach asks
		// for its own snapshot, and no second viewer is queued twice.
		expect((share as unknown as { follow(): boolean }).follow()).toBe(false);
		share.receive({ k: 'resnap', from: 'remote/1', w: stream });
		share.receive({ k: 'resnap', from: 'remote/1', w: stream });
		expect(requests()).toEqual(['start', 'start', 'snapshot', 'snapshot']);
		share.receive({ k: 'hello', from: 'remote/2', w: stream, vw: 390, vh: 700, touch: true });
		expect(requests().at(-1)).toBe('snapshot');
		// Answers come back in the order the requests went: the head of the queue asked.
		answer(win, snap(4));
		answer(win, snap(5));
		expect(crossing().filter((message) => message.k === 'snap').map((message) => message.to)).toEqual(['remote/1', 'remote/1', 'remote/2']);
		// Input replays into the frame, and the clipboard comes back to the viewer that asked.
		share.receive({ k: 'text', from: 'remote/2', w: stream, v: 'why?' });
		expect(posted.at(-1)).toEqual([{ __ggsWebviewHost: true, type: 'mirror', op: 'input', message: { k: 'text', from: 'remote/2', w: stream, v: 'why?' } }, ORIGIN]);
		answer(win, { kind: 'clip', to: 'remote/2', text: 'copied' });
		expect(crossing().at(-1)).toEqual({ k: 'clip', to: 'remote/2', w: stream, text: 'copied' });
		// The PC user's own input on the page is the agent's word to pass on, and takes the scroll.
		answer(win, { kind: 'localInput' });
		expect(sent.at(-1)).toMatchObject({ k: 'own', to: '*', w: stream, who: 'main' });
		// A mirror envelope from some OTHER window is nobody's answer.
		window.dispatchEvent(new MessageEvent('message', { data: { __ggsWebview: true, kind: 'mirror', message: { kind: 'localInput' } }, source: null }));
		expect(requests().at(-1)).toBe('input');
		// The frame loaded a new document: its agent is a new one — asked to start again, and
		// asked nothing else until it answers.
		frame.dispatchEvent(new Event('load'));
		expect(requests().at(-1)).toBe('start');
		share.receive({ k: 'resnap', from: 'remote/2', w: stream });
		expect(requests().at(-1)).toBe('start');
		answer(win, { kind: 'ready' });
		expect(requests().slice(-3)).toEqual(['start', 'snapshot', 'snapshot']);
		// The last viewer leaves: the agent is let go.
		share.receive({ k: 'bye', from: 'remote/1', w: stream });
		expect(requests().at(-1)).toBe('snapshot');
		share.receive({ k: 'bye', from: 'remote/2', w: stream });
		expect(requests().at(-1)).toBe('stop');
	});

	it('a stream that returns to a srcdoc document records the workbench\'s way again', () => {
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		frame.contentDocument!.body.innerHTML = '<div id="log">srcdoc page</div>';
		const realGet = frame.getAttribute.bind(frame);
		vi.spyOn(frame, 'getAttribute').mockImplementation((name: string) => (name === 'src' && staged ? STAGED : realGet(name)));
		let staged = true;
		setWebviewFrameSource({ frameFor: () => frame, ensure: () => undefined });
		const sent: DownMessage[] = [];
		const share = new WebviewShare(stream, { send: (message) => sent.push(message), now: () => 0 });
		share.receive({ k: 'hello', from: 'remote/1', w: stream, vw: 390, vh: 700, touch: true });
		expect(sent).toEqual([]);
		// The extension set a page without a nested iframe: the frame is a srcdoc one now, and
		// the same-origin recorder roots in it as for any webview.
		staged = false;
		(share as unknown as { follow(): boolean }).follow();
		expect(sent).toEqual([expect.objectContaining({ k: 'snap', to: 'remote/1', w: stream })]);
		const pane = document.body.appendChild(document.createElement('div'));
		const viewer = new MirrorViewer(pane, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined, stream, fluid: true });
		viewer.receive(sent[0]);
		expect(viewer.root?.getElementById('log')?.textContent).toBe('srcdoc page');
		viewer.dispose();
		pane.remove();
		share.receive({ k: 'bye', from: 'remote/1', w: stream });
	});

	it('runs the real agent inside a loopback document and copies the nested agent page it alone can read', async () => {
		const agentSource: string = (await import('virtual:mirror-frame-agent')).default;
		// The text is inlined into an HTML script element: nothing in it may close or escape it.
		expect(agentSource).not.toMatch(/<\/script/i);
		expect(agentSource).not.toContain('<!--');
		// The staged document's window: the composed boot's mirror door, then the agent bundle
		// evaluated in that window the way the inline script would run there. Its page embeds
		// the agent iframe — same-origin inside the frame, unreadable from the workbench.
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const pc = frame.contentWindow as Window & typeof globalThis;
		// The document's address is the staged one (its URLs resolve against it).
		pc.document.head.innerHTML = `<base href="${STAGED}">`;
		pc.document.body.innerHTML = '<div id="shell"><iframe id="jetski"></iframe></div>';
		const realGet = frame.getAttribute.bind(frame);
		vi.spyOn(frame, 'getAttribute').mockImplementation((name: string) => (name === 'src' ? STAGED : realGet(name)));
		const nestedFrame = pc.document.getElementById('jetski') as HTMLIFrameElement;
		const nested = nestedFrame.contentDocument!;
		nested.head.innerHTML = '<link rel="stylesheet" href="/jetbox.css">';
		nested.body.innerHTML = '<div id="chat"><p>agent answer</p></div><textarea id="composer"></textarea><img src="/logo.svg">';
		const hosts: Array<(request: unknown) => void> = [];
		(pc as unknown as { __ggsMirrorHost: unknown }).__ggsMirrorHost = {
			onHost: (listener: (request: unknown) => void) => hosts.push(listener),
			send: (message: MirrorAgentMessage) => answer(pc, message)
		};
		pc.eval(agentSource);
		expect((pc as unknown as { __ggsMirrorAgent?: unknown }).__ggsMirrorAgent).toEqual({ version: 1 });
		// The workbench posts into the frame: here the envelope goes straight to the agent.
		pc.postMessage = ((envelope: unknown) => { for (const listener of hosts) listener(envelope); }) as never;

		setWebviewFrameSource({ frameFor: (key) => (key === stream ? frame : null), ensure: () => undefined });
		const sent: DownMessage[] = [];
		const share = new WebviewShare(stream, { send: (message) => sent.push(message), now: () => 0 });
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		const copy = new MirrorViewer(pane, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/t/', resnap: () => undefined, stream, fluid: true });
		share.receive({ k: 'hello', from: 'remote/1', w: stream, vw: 390, vh: 700, touch: true });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'snap')).toBe(true));
		for (const message of sent.splice(0)) copy.receive(message);
		// The copy carries the nested page — the one document the workbench's own recorder
		// could never have read — and its files name the copy's loopback-asset route.
		const copyFrame = copy.root!.querySelector('iframe')!;
		expect(copyFrame.getAttribute('scrolling')).toBeNull();
		const copyNested = copyFrame.contentDocument!;
		expect(copyNested.getElementById('chat')?.textContent).toBe('agent answer');
		expect((copyNested.querySelector('link') as HTMLLinkElement | null)?.href).toBe('https://p/ggs/t/__loopback__/43110/jetbox.css');
		// (The copy spells its tokens as its own routes — the viewer's localize pass.)
		expect((copyNested.querySelector('img') as HTMLImageElement | null)?.getAttribute('src')).toBe('https://p/ggs/t/__loopback__/43110/logo.svg');
		// The page streams on: the copy follows, through the agent.
		nested.getElementById('chat')!.insertAdjacentHTML('beforeend', '<p>streaming…</p>');
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'ops')).toBe(true));
		for (const message of sent.splice(0)) copy.receive(message);
		expect(copyNested.getElementById('chat')?.textContent).toBe('agent answerstreaming…');
		// The remote user taps the composer and types: both land in the frame's nested page.
		const composerId = copy.idOf(copyNested.getElementById('composer')!)!;
		share.receive({ k: 'ptr', from: 'remote/1', w: stream, ev: 'down', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		share.receive({ k: 'ptr', from: 'remote/1', w: stream, ev: 'up', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		share.receive({ k: 'text', from: 'remote/1', w: stream, v: 'why?' });
		await vi.waitFor(() => expect(sent.some((message) => message.k === 'ops')).toBe(true));
		for (const message of sent.splice(0)) copy.receive(message);
		expect((nested.getElementById('composer') as HTMLTextAreaElement).value).toBe('why?');
		expect((copyNested.getElementById('composer') as HTMLTextAreaElement).value).toBe('why?');
		// The last viewer leaves: the agent inside the frame is told to stop.
		share.receive({ k: 'bye', from: 'remote/1', w: stream });
		expect(hosts).toHaveLength(1);
		copy.dispose();
		pane.remove();
	});

	it('suppresses PC CSS animations on hidden/unfocused mirrored webviews without leaking the style to viewers', () => {
		const stream = 'view:kimi.webview';
		const frame = document.createElement('iframe');
		document.body.appendChild(frame);
		const pcDoc = frame.contentDocument!;
		pcDoc.body.innerHTML = '<button id="history">History</button><div id="popover" data-state="open">Sessions</div>';
		setWebviewFrameSource({ frameFor: (key) => (key === stream ? frame : null), ensure: () => undefined });
		const sent: DownMessage[] = [];
		const share = new WebviewShare(stream, { send: (message) => sent.push(message), now: () => 0 });
		const pane = document.createElement('div');
		document.body.appendChild(pane);
		const copy = new MirrorViewer(pane, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/t/', resnap: () => undefined, stream, fluid: true });
		share.receive({ k: 'hello', from: 'remote/1', w: stream, vw: 390, vh: 700, touch: false });
		for (const message of sent.splice(0)) copy.receive(message);
		// In jsdom, frame.getBoundingClientRect() is 0x0 (same as a display:none sidebar view),
		// so the PC document receives the internal no-anim style so Radix Presence unmounts
		// immediately instead of hanging on animationend — and DomRecorder never ships it.
		expect(pcDoc.querySelector('style[data-ggs-mirror-internal="no-anim"]')).not.toBeNull();
		expect(copy.root!.querySelector('style[data-ggs-mirror-internal="no-anim"]')).toBeNull();
		// Leaving cleans up the PC-side internal style.
		share.receive({ k: 'bye', from: 'remote/1', w: stream });
		expect(pcDoc.querySelector('style[data-ggs-mirror-internal="no-anim"]')).toBeNull();
		copy.dispose();
		pane.remove();
		frame.remove();
	});

	it('keeps hidden sidebar and overlay webview hosts laid out and focusable while watched remotely, and cleans up when the last viewer leaves', () => {
		const sidebar = document.createElement('div');
		sidebar.id = 'sidebar';
		sidebar.hidden = true;
		const containerA = document.createElement('div');
		containerA.className = 'view ext-container-view';
		containerA.setAttribute('data-view-hidden', '1');
		const frameA = document.createElement('iframe');
		containerA.appendChild(frameA);
		const containerB = document.createElement('div');
		containerB.className = 'view ext-container-view';
		containerB.setAttribute('data-view-hidden', '1');
		const frameB = document.createElement('iframe');
		containerB.appendChild(frameB);
		sidebar.append(containerA, containerB);
		document.body.appendChild(sidebar);

		const streamA = 'view:kimi.webview';
		const streamB = 'view:antigravity.panel';
		setWebviewFrameSource({
			frameFor: (key) => (key === streamA ? frameA : key === streamB ? frameB : null),
			ensure: () => undefined
		});
		const shareA = new WebviewShare(streamA, { send: () => undefined, now: () => 0 });
		const shareB = new WebviewShare(streamB, { send: () => undefined, now: () => 0 });

		shareA.receive({ k: 'hello', from: 'remote/1', w: streamA, vw: 480, vh: 820, touch: false });
		expect(containerA.classList.contains('mirror-live-hidden')).toBe(true);
		expect(sidebar.classList.contains('mirror-live-hidden')).toBe(true);
		expect(containerA.style.getPropertyValue('--mirror-vw')).toBe('480px');
		expect(containerA.style.getPropertyValue('--mirror-vh')).toBe('820px');

		// A second hidden stream sharing #sidebar keeps #sidebar live until BOTH leave.
		shareB.receive({ k: 'hello', from: 'remote/2', w: streamB, vw: 390, vh: 700, touch: true });
		expect(containerB.classList.contains('mirror-live-hidden')).toBe(true);
		shareA.receive({ k: 'bye', from: 'remote/1', w: streamA });
		expect(containerA.classList.contains('mirror-live-hidden')).toBe(false);
		expect(sidebar.classList.contains('mirror-live-hidden')).toBe(true);
		shareB.receive({ k: 'bye', from: 'remote/2', w: streamB });
		expect(containerB.classList.contains('mirror-live-hidden')).toBe(false);
		expect(sidebar.classList.contains('mirror-live-hidden')).toBe(false);
		sidebar.remove();
	});

	it('tracks caret, focus, and contenteditable typing inside a nested iframe even when the outer document activeElement stays on body', () => {
		const outer = document.createElement('iframe');
		document.body.appendChild(outer);
		const pcDoc = outer.contentDocument!;
		pcDoc.body.innerHTML = '<iframe id="jetski"></iframe>';
		const nestedFrame = pcDoc.getElementById('jetski') as HTMLIFrameElement;
		const nestedDoc = nestedFrame.contentDocument!;
		nestedDoc.body.innerHTML = '<div id="composer" contenteditable="true" role="textbox"></div>';

		const sent: DownMessage[] = [];
		const host = document.createElement('div');
		document.body.appendChild(host);
		const copy = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined });
		const recorder = new DomRecorder(pcDoc, (ops, seq) => {
			const msg: DownMessage = { k: 'ops', to: '*', seq, ops };
			sent.push(msg);
			copy.receive(msg);
		});
		const replayer = new InputReplayer(recorder, pcDoc);
		copy.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });

		const composer = nestedDoc.getElementById('composer')!;
		const copyNested = copy.root!.querySelector('iframe')!.contentDocument!;
		const composerId = copy.idOf(copyNested.getElementById('composer')!)!;

		// Simulate an unfocused WKWebView where focusing inside the nested iframe sets
		// nestedDoc.activeElement while pcDoc.activeElement stays on pcDoc.body.
		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'down', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'up', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		Object.defineProperty(pcDoc, 'activeElement', { value: pcDoc.body, configurable: true });
		Object.defineProperty(nestedDoc, 'activeElement', { value: composer, configurable: true });
		recorder.flush();

		// Caret and focus still mirror into the nested copy document.
		expect(copyNested.querySelector('.mirror-caret')).not.toBeNull();
		expect(copyNested.getElementById('composer')!.classList.contains('mirror-focus')).toBe(true);

		// Typing into the contenteditable falls back cleanly when execCommand is unavailable.
		replayer.handle({ k: 'text', from: 'remote/1', v: 'hello' });
		recorder.flush();
		expect(composer.textContent).toBe('hello');
		expect(copyNested.getElementById('composer')!.textContent).toBe('hello');

		recorder.stop();
		copy.dispose();
		host.remove();
		outer.remove();
	});

	it('keeps typing, focus, and caret working inside a nested iframe even when WKWebView leaves BOTH outer and inner activeElement on body', () => {
		const outer = document.createElement('iframe');
		document.body.appendChild(outer);
		const pcDoc = outer.contentDocument!;
		pcDoc.body.innerHTML = '<iframe id="nested"></iframe>';
		const nestedFrame = pcDoc.getElementById('nested') as HTMLIFrameElement;
		const nestedDoc = nestedFrame.contentDocument!;
		nestedDoc.body.innerHTML = '<div id="composer" contenteditable="true" role="textbox"><p id="line"><br></p></div>';

		const host = document.createElement('div');
		document.body.appendChild(host);
		const copy = new MirrorViewer(host, 'remote/1', { appBase: 'https://p/main/', ggsBase: 'https://p/ggs/', resnap: () => undefined });
		const recorder = new DomRecorder(pcDoc, (ops, seq) => {
			copy.receive({ k: 'ops', to: '*', seq, ops });
		});
		const replayer = new InputReplayer(recorder, pcDoc);
		copy.receive({ k: 'snap', to: 'remote/1', ...recorder.snapshot() });

		const composer = nestedDoc.getElementById('composer')!;
		const line = nestedDoc.getElementById('line')!;
		// Emulate an unfocused / cross-origin WKWebView where focus() is a no-op and
		// activeElement stays pinned on body in both documents.
		Object.defineProperty(pcDoc, 'activeElement', { get: () => pcDoc.body, configurable: true });
		Object.defineProperty(nestedDoc, 'activeElement', { get: () => nestedDoc.body, configurable: true });
		let focusEvents = 0;
		let selectionChanges = 0;
		composer.addEventListener('focusin', () => { focusEvents += 1; });
		nestedDoc.addEventListener('selectionchange', () => { selectionChanges += 1; });

		const copyNested = copy.root!.querySelector('iframe')!.contentDocument!;
		const composerId = copy.idOf(copyNested.getElementById('composer')!)!;
		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'down', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'up', b: 0, m: 0, d: 1, i: composerId, fx: 0.5, fy: 0.5 });
		recorder.flush();

		expect(focusEvents).toBeGreaterThanOrEqual(1);
		expect(selectionChanges).toBeGreaterThanOrEqual(1);
		// Caret lands inside the block leaf (<p>), not after it on the root div.
		expect(nestedDoc.getSelection()?.anchorNode).toBe(line);
		expect(copyNested.querySelector('.mirror-caret')).not.toBeNull();
		expect(copyNested.getElementById('composer')!.classList.contains('mirror-focus')).toBe(true);

		// Typing still targets the composer even though activeElement stayed on body.
		replayer.handle({ k: 'text', from: 'remote/1', v: 'hi' });
		recorder.flush();
		expect(composer.textContent).toBe('hi');
		expect(copyNested.getElementById('composer')!.textContent).toBe('hi');

		recorder.stop();
		copy.dispose();
		host.remove();
		outer.remove();
	});

	it('still focuses an editable when mousedown calls preventDefault, while a non-editable toolbar button calling preventDefault does not steal focus', () => {
		document.body.innerHTML = '<div id="ed" contenteditable="true"></div><button id="btn">Bold</button>';
		const ed = document.getElementById('ed')!;
		const btn = document.getElementById('btn')!;
		ed.addEventListener('mousedown', (event) => event.preventDefault());
		btn.addEventListener('mousedown', (event) => event.preventDefault());

		const recorder = new DomRecorder(document, () => undefined);
		recorder.snapshot();
		const replayer = new InputReplayer(recorder, document);
		const edId = recorder.idOf(ed)!;
		const btnId = recorder.idOf(btn)!;

		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'down', b: 0, m: 0, d: 1, i: edId, fx: 0.5, fy: 0.5 });
		replayer.handle({ k: 'text', from: 'remote/1', v: 'abc' });
		expect(ed.textContent).toBe('abc');

		// Clicking a toolbar button that prevents mousedown keeps focus in the editable.
		replayer.handle({ k: 'ptr', from: 'remote/1', ev: 'down', b: 0, m: 0, d: 1, i: btnId, fx: 0.5, fy: 0.5 });
		replayer.handle({ k: 'text', from: 'remote/1', v: 'd' });
		expect(ed.textContent).toBe('abcd');

		recorder.stop();
	});

	it('allows native scrollbar dragging in embedded webview copies without calling preventDefault or sending synthetic pointer events', () => {
		const page = document.implementation.createHTMLDocument('remote');
		const copyDoc = document.implementation.createHTMLDocument('copy');
		copyDoc.body.innerHTML = '<div id="classic" style="overflow-y:auto">content</div><div id="overlay" style="overflow-y:auto">overlay</div>';
		const classic = copyDoc.getElementById('classic') as HTMLElement;
		const overlay = copyDoc.getElementById('overlay') as HTMLElement;

		// Classic / custom-width scrollbar: offsetWidth (200) > clientWidth (185).
		Object.defineProperty(classic, 'scrollHeight', { value: 1000, configurable: true });
		Object.defineProperty(classic, 'clientHeight', { value: 300, configurable: true });
		Object.defineProperty(classic, 'offsetWidth', { value: 200, configurable: true });
		Object.defineProperty(classic, 'clientWidth', { value: 185, configurable: true });
		Object.defineProperty(classic, 'clientLeft', { value: 0, configurable: true });
		classic.getBoundingClientRect = () => ({ left: 0, top: 0, right: 200, bottom: 300, width: 200, height: 300, x: 0, y: 0, toJSON: () => ({}) });

		// macOS overlay scrollbar: offsetWidth === clientWidth (200), hit lands within 16px of right edge.
		Object.defineProperty(overlay, 'scrollHeight', { value: 1000, configurable: true });
		Object.defineProperty(overlay, 'clientHeight', { value: 300, configurable: true });
		Object.defineProperty(overlay, 'offsetWidth', { value: 200, configurable: true });
		Object.defineProperty(overlay, 'clientWidth', { value: 200, configurable: true });
		overlay.getBoundingClientRect = () => ({ left: 0, top: 320, right: 200, bottom: 620, width: 200, height: 300, x: 0, y: 320, toJSON: () => ({}) });

		const sent: unknown[] = [];
		const input = new ViewerInput({ idOf: (n: Node) => (n === classic ? 1 : n === overlay ? 2 : undefined) } as unknown as MirrorViewer, (msg) => sent.push(msg), page, { embedded: true });
		input.attach(copyDoc);

		// Dragging classic scrollbar gutter (x=192 >= 185) is NOT prevented and sends no ptr events.
		const downClassic = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 192, clientY: 50 });
		classic.dispatchEvent(downClassic);
		expect(downClassic.defaultPrevented).toBe(false);
		classic.dispatchEvent(new MouseEvent('mousemove', { bubbles: true, cancelable: true, buttons: 1, clientX: 192, clientY: 140 }));
		const upClassic = new MouseEvent('mouseup', { bubbles: true, cancelable: true, button: 0, buttons: 0, clientX: 192, clientY: 140 });
		classic.dispatchEvent(upClassic);
		expect(upClassic.defaultPrevented).toBe(false);
		expect(sent).toHaveLength(0);

		// Dragging macOS overlay scrollbar edge (x=194, within 16px of right=200) is also allowed natively.
		const downOverlay = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 194, clientY: 360 });
		overlay.dispatchEvent(downOverlay);
		expect(downOverlay.defaultPrevented).toBe(false);
		overlay.dispatchEvent(new MouseEvent('mouseup', { bubbles: true, cancelable: true, button: 0, buttons: 0, clientX: 194, clientY: 420 }));
		expect(sent).toHaveLength(0);

		// Clicking inside content area (x=50) still prevents default and replays pointer events.
		const downContent = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 50, clientY: 50 });
		classic.dispatchEvent(downContent);
		expect(downContent.defaultPrevented).toBe(true);
		expect(sent).toHaveLength(1);
		expect(sent[0]).toMatchObject({ k: 'ptr', ev: 'down', i: 1 });

		input.dispose();
	});

	it('allows macOS overlay scrollbar dragging when mousedown lands on a descendant inside a scrollable container or document, while still replaying edge buttons and custom scrollbars', () => {
		const page = document.implementation.createHTMLDocument('remote');
		const copyDoc = document.implementation.createHTMLDocument('copy');
		copyDoc.body.innerHTML =
			'<div id="chat" style="overflow-y:auto"><div id="msg"><p id="text">hello</p></div><button id="edgeBtn">x</button><div id="customBar" role="scrollbar"></div></div>';
		const chat = copyDoc.getElementById('chat') as HTMLElement;
		const text = copyDoc.getElementById('text') as HTMLElement;
		const edgeBtn = copyDoc.getElementById('edgeBtn') as HTMLElement;
		const customBar = copyDoc.getElementById('customBar') as HTMLElement;

		// Scrollable ancestor with zero-width macOS overlay scrollbar; child covers full width.
		Object.defineProperty(chat, 'scrollHeight', { value: 1200, configurable: true });
		Object.defineProperty(chat, 'clientHeight', { value: 300, configurable: true });
		Object.defineProperty(chat, 'offsetWidth', { value: 300, configurable: true });
		Object.defineProperty(chat, 'clientWidth', { value: 300, configurable: true });
		chat.getBoundingClientRect = () => ({ left: 0, top: 0, right: 300, bottom: 300, width: 300, height: 300, x: 0, y: 0, toJSON: () => ({}) });
		text.getBoundingClientRect = () => ({ left: 0, top: 20, right: 300, bottom: 80, width: 300, height: 60, x: 0, y: 20, toJSON: () => ({}) });
		edgeBtn.getBoundingClientRect = () => ({ left: 280, top: 100, right: 298, bottom: 120, width: 18, height: 20, x: 280, y: 100, toJSON: () => ({}) });
		customBar.getBoundingClientRect = () => ({ left: 290, top: 0, right: 300, bottom: 300, width: 10, height: 300, x: 290, y: 0, toJSON: () => ({}) });

		const sent: unknown[] = [];
		const dragStates: boolean[] = [];
		const ids = new Map<Node, number>([[chat, 1], [text, 2], [edgeBtn, 3], [customBar, 4]]);
		const input = new ViewerInput(
			{ idOf: (n: Node) => ids.get(n), setNativeScrollDrag: (active: boolean) => dragStates.push(active) } as unknown as MirrorViewer,
			(msg) => sent.push(msg),
			page,
			{ embedded: true }
		);
		input.attach(copyDoc);

		// Clicking overlay scrollbar over a descendant <p> (x=294 within 16px of chat right=300)
		// is allowed natively — NOT prevented and sends no synthetic ptr events.
		const downDesc = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 294, clientY: 50 });
		text.dispatchEvent(downDesc);
		expect(downDesc.defaultPrevented).toBe(false);
		expect(dragStates).toEqual([true]);
		expect(sent).toHaveLength(0);
		text.dispatchEvent(new MouseEvent('mouseup', { bubbles: true, cancelable: true, button: 0, buttons: 0, clientX: 294, clientY: 120 }));
		expect(dragStates).toEqual([true, false]);

		// Clicking an interactive button near the right edge still replays pointer events to the PC.
		const downBtn = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 292, clientY: 110 });
		edgeBtn.dispatchEvent(downBtn);
		expect(downBtn.defaultPrevented).toBe(true);
		expect(sent.at(-1)).toMatchObject({ k: 'ptr', ev: 'down', i: 3 });

		// Dragging a custom [role="scrollbar"] near the right edge also replays to the PC.
		const downCustom = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, buttons: 1, clientX: 295, clientY: 160 });
		customBar.dispatchEvent(downCustom);
		expect(downCustom.defaultPrevented).toBe(true);
		expect(sent.at(-1)).toMatchObject({ k: 'ptr', ev: 'down', i: 4 });

		input.dispose();
	});

	it('forwards native range slider drags from remote ViewerInput to PC InputReplayer', () => {
		document.body.innerHTML = '<input id="r" type="range" min="0" max="100" value="20">';
		const pcRange = document.getElementById('r') as HTMLInputElement;
		const recorder = new DomRecorder(document, () => undefined);
		recorder.snapshot();
		const replayer = new InputReplayer(recorder, document);
		const rangeId = recorder.idOf(pcRange)!;

		const events: string[] = [];
		pcRange.addEventListener('input', () => events.push(`input:${pcRange.value}`));
		pcRange.addEventListener('change', () => events.push(`change:${pcRange.value}`));

		const page = document.implementation.createHTMLDocument('remote');
		const copyDoc = document.implementation.createHTMLDocument('copy');
		copyDoc.body.innerHTML = '<input id="r" type="range" min="0" max="100" value="20">';
		const copyRange = copyDoc.getElementById('r') as HTMLInputElement;
		const input = new ViewerInput(
			{ idOf: (n: Node) => (n === copyRange ? rangeId : undefined) } as unknown as MirrorViewer,
			(msg) => { replayer.handle({ from: 'remote/1', ...msg } as UpMessage); },
			page,
			{ embedded: true }
		);
		input.attach(copyDoc);

		// Native mousedown on range input is NOT prevented so the browser drags the thumb.
		const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, clientX: 50, clientY: 10 });
		copyRange.dispatchEvent(down);
		expect(down.defaultPrevented).toBe(false);

		copyRange.value = '75';
		copyRange.dispatchEvent(new Event('change', { bubbles: true }));
		expect(pcRange.value).toBe('75');
		expect(events).toEqual(['input:75', 'change:75']);

		input.dispose();
		recorder.stop();
	});

	it('replays touch drags on custom [role="slider"] controls as pointer down/move/up instead of swallowing them as scroll', () => {
		const page = document.implementation.createHTMLDocument('remote');
		const copyDoc = document.implementation.createHTMLDocument('copy');
		copyDoc.body.innerHTML = '<div id="track"><div id="thumb" role="slider" aria-valuenow="50"></div></div>';
		const track = copyDoc.getElementById('track') as HTMLElement;
		const thumb = copyDoc.getElementById('thumb') as HTMLElement;
		track.getBoundingClientRect = () => ({ left: 0, top: 0, right: 200, bottom: 20, width: 200, height: 20, x: 0, y: 0, toJSON: () => ({}) });
		thumb.getBoundingClientRect = () => ({ left: 90, top: 0, right: 110, bottom: 20, width: 20, height: 20, x: 90, y: 0, toJSON: () => ({}) });
		copyDoc.elementFromPoint = () => track;

		const sent: Array<{ k: string; ev?: string; i?: number; fx?: number }> = [];
		const input = new ViewerInput(
			{ idOf: (n: Node) => (n === track ? 10 : n === thumb ? 11 : undefined) } as unknown as MirrorViewer,
			(msg) => sent.push(msg as { k: string; ev?: string; i?: number; fx?: number }),
			page,
			{ embedded: true }
		);
		input.attach(copyDoc);

		const makeTouch = (type: string, clientX: number, clientY: number) => {
			const ev = new Event(type, { bubbles: true, cancelable: true }) as unknown as TouchEvent;
			Object.defineProperty(ev, 'touches', { value: type === 'touchend' ? [] : [{ clientX, clientY }] });
			return ev;
		};

		const start = makeTouch('touchstart', 100, 10);
		thumb.dispatchEvent(start);
		expect(start.defaultPrevented).toBe(true);

		const move = makeTouch('touchmove', 160, 10);
		thumb.dispatchEvent(move);
		expect(move.defaultPrevented).toBe(true);

		const end = makeTouch('touchend', 160, 10);
		thumb.dispatchEvent(end);
		expect(end.defaultPrevented).toBe(true);

		expect(sent.map((m) => `${m.k}:${m.ev}:${m.i}`)).toEqual(['ptr:down:11', 'ptr:move:10', 'ptr:up:10']);
		expect(sent[1].fx).toBeCloseTo(0.8);
		input.dispose();
	});
});
