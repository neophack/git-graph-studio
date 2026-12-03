// The CAN pages' responsive layer: the width watch that decides the wide dashboard from
// the narrow (phone) form, the coarse-pointer fact the touch row heights key on, the
// touch-drag scroller the raw trace browses with on a phone, and the bottom action sheet
// the narrow toolbar's ⋯ opens (2026-10-19, the owner's direction: rewrite the CAN pages
// to adapt to different screen sizes, support phone display, and carry the mobile.css
// design language git-graph-rs uses).
//
// The width is the VIEW's own, read off its root — not the window's: an editor group's
// pane is the space the page actually gets, and a split desktop column answers narrow
// exactly like the phone's editor page does. The cut is 600px, the same line the remote
// shell draws between phone and tablet (responsive.ts's classifier), so the two vocabularies
// agree about what "narrow" is. jsdom lays nothing out (width 0): it stays wide there,
// which is the layout every existing suite asserts.
//
// The mobile visual language is mobile.css's, restated over the VS Code theme variables
// the editor already carries: flat fills and hairlines instead of borders, capsule
// controls, a 52px app bar, 44px touch targets, bottom sheets, pressed states replacing
// hover, and 16px text inputs (iOS zooms smaller ones on focus). The tokens and the sheet
// chrome live in shell.css; this file owns the behaviour.

import { el, icon } from '../../platform/ui/index';
import { load as loadState, save as saveState } from '../../platform/state';
import { t } from '../../platform/i18n';

// The touch scroll and pointer-form-factor vocabulary moved to scroll/touch.ts (module
// 20's data table browses with the same helpers); re-exported here so the CAN pages'
// imports — and the tests' `setCanPointerOverride` — keep their paths.
export { attachTouchScroll, canCoarsePointer, setCanPointerOverride } from '../../scroll/touch';
import { canCoarsePointer } from '../../scroll/touch';

/** The width under which a CAN page renders its narrow (phone) form. */
export const CAN_COMPACT_CUT = 600;

/** The wide/narrow watch over one view root: `data-compact` (the CSS block's one key) and
 *  `data-pointer` (the touch row heights') are spelled on the root, and the change is
 *  published to the view so it can re-render what CSS cannot move (the chart viewBoxes,
 *  the toolbar's sheet membership). A real layout is required — width 0 (jsdom, a hidden
 *  pane mid-swap) is wide, never a flash of the narrow form. */
export class CanLayout {
	private compact = false;
	private readonly listeners = new Set<(compact: boolean) => void>();
	private readonly observer: ResizeObserver | null;

	constructor(private readonly root: HTMLElement, private readonly cut = CAN_COMPACT_CUT) {
		this.observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => this.check());
		this.observer?.observe(root);
		this.check();
	}

	get isCompact(): boolean {
		return this.compact;
	}

	/** Re-read the root's width and settle the form. Public because a scripted layout
	 *  (tests, an explicit relayout) has no resize event to ride. */
	check(): void {
		const width = this.root.getBoundingClientRect().width;
		const compact = width > 0 && width < this.cut;
		this.root.setAttribute('data-pointer', canCoarsePointer() ? 'coarse' : 'fine');
		if (compact === this.compact) return;
		this.compact = compact;
		this.root.toggleAttribute('data-compact', compact);
		for (const listener of this.listeners) listener(compact);
	}

	/** The form-factor change: the view re-renders its mode-shaped content. */
	onChange(listener: (compact: boolean) => void): () => void {
		this.listeners.add(listener);
		return () => this.listeners.delete(listener);
	}

	dispose(): void {
		this.observer?.disconnect();
		this.listeners.clear();
	}
}

/** One row of the bottom action sheet: a labelled control kept alive across opens (the
 *  toolbar's own select, moved in and out with the form), or a tap action with its icon
 *  and a check mark, or a divider between the groups. */
export type CanSheetItem =
	| { control: HTMLElement; label: string }
	| { action: () => void; label: string; iconName?: string; checked?: boolean }
	| { divider: true };

/** The bottom action sheet the narrow toolbar's ⋯ opens — mobile.css's context-menu
 *  pattern: a full scrim, a rounded sheet sliding up from the bottom edge (inset 8px,
 *  the safe area honoured), 50px rows with hairlines between them. Built into the view's
 *  own root, so it never escapes the editor pane it lives in; tapping the scrim closes. */
export class CanActionSheet {
	private readonly scrim: HTMLElement;
	private readonly panel: HTMLElement;
	private readonly title: HTMLElement;
	private readonly body: HTMLElement;
	private open_ = false;

	constructor(owner: HTMLElement) {
		this.title = el('div', 'can-sheet-title');
		this.body = el('div', 'can-sheet-body');
		this.panel = el('div', 'can-sheet', [el('div', 'can-sheet-grabber'), this.title, this.body]);
		this.panel.tabIndex = -1;
		this.scrim = el('div', 'can-sheet-scrim', [this.panel]);
		this.scrim.addEventListener('pointerdown', (event) => {
			if (event.target === this.scrim) this.close();
		});
		this.scrim.addEventListener('keydown', (event) => {
			if (event.key === 'Escape') {
				event.stopPropagation();
				this.close();
			}
		});
		this.scrim.hidden = true;
		owner.append(this.scrim);
	}

	get isOpen(): boolean {
		return this.open_;
	}

	/** Rebuild the sheet's rows and show it. A control row adopts the caller's node — the
	 *  node keeps its listeners and its state, wherever it currently lives. */
	open(title: string, items: CanSheetItem[]): void {
		this.title.textContent = title;
		const rows: HTMLElement[] = [];
		for (const item of items) {
			if ('divider' in item) {
				rows.push(el('div', 'can-sheet-divider'));
				continue;
			}
			if ('control' in item) {
				rows.push(el('div', 'can-sheet-row can-sheet-control', [el('span', 'can-sheet-label', [item.label]), item.control]));
				continue;
			}
			const row = el('div', 'can-sheet-row can-sheet-action', [
				item.iconName ? icon(item.iconName, 'can-sheet-icon') : el('span', 'can-sheet-icon'),
				el('span', 'can-sheet-label', [item.label]),
				item.checked ? icon('check', 'can-sheet-check') : el('span', 'can-sheet-check')
			]);
			row.setAttribute('role', 'button');
			row.setAttribute('tabindex', '0');
			row.addEventListener('click', () => {
				this.close();
				item.action();
			});
			rows.push(row);
		}
		this.body.replaceChildren(...rows);
		this.scrim.hidden = false;
		this.open_ = true;
		// The keyboard's Escape closes only if the event's path crosses the scrim — and a
		// sheet opened from the ⋯ button leaves the focus on the button, outside it. The
		// first row takes the focus (the panel itself when the sheet is controls only).
		const first = this.body.querySelector<HTMLElement>('.can-sheet-action');
		(first ?? this.panel).focus({ preventScroll: true });
	}

	close(): void {
		if (!this.open_) return;
		this.open_ = false;
		this.scrim.hidden = true;
	}

	dispose(): void {
		this.close();
		this.scrim.remove();
	}
}

/** The ⋯ the narrow toolbar carries in place of its wide actions (mobile.css's app-bar
 *  overflow): a 44px round target; what it opens is the caller's sheet, so the view owns
 *  which controls and actions the narrow form offers. Hidden by the CSS while wide. */
export function canMoreButton(onOpen: () => void): HTMLButtonElement {
	const button = el('button', 'button secondary can-more', [icon('ellipsis')]) as HTMLButtonElement;
	button.title = t('can.more');
	button.setAttribute('aria-label', t('can.more'));
	button.addEventListener('click', onOpen);
	return button;
}

export interface CanColumnResizeSpec {
	/** Element receiving the CSS custom property (e.g. view root or table container). */
	host: HTMLElement;
	/** Header row whose direct children are the column header cells. */
	header: HTMLElement;
	/** CSS custom property name, e.g. `--can-raw-cols`. */
	cssVar: string;
	/** Persistence key in `platform/state`, e.g. `canRaw.cols`. */
	storageKey: string;
	/** Default pixel width per column (`null` keeps `autoTrack` until explicitly resized). */
	defaults: (number | null)[];
	/** Minimum pixel width per column (or a single floor applied to all columns). */
	minWidths?: number | number[];
	/** CSS track used for `null` entries (defaults to `max-content`). */
	autoTrack?: string;
	/** Optional predicate marking columns currently hidden via `display: none` so their
	 *  tracks are omitted from `cssVar` when applying custom widths. */
	isColumnHidden?: (index: number) => boolean;
}

/** Attaches drag-to-resize handles to every column header cell in a CSS-grid CAN table.
 *  Dragging updates `cssVar` on `host` live and persists the widths to `storageKey`;
 *  double-clicking any handle resets that column (or clears the override when all match
 *  defaults). */
export function attachCanColumnResizers(spec: CanColumnResizeSpec): { refresh(): void } {
	const cells = Array.from(spec.header.children) as HTMLElement[];
	const count = spec.defaults.length;
	if (cells.length !== count) return { refresh: () => undefined };
	const autoTrack = spec.autoTrack ?? 'max-content';
	const minAt = (index: number): number =>
		Array.isArray(spec.minWidths) ? (spec.minWidths[index] ?? 24) : (spec.minWidths ?? 24);

	const saved = loadState<(number | null)[] | null>(spec.storageKey, null);
	let widths: (number | null)[] | null =
		Array.isArray(saved) && saved.length === count && saved.every((v) => v === null || (typeof v === 'number' && Number.isFinite(v) && v > 0))
			? [...saved]
			: null;

	const isDefault = (arr: (number | null)[]): boolean =>
		arr.every((v, idx) => v === spec.defaults[idx]);

	const apply = (): void => {
		if (!widths || isDefault(widths)) {
			spec.host.style.removeProperty(spec.cssVar);
			return;
		}
		const tracks = widths
			.filter((_, idx) => !spec.isColumnHidden?.(idx))
			.map((w) => (w === null ? autoTrack : `${Math.round(w)}px`))
			.join(' ');
		spec.host.style.setProperty(spec.cssVar, tracks);
	};

	const persist = (): void => {
		if (!widths || isDefault(widths)) {
			widths = null;
			spec.host.style.removeProperty(spec.cssVar);
			saveState(spec.storageKey, null);
		} else {
			saveState(spec.storageKey, widths);
		}
	};

	apply();

	cells.forEach((cell, index) => {
		cell.classList.add('can-col-resizable');
		const handle = el('span', 'can-col-resizer');
		handle.dataset.col = String(index);
		handle.title = t('can.sash.title');
		handle.addEventListener('click', (event) => event.stopPropagation());
		handle.addEventListener('dblclick', (event) => {
			event.preventDefault();
			event.stopPropagation();
			if (!widths) return;
			widths[index] = spec.defaults[index] ?? null;
			apply();
			persist();
		});
		handle.addEventListener('mousedown', (event) => {
			if (event.button !== 0) return;
			event.preventDefault();
			event.stopPropagation();
			if (!widths) {
				widths = spec.defaults.map((def, col) => {
					if (def !== null) {
						const measured = cells[col]!.getBoundingClientRect().width;
						return measured > 0 ? Math.round(measured) : def;
					}
					if (col !== index) return null;
					const measured = cells[col]!.getBoundingClientRect().width;
					return measured > 0 ? Math.round(measured) : 180;
				});
			} else if (widths[index] === null) {
				const measured = cell.getBoundingClientRect().width;
				widths[index] = measured > 0 ? Math.round(measured) : (spec.defaults[index] ?? 180);
			}
			const originX = event.clientX;
			const startWidth = widths[index] ?? Math.max(minAt(index), Math.round(cell.getBoundingClientRect().width) || 180);
			const floor = minAt(index);
			handle.classList.add('active');
			document.body.classList.add('resizing');
			const onMove = (moveEvent: MouseEvent): void => {
				if (!widths) return;
				widths[index] = Math.max(floor, Math.round(startWidth + (moveEvent.clientX - originX)));
				apply();
			};
			const onUp = (): void => {
				document.removeEventListener('mousemove', onMove);
				document.removeEventListener('mouseup', onUp);
				handle.classList.remove('active');
				document.body.classList.remove('resizing');
				persist();
			};
			document.addEventListener('mousemove', onMove);
			document.addEventListener('mouseup', onUp);
		});
		cell.appendChild(handle);
	});
	return { refresh: apply };
}
