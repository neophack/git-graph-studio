// The viewer mounting paths: the CodeMirror/text, windowed, hex, image-viewer and CAN-text
// mounts, the fast-view swaps and the text services attach — called from the open
// orchestration (open.ts), split out so neither file outgrows the other.

import { type FileContents, type FileProbe, fileProbe } from '../../platform/ipc/fs';
import { symbolLookup, symbolMemberLookup, symbolScopeLookup } from '../../platform/ipc/symbols';
import { declaredLanguageName } from '../extensions';
import { loadDataViews, loadCanViews, loadDbcView, loadDevTreeView, loadEmbeddedView, loadEditorExtensions, loadFastView, loadHexView, loadImageView, loadMediaView, loadMergeEditor, loadPlistView } from '../../platform/lazy';
import { t } from '../../platform/i18n';
import { settings } from '../../platform/settings';
import { basename, el, icon, notify, showContextMenu, toPosix } from '../../platform/ui/index';
import type { EditorView } from '@codemirror/view';
import { hook } from '../../platform/hooks';
import { readFileRaw } from './shared';
import { WHOLE_FILE_EDITOR_BYTES, WINDOWED_EDIT_BYTES, loadDocEdit, textEditor } from './open';
import type { Editor } from './inputs';

/** The mounting concern of EditorGroup — assigned onto the prototype by the module facade. */
export const mountMethods: ThisType<import('./group').EditorGroup> = {
	async tryMountFastView(editor: Editor, parent: HTMLElement = editor.pane, indexed = false, onEdit?: () => void): Promise<boolean> {
		if (editor.input.kind !== 'file') return false;
		const { FastView } = await loadFastView();
		const view = new FastView(parent, onEdit ? { onEdit } : {});
		if (!(await view.openFile(editor.input.path, { indexed }))) {
			view.dispose();
			return false;
		}
		editor.fast = view;
		editor.languageName = view.languageName ?? undefined;
		return true;
	},

	async tryMountDocEdit(editor: Editor, parent: HTMLElement = editor.pane): Promise<boolean> {
		if (editor.input.kind !== 'file') return false;
		const { EditableDocView } = await loadDocEdit();
		const view = new EditableDocView(parent);
		if (!(await view.openFile(editor.input.path))) {
			view.dispose();
			return false;
		}
		view.onChanged = (clean) => {
			// The backend's verdict — the rope is back at what the file holds on disk — is
			// the tab's dirty mark: an undo (or a delete) that returns the buffer to the
			// saved text clears it, exactly as the full editor's own comparison does.
			if (clean) {
				if (editor.dirty) {
					editor.dirty = false;
					this.forgetBackup(editor);
					this.renderTabs();
				}
				return;
			}
			if (!editor.dirty) {
				editor.dirty = true;
				this.renderTabs();
			}
			// Hot-exit backups are written backend-side by the view itself; only the
			// delayed auto-save rides through the group like any editor's.
			if (settings.autoSave === 'afterDelay') {
				const pending = this.autoSaveTimers.get(editor.id);
				if (pending !== undefined) window.clearTimeout(pending);
				this.autoSaveTimers.set(editor.id, window.setTimeout(() => {
					this.autoSaveTimers.delete(editor.id);
					void this.save(editor);
				}, Math.max(100, settings.autoSaveDelay)));
			}
		};
		view.onSaveRequest = () => void this.save(editor);
		view.onStatusChange = () => this.emitActive();
		view.onSaveProgress = (progress) => this.onSaveProgress?.(progress);
		editor.doc = view;
		// The open's detection rides the tab like the full editor's read does: a plain save
		// writes it back, Save with Encoding / the EOL pick override it.
		editor.encoding = view.encoding;
		editor.eol = view.eol;
		editor.languageName = view.languageName ?? undefined;
		editor.onClose = () => editor.doc?.dispose();
		return true;
	},

	async swapFastToWholeEditor(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.fast) return;
		const path = editor.input.path;
		try {
			const probe = await fileProbe(path);
			if (probe.size > WHOLE_FILE_EDITOR_BYTES) {
				notify('info', t('viewer.tooLargeWholeFile') + basename(path));
				return;
			}
		} catch {
			// No verdict on the size: the read below answers with the real error.
		}
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (file.binary || file.contents === null) {
			// The file changed under the view (the probe saw text, this read does not).
			notify('info', t('viewer.readOnlyFallback') + basename(path));
			return;
		}
		const parent = editor.fast.root.parentElement ?? editor.pane;
		editor.fast.dispose();
		editor.fast = undefined;
		editor.encoding = file.encoding ?? 'utf8';
		editor.eol = file.eol ?? 'lf';
		await this.mountTextEditor(editor, file.contents, parent);
		this.attachMergeSupport(editor);
		this.updateOutline(editor);
		this.emitActive();
	},

	async swapCanRawToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.canraw) return;
		editor.canraw.dispose();
		editor.canraw = undefined;
		editor.onClose = undefined;
		editor.pane.replaceChildren();
		await this.mountCanTextForm(editor);
		this.emitActive();
	},

	async mountCanTextForm(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		const frames = el('button', 'button secondary can-frames', [icon('pulse'), ' Frames']);
		frames.title = 'Switch back to the CAN frame view';
		frames.addEventListener('click', () => void this.swapTextToCanRaw(editor));
		const pathChip = el('span', 'can-path', [path]);
		pathChip.title = path;
		const bar = el('div', 'hex-toolbar can-text-bar', [pathChip, el('span', 'hex-toolbar-sep'), frames]);
		// The bar and the editor share a wrapper: the fast viewer styles itself
		// `position: absolute; inset: 0`, which would otherwise cover the bar outright.
		const wrap = el('div', 'can-text-wrap', [bar]);
		editor.pane.append(wrap);
		let probe: FileProbe | null = null;
		try {
			probe = await fileProbe(path);
		} catch {
			probe = null; // `read_file` below reports the real error
		}
		// A large log edits in the windowed editor whatever its size — no read-only wall.
		// A minified one (few enormous lines) or a document the rope backend refuses opens
		// in the indexed fast viewer instead, still offering the whole-file editor through
		// its Edit button.
		if (probe !== null && probe.size > hook('openThreshold')(WINDOWED_EDIT_BYTES)) {
			if (!probe.longLines && (await this.tryMountDocEdit(editor, wrap))) return;
			if (await this.tryMountFastView(editor, wrap, true, () => void this.swapFastToWholeEditor(editor))) {
				if (!probe.longLines) notify('info', t('viewer.readOnlyFallback') + basename(path));
				return;
			}
		}
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (file.binary || file.contents === null) {
			// A binary "text form" (a .blf whose Raw button was pressed) is the hex viewer,
			// inside the wrapper so the path bar with the Frames button stays above it.
			await this.mountHexView(editor, wrap);
		} else {
			editor.encoding = file.encoding ?? 'utf8';
			editor.eol = file.eol ?? 'lf';
			await this.mountTextEditor(editor, file.contents, wrap);
			this.attachMergeSupport(editor);
			this.updateOutline(editor);
		}
	},

	async swapTextToCanRaw(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToCanRaw(editor);
			return;
		}
		const { CanRawView } = await loadCanViews();
		if (!this.open.includes(editor) || editor.canraw) return; // closed, or swapped meanwhile
		editor.view?.destroy();
		editor.view = undefined;
		editor.fast?.dispose();
		editor.fast = undefined;
		editor.doc?.dispose();
		editor.doc = undefined;
		// The text form of a binary log is the hex viewer (the Raw button's landing); its
		// observer and slab caches must go with the swap back.
		editor.hex?.destroy();
		editor.hex = undefined;
		editor.mergeToolbar = undefined;
		editor.outline?.remove();
		editor.outline = undefined;
		editor.pane.classList.remove('has-outline');
		editor.pane.replaceChildren();
		const path = editor.input.path;
		editor.languageName = 'CAN Log';
		editor.canraw = new CanRawView(path, {
			onAnalyze: () => this.openCanStats(path),
			onEditText: () => void this.swapCanRawToText(editor)
		});
		editor.pane.appendChild(editor.canraw.root);
		editor.onClose = () => editor.canraw?.dispose();
		this.emitActive();
	},

	/* The data table's text form: the same one-button journey the CAN trace has — the
	 * table's Text button swaps this tab to the editable text, and the bar's Table button
	 * swaps it back (the .csv shares `.can-text-wrap` / `.can-text-bar`'s generic layout). */

	async swapCsvToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.csv) return;
		editor.csv.dispose();
		editor.csv = undefined;
		editor.onClose = undefined;
		editor.pane.replaceChildren();
		await this.mountCsvTextForm(editor);
		this.emitActive();
	},

	async mountCsvTextForm(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		const table = el('button', 'button secondary can-frames', [icon('table'), ` ${t('csv.table')}`]);
		table.title = t('csv.text.backTitle');
		table.addEventListener('click', () => void this.swapTextToCsv(editor));
		const pathChip = el('span', 'can-path', [path]);
		pathChip.title = path;
		const bar = el('div', 'hex-toolbar can-text-bar', [pathChip, el('span', 'hex-toolbar-sep'), table]);
		// The bar and the editor share a wrapper: the fast viewer styles itself
		// `position: absolute; inset: 0`, which would otherwise cover the bar outright.
		const wrap = el('div', 'can-text-wrap', [bar]);
		editor.pane.append(wrap);
		let probe: FileProbe | null = null;
		try {
			probe = await fileProbe(path);
		} catch {
			probe = null; // `read_file` below reports the real error
		}
		// A large export edits in the windowed editor whatever its size — no read-only
		// wall. A minified one (few enormous lines) or a document the rope backend
		// refuses opens in the indexed fast viewer instead, still offering the whole-file
		// editor through its Edit button.
		if (probe !== null && probe.size > hook('openThreshold')(WINDOWED_EDIT_BYTES)) {
			if (!probe.longLines && (await this.tryMountDocEdit(editor, wrap))) return;
			if (await this.tryMountFastView(editor, wrap, true, () => void this.swapFastToWholeEditor(editor))) {
				if (!probe.longLines) notify('info', t('viewer.readOnlyFallback') + basename(path));
				return;
			}
		}
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (file.binary || file.contents === null) {
			await this.mountHexView(editor, wrap);
		} else {
			editor.encoding = file.encoding ?? 'utf8';
			editor.eol = file.eol ?? 'lf';
			await this.mountTextEditor(editor, file.contents, wrap);
			this.attachMergeSupport(editor);
			this.updateOutline(editor);
		}
	},

	/* The CAN database's and the device tree's text forms: the same one-button
	 * journey the CSV has — a Text button swaps the structured tab to the editable
	 * text, the bar's structured button swaps it back. The two share the helper; the
	 * bars differ only in their button's label and its swap. */

	async swapDbcToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.dbc) return;
		editor.dbc.dispose();
		editor.dbc = undefined;
		editor.onClose = undefined;
		editor.pane.replaceChildren();
		await this.mountDbcTextForm(editor);
		this.emitActive();
	},

	async mountDbcTextForm(editor: Editor): Promise<void> {
		const back = () => el('button', 'button secondary can-text', [icon('database'), ` ${t('dbc.text.back')}`]) as HTMLButtonElement;
		await this.mountStructuredTextForm(editor, back, () => void this.swapTextToDbc(editor), 'dbc-database');
	},

	async swapTextToDbc(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToDbc(editor);
			return;
		}
		const { DbcView } = await loadDbcView();
		if (!this.open.includes(editor) || editor.dbc) return; // closed, or swapped meanwhile
		await this.teardownForStructuredSwap(editor);
		editor.pane.classList.add('dbc-database');
		editor.dbc = new DbcView(editor.input.path, { onEditText: () => void this.swapDbcToText(editor) });
		editor.pane.appendChild(editor.dbc.root);
		editor.onClose = () => editor.dbc?.dispose();
		this.emitActive();
	},

	async swapDevTreeToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.devtree) return;
		editor.devtree.dispose();
		editor.devtree = undefined;
		editor.onClose = undefined;
		editor.pane.replaceChildren();
		await this.mountDevTreeTextForm(editor);
		this.emitActive();
	},

	async mountDevTreeTextForm(editor: Editor): Promise<void> {
		const back = () => el('button', 'button secondary can-text', [icon('graph-scatter'), ` ${t('dt.text.back')}`]) as HTMLButtonElement;
		await this.mountStructuredTextForm(editor, back, () => void this.swapTextToDevTree(editor), 'devtree');
	},

	async swapTextToDevTree(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToDevTree(editor);
			return;
		}
		const { DevTreeView } = await loadDevTreeView();
		if (!this.open.includes(editor) || editor.devtree) return; // closed, or swapped meanwhile
		await this.teardownForStructuredSwap(editor);
		editor.pane.classList.add('devtree');
		editor.devtree = new DevTreeView(editor.input.path, { onEditText: () => void this.swapDevTreeToText(editor) });
		editor.pane.appendChild(editor.devtree.root);
		editor.onClose = () => editor.devtree?.dispose();
		this.emitActive();
	},

	async swapPlistToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.plist) return;
		if (editor.dirty) {
			await this.save(editor);
			if (editor.dirty) return;
		}
		editor.plist.dispose();
		editor.plist = undefined;
		editor.onClose = undefined;
		editor.pane.classList.remove('plist');
		editor.pane.replaceChildren();
		await this.mountPlistTextForm(editor);
		this.emitActive();
	},

	async mountPlistTextForm(editor: Editor): Promise<void> {
		const back = () => el('button', 'button secondary can-text', [icon('list-tree'), ` ${t('plist.text.back')}`]) as HTMLButtonElement;
		await this.mountStructuredTextForm(editor, back, () => void this.swapTextToPlist(editor), 'plist');
	},

	async swapTextToPlist(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToPlist(editor);
			return;
		}
		const { PlistView } = await loadPlistView();
		if (!this.open.includes(editor) || editor.plist) return;
		await this.teardownForStructuredSwap(editor);
		editor.languageName = 'Property List';
		editor.pane.classList.add('plist');
		const path = editor.input.path;
		editor.plist = new PlistView(path, {
			onDirtyChange: (dirty) => {
				editor.dirty = dirty;
				this.renderTabs();
			},
			onEditText: () => void this.swapPlistToText(editor),
			onOpenHex: () => void this.openHex(path)
		});
		editor.pane.appendChild(editor.plist.root);
		editor.onClose = () => editor.plist?.dispose();
		this.emitActive();
	},

	async swapEmbeddedToText(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file' || !editor.embedded) return;
		editor.embedded.dispose();
		editor.embedded = undefined;
		editor.onClose = undefined;
		editor.pane.replaceChildren();
		await this.mountEmbeddedTextForm(editor);
		this.emitActive();
	},

	async mountEmbeddedTextForm(editor: Editor): Promise<void> {
		const back = () => el('button', 'button secondary can-text', [icon('circuit-board'), ' Inspector']) as HTMLButtonElement;
		await this.mountStructuredTextForm(editor, back, () => void this.swapTextToEmbedded(editor), 'embedded');
	},

	async swapTextToEmbedded(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToEmbedded(editor);
			return;
		}
		const { EmbeddedView } = await loadEmbeddedView();
		if (!this.open.includes(editor) || editor.embedded) return;
		await this.teardownForStructuredSwap(editor);
		editor.pane.classList.add('embedded');
		editor.embedded = new EmbeddedView(editor.input.path, { onEditText: () => void this.swapEmbeddedToText(editor) });
		editor.pane.appendChild(editor.embedded.root);
		editor.onClose = () => editor.embedded?.dispose();
		this.emitActive();
	},

	/** The shared body of both swaps back to text: the bar with the structured view's
	 *  return button over the file's ordinary text mount (the CSV form's shape, with
	 *  the button's label and target the caller's). */
	async mountStructuredTextForm(editor: Editor, backButton: () => HTMLButtonElement, onBack: () => void, paneClass: string): Promise<void> {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		const back = backButton();
		back.title = t(paneClass === 'dbc-database' ? 'dbc.text.backTitle' : paneClass === 'plist' ? 'plist.text.backTitle' : 'dt.text.backTitle');
		back.addEventListener('click', onBack);
		const pathChip = el('span', 'can-path', [path]);
		pathChip.title = path;
		const bar = el('div', 'hex-toolbar can-text-bar', [pathChip, el('span', 'hex-toolbar-sep'), back]);
		const wrap = el('div', 'can-text-wrap', [bar]);
		editor.pane.replaceChildren(wrap);
		let probe: FileProbe | null = null;
		try {
			probe = await fileProbe(path);
		} catch {
			probe = null; // `read_file` below reports the real error
		}
		if (probe !== null && probe.size > hook('openThreshold')(WINDOWED_EDIT_BYTES)) {
			if (!probe.longLines && (await this.tryMountDocEdit(editor, wrap))) return;
			if (await this.tryMountFastView(editor, wrap, true, () => void this.swapFastToWholeEditor(editor))) {
				if (!probe.longLines) notify('info', t('viewer.readOnlyFallback') + basename(path));
				return;
			}
		}
		let file: FileContents;
		try {
			file = await readFileRaw(path);
		} catch (error) {
			notify('error', String(error));
			return;
		}
		if (file.binary || file.contents === null) {
			await this.mountHexView(editor, wrap);
		} else {
			editor.encoding = file.encoding ?? 'utf8';
			editor.eol = file.eol ?? 'lf';
			await this.mountTextEditor(editor, file.contents, wrap);
			this.attachMergeSupport(editor);
			this.updateOutline(editor);
		}
	},

	/** Everything a structured view's swap tears down: the text editor's mounts, the
	 *  outline, the pane class. The CSV's own swap keeps its copy. */
	async teardownForStructuredSwap(editor: Editor): Promise<void> {
		editor.view?.destroy();
		editor.view = undefined;
		editor.fast?.dispose();
		editor.fast = undefined;
		editor.doc?.dispose();
		editor.doc = undefined;
		editor.hex?.destroy();
		editor.hex = undefined;
		editor.mergeToolbar = undefined;
		editor.outline?.remove();
		editor.outline = undefined;
		editor.pane.classList.remove('has-outline');
		editor.pane.replaceChildren();
	},

	async swapTextToCsv(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		if (editor.dirty) {
			await this.save(editor);
			if (!editor.dirty) await this.swapTextToCsv(editor);
			return;
		}
		const { CsvView } = await loadDataViews();
		if (!this.open.includes(editor) || editor.csv) return; // closed, or swapped meanwhile
		editor.view?.destroy();
		editor.view = undefined;
		editor.fast?.dispose();
		editor.fast = undefined;
		editor.doc?.dispose();
		editor.doc = undefined;
		editor.hex?.destroy();
		editor.hex = undefined;
		editor.mergeToolbar = undefined;
		editor.outline?.remove();
		editor.outline = undefined;
		editor.pane.classList.remove('has-outline');
		editor.pane.replaceChildren();
		const path = editor.input.path;
		editor.languageName = 'CSV';
		editor.csv = new CsvView(path, {
			onEditText: () => void this.swapCsvToText(editor)
		});
		editor.pane.appendChild(editor.csv.root);
		editor.onClose = () => editor.csv?.dispose();
		this.emitActive();
	},

	async mountHexView(editor: Editor, parent: HTMLElement = editor.pane): Promise<void> {
		if (editor.input.kind !== 'file' && editor.input.kind !== 'hex') return;
		editor.languageName = 'Hex';
		const { HexView } = await loadHexView();
		const view = new HexView(editor.input.path, {
			onDirtyChange: (dirty) => {
				editor.dirty = dirty;
				this.renderTabs();
			}
		});
		editor.hex = view;
		// The view's observer and slab caches outlive the tab unless they're released.
		editor.onClose = () => view.destroy();
		editor.pane.classList.add('binary-hex');
		parent.appendChild(view.root);
		await view.load();
	},

	async mountImagePreview(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		editor.languageName = 'Image';
		const { ImageView } = await loadImageView();
		const view = new ImageView(path, {
			// The gallery browses in place: the folder's next image opens and this tab goes,
			// so a run through a folder leaves one tab, not fifty.
			onNavigate: (next) => void (async () => {
				if (!this.open.includes(editor)) return;
				await this.openFile(next);
				if (this.open.some((e) => e.input.kind === 'file' && e.input.path === next) && this.open.includes(editor)) await this.close(editor);
			})(),
			onOpenHex: () => void this.openHex(path)
		});
		editor.image = view;
		editor.onClose = () => view.dispose();
		editor.pane.classList.add('image-preview');
		editor.pane.append(view.root);
		await view.load();
	},

	/** A video/audio file opens in the media viewer: the webview's decoder plays it, the
	 *  backend's header parsers answer the information panel, and a codec the webview
	 *  build cannot decode degrades to the system player. */
	async mountMediaView(editor: Editor): Promise<void> {
		if (editor.input.kind !== 'file') return;
		const path = editor.input.path;
		editor.languageName = 'Media';
		const { MediaView } = await loadMediaView();
		const view = new MediaView(path, {
			onOpenHex: () => void this.openHex(path)
		});
		editor.media = view;
		editor.onClose = () => view.dispose();
		editor.pane.classList.add('media-preview');
		editor.pane.append(view.root);
		await view.load();
	},

	async mountTextEditor(editor: Editor, contents: string, parent: HTMLElement = editor.pane): Promise<void> {
		const { EditorView, EditorState, baseExtensions, completionExtension, semanticHighlightExtension, bookmarkGutter, languageSlot, blameSlot, keymap, loadLanguage, editLockSlot, editLockedExtensions } = await textEditor();
		const [{ diagnosticsExtension }, { extensionDecorationsExtension }, { extensionProviderExtensions, symbolHoverExtension }] = await loadEditorExtensions();
		// The merge-conflict decorations ride every text editor: the extension stays inert
		// (one substring check per edit) until the document actually carries conflict
		// markers, then paints them — including on the silent reload that brings markers
		// into an editor that was open before a merge ran.
		const { conflictDecorations } = await loadMergeEditor();
		// A phone's remote workbench opens files locked: the app bar's lock button toggles
		// the edit grant (src/remote/editLock.ts). Everywhere else this is false and
		// the editor is born editable as always.
		const editLocked = hook('editLock').defaultLocked();
		const activeFileName = editor.input.kind === 'file' ? editor.input.path : editor.label;
		editor.languageName = 'Plain Text';
		editor.view = new EditorView({
			state: EditorState.create({
				doc: contents,
				extensions: [
					// The lock must lead: `EditorState.readOnly`'s facet combine honours the
					// first value, so baseExtensions' own `readOnly.of(false)` would otherwise
					// swallow the locked `true` that follows it.
					...(editLocked ? [editLockSlot.of(editLockedExtensions())] : []),
					...baseExtensions(false, activeFileName),
					...completionExtension(activeFileName),
					...semanticHighlightExtension(activeFileName),
					...(editor.input.kind === 'file' ? [
						diagnosticsExtension(editor.input.path),
						extensionDecorationsExtension(editor.input.path),
						extensionProviderExtensions(editor.input.path),
						// The workbench's own quick-info hover: the group supplies the root and the
						// cached file read (a save invalidates it), so a hovered #define shows
						// the text that is on disk now, any other indexed symbol its declaration,
						// and a clicked location lands in the editor — in this tab when the
						// definition is this file's own, a tab away otherwise.
						symbolHoverExtension({
							root: () => this.rootPath,
							lookup: (name) => symbolLookup(name),
							read: (path) => this.cachedRead(path),
							// The scope-aware half: a hovered name declared inside the enclosing
							// function answers that parameter or local, over the live buffer.
							scopeLookup: (name, line, text) => editor.input.kind === 'file'
								? symbolScopeLookup(name, line, text, editor.input.path.split('.').pop() ?? '')
								: Promise.resolve([]),
							memberLookup: (name, line, column, text) => editor.input.kind === 'file'
								? symbolMemberLookup(name, line, column, text, editor.input.path.split('.').pop() ?? '')
								: Promise.resolve([]),
							open: (path, line) => {
								const currentPath = editor.input.kind === 'file' ? editor.input.path : null;
								if (currentPath && (path === currentPath || toPosix(path) === toPosix(currentPath))) {
									if (editor.view) this.revealPosition(editor.view, line + 1, 1);
									return;
								}
								void this.openFile(path, { line: line + 1, column: 1 });
							}
						})
					] : []),
					conflictDecorations(),
					bookmarkGutter(editor.input.kind === 'file' ? editor.input.path : ''),
					languageSlot.of([]),
					blameSlot.of([]),
					keymap.of([
					{ key: 'Mod-s', preventDefault: true, run: () => (void this.save(editor), true) }
				]),
					EditorView.domEventHandlers({ blur: () => this.onEditorBlur(editor) }),
					EditorView.updateListener.of((update) => {
						if (update.docChanged) {
							// Dirty means "differs from the last saved state", recomputed on every
							// change: the undo — or the plain delete — that returns the text exactly
							// to the saved content clears the mark again.
							const dirty = !this.bufferAtSavedState(editor);
							if (dirty !== editor.dirty) {
								editor.dirty = dirty;
								if (!dirty) this.forgetBackup(editor);
								this.renderTabs();
							}
							editor.mergeToolbar?.update();
							this.onEdited(editor);
						}
						if (update.selectionSet || update.docChanged) this.emitActive();
					})
				]
			}),
			parent
		});
		// The baseline the dirty mark compares against: this content, these line endings,
		// this encoding — exactly what a save would write right now.
		editor.savedDoc = editor.view.state.doc;
		editor.savedEol = editor.eol;
		editor.savedEncoding = editor.encoding;
		if (editLocked) hook('editLock').register(parent, (locked) => editor.view?.dispatch({ effects: editLockSlot.reconfigure(locked ? editLockedExtensions() : []) }), () => editor.view?.focus());
		// The language loads asynchronously: by the time it arrives the editor may have been
		// remounted (a reopen with encoding rebuilds the view), so reconfigure the view that
		// was built here, and only while it is still the editor's current one.
		const view = editor.view;
		void loadLanguage(editor.label).then((language) => {
			if (editor.view !== view) return;
			if (language) {
				editor.languageName = language.name;
				view.dispatch({ effects: languageSlot.reconfigure(language.support) });
			} else {
				// No CodeMirror language — but an installed extension may still declare one
				// (`contributes.languages`): its name labels the editor (and scopes snippets).
				editor.languageName = declaredLanguageName(editor.label) ?? 'Plain Text';
			}
			this.emitActive();
		});
		this.attachTextServices(editor);
	},

	attachTextServices(editor: Editor): void {
		// The CodeMirror view under the cursor — a merge (diff) view has two, and the menu's
		// copy/edit rows must speak for the pane that was clicked, never the other side.
		const paneAt = (event: MouseEvent): { view: EditorView; pos: number | null } | null => {
			const host = (event.target instanceof Element ? event.target : null)?.closest('.cm-editor') ?? null;
			const views = [editor.view, editor.merge?.a, editor.merge?.b].filter((view): view is EditorView => !!view);
			const view = views.find((candidate) => candidate.dom === host) ?? editor.view ?? editor.merge?.b ?? null;
			if (!view) return null;
			try {
				return { view, pos: view.posAtCoords({ x: event.clientX, y: event.clientY }) };
			} catch {
				return { view, pos: null }; // no layout yet (the tests' jsdom): fall back to the selection
			}
		};
		editor.pane.addEventListener('contextmenu', (event) => {
			event.preventDefault();
			const at = paneAt(event);
			showContextMenu(event.clientX, event.clientY, this.textMenu(editor, at?.pos ?? null, at?.view ?? null));
		});
		editor.pane.addEventListener('mousedown', (event) => {
			if ((event.ctrlKey || event.metaKey) && event.button === 0) {
				const at = paneAt(event);
				if (!at) return;
				event.preventDefault();
				void this.goToDefinition(editor, at.pos);
			}
		});
	},
};
