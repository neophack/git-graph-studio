import type { EditorView } from '@codemirror/view';
import { toggleBookmark } from './bookmarks';
import { samePath, contextUri, menuEntriesFor, menuSection, resolvedMenuEntries, resourceContext, titleActionButton } from '../extensions';
import { t, trText } from '../../platform/i18n';
import { basename, el, icon, notify, relativeTo, showContextMenu, showMenuBelow, type MenuEntry } from '../../platform/ui/index';
import { fileIconColor, isCanLog } from '../../platform/fileIcons';
import { hook } from '../../platform/hooks';
import { appNewInstance } from '../../platform/ipc/app';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { openPath, revealItemInDir } from '@tauri-apps/plugin-opener';
import type { EditorGroup } from './group';
import { editorState } from './editorState';
import type { Editor, NavEntry } from './inputs';
import { inputId } from './inputs';


/** One stop in the back/forward navigation history: an editor (by input, so a closed file can
 *  be reopened on the way back) at the position the cursor last had there. */


/** The tab being dragged between editor groups: filled on `dragstart`, consumed on drop. */
export const tabDrag: { editor: Editor | null; groupId: number | null } = { editor: null, groupId: null };

/** A held-Ctrl MRU walk in progress: the group it walks, the frozen use-order it walks
 *  through (the live `mru` keeps reordering as every previewed editor activates), and the
 *  index of the editor being previewed. One walk at a time — a second Ctrl+Tab walk in
 *  another group replaces it. */
interface MruWalk {
	group: EditorGroup;
	order: Editor[];
	index: number;
	/** The listeners that end the walk, unhooked on end. */
	stop: () => void;
}
let mruWalk: MruWalk | null = null;

/** End the walk: only the listeners go. The live mru needs no commit — every previewed
 *  editor activated along the way already fronted itself in `activate`, so the list reads
 *  exactly as if the previews had been ordinary uses (VS Code commits the walk's order the
 *  same way when the modifier comes up on the last previewed editor). */
function endMruWalk(): void {
	const walk = mruWalk;
	if (!walk) return;
	mruWalk = null;
	walk.stop();
}

/** The listeners one walk rides: the modifier coming up ends the preview, any other key or
 *  a mouse press abandons it before that key does its own work, and losing the window ends
 *  it too (the keyup may never arrive). */
function startMruWalk(group: EditorGroup, order: Editor[], index: number): MruWalk {
	const onKey = (event: KeyboardEvent): void => {
		if (event.type === 'keyup') {
			if (event.key === 'Control' || event.key === 'Meta') endMruWalk();
			return;
		}
		// The walk's own chord (Ctrl+Tab / Ctrl+Shift+Tab, either Ctrl spelling) continues
		// it; anything else ends it in place.
		if (!((event.ctrlKey || event.metaKey) && event.key === 'Tab')) endMruWalk();
	};
	const onMouseDown = (): void => endMruWalk();
	const onBlur = (): void => endMruWalk();
	const walk: MruWalk = {
		group,
		order,
		index,
		stop: () => {
			document.removeEventListener('keydown', onKey, true);
			document.removeEventListener('keyup', onKey, true);
			document.removeEventListener('mousedown', onMouseDown, true);
			window.removeEventListener('blur', onBlur);
		}
	};
	document.addEventListener('keydown', onKey, true);
	document.addEventListener('keyup', onKey, true);
	document.addEventListener('mousedown', onMouseDown, true);
	window.addEventListener('blur', onBlur);
	mruWalk = walk;
	return walk;
}


/** The desktop vs the browser shell: the remote workbench's marker (boot.ts sets it before
 *  main.ts loads) — the same gate the Explorer's row menu applies to its desktop-only rows. */
function remoteShell(): boolean {
	return typeof document !== 'undefined' && document.documentElement.hasAttribute('data-remote-shell');
}

/** The tabs concern of EditorGroup — assigned onto the prototype by the module facade. */
export const tabsMethods: ThisType<EditorGroup> = {
	add(editor: Editor, activate = true, intent?: number): void {
		// A parallel open of the same target passed the "already open" check while this one
		// was still awaiting its reads: the tab that landed first wins, and the latecomer's
		// views are released unshown instead of duplicating the tab.
		const duplicate = this.open.find((e) => e.id === editor.id);
		if (duplicate) {
			editor.view?.destroy();
			editor.merge?.destroy();
			editor.diffObserver?.disconnect();
			editor.fast?.dispose();
			editor.onClose?.();
			if (activate && this.holdsIntent(intent)) this.activate(duplicate);
			return;
		}
		this.open.push(editor);
		this.editors.appendChild(editor.pane);
		if (activate && this.holdsIntent(intent)) {
			this.activate(editor);
		} else {
			// An inactive open keeps whatever is showing (the session restore opens in
			// parallel and activates its pick afterwards); the pane waits hidden. A stale
			// open behaves the same: the tab joins the bar, the user's last pick stays up.
			editor.pane.hidden = true;
			this.update();
		}
	},

	activate(editor: Editor): void {
		// A fresh activation revokes every in-flight open's right to activate (its ticket is
		// no longer the newest): the editor the user just chose keeps the view.
		this.openIntent++;
		if (!this.navigating) {
			// Leaving an editor updates its history stop with the position the cursor reached;
			// arriving at a different editor starts a new stop (dropping any forward stops).
			const leaving = this.active;
			if (leaving && leaving !== editor && this.navIndex >= 0 && this.navHistory[this.navIndex]!.input === leaving.input) {
				this.navHistory[this.navIndex] = this.navEntryOf(leaving);
			}
			if (!leaving || leaving.input !== editor.input) this.pushNav(editor);
		}
		this.active = editor;
		// The phone's page stack (src/remote/nav.ts): an editor shown beneath the full-screen
		// side view (or the full-screen terminal page) navigates to it — tapping a file in the
		// explorer is "open this file", and with one column the file only becomes visible once
		// the page above it closes.
		hook('navigation').revealEditorPage();
		const mruIndex = this.mru.indexOf(editor);
		if (mruIndex !== -1) this.mru.splice(mruIndex, 1);
		this.mru.unshift(editor);
		this.onFocus?.();
		for (const other of this.open) other.pane.hidden = other !== editor;
		this.update();
		editor.view?.focus();
		editor.view?.requestMeasure();
		this.tabs.querySelector<HTMLElement>('.tab.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
	},

	activateLast(): void {
		const last = this.open[this.open.length - 1];
		if (last) this.activate(last);
	},

	activateNext(direction: 1 | -1): void {
		if (!this.active || this.open.length < 2) return;
		const index = this.open.indexOf(this.active);
		this.activate(this.open[(index + direction + this.open.length) % this.open.length]!);
	},

	/** Ctrl+Tab / Ctrl+Shift+Tab: the most-recently-used walk. The first press activates the
	 *  editor used just before the current one (Ctrl+Shift+Tab: the least recent one), and
	 *  every repeat while the walk is live steps further along a use-order frozen at the
	 *  walk's start — OS key auto-repeat delivers plain repeated keydowns, so the walk is
	 *  per-press. The walk ends when the modifier comes up, on any other key or click, or
	 *  when the window loses focus. Within-group: the mru the tabs maintain is one group's. */
	cycleMru(direction: 1 | -1): void {
		if (mruWalk && mruWalk.group !== this) endMruWalk();
		let walk = mruWalk;
		if (!walk) {
			const order = this.mru.filter((candidate) => this.open.includes(candidate));
			if (order.length < 2) return;
			walk = startMruWalk(this, order, direction === -1 ? 1 : order.length - 1);
		} else {
			const count = walk.order.length;
			const step = direction === -1 ? 1 : -1;
			// Walk past entries closed while the walk was live; a fully closed walk stops.
			for (let tries = 0; tries < count; tries++) {
				walk.index = (walk.index + step + count) % count;
				if (this.open.includes(walk.order[walk.index]!)) break;
			}
		}
		const editor = walk.order[walk.index]!;
		if (this.open.includes(editor)) this.activate(editor);
		else endMruWalk();
	},

	activateSuccessor(editor: Editor, index: number): void {
		if (this.active !== editor) {
			this.update();
			return;
		}
		const next = this.mru.find((candidate) => this.open.includes(candidate)) ?? this.open[Math.min(index, this.open.length - 1)];
		if (next) {
			this.activate(next);
		} else {
			this.active = null;
			this.update();
		}
	},

	activateById(id: string): void {
		const editor = this.open.find((e) => e.id === id);
		if (editor) this.activate(editor);
	},

	moveOut(editor: Editor): Editor | null {
		const index = this.open.indexOf(editor);
		if (index === -1) return null;
		this.open.splice(index, 1);
		this.forget(editor);
		this.activateSuccessor(editor, index);
		return editor;
	},

	moveIn(editor: Editor): void {
		if (this.open.includes(editor)) return;
		this.open.push(editor);
		this.editors.appendChild(editor.pane);
		editor.pane.hidden = false;
		this.activate(editor);
	},

	forget(editor: Editor): void {
		const mruIndex = this.mru.indexOf(editor);
		if (mruIndex !== -1) this.mru.splice(mruIndex, 1);
	},

	renameById(id: string, title: string): boolean {
		const editor = this.open.find((e) => e.id === id);
		if (!editor || editor.label === title) return false;
		editor.label = title;
		if (editor.input.kind === 'extpage') editor.input.title = title;
		this.update();
		return true;
	},

	setIconSrc(id: string, iconSrc: string): boolean {
		const editor = this.open.find((e) => e.id === id);
		if (!editor) return false;
		editor.iconSrc = iconSrc;
		this.update();
		return true;
	},

	findEditor(id: string): Editor | null {
		return this.open.find((e) => e.id === id) ?? null;
	},

	hasEditor(id: string): boolean {
		return this.open.some((e) => e.id === id);
	},

	editorForPath(path: string): Editor | null {
		return this.open.find((candidate) => (candidate.input.kind === 'file' || candidate.input.kind === 'canlog') && samePath(candidate.input.path, path)) ?? null;
	},

	fileViewFor(path: string): EditorView | null {
		return this.open.find((candidate) => candidate.input.kind === 'file' && samePath(candidate.input.path, path))?.view ?? null;
	},

	renderTabs(): void {
		this.tabs.innerHTML = '';
		// Two open files with the same name are told apart by their folder, as VS Code does.
		const names = new Map<string, number>();
		for (const editor of this.open) names.set(editor.label, (names.get(editor.label) ?? 0) + 1);
		for (const editor of this.open) {
			const tab = el('div', 'tab' + (editor === this.active ? ' active' : '') + (editor.dirty ? ' dirty' : '') + (editor.pinned ? ' pinned' : ''));
			tab.setAttribute('role', 'tab');
			tab.setAttribute('aria-selected', editor === this.active ? 'true' : 'false');
			// What the tab holds, for shells that mirror the strip (the remote phone's page
			// model tells an extension's own page from a file by these).
			tab.dataset.kind = editor.input.kind;
			if (editor.input.kind === 'extpage' || editor.input.kind === 'extdetail') tab.dataset.ext = editor.input.extId;
			tab.title = editor.input.kind === 'file' ? editor.input.path : trText(editor.label);
			const iconElement = el('span', 'icon');
			if (editor.iconSrc) {
				const image = el('img');
				image.src = editor.iconSrc;
				image.alt = '';
				iconElement.appendChild(image);
			} else {
				const glyph = icon(editor.iconClass ?? 'file');
				if (editor.input.kind === 'file') glyph.style.color = fileIconColor(editor.label) ?? '';
				iconElement.appendChild(glyph);
			}
			tab.appendChild(iconElement);
			tab.appendChild(el('span', 'label', [trText(editor.label)]));
			if (editor.input.kind === 'file' && (names.get(editor.label) ?? 0) > 1) {
				const folder = basename(editor.input.path.slice(0, editor.input.path.length - editor.label.length - 1));
				if (folder) tab.appendChild(el('span', 'description', [folder]));
			}
			// A pinned tab carries the pin marker instead of the close button — the click
			// unhooks it, the close never shows (VS Code's pinned editor). An unpinned one is
			// the close button as always, dirty dot included.
			if (editor.pinned) {
				const pin = el('span', 'pin', [icon('pinned')]);
				pin.title = trText('Unpin');
				pin.addEventListener('click', (event) => {
					event.stopPropagation();
					this.togglePin(editor);
				});
				tab.appendChild(pin);
			} else {
				const close = el('span', 'close', [icon('close'), icon('circle-filled')]);
				close.title = trText('Close');
				close.addEventListener('click', (event) => {
					event.stopPropagation();
					void this.close(editor);
				});
				tab.appendChild(close);
			}
			tab.addEventListener('click', () => this.activate(editor));
			// Double-clicking a tab pins it, as VS Code's doubleClickTabToPin does (a double
			// click on the pinned/close marker itself is that button's own click, not a pin).
			tab.addEventListener('dblclick', (event) => {
				if ((event.target as HTMLElement).closest('.close, .pin')) return;
				this.togglePin(editor);
			});
			// Tabs drag into other editor groups (M3 3.1): the payload travels in a module-level
			// slot, because DataTransfer's custom types are not readable during dragover.
			tab.draggable = true;
			tab.addEventListener('dragstart', (event) => {
				tabDrag.editor = editor;
				tabDrag.groupId = this.groupId;
				event.dataTransfer?.setData('text/plain', editor.id);
			});
			tab.addEventListener('dragover', (event) => {
				if (!tabDrag.editor || tabDrag.groupId !== this.groupId || tabDrag.editor === editor) return;
				// Respect VS Code's pinned boundary: pinned tabs reorder among pinned, unpinned among unpinned.
				if (Boolean(tabDrag.editor.pinned) !== Boolean(editor.pinned)) return;
				event.preventDefault();
				event.stopPropagation();
				const rect = tab.getBoundingClientRect();
				const before = rect.width <= 0 || event.clientX < rect.left + rect.width / 2;
				tab.classList.toggle('drop-before', before);
				tab.classList.toggle('drop-after', !before);
			});
			tab.addEventListener('dragleave', () => {
				tab.classList.remove('drop-before', 'drop-after');
			});
			tab.addEventListener('drop', (event) => {
				tab.classList.remove('drop-before', 'drop-after');
				if (!tabDrag.editor || tabDrag.groupId !== this.groupId || tabDrag.editor === editor) return;
				if (Boolean(tabDrag.editor.pinned) !== Boolean(editor.pinned)) return;
				event.preventDefault();
				event.stopPropagation();
				const dragged = tabDrag.editor;
				tabDrag.editor = null;
				tabDrag.groupId = null;
				const fromIndex = this.open.indexOf(dragged);
				const targetIndex = this.open.indexOf(editor);
				if (fromIndex === -1 || targetIndex === -1) return;
				const rect = tab.getBoundingClientRect();
				const before = rect.width <= 0 || event.clientX < rect.left + rect.width / 2;
				this.open.splice(fromIndex, 1);
				let insertAt = this.open.indexOf(editor);
				if (!before) insertAt += 1;
				this.open.splice(insertAt, 0, dragged);
				this.renderTabs();
				this.onTabsChange?.();
			});
			tab.addEventListener('dragend', () => {
				tabDrag.editor = null;
				tabDrag.groupId = null;
				for (const node of this.tabs.querySelectorAll('.tab.drop-before, .tab.drop-after')) {
					node.classList.remove('drop-before', 'drop-after');
				}
			});
			tab.addEventListener('auxclick', (event) => {
				// Middle-click closes; a pinned tab is sticky, as in VS Code.
				if (event.button === 1 && !editor.pinned) void this.close(editor);
			});
			tab.addEventListener('contextmenu', (event) => {
				event.preventDefault();
				showContextMenu(event.clientX, event.clientY, this.tabMenu(editor));
			});
			this.tabs.appendChild(tab);
		}
		// The tab strip's one action cluster at its right edge. A Markdown file's preview
		// button (VS Code shows it there) sits beside the extensions' `editor/title` actions
		// for the active file: the `navigation` group as buttons (the manifest's own icon —
		// codicon or package image — else the title), the rest behind "…", each run with the
		// file's Uri as VS Code passes it. One container, never one per source:
		// `tab-actions` centers itself with `margin-left: auto`, and two of them split the
		// strip's free space between themselves — the Markdown button marooned mid-strip,
		// apart from the title actions it belongs beside.
		const active = this.active;
		const actions: HTMLElement[] = [];
		if (active?.input.kind === 'file' && /\.(md|markdown)$/i.test(active.input.path)) {
			const button = el('button', 'markdown-preview-button', [icon('open-preview')]);
			button.title = 'Open Preview to the Side (Ctrl+K V)';
			button.addEventListener('click', (event) => {
				event.stopPropagation();
				this.onOpenPreviewToSide?.(active.input.kind === 'file' ? active.input.path : '');
			});
			actions.push(button);
		}
		// A Python file's run button, VS Code's Run Python File: the terminal opens with the
		// file's interpreter line ready to run.
		if (active?.input.kind === 'file' && /\.py$/i.test(active.input.path)) {
			const button = el('button', 'markdown-preview-button python-run-button', [icon('play')]);
			button.title = t('python.runFile');
			button.addEventListener('click', (event) => {
				event.stopPropagation();
				this.onRunInTerminal?.(active.input.kind === 'file' ? active.input.path : '');
			});
			actions.push(button);
		}
		// An HTML file's open-in-browser button: the system's default browser renders the
		// page (the opener's open-path does the platform open; the editor has no page
		// preview of its own). A visitor's browser cannot reach the PC's file, so like the
		// Explorer's Reveal entry the button stays desktop-only.
		if (active?.input.kind === 'file' && !remoteShell() && /\.(html?|xhtml)$/i.test(active.input.path)) {
			const button = el('button', 'markdown-preview-button html-browser-button', [icon('browser')]);
			button.title = t('explorer.openInBrowser');
			button.addEventListener('click', (event) => {
				event.stopPropagation();
				void openPath(active.input.kind === 'file' ? active.input.path : '').catch((e) => notify('error', String(e)));
			});
			actions.push(button);
		}
		if (active?.input.kind === 'file') {
			const path = active.input.path;
			const context = resourceContext(path);
			const entries = resolvedMenuEntries('editor/title', context);
			if (entries.length > 0) {
				const args = [contextUri(path), [contextUri(path)]];
				// The navigation group: a command's button, and a placed submenu's — which opens
				// its items, with the separators between their groups.
				for (const entry of entries) {
					if (entry.group !== 'navigation') continue;
					const button = titleActionButton(entry, args, context, 'markdown-preview-button ext-editor-action');
					if (button) actions.push(button);
				}
				const rest = entries.filter((candidate) => candidate.group !== 'navigation');
				if (rest.length > 0) {
					const more = el('button', 'markdown-preview-button ext-editor-action', [icon('ellipsis')]);
					more.title = '…';
					more.addEventListener('click', (event) => {
						event.stopPropagation();
						showMenuBelow(more, menuEntriesFor(rest, args, context));
					});
					actions.push(more);
				}
			}
		}
		if (actions.length > 0) this.tabs.appendChild(el('div', 'tab-actions', actions));
		// The locked-group badge (VS Code's marker) as the tab strip's last item, in flow
		// after the title actions — a marker beside them, never an overlay covering them
		// (the Claude button a claude-code install contributes sits right there).
		if (this.locked) {
			const badge = el('div', 'group-lock', [icon('lock')]);
			badge.title = t('editor.groupLocked');
			// The badge is the exit too, as in VS Code: a click unlocks this group. The lock
			// claude-code leaves on its chat's group is the one users meet unasked — without
			// this, no surface in the group itself answered, and the lock read as permanent.
			badge.addEventListener('click', (event) => {
				event.stopPropagation();
				this.onToggleGroupLock?.();
			});
			this.tabs.appendChild(badge);
		}
	},

	/** Pin (or unpin) a tab: the pinned one renders the pin marker instead of the close
	 *  button, sorts ahead of the unpinned tabs, and every bulk close skips it — VS Code's
	 *  pinned editor. Unpinning leaves the tab where it sits. */
	togglePin(editor: Editor): void {
		const index = this.open.indexOf(editor);
		if (index === -1) return;
		if (editor.pinned) {
			editor.pinned = false;
			this.update();
			return;
		}
		editor.pinned = true;
		this.open.splice(index, 1);
		let at = 0;
		while (at < this.open.length && this.open[at]!.pinned) at++;
		this.open.splice(at, 0, editor);
		this.update();
	},

	/** The tab's context menu, VS Code's EditorTitleContext in its own group order: the
	 *  close family, the save family, the copies, reveal, pin, the splits, the new-window
	 *  pair, then the group lock and the extensions' contributions. */
	tabMenu(editor: Editor): MenuEntry[] {
		const isFile = editor.input.kind === 'file';
		// The file rows' closures capture the path once: a property access re-read inside a
		// callback loses the union's narrowing.
		const path = editor.input.kind === 'file' ? editor.input.path : '';
		const entries: MenuEntry[] = [
			{ label: trText('Close'), keybinding: 'Ctrl+W', run: () => void this.close(editor) },
			{ label: trText('Close Others'), run: () => void this.closeOthers(editor) },
			{ label: trText('Close to the Right'), disabled: this.open.indexOf(editor) === this.open.length - 1, run: () => void this.closeToTheRight(editor) },
			{ label: trText('Close Saved'), run: () => void this.closeSaved() },
			{ label: trText('Close All'), keybinding: 'Ctrl+K Ctrl+W', run: () => void this.closeAll() },
			// VS Code's 1_close_save group: Save rides a dirty tab's menu only (the write goes
			// through the group's own save lifecycle, dirty.ts), Save As re-points the tab,
			// Save All is this group's dirty editors whatever the menu opened on.
			...(editor.dirty ? [{ label: trText('Save'), keybinding: 'Ctrl+S', run: () => void this.save(editor) }] as MenuEntry[] : []),
			...(isFile ? [{ label: trText('Save As...'), run: () => void this.saveAs(editor) }] as MenuEntry[] : []),
			{ label: trText('Save All'), disabled: !this.hasDirtyEditors(), run: () => void this.saveAll() },
			'separator',
			// VS Code's 1_cutcopypaste group, then the reveal (2_files). A browser page — the
			// remote shell — has no file manager, so the row hides there, the same gate the
			// Explorer's row menu applies.
			...(isFile ? [
				{ label: trText('Copy Path'), keybinding: 'Shift+Alt+C', run: () => void writeText(path) },
				{ label: trText('Copy Relative Path'), keybinding: 'Ctrl+K Ctrl+Shift+C', run: () => void writeText(this.rootPath ? relativeTo(this.rootPath, path) : path) }
			] as MenuEntry[] : []),
			...(isFile && !remoteShell() ? [{ label: trText('Reveal in File Explorer'), run: () => void revealItemInDir(path).catch((e) => notify('error', String(e))) }] as MenuEntry[] : []),
			'separator',
			// VS Code's 3_preview group: the pin toggle (the pinned tab's marker click is the
			// other exit).
			{ label: editor.pinned ? trText('Unpin') : trText('Pin'), run: () => this.togglePin(editor) },
			'separator',
			// VS Code's split family: the group this tab belongs to splits in the direction
			// and takes the tab's editor again, focused.
			...(['up', 'down', 'left', 'right'] as const).flatMap((direction): MenuEntry[] => this.onSplit ? [{
				label: trText(`Split ${direction[0]!.toUpperCase()}${direction.slice(1)}`),
				run: () => this.onSplit?.(editor, direction)
			}] : []),
			// VS Code's 7_new_window pair: a sibling instance opens with the file. The move
			// saves the buffer first (a second process cannot carry unsaved state) and closes
			// this tab once the new window has spawned; a browser page cannot spawn one.
			...(isFile && !remoteShell() ? [
				{ label: trText('Move into New Window'), run: () => this.moveToNewWindow(editor) },
				{ label: trText('Copy into New Window'), run: () => void appNewInstance(path).catch((e) => notify('error', String(e))) }
			] as MenuEntry[] : []),
			// The tab-menu lock toggle, labelled by the state — the discoverable exit beside
			// the badge's click (the palette names the commands too). `trText` reuses the
			// palette labels' own translations, so every surface says the same thing.
			'separator',
			{ label: trText(this.locked ? 'Unlock Editor Group' : 'Lock Editor Group'), run: () => this.onToggleGroupLock?.() }
		];
		entries.push(...menuSection('editor/title/context', isFile ? [contextUri(path), [contextUri(path)]] : undefined, isFile ? resourceContext(path) : undefined));
		return entries;
	},

	/** VS Code's Move into New Window: the buffer is saved first (a sibling instance cannot
	 *  carry unsaved state across processes), the sibling spawns with the file, and this
	 *  tab closes once the spawn has succeeded — a failed spawn keeps the tab and reports. */
	moveToNewWindow(editor: Editor): void {
		const spawn = async () => {
			if (editor.dirty) {
				await this.save(editor);
				if (editor.dirty) return; // the save failed and was reported
			}
			if (editor.input.kind !== 'file') return;
			const path = editor.input.path;
			try {
				await appNewInstance(path);
			} catch (error) {
				notify('error', String(error));
				return;
			}
			if (this.open.includes(editor)) await this.close(editor);
		};
		void spawn();
	},

	canGoBack(): boolean {
		return this.navIndex > 0;
	},

	canGoForward(): boolean {
		return this.navIndex < this.navHistory.length - 1;
	},

	goBack(): void {
		if (this.navIndex <= 0) return;
		this.navIndex--;
		this.onNavigationChange?.();
		void this.navigate(this.navHistory[this.navIndex]!);
	},

	goForward(): void {
		if (this.navIndex >= this.navHistory.length - 1) return;
		this.navIndex++;
		this.onNavigationChange?.();
		void this.navigate(this.navHistory[this.navIndex]!);
	},

	navEntryOf(editor: Editor): NavEntry {
		let line = 1, column = 1;
		if (editor.view) {
			const head = editor.view.state.selection.main.head;
			const lineInfo = editor.view.state.doc.lineAt(head);
			line = lineInfo.number;
			column = head - lineInfo.from + 1;
		}
		return { input: editor.input, line, column };
	},

	pushNav(editor: Editor): void {
		this.navHistory.length = this.navIndex + 1;
		this.navHistory.push(this.navEntryOf(editor));
		if (this.navHistory.length > 100) this.navHistory.splice(0, this.navHistory.length - 100);
		this.navIndex = this.navHistory.length - 1;
		this.onNavigationChange?.();
	},

	async navigate(entry: NavEntry): Promise<void> {
		const existing = this.open.find((e) => e.id === inputId(entry.input));
		this.navigating = true;
		try {
			if (existing) {
				this.activate(existing);
				this.revealIn(existing, entry.line, entry.column);
			} else if (entry.input.kind === 'file') {
				// A CAN tab's raw form has no cursor, so its entry carries no real position —
				// it reopens in the raw frame view, where a line option would force the text form.
				const line = isCanLog(entry.input.path) ? undefined : entry.line;
				await this.openFile(entry.input.path, { line, column: entry.column });
			}
			// A closed diff / comparison stop is gone with its data: the jump is a no-op.
		} finally {
			this.navigating = false;
		}
	},

	revealPosition(view: EditorView, line: number, column: number): void {
		editorState.cm?.revealPosition(view, line, column);
	},

	toggleBookmarkAt(editor: Editor, line: number): void {
		if (editor.input.kind !== 'file' || !editor.view) return;
		toggleBookmark(editor.input.path, line);
		editor.view.dispatch({ selection: { anchor: editor.view.state.selection.main.head } });
	},
};
