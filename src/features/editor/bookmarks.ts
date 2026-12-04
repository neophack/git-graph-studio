// Bookmarks: per-file line markers persisted in localStorage, supporting optional labels,
// cyclic next/prev navigation, line-edit offset shifting, and JSON export/import while
// staying 100% backward-compatible with legacy `Record<string, number[]>` storage.

import * as state from '../../platform/state';

/** Legacy flat format: file path -> 1-based lines. */
export type BookmarkMap = Record<string, number[]>;

export interface BookmarkEntry {
	path: string;
	line: number;
	label?: string;
}

type StoredLabels = Record<string, Record<number, string>>;

function loadLabels(): StoredLabels {
	return state.load<StoredLabels>('bookmarkLabels', {});
}

function saveLabels(labels: StoredLabels): void {
	state.save('bookmarkLabels', labels);
}

export function loadBookmarks(): BookmarkMap {
	return state.load<BookmarkMap>('bookmarks', {});
}

function saveBookmarks(map: BookmarkMap): void {
	state.save('bookmarks', map);
}

export function toggleBookmark(path: string, line: number, label?: string): void {
	const map = loadBookmarks();
	const lines = map[path] ?? [];
	const at = lines.indexOf(line);
	const labels = loadLabels();
	if (at === -1) {
		lines.push(line);
		lines.sort((a, b) => a - b);
		map[path] = lines;
		if (label !== undefined && label.trim() !== '') {
			labels[path] = labels[path] ?? {};
			labels[path]![line] = label.trim();
			saveLabels(labels);
		}
	} else {
		lines.splice(at, 1);
		if (lines.length === 0) delete map[path];
		else map[path] = lines;
		if (labels[path]?.[line] !== undefined) {
			delete labels[path]![line];
			if (Object.keys(labels[path]!).length === 0) delete labels[path];
			saveLabels(labels);
		}
	}
	saveBookmarks(map);
}

export function setBookmarkLabel(path: string, line: number, label: string): void {
	const map = loadBookmarks();
	if (!(map[path] ?? []).includes(line)) {
		const lines = map[path] ?? [];
		lines.push(line);
		lines.sort((a, b) => a - b);
		map[path] = lines;
		saveBookmarks(map);
	}
	const labels = loadLabels();
	const trimmed = label.trim();
	if (trimmed === '') {
		if (labels[path]?.[line] !== undefined) {
			delete labels[path]![line];
			if (Object.keys(labels[path]!).length === 0) delete labels[path];
			saveLabels(labels);
		}
	} else {
		labels[path] = labels[path] ?? {};
		labels[path]![line] = trimmed;
		saveLabels(labels);
	}
}

export function getBookmarkLabel(path: string, line: number): string | undefined {
	return loadLabels()[path]?.[line];
}

export function hasBookmark(path: string, line: number): boolean {
	return (loadBookmarks()[path] ?? []).includes(line);
}

/** The listing's order: the path under the locale's collation, then the line. */
function compareEntries(a: { path: string; line: number }, b: { path: string; line: number }): number {
	return a.path.localeCompare(b.path) || a.line - b.line;
}

/** Every bookmark as a flat, sorted list (with optional labels). */
export function listBookmarks(): BookmarkEntry[] {
	const labels = loadLabels();
	const out: BookmarkEntry[] = [];
	for (const [path, lines] of Object.entries(loadBookmarks())) {
		for (const line of lines) {
			const label = labels[path]?.[line];
			out.push(label ? { path, line, label } : { path, line });
		}
	}
	return out.sort(compareEntries);
}

/** Cyclic next bookmark line inside `path` after `currentLine` (wraps to first). */
export function nextBookmarkInFile(path: string, currentLine: number): number | null {
	const lines = bookmarksFor(path);
	if (lines.length === 0) return null;
	return lines.find((l) => l > currentLine) ?? lines[0]!;
}

/** Cyclic previous bookmark line inside `path` before `currentLine` (wraps to last). */
export function prevBookmarkInFile(path: string, currentLine: number): number | null {
	const lines = bookmarksFor(path);
	if (lines.length === 0) return null;
	for (let i = lines.length - 1; i >= 0; i--) {
		if (lines[i]! < currentLine) return lines[i]!;
	}
	return lines[lines.length - 1]!;
}

/** Cyclic next/prev bookmark across the entire workspace. */
export function stepWorkspaceBookmark(currentPath: string, currentLine: number, delta: 1 | -1): BookmarkEntry | null {
	const all = listBookmarks();
	if (all.length === 0) return null;
	const exact = all.findIndex((b) => b.path === currentPath && b.line === currentLine);
	if (exact !== -1) {
		return all[(exact + delta + all.length) % all.length]!;
	}
	// The walk scans the listing with the listing's own comparison. A plain `<` / `>` on
	// the path strings ranks `README.md` before `assets/` where the collation ranks it
	// after, and a list sorted one way and scanned the other answers the wrong neighbour.
	const cursor = { path: currentPath, line: currentLine };
	const after = all.findIndex((b) => compareEntries(b, cursor) > 0);
	if (delta === 1) {
		return all[after === -1 ? 0 : after]!;
	}
	// The last entry before the cursor; none before it (or the cursor past the end)
	// wraps to the list's last.
	return all[after <= 0 ? all.length - 1 : after - 1]!;
}

/** Keep bookmark line numbers aligned when lines are inserted or deleted at `atLine`. */
export function shiftBookmarks(path: string, atLine: number, lineDelta: number): void {
	if (lineDelta === 0) return;
	const map = loadBookmarks();
	const lines = map[path];
	if (!lines || lines.length === 0) return;
	const labels = loadLabels();
	const oldLabels = labels[path] ?? {};
	const nextLabels: Record<number, string> = {};
	const nextSet = new Set<number>();
	for (const line of lines) {
		let moved = line;
		if (line >= atLine) {
			moved = line + lineDelta;
			if (moved < atLine && lineDelta < 0) continue; // deleted line
		}
		if (moved >= 1) {
			nextSet.add(moved);
			if (oldLabels[line]) nextLabels[moved] = oldLabels[line]!;
		}
	}
	const sorted = [...nextSet].sort((a, b) => a - b);
	if (sorted.length === 0) {
		delete map[path];
		delete labels[path];
	} else {
		map[path] = sorted;
		if (Object.keys(nextLabels).length > 0) labels[path] = nextLabels;
		else delete labels[path];
	}
	saveBookmarks(map);
	saveLabels(labels);
}

export function clearBookmarks(path?: string): void {
	if (path === undefined) {
		saveBookmarks({});
		saveLabels({});
	} else {
		const map = loadBookmarks();
		delete map[path];
		saveBookmarks(map);
		const labels = loadLabels();
		delete labels[path];
		saveLabels(labels);
	}
}

export function bookmarksFor(path: string): number[] {
	return loadBookmarks()[path] ?? [];
}

export function exportBookmarks(): string {
	return JSON.stringify(listBookmarks(), null, 2);
}

export function importBookmarks(jsonText: string, merge = true): number {
	const parsed = JSON.parse(jsonText) as unknown;
	if (!Array.isArray(parsed)) throw new Error('Bookmarks JSON must be an array');
	const map: BookmarkMap = merge ? loadBookmarks() : {};
	const labels: StoredLabels = merge ? loadLabels() : {};
	let count = 0;
	for (const item of parsed) {
		if (!item || typeof item !== 'object') continue;
		const rec = item as { path?: unknown; line?: unknown; label?: unknown };
		if (typeof rec.path !== 'string' || typeof rec.line !== 'number' || !Number.isInteger(rec.line) || rec.line < 1) continue;
		const arr = map[rec.path] ?? [];
		if (!arr.includes(rec.line)) {
			arr.push(rec.line);
			arr.sort((a, b) => a - b);
			map[rec.path] = arr;
			count++;
		}
		if (typeof rec.label === 'string' && rec.label.trim() !== '') {
			labels[rec.path] = labels[rec.path] ?? {};
			labels[rec.path]![rec.line] = rec.label.trim();
		}
	}
	saveBookmarks(map);
	saveLabels(labels);
	return count;
}
