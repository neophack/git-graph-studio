// VS Code flat dropdown list for native <select> elements.
// Native <select> popups on macOS WKWebView render as Cocoa vibrancy menus rather than
// VS Code's flat SelectBox list. Intercepting pointer/keyboard activation at the document
// level gives every <select> in the workbench VS Code's flat popup without changing any
// view's DOM structure, value bindings, or native 'change' listeners.

import { el, hideTopLayer, showTopLayer } from './dom';

interface OptionEntry {
	readonly option: HTMLOptionElement;
	readonly index: number;
	readonly row: HTMLElement;
}

interface ActiveDropdown {
	readonly select: HTMLSelectElement;
	readonly popup: HTMLElement;
	readonly entries: OptionEntry[];
	focusedIndex: number;
	typeBuffer: string;
	typeTimer: ReturnType<typeof setTimeout> | null;
	readonly cleanup: () => void;
}

function isCoarseTouchOnly(doc: Document): boolean {
	if (doc.documentElement.getAttribute('data-pointer') === 'coarse') return true;
	const win = doc.defaultView;
	if (!win?.matchMedia) return false;
	return win.matchMedia('(pointer: coarse)').matches && !win.matchMedia('(pointer: fine)').matches;
}

function isEnhanceableSelect(target: EventTarget | null): target is HTMLSelectElement {
	if (!(target instanceof HTMLSelectElement)) return false;
	if (target.disabled || target.multiple || target.size > 1) return false;
	if (target.hasAttribute('data-native-select')) return false;
	return target.options.length > 0;
}

/** Install a document-level VS Code flat dropdown handler for all native `<select>` elements.
 *  Returns a disposer that tears down listeners and closes any open dropdown. */
export function installVSCodeSelectDropdown(doc: Document = document): () => void {
	let active: ActiveDropdown | null = null;

	const close = (restoreFocus = false): void => {
		if (!active) return;
		const current = active;
		active = null;
		if (current.typeTimer !== null) clearTimeout(current.typeTimer);
		current.select.classList.remove('vscode-select-open');
		current.select.removeAttribute('aria-expanded');
		hideTopLayer(current.popup);
		current.popup.remove();
		current.cleanup();
		if (restoreFocus && current.select.isConnected) {
			current.select.focus();
		}
	};

	const setFocused = (state: ActiveDropdown, entryIdx: number): void => {
		if (entryIdx < 0 || entryIdx >= state.entries.length) return;
		if (state.entries[entryIdx].option.disabled) return;
		if (state.focusedIndex >= 0 && state.focusedIndex < state.entries.length) {
			state.entries[state.focusedIndex].row.classList.remove('focused');
		}
		state.focusedIndex = entryIdx;
		const row = state.entries[entryIdx].row;
		row.classList.add('focused');
		row.scrollIntoView?.({ block: 'nearest' });
	};

	const moveFocus = (state: ActiveDropdown, delta: 1 | -1): void => {
		let idx = state.focusedIndex;
		for (let step = 0; step < state.entries.length; step++) {
			idx += delta;
			if (idx < 0 || idx >= state.entries.length) return;
			if (!state.entries[idx].option.disabled) {
				setFocused(state, idx);
				return;
			}
		}
	};

	const moveEdge = (state: ActiveDropdown, fromStart: boolean): void => {
		const start = fromStart ? 0 : state.entries.length - 1;
		const step = fromStart ? 1 : -1;
		for (let i = start; i >= 0 && i < state.entries.length; i += step) {
			if (!state.entries[i].option.disabled) {
				setFocused(state, i);
				return;
			}
		}
	};

	const commit = (state: ActiveDropdown, entryIdx: number): void => {
		const entry = state.entries[entryIdx];
		if (!entry || entry.option.disabled) return;
		const { select } = state;
		const changed = select.selectedIndex !== entry.index;
		close(true);
		if (changed) {
			select.selectedIndex = entry.index;
			select.dispatchEvent(new Event('input', { bubbles: true }));
			select.dispatchEvent(new Event('change', { bubbles: true }));
		}
	};

	const open = (select: HTMLSelectElement): void => {
		if (active?.select === select) {
			close(true);
			return;
		}
		close(false);

		const popup = el('div', 'vscode-select-dropdown');
		popup.setAttribute('role', 'listbox');

		const entries: OptionEntry[] = [];
		const appendOption = (option: HTMLOptionElement): void => {
			if (option.hidden) return;
			const optIndex = option.index;
			const isSelected = optIndex === select.selectedIndex;
			const row = el('div', 'vscode-select-option', [option.textContent ?? option.label ?? '']);
			row.setAttribute('role', 'option');
			row.setAttribute('aria-selected', isSelected ? 'true' : 'false');
			if (option.disabled) {
				row.classList.add('disabled');
				row.setAttribute('aria-disabled', 'true');
			}
			if (isSelected) row.classList.add('selected');
			if (option.title) row.title = option.title;

			const entryIdx = entries.length;
			entries.push({ option, index: optIndex, row });

			row.addEventListener('mouseenter', () => {
				if (active && active.popup === popup && !option.disabled) {
					setFocused(active, entryIdx);
				}
			});
			row.addEventListener('mousedown', (event) => {
				event.preventDefault();
				event.stopPropagation();
			});
			row.addEventListener('click', (event) => {
				event.preventDefault();
				event.stopPropagation();
				if (active && active.popup === popup && !option.disabled) {
					commit(active, entryIdx);
				}
			});
			popup.appendChild(row);
		};

		for (const child of Array.from(select.children)) {
			if (child instanceof HTMLOptGroupElement) {
				if (child.hidden) continue;
				if (child.label) {
					popup.appendChild(el('div', 'vscode-select-group', [child.label]));
				}
				for (const opt of Array.from(child.children)) {
					if (opt instanceof HTMLOptionElement) appendOption(opt);
				}
			} else if (child instanceof HTMLOptionElement) {
				appendOption(child);
			}
		}

		if (entries.length === 0) return;

		const host = doc.getElementById('overlays') ?? doc.body;
		host.appendChild(popup);
		showTopLayer(popup);

		// Position flush against the select border (VS Code SelectBox geometry).
		const win = doc.defaultView ?? window;
		const rect = select.getBoundingClientRect();
		const viewportW = win.innerWidth || 1024;
		const viewportH = win.innerHeight || 768;
		const minWidth = Math.max(rect.width, 80);
		const maxWidth = Math.max(minWidth, Math.min(viewportW - 8, 360));
		popup.style.minWidth = `${minWidth}px`;
		popup.style.maxWidth = `${maxWidth}px`;

		const popupHeight = Math.min(popup.scrollHeight || entries.length * 22 + 2, 260);
		const spaceBelow = viewportH - rect.bottom - 4;
		const spaceAbove = rect.top - 4;
		const openAbove = spaceBelow < popupHeight && spaceAbove > spaceBelow;

		if (openAbove) {
			popup.classList.add('above');
			popup.style.maxHeight = `${Math.max(66, Math.min(260, spaceAbove))}px`;
			popup.style.bottom = `${Math.max(4, viewportH - rect.top - 1)}px`;
		} else {
			popup.style.maxHeight = `${Math.max(66, Math.min(260, spaceBelow))}px`;
			popup.style.top = `${Math.max(4, rect.bottom - 1)}px`;
		}

		const measuredWidth = popup.getBoundingClientRect().width || minWidth;
		const left = Math.max(4, Math.min(rect.left, viewportW - measuredWidth - 4));
		popup.style.left = `${left}px`;

		select.classList.add('vscode-select-open');
		select.setAttribute('aria-expanded', 'true');
		select.focus();

		const onOutsideMouseDown = (event: MouseEvent): void => {
			const target = event.target as Node | null;
			if (!target) return;
			if (popup.contains(target) || target === select || select.contains(target)) return;
			close(false);
		};
		const onScroll = (event: Event): void => {
			const target = event.target as Node | null;
			if (target && (target === popup || popup.contains(target))) return;
			close(false);
		};
		const onResizeOrBlur = (): void => close(false);
		const onKeyDown = (event: KeyboardEvent): void => {
			if (!active || active.popup !== popup) return;
			switch (event.key) {
				case 'ArrowDown':
					event.preventDefault();
					event.stopPropagation();
					moveFocus(active, 1);
					return;
				case 'ArrowUp':
					event.preventDefault();
					event.stopPropagation();
					moveFocus(active, -1);
					return;
				case 'Home':
					event.preventDefault();
					event.stopPropagation();
					moveEdge(active, true);
					return;
				case 'End':
					event.preventDefault();
					event.stopPropagation();
					moveEdge(active, false);
					return;
				case 'Enter':
				case ' ':
					event.preventDefault();
					event.stopPropagation();
					if (active.focusedIndex >= 0) commit(active, active.focusedIndex);
					else close(true);
					return;
				case 'Escape':
					event.preventDefault();
					event.stopPropagation();
					close(true);
					return;
				case 'Tab':
					close(false);
					return;
				default:
					if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
						event.preventDefault();
						event.stopPropagation();
						active.typeBuffer += event.key.toLowerCase();
						if (active.typeTimer !== null) clearTimeout(active.typeTimer);
						active.typeTimer = setTimeout(() => {
							if (active) active.typeBuffer = '';
						}, 500);
						const query = active.typeBuffer;
						const matchIdx = active.entries.findIndex(
							(e) => !e.option.disabled && (e.option.textContent ?? '').trim().toLowerCase().startsWith(query)
						);
						if (matchIdx >= 0) setFocused(active, matchIdx);
					}
			}
		};

		doc.addEventListener('mousedown', onOutsideMouseDown, true);
		doc.addEventListener('keydown', onKeyDown, true);
		doc.addEventListener('scroll', onScroll, true);
		win.addEventListener('resize', onResizeOrBlur);
		win.addEventListener('blur', onResizeOrBlur);

		active = {
			select,
			popup,
			entries,
			focusedIndex: -1,
			typeBuffer: '',
			typeTimer: null,
			cleanup: () => {
				doc.removeEventListener('mousedown', onOutsideMouseDown, true);
				doc.removeEventListener('keydown', onKeyDown, true);
				doc.removeEventListener('scroll', onScroll, true);
				win.removeEventListener('resize', onResizeOrBlur);
				win.removeEventListener('blur', onResizeOrBlur);
			}
		};

		const selectedEntryIdx = entries.findIndex((e) => e.index === select.selectedIndex && !e.option.disabled);
		if (selectedEntryIdx >= 0) {
			setFocused(active, selectedEntryIdx);
		} else {
			moveEdge(active, true);
		}
	};

	const onMouseDown = (event: MouseEvent): void => {
		if (event.button !== 0 || event.defaultPrevented) return;
		if (isCoarseTouchOnly(doc)) return;
		if (!isEnhanceableSelect(event.target)) return;
		event.preventDefault();
		open(event.target);
	};

	const onSelectKeyDown = (event: KeyboardEvent): void => {
		if (active || event.defaultPrevented) return;
		if (isCoarseTouchOnly(doc)) return;
		if (!isEnhanceableSelect(event.target)) return;
		if (event.key === ' ' || event.key === 'Enter' || event.key === 'ArrowDown' || event.key === 'ArrowUp') {
			event.preventDefault();
			event.stopPropagation();
			open(event.target);
		}
	};

	doc.addEventListener('mousedown', onMouseDown, true);
	doc.addEventListener('keydown', onSelectKeyDown, true);

	return () => {
		close(false);
		doc.removeEventListener('mousedown', onMouseDown, true);
		doc.removeEventListener('keydown', onSelectKeyDown, true);
	};
}
