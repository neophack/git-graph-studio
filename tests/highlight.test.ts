// The panels' shared line highlighter (module 1's platform leaf): the tokens' classes
// per language family, the emphasized symbol riding its own class, and the graceful
// degradation — unterminated strings and block comments end at the line's end, unknown
// extensions keep their strings, numbers and comments colored.

import { describe, expect, it } from 'vitest';

import { extOf, highlightLine, isCommentOrStringAt, offsetInLines } from '../src/platform/highlight';

const text = (line: string, ext: string, emphasis?: string): string =>
	highlightLine(line, ext, emphasis)
		.map((segment) => (segment.cls ? `[${segment.cls}]${segment.text}` : segment.text))
		.join('');

describe('highlightLine', () => {
	it('colors the C tokens: keywords, the capitalized type, strings, numbers, comments', () => {
		expect(text('int total(Shape a);', 'c', 'total')).toBe(
			'[hl-keyword]int [hl-emphasis]total([hl-type]Shape a);'
		);
		expect(text('x = 0xff + 1.5;', 'c')).toBe('x = [hl-number]0xff + [hl-number]1.5;');
		expect(text('return s; // tail', 'c')).toBe('[hl-keyword]return s; [hl-comment]// tail');
		expect(text('/* head */ y++;', 'c')).toBe('[hl-comment]/* head */ y++;');
	});

	it('follows the language: python hashes, rust and go keywords, js strings', () => {
		expect(text('# a note', 'py')).toBe('[hl-comment]# a note');
		expect(text('fn main() { let x = Self; }', 'rs')).toContain('[hl-keyword]fn');
		expect(text('go func() { var y int }', 'go')).toContain('[hl-keyword]go');
		expect(text('const s = "hi";', 'ts')).toContain('[hl-string]"hi"');
	});

	it('keeps the emphasis on every word token of the name, and only the name', () => {
		// The whole-word token carries the class; the same letters inside a longer
		// identifier (totalize) do not.
		expect(text('total + totalize;', 'c', 'total')).toBe('[hl-emphasis]total + totalize;');
	});

	it('degrades gracefully: unterminated literals end at the line, unknown extensions stay colored', () => {
		expect(text('s = "open', 'c')).toBe('s = [hl-string]"open');
		expect(text('/* open', 'c')).toBe('[hl-comment]/* open');
		// A plain extension keeps the strings, the numbers and the line comments.
		expect(text('x = 7; // note', 'xyz')).toBe('x = [hl-number]7; [hl-comment]// note');
	});

	it('the segments cover the line exactly, in order', () => {
		const line = 'int x = read(f);';
		let at = 0;
		for (const segment of highlightLine(line, 'c')) {
			expect(line.slice(at, at + segment.text.length)).toBe(segment.text);
			at += segment.text.length;
		}
		expect(at).toBe(line.length);
	});

	it('extOf reads the last dot segment', () => {
		expect(extOf('src/a.b/c.cpp')).toBe('cpp');
		expect(extOf('noext')).toBe('noext');
	});
});

describe('isCommentOrStringAt', () => {
	const at = (src: string, needle: string): number => {
		const idx = src.indexOf(needle);
		if (idx === -1) throw new Error(`needle not found: ${needle}`);
		return idx;
	};

	it('detects C/C++ strings, line comments, multi-line block comments, and raw strings', () => {
		const src = [
			'#define MAX_VAL 10',
			'const char *msg = "hello \\"quoted_sym\\" world";',
			'/* multi-line',
			' * block_comment_sym',
			' */',
			'int real_code = foo(); // line_comment_sym',
			'auto raw = R"tag(raw_str_sym)tag";'
		].join('\n');
		expect(isCommentOrStringAt(src, at(src, 'MAX_VAL'), 'cpp')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'hello'), 'cpp')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'quoted_sym'), 'cpp')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'world'), 'cpp')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'block_comment_sym'), 'cpp')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'real_code'), 'cpp')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'foo'), 'cpp')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'line_comment_sym'), 'cpp')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'raw_str_sym'), 'cpp')).toBe(true);
	});

	it('handles JS/TS template strings while treating ${...} interpolations as code', () => {
		const src = 'const s = `prefix_word ${compute({ key: inner_var })} suffix_word`;';
		expect(isCommentOrStringAt(src, at(src, 'prefix_word'), 'ts')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'compute'), 'ts')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'inner_var'), 'ts')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'suffix_word'), 'ts')).toBe(true);
	});

	it('distinguishes Rust lifetimes from char literals and supports nested comments & raw strings', () => {
		const src = [
			"fn borrow<'life>(x: &'life str) -> char {",
			"    let c = 'z';",
			'    let r = r#"raw_rust_word"#;',
			'    /* outer /* inner */ still_comment_word */',
			'    let ok = real_ident;',
			'}'
		].join('\n');
		expect(isCommentOrStringAt(src, at(src, 'life'), 'rs')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'str'), 'rs')).toBe(false);
		expect(isCommentOrStringAt(src, at(src, 'z'), 'rs')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'raw_rust_word'), 'rs')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'still_comment_word'), 'rs')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'real_ident'), 'rs')).toBe(false);
	});

	it('detects Python # comments and triple-quoted strings', () => {
		const src = [
			'"""',
			'docstring_word',
			'"""',
			'x = "py_str" # py_comment',
			'y = real_py_call()'
		].join('\n');
		expect(isCommentOrStringAt(src, at(src, 'docstring_word'), 'py')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'py_str'), 'py')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'py_comment'), 'py')).toBe(true);
		expect(isCommentOrStringAt(src, at(src, 'real_py_call'), 'py')).toBe(false);
	});

	it('offsetInLines maps (line0, col0) to the exact offset in joined lines', () => {
		const lines = ['abc', 'defg', 'hi'];
		expect(offsetInLines(lines, 0, 2)).toBe(2);
		expect(offsetInLines(lines, 1, 1)).toBe(5);
		expect(offsetInLines(lines, 2, 0)).toBe(9);
	});
});
