// Bookmarks: toggling per file and line, listing sorted, and clearing (one file or all);
// labels riding their lines, the cyclic next/previous walks, the line shift and the import.

import { beforeEach, describe, expect, it } from 'vitest';

import * as state from '../src/platform/state';
import {
	bookmarksFor,
	clearBookmarks,
	exportBookmarks,
	getBookmarkLabel,
	hasBookmark,
	importBookmarks,
	listBookmarks,
	loadBookmarks,
	nextBookmarkInFile,
	prevBookmarkInFile,
	setBookmarkLabel,
	shiftBookmarks,
	stepWorkspaceBookmark,
	toggleBookmark
} from '../src/features/editor';

describe('bookmarks', () => {
	beforeEach(() => {
		localStorage.clear();
	});

	/** The stored label table (its key carries the state store's prefix). */
	const labels = (): Record<string, Record<number, string>> => state.load('bookmarkLabels', {});

	it('toggles a bookmark on and off', () => {
		toggleBookmark('a.rs', 3);
		expect(hasBookmark('a.rs', 3)).toBe(true);
		expect(bookmarksFor('a.rs')).toEqual([3]);
		toggleBookmark('a.rs', 3);
		expect(hasBookmark('a.rs', 3)).toBe(false);
		expect(loadBookmarks()).toEqual({});
	});

	it('lists every bookmark sorted by path and line', () => {
		toggleBookmark('b.rs', 9);
		toggleBookmark('a.rs', 2);
		toggleBookmark('a.rs', 1);
		expect(listBookmarks()).toEqual([
			{ path: 'a.rs', line: 1 },
			{ path: 'a.rs', line: 2 },
			{ path: 'b.rs', line: 9 }
		]);
	});

	it('clears one file or everything', () => {
		toggleBookmark('a.rs', 1);
		toggleBookmark('b.rs', 1);
		clearBookmarks('a.rs');
		expect(listBookmarks()).toEqual([{ path: 'b.rs', line: 1 }]);
		clearBookmarks();
		expect(listBookmarks()).toEqual([]);
	});

	it('a label rides its line, leaves with the bookmark, and lists beside it', () => {
		toggleBookmark('a.rs', 3, '  the entry point  ');
		expect(getBookmarkLabel('a.rs', 3)).toBe('the entry point');
		expect(listBookmarks()).toEqual([{ path: 'a.rs', line: 3, label: 'the entry point' }]);
		setBookmarkLabel('a.rs', 3, 'renamed');
		expect(getBookmarkLabel('a.rs', 3)).toBe('renamed');
		// A blank label clears it; the bookmark stays.
		setBookmarkLabel('a.rs', 3, '   ');
		expect(getBookmarkLabel('a.rs', 3)).toBeUndefined();
		expect(hasBookmark('a.rs', 3)).toBe(true);
		// Toggling off takes the label with it.
		setBookmarkLabel('a.rs', 3, 'back again');
		toggleBookmark('a.rs', 3);
		expect(loadBookmarks()).toEqual({});
		expect(labels()).toEqual({});
	});

	it('next and previous cycle inside the file', () => {
		toggleBookmark('a.rs', 10);
		toggleBookmark('a.rs', 20);
		expect(nextBookmarkInFile('a.rs', 5)).toBe(10);
		expect(nextBookmarkInFile('a.rs', 10)).toBe(20);
		expect(nextBookmarkInFile('a.rs', 20)).toBe(10);
		expect(prevBookmarkInFile('a.rs', 5)).toBe(20);
		expect(prevBookmarkInFile('a.rs', 20)).toBe(10);
		expect(prevBookmarkInFile('a.rs', 10)).toBe(20);
		expect(nextBookmarkInFile('none.rs', 1)).toBeNull();
		expect(prevBookmarkInFile('none.rs', 1)).toBeNull();
	});

	it('next and previous across the workspace ride the listing order', () => {
		toggleBookmark('a.rs', 1);
		toggleBookmark('b.rs', 5);
		toggleBookmark('c.rs', 9);
		expect(stepWorkspaceBookmark('a.rs', 1, 1)).toEqual({ path: 'b.rs', line: 5 });
		expect(stepWorkspaceBookmark('a.rs', 40, 1)).toEqual({ path: 'b.rs', line: 5 });
		expect(stepWorkspaceBookmark('c.rs', 9, 1)).toEqual({ path: 'a.rs', line: 1 });
		expect(stepWorkspaceBookmark('c.rs', 9, -1)).toEqual({ path: 'b.rs', line: 5 });
		expect(stepWorkspaceBookmark('b.rs', 99, -1)).toEqual({ path: 'b.rs', line: 5 });
		expect(stepWorkspaceBookmark('a.rs', 1, -1)).toEqual({ path: 'c.rs', line: 9 });
		expect(stepWorkspaceBookmark('a.rs', 1, 1)).not.toBeNull();
		clearBookmarks();
		expect(stepWorkspaceBookmark('a.rs', 1, 1)).toBeNull();
	});

	it('the workspace walk orders paths the way the listing sorts them', () => {
		// The listing sorts under the locale's collation (`assets` before `README.md`,
		// `alpha` before `Zeta`); a code-unit comparison ranks them the other way round.
		// The walk has to scan the sorted list with the listing's own order, or it
		// answers the same file's earlier bookmark instead of the next file's.
		toggleBookmark('README.md', 1);
		toggleBookmark('assets/logo.png', 1);
		expect(listBookmarks().map((b) => b.path)).toEqual(['assets/logo.png', 'README.md']);
		// From inside the first file: next is the other file's, never the same file's
		// earlier line.
		expect(stepWorkspaceBookmark('assets/logo.png', 5, 1)).toEqual({ path: 'README.md', line: 1 });
		// From a path the collation ranks between the two: next the later, previous the
		// earlier.
		expect(stepWorkspaceBookmark('b.md', 1, 1)).toEqual({ path: 'README.md', line: 1 });
		expect(stepWorkspaceBookmark('b.md', 1, -1)).toEqual({ path: 'assets/logo.png', line: 1 });
		// Inside README.md the previous is its own earlier line.
		expect(stepWorkspaceBookmark('README.md', 9, -1)).toEqual({ path: 'README.md', line: 1 });

		toggleBookmark('alpha.txt', 1);
		toggleBookmark('Zeta.txt', 1);
		clearBookmarks('README.md');
		clearBookmarks('assets/logo.png');
		expect(listBookmarks().map((b) => b.path)).toEqual(['alpha.txt', 'Zeta.txt']);
		// Inside the first file the previous is its own earlier line; from a path the
		// collation ranks between the two, previous is the earlier and next the later —
		// a code-unit scan reads `Zeta.txt` as the smaller path and answers it for both.
		expect(stepWorkspaceBookmark('alpha.txt', 9, -1)).toEqual({ path: 'alpha.txt', line: 1 });
		expect(stepWorkspaceBookmark('mi.txt', 1, -1)).toEqual({ path: 'alpha.txt', line: 1 });
		expect(stepWorkspaceBookmark('mi.txt', 1, 1)).toEqual({ path: 'Zeta.txt', line: 1 });
		// Past the end, next wraps to the list's first.
		expect(stepWorkspaceBookmark('Zeta.txt', 99, 1)).toEqual({ path: 'alpha.txt', line: 1 });
	});

	it('inserted and deleted lines move the bookmarks and their labels along', () => {
		toggleBookmark('a.rs', 5, 'five');
		toggleBookmark('a.rs', 10, 'ten');
		toggleBookmark('a.rs', 14, 'fourteen');
		toggleBookmark('a.rs', 20);
		toggleBookmark('b.rs', 5);
		// Two lines inserted at 7: 5 stays, 10 → 12, 14 → 16, 20 → 22.
		shiftBookmarks('a.rs', 7, 2);
		expect(bookmarksFor('a.rs')).toEqual([5, 12, 16, 22]);
		expect(getBookmarkLabel('a.rs', 16)).toBe('fourteen');
		// The other file's bookmarks never move.
		expect(bookmarksFor('b.rs')).toEqual([5]);
		// Lines 9..10 deleted: the bookmark at 12 → 10, 16 → 14, 22 → 20.
		shiftBookmarks('a.rs', 9, -2);
		expect(bookmarksFor('a.rs')).toEqual([5, 10, 14, 20]);
		expect(getBookmarkLabel('a.rs', 10)).toBe('ten');
		// The lines a bookmark sits on deleted (14..15): it goes, with its label; the one
		// at 20 → 18.
		shiftBookmarks('a.rs', 14, -2);
		expect(bookmarksFor('a.rs')).toEqual([5, 10, 18]);
		expect(getBookmarkLabel('a.rs', 18)).toBeUndefined();
		expect(labels()['a.rs']).toEqual({ 5: 'five', 10: 'ten' });
		// A no-op shift writes nothing.
		shiftBookmarks('a.rs', 1, 0);
		expect(bookmarksFor('a.rs')).toEqual([5, 10, 18]);
		// Deleting every line a bookmark sat on empties the file's entry and its labels.
		shiftBookmarks('a.rs', 1, -1000);
		expect(bookmarksFor('a.rs')).toEqual([]);
		expect(loadBookmarks()).toEqual({ 'b.rs': [5] });
		expect(labels()).toEqual({});
	});

	it('exports the entries as JSON and imports them merged or replacing', () => {
		toggleBookmark('a.rs', 3, 'kept');
		toggleBookmark('b.rs', 7);
		const json = exportBookmarks();
		expect(JSON.parse(json)).toEqual([{ path: 'a.rs', line: 3, label: 'kept' }, { path: 'b.rs', line: 7 }]);
		// Merge: new lines join, a line already bookmarked is not counted, labels apply.
		expect(importBookmarks('[{"path":"a.rs","line":9,"label":"nine"},{"path":"a.rs","line":3,"label":"relabeled"},{"path":"c.rs","line":1}]')).toBe(2);
		expect(bookmarksFor('a.rs')).toEqual([3, 9]);
		expect(getBookmarkLabel('a.rs', 3)).toBe('relabeled');
		expect(getBookmarkLabel('a.rs', 9)).toBe('nine');
		expect(bookmarksFor('c.rs')).toEqual([1]);
		// Replace: the store holds only what the JSON names.
		expect(importBookmarks('[{"path":"z.rs","line":2}]', false)).toBe(1);
		expect(listBookmarks()).toEqual([{ path: 'z.rs', line: 2 }]);
		// Malformed entries skip one by one; a non-array refuses the whole import.
		expect(importBookmarks('[{"path":"z.rs","line":0},{"path":5,"line":1},{"path":"ok.rs","line":"4"},{"path":"ok.rs","line":4},{"line":8},null,"x"]')).toBe(1);
		expect(listBookmarks()).toEqual([{ path: 'ok.rs', line: 4 }, { path: 'z.rs', line: 2 }]);
		expect(() => importBookmarks('{"path":"a.rs"}')).toThrow(/array/);
		expect(() => importBookmarks('not json')).toThrow();
		expect(listBookmarks()).toEqual([{ path: 'ok.rs', line: 4 }, { path: 'z.rs', line: 2 }]);
	});
});
