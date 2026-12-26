// The editor's diagnostics store (module 12): extensions push `vscode.languages.
// createDiagnosticCollection` entries through the host, and open CodeMirror editors render
// them as squiggles with hover titles — the same visual language VS Code uses.
//
// This module is deliberately CodeMirror-free: it sits in the workbench's static import
// closure (the extension host writes into it at any moment), and pulling the editor
// library in here would put CodeMirror's ~430KB chunk back onto the first-paint path.
// The rendering half lives in `editorDiagnosticsView.ts` (loaded with the editor suite)
// and registers itself here with `setDiagnosticsRenderer`.

import type { SerializableDiagnostic } from '../../platform/diagnostics';

export type { SerializableDiagnostic };

const byPath = new Map<string, SerializableDiagnostic[]>();
const byOwner = new Map<string, Map<string, SerializableDiagnostic[]>>();

/** The renderer the editor chunk installed: refresh one file's open editors. Null until
 *  the editor library's first use — diagnostics pushed before any editor opens just sit
 *  in the store, exactly as in VS Code. */
let refreshEditors: ((key: string) => void) | null = null;

/** Diagnostics keys and editor paths agree on one spelling: forward slashes. */
export function normalizeDiagnosticPathKey(path: string): string {
    return path.replace(/\\/g, '/');
}

function foldDiagnosticPathKey(path: string): string {
    const normalized = normalizeDiagnosticPathKey(path);
    return /^[A-Za-z]:\//.test(normalized) ? normalized.toLowerCase() : normalized;
}

/** Do two spellings name the same file? Slashes unify, and a Windows drive path compares
 *  without case (an extension's `C:\x\a.ts` is the editor's `c:/x/a.ts`). */
export function samePath(a: string, b: string): boolean {
    if (a === b) return true;
    const left = normalizeDiagnosticPathKey(a);
    const right = normalizeDiagnosticPathKey(b);
    if (left === right) return true;
    return /^[A-Za-z]:\//.test(left) && left.toLowerCase() === right.toLowerCase();
}

/** Called once by the editor chunk: pushes for a file reach its open editors through
 *  this callback. */
export function setDiagnosticsRenderer(refresh: ((key: string) => void) | null): void {
    refreshEditors = refresh;
}

function rebuildPathDiagnostics(foldedKey: string): void {
    const merged: SerializableDiagnostic[] = [];
    for (const ownerMap of byOwner.values()) {
        const list = ownerMap.get(foldedKey);
        if (list) merged.push(...list);
    }
    if (merged.length > 0) byPath.set(foldedKey, merged);
    else byPath.delete(foldedKey);
}

/** Replace (or clear) the diagnostics of one file (optionally scoped to an extension + collection owner)
 *  and refresh every open editor for it. */
export function setFileDiagnostics(path: string, diagnostics: SerializableDiagnostic[], owner = ''): void {
    const key = normalizeDiagnosticPathKey(path);
    const folded = foldDiagnosticPathKey(key);
    let ownerMap = byOwner.get(owner);
    if (!ownerMap) {
        if (!diagnostics || diagnostics.length === 0) {
            refreshEditors?.(key);
            return;
        }
        ownerMap = new Map();
        byOwner.set(owner, ownerMap);
    }
    if (diagnostics && diagnostics.length > 0) ownerMap.set(folded, diagnostics);
    else {
        ownerMap.delete(folded);
        if (ownerMap.size === 0) byOwner.delete(owner);
    }
    rebuildPathDiagnostics(folded);
    refreshEditors?.(key);
}

/** Drop one file's diagnostics (optionally scoped to an owner). */
export function clearFileDiagnostics(path: string, owner?: string): void {
    const key = normalizeDiagnosticPathKey(path);
    const folded = foldDiagnosticPathKey(key);
    if (owner !== undefined) {
        const ownerMap = byOwner.get(owner);
        if (ownerMap) {
            ownerMap.delete(folded);
            if (ownerMap.size === 0) byOwner.delete(owner);
        }
    } else {
        for (const [k, ownerMap] of byOwner) {
            ownerMap.delete(folded);
            if (ownerMap.size === 0) byOwner.delete(k);
        }
    }
    rebuildPathDiagnostics(folded);
    refreshEditors?.(key);
}

export function diagnosticsFor(path: string): SerializableDiagnostic[] {
    return byPath.get(foldDiagnosticPathKey(path)) ?? [];
}
