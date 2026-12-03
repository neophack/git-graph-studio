// Pure tree model and transformation helpers for the Apple Property List (.plist) editor.
// All mutations return a new cloned root so undo/redo snapshots remain immutable and clean.

import type { PlistEntry, PlistNode, PlistNodeKind } from '../../platform/ipc/plist';

/** Child-index path from the root node (works uniformly for both Dict entries and Array items). */
export type PlistPath = readonly number[];

export const ALL_PLIST_KINDS: readonly PlistNodeKind[] = [
	'string',
	'integer',
	'real',
	'boolean',
	'date',
	'data',
	'array',
	'dict',
	'uid'
];

export function pathKey(path: PlistPath): string {
	return path.length === 0 ? 'root' : path.join('.');
}

export function samePlistPath(a: PlistPath | null, b: PlistPath | null): boolean {
	if (a === b) return true;
	if (!a || !b || a.length !== b.length) return false;
	for (let i = 0; i < a.length; i++) {
		if (a[i] !== b[i]) return false;
	}
	return true;
}

export function cloneNode(node: PlistNode): PlistNode {
	switch (node.kind) {
		case 'dict':
			return { kind: 'dict', entries: node.entries.map((e) => ({ key: e.key, value: cloneNode(e.value) })) };
		case 'array':
			return { kind: 'array', items: node.items.map(cloneNode) };
		case 'string':
			return { kind: 'string', value: node.value };
		case 'boolean':
			return { kind: 'boolean', value: node.value };
		case 'integer':
			return { kind: 'integer', value: node.value, unsigned: node.unsigned };
		case 'real':
			return { kind: 'real', value: node.value };
		case 'date':
			return { kind: 'date', value: node.value };
		case 'data':
			return { kind: 'data', base64: node.base64 };
		case 'uid':
			return { kind: 'uid', value: node.value };
	}
}

export function defaultNode(kind: PlistNodeKind): PlistNode {
	switch (kind) {
		case 'dict':
			return { kind: 'dict', entries: [] };
		case 'array':
			return { kind: 'array', items: [] };
		case 'string':
			return { kind: 'string', value: '' };
		case 'boolean':
			return { kind: 'boolean', value: false };
		case 'integer':
			return { kind: 'integer', value: '0', unsigned: false };
		case 'real':
			return { kind: 'real', value: 0 };
		case 'date':
			return { kind: 'date', value: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z') };
		case 'data':
			return { kind: 'data', base64: '' };
		case 'uid':
			return { kind: 'uid', value: 0 };
	}
}

export function getNodeAt(root: PlistNode, path: PlistPath): PlistNode | null {
	let cur: PlistNode = root;
	for (const idx of path) {
		if (cur.kind === 'dict') {
			const entry = cur.entries[idx];
			if (!entry) return null;
			cur = entry.value;
		} else if (cur.kind === 'array') {
			const item = cur.items[idx];
			if (!item) return null;
			cur = item;
		} else {
			return null;
		}
	}
	return cur;
}

export function getEntryAt(root: PlistNode, path: PlistPath): PlistEntry | null {
	if (path.length === 0) return null;
	const parent = getNodeAt(root, path.slice(0, -1));
	if (!parent || parent.kind !== 'dict') return null;
	return parent.entries[path[path.length - 1]!] ?? null;
}

export function formatKeyPath(root: PlistNode, path: PlistPath): string {
	if (path.length === 0) return 'Root';
	let cur: PlistNode = root;
	const parts: string[] = [];
	for (const idx of path) {
		if (cur.kind === 'dict') {
			const entry = cur.entries[idx];
			if (!entry) break;
			parts.push(parts.length === 0 ? entry.key : `.${entry.key}`);
			cur = entry.value;
		} else if (cur.kind === 'array') {
			const item = cur.items[idx];
			if (!item) break;
			parts.push(`[${idx}]`);
			cur = item;
		} else {
			break;
		}
	}
	return parts.join('') || 'Root';
}

export function uniqueKey(entries: readonly PlistEntry[], base: string): string {
	const existing = new Set(entries.map((e) => e.key));
	if (!existing.has(base)) return base;
	let n = 2;
	while (existing.has(`${base} ${n}`)) n++;
	return `${base} ${n}`;
}

export function countNodes(node: PlistNode): number {
	if (node.kind === 'dict') {
		return 1 + node.entries.reduce((sum, e) => sum + countNodes(e.value), 0);
	}
	if (node.kind === 'array') {
		return 1 + node.items.reduce((sum, item) => sum + countNodes(item), 0);
	}
	return 1;
}

export function base64ToBytes(b64: string): Uint8Array {
	const clean = b64.replace(/\s+/g, '');
	if (!clean) return new Uint8Array(0);
	const bin = atob(clean);
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
	return out;
}

export function bytesToBase64(bytes: Uint8Array): string {
	if (bytes.length === 0) return '';
	let bin = '';
	for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
	return btoa(bin);
}

export function bytesToHex(bytes: Uint8Array): string {
	const parts: string[] = [];
	for (let i = 0; i < bytes.length; i++) {
		parts.push(bytes[i]!.toString(16).toUpperCase().padStart(2, '0'));
	}
	return parts.join(' ');
}

export function hexToBytes(hex: string): Uint8Array | null {
	const clean = hex.replace(/[\s,:-]+/g, '');
	if (clean.length === 0) return new Uint8Array(0);
	if (clean.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(clean)) return null;
	const out = new Uint8Array(clean.length / 2);
	for (let i = 0; i < out.length; i++) {
		out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
	}
	return out;
}

export function bytesToUtf8Preview(bytes: Uint8Array): string {
	try {
		return new TextDecoder('utf-8', { fatal: false }).decode(bytes);
	} catch {
		return '';
	}
}

export function utf8ToBase64(text: string): string {
	return bytesToBase64(new TextEncoder().encode(text));
}

export function dataByteLength(base64: string): number {
	const clean = base64.replace(/\s+/g, '');
	if (!clean) return 0;
	const padding = clean.endsWith('==') ? 2 : clean.endsWith('=') ? 1 : 0;
	return Math.max(0, Math.floor((clean.length * 3) / 4) - padding);
}

/** Smartly converts a PlistNode to a new kind, preserving compatible values whenever possible. */
export function convertNodeKind(node: PlistNode, target: PlistNodeKind): PlistNode {
	if (node.kind === target) return cloneNode(node);

	const asText = (): string => {
		switch (node.kind) {
			case 'string': return node.value;
			case 'integer': return node.value;
			case 'real': return String(node.value);
			case 'boolean': return node.value ? 'true' : 'false';
			case 'date': return node.value;
			case 'uid': return String(node.value);
			case 'data': {
				try { return bytesToUtf8Preview(base64ToBytes(node.base64)); } catch { return ''; }
			}
			default: return '';
		}
	};

	switch (target) {
		case 'string':
			return { kind: 'string', value: asText() };
		case 'integer': {
			if (node.kind === 'boolean') return { kind: 'integer', value: node.value ? '1' : '0', unsigned: false };
			if (node.kind === 'real') return { kind: 'integer', value: String(Math.trunc(node.value)), unsigned: false };
			if (node.kind === 'uid') return { kind: 'integer', value: String(node.value), unsigned: true };
			const raw = asText().trim();
			if (/^-?\d+$/.test(raw)) return { kind: 'integer', value: raw, unsigned: false };
			const num = Number(raw);
			return { kind: 'integer', value: Number.isFinite(num) ? String(Math.trunc(num)) : '0', unsigned: false };
		}
		case 'real': {
			if (node.kind === 'boolean') return { kind: 'real', value: node.value ? 1 : 0 };
			const num = Number(asText().trim());
			return { kind: 'real', value: Number.isFinite(num) ? num : 0 };
		}
		case 'boolean': {
			if (node.kind === 'integer') return { kind: 'boolean', value: node.value !== '0' };
			if (node.kind === 'real') return { kind: 'boolean', value: node.value !== 0 };
			const low = asText().trim().toLowerCase();
			return { kind: 'boolean', value: low === 'true' || low === 'yes' || low === '1' };
		}
		case 'date': {
			const raw = asText().trim();
			const parsed = Date.parse(raw);
			if (!Number.isNaN(parsed)) {
				return { kind: 'date', value: new Date(parsed).toISOString().replace(/\.\d{3}Z$/, 'Z') };
			}
			return defaultNode('date');
		}
		case 'data': {
			const text = asText();
			return { kind: 'data', base64: text ? utf8ToBase64(text) : '' };
		}
		case 'uid': {
			const num = Number(asText().trim());
			return { kind: 'uid', value: Number.isFinite(num) && num >= 0 ? Math.trunc(num) : 0 };
		}
		case 'array': {
			if (node.kind === 'dict') {
				return { kind: 'array', items: node.entries.map((e) => cloneNode(e.value)) };
			}
			return { kind: 'array', items: [cloneNode(node)] };
		}
		case 'dict': {
			if (node.kind === 'array') {
				return {
					kind: 'dict',
					entries: node.items.map((item, i) => ({ key: `Item ${i}`, value: cloneNode(item) }))
				};
			}
			return { kind: 'dict', entries: [{ key: 'New Key', value: cloneNode(node) }] };
		}
	}
}

export function replaceNodeAt(root: PlistNode, path: PlistPath, next: PlistNode): PlistNode {
	const copy = cloneNode(root);
	if (path.length === 0) return cloneNode(next);
	const parent = getNodeAt(copy, path.slice(0, -1));
	const idx = path[path.length - 1]!;
	if (parent?.kind === 'dict' && parent.entries[idx]) {
		parent.entries[idx]!.value = cloneNode(next);
	} else if (parent?.kind === 'array' && parent.items[idx]) {
		parent.items[idx] = cloneNode(next);
	}
	return copy;
}

export function renameKeyAt(root: PlistNode, path: PlistPath, newKey: string): PlistNode {
	if (path.length === 0) return cloneNode(root);
	const copy = cloneNode(root);
	const parent = getNodeAt(copy, path.slice(0, -1));
	const idx = path[path.length - 1]!;
	if (parent?.kind === 'dict' && parent.entries[idx]) {
		parent.entries[idx]!.key = newKey;
	}
	return copy;
}

export function addChildAt(
	root: PlistNode,
	parentPath: PlistPath,
	kind: PlistNodeKind = 'string',
	preferredKey = 'New Key'
): { root: PlistNode; addedPath: PlistPath } | null {
	const copy = cloneNode(root);
	const parent = getNodeAt(copy, parentPath);
	if (!parent) return null;
	if (parent.kind === 'dict') {
		const key = uniqueKey(parent.entries, preferredKey);
		parent.entries.push({ key, value: defaultNode(kind) });
		return { root: copy, addedPath: [...parentPath, parent.entries.length - 1] };
	}
	if (parent.kind === 'array') {
		parent.items.push(defaultNode(kind));
		return { root: copy, addedPath: [...parentPath, parent.items.length - 1] };
	}
	return null;
}

export function addSiblingAt(
	root: PlistNode,
	path: PlistPath,
	kind: PlistNodeKind = 'string'
): { root: PlistNode; addedPath: PlistPath } | null {
	if (path.length === 0) return addChildAt(root, [], kind);
	const copy = cloneNode(root);
	const parentPath = path.slice(0, -1);
	const idx = path[path.length - 1]!;
	const parent = getNodeAt(copy, parentPath);
	if (!parent) return null;
	if (parent.kind === 'dict') {
		const key = uniqueKey(parent.entries, 'New Key');
		parent.entries.splice(idx + 1, 0, { key, value: defaultNode(kind) });
		return { root: copy, addedPath: [...parentPath, idx + 1] };
	}
	if (parent.kind === 'array') {
		parent.items.splice(idx + 1, 0, defaultNode(kind));
		return { root: copy, addedPath: [...parentPath, idx + 1] };
	}
	return null;
}

export function deleteAt(root: PlistNode, path: PlistPath): PlistNode | null {
	if (path.length === 0) return null;
	const copy = cloneNode(root);
	const parent = getNodeAt(copy, path.slice(0, -1));
	const idx = path[path.length - 1]!;
	if (parent?.kind === 'dict' && idx >= 0 && idx < parent.entries.length) {
		parent.entries.splice(idx, 1);
		return copy;
	}
	if (parent?.kind === 'array' && idx >= 0 && idx < parent.items.length) {
		parent.items.splice(idx, 1);
		return copy;
	}
	return null;
}

export function duplicateAt(root: PlistNode, path: PlistPath): { root: PlistNode; addedPath: PlistPath } | null {
	if (path.length === 0) return null;
	const copy = cloneNode(root);
	const parentPath = path.slice(0, -1);
	const idx = path[path.length - 1]!;
	const parent = getNodeAt(copy, parentPath);
	if (parent?.kind === 'dict' && parent.entries[idx]) {
		const orig = parent.entries[idx]!;
		const key = uniqueKey(parent.entries, `${orig.key} copy`);
		parent.entries.splice(idx + 1, 0, { key, value: cloneNode(orig.value) });
		return { root: copy, addedPath: [...parentPath, idx + 1] };
	}
	if (parent?.kind === 'array' && parent.items[idx]) {
		parent.items.splice(idx + 1, 0, cloneNode(parent.items[idx]!));
		return { root: copy, addedPath: [...parentPath, idx + 1] };
	}
	return null;
}

export function moveItemAt(
	root: PlistNode,
	path: PlistPath,
	direction: -1 | 1
): { root: PlistNode; movedPath: PlistPath } | null {
	if (path.length === 0) return null;
	const copy = cloneNode(root);
	const parentPath = path.slice(0, -1);
	const idx = path[path.length - 1]!;
	const targetIdx = idx + direction;
	const parent = getNodeAt(copy, parentPath);
	if (parent?.kind === 'dict') {
		if (targetIdx < 0 || targetIdx >= parent.entries.length) return null;
		const [item] = parent.entries.splice(idx, 1);
		parent.entries.splice(targetIdx, 0, item!);
		return { root: copy, movedPath: [...parentPath, targetIdx] };
	}
	if (parent?.kind === 'array') {
		if (targetIdx < 0 || targetIdx >= parent.items.length) return null;
		const [item] = parent.items.splice(idx, 1);
		parent.items.splice(targetIdx, 0, item!);
		return { root: copy, movedPath: [...parentPath, targetIdx] };
	}
	return null;
}

export function sortDictAt(root: PlistNode, path: PlistPath, direction: 'asc' | 'desc' = 'asc'): PlistNode | null {
	const copy = cloneNode(root);
	const target = getNodeAt(copy, path);
	if (!target || target.kind !== 'dict') return null;
	target.entries.sort((a, b) => {
		const cmp = a.key.localeCompare(b.key, undefined, { sensitivity: 'base', numeric: true });
		return direction === 'asc' ? cmp : -cmp;
	});
	return copy;
}

export function scalarSummary(node: PlistNode): string {
	switch (node.kind) {
		case 'string': return node.value;
		case 'integer': return node.value;
		case 'real': return String(node.value);
		case 'boolean': return node.value ? 'true' : 'false';
		case 'date': return node.value;
		case 'data': return `<${dataByteLength(node.base64)} bytes>`;
		case 'uid': return `UID(${node.value})`;
		case 'dict': return `${node.entries.length} items`;
		case 'array': return `${node.items.length} items`;
	}
}

export function plistNodeToJsonValue(node: PlistNode): unknown {
	switch (node.kind) {
		case 'dict': {
			const obj: Record<string, unknown> = {};
			for (const entry of node.entries) obj[entry.key] = plistNodeToJsonValue(entry.value);
			return obj;
		}
		case 'array':
			return node.items.map(plistNodeToJsonValue);
		case 'string':
			return node.value;
		case 'boolean':
			return node.value;
		case 'integer': {
			const num = Number(node.value);
			return Number.isSafeInteger(num) ? num : node.value;
		}
		case 'real':
			return node.value;
		case 'date':
			return node.value;
		case 'data':
			return node.base64;
		case 'uid':
			return { CF$UID: node.value };
	}
}

export function collectAllContainerKeys(root: PlistNode): Set<string> {
	const keys = new Set<string>();
	const walk = (node: PlistNode, path: number[]) => {
		if (node.kind === 'dict') {
			keys.add(pathKey(path));
			node.entries.forEach((e, i) => walk(e.value, [...path, i]));
		} else if (node.kind === 'array') {
			keys.add(pathKey(path));
			node.items.forEach((item, i) => walk(item, [...path, i]));
		}
	};
	walk(root, []);
	return keys;
}

export function nodeDirectlyMatches(node: PlistNode, label: string, query: string): boolean {
	if (!query) return true;
	const q = query.toLowerCase();
	if (label.toLowerCase().includes(q)) return true;
	if (node.kind.toLowerCase().includes(q)) return true;
	switch (node.kind) {
		case 'string': return node.value.toLowerCase().includes(q);
		case 'integer': return node.value.toLowerCase().includes(q);
		case 'real': return String(node.value).toLowerCase().includes(q);
		case 'boolean': return (node.value ? 'true yes' : 'false no').includes(q);
		case 'date': return node.value.toLowerCase().includes(q);
		case 'data': return node.base64.toLowerCase().includes(q);
		case 'uid': return String(node.value).includes(q);
		default: return false;
	}
}
