// The panels' shared line highlighter — the references page's site rows and context
// slices and the relation graph's declaration card color their code with it (2026-11-20,
// the owner's direction: the referenced code and the hover code must be colored). A pure
// single-line tokenizer: comments, strings, numbers, keywords and capitalized type names
// over the language families the symbol index covers, everything else plain. No state
// crosses lines — a panel colors one line at a time, and an unterminated string or block
// comment degrades to the end of the line.

import './highlight.css';

/** One colored run of a line: the text and its token class. */
export interface CodeSegment {
	text: string;
	/** `comment` | `string` | `number` | `keyword` | `type` | `emphasis` | `''` (plain). */
	cls: string;
}

/** The keyword sets per language family — control flow, declarations and literals only;
 *  anything else the tokenizer leaves plain. */
const KEYWORDS: Record<string, string[]> = {
	c: [
		'auto', 'bool', 'break', 'case', 'char', 'const', 'continue', 'default', 'do',
		'double', 'else', 'enum', 'extern', 'float', 'for', 'goto', 'if', 'inline', 'int',
		'long', 'register', 'restrict', 'return', 'short', 'signed', 'sizeof', 'static',
		'struct', 'switch', 'typedef', 'union', 'unsigned', 'void', 'volatile', 'while'
	],
	cpp: [
		'alignas', 'auto', 'break', 'case', 'catch', 'class', 'const', 'consteval', 'constexpr',
		'continue', 'decltype', 'default', 'delete', 'do', 'else', 'enum', 'explicit', 'export',
		'extern', 'for', 'friend', 'goto', 'if', 'inline', 'namespace', 'new', 'noexcept',
		'nullptr', 'operator', 'private', 'protected', 'public', 'return', 'sizeof', 'static',
		'struct', 'switch', 'template', 'this', 'throw', 'try', 'typedef', 'typename', 'using',
		'virtual', 'volatile', 'while'
	],
	rust: [
		'as', 'async', 'await', 'break', 'const', 'continue', 'crate', 'dyn', 'else', 'enum',
		'extern', 'false', 'fn', 'for', 'if', 'impl', 'in', 'let', 'loop', 'match', 'mod',
		'move', 'mut', 'pub', 'ref', 'return', 'self', 'Self', 'static', 'struct', 'super',
		'trait', 'true', 'type', 'unsafe', 'use', 'where', 'while'
	],
	python: [
		'and', 'as', 'assert', 'async', 'await', 'break', 'class', 'continue', 'def', 'del',
		'elif', 'else', 'except', 'False', 'finally', 'for', 'from', 'global', 'if', 'import',
		'in', 'is', 'lambda', 'None', 'nonlocal', 'not', 'or', 'pass', 'raise', 'return',
		'True', 'try', 'while', 'with', 'yield'
	],
	go: [
		'break', 'case', 'chan', 'const', 'continue', 'default', 'defer', 'else',
		'fallthrough', 'false', 'for', 'func', 'go', 'goto', 'if', 'import', 'interface',
		'map', 'nil', 'package', 'range', 'return', 'select', 'struct', 'switch', 'true',
		'type', 'var'
	],
	js: [
		'abstract', 'as', 'async', 'await', 'break', 'case', 'catch', 'class', 'const',
		'continue', 'debugger', 'default', 'delete', 'do', 'else', 'enum', 'export', 'extends',
		'false', 'finally', 'for', 'from', 'function', 'get', 'if', 'implements', 'import',
		'in', 'instanceof', 'interface', 'let', 'new', 'null', 'of', 'private', 'protected',
		'public', 'readonly', 'return', 'set', 'static', 'super', 'switch', 'this', 'throw',
		'true', 'try', 'typeof', 'undefined', 'var', 'void', 'while', 'yield'
	],
	java: [
		'abstract', 'assert', 'boolean', 'break', 'byte', 'case', 'catch', 'char', 'class',
		'continue', 'default', 'do', 'double', 'else', 'enum', 'extends', 'false', 'final',
		'finally', 'float', 'for', 'if', 'implements', 'import', 'instanceof', 'int',
		'interface', 'long', 'native', 'new', 'null', 'package', 'private', 'protected',
		'public', 'return', 'short', 'static', 'super', 'switch', 'synchronized', 'this',
		'throw', 'throws', 'transient', 'true', 'try', 'void', 'volatile', 'while'
	],
	csharp: [
		'abstract', 'as', 'async', 'await', 'base', 'bool', 'break', 'byte', 'case', 'catch',
		'char', 'checked', 'class', 'const', 'continue', 'decimal', 'default', 'delegate',
		'do', 'double', 'else', 'enum', 'event', 'explicit', 'extern', 'false', 'finally',
		'fixed', 'float', 'for', 'foreach', 'goto', 'if', 'implicit', 'in', 'int', 'interface',
		'internal', 'is', 'lock', 'long', 'namespace', 'new', 'null', 'object', 'operator',
		'out', 'override', 'params', 'private', 'protected', 'public', 'readonly', 'ref',
		'return', 'sbyte', 'sealed', 'short', 'sizeof', 'stackalloc', 'static', 'string',
		'struct', 'switch', 'this', 'throw', 'true', 'try', 'typeof', 'uint', 'ulong',
		'unchecked', 'unsafe', 'ushort', 'using', 'var', 'virtual', 'void', 'volatile',
		'when', 'while', 'yield'
	]
};

const KEYWORD_SETS: Record<string, Set<string>> = Object.fromEntries(
	Object.entries(KEYWORDS).map((family, ) => [family[0], new Set(family[1])])
);

/** The language family an extension speaks; anything unknown falls to the c-like
 *  comment/string rules with no keywords — every language keeps its strings, numbers
 *  and comments colored. */
function familyOf(ext: string): string {
	const family = ext.toLowerCase();
	if (family === 'rs') return 'rust';
	if (family === 'py') return 'python';
	if (family === 'go') return 'go';
	if (family === 'java') return 'java';
	if (family === 'cs') return 'csharp';
	if (['js', 'jsx', 'ts', 'tsx', 'mjs', 'cjs'].includes(family)) return 'js';
	if (['cpp', 'hpp', 'cc', 'hh', 'cxx', 'hxx', 'ipp'].includes(family)) return 'cpp';
	if (['c', 'h'].includes(family)) return 'c';
	return KEYWORD_SETS[family] ? family : 'plain';
}

const isWordChar = (c: string): boolean => c === '_' || /[A-Za-z0-9]/.test(c);

/** One line's colored runs, left to right, covering the whole line. `emphasis` — the
 *  searched symbol's name — paints its own class over matching word tokens. */
export function highlightLine(text: string, ext: string, emphasis?: string): CodeSegment[] {
	const family = familyOf(ext);
	const keywords = KEYWORD_SETS[family];
	const lineComment = family === 'python' ? '#' : '//';
	const segments: CodeSegment[] = [];
	let plain = 0;
	let at = 0;
	const push = (end: number, cls: string): void => {
		if (at > plain) segments.push({ text: text.slice(plain, at), cls: '' });
		segments.push({ text: text.slice(at, end), cls });
		plain = end;
	};
	while (at < text.length) {
		const c = text[at];
		// Line comment: the rest of the line.
		if (lineComment && text.startsWith(lineComment, at)) {
			push(text.length, 'hl-comment');
			break;
		}
		// Block comment: to its close or the end of the line (per-line state only).
		if (c === '/' && text[at + 1] === '*') {
			const close = text.indexOf('*/', at + 2);
			push(close === -1 ? text.length : close + 2, 'hl-comment');
			at = close === -1 ? text.length : close + 2;
			continue;
		}
		// String or char literal: to the unescaped close or the end of the line.
		if (c === '"' || c === "'" || c === '`') {
			let end = at + 1;
			while (end < text.length && text[end] !== c) {
				if (text[end] === '\\') end++;
				end++;
			}
			end = Math.min(end + 1, text.length);
			push(end, 'hl-string');
			at = end;
			continue;
		}
		// Word: keyword, capitalized type name, or the emphasized symbol.
		if (isWordChar(c) && !/[0-9]/.test(c)) {
			let end = at + 1;
			while (end < text.length && isWordChar(text[end])) end++;
			const word = text.slice(at, end);
			const cls =
				word === emphasis
					? 'hl-emphasis'
					: keywords?.has(word)
						? 'hl-keyword'
						: /[A-Z]/.test(word[0])
							? 'hl-type'
							: '';
			if (cls) push(end, cls);
			at = end;
			continue;
		}
		// Number.
		if (/[0-9]/.test(c)) {
			let end = at + 1;
			while (end < text.length && /[0-9a-fA-FxXoObB._]/.test(text[end])) end++;
			push(end, 'hl-number');
			at = end;
			continue;
		}
		at++;
	}
	if (plain < text.length) segments.push({ text: text.slice(plain), cls: '' });
	return segments;
}

/** The extension a path speaks — the last dot segment. */
export function extOf(path: string): string {
	return path.split('.').pop() ?? '';
}

/** The word the caret sits on — the click-to-relocate's resolution seed shared by the
 *  definition page and the context window. A caret off a word character answers null. */
export function wordAt(text: string, at: number): string | null {
	if (at < 0 || at >= text.length || !/[A-Za-z0-9_]/.test(text[at]!)) return null;
	let from = at;
	let to = at;
	while (from > 0 && /[A-Za-z0-9_]/.test(text[from - 1]!)) from--;
	while (to < text.length - 1 && /[A-Za-z0-9_]/.test(text[to + 1]!)) to++;
	return text.slice(from, to + 1);
}

const HASH_COMMENT_EXTS = new Set([
	'py', 'pyi', 'pyw', 'sh', 'bash', 'zsh', 'fish', 'yml', 'yaml', 'toml',
	'rb', 'pl', 'pm', 'r', 'cmake', 'mk', 'mak', 'makefile', 'dockerfile',
	'ps1', 'psm1', 'psd1', 'conf', 'cfg', 'env', 'awk', 'tcl', 'nix',
	'kconfig', 'defconfig'
]);
const DASH_COMMENT_EXTS = new Set(['sql', 'lua', 'hs', 'elm', 'ada', 'vhd', 'vhdl']);
const SEMI_COMMENT_EXTS = new Set(['asm', 's', 'lisp', 'clj', 'scm', 'el', 'ini']);
const HTML_COMMENT_EXTS = new Set(['html', 'htm', 'xml', 'svg', 'xhtml', 'vue', 'svelte']);
const JS_TS_EXTS = new Set(['js', 'jsx', 'ts', 'tsx', 'mjs', 'cjs']);
const CPP_EXTS = new Set(['cpp', 'hpp', 'cc', 'hh', 'cxx', 'hxx', 'ipp']);

/** Whether `offset` (0-based character index) inside `text` sits within a comment or
 *  string/character literal for files with extension `ext`. Used to prevent symbol
 *  click/hover resolution (Definition, References, Context, Relation Graph) from firing
 *  on words inside comments or string literals. */
export function isCommentOrStringAt(text: string, offset: number, ext: string): boolean {
	if (offset < 0 || offset >= text.length) return false;
	const lower = ext.toLowerCase();
	const isPython = lower === 'py' || lower === 'pyi' || lower === 'pyw';
	const isHash = HASH_COMMENT_EXTS.has(lower);
	const isDash = DASH_COMMENT_EXTS.has(lower);
	const isSemi = SEMI_COMMENT_EXTS.has(lower);
	const isHtml = HTML_COMMENT_EXTS.has(lower);
	const isCLike = !isHash && !isDash && !isSemi && !isHtml;
	const isRust = lower === 'rs';
	const isJsTs = JS_TS_EXTS.has(lower);
	const isGo = lower === 'go';
	const isCpp = CPP_EXTS.has(lower);
	const isCSharp = lower === 'cs';
	const isLua = lower === 'lua';
	const nestedBlock = isRust || lower === 'swift' || lower === 'kt' || lower === 'kts';
	const hasBlockComment = isCLike || lower === 'sql';

	// States:
	// 0 = code, 1 = line comment, 2 = block comment, 3 = html comment, 4 = lua block comment,
	// 5 = double string, 6 = single string, 7 = js/ts template string, 8 = go raw backtick,
	// 9 = python """, 10 = python ''', 11 = rust raw string, 12 = cpp raw string, 13 = c# @"..."
	let state = 0;
	let blockDepth = 0;
	let rawHashes = 0;
	let cppRawDelim = '';
	const templateBraces: number[] = [];

	let i = 0;
	while (i <= offset) {
		const ch = text[i]!;
		if (state === 0) {
			if (i === offset) return false;
			// Line / block comments
			if (isCLike && ch === '/' && text[i + 1] === '/') {
				state = 1;
				i += 2;
				continue;
			}
			if (hasBlockComment && ch === '/' && text[i + 1] === '*') {
				state = 2;
				blockDepth = 1;
				i += 2;
				continue;
			}
			if (isHash && ch === '#') {
				state = 1;
				i += 1;
				continue;
			}
			if (isDash && ch === '-' && text[i + 1] === '-') {
				if (isLua && text[i + 2] === '[' && text[i + 3] === '[') {
					state = 4;
					i += 4;
				} else {
					state = 1;
					i += 2;
				}
				continue;
			}
			if (isSemi && ch === ';') {
				state = 1;
				i += 1;
				continue;
			}
			if (isHtml && ch === '<' && text.startsWith('<!--', i)) {
				state = 3;
				i += 4;
				continue;
			}
			// JS/TS template interpolation braces
			if (templateBraces.length > 0) {
				if (ch === '{') {
					templateBraces[templateBraces.length - 1]!++;
					i += 1;
					continue;
				}
				if (ch === '}') {
					const top = templateBraces[templateBraces.length - 1]!;
					if (top === 0) {
						templateBraces.pop();
						state = 7;
					} else {
						templateBraces[templateBraces.length - 1] = top - 1;
					}
					i += 1;
					continue;
				}
			}
			// Rust raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
			if (isRust && (ch === 'r' || ((ch === 'b' || ch === 'c') && text[i + 1] === 'r'))) {
				const prev = i > 0 ? text[i - 1]! : '';
				if (!isWordChar(prev)) {
					let j = ch === 'r' ? i + 1 : i + 2;
					let hashes = 0;
					while (text[j] === '#') {
						hashes++;
						j++;
					}
					if (text[j] === '"') {
						state = 11;
						rawHashes = hashes;
						i = j + 1;
						continue;
					}
				}
			}
			// C++ raw strings: R"delim(...)delim"
			if (isCpp && ch === 'R' && text[i + 1] === '"') {
				const prev = i > 0 ? text[i - 1]! : '';
				if (!isWordChar(prev) || prev === 'L' || prev === 'u' || prev === 'U' || prev === '8') {
					const openParen = text.indexOf('(', i + 2);
					if (openParen !== -1 && openParen - (i + 2) <= 16) {
						const delim = text.slice(i + 2, openParen);
						if (!/[\s()\\]/.test(delim)) {
							state = 12;
							cppRawDelim = delim;
							i = openParen + 1;
							continue;
						}
					}
				}
			}
			// C# verbatim strings: @"..."
			if (isCSharp && ch === '@' && text[i + 1] === '"') {
				state = 13;
				i += 2;
				continue;
			}
			// Python triple-quoted strings
			if (isPython && ch === '"' && text[i + 1] === '"' && text[i + 2] === '"') {
				state = 9;
				i += 3;
				continue;
			}
			if (isPython && ch === '\'' && text[i + 1] === '\'' && text[i + 2] === '\'') {
				state = 10;
				i += 3;
				continue;
			}
			// Double-quoted strings
			if (ch === '"') {
				state = 5;
				i += 1;
				continue;
			}
			// Single-quoted strings / char literals (skip Rust lifetimes like `'a`, `'static`)
			if (ch === '\'') {
				if (isRust) {
					const next = text[i + 1];
					if (next === '\\') {
						let end = i + 2;
						while (end < text.length && end < i + 16 && text[end] !== '\'' && text[end] !== '\n') {
							if (text[end] === '\\') end++;
							end++;
						}
						if (text[end] === '\'') {
							state = 6;
							i += 1;
							continue;
						}
					} else if (next !== undefined && next !== '\n' && text[i + 2] === '\'') {
						state = 6;
						i += 1;
						continue;
					}
					i += 1;
					continue;
				}
				state = 6;
				i += 1;
				continue;
			}
			// Backtick strings (JS/TS template literals, Go raw strings)
			if (ch === '`') {
				if (isJsTs) {
					state = 7;
					i += 1;
					continue;
				}
				if (isGo) {
					state = 8;
					i += 1;
					continue;
				}
			}
			i += 1;
			continue;
		}

		// Currently inside a comment or string state: if we reached `offset`, it is non-code!
		if (i === offset) return true;

		if (state === 1) {
			if (ch === '\n') state = 0;
			i += 1;
		} else if (state === 2) {
			if (nestedBlock && ch === '/' && text[i + 1] === '*') {
				blockDepth++;
				i += 2;
			} else if (ch === '*' && text[i + 1] === '/') {
				blockDepth--;
				if (blockDepth <= 0) state = 0;
				i += 2;
			} else {
				i += 1;
			}
		} else if (state === 3) {
			if (ch === '-' && text.startsWith('-->', i)) {
				state = 0;
				i += 3;
			} else {
				i += 1;
			}
		} else if (state === 4) {
			if (ch === ']' && text[i + 1] === ']') {
				state = 0;
				i += 2;
			} else {
				i += 1;
			}
		} else if (state === 5) {
			if (ch === '\\') {
				if (text[i + 1] === '\r' && text[i + 2] === '\n') i += 3;
				else i += 2;
			} else if (ch === '"' || ch === '\n') {
				state = 0;
				i += 1;
			} else {
				i += 1;
			}
		} else if (state === 6) {
			if (ch === '\\') {
				if (text[i + 1] === '\r' && text[i + 2] === '\n') i += 3;
				else i += 2;
			} else if (ch === '\'' || ch === '\n') {
				state = 0;
				i += 1;
			} else {
				i += 1;
			}
		} else if (state === 7) {
			if (ch === '\\') {
				i += 2;
			} else if (ch === '$' && text[i + 1] === '{') {
				templateBraces.push(0);
				state = 0;
				i += 2;
			} else if (ch === '`') {
				state = 0;
				i += 1;
			} else {
				i += 1;
			}
		} else if (state === 8) {
			if (ch === '`') state = 0;
			i += 1;
		} else if (state === 9) {
			if (ch === '\\') {
				i += 2;
			} else if (ch === '"' && text[i + 1] === '"' && text[i + 2] === '"') {
				state = 0;
				i += 3;
			} else {
				i += 1;
			}
		} else if (state === 10) {
			if (ch === '\\') {
				i += 2;
			} else if (ch === '\'' && text[i + 1] === '\'' && text[i + 2] === '\'') {
				state = 0;
				i += 3;
			} else {
				i += 1;
			}
		} else if (state === 11) {
			if (ch === '"') {
				let ok = true;
				for (let k = 0; k < rawHashes; k++) {
					if (text[i + 1 + k] !== '#') { ok = false; break; }
				}
				if (ok) {
					state = 0;
					i += 1 + rawHashes;
					continue;
				}
			}
			i += 1;
		} else if (state === 12) {
			const endToken = `)${cppRawDelim}"`;
			if (ch === ')' && text.startsWith(endToken, i)) {
				state = 0;
				i += endToken.length;
			} else {
				i += 1;
			}
		} else if (state === 13) {
			if (ch === '"') {
				if (text[i + 1] === '"') {
					i += 2;
				} else {
					state = 0;
					i += 1;
				}
			} else {
				i += 1;
			}
		}
	}
	return state !== 0;
}

/** Convert a 0-based `(line0, col0)` pair into a character offset within `lines.join('\n')`. */
export function offsetInLines(lines: readonly string[], line0: number, col0: number): number {
	let offset = 0;
	const limit = Math.min(Math.max(0, line0), lines.length - 1);
	for (let i = 0; i < limit; i++) offset += (lines[i]?.length ?? 0) + 1;
	return offset + Math.max(0, col0);
}
