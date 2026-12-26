// The vertical navigation rail (docs/remote-client-plan.md §5.2, §5.3): the bottom
// navigation's destinations stood on their side — icon-only at 56 px on every form that
// shows it (a landscape phone has no bottom bar: the height is 360–430 px and the content
// needs all of it; the portrait tablet's icon-over-label form went with the owner's
// 2026-10-16 direction, the rail's icons carry no text — VS Code's activity bar shape). The same page
// model (pages.ts) drives it: a tap always shows its page, the active page is marked, and
// the badges (open editors, pending changes) carry what the hidden status and activity
// bars would. The destination SET is the form's (the owner's 2026-10-16 direction, the tablet
// rail must have search, extensions and terminal): the portrait tablet's rail carries the drawer's full page
// list uncapped (railTabs), the landscape phone's keeps the bottom bar's five-cap economy.
import { onLocaleChange, t } from '../platform/i18n';
import { BUILTIN_VIEWS, currentPage, extensionContainers, goTo, onWorkbenchChange, pageIcon, type PageId } from './pages';
import { pageBack, pageBackAvailable } from './pageBack';
import { bottomTabs, tabBadge } from './bottomTabs';
import { drawerPages } from './navDrawer';
import { currentDeviceClass, onDeviceClassChange } from './responsive';
import { codicon } from './widgets';
import { showActionSheet } from './actionSheet';
import { gitSheet, hasFilesActions, openFilesActions, panelSheet } from './appBar';
import { openEditorActions } from './editorSwitcher';

function railButton(id: PageId, label: string, onTap: () => void): HTMLButtonElement {
	const button = document.createElement('button');
	button.dataset.tab = id;
	if (id.startsWith('ext-container:') || id.startsWith('launch:')) button.dataset.ext = '';
	button.setAttribute('role', 'tab');
	button.setAttribute('aria-label', label);
	button.title = label;
	const pill = document.createElement('span');
	pill.className = 'pill';
	pill.appendChild(pageIcon(id));
	const badge = document.createElement('span');
	badge.className = 'badge';
	badge.hidden = true;
	pill.appendChild(badge);
	button.appendChild(pill);
	button.addEventListener('click', onTap);
	return button;
}

/** Mark the page showing and refresh the badges (the bar's own syncActive answers for the
 *  buttons themselves — the rail's buttons carry the same classes and badge structure). */
function scrollPageToTop(): void {
	const sidebar = document.getElementById('sidebar');
	if (!sidebar) return;
	for (const scroller of sidebar.querySelectorAll<HTMLElement>('.view, .ggs-files-scroll, .ggs-scm-scroll, .pane-body, .tree, .list')) {
		if (scroller.scrollTop > 0 && scroller.offsetParent !== null) scroller.scrollTo({ top: 0, behavior: 'smooth' });
	}
}

function syncRail(bar: HTMLElement): void {
	const page = currentPage();
	const back = bar.querySelector<HTMLButtonElement>('.ggs-rail-back');
	if (back) back.hidden = !pageBackAvailable();
	const actions = bar.querySelector<HTMLButtonElement>('.ggs-rail-actions');
	if (actions) actions.hidden = pageActions(page) === null;
	const foot = bar.querySelector<HTMLElement>('.ggs-rail-foot');
	if (foot) {
		const hasVisible = [...foot.children].some((child) => !(child as HTMLElement).hidden);
		foot.classList.toggle('has-controls', hasVisible);
	}
	for (const button of bar.querySelectorAll<HTMLButtonElement>('button[data-tab]')) {
		const id = button.dataset.tab ?? '';
		const active = id === page;
		button.classList.toggle('active', active);
		button.setAttribute('aria-selected', active ? 'true' : 'false');
		const badge = button.querySelector<HTMLElement>('.badge')!;
		const value = tabBadge(id);
		badge.hidden = value === null;
		badge.textContent = value?.text ?? '';
		badge.classList.toggle('dirty', value?.dot ?? false);
	}
}

/** The rail's ☰ (the portrait tablet's menu entry — it has no app bar): the drawer the
 *  phone's app bar opens, reached from the rail's head. The landscape phone's rail hides
 *  it (layouts.css — its app bar carries its own ☰). */
function railMenuButton(open: () => void): HTMLButtonElement {
	const button = document.createElement('button');
	button.className = 'ggs-rail-menu';
	button.title = t('remote.menu');
	button.setAttribute('aria-label', t('remote.menu'));
	const pill = document.createElement('span');
	pill.className = 'pill';
	pill.appendChild(codicon('menu'));
	button.appendChild(pill);
	button.addEventListener('click', open);
	return button;
}

/** The rail's ‹ (the portrait tablet's back entry — the form draws no app bar, so the ‹ the
 *  phone's app bar carries rides the rail's foot instead, pinned beneath the destinations
 *  while a page covers the editor — the owner's 2026-10-16 direction, in tablet mode the
 *  back button goes beneath the left rail; the head position it first took, above ☰, went with the move). The landscape
 *  phone hides it (layouts.css): its app bar carries its own ‹. */
function railBackButton(): HTMLButtonElement {
	const button = document.createElement('button');
	button.className = 'ggs-rail-back';
	button.title = t('remote.page.back');
	button.setAttribute('aria-label', t('remote.page.back'));
	const pill = document.createElement('span');
	pill.className = 'pill';
	pill.appendChild(codicon('chevron-left'));
	button.appendChild(pill);
	button.addEventListener('click', () => void pageBack());
	return button;
}

/** The current page's action sheet — the phone app bar's trailing cluster, reached from the
 *  rail on the form that draws no app bar (the portrait tablet; the owner's 2026-10-18
 *  direction, tablet mode was missing content the phone mode's pages have — the editor's save/find/format sheet,
 *  the git commands, the terminal's new/kill had no entry point there). Null on the pages
 *  whose phone app bar carries no actions either (Search), so the ⋯ hides with them. The
 *  landscape phone hides the button in CSS: its app bar owns the actions. */
function pageActions(page: PageId): (() => void) | null {
	if (page === 'editor') return openEditorActions;
	if (page === 'scm') return () => showActionSheet(gitSheet(), t('remote.page.scm'));
	if (page === 'panel') return () => showActionSheet(panelSheet(), t('remote.tabs.panel'));
	if (page === 'explorer') return hasFilesActions() ? openFilesActions : null;
	return null;
}

/** The rail's ⋯ (the portrait tablet's page actions), pinned in the foot above the ‹ —
 *  the phone app bar's ⋯ by another road. The sheet builds at click time, so every row's
 *  enablement is the state of that moment (the app bar's own sheets work the same way). */
function railActionsButton(): HTMLButtonElement {
	const button = document.createElement('button');
	button.className = 'ggs-rail-actions';
	button.title = t('remote.appbar.more');
	button.setAttribute('aria-label', t('remote.appbar.more'));
	const pill = document.createElement('span');
	pill.className = 'pill';
	pill.appendChild(codicon('kebab-vertical'));
	button.appendChild(pill);
	button.addEventListener('click', () => pageActions(currentPage())?.());
	return button;
}

/** The rail's destinations by form: the portrait tablet's rail carries every page the drawer
 *  lists — search, extensions and terminal with them (the owner's 2026-10-16 direction, the
 *  tablet rail must have search, extensions and terminal; the five-cap is the bottom bar's economy, and a tablet's rail has
 *  an activity bar's height to spend); every other form that shows the rail (the landscape
 *  phone, height 360–430 px) keeps the capped set. */
function railTabs(): { id: PageId; label: string }[] {
	return currentDeviceClass() === 'tablet-portrait' ? drawerPages() : bottomTabs();
}

/** Rebuild the buttons when the destinations change, else only the active mark and badges
 * (bottomTabs.syncTabs answers the same keying for the bar; the rail keeps its own key so
 * the two never fight over one element). The key carries the device class (the form picks
 * the destination set) and the containers' images too — a package image replacing a
 * codicon stand-in is a rebuild, or the rail's button would wear the placeholder forever
 * (the bar's key already says so). */
function syncButtons(bar: HTMLElement, onTap: (page: PageId) => void, menu: HTMLButtonElement | null, back: HTMLButtonElement | null, actions: HTMLButtonElement | null): void {
	const tabs = railTabs();
	const images = extensionContainers().map((container) => `${container.image ?? ''}:${container.isMask ? '1' : '0'}`).join(' ');
	const key = `${currentDeviceClass() ?? ''}#${tabs.map((tab) => `${tab.id}|${tab.label}`).join(' ')}#${images}`;
	if (bar.dataset.tabsKey !== key) {
		bar.dataset.tabsKey = key;
		// The rail builds as two halves: a scrolling body (the ☰ and the destinations — the
		// portrait tablet's uncapped set rolls inside it) over a pinned foot (the ⋯ and the
		// ‹, the owner's 2026-10-16 direction: in tablet mode the back button goes beneath the
		// left rail: the back rides the
		// rail's bottom, VS Code's activity bar shape, however many destinations ride above;
		// the page actions ⋯ pin above it — the last item stays the back).
		const body = document.createElement('div');
		body.className = 'ggs-rail-body';
		if (menu) body.appendChild(menu);
		for (const tab of tabs) {
			body.appendChild(
				railButton(tab.id, tab.label, () => {
					if (currentPage() === tab.id) {
						if (BUILTIN_VIEWS[tab.id] || tab.id.startsWith('ext-container:')) scrollPageToTop();
					} else {
						void goTo(tab.id).then(() => syncRail(bar));
					}
					onTap(tab.id);
				})
			);
		}
		const foot = document.createElement('div');
		foot.className = 'ggs-rail-foot';
		if (actions) foot.appendChild(actions);
		if (back) foot.appendChild(back);
		// Preserve desktop Device Mode's window controls across rail rebuilds.
		const winControls = bar.querySelector<HTMLElement>('.window-controls');
		if (winControls) foot.appendChild(winControls);
		bar.replaceChildren(body, foot);
	}
	syncRail(bar);
}

/** The rail itself. Every tap reports through `onTap` (a reselect on the rail was a plain
 *  re-mark before): the Editor's opens the open editors list (§6.2) — the portrait tablet
 *  has no app bar, the rail's Editor item is its only switcher. `openMenu`, when given,
 *  rides the ☰ at the rail's head. */
export function createNavRail(onTap: (page: PageId) => void = () => undefined, openMenu: (() => void) | null = null): HTMLElement {
	const bar = document.createElement('nav');
	bar.className = 'ggs-nav-rail';
	bar.setAttribute('role', 'tablist');
	bar.setAttribute('aria-label', t('remote.nav.label'));
	const back = railBackButton();
	const menu = openMenu ? railMenuButton(openMenu) : null;
	const actions = railActionsButton();
	syncButtons(bar, onTap, menu, back, actions);
	onWorkbenchChange(() => syncButtons(bar, onTap, menu, back, actions));
	// A device-class flip (into or out of the portrait tablet) changes which destination set
	// the rail carries: re-read it as the layout host rearranges the same element.
	onDeviceClassChange(() => syncButtons(bar, onTap, menu, back, actions));
	// A language switch relabels the rail's own chrome (its aria name, the ☰, the ⋯ and the
	// ‹) and rebuilds the destinations — syncButtons keys on the labels, so the re-read under
	// the new locale replaces the buttons.
	onLocaleChange(() => {
		bar.setAttribute('aria-label', t('remote.nav.label'));
		back.title = t('remote.page.back');
		back.setAttribute('aria-label', t('remote.page.back'));
		if (menu) {
			menu.title = t('remote.menu');
			menu.setAttribute('aria-label', t('remote.menu'));
		}
		actions.title = t('remote.appbar.more');
		actions.setAttribute('aria-label', t('remote.appbar.more'));
		syncButtons(bar, onTap, menu, back, actions);
	});
	return bar;
}
