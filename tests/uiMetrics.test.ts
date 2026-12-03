// The UI metrics module (the dev harness's measurement pass) - a smoke test here: jsdom has
// no layout, so the real pass runs in the browser against /dev/dev-harness.html?metrics=1 (the
// report lands in window.__uiMetrics). What CI pins: the module runs against any DOM, every
// result is well-formed, and the headline checks are always present.

import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

import { runUiMetrics } from '../src/uiMetrics';

describe('the UI metrics pass', () => {
	it('runs against any DOM and returns well-formed results', () => {
		const results = runUiMetrics();
		expect(results.length).toBeGreaterThan(5);
		for (const result of results) {
			expect(['pass', 'fail', 'skipped']).toContain(result.status);
			expect(result.name.length).toBeGreaterThan(0);
			expect(result.detail.length).toBeGreaterThan(0);
		}
		// The headline invariants are always reported, whatever is on screen.
		const names = results.map((result) => result.name);
		expect(names).toContain('window: no horizontal overflow');
		expect(names).toContain('status bar: full-width strip at the bottom');
		expect(names.some((name) => name.startsWith('find widget'))).toBe(true);
	});

	it('keeps the overlay root out of the workbench flex column', () => {
		// The root follows #statusbar in index.html. A normal-flow child here used to consume
		// window height and leave a blank strip below the status bar; every overlay positions
		// itself, so the root must never take a share of the body's flex layout. It stays
		// absolute (not fixed) with z-index left at auto: a fixed root is its own stacking
		// context at z-index 0 in WebKit/Blink and would trap .settings-overlay beneath the
		// workbench layers drawn above it.
		const css = readFileSync('src/workbench/shell.css', 'utf8')
			.replace(/\/\*[\s\S]*?\*\//g, '');
		const rule = /(?:^|\})\s*#overlays\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
		expect(rule).toMatch(/\bposition:\s*absolute\b/);
		expect(rule).toMatch(/\btop:\s*0\b/);
		expect(rule).toMatch(/\bleft:\s*0\b/);
		expect(rule).toMatch(/\bwidth:\s*0\b/);
		expect(rule).toMatch(/\bheight:\s*0\b/);
		expect(rule).not.toMatch(/\bz-index\s*:/);
	});
});
