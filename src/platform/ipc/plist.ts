// Typed IPC seam for the Apple Property List (.plist) editor (module 26):
// parses and writes both XML and Binary (bplist00) plists with full type fidelity.
import { invoke } from './core';

export type PlistFormat = 'xml' | 'binary';

export type PlistNodeKind =
	| 'dict'
	| 'array'
	| 'string'
	| 'boolean'
	| 'integer'
	| 'real'
	| 'date'
	| 'data'
	| 'uid';

export interface PlistEntry {
	key: string;
	value: PlistNode;
}

export type PlistNode =
	| { kind: 'dict'; entries: PlistEntry[] }
	| { kind: 'array'; items: PlistNode[] }
	| { kind: 'string'; value: string }
	| { kind: 'boolean'; value: boolean }
	| { kind: 'integer'; value: string; unsigned: boolean }
	| { kind: 'real'; value: number }
	| { kind: 'date'; value: string }
	| { kind: 'data'; base64: string }
	| { kind: 'uid'; value: number };

export interface PlistOpenResult {
	format: PlistFormat;
	size: number;
	nodeCount: number;
	root: PlistNode;
	xml: string;
}

export interface PlistSaveResult {
	format: PlistFormat;
	size: number;
	xml: string;
}

export const plistOpen = (path: string) => invoke<PlistOpenResult>('plist_open', { path });

export const plistSave = (path: string, root: PlistNode, format: PlistFormat) =>
	invoke<PlistSaveResult>('plist_save', { path, root, format });

export const plistParseXml = (xml: string) => invoke<PlistNode>('plist_parse_xml', { xml });

export const plistToXml = (root: PlistNode) => invoke<string>('plist_to_xml', { root });
