// Small pure helpers the shim's surfaces share: the base64 codec over the
// bridge's byte format, the watcher glob matcher, and the plain-data serializers
// for decorations, selectors and diagnostics.

import type { SerializableDiagnostic } from '../../platform/diagnostics';
import { Range } from './types/position';
import { Uri, pathOf } from './types/uri';

/** One watcher pattern against one base-relative path (forward slashes, `**` crossing
 *  segment boundaries, `*` / `?` within one, `[...]` character classes with `[!...]`/`[^...]`
 *  negation and `a-z` ranges, and `{a,b}` brace alternation) — VS Code's glob syntax. */
export function watcherGlobMatches(pattern: string, path: string): boolean {
	type SegToken =
		| { kind: 'star' }
		| { kind: 'any' }
		| { kind: 'char'; ch: string }
		| { kind: 'class'; negated: boolean; singles: string[]; ranges: [string, string][] };

	const parseSegment = (seg: string): SegToken[] => {
		const tokens: SegToken[] = [];
		let i = 0;
		while (i < seg.length) {
			const ch = seg[i]!;
			if (ch === '*') {
				tokens.push({ kind: 'star' });
				i++;
			} else if (ch === '?') {
				tokens.push({ kind: 'any' });
				i++;
			} else if (ch === '[') {
				let j = i + 1;
				const negated = j < seg.length && (seg[j] === '!' || seg[j] === '^');
				if (negated) j++;
				const start = j;
				let close = -1;
				while (j < seg.length) {
					if (seg[j] === ']' && j > start) {
						close = j;
						break;
					}
					j++;
				}
				if (close !== -1) {
					const singles: string[] = [];
					const ranges: [string, string][] = [];
					let k = start;
					while (k < close) {
						if (k + 2 < close && seg[k + 1] === '-') {
							ranges.push([seg[k]!, seg[k + 2]!]);
							k += 3;
						} else {
							singles.push(seg[k]!);
							k++;
						}
					}
					tokens.push({ kind: 'class', negated, singles, ranges });
					i = close + 1;
				} else {
					tokens.push({ kind: 'char', ch: '[' });
					i++;
				}
			} else {
				tokens.push({ kind: 'char', ch });
				i++;
			}
		}
		return tokens;
	};

	const tokenMatches = (tok: SegToken, ch: string): boolean => {
		if (tok.kind === 'any') return true;
		if (tok.kind === 'char') return tok.ch === ch;
		if (tok.kind === 'class') {
			const hit = tok.singles.includes(ch) || tok.ranges.some(([lo, hi]) => lo <= ch && ch <= hi);
			return tok.negated ? !hit : hit;
		}
		return false;
	};

	const segmentMatches = (segment: string, part: string): boolean => {
		if (segment === part) return true;
		const tokens = parseSegment(segment);
		let pi = 0;
		let si = 0;
		let star: [number, number] | null = null;
		while (si < part.length) {
			const tok = tokens[pi];
			if (tok?.kind === 'star') {
				star = [pi, si];
				pi++;
			} else if (tok && tokenMatches(tok, part[si]!)) {
				pi++;
				si++;
			} else if (star !== null) {
				pi = star[0] + 1;
				si = star[1] + 1;
				star = [star[0], si];
			} else {
				return false;
			}
		}
		while (pi < tokens.length && tokens[pi]!.kind === 'star') pi++;
		return pi === tokens.length;
	};

	const matchPlain = (plainPattern: string, parts: string[]): boolean => {
		const segments = plainPattern.replace(/\\/g, '/').replace(/^\.\//, '').split('/');
		const walk = (segmentAt: number, partAt: number): boolean => {
			if (segmentAt === segments.length) return partAt === parts.length;
			const segment = segments[segmentAt]!;
			if (segment === '**') {
				for (let skip = partAt; skip <= parts.length; skip++) {
					if (walk(segmentAt + 1, skip)) return true;
				}
				return false;
			}
			return partAt < parts.length && segmentMatches(segment, parts[partAt]!) && walk(segmentAt + 1, partAt + 1);
		};
		return walk(0, 0);
	};

	const matchWithBraces = (pat: string, parts: string[], depth: number): boolean => {
		if (depth < 8) {
			let searchFrom = 0;
			while (searchFrom < pat.length) {
				const open = pat.indexOf('{', searchFrom);
				if (open === -1) break;
				let level = 0;
				let close = -1;
				const commas: number[] = [];
				for (let i = open; i < pat.length; i++) {
					const ch = pat[i];
					if (ch === '{') level++;
					else if (ch === '}') {
						level--;
						if (level === 0) {
							close = i;
							break;
						}
					} else if (ch === ',' && level === 1) {
						commas.push(i);
					}
				}
				if (close !== -1 && commas.length > 0) {
					const prefix = pat.slice(0, open);
					const suffix = pat.slice(close + 1);
					let start = open + 1;
					for (const comma of [...commas, close]) {
						if (matchWithBraces(`${prefix}${pat.slice(start, comma)}${suffix}`, parts, depth + 1)) return true;
						start = comma + 1;
					}
					return false;
				}
				searchFrom = open + 1;
			}
		}
		return matchPlain(pat, parts);
	};

	return matchWithBraces(pattern, path.replace(/\\/g, '/').split('/'), 0);
}

/** Base64 helpers over the bridge's byte format. Prefer Node/ggs-node's native `Buffer`
 *  codec (which delegates to Rust `__ggsBase64Decode`/`__ggsBase64Encode`) to avoid O(N^2)
 *  JS string concatenation on large files such as `material-icons.json`, falling back to
 *  `atob`/`btoa` in browser frames where `Buffer` is absent. */
export function decodeBase64(data: string): Uint8Array {
	if (typeof Buffer === 'function') {
		const buf = Buffer.from(data, 'base64');
		return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
	}
	const raw = atob(data);
	const bytes = new Uint8Array(raw.length);
	for (let at = 0; at < raw.length; at++) bytes[at] = raw.charCodeAt(at);
	return bytes;
}

export function encodeBase64(bytes: Uint8Array): string {
	if (typeof Buffer === 'function') {
		return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('base64');
	}
	let binary = '';
	const chunk = 8192;
	for (let at = 0; at < bytes.length; at += chunk) binary += String.fromCharCode(...bytes.subarray(at, at + chunk));
	return btoa(binary);
}

/** A document filter as plain data for the host (a RelativePattern becomes its glob and
 *  base path). */
/** GGS-patch: the renderable subset of a DecorationRenderOptions object (see
 *  editorDecorations.ts); everything else is accepted and ignored. */
export function plainDecorationOptions(options: Record<string, unknown> | undefined): Record<string, string | boolean> {
	const out: Record<string, string | boolean> = {};
	if (!options) return out;
	for (const [key, value] of Object.entries(options)) {
		if (typeof value !== 'string' && typeof value !== 'boolean') continue;
		if (key === 'backgroundColor' || key === 'border' || key === 'borderColor' || key === 'borderRadius'
			|| key === 'color' || key === 'fontWeight' || key === 'fontStyle' || key === 'textDecoration'
			|| key === 'cursor' || key === 'isWholeLine') {
			out[key] = value;
		}
	}
	return out;
}

/** GGS-patch: a DecorationOptions[] | Range[] argument — VS Code's setDecorations
 *  accepts either — flattened to the wire's line/character pairs. */
export function plainDecorationRanges(rangesOrOptions: unknown): { startLine: number; startCharacter: number; endLine: number; endCharacter: number }[] {
	const list = Array.isArray(rangesOrOptions) ? rangesOrOptions : [];
	return list.map((entry) => {
		const range = (entry && typeof entry === 'object' && 'range' in (entry as Record<string, unknown>)
			? (entry as { range: unknown }).range
			: entry) as { start?: { line?: number; character?: number }; end?: { line?: number; character?: number } } | undefined;
		return {
			startLine: range?.start?.line ?? 0,
			startCharacter: range?.start?.character ?? 0,
			endLine: range?.end?.line ?? 0,
			endCharacter: range?.end?.character ?? 0
		};
	});
}

export function plainSelector(entry: unknown): unknown {
	if (entry === null || typeof entry !== 'object') return entry;
	const filter = entry as { language?: string; scheme?: string; pattern?: unknown; notebookType?: string };
	const pattern = filter.pattern;
	return {
		language: filter.language,
		scheme: filter.scheme,
		pattern: typeof pattern === 'string' ? pattern : pattern !== null && typeof pattern === 'object' ? (pattern as { pattern?: string }).pattern : undefined,
		base: pattern !== null && typeof pattern === 'object' ? ((pattern as { baseUri?: Uri }).baseUri?.fsPath ?? pathOf((pattern as { base?: string }).base)) : undefined
	};
}

/** A Diagnostic as the plain shape the editor's diagnostics store renders. */
export function serializeDiagnostic(value: unknown): SerializableDiagnostic {
	const diagnostic = value as { range?: Range; severity?: number; message?: string; source?: string; code?: unknown };
	const code = diagnostic.code !== null && typeof diagnostic.code === 'object' ? (diagnostic.code as { value?: string | number }).value : diagnostic.code as string | number | undefined;
	const range = diagnostic.range ?? new Range(0, 0, 0, 0);
	return {
		range: { start: { line: range.start.line, character: range.start.character }, end: { line: range.end.line, character: range.end.character } },
		severity: diagnostic.severity,
		message: String(diagnostic.message ?? ''),
		source: diagnostic.source,
		code
	};
}

/** A command call's wire arguments with every top-level `null` restored to the
 * `undefined` the caller passed. The wires a command crosses here are JSON at both hops
 * (the workbench's invoke, the ggs-ext/1 line, the bridge's JSON strings) and JSON has
 * no undefined: a placeholder argument the caller passed — the host's
 * `executeCommand('id', sessionId, undefined, …)` slots, claude-code's `editor.open`
 * branching on `viewColumn !== void 0` — lands as null, and handlers distinguish. A real
 * null argument is not a shape VS Code commands take, so null arrives as undefined — the
 * argument shape VS Code's own dispatch guarantees. Top level only: a null inside an
 * object is data. (Frames keep theirs without this — postMessage's structured clone
 * carries undefined.) */
export function restoreWireArgs(args: unknown[]): unknown[] {
	return args.map((value) => (value === null ? undefined : value));
}
