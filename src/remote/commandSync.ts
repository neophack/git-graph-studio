// Cross-frontend command execution sync (module 19): executes safe, idempotent UI/editor
// commands and broadcasts domain-refresh effects for run-once backend-mutating commands
// (git.*, workbench.save*, terminal.new/kill, symbols.rebuild, analysis.clearCache) across
// PC and all connected remotes — while strictly keeping sidebar layout switches local (G8)
// and refusing machine/OS/security-sensitive commands (K4 / pathGate).
//
// Rides the existing `studio://workbench-sync` channel and Presence gate (K11: 0 B alone).

import { commands } from '../platform/commands';
import { emit as tauriEmit, listen as tauriListen } from '../platform/ipc/core';
import { frontendId } from './session';
import { currentPresence, type Presence } from './presence';

const WORKBENCH_SYNC_EVENT = 'studio://workbench-sync';

export type CommandEffectDomain = 'scm' | 'explorer' | 'terminal' | 'analysis' | 'symbols';

export type CommandSyncMessage =
	| { by: string; k: 'cmd'; id: string; args?: readonly unknown[] }
	| { by: string; k: 'cmdEffect'; domain: CommandEffectDomain; id: string };

/** Commands safe to mirror directly across frontends (idempotent or editor-tab actions).
 *  Sidebar layout toggles (workbench.showExplorer/Search/Scm/Extensions/toggleSidebar) are
 *  intentionally excluded to preserve G8 (each frontend's layout is its own). */
export const SYNCABLE_COMMANDS = new Set<string>([
	'workbench.closeActiveEditor',
	'workbench.closeAllEditors',
	'workbench.closeOtherEditors',
	'workbench.showOutput',
	'workbench.showTerminal',
	'workbench.showReferences',
	'workbench.showDefinition',
	'workbench.showContext',
	'editor.toggleBlame',
	'editor.toggleWordWrap',
	'editor.toggleBookmark'
]);

/** Backend-mutating commands: execute ONCE on the initiator and broadcast only a domain
 *  refresh signal so peers converge without double-committing or opening duplicate dialogs. */
export const EFFECT_COMMAND_DOMAINS: Record<string, CommandEffectDomain> = {
	'git.stageAll': 'scm',
	'git.unstageAll': 'scm',
	'git.commit': 'scm',
	'git.commitStaged': 'scm',
	'git.push': 'scm',
	'git.pull': 'scm',
	'git.fetch': 'scm',
	'git.sync': 'scm',
	'git.refresh': 'scm',
	'workbench.save': 'explorer',
	'workbench.saveAll': 'explorer',
	'explorer.refresh': 'explorer',
	'terminal.new': 'terminal',
	'terminal.kill': 'terminal',
	'symbols.rebuild': 'symbols',
	'analysis.clearCache': 'analysis'
};

/** Security & local-only denylist: NEVER forwarded or executed from remote command sync. */
export const BLOCKED_SYNC_COMMANDS = new Set<string>([
	'workbench.openFolder',
	'workbench.openWorkspace',
	'workbench.openFileStandalone',
	'workbench.closeFolder',
	'workbench.newWindow',
	'workbench.exit',
	'help.openDevTools',
	'help.checkForUpdates',
	'extensions.installFromVsix',
	'extensions.installBundled',
	'workbench.quickOpen',
	'workbench.commandPalette',
	'workbench.toggleSidebar',
	'workbench.showExplorer',
	'workbench.showSearch',
	'workbench.showScm',
	'workbench.showExtensions',
	'workbench.showAnalysis',
	'editor.find',
	'editor.replace',
	'editor.undo',
	'editor.redo'
]);

export interface CommandSyncTarget {
	refreshScm?(): void;
	refreshExplorer?(): void;
	refreshTerminal?(): void;
	refreshAnalysis?(): void;
	refreshSymbols?(): void;
}

export interface CommandSyncDeps {
	send(message: CommandSyncMessage): void;
	receive(handler: (message: CommandSyncMessage) => void): () => void;
	presence?: Pick<Presence, 'syncAllowed'> | null;
}

function isSafeArgs(args: readonly unknown[]): boolean {
	if (args.length > 4) return false;
	for (const a of args) {
		if (a === null || a === undefined) continue;
		if (typeof a === 'string') {
			if (a.length <= 512) continue;
			return false;
		}
		if (typeof a === 'number' || typeof a === 'boolean') continue;
		return false;
	}
	return true;
}

let applyingDepth = 0;

export function attachCommandSync(target: CommandSyncTarget, deps: CommandSyncDeps, by: string): () => void {
	const offExec = commands.onDidExecute((id, args) => {
		if (applyingDepth > 0) return;
		if (id.startsWith('remote.') || BLOCKED_SYNC_COMMANDS.has(id)) return;
		if (deps.presence && !deps.presence.syncAllowed()) return;

		const domain = EFFECT_COMMAND_DOMAINS[id];
		if (domain) {
			deps.send({ by, k: 'cmdEffect', domain, id });
			return;
		}
		if (SYNCABLE_COMMANDS.has(id)) {
			const safe = isSafeArgs(args) && args.length > 0 ? args : undefined;
			deps.send(safe ? { by, k: 'cmd', id, args: safe } : { by, k: 'cmd', id });
		}
	});

	const offReceive = deps.receive((message) => {
		if (!message || typeof message !== 'object') return;
		if (message.by === by) return;
		if (message.k === 'cmd') {
			if (typeof message.id !== 'string') return;
			if (message.id.startsWith('remote.') || BLOCKED_SYNC_COMMANDS.has(message.id)) return;
			if (!SYNCABLE_COMMANDS.has(message.id)) return;
			const args = Array.isArray(message.args) && isSafeArgs(message.args) ? message.args : [];
			applyingDepth++;
			void commands.execute(message.id, ...args).finally(() => {
				applyingDepth = Math.max(0, applyingDepth - 1);
			});
			return;
		}
		if (message.k === 'cmdEffect') {
			if (typeof message.domain !== 'string') return;
			switch (message.domain) {
				case 'scm': target.refreshScm?.(); break;
				case 'explorer': target.refreshExplorer?.(); break;
				case 'terminal': target.refreshTerminal?.(); break;
				case 'analysis': target.refreshAnalysis?.(); break;
				case 'symbols': target.refreshSymbols?.(); break;
			}
		}
	});

	return () => {
		offExec();
		offReceive();
	};
}

/** Wire command sync onto the shared `studio://workbench-sync` event channel. */
export function installCommandSync(target: CommandSyncTarget): () => void {
	const by = frontendId();
	return attachCommandSync(
		target,
		{
			send: (message) => void tauriEmit(WORKBENCH_SYNC_EVENT, message).catch(() => undefined),
			receive: (handler) => {
				let unlisten: (() => void) | null = null;
				let detached = false;
				void tauriListen<CommandSyncMessage>(WORKBENCH_SYNC_EVENT, (event) => handler(event.payload))
					.then((off) => {
						if (detached) off();
						else unlisten = off;
					})
					.catch(() => undefined);
				return () => {
					detached = true;
					unlisten?.();
				};
			},
			presence: currentPresence()
		},
		by
	);
}
