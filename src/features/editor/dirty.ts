import { backupClear, backupWrite, type FileContents, writeFile } from '../../platform/ipc/fs';
import { samePath } from '../extensions';
import { settings } from '../../platform/settings';
import { t, tf } from '../../platform/i18n';
import { save as saveDialog } from '@tauri-apps/plugin-dialog';
import { basename, el, notify, toPosix } from '../../platform/ui/index';
import { fileIcon } from '../../platform/fileIcons';
import type { EditorGroup } from './group';
import { editorState } from './editorState';
import type { Editor } from './inputs';
import { inputId } from './inputs';
import { readFileRaw } from './shared';
import { invalidateWorkspaceFileCache } from './navigate';


/** How long after the last keystroke an unsaved buffer is backed up for hot exit. */
const BACKUP_DELAY_MS = 500;
/** Backing a large document up means one whole-document `toString()` plus one whole-file
 *  IPC transfer; at typing cadence that is visible jank, so large documents back up on a
 *  slower clock (and still on save and close). */
const LARGE_BACKUP_DELAY_MS = 3000;
const LARGE_DOC_CHARS = 1024 * 1024;



/** VS Code's prompt before closing several dirty files at once: one question listing them,
 *  with Save All / Don't Save / Cancel. */
export function askToSaveMany(labels: string[]): Promise<'save' | 'discard' | 'cancel'> {
	return new Promise((resolve) => {
		let settled = false;
		const settle = (value: 'save' | 'discard' | 'cancel') => {
			if (!settled) {
				settled = true;
				resolve(value);
			}
		};
		const list = labels.length > 6 ? tf('editor.save.many.more', labels.slice(0, 6).join(', '), labels.length - 6) : labels.join(', ');
		notify('warning', tf('editor.save.many.confirm', labels.length, list), [
			{ label: 'Save All', run: () => settle('save') },
			{ label: "Don't Save", run: () => settle('discard') },
			{ label: 'Cancel', run: () => settle('cancel') }
		], () => settle('cancel'));
	});
}

/** VS Code's "Do you want to save the changes?" prompt, rendered as a notification. */
function askToSave(label: string): Promise<'save' | 'discard' | 'cancel'> {
	return new Promise((resolve) => {
		let settled = false;
		const settle = (value: 'save' | 'discard' | 'cancel') => {
			if (!settled) {
				settled = true;
				resolve(value);
			}
		};
		// The toast's own close button (or any other dismissal) also cancels.
		notify('warning', tf('editor.save.one.confirm', label), [
			{ label: 'Save', run: () => settle('save') },
			{ label: "Don't Save", run: () => settle('discard') },
			{ label: 'Cancel', run: () => settle('cancel') }
		], () => settle('cancel'));
	});
}

/** The dirty concern of EditorGroup — assigned onto the prototype by the module facade. */

/** Windows compares disk paths case-insensitively and in one separator dialect: a diff's
 *  save path keeps the repo side's forward slashes (`joinPath` rewrites none), while a
 *  watcher batch's `joinRepo` spells every level in the root's own separator — the same
 *  file must match under both spellings. A POSIX path compares as it is. */
function sameDiskPath(a: string, b: string): boolean {
	if (a.includes('\\') || b.includes('\\')) {
		return a.replace(/[\\/]+/g, '\\').toLowerCase() === b.replace(/[\\/]+/g, '\\').toLowerCase();
	}
	return a === b;
}

export const dirtyMethods: ThisType<EditorGroup> = {
	async save(editor?: Editor | null): Promise<void> {
		if (editor === undefined) editor = this.active;
		if (!editor || !editor.dirty) return;
		// A hex view's edits are patched byte-by-byte in place, not written as text.
		if (editor.hex) {
			if (!(await editor.hex.save())) notify('error', `Failed to save '${editor.label}'`);
			editor.dirty = editor.hex.isDirty;
			this.renderTabs();
			return;
		}
		// A plist editor writes its typed tree back in XML or Binary (bplist00) format.
		if (editor.plist && editor.input.kind === 'file') {
			if (!(await editor.plist.save())) return;
			editor.dirty = editor.plist.isDirty;
			this.renderTabs();
			this.flashSavedTab(editor);
			invalidateWorkspaceFileCache(editor.input.path);
			this.onFileSaved?.(editor.input.path);
			return;
		}
		// An editable diff writes its modified pane back to the working file the diff was
		// opened against (the same file, encoding and line endings it was read with). A file
		// that moved under the tab — saved in its own editor tab, edited elsewhere — is
		// never overwritten silently: the pane refuses until it is reloaded.
		if (editor.input.kind === 'diff') {
			const view = editor.view ?? editor.merge?.b;
			const path = editor.diffSavePath;
			if (!view || !path) return;
			const savedDoc = view.state.doc;
			let disk: FileContents | null = null;
			try {
				disk = await readFileRaw(path);
			} catch {
				// Unreadable (or gone): the write below surfaces the real error.
			}
			if (disk?.contents !== null && disk?.contents !== undefined && disk.contents.replace(/\r\n?/g, '\n') !== editor.savedDoc?.toString()) {
				notify('warning', tf('editor.conflict.saveBlocked', basename(path)));
				return;
			}
			try {
				await writeFile(path, savedDoc.toString(), editor.encoding ?? 'utf8', editor.eol ?? 'lf');
			} catch (error) {
				notify('error', `Failed to save '${editor.label}': ${String(error)}`);
				return;
			}
			editor.savedDoc = savedDoc;
			const dirty = !this.bufferAtSavedState(editor);
			if (dirty !== editor.dirty) {
				editor.dirty = dirty;
				this.renderTabs();
			}
			this.flashSavedTab(editor);
			// The write changed the file on disk: Go to Definition must not jump by the text
			// the definition search cached there before it.
			invalidateWorkspaceFileCache(path);
			this.onFileSaved?.(path);
			return;
		}
		// A windowed editor's document lives in the backend: the save writes it from there,
		// so nothing the size of the file ever crosses the IPC. The tab's encoding and EOL
		// choice (Save with Encoding, the EOL pick) ride along as the write's override.
		if (editor.doc && editor.input.kind === 'file') {
			// A failed save (the view reports the error) leaves the tab dirty and its
			// backup in place, exactly like a failed write_file below.
			if (!(await editor.doc.save(editor.encoding, editor.eol))) return;
			editor.dirty = false;
			this.renderTabs();
			this.clearSaveConflict(editor);
			this.flashSavedTab(editor);
			this.forgetBackup(editor);
			invalidateWorkspaceFileCache(editor.input.path);
			// The saved text changed the file's symbol set: the outline re-runs against it
			// (VS Code's outline follows the save) — only where an outline is mounted, so a
			// windowed or fast-view tab never grows one on a save.
			if (editor.outline) this.updateOutline(editor);
			this.onFileSaved?.(editor.input.path);
			return;
		}
		if (editor.input.kind !== 'file' || !editor.view) return;
		if (this.onWillSaveFile) {
			const preEdits = await this.onWillSaveFile(editor.input.path, editor.view.state.doc.toString()).catch(() => []);
			if (preEdits.length > 0 && editor.view && this.open.includes(editor)) {
				const doc = editor.view.state.doc;
				const position = (line: number, character: number): number => {
					const target = doc.line(Math.max(1, Math.min(line, doc.lines)));
					return Math.min(target.from + Math.max(0, character), target.to);
				};
				const changes = [...preEdits]
					.sort((a, b) => (a.startLine - b.startLine) || (a.startCharacter - b.startCharacter))
					.reverse()
					.map((edit) => {
						const from = Math.min(position(edit.startLine, edit.startCharacter), doc.length);
						const to = Math.max(from, Math.min(position(edit.endLine, edit.endCharacter), doc.length));
						return { from, to, insert: edit.newText };
					});
				editor.view.dispatch({ changes });
			}
		}
		// The saved baseline is the buffer as it crosses this line: an edit landing while
		// the write runs leaves the buffer past what disk now holds, and the tab must stay
		// dirty for it.
		const savedDoc = editor.view.state.doc;
		const contents = savedDoc.toString();
		try {
			await writeFile(editor.input.path, contents, editor.encoding ?? 'utf8', editor.eol ?? 'lf');
		} catch (error) {
			notify('error', `Failed to save '${editor.label}': ${String(error)}`);
			return;
		}
		editor.savedDoc = savedDoc;
		editor.savedEol = editor.eol;
		editor.savedEncoding = editor.encoding;
		const dirty = !this.bufferAtSavedState(editor);
		if (dirty !== editor.dirty) {
			editor.dirty = dirty;
			this.renderTabs();
		}
		// A saved baseline is the disk again: whatever conflict the tab carried is settled
		// the strong way — this side's text won (§7.3's "keep my version" is implicit in
		// every save).
		this.clearSaveConflict(editor);
		this.flashSavedTab(editor);
		if (!editor.dirty) this.forgetBackup(editor);
		// The write changed the file on disk: Go to Definition must not jump by the text
		// the definition search cached there before it.
		invalidateWorkspaceFileCache(editor.input.path);
		// The saved text changed the file's symbol set: the outline re-runs against it
		// (VS Code's outline follows the save) — only where an outline is mounted.
		if (editor.outline) this.updateOutline(editor);
		this.onFileSaved?.(editor.input.path);
	},

	async saveAll(): Promise<void> {
		for (const editor of this.open) if (editor.dirty) await this.save(editor);
	},

	/** VS Code's Save As: a dialog picks the target, the buffer is written there in the
	 *  editor's own encoding and line endings, and the tab becomes the new file — input,
	 *  label, icon, id, the history stops that hold the old input, and a fresh saved
	 *  baseline (the write above), so the tab lands clean. The old file keeps what disk
	 *  already held; the tab's previous path is simply no longer held. */
	async saveAs(editor?: Editor | null): Promise<void> {
		if (editor === undefined) editor = this.active;
		if (!editor || editor.input.kind !== 'file' || !editor.view) return;
		const target = await saveDialog({ defaultPath: editor.input.path });
		if (!target || target === editor.input.path) return;
		// The saved baseline is the buffer as it crosses this line (save()'s invariant): an
		// edit landing while the write runs leaves the buffer past what disk now holds, and
		// the tab must stay dirty for it — reading the view back after the await would mark
		// that edit saved and lose it on close.
		const savedDoc = editor.view.state.doc;
		const contents = savedDoc.toString();
		try {
			await writeFile(target, contents, editor.encoding ?? 'utf8', editor.eol ?? 'lf');
		} catch (error) {
			notify('error', `Failed to save '${editor.label}': ${String(error)}`);
			return;
		}
		// A tab already holds the target: the write stands and that tab is the file's home —
		// rebinding here would put two tabs on one path.
		if (this.open.some((candidate) => candidate !== editor && candidate.input.kind === 'file' && samePath(candidate.input.path, target))) {
			notify('warning', tf('editor.saveAs.alreadyOpen', target));
			return;
		}
		const previousInput = editor.input;
		editor.input = { kind: 'file', path: target };
		editor.label = basename(target);
		editor.iconClass = fileIcon(editor.label);
		editor.id = inputId(editor.input);
		// The history's stops hold the editor's input by identity: Back from the renamed tab
		// must land on the new path (pathRenamed carries the same mechanics).
		for (const entry of this.navHistory) {
			if (entry.input === previousInput) entry.input = editor.input;
		}
		void backupClear(previousInput.path).catch(() => undefined);
		editor.savedDoc = savedDoc;
		editor.savedEol = editor.eol;
		editor.savedEncoding = editor.encoding;
		// An edit typed while the write ran sits past the baseline: the tab stays dirty for
		// it — save()'s recompute, not a blind clean — so closing can never silently lose it.
		editor.dirty = !this.bufferAtSavedState(editor);
		this.renderTabs();
		this.emitActive();
		// The write changed the target on disk: Go to Definition must not jump by the text
		// the definition search read there before it.
		invalidateWorkspaceFileCache(target);
		// The tab is the new file now: the outline re-runs against it where one is mounted.
		if (editor.outline) this.updateOutline(editor);
		this.onFileSaved?.(target);
	},

	async saveByPath(path: string): Promise<boolean> {
		const editor = this.open.find((candidate) => candidate.input.kind === 'file' && samePath(candidate.input.path, path));
		if (!editor) return false;
		await this.save(editor);
		return !editor.dirty;
	},

	async saveWithEncoding(encoding: string): Promise<void> {
		const editor = this.active;
		// A windowed editor has no in-page view, but its save takes the choice as an
		// override — refusing on `editor.view` alone made Save with Encoding a no-op there.
		if (!editor || editor.input.kind !== 'file' || (!editor.view && !editor.doc)) return;
		editor.encoding = encoding;
		editor.dirty = true;
		await this.save(editor);
		this.emitActive();
	},

	async reopenWithEncoding(encoding: string): Promise<void> {
		const editor = this.active;
		if (!editor || editor.input.kind !== 'file' || !editor.view) return;
		if (editor.dirty) {
			const choice = await askToSave(editor.label);
			if (choice === 'cancel') return;
			if (choice === 'save') {
				await this.save(editor);
				if (editor.dirty) return; // the save failed and was reported
			}
		}
		// The guard needs the view as it was when the read left: capturing it after the await
		// compares it against itself and never fires, and edits typed during the read would be
		// wiped by the redecode (reloadIfClean carries the same pattern, correctly).
		const view = editor.view;
		let file: FileContents;
		try {
			file = await readFileRaw(editor.input.path, encoding);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (file.contents === null) return;
		// The read was async: bail when the tab closed or its view was rebuilt meanwhile,
		// so the redecode cannot wipe what is on screen now.
		if (!view || editor.view !== view || !this.open.includes(editor)) return;
		editorState.cm?.replaceDocument(view, file.contents);
		editor.dirty = false;
		editor.encoding = file.encoding ?? encoding;
		editor.eol = file.eol ?? editor.eol;
		// The reopened text is the new saved baseline, read with these line endings and
		// this encoding.
		editor.savedDoc = view.state.doc;
		editor.savedEol = editor.eol;
		editor.savedEncoding = editor.encoding;
		this.forgetBackup(editor);
		this.renderTabs();
		this.emitActive();
	},

	setEol(eol: 'lf' | 'crlf'): void {
		const editor = this.active;
		// Same as saveWithEncoding: the windowed editor carries the choice on its save.
		if (!editor || editor.input.kind !== 'file' || (!editor.view && !editor.doc) || editor.eol === eol) return;
		editor.eol = eol;
		editor.dirty = true;
		this.renderTabs();
		this.onEdited(editor);
		this.emitActive();
	},

	hasDirtyEditors(): boolean {
		return this.open.some((e) => e.dirty);
	},

	dirtyLabels(): string[] {
		return this.open.filter((e) => e.dirty).map((e) => e.label);
	},

	async settleDirty(choice: 'save' | 'discard'): Promise<boolean> {
		for (const editor of [...this.open]) {
			// A pinned tab is sticky: no bulk settle may save or discard its buffer — the
			// bulk close that follows skips it, so its unsaved changes must survive.
			if (!editor.dirty || editor.pinned) continue;
			if (choice === 'save') {
				await this.save(editor);
				if (editor.dirty) return false; // the save failed and was reported
			} else {
				editor.dirty = false;
				this.forgetBackup(editor);
			}
		}
		return true;
	},

	async close(editor?: Editor): Promise<void> {
		if (editor === undefined) editor = this.active!;
		if (!editor) return;
		if (editor.dirty) {
			const choice = await askToSave(editor.label);
			if (choice === 'cancel') return;
			if (choice === 'save') {
				await this.save(editor);
				if (editor.dirty) return; // the save failed and was reported
			}
		}
		const index = this.open.indexOf(editor);
		if (index === -1) return;
		this.open.splice(index, 1);
		if (editor.dirty) this.forgetBackup(editor); // discarded on purpose: nothing to recover
		editor.view?.destroy();
		editor.merge?.destroy();
		editor.diffObserver?.disconnect();
		editor.folderCompare?.dispose();
		editor.fast?.dispose();
		editor.onClose?.();
		editor.pane.remove();
		this.forget(editor);
		this.onEditorClosed?.(editor);
		this.activateSuccessor(editor, index);
		if (editor.input.kind === 'file') this.onDocumentClosed?.(editor.input.path);
	},

	closeById(id: string): boolean {
		const editor = this.open.find((e) => e.id === id);
		if (!editor) return false;
		void this.close(editor);
		return true;
	},

	async closeAll(): Promise<boolean> {
		// Several dirty files get one prompt (VS Code's), not one per file. A pinned tab is
		// sticky: no bulk close touches it, only its own Close does.
		const dirty = this.open.filter((e) => !e.pinned && e.dirty).map((e) => e.label);
		if (dirty.length > 1) {
			const choice = await askToSaveMany(dirty);
			if (choice === 'cancel' || !(await this.settleDirty(choice))) return false;
		}
		for (const editor of [...this.open]) {
			if (editor.pinned) continue;
			await this.close(editor);
			if (this.open.includes(editor)) return false; // cancelled
		}
		return true;
	},

	async closeOthers(keep: Editor): Promise<void> {
		for (const editor of [...this.open]) {
			if (editor === keep || editor.pinned) continue;
			await this.close(editor);
		}
	},

	async closeToTheRight(from: Editor): Promise<void> {
		for (const editor of this.open.slice(this.open.indexOf(from) + 1)) {
			if (editor.pinned) continue;
			await this.close(editor);
		}
	},

	async closeSaved(): Promise<void> {
		for (const editor of [...this.open]) {
			if (editor.dirty || editor.pinned) continue;
			await this.close(editor);
		}
	},

	onEdited(editor: Editor): void {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		this.refreshPreviews(path);
		if (editor.view) {
			const view = editor.view;
			this.onDocumentEdited?.(path, () => view.state.doc.toString());
		}
		const backup = this.backupTimers.get(editor.id);
		if (backup !== undefined) window.clearTimeout(backup);
		// Backing a large document up is one whole-document `toString()` plus one whole-file
		// transfer: at keystroke cadence that is visible jank, so large documents back up on
		// a slower clock (and still on save and on close).
		const large = (editor.view?.state.doc.length ?? 0) > LARGE_DOC_CHARS;
		this.backupTimers.set(editor.id, window.setTimeout(() => {
			this.backupTimers.delete(editor.id);
			if (!editor.dirty || !editor.view || editor.input.kind !== 'file') return;
			// The path is read when the timer fires, not when the edit was made: a rename
			// in between retargets the backup with the editor.
			void backupWrite(editor.input.path, editor.view.state.doc.toString()).catch(() => undefined);
		}, large ? LARGE_BACKUP_DELAY_MS : BACKUP_DELAY_MS));
		if (settings.autoSave === 'afterDelay') {
			const pending = this.autoSaveTimers.get(editor.id);
			if (pending !== undefined) window.clearTimeout(pending);
			this.autoSaveTimers.set(editor.id, window.setTimeout(() => {
				this.autoSaveTimers.delete(editor.id);
				void this.save(editor);
			}, Math.max(100, settings.autoSaveDelay)));
		}
	},

	onWindowBlur(): void {
		if (settings.autoSave === 'onFocusChange' || settings.autoSave === 'onWindowChange') void this.saveAll();
	},

	onEditorBlur(editor: Editor): void {
		if (settings.autoSave === 'onFocusChange' && editor.dirty) void this.save(editor);
	},

	async restoreBackup(path: string, contents: string): Promise<boolean> {
		await this.openFile(path);
		const editor = this.open.find((e) => e.input.kind === 'file' && e.input.path === path);
		if (editor?.doc) {
			await editor.doc.replaceText(contents);
			editor.dirty = true;
			this.renderTabs();
			return true;
		}
		if (!editor?.view) return false;
		const current = editor.view.state.doc.toString();
		if (current !== contents) editor.view.dispatch({ changes: { from: 0, to: current.length, insert: contents } });
		editor.dirty = true;
		this.renderTabs();
		return true;
	},

	forgetBackup(editor: Editor): void {
		if (editor.input.kind !== 'file') return;
		const timer = this.backupTimers.get(editor.id);
		if (timer !== undefined) window.clearTimeout(timer);
		this.backupTimers.delete(editor.id);
		const autoSave = this.autoSaveTimers.get(editor.id);
		if (autoSave !== undefined) window.clearTimeout(autoSave);
		this.autoSaveTimers.delete(editor.id);
		void backupClear(editor.input.path).catch(() => undefined);
	},

	bufferAtSavedState(editor: Editor): boolean {
		// A merge (diff) view's buffer is its modified pane.
		const doc = editor.view?.state.doc ?? editor.merge?.b?.state.doc;
		if (!doc || editor.savedDoc === undefined) return false;
		return doc.eq(editor.savedDoc)
			&& (editor.eol ?? 'lf') === (editor.savedEol ?? 'lf')
			&& (editor.encoding ?? 'utf8') === (editor.savedEncoding ?? 'utf8');
	},

	async reloadIfClean(path: string): Promise<void> {
		// A text diff of this file follows the disk alongside its file tab (VS Code's diff
		// editor): a clean one re-reads both sides, a dirty one keeps its buffer exactly
		// like a dirty file tab does. Independent of the file-tab half below — a dirty file
		// tab (the save-conflict path) must not withhold the diff's reload.
		for (const diff of this.open) {
			if (diff.input.kind !== 'diff' || diff.dirty || !diff.diffSavePath || !diff.diffReload) continue;
			if (!sameDiskPath(diff.diffSavePath, path)) continue;
			void diff.diffReload();
		}
		const editor = this.open.find((e) => e.input.kind === 'file' && e.input.path === path);
		if (!editor || editor.dirty) return;
		// A windowed editor's document lives in the backend: it compares the file's stamp
		// there and reloads only when the disk really changed (a save's own watcher echo
		// reads as unchanged, so the cursor never jumps after a save).
		if (editor.doc) {
			await editor.doc.reload();
			return;
		}
		if (editor.image) {
			await editor.image.reload();
			return;
		}
		if (editor.media) {
			await editor.media.reload();
			return;
		}
		if (editor.plist) {
			await editor.plist.reload();
			return;
		}
		// A fast-view tab re-opens its file when the disk really moved (the view's own size
		// gate) — the reader's place is the scroll model's top and the re-open keeps it, so
		// the fresh rows land where the reader was instead of at the file head.
		if (editor.fast) {
			if (await editor.fast.reloadIfChanged()) this.flashReloadedTab(editor);
			return;
		}
		const view = editor.view;
		if (!view) return;
		try {
			const file = await readFileRaw(path);
			if (file.contents === null) return;
			// The read was async: the editor may have been closed, dirtied, or swapped to
			// another surface (hex, fast view) while it was in flight, and a stale
			// whole-document replace would then wipe what is on screen now.
			if (editor.dirty || !this.open.includes(editor) || editor.view !== view) return;
			const current = view.state.doc.toString();
			editor.encoding = file.encoding ?? editor.encoding;
			editor.eol = file.eol ?? editor.eol;
			// The document holds LF (CodeMirror normalises CRLF on insert) while the read
			// carries the file's decoded bytes verbatim: an unchanged CRLF file never compares
			// equal as-is, and every refresh - a window refocus among them - would rebuild the
			// whole document (a full re-highlight) and nudge the view for nothing.
			if (current === file.contents || current === file.contents.replace(/\r\n?/g, '\n')) return;
			editorState.cm?.replaceDocument(view, file.contents);
			editor.dirty = false;
			// The reloaded disk text is the saved baseline the dirty mark compares against.
			editor.savedDoc = view.state.doc;
			editor.savedEol = editor.eol;
			editor.savedEncoding = editor.encoding;
			this.renderTabs();
			this.refreshPreviews(path);
			// The silent reload's one sign (§7.3): the tab flashes that another device
			// wrote this file, and the hint goes again on its own.
			this.flashReloadedTab(editor);
		} catch {
			// Deleted meanwhile: the tab keeps its last contents, as VS Code does.
		}
	},

	/** The §7.3 conflict check: the watcher named a file this tab holds DIRTY — a clean
	 *  tab would have taken `reloadIfClean`'s silent reload, so the only remaining case
	 *  is the disk moving under unsaved changes. The watcher's echo of OUR OWN save reads
	 *  back the baseline this tab knows and is not a conflict; a disk that still equals
	 *  the buffer never was one. A windowed editor's document lives in the backend and
	 *  owns its own merge — not this bar's fight. */
	async markSaveConflict(path: string): Promise<void> {
		const editor = this.open.find((e) => e.input.kind === 'file' && e.input.path === path);
		if (!editor || !editor.dirty || !editor.view || editor.doc) return;
		if (editor.conflict) return; // the bar is already up; a newer write keeps it
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch {
			return;
		}
		if (file.contents === null) return;
		// The read was async: the tab may have closed, cleaned or settled meanwhile.
		if (!editor.dirty || editor.conflict || !this.open.includes(editor) || !editor.view) return;
		const mine = editor.view.state.doc.toString();
		const base = editor.savedDoc?.toString();
		const disk = file.contents;
		if (disk === mine || disk === base || disk === base?.replace(/\r\n?/g, '\n')) return;
		editor.conflict = true;
		this.renderSaveConflictBar(editor, file);
	},

	/** The three-way bar over a conflicted editor (§7.3): compare, take the disk version,
	 *  or keep mine (the next save overwrites). One bar per editor, replaced not stacked. */
	renderSaveConflictBar(editor: Editor, file: FileContents): void {
		if (editor.input.kind !== 'file') return;
		const disk = file.contents ?? '';
		const path = editor.input.path;
		editor.pane.querySelector('.conflict-bar')?.remove();
		const take = (): void => {
			const view = editor.view;
			if (view) {
				editorState.cm?.replaceDocument(view, disk);
				editor.dirty = false;
				editor.savedDoc = view.state.doc;
				editor.encoding = file.encoding ?? editor.encoding;
				editor.eol = file.eol ?? editor.eol;
				editor.savedEol = editor.eol;
				editor.savedEncoding = editor.encoding;
				this.forgetBackup(editor);
				this.renderTabs();
				this.refreshPreviews(path);
			}
			this.clearSaveConflict(editor);
		};
		const bar = el('div', 'conflict-bar', [
			el('span', 'conflict-bar-text', [t('editor.conflict.savedElsewhere')]),
			el('span', 'conflict-bar-actions', [
				el('button', '', [t('editor.conflict.compare')]),
				el('button', '', [t('editor.conflict.useDisk')]),
				el('button', '', [t('editor.conflict.keepMine')])
			])
		]);
		const [compare, useDisk, keepMine] = [...bar.querySelectorAll('button')];
		compare?.addEventListener('click', () => {
			void this.openDiff({
				kind: 'diff',
				id: `conflict:${path}`,
				title: editor.label,
				left: { revision: '*', path, label: t('editor.conflict.diskSide'), content: disk, exists: true, local: true },
				right: { revision: '*', path, label: t('editor.conflict.mineSide'), content: editor.view?.state.doc.toString() ?? '', exists: true, local: true }
			});
		});
		useDisk?.addEventListener('click', take);
		keepMine?.addEventListener('click', () => this.clearSaveConflict(editor));
		editor.pane.prepend(bar);
	},

	/** The conflict is settled (saved, the disk version taken, or "keep mine" chosen): the
	 *  bar goes, the mark with it. */
	clearSaveConflict(editor: Editor): void {
		if (!editor.conflict && !editor.pane.querySelector('.conflict-bar')) return;
		editor.conflict = false;
		editor.pane.querySelector('.conflict-bar')?.remove();
	},

	/** The clean reload's own hint (§7.3): a distinct flash, 1.5 s, with the tab's title
	 *  telling what happened while the pointer rests on it. */
	flashReloadedTab(editor: Editor): void {
		const at = this.open.indexOf(editor);
		if (at < 0) return;
		const tab = this.tabs.children[at] as HTMLElement | undefined;
		if (!tab) return;
		const previous = tab.title;
		tab.classList.add('external-reload');
		tab.title = t('editor.conflict.reloaded');
		window.setTimeout(() => {
			tab.classList.remove('external-reload');
			tab.title = previous;
		}, 1500);
	},

	pathRenamed(from: string, to: string): void {
		for (const editor of this.open) {
			const kind = editor.input.kind;
			// Hex and markdown-preview tabs are views over a file too: they follow the rename.
			if (kind !== 'file' && kind !== 'hex' && kind !== 'markdown') continue;
			const path = editor.input.path;
			if (path !== from && !toPosix(path).startsWith(toPosix(from) + '/')) continue;
			const updated = to + path.slice(from.length);
			const previousId = editor.id;
			const previousInput = editor.input;
			if (kind === 'file') {
				editor.input = { kind: 'file', path: updated };
				editor.label = basename(updated);
				editor.iconClass = fileIcon(editor.label);
			} else if (kind === 'hex') {
				editor.input = { kind: 'hex', path: updated };
				editor.label = `Hex ${basename(updated)}`;
			} else {
				editor.input = { kind: 'markdown', path: updated };
				editor.label = `Preview ${basename(updated)}`;
			}
			editor.id = inputId(editor.input);
			// The history's stops hold the editor's input by identity: Back to a renamed file
			// must land on the new path (a closed tab would otherwise reopen the old one),
			// and the cursor bookkeeping in `activate` matches stops by that identity too.
			for (const entry of this.navHistory) {
				if (entry.input === previousInput) entry.input = editor.input;
			}
			// The hex and plist views cache their own path copy for saves.
			editor.hex?.setPath(updated);
			editor.plist?.setPath(updated);
			// Timers are keyed by the editor id: pending backup / auto-save / preview
			// refreshes move to the new id so they can still be found and cleared.
			for (const timers of [this.backupTimers, this.autoSaveTimers, this.previewTimers]) {
				const timer = timers.get(previousId);
				if (timer !== undefined) {
					timers.delete(previousId);
					timers.set(editor.id, timer);
				}
			}
		}
		// Stops of tabs closed before the rename hold their own input objects: respelled by
		// path, so Back reopens the file under its new name rather than failing on the old.
		for (const entry of this.navHistory) {
			const kind = entry.input.kind;
			if (kind !== 'file' && kind !== 'hex' && kind !== 'markdown') continue;
			const path = entry.input.path;
			if (path !== from && !toPosix(path).startsWith(toPosix(from) + '/')) continue;
			entry.input = { ...entry.input, path: to + path.slice(from.length) };
		}
		this.update();
	},

	async pathDeleted(path: string): Promise<void> {
		for (const editor of [...this.open]) {
			if (editor.input.kind !== 'file') continue;
			const target = editor.input.path;
			if (target === path || toPosix(target).startsWith(toPosix(path) + '/')) {
				editor.dirty = false;
				await this.close(editor);
			}
		}
	},

	flashSavedTab(editor: Editor): void {
		const at = this.open.indexOf(editor);
		if (at < 0) return;
		const tab = this.tabs.children[at] as HTMLElement | undefined;
		if (!tab) return;
		tab.classList.add('just-saved');
		window.setTimeout(() => tab.classList.remove('just-saved'), 200);
	},
};
