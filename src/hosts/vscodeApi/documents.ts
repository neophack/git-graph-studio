// The shim's document table entry and the TextDocument view over a text
// snapshot — line / offset / word arithmetic, VS Code's zero-based lines.

import { Position, Range } from './types/position';
import { Uri } from './types/uri';
import { EndOfLine } from './types/enums';

/** A document the shim knows the text of: the active editor's (pushed by the host),
 *  one `openTextDocument` read, or an in-memory `{ content }` document. */
export interface DocumentState {
	path: string;
	uri: Uri;
	text: string;
	languageId: string;
	version: number;
}

/** The key the shim's document table uses: slashes unified, the drive letter lowercased
 *  (Windows paths are case-insensitive there, and the host's and the extension's
 *  spellings of one file must meet). */
export function documentKey(path: string): string {
	return path.replace(/\\/g, '/').replace(/^([A-Za-z]):/, (_all, drive: string) => `${drive.toLowerCase()}:`);
}

/** Is `path` the folder itself or inside it (a separator boundary, not a name prefix)? */
export function isInsideFolder(path: string, folder: string): boolean {
	const child = documentKey(path).toLowerCase().replace(/\/+$/, '');
	const parent = documentKey(folder).toLowerCase().replace(/\/+$/, '');
	return child === parent || child.startsWith(`${parent}/`);
}

/** A `vscode.TextDocument` over a live DocumentState — line / offset / word arithmetic
 *  always reads the latest `state.text` / `state.version` (matching VS Code so CustomTextEditors
 *  and listeners holding a document reference see edits applied via `workspace.applyEdit`). */
export function documentView(state: DocumentState, save: () => Promise<boolean>): Record<string, unknown> {
	let cachedText: string | null = null;
	let cachedLines: string[] = [''];
	const currentLines = (): string[] => {
		if (cachedText !== state.text) {
			cachedText = state.text;
			cachedLines = state.text.split('\n');
		}
		return cachedLines;
	};
	const lineText = (lines: string[], index: number) => lines[index]!.replace(/\r$/, '');
	const clampPosition = (position?: { line: number; character: number }): Position => {
		const lines = currentLines();
		const line = Math.max(0, Math.min(Number(position?.line) || 0, lines.length - 1));
		const character = Math.max(0, Math.min(Number(position?.character) || 0, lineText(lines, line).length));
		return new Position(line, character);
	};
	const offsetAt = (position: { line: number; character: number }): number => {
		const lines = currentLines();
		const clamped = clampPosition(position);
		let offset = 0;
		for (let index = 0; index < clamped.line; index += 1) offset += lines[index]!.length + 1;
		return offset + clamped.character;
	};
	const positionAt = (offset: number): Position => {
		const text = state.text;
		const lines = currentLines();
		let remaining = Math.max(0, Math.min(Number(offset) || 0, text.length));
		for (let index = 0; index < lines.length; index += 1) {
			const length = lines[index]!.length;
			if (remaining <= length) return new Position(index, Math.min(remaining, lineText(lines, index).length));
			remaining -= length + 1;
		}
		return new Position(lines.length - 1, lineText(lines, lines.length - 1).length);
	};
	const lineAt = (lineOrPosition: number | { line: number }) => {
		const lines = currentLines();
		const requested = typeof lineOrPosition === 'number' ? lineOrPosition : lineOrPosition.line;
		const index = Math.max(0, Math.min(Number(requested) || 0, lines.length - 1));
		const content = lineText(lines, index);
		return {
			lineNumber: index,
			text: content,
			range: new Range(index, 0, index, content.length),
			rangeIncludingLineBreak: index < lines.length - 1 ? new Range(index, 0, index + 1, 0) : new Range(index, 0, index, content.length),
			firstNonWhitespaceCharacterIndex: content.search(/\S|$/),
			isEmptyOrWhitespace: content.trim().length === 0
		};
	};
	return {
		get uri() {
			return state.uri;
		},
		get fileName() {
			return state.uri.scheme === 'file' ? state.uri.fsPath : state.path;
		},
		get languageId() {
			return state.languageId;
		},
		get version() {
			return state.version;
		},
		isDirty: false,
		get isUntitled() {
			return state.uri.scheme === 'untitled';
		},
		isClosed: false,
		get eol() {
			return state.text.includes('\r\n') ? EndOfLine.CRLF : EndOfLine.LF;
		},
		encoding: 'utf8',
		get lineCount() {
			return currentLines().length;
		},
		getText: (range?: { start: { line: number; character: number }; end: { line: number; character: number } }) =>
			range ? state.text.slice(offsetAt(range.start), offsetAt(range.end)) : state.text,
		positionAt,
		offsetAt,
		lineAt,
		validatePosition: clampPosition,
		validateRange: (range?: { start?: { line: number; character: number }; end?: { line: number; character: number } }) =>
			new Range(clampPosition(range?.start), clampPosition(range?.end)),
		getWordRangeAtPosition: (position: { line: number; character: number }, regex?: RegExp) => {
			const lines = currentLines();
			const at = clampPosition(position);
			const content = lineText(lines, at.line);
			const pattern = new RegExp((regex ?? /(-?\d*\.\d\w*)|([^`~!@#$%^&*()\-=+[{\]}\\|;:'",.<>/?\s]+)/g).source, 'g');
			for (let match = pattern.exec(content); match !== null; match = pattern.exec(content)) {
				if (match[0].length === 0) {
					pattern.lastIndex += 1;
					continue;
				}
				if (match.index <= at.character && match.index + match[0].length >= at.character) return new Range(at.line, match.index, at.line, match.index + match[0].length);
			}
			return undefined;
		},
		save
	};
}
