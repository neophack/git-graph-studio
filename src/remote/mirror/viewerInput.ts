// The replica's input layer in the browser: what the viewer does on the copy becomes
// messages the PC replays (replay.ts). The copy itself never takes focus or edits —
// presses are swallowed, keys and text are read off one hidden text field (the "proxy"),
// which is also what a phone's soft keyboard types into: a tap on something editable
// focuses it inside the tap's own gesture, the only moment a mobile browser raises the
// keyboard. Touch has its own grammar: a tap is a click, a one-finger drag scrolls the
// PC (replayed as wheel deltas), a long press opens the context menu, two fingers are the
// browser's own pinch-zoom.
//
// Embedded in a remote workbench (a webview stream's fluid copy, webviewCopy.ts) the layer
// is a guest: it takes no focus until the copy is touched, scrolling stays the copy's own
// (wheel and drag scroll it natively), and the keys typed for the PC do not also reach the
// workbench's keybindings.

import { modsOf, type Spot, type UpPayload } from './protocol';
import type { MirrorViewer } from './viewer';

const TAP_SLOP = 8;
const LONG_PRESS_MS = 550;
const DOUBLE_TAP_MS = 320;
/** Mouse events this soon after a touch are the browser's compatibility copies. */
const TOUCH_ECHO_MS = 800;
const MOVE_EVERY_MS = 33;

type Send = (message: UpPayload) => void;

export interface ViewerInputOptions {
	/** A guest inside a remote workbench (see the file comment). */
	embedded?: boolean;
	/** Where the keyboard proxy lives (default: the page's body). */
	parent?: HTMLElement;
}

const EDITABLE = 'input, textarea, [contenteditable]:not([contenteditable="false"]), [role="textbox"], .cm-content, .xterm';
const NON_OVERLAY_CONTROL = 'button, a[href], select, label, summary, [role="button"], [role="link"], [role="menuitem"], [role="tab"], [role="option"]';
const SCROLLBAR_NON_CONTAINER = 'button, a[href], input, select, textarea, [role="button"], [role="slider"], [role="scrollbar"], [data-radix-scroll-area-scrollbar], [data-radix-scroll-area-thumb], [contenteditable]:not([contenteditable="false"])';
const OVERLAY_SCROLLBAR_EDGE_PX = 16;

/** Elements the page itself put into the copy — the transfer entries the mirror appends to a
 *  mirrored menu (explorerTransfer.ts). Their touches and clicks stay here, native: never
 *  prevented, never replayed onto the PC. */
function localTarget(target: EventTarget | null): boolean {
	return Boolean((target as Element | null)?.closest?.('[data-ggs-local]'));
}

function isNativeRange(target: EventTarget | null): HTMLInputElement | null {
	const el = target as Element | null;
	if (el?.nodeName === 'INPUT' && (el as HTMLInputElement).type === 'range') return el as HTMLInputElement;
	return null;
}

function hitsDocumentScrollbar(event: MouseEvent, doc: Document, allowOverlay: boolean): boolean {
	const win = doc.defaultView;
	if (!win) return false;
	const root = doc.documentElement;
	const scroller = doc.scrollingElement ?? root;
	const rtl = win.getComputedStyle(root).direction === 'rtl';
	if (root.clientWidth > 0 && win.innerWidth > root.clientWidth) {
		if (rtl ? event.clientX < win.innerWidth - root.clientWidth : event.clientX >= root.clientWidth) return true;
	}
	if (root.clientHeight > 0 && win.innerHeight > root.clientHeight && event.clientY >= root.clientHeight) return true;
	if (!allowOverlay) return false;
	if (scroller.scrollHeight > scroller.clientHeight + 1) {
		if (rtl ? event.clientX <= OVERLAY_SCROLLBAR_EDGE_PX : event.clientX >= win.innerWidth - OVERLAY_SCROLLBAR_EDGE_PX) return true;
	}
	if (scroller.scrollWidth > scroller.clientWidth + 1 && event.clientY >= win.innerHeight - OVERLAY_SCROLLBAR_EDGE_PX) return true;
	return false;
}

function hitsElementScrollbar(event: MouseEvent, el: HTMLElement, win: Window | null, allowOverlay: boolean): boolean {
	const rect = el.getBoundingClientRect();
	if (rect.width <= 0 || rect.height <= 0) return false;
	if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) return false;
	const canY = el.scrollHeight > el.clientHeight + 1;
	const canX = el.scrollWidth > el.clientWidth + 1;
	if (!canY && !canX) return false;
	const style = win?.getComputedStyle(el);
	const rtl = style?.direction === 'rtl';
	const borderLeft = parseFloat(style?.borderLeftWidth || '0') || 0;
	const borderRight = parseFloat(style?.borderRightWidth || '0') || 0;
	const borderTop = parseFloat(style?.borderTopWidth || '0') || 0;
	const borderBottom = parseFloat(style?.borderBottomWidth || '0') || 0;
	// Classic or ::-webkit-scrollbar with layout width/height.
	if (canY && el.offsetWidth - el.clientWidth > borderLeft + borderRight) {
		if (rtl ? event.clientX >= rect.left + borderLeft && event.clientX < rect.left + el.clientLeft
			: event.clientX >= rect.left + el.clientLeft + el.clientWidth && event.clientX <= rect.right - borderRight) {
			return true;
		}
	}
	if (canX && el.offsetHeight - el.clientHeight > borderTop + borderBottom && event.clientY >= rect.top + el.clientTop + el.clientHeight && event.clientY <= rect.bottom - borderBottom) {
		return true;
	}
	// Overlay scrollbar (macOS default): zero layout gutter, so the hit often lands on a
	// descendant sitting under the floating thumb as well as on the scroller itself.
	if (!allowOverlay) return false;
	const overflowY = style?.overflowY || el.style.overflowY;
	const overflowX = style?.overflowX || el.style.overflowX;
	if (canY && /auto|scroll|overlay/.test(overflowY)) {
		if (rtl ? event.clientX >= rect.left && event.clientX <= rect.left + OVERLAY_SCROLLBAR_EDGE_PX
			: event.clientX >= rect.right - OVERLAY_SCROLLBAR_EDGE_PX && event.clientX <= rect.right) {
			return true;
		}
	}
	if (canX && /auto|scroll|overlay/.test(overflowX) && event.clientY >= rect.bottom - OVERLAY_SCROLLBAR_EDGE_PX && event.clientY <= rect.bottom) {
		return true;
	}
	return false;
}

/** Whether a primary mouse press in a fluid embedded copy landed on a native scrollbar
 *  (classic/custom-width or macOS overlay, including when the overlay thumb floats over
 *  a descendant inside a scrollable container or document). Preventing default on that
 *  mousedown kills the browser's native thumb drag, while replaying synthetic pointer
 *  events to the PC never drives a native scrollbar there. */
function isNativeScrollbarHit(event: MouseEvent, doc: Document): boolean {
	if (event.button !== 0) return false;
	const target = event.target as Element | null;
	if (!target || target.nodeType !== 1) return false;
	const win = doc.defaultView;
	const allowOverlay = !target.closest(SCROLLBAR_NON_CONTAINER);
	for (let cur: Element | null = target; cur; cur = cur.parentElement) {
		if (cur === doc.documentElement || cur === doc.body) {
			if (hitsDocumentScrollbar(event, doc, allowOverlay)) return true;
			continue;
		}
		if (hitsElementScrollbar(event, cur as HTMLElement, win, allowOverlay)) return true;
	}
	return false;
}

function isEditableHit(hit: Element): boolean {
	if (hit.nodeName === 'INPUT') return !['button', 'checkbox', 'radio', 'range', 'file', 'submit', 'reset', 'color', 'image'].includes((hit as HTMLInputElement).type);
	return true;
}

function editableAt(el: Element | null, x?: number, y?: number): boolean {
	if (!el) return false;
	const hit = el.closest(EDITABLE);
	if (hit) return isEditableHit(hit);
	if (x === undefined || y === undefined || el.closest(NON_OVERLAY_CONTROL)) return false;
	let container: Element | null = el.parentElement;
	for (let depth = 0; container && depth < 3; depth += 1, container = container.parentElement) {
		for (const candidate of Array.from(container.querySelectorAll(EDITABLE))) {
			if (!isEditableHit(candidate)) continue;
			const rect = candidate.getBoundingClientRect();
			if (rect.width > 0 && rect.height > 0 && x >= rect.left - 4 && x <= rect.right + 4 && y >= rect.top - 4 && y <= rect.bottom + 4) return true;
		}
	}
	return false;
}

/** A special key travels as a key; plain characters travel as text (so keyboard layouts
 *  and IMEs compose them here, not on the PC). */
export function isSpecialKey(event: { key: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean }): boolean {
	if (event.key === 'Process' || event.key === 'Unidentified' || event.key === 'Dead') return false;
	if (event.key.length > 1) return !['Shift', 'Control', 'Alt', 'Meta', 'CapsLock'].includes(event.key);
	// Alt with a character is how some layouts type it — AltGr arrives as Ctrl+Alt on
	// Windows: that stays text.
	if (event.ctrlKey && event.altKey) return false;
	return event.ctrlKey || event.metaKey;
}

export class ViewerInput {
	private readonly proxy: HTMLTextAreaElement;
	private lastTouch = 0;
	private touch: { x: number; y: number; lastX: number; lastY: number; spot: Spot; target: Element; doc: Document; slider: boolean; moved: boolean; long: boolean; timer: ReturnType<typeof setTimeout> | null } | null = null;
	private nativeScrollDrag = false;
	private lastTap: { at: number; x: number; y: number } | null = null;
	private lastMove = 0;
	private pendingMove: (() => void) | null = null;
	private moveTimer: ReturnType<typeof setTimeout> | null = null;
	private wheelAcc: { spot: Spot; dx: number; dy: number; m: number } | null = null;
	private wheelTimer: ReturnType<typeof setTimeout> | null = null;
	private hoverId: number | undefined;
	private composing = false;
	private readonly coarse: boolean;
	private readonly embedded: boolean;
	private readonly pageView: Window | null;
	private readonly onHostRelease = (): void => {
		if (this.nativeScrollDrag) this.setNativeScrollDrag(false);
	};

	constructor(
		private readonly viewer: MirrorViewer,
		private readonly send: Send,
		page: Document,
		options: ViewerInputOptions = {}
	) {
		this.embedded = options.embedded === true;
		this.pageView = page.defaultView;
		this.coarse = typeof matchMedia === 'function' && (matchMedia('(pointer: coarse)').matches || matchMedia('(any-pointer: coarse)').matches);
		const proxy = page.createElement('textarea');
		proxy.className = 'mirror-proxy';
		proxy.setAttribute('autocapitalize', 'off');
		proxy.setAttribute('autocomplete', 'off');
		proxy.setAttribute('autocorrect', 'off');
		proxy.setAttribute('spellcheck', 'false');
		proxy.setAttribute('aria-hidden', 'true');
		(options.parent ?? page.body).appendChild(proxy);
		this.proxy = proxy;
		this.wireProxy();
		this.pageView?.addEventListener('mouseup', this.onHostRelease, true);
		this.pageView?.addEventListener('blur', this.onHostRelease);
		if (!this.coarse && !this.embedded) proxy.focus({ preventScroll: true });
	}

	private setNativeScrollDrag(active: boolean): void {
		if (this.nativeScrollDrag === active) return;
		this.nativeScrollDrag = active;
		this.viewer.setNativeScrollDrag?.(active);
	}

	dispose(): void {
		this.setNativeScrollDrag(false);
		this.pageView?.removeEventListener('mouseup', this.onHostRelease, true);
		this.pageView?.removeEventListener('blur', this.onHostRelease);
		this.cancelTouch();
		this.proxy.remove();
	}

	/** Raise the keyboard (the toolbar's keyboard button; a tap on an editable). */
	focusKeyboard(): void {
		this.proxy.focus({ preventScroll: true });
	}

	/** The mirrored caret moved (the viewer's `onCaret`): the proxy rides its position, so
	 *  an IME's candidate window anchors where the typing is — the hidden corner the proxy
	 *  otherwise sits in would decide it, and the candidates would never follow the input
	 *  (2026-10-13). `null` sends it back to its corner. */
	caretAt(point: { x: number; y: number; h: number } | null): void {
		const style = this.proxy.style;
		if (!point) {
			style.left = '';
			style.top = '';
			style.bottom = '';
			style.height = '';
			return;
		}
		style.left = `${Math.round(point.x)}px`;
		style.top = `${Math.round(point.y)}px`;
		style.bottom = 'auto';
		style.height = `${Math.max(18, Math.round(point.h))}px`;
	}

	private spot(event: { clientX: number; clientY: number; target: EventTarget | null }, doc: Document): Spot | null {
		let el: Node | null = event.target as Node | null;
		while (el && (el.nodeType !== 1 || this.viewer.idOf(el) === undefined)) el = el.parentNode;
		if (!el) return null;
		const target = el as Element;
		const id = this.viewer.idOf(target)!;
		const rect = target.getBoundingClientRect();
		const spot: Spot = {
			i: id,
			fx: rect.width > 0 ? (event.clientX - rect.left) / rect.width : 0.5,
			fy: rect.height > 0 ? (event.clientY - rect.top) / rect.height : 0.5
		};
		const caret = (doc as Document & { caretRangeFromPoint?: (x: number, y: number) => Range | null }).caretRangeFromPoint?.(event.clientX, event.clientY);
		const container = caret?.startContainer;
		if (container && container.nodeType === 3) {
			const ci = this.viewer.idOf(container);
			if (ci !== undefined) {
				spot.ci = ci;
				spot.co = caret!.startOffset;
			}
		}
		return spot;
	}

	/** Hook a document of the copy (the root, and every frame's document). */
	attach(doc: Document): void {
		const opts = { capture: true, passive: false } as const;
		const echo = () => Date.now() - this.lastTouch < TOUCH_ECHO_MS;
		doc.addEventListener('mousedown', (event) => {
			this.setNativeScrollDrag(false);
			if (localTarget(event.target)) return;
			const target = event.target as Element | null;
			if (target?.closest?.('select') || isNativeRange(target)) return;
			if (this.embedded && isNativeScrollbarHit(event, doc)) {
				this.setNativeScrollDrag(true);
				return;
			}
			event.preventDefault();
			if (echo()) return;
			const spot = this.spot(event, doc);
			if (spot) this.send({ k: 'ptr', ev: 'down', b: event.button, m: modsOf(event), d: event.detail, ...spot });
			if (!this.coarse) this.proxy.focus({ preventScroll: true });
		}, opts);
		doc.addEventListener('mousemove', (event) => {
			if (this.nativeScrollDrag) {
				if (event.buttons === 0) this.setNativeScrollDrag(false);
				return;
			}
			if (echo()) return;
			if (event.buttons === 0) return;
			this.throttleMove(() => {
				const spot = this.spot(event, doc);
				if (spot) this.send({ k: 'ptr', ev: 'move', b: 0, m: modsOf(event), d: 0, ...spot });
			});
		}, opts);
		let lastHoverAt = 0;
		doc.addEventListener('mouseover', (event) => {
			if (this.coarse || this.nativeScrollDrag || localTarget(event.target) || echo() || event.buttons !== 0) return;
			const now = Date.now();
			if (now - lastHoverAt < 100) return;
			const spot = this.spot(event, doc);
			if (!spot || spot.i === this.hoverId) return;
			lastHoverAt = now;
			this.hoverId = spot.i;
			this.send({ k: 'ptr', ev: 'hover', b: 0, m: modsOf(event), d: 0, ...spot });
		}, opts);
		doc.addEventListener('mouseup', (event) => {
			if (this.nativeScrollDrag) {
				this.setNativeScrollDrag(false);
				return;
			}
			if (localTarget(event.target)) return;
			const target = event.target as Element | null;
			if (target?.closest?.('select') || isNativeRange(target)) return;
			event.preventDefault();
			if (echo()) return;
			this.flushMove();
			const spot = this.spot(event, doc);
			if (spot) this.send({ k: 'ptr', ev: 'up', b: event.button, m: modsOf(event), d: event.detail, ...spot });
		}, opts);
		doc.addEventListener('contextmenu', (event) => {
			event.preventDefault();
			if (localTarget(event.target)) return;
			if (echo() || this.touch) return;
			const spot = this.spot(event, doc);
			if (spot) this.send({ k: 'ptr', ev: 'ctx', b: 2, m: modsOf(event), d: 1, ...spot });
		}, opts);
		doc.addEventListener('click', (event) => {
			if (localTarget(event.target)) return;
			const target = event.target as Element | null;
			if (target?.closest?.('select') || isNativeRange(target)) return;
			if (this.embedded && isNativeScrollbarHit(event, doc)) return;
			event.preventDefault();
		}, opts);
		doc.addEventListener('dblclick', (event) => event.preventDefault(), opts);
		doc.addEventListener('submit', (event) => event.preventDefault(), opts);
		doc.addEventListener('dragstart', (event) => event.preventDefault(), opts);
		doc.addEventListener('input', (event) => {
			const range = isNativeRange(event.target);
			if (!range) return;
			const id = this.viewer.idOf(range);
			if (id === undefined) return;
			this.throttleMove(() => this.send({ k: 'sel', i: id, v: range.value }));
		}, opts);
		doc.addEventListener('change', (event) => {
			const target = event.target as Element | null;
			const range = isNativeRange(target);
			if (target?.nodeName !== 'SELECT' && !range) return;
			if (range) this.flushMove();
			const id = this.viewer.idOf(target!);
			if (id !== undefined) this.send({ k: 'sel', i: id, v: (target as HTMLSelectElement | HTMLInputElement).value });
		}, opts);
		doc.addEventListener('wheel', (event) => {
			// Embedded: the copy scrolls itself.
			if (this.embedded) return;
			event.preventDefault();
			const spot = this.spot(event, doc);
			if (!spot) return;
			const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? this.viewer.root?.defaultView?.innerHeight ?? 600 : 1;
			this.queueWheel(spot, event.deltaX * unit, event.deltaY * unit, modsOf(event));
		}, opts);
		doc.addEventListener('touchstart', (event) => this.touchStart(event, doc), opts);
		doc.addEventListener('touchmove', (event) => this.touchMove(event), opts);
		doc.addEventListener('touchend', (event) => this.touchEnd(event), opts);
		doc.addEventListener('touchcancel', () => this.cancelTouch(), opts);
	}

	private throttleMove(run: () => void): void {
		this.pendingMove = run;
		const wait = MOVE_EVERY_MS - (Date.now() - this.lastMove);
		if (wait <= 0) {
			this.flushMove();
			return;
		}
		if (this.moveTimer === null) this.moveTimer = setTimeout(() => this.flushMove(), wait);
	}

	private flushMove(): void {
		if (this.moveTimer !== null) clearTimeout(this.moveTimer);
		this.moveTimer = null;
		const run = this.pendingMove;
		this.pendingMove = null;
		if (!run) return;
		this.lastMove = Date.now();
		run();
	}

	private queueWheel(spot: Spot, dx: number, dy: number, m: number): void {
		if (this.wheelAcc && this.wheelAcc.spot.i === spot.i) {
			this.wheelAcc.dx += dx;
			this.wheelAcc.dy += dy;
		} else {
			this.flushWheel();
			this.wheelAcc = { spot, dx, dy, m };
		}
		if (this.wheelTimer === null) this.wheelTimer = setTimeout(() => this.flushWheel(), MOVE_EVERY_MS);
	}

	private flushWheel(): void {
		if (this.wheelTimer !== null) clearTimeout(this.wheelTimer);
		this.wheelTimer = null;
		const acc = this.wheelAcc;
		this.wheelAcc = null;
		if (acc && (acc.dx || acc.dy)) this.send({ k: 'wheel', dx: Math.round(acc.dx), dy: Math.round(acc.dy), m: acc.m, ...acc.spot });
	}

	private touchStart(event: TouchEvent, doc: Document): void {
		this.lastTouch = Date.now();
		if (localTarget(event.target) || isNativeRange(event.target)) return;
		if (event.touches.length !== 1) {
			// Two fingers: the browser's pinch-zoom; whatever one finger began is off.
			this.cancelTouch();
			return;
		}
		const point = event.touches[0];
		const spot = this.spot({ clientX: point.clientX, clientY: point.clientY, target: event.target }, doc);
		if (!spot) return;
		const slider = Boolean((event.target as Element | null)?.closest?.('[role="slider"]'));
		const touch = { x: point.clientX, y: point.clientY, lastX: point.clientX, lastY: point.clientY, spot, target: event.target as Element, doc, slider, moved: false, long: false, timer: null as ReturnType<typeof setTimeout> | null };
		if (slider) {
			event.preventDefault();
			this.send({ k: 'ptr', ev: 'down', b: 0, m: 0, d: 1, ...spot });
		} else {
			touch.timer = setTimeout(() => {
				if (this.touch !== touch || touch.moved) return;
				touch.long = true;
				this.send({ k: 'ptr', ev: 'ctx', b: 2, m: 0, d: 1, ...spot });
			}, LONG_PRESS_MS);
		}
		this.touch = touch;
	}

	private touchMove(event: TouchEvent): void {
		this.lastTouch = Date.now();
		const touch = this.touch;
		if (!touch || event.touches.length !== 1) return;
		const point = event.touches[0];
		if (touch.slider) {
			event.preventDefault();
			touch.moved = true;
			touch.lastX = point.clientX;
			touch.lastY = point.clientY;
			const hit = touch.doc.elementFromPoint?.(point.clientX, point.clientY) ?? touch.target;
			const nextSpot = this.spot({ clientX: point.clientX, clientY: point.clientY, target: hit }, touch.doc);
			if (nextSpot) {
				touch.spot = nextSpot;
				this.throttleMove(() => this.send({ k: 'ptr', ev: 'move', b: 0, m: 0, d: 0, ...nextSpot }));
			}
			return;
		}
		if (!touch.moved && Math.hypot(point.clientX - touch.x, point.clientY - touch.y) < TAP_SLOP) return;
		touch.moved = true;
		if (touch.timer !== null) clearTimeout(touch.timer);
		// Embedded: the drag is the copy's own native scroll.
		if (this.embedded) return;
		event.preventDefault();
		const dx = touch.lastX - point.clientX;
		const dy = touch.lastY - point.clientY;
		touch.lastX = point.clientX;
		touch.lastY = point.clientY;
		this.queueWheel(touch.spot, dx, dy, 0);
	}

	private touchEnd(event: TouchEvent): void {
		this.lastTouch = Date.now();
		const touch = this.touch;
		this.touch = null;
		if (!touch) return;
		if (touch.timer !== null) clearTimeout(touch.timer);
		if (touch.slider) {
			event.preventDefault();
			this.flushMove();
			this.send({ k: 'ptr', ev: 'up', b: 0, m: 0, d: 1, ...touch.spot });
			return;
		}
		this.flushWheel();
		if (touch.moved || touch.long) {
			if (!this.embedded || touch.long) event.preventDefault();
			return;
		}
		if (touch.target?.closest?.('select')) return;
		event.preventDefault();
		const now = Date.now();
		const double = this.lastTap !== null && now - this.lastTap.at < DOUBLE_TAP_MS && Math.hypot(touch.x - this.lastTap.x, touch.y - this.lastTap.y) < 24;
		this.lastTap = double ? null : { at: now, x: touch.x, y: touch.y };
		const d = double ? 2 : 1;
		this.send({ k: 'ptr', ev: 'down', b: 0, m: 0, d, ...touch.spot });
		this.send({ k: 'ptr', ev: 'up', b: 0, m: 0, d, ...touch.spot });
		// Inside the tap's own gesture: the one moment a phone agrees to raise the keyboard.
		if (editableAt(touch.target, touch.x, touch.y)) this.proxy.focus({ preventScroll: true });
		else if (this.coarse) this.proxy.blur();
	}

	private cancelTouch(): void {
		if (this.touch?.timer) clearTimeout(this.touch.timer);
		if (this.touch?.slider) {
			this.flushMove();
			this.send({ k: 'ptr', ev: 'up', b: 0, m: 0, d: 1, ...this.touch.spot });
		}
		this.touch = null;
	}

	// ---- the keyboard ----

	private sendKey(key: string, code: string, m: number): void {
		this.send({ k: 'key', key, code, m });
	}


	private wireProxy(): void {
		const proxy = this.proxy;
		proxy.addEventListener('keydown', (event) => {
			// Keys typed into the copy are the PC page's, never the workbench's shortcuts.
			if (this.embedded) event.stopPropagation();
			if (event.isComposing || this.composing || event.keyCode === 229) return;
			const lower = event.key.toLowerCase();
			const command = event.ctrlKey || event.metaKey;
			// Paste reads THIS device's clipboard: the browser's paste event carries it.
			if (command && lower === 'v') return;
			if (!isSpecialKey(event)) return;
			event.preventDefault();
			if (command && (lower === 'c' || lower === 'x')) {
				this.send({ k: 'copy' });
				if (lower === 'x') this.sendKey('Backspace', 'Backspace', 0);
				return;
			}
			this.sendKey(event.key, event.code, modsOf(event));
		});
		proxy.addEventListener('beforeinput', (event) => {
			if (event.isComposing || this.composing) return;
			switch (event.inputType) {
				case 'insertText':
					event.preventDefault();
					if (event.data) this.send({ k: 'text', v: event.data });
					return;
				case 'insertLineBreak':
				case 'insertParagraph':
					event.preventDefault();
					this.sendKey('Enter', 'Enter', 0);
					return;
				case 'deleteContentBackward':
					event.preventDefault();
					this.sendKey('Backspace', 'Backspace', 0);
					return;
				case 'deleteContentForward':
					event.preventDefault();
					this.sendKey('Delete', 'Delete', 0);
					return;
			}
		});
		proxy.addEventListener('compositionstart', () => {
			this.composing = true;
		});
		proxy.addEventListener('compositionend', (event) => {
			this.composing = false;
			if (event.data) this.send({ k: 'text', v: event.data });
			setTimeout(() => {
				proxy.value = '';
			}, 0);
		});
		proxy.addEventListener('input', () => {
			// What slipped past beforeinput (an engine that cannot cancel it) still travels.
			if (this.composing) return;
			const text = proxy.value;
			proxy.value = '';
			if (text) this.send({ k: 'text', v: text });
		});
		proxy.addEventListener('paste', (event) => {
			event.preventDefault();
			const text = event.clipboardData?.getData('text/plain') ?? '';
			if (text) this.send({ k: 'text', v: text });
		});
	}
}
