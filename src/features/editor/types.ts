// The editor module's public types: the diff/editor input shapes other modules (Source
// Control, the extension host, the remote workbench) consume without importing the editor
// implementation (plan §5.3/5.4 — types only, importable by any layer).

/** One side of a diff: a file at a revision (`*` working tree, `:index` staged, `HEAD`, a hash…),
 *  or nothing (an added/deleted file's missing side). */
export interface DiffSide {
	revision: string;
	path: string;
	/** Shown in the header over the pane (and the tab title's parenthetical), so every
	 *  diff tab says which versions it shows: a commit names its short hash — "HEAD abc1234",
	 *  or the hash alone over a history row — the staged version "Staged", the working file
	 *  "Working Tree". */
	label: string;
	/** False when the file does not exist on this side. */
	exists: boolean;
	/** Set when `path` is an absolute filesystem path, not a repo-relative one at a revision -
	  *  a Beyond Compare-style compare of two files on disk reads it directly. */
	local?: boolean;
	/** The side's text, supplied by whoever opened the diff (an extension's text-document
	 *  content provider) instead of being read from a repository or disk. */
	content?: string;
}

/** Where a programmatically opened editor lands: `'beside'` answers the focused group's
 *  right neighbour (a fresh right split when it has none — VS Code's `ViewColumn.Beside`),
 *  a 1-based number that group index (`ViewColumn.One`…, created by splitting when it does
 *  not exist yet). `undefined` is the focused group, VS Code's default. */
export type EditorPlacement = 'beside' | number;

/** The editor commands `runEditorCommand` dispatches — the palette's Edit / Selection rows
 *  route through it, so the CodeMirror chunk (the async one) stays out of the first paint
 *  until the first editor opens. The line-editing and selection-ladder names run on a
 *  whole-document CodeMirror view only; on a windowed or fast view they answer nothing. */
export type EditorCommandName =
	| 'undo'
	| 'redo'
	| 'selectAll'
	| 'find'
	| 'replace'
	| 'toggleLineComment'
	| 'toggleBlockComment'
	| 'joinLines'
	| 'sortLinesAscending'
	| 'sortLinesDescending'
	| 'transformToUppercase'
	| 'transformToLowercase'
	| 'transformToTitleCase'
	| 'trimTrailingWhitespace'
	| 'moveLineUp'
	| 'moveLineDown'
	| 'copyLineUp'
	| 'copyLineDown'
	| 'deleteLine'
	| 'goToBracket'
	| 'addCursorAbove'
	| 'addCursorBelow'
	| 'duplicateSelection'
	| 'expandSelection'
	| 'shrinkSelection';

/** A diff the workbench was asked to open (the editor input's diff shape minus the kind). */
export interface DiffRequest {
	id: string;
	title: string;
	/** The repository the revisions belong to (the open repository, or a submodule when the
	 *  diff was opened from its graph). */
	repo?: string;
	/** The request came from the Git Graph view: the extension opens the native diff editor,
	 *  whose binary sides show as placeholders - so a binary pair opens the shell's diff
	 *  editor with the same notice instead of substituting the hex comparison. */
	binaryNotice?: boolean;
	/** Force the diff pane read-only (e.g. gitlink submodule diffs). */
	readOnly?: boolean;
	/** Open directly as a byte-level hex comparison (skip text/binary probing). */
	hex?: boolean;
	/** Revision viewer identifier (when left/right represent a single read-only revision). */
	revision?: string;
	left: DiffSide;
	right: DiffSide;
}

/** The text diff view's handle (`diffView.ts`): the backend's git-computed hunks painted
 *  over one or two CodeMirror panes. `a`/`b`/`destroy` keep the shape the generic editor
 *  paths (settings, closing, saving, hovers) already walk — the split layout sets it on
 *  `Editor.merge`, the unified layout's lone editor rides `Editor.view`. */
export interface TextDiffView {
	/** The base pane; null in the unified layout. */
	a: import('@codemirror/view').EditorView | null;
	/** The modified pane (the unified layout's one editor). */
	b: import('@codemirror/view').EditorView | null;
	/** The hunks the backend last answered with. */
	hunks: readonly import('../../platform/ipc/scm').DiffHunkData[];
	/** Replace the hunks (and re-collapse); called on every backend answer. */
	setDiff(hunks: readonly import('../../platform/ipc/scm').DiffHunkData[]): void;
	/** Toggle the unchanged-gap collapsing. */
	setCollapse(on: boolean): void;
	/** Each hunk's spans in the current documents, in document order. */
	ranges(): { fromA: number; toA: number; fromB: number; toB: number }[];
	destroy(): void;
}
