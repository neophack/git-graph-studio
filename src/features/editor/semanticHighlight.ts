// Source-Insight-grade editor visual aids (Areas 3 & 4):
// 1. Semantic syntax coloring over the live SymbolStore (`symbol_semantic_kinds`, zero disk I/O)
// 2. Multi-color persistent word highlights (6 color slots shared across all open editors)
// 3. C/C++ conditional compilation dead-branch dimming (`symbol_inactive_ranges`)

import { RangeSetBuilder, StateEffect, StateField, type Extension } from '@codemirror/state';
import { Decoration, type DecorationSet, EditorView, ViewPlugin, type ViewUpdate } from '@codemirror/view';
import {
	symbolInactiveRanges,
	symbolSemanticKinds,
	type InactiveRange
} from '../../platform/ipc/symbols';
import {
	hasWordHighlights,
	subscribeWordHighlights,
	wordHighlightSlot
} from './wordHighlightState';

/* ---------- Pre-allocated Decoration Singletons ---------- */

const INACTIVE_LINE_DECO = Decoration.line({ class: 'cm-inactive-branch' });

const SEMANTIC_DECO: Record<string, Decoration> = {
	macro: Decoration.mark({ class: 'cm-sem-macro' }),
	class: Decoration.mark({ class: 'cm-sem-type' }),
	struct: Decoration.mark({ class: 'cm-sem-type' }),
	interface: Decoration.mark({ class: 'cm-sem-type' }),
	enum: Decoration.mark({ class: 'cm-sem-type' }),
	type: Decoration.mark({ class: 'cm-sem-type' }),
	module: Decoration.mark({ class: 'cm-sem-type' }),
	constant: Decoration.mark({ class: 'cm-sem-const' }),
	function: Decoration.mark({ class: 'cm-sem-fn' }),
	method: Decoration.mark({ class: 'cm-sem-fn' }),
	field: Decoration.mark({ class: 'cm-sem-field' }),
	variable: Decoration.mark({ class: 'cm-sem-var' })
};

const HL_SLOT_DECO: Decoration[] = Array.from({ length: 8 }, (_, slot) =>
	Decoration.mark({ class: `cm-hl-slot cm-hl-slot-${slot}` })
);

function hlSlotDeco(slot: number): Decoration {
	return HL_SLOT_DECO[slot] ?? Decoration.mark({ class: `cm-hl-slot cm-hl-slot-${slot}` });
}

/* ---------- Effects & Decoration StateFields ---------- */

const mergeSemanticKindsEffect = StateEffect.define<Record<string, string>>();
const setInactiveRangesEffect = StateEffect.define<InactiveRange[]>();
const refreshHighlightsEffect = StateEffect.define<void>();

const semanticKindsField = StateField.define<Record<string, string>>({
	create: () => ({}),
	update(value, tr) {
		let next = value;
		for (const e of tr.effects) {
			if (e.is(mergeSemanticKindsEffect)) {
				next = next === value ? { ...value, ...e.value } : { ...next, ...e.value };
			}
		}
		return next;
	}
});

/** Inactive preprocessor branch line decorations live in their own StateField so normal
 *  viewport scrolling never rebuilds or re-sorts them. */
const inactiveDecorationsField = StateField.define<DecorationSet>({
	create: () => Decoration.none,
	update(value, tr) {
		let next = tr.docChanged ? value.map(tr.changes) : value;
		for (const e of tr.effects) {
			if (e.is(setInactiveRangesEffect)) {
				const ranges = e.value;
				if (ranges.length === 0) {
					next = Decoration.none;
				} else {
					const builder = new RangeSetBuilder<Decoration>();
					const totalLines = tr.state.doc.lines;
					let lastAddedLine = 0;
					for (const range of ranges) {
						const firstLine = Math.max(lastAddedLine + 1, range.startLine + 1);
						const lastLine = Math.min(totalLines, range.endLine + 1);
						for (let ln = firstLine; ln <= lastLine; ln++) {
							const line = tr.state.doc.line(ln);
							builder.add(line.from, line.from, INACTIVE_LINE_DECO);
							lastAddedLine = ln;
						}
					}
					next = builder.finish();
				}
			}
		}
		return next;
	},
	provide: (f) => EditorView.decorations.from(f)
});

const CPP_EXTS = new Set(['c', 'h', 'cpp', 'hpp', 'cc', 'hh', 'cxx', 'hxx', 'ipp', 'inc']);
const IDENT_RE = /\b[A-Za-z_][A-Za-z0-9_]{1,63}\b/g;

function isCppFile(fileName: string): boolean {
	const dot = fileName.lastIndexOf('.');
	if (dot === -1) return false;
	return CPP_EXTS.has(fileName.slice(dot + 1).toLowerCase());
}

function collectViewportIdentifiers(view: EditorView, alreadyQueried: ReadonlySet<string>): string[] {
	const unseen = new Set<string>();
	for (const { from, to } of view.visibleRanges) {
		const slice = view.state.sliceDoc(from, Math.min(to, from + 32_000));
		IDENT_RE.lastIndex = 0;
		let m: RegExpExecArray | null;
		while ((m = IDENT_RE.exec(slice)) !== null) {
			const word = m[0];
			if (!alreadyQueried.has(word)) {
				unseen.add(word);
				if (unseen.size >= 400) return [...unseen];
			}
		}
	}
	return [...unseen];
}

function buildVisibleDecorations(view: EditorView): DecorationSet {
	const kinds = view.state.field(semanticKindsField);
	const hasSemantics = Object.keys(kinds).length > 0;
	const hasPinned = hasWordHighlights();
	if (!hasSemantics && !hasPinned) return Decoration.none;

	// Visible ranges arrive sorted and regex matches walk left-to-right, so RangeSetBuilder
	// can be populated in a single pass with zero intermediate array or sort.
	const builder = new RangeSetBuilder<Decoration>();
	for (const { from, to } of view.visibleRanges) {
		const slice = view.state.sliceDoc(from, Math.min(to, from + 48_000));
		IDENT_RE.lastIndex = 0;
		let m: RegExpExecArray | null;
		while ((m = IDENT_RE.exec(slice)) !== null) {
			const word = m[0];
			const start = from + m.index;
			const end = start + word.length;
			if (hasPinned) {
				const slot = wordHighlightSlot(word);
				if (slot !== undefined) {
					builder.add(start, end, hlSlotDeco(slot));
				}
			}
			if (hasSemantics) {
				const kind = kinds[word];
				const deco = kind ? SEMANTIC_DECO[kind] : undefined;
				if (deco) {
					builder.add(start, end, deco);
				}
			}
		}
	}
	return builder.finish();
}

/** Cache lifetime for resolved viewport identifiers before re-validating against the index. */
const SEMANTIC_CACHE_TTL_MS = 30_000;

function createSemanticPlugin(fileName: string): Extension {
	const cpp = isCppFile(fileName);
	return ViewPlugin.fromClass(
		class {
			decorations: DecorationSet;
			private semTimer: ReturnType<typeof setTimeout> | null = null;
			private preprocTimer: ReturnType<typeof setTimeout> | null = null;
			private destroyed = false;
			private readonly queried = new Set<string>();
			private cacheEpoch = Date.now();
			private readonly unsubscribe: () => void;

			constructor(private readonly view: EditorView) {
				this.decorations = buildVisibleDecorations(view);
				this.unsubscribe = subscribeWordHighlights(() => {
					if (this.destroyed) return;
					this.view.dispatch({ effects: refreshHighlightsEffect.of(undefined) });
				});
				this.scheduleSemantics();
				if (cpp) this.schedulePreprocessor();
			}

			update(update: ViewUpdate): void {
				const effectsChanged = update.transactions.some((tr) =>
					tr.effects.some(
						(e) =>
							e.is(mergeSemanticKindsEffect) ||
							e.is(refreshHighlightsEffect)
					)
				);
				if (update.docChanged || update.viewportChanged || effectsChanged) {
					this.decorations = buildVisibleDecorations(update.view);
				}
				if (update.docChanged || update.viewportChanged) {
					this.scheduleSemantics();
				}
				if (cpp && update.docChanged) {
					this.schedulePreprocessor();
				}
			}

			private scheduleSemantics(): void {
				if (this.semTimer) clearTimeout(this.semTimer);
				this.semTimer = setTimeout(() => {
					if (this.destroyed) return;
					const now = Date.now();
					if (now - this.cacheEpoch > SEMANTIC_CACHE_TTL_MS) {
						this.queried.clear();
						this.cacheEpoch = now;
					}
					const names = collectViewportIdentifiers(this.view, this.queried);
					if (names.length === 0) return;
					for (const n of names) this.queried.add(n);
					void symbolSemanticKinds(names)
						.then((kinds) => {
							if (this.destroyed || !kinds || typeof kinds !== 'object') return;
							if (Object.keys(kinds).length === 0) return;
							this.view.dispatch({ effects: mergeSemanticKindsEffect.of(kinds) });
						})
						.catch(() => {
							for (const n of names) this.queried.delete(n);
						});
				}, 180);
			}

			private schedulePreprocessor(): void {
				if (this.preprocTimer) clearTimeout(this.preprocTimer);
				this.preprocTimer = setTimeout(() => {
					if (this.destroyed) return;
					if (this.view.state.doc.length > 512_000) return;
					void symbolInactiveRanges(this.view.state.doc.toString(), fileName)
						.then((ranges) => {
							if (this.destroyed || !Array.isArray(ranges)) return;
							this.view.dispatch({ effects: setInactiveRangesEffect.of(ranges) });
						})
						.catch(() => undefined);
				}, 240);
			}

			destroy(): void {
				this.destroyed = true;
				this.unsubscribe();
				if (this.semTimer) clearTimeout(this.semTimer);
				if (this.preprocTimer) clearTimeout(this.preprocTimer);
			}
		},
		{ decorations: (v) => v.decorations }
	);
}

/** CodeMirror 6 extension bundle for semantic syntax coloring, multi-color persistent
 *  word highlights, and C/C++ conditional compilation dead-branch dimming. */
export function semanticHighlightExtension(fileName: string): Extension[] {
	return [semanticKindsField, inactiveDecorationsField, createSemanticPlugin(fileName)];
}
