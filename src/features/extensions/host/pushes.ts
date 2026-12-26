// The workbench-to-frames pushes: active editor, theme, folders, the tab layout, document change/close/save and onLanguage opens.

import { ExtensionHost } from './extensionHost';

import { customEditorForViewType, languageIdFor } from '../contributions';
import { themeById } from '../../../platform/settings';
import { hook } from '../../../platform/hooks';
import type { EditorTabSummary } from './sharedTypes';
import type { TabGroupsSnapshot, TabSnapshot } from '../../../hosts/vscodeApi/bridge';


const DOCUMENT_CHANGE_DEBOUNCE_MS = 300;

/** Tab changes arrive in bursts (one open re-renders every strip): one push per burst. */
const TABS_PUSH_DEBOUNCE_MS = 50;

/** A formatter's document filter as the shim sends it (plain data). */

/** The pushes concern of ExtensionHost — assigned onto the prototype by host/index.ts. */
export const pushesMethods: ThisType<ExtensionHost> = {
	/** The editor area's tabs as `window.tabGroups` sees them: a group's column is its
	 *  position, a file is a text input, a diff its two files, and a webview panel's tab
	 *  carries the panel's `viewType` in VS Code's own `mainThreadWebview-` spelling (what
	 *  `TabInputWebview.viewType` answers there) plus the panel it shows. */
	tabGroupsSnapshot(): TabGroupsSnapshot {
		const inputOf = (id: string, input: EditorTabSummary['input']): TabSnapshot['input'] => {
			if (input === null) return null;
			if (input.kind === 'file') return { kind: 'text', path: input.path };
			if (input.kind === 'diff') return { kind: 'diff', original: input.original, modified: input.modified };
			const panelId = Number(id.slice(id.lastIndexOf(':') + 1));
			if (!Number.isFinite(panelId)) return null;
			const record = this.webviews.get(this.webviewKey(input.extId, panelId));
			const viewType = record?.viewType ?? '';
			if (record?.customUri) return { kind: 'custom', viewType, uri: record.customUri, extId: input.extId, panelId };
			return { kind: 'webview', viewType: `mainThreadWebview-${viewType}`, extId: input.extId, panelId };
		};
		return (this.tabGroupsSource?.() ?? []).map((group, index) => ({
			viewColumn: index + 1,
			active: group.active,
			activeId: group.activeId,
			tabs: group.tabs.map((tab) => ({ id: tab.id, label: tab.label, dirty: tab.dirty, input: inputOf(tab.id, tab.input) }))
		}));
	},

	/** The tab layout changed: every frame's `window.tabGroups` follows, coalesced, and
	 *  only when the layout really moved. A backend-hosted extension sees the desktop
	 *  window's tabs alone — its panels live there (ext_routing's WEBVIEW_HOME), and a
	 *  remote frontend pushing its own strips would swap the backend's picture of them. */
	noteTabsChanged(): void {
		if (this.tabsPushTimer !== null) return;
		this.tabsPushTimer = window.setTimeout(() => {
			this.tabsPushTimer = null;
			const tabs = this.tabGroupsSnapshot();
			const json = JSON.stringify(tabs);
			if (json === this.lastPushedTabs) return;
			this.lastPushedTabs = json;
			const main = hook('session').frontendClass() === 'main';
			for (const [extId, handle] of this.frames) {
				if (!main && this.backendHosted(extId)) continue;
				handle.send?.({ type: '__studioExtEvent', event: 'tabsChanged', tabs });
			}
		}, TABS_PUSH_DEBOUNCE_MS);
	},

	noteActiveEditor(editor: { kind: string; path?: string; languageName?: string; line: number; column: number; selected?: number } | null): void {
		const info = editor !== null && editor.kind === 'file' && editor.path
			? { path: editor.path, languageId: languageIdFor(editor.path), line: editor.line, column: editor.column, selected: editor.selected }
			: null;
		let push: Record<string, unknown>;
		if (info === null) {
			push = { type: '__studioExtEvent', event: 'activeEditorChanged', editor: null };
		} else if (info.path === this.lastPushedDocument) {
			// Same document: strip the text — the frame already holds it.
			push = { type: '__studioExtEvent', event: 'activeEditorChanged', editor: { ...info, text: undefined } };
		} else {
			// The text crosses only when it exists: a push that raced the document's own
			// load must not record the path as pushed, or the text-bearing re-emission (the
			// editor's first status update after mount) is stripped as a "same document"
			// push and the frame never holds the content — a language client's didOpen
			// then syncs an empty body and no diagnostic ever lands.
			const text = this.activeText?.() ?? undefined;
			if (text !== undefined) this.lastPushedDocument = info.path;
			push = { type: '__studioExtEvent', event: 'activeEditorChanged', editor: { ...info, text } };
		}
		const main = hook('session').frontendClass() === 'main';
		for (const [extId, handle] of this.frames) {
			if (!main && this.backendHosted(extId)) continue;
			handle.send?.(push);
		}
	},

	noteThemeChanged(): void {
		const kind = themeById().kind === 'vscode-light' ? 1 : 2;
		for (const page of this.pageFrames.values()) {
			page.frame.contentWindow?.postMessage({ __ggsHost: true, type: 'event', event: { kind: 'theme' } }, '*');
		}
		const main = hook('session').frontendClass() === 'main';
		for (const [extId, handle] of this.frames) {
			if (!main && this.backendHosted(extId)) continue;
			handle.send?.({ type: '__studioExtEvent', event: 'themeChanged', kind });
		}
		void this.refreshWebviewTheme();
	},

	noteWorkspaceChanged(folders: string[]): void {
		ExtensionHost.workspaceFolders = folders;
		for (const page of this.pageFrames.values()) {
			page.frame.contentWindow?.postMessage({ __ggsHost: true, type: 'event', event: { kind: 'workspace', folders } }, '*');
		}
		// `workspace.workspaceFolders` / `onDidChangeWorkspaceFolders` in every extension.
		const main = hook('session').frontendClass() === 'main';
		for (const [extId, handle] of this.frames) {
			if (!main && this.backendHosted(extId)) continue;
			handle.send?.({ type: '__studioExtEvent', event: 'workspaceFoldersChanged', folders });
		}
	},

	noteDocumentChanged(path: string, text: () => string): void {
		if (this.frames.size === 0) return;
		const main = hook('session').frontendClass() === 'main';
		const pending = this.documentChangeTimers.get(path);
		if (pending !== undefined) clearTimeout(pending);
		this.documentChangeTimers.set(path, setTimeout(() => {
			this.documentChangeTimers.delete(path);
			let payload: Record<string, unknown> | null = null;
			for (const [extId, handle] of this.frames) {
				if (!main && this.backendHosted(extId)) continue;
				if (!payload) payload = { type: '__studioExtEvent', event: 'documentChanged', path, languageId: languageIdFor(path), text: text() };
				handle.send?.(payload);
			}
		}, DOCUMENT_CHANGE_DEBOUNCE_MS));
	},

	noteDocumentClosed(path: string): void {
		const pending = this.documentChangeTimers.get(path);
		if (pending !== undefined) clearTimeout(pending);
		this.documentChangeTimers.delete(path);
		if (this.lastPushedDocument === path) this.lastPushedDocument = null;
		const main = hook('session').frontendClass() === 'main';
		for (const [extId, handle] of this.frames) {
			if (!main && this.backendHosted(extId)) continue;
			handle.send?.({ type: '__studioExtEvent', event: 'documentClosed', path });
		}
	},

	noteDocumentSaved(path: string): void {
		const push = { type: '__studioExtEvent', event: 'documentSaved', path, languageId: languageIdFor(path) };
		const main = hook('session').frontendClass() === 'main';
		for (const [extId, handle] of this.frames) {
			if (!main && this.backendHosted(extId)) continue;
			handle.send?.(push);
		}
		for (const page of this.pageFrames.values()) {
			page.frame.contentWindow?.postMessage({ __ggsHost: true, type: 'event', event: { kind: 'documentSaved', path, languageId: languageIdFor(path) } }, '*');
		}
	},

	async notifyWillSaveDocument(path: string, text: string, reason = 1): Promise<{ startLine: number; startCharacter: number; endLine: number; endCharacter: number; newText: string }[]> {
		if (this.willSaveListeners.size === 0) return [];
		const languageId = languageIdFor(path) || 'plaintext';
		const edits: { startLine: number; startCharacter: number; endLine: number; endCharacter: number; newText: string }[] = [];
		for (const extId of [...this.willSaveListeners]) {
			const handle = this.frames.get(extId);
			if (!handle) continue;
			try {
				const batch = await Promise.race([
					this.callFrame(handle, 'document.willSave', [path, languageId, text, reason]),
					new Promise<unknown[]>((resolve) => setTimeout(() => resolve([]), 1500))
				]);
				if (Array.isArray(batch)) {
					for (const item of batch) {
						if (item && typeof item === 'object' && typeof (item as { startLine?: unknown }).startLine === 'number') {
							edits.push(item as { startLine: number; startCharacter: number; endLine: number; endCharacter: number; newText: string });
						}
					}
				}
			} catch {
				// A failing pre-save hook never blocks saving the user's file.
			}
		}
		return edits;
	},

	async handleUri(rawUri: string): Promise<boolean> {
		let authority = '';
		try {
			const parsed = new URL(rawUri);
			authority = (parsed.hostname || parsed.host || '').toLowerCase();
		} catch {
			const match = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]+)/i.exec(rawUri);
			authority = match?.[1]?.toLowerCase() ?? '';
		}
		if (!authority) return false;
		let registration = this.uriHandlers.get(authority);
		if (!registration) {
			const ext = this.installedExts.find((candidate) => candidate.id.toLowerCase() === authority);
			if (ext) {
				await this.ensureActive(ext.id).catch(() => undefined);
				registration = this.uriHandlers.get(authority);
			}
		}
		if (!registration) return false;
		try {
			const handled = await this.callFrame(registration.handle, 'uriHandler.handle', [rawUri]);
			return handled === true;
		} catch {
			return false;
		}
	},

	async openCustomEditor(viewType: string, uri: unknown, column?: unknown): Promise<boolean> {
		let registration = this.customEditorProviders.get(viewType);
		if (!registration) {
			const declared = customEditorForViewType(viewType);
			if (!declared) return false;
			await this.ensureActive(declared.extId).catch(() => undefined);
			registration = this.customEditorProviders.get(viewType);
		}
		if (!registration) return false;
		await this.ensureActive(registration.extId).catch(() => undefined);
		const result = await this.callFrame(registration.handle, 'customEditor.open', [viewType, uri, column]);
		return result === true;
	},

	noteLanguageOpened(fileName: string): void {
		const language = languageIdFor(fileName);
		if (!language) return;
		for (const [extId, policy] of this.activationPolicies) {
			if (policy.languages.has(language)) void this.ensureActive(extId);
		}
	},
};
