// The `vscode` module Studio's extension host serves to installed extensions. It implements
// the commonly used subset of the VS Code extension API; a surface this host cannot serve
// degrades instead of throwing - VS Code's own compatibility posture (unknown
// contributions are ignored, an unsupported capability registration is inert), because a
// throw at activation time kills every other feature of the extension with it. Each
// degraded surface notes itself on the console, so a silent no-op is never mysterious.
//
// The shim runs inside the extension host frame, so extension callbacks (command handlers,
// event listeners) stay in the frame; everything that touches the workbench - the command
// registry, notifications, settings persistence, webview panels, status bar items, output
// channels - crosses the `HostBridge` to the main window. Events the host pushes back
// (configuration changes, webview messages, disposals) arrive through `handleHostEvent`.
//
// The directory holds the shim by concern: the value types under types/, the bridge
// contract and log vocabulary, the pure serializers, the frame-side object halves
// (mementos, webviews, tree views, the document table), the shared ShimState, one
// builder per namespace (commands/window/workspace/languages/env/extensions), the
// degraded namespaces under inert/, and this index — the assembly and the public
// surface every host imports (a directory import resolves here).

import type { HostBridge, HostContext, HostEvent } from './bridge';
import { readLocalDocProvider } from './bridge';

import { LOG_RANK, resetShimLoggedOnce, setShimLogSink, setShimLogThreshold, shimLog } from './shimLog';
import { pathOf, rehydrateUris, setUriPlatform } from './types/uri';
import { restoreWireArgs } from './util';
import { CancellationTokenCancelled, CancellationTokenNone, silentEvent } from './types/events';
import { createShimState } from './state';
import { installFlushHook } from './registrations';
import { buildCommands } from './commands';
import { buildWindow } from './window';
import { buildWorkspace } from './workspace';
import { buildLanguages } from './languages';
import { buildEnv } from './env';
import { buildExtensions, extensionEntry } from './extensions';
import { buildAuthentication, buildChat, buildComments, buildDebug, buildL10n, buildLm, buildNotebooks, buildScm, buildTasks, buildTests } from './inert';
import { EnvironmentVariableCollection, SecretStorage } from './mementos';
import { documentView } from './documents';
import { TestMessage, TestRunRequest, TestTag } from './inert';
import { CodeActionTriggerKind, ColorFormat, CommentMode, CommentThreadCollapsibleState, CommentThreadFocus, CommentThreadState, CompletionItemKind, CompletionItemTag, CompletionTriggerKind, ConfigurationTarget, DebugConsoleMode, DecorationRangeBehavior, DiagnosticSeverity, DocumentHighlightKind, DocumentPasteTriggerKind, EndOfLine, EnvironmentVariableMutatorType, ExtensionKind, ExtensionMode, FileChangeType, FilePermission, FileType, FoldingRangeKind, InlineCompletionTriggerKind, InputBoxValidationSeverity, LanguageStatusSeverity, NewSymbolNameTag, NewSymbolNameTriggerKind, NotebookCellKind, NotebookCellStatusBarAlignment, NotebookControllerAffinity, NotebookEditorRevealType, OverviewRulerLane, ProgressLocation, QuickInputButtonLocation, QuickPickItemKind, SignatureHelpTriggerKind, SourceControlInputBoxValidationType, StatusBarAlignment, SymbolKind, SymbolTag, TerminalExitReason, TerminalLocation, TerminalShellExecutionCommandLineConfidence, TextDocumentChangeReason, TextDocumentSaveReason, TextEditorCursorStyle, TextEditorLineNumbersStyle, TextEditorRevealType, TextEditorSelectionChangeKind, TreeItemCheckboxState, TreeItemCollapsibleState, UIKind, ViewColumn } from './types/enums';
import { CancellationTokenSource, Disposable, EventEmitter } from './types/events';
import { Location, Position, Range, Selection } from './types/position';
import { Uri } from './types/uri';
import { BranchCoverage, Breakpoint, CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, CancellationError, ChatRequestTurn, ChatResponseAnchorPart, ChatResponseCommandButtonPart, ChatResponseFileTreePart, ChatResponseMarkdownPart, ChatResponseProgressPart, ChatResponseReferencePart, ChatResponseTurn, CodeAction, CodeActionKind, CodeLens, Color, ColorInformation, ColorPresentation, CompletionItem, CompletionList, CustomExecution, DataTransfer, DataTransferFile, DataTransferItem, DebugAdapterExecutable, DebugAdapterInlineImplementation, DebugAdapterNamedPipeServer, DebugAdapterServer, DebugStackFrame, DebugThread, DeclarationCoverage, Diagnostic, DiagnosticRelatedInformation, DiagnosticTag, DocumentDropEdit, DocumentDropOrPasteEditKind, DocumentHighlight, DocumentLink, DocumentPasteEdit, DocumentSymbol, EvaluatableExpression, FileCoverage, FileDecoration, FileSystemError, FoldingRange, FunctionBreakpoint, Hover, InlayHint, InlayHintKind, InlayHintLabelPart, InlineCompletionItem, InlineCompletionList, InlineValueEvaluatableExpression, InlineValueText, InlineValueVariableLookup, LanguageModelChatMessage, LanguageModelError, LanguageModelPromptTsxPart, LanguageModelTextPart, LanguageModelToolCallPart, LanguageModelToolResult, LanguageModelToolResultPart, LinkedEditingRanges, MarkdownString, NotebookCellData, NotebookCellOutput, NotebookCellOutputItem, NotebookCellStatusBarItem, NotebookData, NotebookEdit, NotebookRange, ParameterInformation, ProcessExecution, RelativePattern, SelectionRange, SemanticTokens, SemanticTokensBuilder, SemanticTokensEdit, SemanticTokensEdits, SemanticTokensLegend, ShellExecution, SignatureHelp, SignatureInformation, SnippetString, SnippetTextEdit, SourceBreakpoint, StatementCoverage, SymbolInformation, TabInputCustom, TabInputInteractiveWindow, TabInputNotebook, TabInputNotebookDiff, TabInputTerminal, TabInputText, TabInputTextDiff, TabInputWebview, Task, TaskGroup, TaskPanelKind, TaskRevealKind, TaskScope, TerminalLink, TerminalProfile, TestCoverageCount, TextEdit, ThemeColor, ThemeIcon, TreeItem, TypeHierarchyItem, WorkspaceEdit } from './types/values';

// The public surface — exactly what the single-file shim exported before the split.
export { readLocalDocProvider, applyTextEditsToText } from './bridge';
export type { HostBridge, HostContext, HostEvent, SerializableTextEdit } from './bridge';
export { shimLog, shimLogOnce } from './shimLog';
export type { ShimLogLevel } from './shimLog';
export { watcherGlobMatches, restoreWireArgs } from './util';
export { Position, Range, Location, Selection } from './types/position';
export { setUriPlatform, Uri, rehydrateUris } from './types/uri';
export { Disposable, EventEmitter, CancellationTokenSource } from './types/events';
export type { Event, CancellationToken } from './types/events';
export { ViewColumn, StatusBarAlignment, ConfigurationTarget, TreeItemCollapsibleState, ProgressLocation, UIKind, TextEditorSelectionChangeKind, TextDocumentSaveReason, TextDocumentChangeReason, FileChangeType, FilePermission, TreeItemCheckboxState, DocumentHighlightKind, DocumentPasteTriggerKind, FoldingRangeKind, SignatureHelpTriggerKind, CompletionTriggerKind, CodeActionTriggerKind, InlineCompletionTriggerKind, CompletionItemTag, SymbolTag, TextEditorCursorStyle, TextEditorLineNumbersStyle, EnvironmentVariableMutatorType, NotebookCellKind, NotebookCellStatusBarAlignment, NotebookControllerAffinity, NotebookEditorRevealType, CommentMode, CommentThreadState, CommentThreadFocus, TerminalLocation, TerminalExitReason, TerminalShellExecutionCommandLineConfidence, InputBoxValidationSeverity, DebugConsoleMode, ColorFormat, ExtensionMode, ExtensionKind, FileType, EndOfLine, OverviewRulerLane, DecorationRangeBehavior, LanguageStatusSeverity, TextEditorRevealType, QuickInputButtonLocation, QuickPickItemKind, DiagnosticSeverity, CompletionItemKind, SymbolKind, CommentThreadCollapsibleState, NewSymbolNameTag, NewSymbolNameTriggerKind, SourceControlInputBoxValidationType } from './types/enums';
export { CodeActionKind, MarkdownString, ThemeIcon, ThemeColor, TreeItem, SnippetString, TextEdit, SnippetTextEdit, RelativePattern, WorkspaceEdit, DiagnosticTag, DiagnosticRelatedInformation, Diagnostic, CompletionItem, CodeLens, DocumentLink, CodeAction, SymbolInformation, CallHierarchyItem, TypeHierarchyItem, InlayHintKind, InlayHint, InlayHintLabelPart, CancellationError, FileSystemError, Hover, ParameterInformation, SignatureInformation, SignatureHelp, FoldingRange, DocumentSymbol, DocumentHighlight, SelectionRange, CompletionList, CallHierarchyIncomingCall, CallHierarchyOutgoingCall, LinkedEditingRanges, EvaluatableExpression, InlineValueText, InlineValueVariableLookup, InlineValueEvaluatableExpression, InlineCompletionItem, InlineCompletionList, Color, ColorInformation, ColorPresentation, SemanticTokensLegend, SemanticTokens, SemanticTokensEdit, SemanticTokensEdits, SemanticTokensBuilder, DocumentDropEdit, DocumentDropOrPasteEditKind, DocumentPasteEdit, FileDecoration, TerminalLink, TerminalProfile, DataTransferItem, DataTransferFile, DataTransfer, TabInputText, TabInputTextDiff, TabInputWebview, TabInputCustom, TabInputTerminal, TabInputNotebook, TabInputNotebookDiff, TabInputInteractiveWindow, NotebookCellData, NotebookCellOutput, NotebookCellOutputItem, NotebookCellStatusBarItem, NotebookData, NotebookEdit, NotebookRange, Breakpoint, SourceBreakpoint, FunctionBreakpoint, DebugAdapterExecutable, DebugAdapterServer, DebugAdapterNamedPipeServer, DebugAdapterInlineImplementation, DebugStackFrame, DebugThread, LanguageModelError, LanguageModelTextPart, LanguageModelToolCallPart, LanguageModelToolResultPart, LanguageModelToolResult, LanguageModelPromptTsxPart, LanguageModelChatMessage, ChatResponseMarkdownPart, ChatResponseFileTreePart, ChatResponseAnchorPart, ChatResponseProgressPart, ChatResponseReferencePart, ChatResponseCommandButtonPart, ChatRequestTurn, ChatResponseTurn, TestCoverageCount, FileCoverage, StatementCoverage, BranchCoverage, DeclarationCoverage, ShellExecution, ProcessExecution, CustomExecution, TaskGroup, Task, TaskScope, TaskRevealKind, TaskPanelKind, snippetPlainText } from './types/values';
export type { MessageItem, QuickPickItem, WorkspaceEditOperation } from './types/values';
export { changedSettingKeys, configurationChangeEvent } from './configuration';
export type { ConfigurationChangeEvent } from './configuration';
export type { TreeDataProvider } from './treeViews';
export { selectorScore } from './languages';
export { extensionEntry } from './extensions';
export { TestTag, TestMessage, TestRunRequest } from './inert';

export function createVscodeApi(ctx: HostContext, bridge: HostBridge) {
	// The host's platform spells `Uri.fsPath`; the log threshold filters here, before a
	// line costs a bridge crossing; anomalies go to the host's extension-host log.
	setUriPlatform(ctx.platform);
	if (ctx.logLevel !== undefined && ctx.logLevel in LOG_RANK) setShimLogThreshold(ctx.logLevel);
	// One API per extension context: its "logged once" notices start fresh.
	resetShimLoggedOnce();
	setShimLogSink((level, message, detail) => {
		try {
			void Promise.resolve(bridge.request('log', [level, message, detail ?? null])).catch(() => console.warn(`[ggs-ext] ${message}`));
		} catch {
			console.warn(`[ggs-ext] ${message}`);
		}
	});
	const s = createShimState(ctx, bridge);
	s.selfExtension = extensionEntry(ctx);
	installFlushHook(s);
	const tasksApi = buildTasks(s);
	s.tasksApi = tasksApi;
	const windowApi = buildWindow(s);
	const workspaceApi = buildWorkspace(s);
	const api = {
		// The API surface this shim targets, spelled the way `vscode.version` spells it:
		// packages version-gate on it (vscode-languageclient refuses a host below its
		// `engines.vscode` floor), so a studio-local suffix would wrongly read as an old host.
		// 1.106 is the release whose layout packages now assume: Claude Code below it pins its
		// chat into the primary sidebar (`doesNotSupportSecondarySidebar`); at it, the sidebar
		// keeps the sessions list and every conversation opens as an editor tab.
		version: '1.106.0',

		commands: buildCommands(s),
		window: windowApi,
		workspace: workspaceApi,
		languages: buildLanguages(s),
		lm: buildLm(s),
		chat: buildChat(),
		tasks: tasksApi,
		tests: buildTests(s),
		debug: buildDebug(s),
		scm: buildScm(),
		notebooks: buildNotebooks(s),
		authentication: buildAuthentication(),
		l10n: buildL10n(s),
		comments: buildComments(),
		env: buildEnv(s),
		extensions: buildExtensions(s),

		/** The log-level enum VS Code 1.74 added with LogOutputChannel. */
		LogLevel: { Off: 0, Trace: 1, Debug: 2, Info: 3, Warning: 4, Error: 5 },
		/** `IndentAction`: the onEnter auto-indent rules (ms-python constructs them at eval). */
		IndentAction: { None: 0, Indent: 1, IndentOutdent: 2, Outdent: 3 },
		ColorThemeKind: { Light: 1, Dark: 2, HighContrast: 3, HighContrastLight: 4 },
		TestRunProfileKind: { Run: 1, Debug: 2, Coverage: 3 },
		TestResultState: { Queued: 1, Running: 2, Passed: 3, Failed: 4, Skipped: 5, Errored: 6 },
		QuickInputButtons: { Back: { iconPath: new ThemeIcon('arrow-left') } },
		CancellationToken: { None: CancellationTokenNone, Cancelled: CancellationTokenCancelled },
		ExtensionRuntime: { Node: 1, Webworker: 2 },
		LanguageModelChatMessageRole: { User: 1, Assistant: 2 },

		Uri, Position, Range, Selection, Location, Disposable, EventEmitter, CancellationTokenSource,
		ViewColumn, StatusBarAlignment, ConfigurationTarget, TreeItemCollapsibleState, ProgressLocation,
		UIKind, ExtensionMode, ExtensionKind, FileType, EndOfLine, OverviewRulerLane, DecorationRangeBehavior,
		LanguageStatusSeverity, TextEditorRevealType, QuickPickItemKind, DiagnosticSeverity, CompletionItemKind,
		SymbolKind, CommentThreadCollapsibleState, CodeActionKind, MarkdownString, ThemeIcon, ThemeColor,
		TreeItem, SnippetString, TextEdit, SnippetTextEdit, RelativePattern, FileSystemError, WorkspaceEdit,
		Diagnostic, DiagnosticTag, DiagnosticRelatedInformation, CompletionItem, CompletionList, CodeLens,
		DocumentLink, CodeAction, SymbolInformation, DocumentSymbol, CallHierarchyItem, CallHierarchyIncomingCall,
		CallHierarchyOutgoingCall, TypeHierarchyItem, InlayHint, InlayHintKind, InlayHintLabelPart, CancellationError,
		Hover, SignatureHelp, SignatureInformation, ParameterInformation, FoldingRange, FoldingRangeKind,
		DocumentHighlight, DocumentHighlightKind, SelectionRange, LinkedEditingRanges, EvaluatableExpression,
		InlineValueText, InlineValueVariableLookup, InlineValueEvaluatableExpression, InlineCompletionItem,
		InlineCompletionList, InlineCompletionTriggerKind, Color, ColorInformation, ColorPresentation,
		SemanticTokensLegend, SemanticTokens, SemanticTokensEdit, SemanticTokensEdits, SemanticTokensBuilder,
		DocumentDropEdit, DocumentDropOrPasteEditKind, DocumentPasteEdit, DocumentPasteTriggerKind,
		FileDecoration, FilePermission, TerminalLink, TerminalProfile, TerminalShellExecutionCommandLineConfidence,
		DataTransfer, DataTransferFile, DataTransferItem, QuickInputButtonLocation, SourceControlInputBoxValidationType,
		TabInputText, TabInputTextDiff, TabInputWebview, TabInputCustom, TabInputTerminal, TabInputNotebook, TabInputNotebookDiff, TabInputInteractiveWindow,
		NotebookCellData, NotebookCellOutput, NotebookCellOutputItem, NotebookCellStatusBarItem, NotebookCellStatusBarAlignment,
		NotebookControllerAffinity, NotebookEditorRevealType, NotebookData, NotebookRange, NotebookCellKind, NotebookEdit,
		Breakpoint, SourceBreakpoint, FunctionBreakpoint, DebugAdapterExecutable, DebugAdapterServer, DebugAdapterNamedPipeServer,
		DebugAdapterInlineImplementation, DebugStackFrame, DebugThread, DebugConsoleMode, TextEditorSelectionChangeKind, TextDocumentSaveReason,
		TextDocumentChangeReason, FileChangeType, TreeItemCheckboxState, SignatureHelpTriggerKind,
		CompletionTriggerKind, CodeActionTriggerKind, CompletionItemTag, SymbolTag, TextEditorCursorStyle,
		TextEditorLineNumbersStyle, EnvironmentVariableMutatorType, CommentMode, CommentThreadState, CommentThreadFocus, TerminalLocation,
		TerminalExitReason, InputBoxValidationSeverity, ColorFormat,
		LanguageModelError, LanguageModelTextPart, LanguageModelToolCallPart, LanguageModelToolResultPart, LanguageModelToolResult, LanguageModelPromptTsxPart, LanguageModelChatMessage,
		ChatResponseMarkdownPart, ChatResponseFileTreePart, ChatResponseAnchorPart, ChatResponseProgressPart, ChatResponseReferencePart, ChatResponseCommandButtonPart, ChatRequestTurn, ChatResponseTurn,
		NewSymbolNameTag, NewSymbolNameTriggerKind,
		Task, ShellExecution, ProcessExecution, CustomExecution, TaskGroup, TaskScope, TaskRevealKind, TaskPanelKind,
		TestTag, TestMessage, TestRunRequest, TestCoverageCount, FileCoverage, StatementCoverage, BranchCoverage, DeclarationCoverage,

		/** Not part of VS Code's `vscode` module: the mementos and secrets the
		 *  ExtensionContext is built from (extHostBoot / nodeHost wire them in). */
		__mementos: { global: s.globalState, workspace: s.workspaceState },
		__secrets: new SecretStorage(s.bridge),
		__environment: new EnvironmentVariableCollection(s.ctx.extensionId, s.bridge),
		__selfExtension: s.selfExtension,
		__setExports: (value: unknown): void => { s.selfExtension.exports = value; },

		/** Not part of VS Code's `vscode` module either: the host's tree plumbing — the
		 *  frame's answer to the host calls `tree.getChildren` / `treeView.setVisible` /
		 *  `treeView.select` / `treeView.expand` / `treeView.checkbox`. */
		__serveTree: {
			children: async (viewId: string, handle: string | null): Promise<unknown[]> => {
				const registration = s.treeRegistrations.get(viewId);
				if (!registration) return [];
				try {
					return await registration.children(handle);
				} catch (error) {
					shimLog('error', `tree view ${viewId}: getChildren/getTreeItem failed: ${String(error)}`, error);
					return [];
				}
			},
			setVisible: (viewId: string, visible: boolean): void => s.treeRegistrations.get(viewId)?.setVisible(visible),
			select: (viewId: string, handles: string[]): void => s.treeRegistrations.get(viewId)?.select(handles),
			expand: (viewId: string, handle: string, expanded: boolean): void => s.treeRegistrations.get(viewId)?.expand(handle, expanded),
			checkbox: (viewId: string, handle: string, state: number): void => s.treeRegistrations.get(viewId)?.check(handle, state)
		},

		/** Not part of VS Code's `vscode` module either: the host's answer to
		 *  `editor.formatDocument` runs the registered provider over the host's text. */
		__runFormatter: async (id: string, document: { path: string; languageId: string; text: string }, options: { tabSize: number; insertSpaces: boolean }): Promise<unknown[]> => {
			const entry = s.formattingProviders.get(id);
			if (!entry) throw new Error(`no formatting provider ${id}`);
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const edits = await Promise.resolve(entry.run(view, options, CancellationTokenNone));
				return (Array.isArray(edits) ? edits : []).map((edit) => {
					const value = edit as { range?: Range; newText?: string };
					return { range: value.range ? { start: { line: value.range.start.line, character: value.range.start.character }, end: { line: value.range.end.line, character: value.range.end.character } } : undefined, newText: value.newText ?? '' };
				});
			} catch (error) {
				shimLog('error', `formatting provider ${id} failed on ${document.path}: ${String(error)}`, error);
				throw error;
			}
		},

		/** GGS-patch: not part of VS Code's `vscode` module either — the completion
		 *  answer side (the host's completion UI calls this at every trigger, ranked to
		 *  the best provider for the document). Items cross serialized: the label,
		 *  kind, texts and the (optional) replacement range. */
		__serveCompletions: async (id: string, document: { path: string; languageId: string; text: string }, position: { line: number; character: number }, context: { triggerCharacter?: string }): Promise<unknown[]> => {
			const entry = s.completionProviders.get(id);
			if (!entry) throw new Error(`no completion provider ${id}`);
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const items = await Promise.resolve(entry.run(view, new Position(position.line, position.character), CancellationTokenNone, { triggerCharacter: context.triggerCharacter, triggerKind: context.triggerCharacter !== undefined ? 1 : 0 }));
				return (Array.isArray(items) ? items : (items as { items?: unknown[] })?.items ?? []).map((item) => {
					const value = item as { label?: unknown; kind?: unknown; detail?: unknown; documentation?: unknown; insertText?: unknown; sortText?: unknown; filterText?: unknown; range?: Range };
					return {
						label: typeof value.label === 'object' && value.label !== null ? (value.label as { label: string }).label : value.label,
						kind: typeof value.kind === 'number' ? value.kind : undefined,
						detail: typeof value.detail === 'string' ? value.detail : undefined,
						documentation: typeof value.documentation === 'string' ? value.documentation : undefined,
						insertText: typeof value.insertText === 'string' ? value.insertText : undefined,
						sortText: typeof value.sortText === 'string' ? value.sortText : undefined,
						filterText: typeof value.filterText === 'string' ? value.filterText : undefined,
						range: value.range ? { start: { line: value.range.start.line, character: value.range.start.character }, end: { line: value.range.end.line, character: value.range.end.character } } : undefined
					};
				});
			} catch (error) {
				shimLog('error', `completion provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** GGS-patch: not part of VS Code's module — the file-decoration ask side: the
		 *  host's explorer batches its paths, this answers the serializable decoration
		 *  per path (badge letter + one of VS Code's decoration colour names). */
		__serveFileDecorationsAsk: async (providerId: string, paths: string[]): Promise<Record<string, { badge: string; color?: string; tooltip?: string } | null>> => {
			const entry = s.fileDecorationProviders.get(providerId);
			if (!entry) return {};
			const answers: Record<string, { badge: string; color?: string; tooltip?: string } | null> = {};
			for (const path of paths) {
				try {
					const decoration = await Promise.resolve(entry.run(Uri.file(path), CancellationTokenNone));
					if (!decoration) {
						answers[path] = null;
						continue;
					}
					const value = decoration as { badge?: unknown; color?: unknown; tooltip?: unknown };
					const color = value.color;
					answers[path] = {
						badge: typeof value.badge === 'string' && value.badge.length > 0 ? value.badge.slice(0, 2) : '',
						color: typeof color === 'string'
							? color
							: color && typeof color === 'object' && 'id' in (color as Record<string, unknown>)
								? String((color as { id: unknown }).id)
								: undefined,
						tooltip: typeof value.tooltip === 'string' ? value.tooltip : undefined
					};
				} catch (error) {
					shimLog('error', `file decoration provider failed on ${path}: ${String(error)}`, error);
					answers[path] = null;
				}
			}
			return answers;
		},

		/** GGS-patch: the hover answer side (see editorHovers.ts): the serialized hover's
		 *  contents — a plain string or the markdown value's text — plus an optional
		 *  range. Everything exotic degrades to its string form; a null answer is no
		 *  hover. */
		__serveHover: async (id: string, document: { path: string; languageId: string; text: string }, position: { line: number; character: number }): Promise<{ contents: string[]; range?: { start: { line: number; character: number }; end: { line: number; character: number } } } | null> => {
			const entry = s.hoverProviders.get(id);
			if (!entry) return null;
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const hover = await Promise.resolve(entry.run(view, new Position(position.line, position.character), CancellationTokenNone));
				if (!hover) return null;
				const value = hover as { contents?: unknown[]; range?: Range };
				const contents = (Array.isArray(value.contents) ? value.contents : []).map((entry2) => {
					if (typeof entry2 === 'string') return entry2;
					const markdown = entry2 as { value?: unknown };
					return typeof markdown?.value === 'string' ? markdown.value : String(entry2 ?? '');
				}).filter((text) => text.length > 0);
				if (contents.length === 0) return null;
				return {
					contents,
					range: value.range ? { start: { line: value.range.start.line, character: value.range.start.character }, end: { line: value.range.end.line, character: value.range.end.character } } : undefined
				};
			} catch (error) {
				shimLog('error', `hover provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return null;
			}
		},

		/** GGS-patch: the definition answer side: the symbol's locations as path+range
		 *  pairs — the workbench opens the first one, the rest land in a peek. */
		__serveDefinition: async (id: string, document: { path: string; languageId: string; text: string }, position: { line: number; character: number }): Promise<{ path: string; startLine: number; startCharacter: number; endLine: number; endCharacter: number }[]> => {
			const entry = s.definitionProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const locations = await Promise.resolve(entry.run(view, new Position(position.line, position.character), CancellationTokenNone));
				const list = Array.isArray(locations) ? locations : (locations as { uri?: Uri; target?: Uri; range?: Range } | null ? [locations] : []);
				return (list as { uri?: unknown; target?: unknown; range?: Range }[]).map((location) => {
					const uri = (location.target ?? location.uri) as { fsPath?: string; path?: string } | undefined;
					const range = location.range;
					return {
						path: String(uri?.fsPath ?? uri?.path ?? ''),
						startLine: range?.start.line ?? 0,
						startCharacter: range?.start.character ?? 0,
						endLine: range?.end.line ?? 0,
						endCharacter: range?.end.character ?? 0
					};
				}).filter((location) => location.path.length > 0);
			} catch (error) {
				shimLog('error', `definition provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Serve CodeLens providers for a document. */
		__serveCodeLenses: async (id: string, document: { path: string; languageId: string; text: string }): Promise<{ range: { start: { line: number; character: number }; end: { line: number; character: number } }; command?: { title: string; command: string; tooltip?: string; arguments?: unknown[] } }[]> => {
			const entry = s.codeLensProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const raw = await Promise.resolve(entry.provide(view, CancellationTokenNone));
				const list = Array.isArray(raw) ? raw : [];
				const out: { range: { start: { line: number; character: number }; end: { line: number; character: number } }; command?: { title: string; command: string; tooltip?: string; arguments?: unknown[] } }[] = [];
				for (const item of list) {
					if (!item || typeof item !== 'object') continue;
					let lens = item as { range?: Range; command?: { title?: string; command?: string; tooltip?: string; arguments?: unknown[] } };
					if (!lens.command && entry.resolve) {
						try {
							const resolved = await Promise.resolve(entry.resolve(lens, CancellationTokenNone));
							if (resolved && typeof resolved === 'object') lens = resolved as typeof lens;
						} catch (error) {
							shimLog('warn', `resolveCodeLens(${id}) failed: ${String(error)}`, error);
						}
					}
					if (!lens.range) continue;
					out.push({
						range: {
							start: { line: lens.range.start.line, character: lens.range.start.character },
							end: { line: lens.range.end.line, character: lens.range.end.character }
						},
						command: lens.command ? {
							title: String(lens.command.title ?? ''),
							command: String(lens.command.command ?? ''),
							tooltip: typeof lens.command.tooltip === 'string' ? lens.command.tooltip : undefined,
							arguments: Array.isArray(lens.command.arguments) ? lens.command.arguments : undefined
						} : undefined
					});
				}
				return out;
			} catch (error) {
				shimLog('error', `codeLens provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Serve CodeAction providers for a document range. */
		__serveCodeActions: async (id: string, document: { path: string; languageId: string; text: string }, range: { start: { line: number; character: number }; end: { line: number; character: number } }, context?: { diagnostics?: unknown[]; only?: string; triggerKind?: number }): Promise<{ title: string; kind?: string; isPreferred?: boolean; disabled?: { reason: string }; command?: { title: string; command: string; tooltip?: string; arguments?: unknown[] } }[]> => {
			const entry = s.codeActionProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			const docRange = new Range(range.start.line, range.start.character, range.end.line, range.end.character);
			const actionContext = {
				diagnostics: Array.isArray(context?.diagnostics) ? context.diagnostics : [],
				only: context?.only ? new CodeActionKind(context.only) : undefined,
				triggerKind: context?.triggerKind ?? CodeActionTriggerKind.Invoke
			};
			try {
				const raw = await Promise.resolve(entry.provide(view, docRange, actionContext, CancellationTokenNone));
				const list = Array.isArray(raw) ? raw : [];
				const out: { title: string; kind?: string; isPreferred?: boolean; disabled?: { reason: string }; command?: { title: string; command: string; tooltip?: string; arguments?: unknown[] } }[] = [];
				for (const item of list) {
					if (!item || typeof item !== 'object') continue;
					let action = item as {
						title?: string;
						kind?: { value?: string } | string;
						isPreferred?: boolean;
						disabled?: { reason?: string };
						command?: { title?: string; command?: string; tooltip?: string; arguments?: unknown[] } | string;
						tooltip?: string;
						arguments?: unknown[];
					};
					if (typeof action.command !== 'string' && !action.command && entry.resolve) {
						try {
							const resolved = await Promise.resolve(entry.resolve(action, CancellationTokenNone));
							if (resolved && typeof resolved === 'object') action = resolved as typeof action;
						} catch (error) {
							shimLog('warn', `resolveCodeAction(${id}) failed: ${String(error)}`, error);
						}
					}
					if (typeof action.command === 'string') {
						out.push({
							title: String(action.title ?? ''),
							command: {
								title: String(action.title ?? ''),
								command: action.command,
								tooltip: typeof action.tooltip === 'string' ? action.tooltip : undefined,
								arguments: Array.isArray(action.arguments) ? action.arguments : undefined
							}
						});
						continue;
					}
					const kind = typeof action.kind === 'string' ? action.kind : typeof action.kind?.value === 'string' ? action.kind.value : undefined;
					out.push({
						title: String(action.title ?? ''),
						kind,
						isPreferred: action.isPreferred === true ? true : undefined,
						disabled: action.disabled && typeof action.disabled.reason === 'string' ? { reason: action.disabled.reason } : undefined,
						command: action.command ? {
							title: String(action.command.title ?? ''),
							command: String(action.command.command ?? ''),
							tooltip: typeof action.command.tooltip === 'string' ? action.command.tooltip : undefined,
							arguments: Array.isArray(action.command.arguments) ? action.command.arguments : undefined
						} : undefined
					});
				}
				return out;
			} catch (error) {
				shimLog('error', `codeAction provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Serve Reference providers for a document position. */
		__serveReferences: async (id: string, document: { path: string; languageId: string; text: string }, position: { line: number; character: number }, context?: { includeDeclaration?: boolean }): Promise<{ path: string; startLine: number; startCharacter: number; endLine: number; endCharacter: number }[]> => {
			const entry = s.referenceProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const raw = await Promise.resolve(entry.run(view, new Position(position.line, position.character), { includeDeclaration: context?.includeDeclaration !== false }, CancellationTokenNone));
				const list = Array.isArray(raw) ? raw : [];
				return (list as { uri?: { fsPath?: string; path?: string }; range?: Range }[]).map((loc) => ({
					path: String(loc.uri?.fsPath ?? loc.uri?.path ?? ''),
					startLine: loc.range?.start.line ?? 0,
					startCharacter: loc.range?.start.character ?? 0,
					endLine: loc.range?.end.line ?? 0,
					endCharacter: loc.range?.end.character ?? 0
				})).filter((loc) => loc.path.length > 0);
			} catch (error) {
				shimLog('error', `reference provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Serve DocumentSymbol providers for a document. */
		__serveDocumentSymbols: async (id: string, document: { path: string; languageId: string; text: string }): Promise<unknown[]> => {
			const entry = s.documentSymbolProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const raw = await Promise.resolve(entry.run(view, CancellationTokenNone));
				const serializeSymbol = (sym: Record<string, unknown>): Record<string, unknown> => {
					const range = (sym.range ?? (sym.location as { range?: Range } | undefined)?.range) as Range | undefined;
					const selectionRange = (sym.selectionRange ?? range) as Range | undefined;
					return {
						name: String(sym.name ?? ''),
						detail: typeof sym.detail === 'string' ? sym.detail : '',
						kind: typeof sym.kind === 'number' ? sym.kind : 0,
						range: range ? { start: { line: range.start.line, character: range.start.character }, end: { line: range.end.line, character: range.end.character } } : undefined,
						selectionRange: selectionRange ? { start: { line: selectionRange.start.line, character: selectionRange.start.character }, end: { line: selectionRange.end.line, character: selectionRange.end.character } } : undefined,
						children: Array.isArray(sym.children) ? sym.children.map((c) => serializeSymbol(c as Record<string, unknown>)) : []
					};
				};
				return Array.isArray(raw) ? raw.map((sym) => serializeSymbol(sym as Record<string, unknown>)) : [];
			} catch (error) {
				shimLog('error', `documentSymbol provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Serve DocumentLink providers for a document. */
		__serveDocumentLinks: async (id: string, document: { path: string; languageId: string; text: string }): Promise<{ range: { start: { line: number; character: number }; end: { line: number; character: number } }; target?: string; tooltip?: string }[]> => {
			const entry = s.documentLinkProviders.get(id);
			if (!entry) return [];
			const { state } = s.rememberDocument(document.path, document.text, document.languageId);
			const view = documentView(state, () => s.saveDocument(document.path));
			try {
				const raw = await Promise.resolve(entry.provide(view, CancellationTokenNone));
				const list = Array.isArray(raw) ? raw : [];
				const out: { range: { start: { line: number; character: number }; end: { line: number; character: number } }; target?: string; tooltip?: string }[] = [];
				for (const item of list) {
					if (!item || typeof item !== 'object') continue;
					let link = item as { range?: Range; target?: Uri | string; tooltip?: string };
					if (!link.target && entry.resolve) {
						try {
							const resolved = await Promise.resolve(entry.resolve(link, CancellationTokenNone));
							if (resolved && typeof resolved === 'object') link = resolved as typeof link;
						} catch (error) {
							shimLog('warn', `resolveDocumentLink(${id}) failed: ${String(error)}`, error);
						}
					}
					if (!link.range) continue;
					out.push({
						range: {
							start: { line: link.range.start.line, character: link.range.start.character },
							end: { line: link.range.end.line, character: link.range.end.character }
						},
						target: link.target !== undefined ? String(link.target) : undefined,
						tooltip: typeof link.tooltip === 'string' ? link.tooltip : undefined
					});
				}
				return out;
			} catch (error) {
				shimLog('error', `documentLink provider ${id} failed on ${document.path}: ${String(error)}`, error);
				return [];
			}
		},

		/** Restore a persisted WebviewPanel via its registered WebviewPanelSerializer. */
		__deserializeWebviewPanel: async (viewType: string, title: string, state: unknown, column?: unknown, options?: Record<string, unknown>): Promise<boolean> => {
			const serializer = s.webviewPanelSerializers.get(viewType);
			if (!serializer) return false;
			const panel = windowApi.createWebviewPanel(viewType, title || viewType, column ?? ViewColumn.Active, { enableScripts: true, ...(options ?? {}) });
			await Promise.resolve(serializer.deserializeWebviewPanel(panel, state));
			return true;
		},

		/** Route an external URI callback (`ggs://<extId>/...`) to registered URI handlers. */
		__handleUri: async (rawUri: string): Promise<boolean> => {
			if (s.uriHandlers.size === 0) return false;
			const uri = Uri.parse(rawUri);
			for (const handler of [...s.uriHandlers]) {
				try {
					await Promise.resolve(handler.handleUri(uri));
				} catch (error) {
					shimLog('error', `URI handler failed for ${rawUri}: ${String(error)}`, error);
				}
			}
			return true;
		},

		/** Open a document through a registered CustomEditorProvider (`vscode.openWith`). */
		__openCustomEditor: async (viewType: string, rawUri: unknown, column?: unknown): Promise<boolean> => {
			const registration = s.customEditorProviders.get(viewType);
			if (!registration) return false;
			const uri = typeof rawUri === 'string'
				? (rawUri.includes('://') ? Uri.parse(rawUri) : Uri.file(rawUri))
				: (rehydrateUris(rawUri) as Uri);
			const panelKey = `${viewType}::${uri.toString()}`;
			const existing = s.customEditorPanels.get(panelKey);
			if (existing && !existing.gone) {
				existing.reveal(typeof column === 'number' ? column : undefined);
				return true;
			}
			const title = uri.path.split(/[\\/]/).filter(Boolean).pop() || viewType;
			const webviewOptions = {
				enableScripts: true,
				...((registration.options?.webviewOptions as Record<string, unknown> | undefined) ?? {})
			};
			const panel = windowApi.createWebviewPanel(viewType, title, column ?? ViewColumn.Active, webviewOptions, uri.toString());
			s.customEditorPanels.set(panelKey, panel);
			panel.onDidDispose(() => {
				if (s.customEditorPanels.get(panelKey) === panel) s.customEditorPanels.delete(panelKey);
			});
			const { provider } = registration;
			try {
				if (typeof provider.resolveCustomTextEditor === 'function') {
					const doc = await workspaceApi.openTextDocument(uri);
					await Promise.resolve(provider.resolveCustomTextEditor(doc, panel, CancellationTokenNone));
					return true;
				}
				if (typeof provider.openCustomDocument === 'function' && typeof provider.resolveCustomEditor === 'function') {
					const customDoc = await Promise.resolve(
						provider.openCustomDocument(uri, { backupId: undefined, untitledDocumentData: undefined }, CancellationTokenNone)
					) as { dispose?: () => void } | undefined;
					if (customDoc && typeof customDoc.dispose === 'function') {
						panel.onDidDispose(() => customDoc.dispose?.());
					}
					await Promise.resolve(provider.resolveCustomEditor(customDoc, panel, CancellationTokenNone));
					return true;
				}
				return true;
			} catch (error) {
				if (s.customEditorPanels.get(panelKey) === panel) s.customEditorPanels.delete(panelKey);
				shimLog('error', `custom editor ${viewType} failed for ${uri.toString()}: ${String(error)}`, error);
				throw error;
			}
		},

		/** Fire `workspace.onWillSaveTextDocument` and collect any `waitUntil` TextEdits. */
		__willSaveTextDocument: async (path: string, languageId: string, text: string, reason = 1): Promise<unknown[]> => {
			if (s.willSaveListeners.size === 0) return [];
			const { state } = s.rememberDocument(path, text, languageId);
			const doc = documentView(state, () => s.saveDocument(path));
			const pending: Promise<unknown>[] = [];
			const event = {
				document: doc,
				reason,
				waitUntil: (thenable: PromiseLike<unknown>) => {
					if (thenable && typeof thenable.then === 'function') {
						pending.push(Promise.resolve(thenable).catch((error) => {
							shimLog('warn', `onWillSaveTextDocument waitUntil failed: ${String(error)}`, error);
							return [];
						}));
					}
				}
			};
			for (const entry of [...s.willSaveListeners]) {
				try {
					entry.listener.call(entry.thisArgs, event);
				} catch (error) {
					shimLog('warn', `onWillSaveTextDocument listener failed: ${String(error)}`, error);
				}
			}
			if (pending.length === 0) return [];
			const settled = await Promise.race([
				Promise.all(pending),
				new Promise<unknown[]>((resolve) => setTimeout(() => resolve([]), 1500))
			]);
			const edits: unknown[] = [];
			for (const batch of settled) {
				if (Array.isArray(batch)) edits.push(...batch);
			}
			return s.serializeEdits(edits);
		},

		/** Not part of VS Code's `vscode` module either: the webview view plumbing — the
		 *  frame's answer to the host calls `webviewView.resolve` (the view's first show)
		 *  and `webviewView.setVisible` (the sidebar's view switching). */
		__serveWebviewView: {
			resolve: (viewId: string): Promise<boolean> => s.resolveWebviewView(viewId),
			setVisible: (viewId: string, visible: boolean): void => {
				const view = s.webviewViews.get(viewId);
				if (view) view.setVisible(visible);
				else s.pendingWebviewViewVisibility.set(viewId, visible);
			}
		},

		/** Hydrate a preloaded shim's context in place once `initialize` + `host.env` arrive,
		 *  preserving every module-level reference captured during speculative preloading. */
		__hydrateContext: (next: HostContext): void => {
			Object.assign(s.ctx, next);
			setUriPlatform(next.platform);
			if (next.logLevel !== undefined && next.logLevel in LOG_RANK) setShimLogThreshold(next.logLevel);
			s.isZh = /^zh/i.test(next.language);
			s.webviewSeq = typeof next.webviewPanelBase === 'number' && Number.isFinite(next.webviewPanelBase)
				? Math.max(s.webviewSeq, Math.floor(next.webviewPanelBase))
				: s.webviewSeq;
			s.workspaceFolders = next.workspaceFolders.map((folder) => ({
				...folder,
				uri: folder.uri instanceof Uri ? folder.uri : Uri.file(pathOf(folder.uri))
			}));
			s.themeKind = next.themeKind ?? s.themeKind;
			s.selfExtension.id = next.extensionId;
			s.selfExtension.extensionPath = next.extensionPath;
			s.selfExtension.extensionUri = Uri.file(next.extensionPath);
			s.selfExtension.packageJSON = next.packageJSON ?? s.selfExtension.packageJSON;
			s.clearConfigCache?.();
			if (Array.isArray(next.tabs)) s.tabGroups.apply(next.tabs);
		},

		/** Deliver an event the host pushed in (see `HostEvent`); the frame's single message
		 *  listener routes here — the shim needs no other channel into itself. */
		handleHostEvent: (event: HostEvent) => {
			try {
				s.dispatchHostEvent(event);
			} catch (error) {
				shimLog('error', `host event ${event?.event} failed: ${String(error)}`, error);
			}
		}
	};
	return api;
}

export type VscodeApi = ReturnType<typeof createVscodeApi>;

/** The answer `serveHostCall` gives for a method it does not serve. */
export const UNSERVED_HOST_CALL = Symbol('unserved host call');

/** The host → extension call vocabulary every extension host serves the same way (the
 *  sandboxed frame, the real-Node host and ggs-node): tree view walks and pushes, the
 *  formatter run and the webview view resolution. One table, so no host lags the others
 *  (ggs-node answered none of these before, and its tree views stayed empty). */
export function serveHostCall(api: VscodeApi | null, method: string, args: unknown[]): unknown {
	if (api === null) return UNSERVED_HOST_CALL;
	switch (method) {
		case 'tree.getChildren':
			return api.__serveTree.children(args[0] as string, (args[1] as string | null) ?? null);
		case 'treeView.setVisible':
			api.__serveTree.setVisible(args[0] as string, args[1] as boolean);
			return undefined;
		case 'treeView.select':
			api.__serveTree.select(args[0] as string, (args[1] as string[]) ?? []);
			return undefined;
		case 'treeView.expand':
			api.__serveTree.expand(args[0] as string, args[1] as string, args[2] as boolean);
			return undefined;
		case 'treeView.checkbox':
			api.__serveTree.checkbox(args[0] as string, args[1] as string, args[2] as number);
			return undefined;
		case 'formatDocument.run': {
			const [id, doc, options] = args as [string, { path: string; languageId: string; text: string }, { tabSize: number; insertSpaces: boolean }];
			return api.__runFormatter(id, doc, options);
		}
		// GGS-patch: the language-provider run methods the host's ranked callers use
		// (completions/hover/definition/fileDecorations — editorCompletions.ts and
		// editorHovers.ts).
		case 'completion.run': {
			const [id, doc, position, context] = args as [string, { path: string; languageId: string; text: string }, { line: number; character: number }, { triggerCharacter?: string }];
			return api.__serveCompletions(id, doc, position, context);
		}
		case 'hover.run': {
			const [id, doc, position] = args as [string, { path: string; languageId: string; text: string }, { line: number; character: number }];
			return api.__serveHover(id, doc, position);
		}
		case 'definition.run': {
			const [id, doc, position] = args as [string, { path: string; languageId: string; text: string }, { line: number; character: number }];
			return api.__serveDefinition(id, doc, position);
		}
		case 'codeLens.run': {
			const [id, doc] = args as [string, { path: string; languageId: string; text: string }];
			return api.__serveCodeLenses(id, doc);
		}
		case 'codeActions.run': {
			const [id, doc, range, context] = args as [string, { path: string; languageId: string; text: string }, { start: { line: number; character: number }; end: { line: number; character: number } }, { diagnostics?: unknown[]; only?: string; triggerKind?: number } | undefined];
			return api.__serveCodeActions(id, doc, range, context);
		}
		case 'reference.run': {
			const [id, doc, position, context] = args as [string, { path: string; languageId: string; text: string }, { line: number; character: number }, { includeDeclaration?: boolean } | undefined];
			return api.__serveReferences(id, doc, position, context);
		}
		case 'documentSymbol.run': {
			const [id, doc] = args as [string, { path: string; languageId: string; text: string }];
			return api.__serveDocumentSymbols(id, doc);
		}
		case 'documentLink.run': {
			const [id, doc] = args as [string, { path: string; languageId: string; text: string }];
			return api.__serveDocumentLinks(id, doc);
		}
		case 'webviewPanel.deserialize': {
			const [viewType, title, state, column, options] = args as [string, string, unknown, unknown, Record<string, unknown> | undefined];
			return api.__deserializeWebviewPanel(viewType, title, state, column, options);
		}
		case 'uriHandler.handle':
			return api.__handleUri(String(args[0] ?? ''));
		case 'customEditor.open':
			return api.__openCustomEditor(String(args[0] ?? ''), args[1], args[2]);
		case 'document.willSave': {
			const [path, languageId, text, reason] = args as [string, string, string, number | undefined];
			return api.__willSaveTextDocument(path, languageId, text, reason ?? 1);
		}
		case 'fileDecorations.ask': {
			const [{ providerId, paths }] = args as [{ providerId: string; paths: string[] }];
			return api.__serveFileDecorationsAsk(providerId, paths);
		}
		case 'webviewView.resolve':
			return api.__serveWebviewView.resolve(args[0] as string);
		case 'webviewView.setVisible':
			api.__serveWebviewView.setVisible(args[0] as string, args[1] as boolean);
			return undefined;
		default:
			return UNSERVED_HOST_CALL;
	}
}

/** The registration tables a host's own prelude serves its calls from: the command
 *  handlers the extension's shim parked in its host, the two provider registries, and
 *  the loaded package's deactivate. */
export interface HostCallTables {
	commands: Map<string, (...args: unknown[]) => unknown>;
	docProviders: Map<string, { provideTextDocumentContent?: (uri: unknown) => unknown }>;
	fsProviders: Map<string, { readFile?: (uri: unknown) => unknown }>;
	deactivate(): void;
	api: VscodeApi | null;
}

/** The host → extension calls every host answers ahead of `serveHostCall` (running a
 *  registered command handler, the two provider reads, deactivate) and the fallback into
 *  the shared table — the whole of extHostBoot's and nodeHost's `handleCall`, one
 *  definition so the frame and the real-Node host cannot drift. */
export function serveExtensionHostCall(tables: HostCallTables, method: string, args: unknown[]): unknown {
	if (method === 'runCommand') {
		const handler = tables.commands.get(String(args[0]));
		if (!handler) throw new Error(`command ${String(args[0])} is no longer registered`);
		// The top-level null placeholders the JSON wire carried come back as the undefined
		// the caller passed (`restoreWireArgs`), and a menu's context crosses the wire as
		// Uri-shaped data (the methods cannot cross the clone) — the handler receives them
		// as full Uris, as VS Code delivers.
		return handler(...(rehydrateUris(restoreWireArgs((args[1] as unknown[] | undefined) ?? [])) as unknown[]));
	}
	if (method === 'docProvider.provide') {
		const provider = tables.docProviders.get(String((args[0] as { scheme?: unknown } | undefined)?.scheme ?? ''));
		if (!provider) throw new Error('no content provider registered for the scheme');
		return provider.provideTextDocumentContent?.(args[0]);
	}
	if (method === 'fsProvider.read') {
		const uri = rehydrateUris(args[0]) as Uri;
		const text = readLocalDocProvider(new Map(), uri, tables.fsProviders);
		if (text === null) throw new Error('no file-system provider registered for the scheme');
		return text;
	}
	if (method === 'deactivate') {
		tables.deactivate();
		return undefined;
	}
	// Tree views, the formatter run and webview views: the shared host-call table.
	const served = serveHostCall(tables.api, method, args);
	if (served !== UNSERVED_HOST_CALL) return served;
	throw new Error(`unknown extension host call: ${method}`);
}


/** The ExtensionContext VS Code hands to activate(): the mementos are the shim's persisted
 *  ones, the storage directories live under `~/.ggs/` (never inside the install directory
 *  an upgrade replaces), `secrets` and `environmentVariableCollection` are real objects.
 *  Shared by both hosts that run extension code: the sandboxed frame (extHostBoot) and the
 *  real-Node extension host (nodeHost) — one definition, so the two cannot drift. */
export function activationContext(context: HostContext, api: VscodeApi): Record<string, unknown> {
	const globalPath = context.storage?.global ?? context.extensionPath;
	const workspacePath = context.storage ? context.storage.workspace ?? undefined : context.extensionPath;
	const logPath = context.storage?.log ?? context.extensionPath;
	const asAbsolutePath = (relative: string) => `${context.extensionPath.replace(/[\\/]+$/, '')}/${relative.replace(/^\.?[\\/]/, '')}`;
	return {
		subscriptions: [] as Disposable[],
		extensionPath: context.extensionPath,
		extensionUri: Uri.file(context.extensionPath),
		extension: api.__selfExtension ?? extensionEntry(context),
		extensionMode: ExtensionMode.Production, // neither host has a dev mode
		extensionRuntime: 1,
		globalState: api.__mementos.global,
		workspaceState: api.__mementos.workspace,
		secrets: api.__secrets,
		environmentVariableCollection: api.__environment,
		storagePath: workspacePath,
		storageUri: workspacePath === undefined ? undefined : Uri.file(workspacePath),
		globalStoragePath: globalPath,
		globalStorageUri: Uri.file(globalPath),
		logPath,
		logUri: Uri.file(logPath),
		languageModelAccessInformation: { onDidChange: silentEvent(), canSendRequest: () => undefined },
		asAbsolutePath
	};
}
