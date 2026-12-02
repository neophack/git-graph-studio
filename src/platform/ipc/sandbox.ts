// Typed IPC wrappers for Sandbox management (matches `cmd_sandbox::*` in src-tauri/src/lib.rs).

import { invoke } from './core';

export type SandboxNetworkMode = 'all' | 'external' | 'internal' | 'none';
export type RemotePathScope = 'sandbox-only' | 'all';

export interface SandboxPluginConfig {
	enabled: boolean;
	localMode: string;
	allowedPaths: string[];
	readablePaths: string[];
	sandboxedFolders: string[];
	allowedCommands: string[];
	pathDirs: string[];
	networkMode?: SandboxNetworkMode;
	networkAccess: boolean;
	globalSandbox: boolean;
	remotePathScope: RemotePathScope;
}

export interface ResolvedSandboxCommand {
	entry: string;
	executable?: string | null;
	grantedDirs: string[];
}

export interface SandboxProcessInfo {
	handle: number;
	pid: number;
	extId: string;
	program: string;
	cwd?: string | null;
	sandboxed: boolean;
	startedAt: number;
}

export interface SandboxStatusSnapshot {
	installed: boolean;
	pluginId?: string | null;
	binaryPath?: string | null;
	backend: string;
	workspacePaths: string[];
	systemPathDirs: string[];
	resolvedCommands: ResolvedSandboxCommand[];
	config: SandboxPluginConfig;
	processes: SandboxProcessInfo[];
}

export function sandboxStatus(): Promise<SandboxStatusSnapshot> {
	return invoke<SandboxStatusSnapshot>('sandbox_status');
}

export function sandboxUpdateConfig(config: SandboxPluginConfig): Promise<SandboxStatusSnapshot> {
	return invoke<SandboxStatusSnapshot>('sandbox_update_config', { config });
}

export function sandboxKillProcess(handle: number): Promise<SandboxStatusSnapshot> {
	return invoke<SandboxStatusSnapshot>('sandbox_kill_process', { handle });
}
