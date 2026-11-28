// The ExtensionContext's persisted objects: Memento (global/workspace state),
// SecretStorage and EnvironmentVariableCollection.

import type { HostBridge, HostContext } from './bridge';
import { EventEmitter } from './types/events';
import { EnvironmentVariableMutatorType } from './types/enums';
import type { MarkdownString } from './types/values';

/** VS Code's Memento: key/value storage that survives restarts. `globalState` is shared by
 *  every window of the machine (as much as Studio's per-app localStorage is), `workspaceState`
 *  is per-workspace in VS Code and per-install here — both persisted through the host. */
export class Memento {
	constructor(private readonly ctx: HostContext, private readonly bridge: HostBridge, private readonly scope: 'global' | 'workspace') {}

	get<T = unknown>(key: string, defaultValue?: T): T | undefined {
		const value = this.ctx.state[this.scope][key];
		return (value as T | undefined) ?? defaultValue;
	}

	async update(key: string, value: unknown): Promise<void> {
		// The wire this crosses is JSON at both hops: undefined dies there, so a delete
		// arrives at the host as null and cannot be told from a stored null. Both halves
		// therefore treat null as the delete it was sent as — the limitation lives here,
		// on the memento seam (VS Code itself would store the null; this host cannot
		// represent one).
		if (value === undefined || value === null) delete this.ctx.state[this.scope][key];
		else this.ctx.state[this.scope][key] = value;
		await this.bridge.request('state.update', [this.scope, key, value ?? null]);
	}

	keys(): string[] {
		return Object.keys(this.ctx.state[this.scope]);
	}

	/** Settings Sync's key list (VS Code 1.52): there is no sync service, so the list is
	 *  accepted and has no further effect. */
	setKeysForSync(_keys: readonly string[]): void {}
}

/** `ExtensionContext.secrets`: values kept by the host per extension (the workbench's
 *  storage — not an OS keychain; noted in the log the first time a secret is stored). */
export class SecretStorage {
	private readonly changed = new EventEmitter<{ key: string }>();
	readonly onDidChange = this.changed.event;
	constructor(private readonly bridge: HostBridge) {}
	async get(key: string): Promise<string | undefined> {
		const value = await this.bridge.request('secrets.get', [key]);
		return typeof value === 'string' ? value : undefined;
	}
	async store(key: string, value: string): Promise<void> {
		await this.bridge.request('secrets.store', [key, String(value)]);
		this.changed.fire({ key });
	}
	async delete(key: string): Promise<void> {
		await this.bridge.request('secrets.delete', [key]);
		this.changed.fire({ key });
	}
	async keys(): Promise<string[]> {
		const keys = await this.bridge.request('secrets.keys', []);
		return Array.isArray(keys) ? (keys as string[]) : [];
	}
}

/** `ExtensionContext.environmentVariableCollection`: the mutations an extension wants in
 *  integrated terminals (e.g. Claude Code's `CLAUDE_CODE_SSE_PORT` and
 *  `ENABLE_IDE_INTEGRATION`). Kept locally for synchronous reads and synced to the host so
 *  newly spawned PTY sessions inherit the active mutators. */
export class EnvironmentVariableCollection {
	private readonly mutators = new Map<string, { value: string; type: EnvironmentVariableMutatorType; options: Record<string, unknown> }>();
	persistent = true;
	description: string | MarkdownString | undefined;
	constructor(_extensionId: string, private readonly bridge?: HostBridge) {}
	private sync(): void {
		if (!this.bridge) return;
		const entries = [...this.mutators.entries()].map(([variable, mutator]) => ({
			variable,
			value: mutator.value,
			type: mutator.type
		}));
		try {
			void Promise.resolve(this.bridge.request('envCollection.set', [entries])).catch(() => undefined);
		} catch {
			// Ignore sync errors in unit tests with partial mock bridges.
		}
	}
	replace(variable: string, value: string, options: Record<string, unknown> = {}): void {
		this.mutators.set(variable, { value, type: EnvironmentVariableMutatorType.Replace, options });
		this.sync();
	}
	append(variable: string, value: string, options: Record<string, unknown> = {}): void {
		this.mutators.set(variable, { value, type: EnvironmentVariableMutatorType.Append, options });
		this.sync();
	}
	prepend(variable: string, value: string, options: Record<string, unknown> = {}): void {
		this.mutators.set(variable, { value, type: EnvironmentVariableMutatorType.Prepend, options });
		this.sync();
	}
	get(variable: string): { value: string; type: EnvironmentVariableMutatorType; options: Record<string, unknown> } | undefined {
		return this.mutators.get(variable);
	}
	forEach(callback: (variable: string, mutator: { value: string; type: EnvironmentVariableMutatorType; options: Record<string, unknown> }, collection: EnvironmentVariableCollection) => unknown): void {
		for (const [variable, mutator] of this.mutators) callback(variable, mutator, this);
	}
	delete(variable: string): void {
		this.mutators.delete(variable);
		this.sync();
	}
	clear(): void {
		this.mutators.clear();
		this.sync();
	}
	getScoped(_scope: unknown): EnvironmentVariableCollection {
		return this;
	}
	*[Symbol.iterator](): IterableIterator<[string, { value: string; type: EnvironmentVariableMutatorType; options: Record<string, unknown> }]> {
		yield* this.mutators;
	}
}
