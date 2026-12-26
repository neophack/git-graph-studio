// The files page's path bar (docs/remote-client-plan.md §6.1): the workspace root's icon
// and one chip per directory below it, horizontally scrollable and auto-scrolled to the
// end when a directory is entered. A chip's tap jumps straight to that level; a long-press
// copies the path; the trailing ▸ lists the sibling directories of the current one (the
// quick hop to the folder beside, MT-manager's own move). Every level renders as a
// visible capsule (the owner's 2026-10-16 direction, every folder must read as a visible capsule) — the pill
// styling lives with the .ggs-path-chip rules in layouts.css.
import { el, icon, notify } from '../../../platform/ui';
import { listDirPage } from '../../../platform/ipc/fs';
import { t } from '../../../platform/i18n';
import { showActionSheet } from '../../actionSheet';
import { copyTextWithFallback } from '../../widgets';
import type { MenuEntry } from '../../../platform/ui';

function normPath(path: string): string {
	const p = path.replace(/\\/g, '/').replace(/\/+$/, '');
	return /^[A-Za-z]:(\/|$)/.test(p) ? p[0]!.toLowerCase() + p.slice(1) : p;
}

function segments(dir: string, root: string): { name: string; path: string }[] {
	const out: { name: string; path: string }[] = [];
	const nd = normPath(dir);
	const nr = normPath(root);
	if (!nr || nd === nr || !nd.startsWith(nr + '/')) return out;
	const rest = nd.slice(nr.length + 1);
	let path = root.replace(/[\\/]+$/, '');
	const sep = root.includes('\\') ? '\\' : '/';
	for (const name of rest.split('/').filter(Boolean)) {
		path = `${path}${sep}${name}`;
		out.push({ name, path });
	}
	return out;
}

/** Copy with the §10.2 item 9 fallback (works on HTTP LAN and older browsers). */
async function copyPath(path: string): Promise<void> {
	const done = await copyTextWithFallback(path);
	notify(done ? 'info' : 'error', done ? t('remote.files.pathCopied') : t('remote.files.copyFailed'));
}

function chip(name: string, path: string, onTap: (path: string) => void, onLongPress: (path: string) => void): HTMLElement {
	const node = el('button', 'ggs-path-chip', [name]);
	node.type = 'button';
	let timer: number | null = null;
	let start: { x: number; y: number } | null = null;
	let longFired = false;
	node.addEventListener('pointerdown', (event) => {
		start = { x: event.clientX, y: event.clientY };
		longFired = false;
		timer = window.setTimeout(() => {
			timer = null;
			longFired = true;
			navigator.vibrate?.(10);
			onLongPress(path);
		}, 450);
	});
	node.addEventListener('pointermove', (event) => {
		if (!start) return;
		if (Math.abs(event.clientX - start.x) > 10 || Math.abs(event.clientY - start.y) > 10) {
			if (timer !== null) window.clearTimeout(timer);
			timer = null;
		}
	});
	const clear = () => {
		if (timer !== null) window.clearTimeout(timer);
		timer = null;
	};
	node.addEventListener('pointerup', clear);
	node.addEventListener('pointercancel', clear);
	node.addEventListener('click', () => {
		if (!longFired) onTap(path);
	});
	return node;
}

export function createPathBar(go: (dir: string) => void) {
	const root = el('div', 'ggs-path-bar');
	const track = el('div', 'ggs-path-track');
	const siblings = el('button', 'ggs-path-siblings');
	siblings.type = 'button';
	siblings.setAttribute('aria-label', t('remote.files.siblingDirs'));
	siblings.appendChild(icon('chevron-right'));
	let current = '';
	let rootDir = '';

	siblings.addEventListener('click', () => {
		void siblingSheet();
	});

	async function siblingSheet(): Promise<void> {
		const parent = parentOf(current, rootDir);
		if (!parent) return;
		try {
			const page = await listDirPage(parent, 0, 200);
			const entries: MenuEntry[] = page.entries
				.filter((entry) => entry.isDir)
				.map((entry) => ({
					label: entry.name,
					checked: entry.path === current,
					run: () => go(entry.path)
				}));
			showActionSheet(entries.length > 0 ? entries : [{ label: t('remote.files.empty'), run: () => undefined }]);
		} catch {
			/* the ▸ simply does nothing without its list */
		}
	}

	function parentOf(dir: string, root: string): string | null {
		if (dir === root) return null;
		const cut = Math.max(dir.lastIndexOf('/'), dir.lastIndexOf('\\'));
		const parent = cut > 0 ? dir.slice(0, cut) : '';
		return parent && (parent.length >= root.length || root.startsWith(parent)) ? parent || root : null;
	}

	return {
		root,
		set(dir: string, workspaceRoot: string): void {
			current = dir;
			rootDir = workspaceRoot;
			const parts = segments(dir, workspaceRoot);
			const home = el('button', parts.length === 0 ? 'ggs-path-chip home current' : 'ggs-path-chip home');
			home.type = 'button';
			home.title = workspaceRoot;
			if (parts.length === 0) home.setAttribute('aria-current', 'location');
			home.appendChild(icon('root-folder'));
			home.addEventListener('click', () => go(workspaceRoot));
			track.replaceChildren(home);
			parts.forEach((segment, index) => {
				const node = chip(segment.name, segment.path, go, (path) => void copyPath(path));
				if (index === parts.length - 1) {
					node.classList.add('current');
					node.setAttribute('aria-current', 'location');
				}
				track.appendChild(node);
			});
			siblings.hidden = parentOf(dir, workspaceRoot) === null;
			root.replaceChildren(track, siblings);
			// New directory: the bar scrolls so the LAST chip is in view (§6.1). The
			// scrollLeft write is the whole effect — scrollTo's options form buys nothing
			// here and jsdom does not implement it.
			requestAnimationFrame(() => {
				track.scrollLeft = track.scrollWidth;
			});
		}
	};
}
