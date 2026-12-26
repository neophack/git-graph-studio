// The layout host (docs/remote-client-plan.md §4.2, §5.6): the one frame root the five
// layouts rotate inside. A device-class change (a rotation, a window dragged across a
// breakpoint — the phone orientations flip here too, not just the three-way factor) runs
// the plan's switch process:
//   1. the temporary overlays close (the drawer, the action sheet, the settings page);
//   2. the navigation state is recorded — one vocabulary, pages.ts's page id, which is the
//      phone's current page, the tablet's nav item and the desktop's side view alike;
//   3. the old arrangement unmounts, the new one ADOPTS the same part elements (moved,
//      never rebuilt — the open tabs, the dirty buffers and the terminal sessions are the
//      same DOM, so they survive by construction);
//   4. the recorded page re-applies (§5.6: a side view pages on the phone, sits beside the
//      editor on the tablet landscape and the desktop);
//   5. a resize event nudges CodeMirror and the terminals to re-measure.
//
// §5.7's key gating rides along: the PHONE forms do not answer the workbench's global
// chords (Ctrl+P, Ctrl+S, …) — a phone's modifiers belong to the browser (Ctrl+T, native
// share) and the editor keeps its own in-editor keys. The tablet and desktop forms keep
// VS Code's shortcuts.
import { closeContextMenu, dismissQuickInput } from '../../../platform/ui';
import { closeActionSheet } from '../../actionSheet';
import { currentPage, goTo } from '../../pages';
import { closeDrawer } from '../../navDrawer';
import { closeSettingsPage } from '../../settingsPage';
import { closeTrafficPage } from '../../trafficPage';
import { currentDeviceClass, onDeviceClassChange } from '../../responsive';
import { formFactorOfClass, pageStackOfClass, type DeviceClass } from '../deviceClass';
import { unlockAllEditLocks } from '../../editLock';
import { onLocaleChange, t } from '../../../platform/i18n';
import { codicon } from '../../widgets';
import { openWorkbenchDrawer } from '../../navDrawer';
import { collectLayoutParts, refreshLayoutParts } from './parts';

/** Move a node without resetting iframes when the browser supports atomic moveBefore. */
function atomicInsert(parent: Node, node: Node, before: Node | null): void {
	const movable = parent as Node & { moveBefore?: (n: Node, ref: Node | null) => void };
	if (node.parentNode === parent) {
		if (node.nextSibling === before) return;
		if (typeof movable.moveBefore === 'function') {
			movable.moveBefore(node, before);
			return;
		}
	} else if (typeof movable.moveBefore === 'function' && node.isConnected) {
		movable.moveBefore(node, before);
		return;
	}
	parent.insertBefore(node, before);
}

/** The temporary overlays §4.2 closes before a switch. */
function closeOverlays(): void {
	closeDrawer();
	closeActionSheet();
	closeSettingsPage();
	closeTrafficPage();
	closeContextMenu();
	dismissQuickInput();
}

/** §5.7: on the phone forms the workbench's global key dispatch stands down. Keys aimed at
 *  a focused editor / input keep their meaning (the editor suite handles them itself);
 *  page-level modifier chords fall through to the browser untouched. */
function gatePhoneKeys(): (event: KeyboardEvent) => void {
	return (event) => {
		const layout = document.documentElement.dataset['layout'] ?? '';
		if (!layout.startsWith('phone')) return;
		if (!(event.ctrlKey || event.metaKey || event.altKey)) return;
		const target = event.target instanceof HTMLElement ? event.target : null;
		if (target?.closest('.cm-editor, input, textarea, select, [contenteditable="true"]')) return;
		event.stopImmediatePropagation();
	};
}

/** Install the host against a booted workbench (its skeleton elements exist). The returned
 *  stop detaches the watch (tests). Keeps a single `.ggs-arrange` root mounted so
 *  `#workbench` (and any live extension webview iframes inside it) never disconnects when
 *  rotating or resizing across layouts. */
export function installLayoutHost(): () => void {
	const parts = collectLayoutParts();
	const frame = document.createElement('div');
	frame.className = 'ggs-layout';
	const arrange = document.createElement('div');
	arrange.className = 'ggs-arrange';
	const mainCol = document.createElement('div');
	mainCol.className = 'ggs-arrange-main';
	const park = document.createElement('div');
	park.className = 'ggs-arrange-park';
	park.hidden = true;
	frame.appendChild(arrange);
	document.body.insertBefore(frame, document.getElementById('notifications') ?? null);

	let prevDevice: DeviceClass | null = null;
	let disposeChrome: (() => void) | null = null;

	const place = (device: DeviceClass): void => {
		disposeChrome?.();
		disposeChrome = null;
		const allParts = [
			parts.titlebar,
			parts.appBar,
			parts.navRail,
			parts.workbench,
			parts.editorAccessory,
			parts.bottomTabs,
			parts.statusbar
		];
		const isRow = device === 'phone-landscape' || device === 'tablet-portrait';
		arrange.className = isRow ? 'ggs-arrange ggs-arrange-row' : 'ggs-arrange';
		arrange.dataset.layout = device;

		const parkUnused = (used: Set<HTMLElement>): void => {
			for (const p of allParts) {
				if (!used.has(p)) park.appendChild(p);
			}
			atomicInsert(arrange, park, null);
		};

		if (device === 'phone-portrait') {
			const used = new Set([parts.appBar, parts.workbench, parts.editorAccessory, parts.bottomTabs]);
			if (mainCol.parentNode) mainCol.remove();
			atomicInsert(arrange, parts.workbench, null);
			atomicInsert(arrange, parts.appBar, parts.workbench);
			atomicInsert(arrange, parts.editorAccessory, parts.workbench.nextSibling);
			atomicInsert(arrange, parts.bottomTabs, parts.editorAccessory.nextSibling);
			parkUnused(used);
		} else if (device === 'phone-landscape') {
			const used = new Set([parts.navRail, parts.appBar, parts.workbench, parts.editorAccessory]);
			atomicInsert(arrange, parts.navRail, arrange.firstChild);
			atomicInsert(arrange, mainCol, parts.navRail.nextSibling);
			atomicInsert(mainCol, parts.workbench, null);
			atomicInsert(mainCol, parts.appBar, parts.workbench);
			atomicInsert(mainCol, parts.editorAccessory, parts.workbench.nextSibling);
			parkUnused(used);
		} else if (device === 'tablet-portrait') {
			const used = new Set([parts.navRail, parts.workbench, parts.editorAccessory]);
			if (mainCol.parentNode) mainCol.remove();
			atomicInsert(arrange, parts.workbench, null);
			atomicInsert(arrange, parts.navRail, parts.workbench);
			atomicInsert(arrange, parts.editorAccessory, parts.workbench.nextSibling);
			parkUnused(used);
		} else {
			// tablet-landscape & desktop share the workbench's three-column frame.
			const used = new Set([parts.titlebar, parts.workbench, parts.statusbar]);
			if (mainCol.parentNode) mainCol.remove();
			atomicInsert(arrange, parts.workbench, null);
			atomicInsert(arrange, parts.titlebar, parts.workbench);
			atomicInsert(arrange, parts.statusbar, parts.workbench.nextSibling);
			parkUnused(used);
			if (device === 'tablet-landscape') {
				const activitybar = parts.workbench.querySelector<HTMLElement>('#activitybar');
				if (activitybar) {
					const item = document.createElement('button');
					item.type = 'button';
					item.className = 'activity-item ggs-activity-menu';
					const syncLabel = () => {
						const text = t('remote.menu');
						item.title = text;
						item.setAttribute('aria-label', text);
					};
					syncLabel();
					item.appendChild(codicon('menu'));
					item.addEventListener('click', () => openWorkbenchDrawer());
					activitybar.prepend(item);
					const offLocale = onLocaleChange(syncLabel);
					disposeChrome = () => {
						offLocale();
						item.remove();
					};
				}
			} else {
				const left = parts.statusbar.querySelector<HTMLElement>('.status-left');
				left?.prepend(parts.remoteIndicator);
				disposeChrome = () => {
					parts.remoteIndicator.remove();
				};
			}
		}
	};

	const apply = (device: DeviceClass): void => {
		closeOverlays();
		const page = currentPage();
		const wasPageStack = prevDevice !== null ? pageStackOfClass(prevDevice) : null;
		const isPageStack = pageStackOfClass(device);
		const hadActiveTab = document.querySelector('#editorPart .tab.active') !== null;
		place(device);
		frame.dataset.layout = device;
		arrange.dataset.layout = device;
		document.documentElement.dataset['layout'] = device;
		refreshLayoutParts(parts);

		// View-state mapping across wide ↔ page-stack boundaries:
		const sidebar = document.getElementById('sidebar');
		const panel = document.getElementById('panel');
		let nextPage = page;
		if (wasPageStack === false && isPageStack && page === 'explorer' && hadActiveTab) {
			// Rotating from a wide layout where an editor was actively open alongside Explorer:
			// keep the active editor visible instead of covering it with full-screen Files.
			nextPage = 'editor';
		} else if (wasPageStack === true && isPageStack === false) {
			// Returning to a wide layout: restore the 3-column sidebar and hide any stale panel
			// that was buried underneath a full-screen side view.
			if (sidebar && page === 'editor') sidebar.hidden = false;
			if (panel && page !== 'panel') panel.hidden = true;
		}
		if (prevDevice && formFactorOfClass(prevDevice) === 'phone' && formFactorOfClass(device) !== 'phone') {
			// The phone app bar's lock button leaves with the phone form factor: unlock any
			// phone-locked editors so unfolding to a tablet/desktop never traps them read-only.
			unlockAllEditLocks();
		}
		prevDevice = device;
		void goTo(nextPage).catch(() => undefined);
		window.dispatchEvent(new Event('resize'));
	};
	const initial = currentDeviceClass();
	if (initial) apply(initial);
	const keyGate = gatePhoneKeys();
	document.addEventListener('keydown', keyGate, true);
	const offDevice = onDeviceClassChange(apply);
	return () => {
		offDevice();
		document.removeEventListener('keydown', keyGate, true);
		disposeChrome?.();
		disposeChrome = null;
		frame.remove();
		delete document.documentElement.dataset['layout'];
	};
}
