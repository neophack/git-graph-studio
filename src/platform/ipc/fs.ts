// The typed IPC seam of the workspace file services (plan §5.6): directory listings,
// file reads/writes (text, raw, base64, chunked), probes, mutations, backups, the file
// list every walk reuses, and the desktop transfer pair — the ggs-fs crate's commands
// behind the app's adapters. The result shapes live here once; the Explorer, the editors,
// the viewers and the compare tools all import them from this module.
import { invoke, type Channel } from './core';

/** One entry of a `list_dir` answer: name, workspace-absolute path, kind and size. The
 *  optional second-line facts (the remote files page's rows, docs/remote-client-plan.md
 *  §6.1) are absent on older scripted recordings. */
export interface DirEntryInfo {
	name: string;
	path: string;
	isDir: boolean;
	size: number;
	/** Seconds since the epoch, when the platform reports it. */
	modified?: number;
	/** A folder's direct child count, when known. */
	children?: number;
}

/** One window of a paged listing (`list_dir_page`): the order `list_dir` spells, sliced,
 *  with the unfiltered total behind it. */
export interface DirPage {
	entries: DirEntryInfo[];
	total: number;
	offset: number;
	limit: number;
}

/** What `file_probe` learns from a file's first bytes before its body is read. */
export interface FileProbe {
	size: number;
	binary: boolean;
	/** The head shows minified-style unbroken runs: too few, too huge lines for the
	 *  line-windowed editor, which the open path then routes to the full editor. */
	longLines?: boolean;
}

/** A decoded text file: the contents (null when binary), and the encoding / line endings
 *  a write-back must reuse or the copy transcodes. */
export interface FileContents {
	contents: string | null;
	binary: boolean;
	size: number;
	encoding?: string;
	eol?: 'lf' | 'crlf';
}

/** One slab of `read_file_chunk`: raw bytes as base64. */
export interface FileChunk {
	size: number;
	base64: string;
}

/** One hot-exit backup `backup_list` carries. */
export interface BackupEntry {
	path: string;
	savedAt: number;
}

export const listDir = (path: string) => invoke<DirEntryInfo[]>('list_dir', { path });
export const listDirPage = (path: string, offset: number, limit: number, includeChildren?: boolean) =>
	invoke<DirPage>('list_dir_page', { path, offset, limit, ...(includeChildren !== undefined && { includeChildren }) });
export const readFile = (path: string) => invoke<FileContents>('read_file', { path });
/** The raw-IPC read path: the payload is a length-prefixed binary the caller decodes —
 *  the JSON bridge re-escapes and re-copies the whole document on both sides. */
export const readFileRaw = (path: string, encoding?: string) => invoke<ArrayBuffer | Uint8Array>('read_file_raw', { path, encoding });
export const readFileBase64 = (path: string) => invoke<string>('read_file_base64', { path });
export const readFileChunk = (path: string, offset: number, len: number) => invoke<FileChunk>('read_file_chunk', { path, offset, len });
/** Zero-Base64 raw-IPC chunk read (`read_file_chunk_raw`): returns `[u64 LE size][raw bytes]`
 *  directly, eliminating 1.33x Base64 inflation and JS `atob()` decode loops. Falls back to
 *  `read_file_chunk` when a test stub or older remote host only mocks the legacy command. */
export async function readFileChunkRaw(path: string, offset: number, len: number): Promise<{ size: number; bytes: Uint8Array }> {
	try {
		const raw = await invoke<ArrayBuffer | Uint8Array>('read_file_chunk_raw', { path, offset, len });
		const buf = raw instanceof Uint8Array ? raw : raw instanceof ArrayBuffer ? new Uint8Array(raw) : null;
		if (buf && buf.byteLength >= 8) {
			const view = new DataView(buf.buffer, buf.byteOffset, 8);
			const lo = view.getUint32(0, true);
			const hi = view.getUint32(4, true);
			const size = hi * 0x100000000 + lo;
			return { size, bytes: buf.subarray(8) };
		}
	} catch {
		// Fall through to legacy Base64 chunk command for test stubs / older hosts.
	}
	const chunk = await readFileChunk(path, offset, len);
	const binary = atob(chunk.base64);
	const bytes = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
	return { size: chunk.size, bytes };
}

/** One coalesced differing range from `hex_compare_scan`. */
export interface HexCompareRegion {
	start: number;
	end: number;
}

/** One streamed event of the Rust backend binary comparison (`hex_compare_scan`). */
export type HexCompareEvent =
	| { type: 'progress'; scanned: number; total: number; differingBytes: number }
	| { type: 'regions'; regions: HexCompareRegion[]; differingBytes: number }
	| { type: 'done'; differingBytes: number; regionCount: number; elapsedMs: number; cancelled: boolean };

/** Backend streamed address-aligned binary comparison (4 MiB windows, 64-bit fast-skip). */
export const hexCompareScan = (
	leftPath: string,
	rightPath: string,
	coalesce: number,
	onEvent: Channel<HexCompareEvent>
) => invoke<void>('hex_compare_scan', { leftPath, rightPath, coalesce, onEvent });
export const hexCompareCancel = () => invoke<void>('hex_compare_cancel');

/** The raw-bytes read (`read_file_bytes_raw`): the answer IS the bytes, no base64 — the
 *  image viewer's whole-file read, the media viewer's no-protocol fallback and any hot
 *  byte path skip the 1.33× text inflation and the webview's per-character decode loop.
 *  offset/len absent reads the whole file (backend-capped like read_file_base64). Keys
 *  the caller omits stay off the wire (writeFile's convention). */
export const readFileBytesRaw = (path: string, offset?: number, len?: number) =>
	invoke<ArrayBuffer | Uint8Array>('read_file_bytes_raw', { path, ...(offset !== undefined && { offset }), ...(len !== undefined && { len }) });

/** One push of the hex viewer's byte search (`hex_search`, streamed over its Channel):
 *  the scan's progress, a batch of hit offsets (ascending), or the final tally. */
export type ByteSearchEvent =
	| { type: 'progress'; scanned: number; total: number }
	| { type: 'batch'; offsets: number[] }
	| { type: 'done'; hits: number; elapsedMs: number; cancelled: boolean };

/** The hex viewer's backend byte search (module 7): memchr-fast and streamed — the
 *  searched bytes never cross the bridge. A newer search or `hexSearchCancel` retires
 *  the running one, which still ends with `done { cancelled: true }`. */
export const hexSearch = (path: string, needle: number[], onEvent: Channel<ByteSearchEvent>) =>
	invoke<void>('hex_search', { path, needle, onEvent });
export const hexSearchCancel = () => invoke<void>('hex_search_cancel');
export const patchFile = (path: string, edits: { offset: number; byte: number }[]) => invoke<void>('patch_file', { path, edits });
export const fileProbe = (path: string) => invoke<FileProbe>('file_probe', { path });
export const encodings = () => invoke<[string, string][]>('encodings');
/** Keys the current callers omit stay off the wire exactly as before (an `undefined`
 *  property would reach the recorded args of the scripted backend). */
export const writeFile = (path: string, contents: string, encoding?: string, eol?: string) =>
	invoke<void>('write_file', { path, contents, ...(encoding !== undefined && { encoding }), ...(eol !== undefined && { eol }) });
export const createFile = (path: string) => invoke<void>('create_file', { path });
export const createFolder = (path: string) => invoke<void>('create_folder', { path });
export const renamePath = (from: string, to: string) => invoke<void>('rename_path', { from, to });
export const deletePath = (path: string, permanent: boolean) => invoke<void>('delete_path', { path, permanent });
export const copyInto = (sources: string[], destDir: string) => invoke<string[]>('copy_into', { sources, destDir });
/** The Explorer clipboard's paste halves (both confined to the open folders backend-side):
 *  the clipped entries land beside whatever exists in `destDir` (" (copy)" naming), a move
 *  removing its sources. Answers the paths that landed. */
export const pasteCopy = (sources: string[], destDir: string) => invoke<string[]>('fs_paste_copy', { sources, destDir });
export const pasteMove = (sources: string[], destDir: string) => invoke<string[]>('fs_paste_move', { sources, destDir });
/** The workspace file list every walk reuses (Quick Open, search, symbol tools); the
 *  repo-scoped form narrows to one root of a workspace. */
export const listFiles = (repo?: string) => invoke<string[]>('list_files', repo === undefined ? undefined : { repo });
export const backupWrite = (path: string, contents: string) => invoke<void>('backup_write', { path, contents });
export const backupList = () => invoke<BackupEntry[]>('backup_list');
export const backupRead = (path: string) => invoke<string>('backup_read', { path });
export const backupClear = (path: string) => invoke<void>('backup_clear', { path });


/** One open root's file-watcher state (`fs_watcher_status`): the status bar's dot. The
 *  error is present only while the watch is refused or degraded — the state where the
 *  automatic refreshes have stopped; `starting` marks an install still deferred or in
 *  flight (never an error to act on). */
export interface WatcherReport {
	root: string;
	running: boolean;
	error?: string | null;
	starting?: boolean;
}
export const fsWatcherStatus = (): Promise<WatcherReport[]> => invoke('fs_watcher_status');
