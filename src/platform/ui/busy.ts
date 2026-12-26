// Shared async busy/progress primitives (Module 1): button spinners with double-click
// protection, ref-counted view progress bars, and state-driven busy tracking that
// survives DOM re-renders. Imports only `./dom` so `./codicon` can build on this module
// without creating an import cycle (ts-import-graph rule R5).

import { el } from './dom';

/** A thin indeterminate progress bar rendered at the top of a view or editor group.
 *  Ref-counted so overlapping async tasks keep the bar visible until all complete. */
export class ViewProgressBar {
	readonly el: HTMLElement;
	private activeCount = 0;

	constructor(extraClass = '') {
		this.el = el('div', extraClass ? `view-progress ${extraClass}` : 'view-progress');
		this.el.setAttribute('role', 'progressbar');
		this.el.setAttribute('aria-hidden', 'true');
	}

	get active(): boolean {
		return this.activeCount > 0;
	}

	/** Mark one async operation as started; returns an idempotent disposer. */
	begin(): () => void {
		this.activeCount += 1;
		this.sync();
		let done = false;
		return () => {
			if (done) return;
			done = true;
			this.activeCount = Math.max(0, this.activeCount - 1);
			this.sync();
		};
	}

	/** Track an async task against this progress bar, clearing it in `finally`. */
	async track<T>(fn: () => Promise<T>): Promise<T> {
		const end = this.begin();
		try {
			return await fn();
		} finally {
			end();
		}
	}

	private sync(): void {
		const running = this.activeCount > 0;
		this.el.classList.toggle('running', running);
		this.el.setAttribute('aria-hidden', running ? 'false' : 'true');
	}
}

export interface BusyButtonOptions {
	/** Optional text shown while busy (restored when idle). */
	busyLabel?: string;
	/** Override the restored disabled state instead of returning to pre-busy state. */
	keepDisabled?: boolean;
}

/** Toggle a button's busy spinner and disabled state, keeping any hover-only `.actions`
 *  strip visible while a button inside it is spinning. */
export function applyBusyState(button: HTMLButtonElement, busy: boolean, opts?: BusyButtonOptions): void {
	const iconEl = button.querySelector<HTMLElement>('.codicon');
	const labelEl = button.querySelector<HTMLElement>('.btn-label');
	if (busy) {
		if (!button.classList.contains('is-busy')) {
			button.dataset.idleDisabled = button.disabled ? '1' : '0';
			if (iconEl && button.dataset.idleIcon === undefined) {
				button.dataset.idleIcon = iconEl.className;
			}
			if (opts?.busyLabel !== undefined) {
				if (labelEl) {
					button.dataset.idleLabel = labelEl.textContent ?? '';
				} else if (button.dataset.idleLabel === undefined) {
					button.dataset.idleLabel = button.textContent ?? '';
				}
			}
		}
		button.classList.add('is-busy');
		button.setAttribute('aria-busy', 'true');
		button.disabled = true;
		if (iconEl) iconEl.className = 'codicon codicon-loading codicon-modifier-spin';
		if (opts?.busyLabel !== undefined) {
			if (labelEl) {
				labelEl.textContent = opts.busyLabel;
			} else if (!iconEl) {
				button.textContent = opts.busyLabel;
			} else {
				// Preserve the spinner icon node while replacing trailing label text.
				button.replaceChildren(iconEl, ` ${opts.busyLabel}`);
			}
		}
	} else {
		const wasBusy = button.classList.contains('is-busy');
		button.classList.remove('is-busy');
		button.removeAttribute('aria-busy');
		if (wasBusy) {
			if (opts?.keepDisabled !== undefined) {
				button.disabled = opts.keepDisabled;
			} else if (button.dataset.idleDisabled !== undefined) {
				button.disabled = button.dataset.idleDisabled === '1';
			}
			delete button.dataset.idleDisabled;
		}
		if (iconEl && button.dataset.idleIcon !== undefined) {
			iconEl.className = button.dataset.idleIcon;
			delete button.dataset.idleIcon;
		}
		if (button.dataset.idleLabel !== undefined) {
			const restored = button.dataset.idleLabel;
			delete button.dataset.idleLabel;
			if (labelEl) {
				labelEl.textContent = restored;
			} else if (!iconEl) {
				button.textContent = restored;
			} else {
				button.replaceChildren(iconEl, restored);
			}
		}
	}
	const strip = button.closest<HTMLElement>('.actions');
	if (strip) {
		strip.classList.toggle('has-busy', strip.querySelector('.is-busy') !== null);
	}
}

/** Run an async task while showing a spinner on `button` and preventing re-entrant clicks. */
export async function withBusyButton<T>(
	button: HTMLButtonElement | null | undefined,
	fn: () => Promise<T>,
	opts?: BusyButtonOptions
): Promise<T | undefined> {
	if (button && (button.classList.contains('is-busy') || button.disabled)) return undefined;
	if (button) applyBusyState(button, true, opts);
	try {
		return await fn();
	} finally {
		if (button) applyBusyState(button, false);
	}
}

/** State-driven busy key tracker for views that rebuild their DOM during async work.
 *  Attach `data-busy-key` to buttons and `data-busy-row` to rows, then call
 *  `syncContainer(root)` after renders and on tracker changes. */
export class BusyTracker {
	private readonly counts = new Map<string, number>();
	private readonly onChange?: () => void;

	constructor(onChange?: () => void) {
		this.onChange = onChange;
	}

	get size(): number {
		return this.counts.size;
	}

	begin(keys: string | readonly string[]): () => void {
		const list = typeof keys === 'string' ? [keys] : keys;
		if (list.length === 0) return () => undefined;
		for (const key of list) {
			this.counts.set(key, (this.counts.get(key) ?? 0) + 1);
		}
		this.onChange?.();
		let done = false;
		return () => {
			if (done) return;
			done = true;
			for (const key of list) {
				const next = (this.counts.get(key) ?? 1) - 1;
				if (next <= 0) this.counts.delete(key);
				else this.counts.set(key, next);
			}
			this.onChange?.();
		};
	}

	async track<T>(keys: string | readonly string[], fn: () => Promise<T>): Promise<T> {
		const end = this.begin(keys);
		try {
			return await fn();
		} finally {
			end();
		}
	}

	isBusy(key: string): boolean {
		return (this.counts.get(key) ?? 0) > 0;
	}

	hasAny(keys: readonly string[]): boolean {
		return keys.some((key) => this.isBusy(key));
	}

	hasPrefix(prefix: string): boolean {
		for (const key of this.counts.keys()) {
			if (key.startsWith(prefix)) return true;
		}
		return false;
	}

	/** Synchronize every `[data-busy-key]` button and `[data-busy-row]` element inside `root`. */
	syncContainer(root: ParentNode): void {
		for (const button of root.querySelectorAll<HTMLButtonElement>('button[data-busy-key]')) {
			const key = button.dataset.busyKey;
			if (!key) continue;
			const busy = this.isBusy(key);
			if (busy || button.classList.contains('is-busy')) {
				applyBusyState(button, busy);
			}
		}
		for (const row of root.querySelectorAll<HTMLElement>('[data-busy-row]')) {
			const key = row.dataset.busyRow;
			if (!key) continue;
			row.classList.toggle('busy', this.isBusy(key));
		}
	}
}
