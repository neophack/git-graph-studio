// Sandbox sidebar view: cleanly distinguishes Current Workspace Directories,
// Command & PATH Directories (non-path command names or PATH entries), Extra Added
// Folders (RW/RO), live sandboxed processes, and Sandbox / Network Mode settings.
// Global Sandbox and Remote Path Visibility are configured in the web settings pages.
// In remote sessions, gates access behind 2FA (Google Authenticator TOTP only)
// via the daemon's `/api/sandbox/unlock` and `/api/sandbox/config` endpoints.

import { open } from '@tauri-apps/plugin-dialog';
import { t, tf } from '../../platform/i18n';
import {
	sandboxKillProcess,
	sandboxStatus,
	sandboxUpdateConfig,
	type ResolvedSandboxCommand,
	type SandboxNetworkMode,
	type SandboxPluginConfig,
	type SandboxStatusSnapshot
} from '../../platform/ipc/sandbox';
import { actionButton, el, icon, notify, quickInput, type QuickPickItem } from '../../platform/ui/index';

export interface SandboxViewCallbacks {
	onOpenFolder: (path: string) => void;
	onOpenExtensions: () => void;
}

const LOCAL_MODES = ['plugin', 'workspace-write', 'read-only', 'off'] as const;
const NETWORK_MODES: readonly SandboxNetworkMode[] = ['all', 'external', 'internal', 'none'];

const COMMON_COMMANDS: { name: string; desc: string }[] = [
	{ name: 'git', desc: 'Git version control' },
	{ name: 'node', desc: 'Node.js runtime' },
	{ name: 'npm', desc: 'Node package manager' },
	{ name: 'python3', desc: 'Python 3 interpreter' },
	{ name: 'cargo', desc: 'Rust package manager' },
	{ name: 'rustc', desc: 'Rust compiler' },
	{ name: 'rg', desc: 'ripgrep search tool' },
	{ name: 'make', desc: 'GNU Make build tool' },
	{ name: 'cmake', desc: 'CMake build system' },
	{ name: 'clang', desc: 'Clang C/C++ compiler' },
	{ name: 'gcc', desc: 'GCC compiler' },
	{ name: 'go', desc: 'Go toolchain' },
	{ name: 'gh', desc: 'GitHub CLI' }
];

function baseName(p: string): string {
	const cleaned = p.replace(/[\\/]+$/, '');
	const idx = Math.max(cleaned.lastIndexOf('/'), cleaned.lastIndexOf('\\'));
	return idx >= 0 ? cleaned.slice(idx + 1) || cleaned : cleaned;
}

function resolveNetworkMode(cfg: SandboxPluginConfig): SandboxNetworkMode {
	if (cfg.networkMode && NETWORK_MODES.includes(cfg.networkMode)) return cfg.networkMode;
	return cfg.networkAccess ? 'all' : 'none';
}

function networkModeLabel(mode: SandboxNetworkMode): string {
	switch (mode) {
		case 'all':
			return t('sandbox.networkMode.all');
		case 'external':
			return t('sandbox.networkMode.external');
		case 'internal':
			return t('sandbox.networkMode.internal');
		case 'none':
			return t('sandbox.networkMode.none');
	}
}

/** Left sidebar panel for inspecting and configuring the Sandbox extension & runtime. */
export class SandboxView {
	private snapshot: SandboxStatusSnapshot | null = null;
	private remoteToken = '';
	private remoteConfig: SandboxPluginConfig | null = null;
	private remoteUnlockError = '';
	private remoteUnlockBusy = false;
	private remoteRelockTimer: ReturnType<typeof setTimeout> | null = null;
	private readonly body: HTMLElement;
	private readonly statusBadge: HTMLElement;

	constructor(
		private readonly container: HTMLElement,
		private readonly callbacks: SandboxViewCallbacks
	) {
		this.container.classList.add('sandbox-view');
		this.statusBadge = el('span', 'sandbox-status-pill');
		const refreshBtn = actionButton('refresh', t('sandbox.refresh'), () => void this.refresh());
		const header = el('div', 'sidebar-title', [
			el('span', 'label', [t('sandbox.title')]),
			this.statusBadge,
			el('span', 'ext-tree-title-actions', [refreshBtn])
		]);
		this.body = el('div', 'sandbox-body');
		this.container.replaceChildren(header, this.body);
	}

	private clearRemoteSession(errorMessage = ''): void {
		this.remoteToken = '';
		this.remoteConfig = null;
		this.remoteUnlockError = errorMessage;
		if (this.remoteRelockTimer !== null) {
			clearTimeout(this.remoteRelockTimer);
			this.remoteRelockTimer = null;
		}
	}

	private armRemoteRelock(ttlSecs: number): void {
		if (this.remoteRelockTimer !== null) {
			clearTimeout(this.remoteRelockTimer);
		}
		this.remoteRelockTimer = setTimeout(() => {
			this.clearRemoteSession(t('sandbox.remoteExpired'));
			this.render();
		}, Math.max(10, ttlSecs) * 1000);
	}

	private remoteBasePath(): string | null {
		const env = (globalThis as { __GGS_REMOTE__?: { basePath?: string } }).__GGS_REMOTE__;
		return typeof env?.basePath === 'string' ? env.basePath : null;
	}

	private isRemote(): boolean {
		return this.remoteBasePath() !== null;
	}

	private remoteApiUrl(path: string): string | null {
		const basePath = this.remoteBasePath();
		if (basePath === null) return null;
		return new URL(path, new URL(basePath, location.href)).href;
	}

	async refresh(): Promise<void> {
		if (this.isRemote()) {
			await this.refreshRemote();
			return;
		}
		try {
			this.snapshot = await sandboxStatus();
		} catch {
			// Running in a remote or headless environment where sandbox settings are unavailable.
			this.snapshot = null;
		}
		this.render();
	}

	private async refreshRemote(): Promise<void> {
		if (!this.remoteToken) {
			this.remoteConfig = null;
			this.render();
			return;
		}
		const url = this.remoteApiUrl('api/sandbox/config');
		if (!url) {
			this.clearRemoteSession();
			this.render();
			return;
		}
		try {
			const res = await fetch(url, {
				credentials: 'same-origin',
				headers: { 'x-ggs-sandbox-token': this.remoteToken }
			});
			if (res.ok) {
				this.remoteConfig = (await res.json()) as SandboxPluginConfig;
				this.remoteUnlockError = '';
			} else if (res.status === 403) {
				this.clearRemoteSession(t('sandbox.remoteExpired'));
			} else if (res.status === 401) {
				this.clearRemoteSession(t('sandbox.remoteSessionRequired'));
			}
		} catch (error) {
			notify('error', String(error));
		}
		this.render();
	}

	private async submitRemoteUnlock(totpCode: string): Promise<void> {
		const url = this.remoteApiUrl('api/sandbox/unlock');
		if (!url || this.remoteUnlockBusy) return;
		this.remoteUnlockBusy = true;
		this.remoteUnlockError = '';
		this.render();
		try {
			const res = await fetch(url, {
				method: 'POST',
				credentials: 'same-origin',
				headers: { 'content-type': 'application/json' },
				body: JSON.stringify({ totpCode })
			});
			let data: { ok?: boolean; sandboxToken?: string; expiresInSecs?: number; error?: string; retryAfter?: number } | null = null;
			try {
				data = (await res.json()) as {
					ok?: boolean;
					sandboxToken?: string;
					expiresInSecs?: number;
					error?: string;
					retryAfter?: number;
				};
			} catch {
				data = null;
			}
			if (res.ok && data?.sandboxToken) {
				this.remoteToken = data.sandboxToken;
				this.armRemoteRelock(Number(data.expiresInSecs) || 300);
				this.remoteUnlockBusy = false;
				await this.refreshRemote();
				return;
			}
			const code = data?.error;
			if (code === 'totp-not-configured') {
				this.remoteUnlockError = t('sandbox.remoteTotpNotConfigured');
			} else if (res.status === 429) {
				this.remoteUnlockError = tf('sandbox.remoteRateLimited', String(data?.retryAfter ?? 60));
			} else if (code === 'no-session') {
				this.remoteUnlockError = t('sandbox.remoteSessionRequired');
			} else if (code === 'wrong-totp' || res.status === 401) {
				this.remoteUnlockError = t('sandbox.remoteWrongTotp');
			} else {
				this.remoteUnlockError = String(code ?? res.status);
			}
		} catch (error) {
			this.remoteUnlockError = String(error);
		} finally {
			this.remoteUnlockBusy = false;
		}
		this.render();
	}

	private async saveRemoteConfig(patch: Partial<SandboxPluginConfig>): Promise<void> {
		const url = this.remoteApiUrl('api/sandbox/config');
		if (!url || !this.remoteToken) return;
		const payload: Record<string, unknown> = { ...patch };
		if (patch.networkMode) {
			payload.networkAccess = patch.networkMode !== 'none';
		}
		try {
			const res = await fetch(url, {
				method: 'PUT',
				credentials: 'same-origin',
				headers: {
					'content-type': 'application/json',
					'x-ggs-sandbox-token': this.remoteToken
				},
				body: JSON.stringify(payload)
			});
			if (res.ok) {
				const data = (await res.json()) as { ok?: boolean; sandbox?: SandboxPluginConfig };
				if (data?.sandbox) {
					this.remoteConfig = data.sandbox;
				} else if (this.remoteConfig) {
					this.remoteConfig = { ...this.remoteConfig, ...patch };
				}
				this.render();
				notify('info', t('sandbox.remoteSaved'));
				return;
			}
			if (res.status === 403) {
				this.remoteToken = '';
				this.remoteConfig = null;
				this.remoteUnlockError = t('sandbox.remoteExpired');
				this.render();
				return;
			}
			let errMsg = String(res.status);
			try {
				const data = (await res.json()) as { error?: string };
				if (data?.error) errMsg = data.error;
			} catch {
				/* ignore parse error */
			}
			notify('error', errMsg);
		} catch (error) {
			notify('error', String(error));
		}
	}

	private async saveConfig(patch: Partial<SandboxPluginConfig>): Promise<void> {
		if (this.isRemote()) {
			await this.saveRemoteConfig(patch);
			return;
		}
		const current = this.snapshot?.config ?? {
			enabled: true,
			localMode: 'plugin',
			allowedPaths: [],
			readablePaths: [],
			sandboxedFolders: [],
			allowedCommands: [],
			pathDirs: [],
			networkMode: 'all',
			networkAccess: true,
			globalSandbox: false,
			remotePathScope: 'sandbox-only'
		};
		const next: SandboxPluginConfig = {
			...current,
			sandboxedFolders: current.sandboxedFolders ?? [],
			allowedCommands: current.allowedCommands ?? [],
			pathDirs: current.pathDirs ?? [],
			remotePathScope: current.remotePathScope ?? 'sandbox-only',
			...patch
		};
		const effectiveMode = resolveNetworkMode(next);
		next.networkMode = effectiveMode;
		next.networkAccess = effectiveMode !== 'none';
		try {
			this.snapshot = await sandboxUpdateConfig(next);
			this.render();
		} catch (error) {
			notify('error', String(error));
			await this.refresh();
		}
	}

	private currentConfig(): SandboxPluginConfig | null {
		return this.isRemote() ? this.remoteConfig : (this.snapshot?.config ?? null);
	}

	private async pickAndAddFolder(kind: 'rw' | 'ro'): Promise<void> {
		let chosen: string | null = null;
		if (this.isRemote()) {
			const typed = await quickInput({
				title: t('sandbox.pickFolderTitle'),
				placeholder: t('sandbox.enterFolderPlaceholder')
			});
			if (typed && typed.trim()) chosen = typed.trim();
		} else {
			try {
				const picked = await open({ directory: true, multiple: false, title: t('sandbox.pickFolderTitle') });
				if (typeof picked === 'string' && picked.trim()) chosen = picked.trim();
			} catch {
				const typed = await quickInput({
					title: t('sandbox.pickFolderTitle'),
					placeholder: t('sandbox.enterFolderPlaceholder')
				});
				if (typed && typed.trim()) chosen = typed.trim();
			}
		}
		if (!chosen) return;
		const cfg = this.currentConfig();
		if (!cfg) return;
		if (kind === 'rw') {
			if (cfg.allowedPaths.includes(chosen)) return;
			await this.saveConfig({ allowedPaths: [...cfg.allowedPaths, chosen] });
		} else {
			if (cfg.readablePaths.includes(chosen)) return;
			await this.saveConfig({ readablePaths: [...cfg.readablePaths, chosen] });
		}
	}

	private async addCommand(): Promise<void> {
		const cfg = this.currentConfig();
		if (!cfg) return;
		const existing = new Set(cfg.allowedCommands ?? []);
		const items: QuickPickItem[] = COMMON_COMMANDS.filter((c) => !existing.has(c.name)).map((c) => ({
			label: c.name,
			description: c.desc,
			icon: 'terminal',
			value: c.name
		}));
		const chosen = await quickInput({
			title: t('sandbox.addCommandTitle'),
			placeholder: t('sandbox.addCommandPlaceholder'),
			items,
			allowFreeText: true
		});
		const trimmed = chosen?.trim();
		if (!trimmed || existing.has(trimmed)) return;
		await this.saveConfig({ allowedCommands: [...(cfg.allowedCommands ?? []), trimmed] });
	}

	private async addPathDir(): Promise<void> {
		const cfg = this.currentConfig();
		if (!cfg) return;
		const existing = new Set(cfg.pathDirs ?? []);
		const systemDirs = this.snapshot?.systemPathDirs ?? [];
		const items: QuickPickItem[] = systemDirs
			.filter((d) => !existing.has(d))
			.map((d) => ({
				label: baseName(d),
				description: d,
				icon: 'folder-library',
				value: d
			}));
		const chosen = await quickInput({
			title: t('sandbox.addPathDirTitle'),
			placeholder: t('sandbox.addPathDirPlaceholder'),
			items,
			allowFreeText: true
		});
		const trimmed = chosen?.trim();
		if (!trimmed || existing.has(trimmed)) return;
		await this.saveConfig({ pathDirs: [...(cfg.pathDirs ?? []), trimmed] });
	}

	private render(): void {
		this.body.replaceChildren();
		if (this.isRemote()) {
			this.renderRemote();
			return;
		}
		const snap = this.snapshot;
		if (!snap) {
			this.statusBadge.textContent = '';
			this.body.appendChild(el('div', 'sandbox-empty', [t('sandbox.unavailable')]));
			return;
		}

		this.statusBadge.textContent = snap.installed ? t('sandbox.installed') : t('sandbox.notInstalled');
		this.statusBadge.classList.toggle('ok', snap.installed);
		this.statusBadge.classList.toggle('warn', !snap.installed);

		// 1. Plugin install gate banner when `sandbox` extension is missing
		if (!snap.installed) {
			const installBtn = el('button', 'sandbox-primary-btn', [t('sandbox.openExtensions')]);
			installBtn.type = 'button';
			installBtn.addEventListener('click', () => this.callbacks.onOpenExtensions());
			this.body.appendChild(
				el('div', 'sandbox-banner', [
					el('div', 'sandbox-banner-text', [t('sandbox.installRequiredHint')]),
					installBtn
				])
			);
		}

		// 2. Current Workspace Directories (auto-managed RW)
		const workspacePaths = snap.workspacePaths ?? [];
		const wsSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [t('sandbox.workspaceTitle')])
			])
		]);
		const wsList = el('div', 'sandbox-list');
		if (workspacePaths.length === 0) {
			wsList.appendChild(el('div', 'sandbox-empty', [t('sandbox.noWorkspace')]));
		} else {
			for (const dir of workspacePaths) {
				wsList.appendChild(this.workspaceRow(dir));
			}
		}
		wsSection.appendChild(wsList);
		this.body.appendChild(wsSection);

		// 3. Command & PATH Directories (non-path system commands + PATH dirs, RO)
		const addCmdBtn = actionButton('terminal', t('sandbox.addCommand'), () => void this.addCommand());
		const addPathBtn = actionButton('folder-library', t('sandbox.addPathDir'), () => void this.addPathDir());
		const cmdSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [t('sandbox.commandsTitle')]),
				el('span', 'sandbox-section-actions', [addCmdBtn, addPathBtn])
			])
		]);
		const cmdList = el('div', 'sandbox-list');
		const resolvedCommands = snap.resolvedCommands ?? [];
		const pathDirs = snap.config.pathDirs ?? [];
		if (resolvedCommands.length === 0 && pathDirs.length === 0) {
			cmdList.appendChild(el('div', 'sandbox-empty', [t('sandbox.noCommands')]));
		} else {
			for (const cmd of resolvedCommands) {
				cmdList.appendChild(this.commandRow(cmd));
			}
			for (const dir of pathDirs) {
				cmdList.appendChild(this.pathDirRow(dir));
			}
		}
		cmdSection.appendChild(cmdList);
		this.body.appendChild(cmdSection);

		// 4. Extra Added Folders (user-added RW / RO)
		this.body.appendChild(this.extraFoldersSection(snap.config, true));

		// 5. Running Sandbox Processes section
		const procSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [tf('sandbox.processesTitle', String(snap.processes.length))])
			])
		]);
		const procList = el('div', 'sandbox-list');
		if (snap.processes.length === 0) {
			procList.appendChild(el('div', 'sandbox-empty', [t('sandbox.noProcesses')]));
		} else {
			for (const proc of snap.processes) {
				const stopBtn = actionButton('debug-stop', t('sandbox.killProcess'), () => {
					void sandboxKillProcess(proc.handle)
						.then((next) => {
							this.snapshot = next;
							this.render();
						})
						.catch((err) => notify('error', String(err)));
				});
				const badge = proc.sandboxed
					? el('span', 'sandbox-tag ok', [t('sandbox.tagSandboxed')])
					: el('span', 'sandbox-tag', [t('sandbox.tagDirect')]);
				const row = el('div', 'sandbox-row', [
					icon('terminal'),
					el('div', 'sandbox-row-main', [
						el('div', 'sandbox-row-title', [baseName(proc.program), badge]),
						el('div', 'sandbox-row-sub', [`PID ${proc.pid} · ${proc.extId}`])
					]),
					stopBtn
				]);
				row.title = proc.cwd ? `${proc.program}\n${proc.cwd}` : proc.program;
				procList.appendChild(row);
			}
		}
		procSection.appendChild(procList);
		this.body.appendChild(procSection);

		// 6. Sandbox & Network Settings section
		this.body.appendChild(this.settingsSection(snap.config, snap.backend));
	}

	private renderRemote(): void {
		if (!this.remoteToken || !this.remoteConfig) {
			this.statusBadge.textContent = t('sandbox.remoteLocked');
			this.statusBadge.classList.remove('ok');
			this.statusBadge.classList.add('warn');

			const totpInput = document.createElement('input');
			totpInput.type = 'text';
			totpInput.className = 'input sandbox-auth-input';
			totpInput.inputMode = 'numeric';
			totpInput.autocomplete = 'one-time-code';
			totpInput.required = true;
			totpInput.placeholder = t('sandbox.remoteTotpPlaceholder');
			totpInput.setAttribute('aria-label', t('sandbox.remoteTotpPlaceholder'));

			const submitBtn = el('button', 'sandbox-primary-btn sandbox-auth-submit', [
				this.remoteUnlockBusy ? t('sandbox.remoteUnlocking') : t('sandbox.remoteUnlockBtn')
			]);
			submitBtn.type = 'submit';
			submitBtn.disabled = this.remoteUnlockBusy;

			const form = el('form', 'sandbox-auth-form', [totpInput, submitBtn]);
			form.addEventListener('submit', (event) => {
				event.preventDefault();
				void this.submitRemoteUnlock(totpInput.value.trim());
			});

			const cardChildren: HTMLElement[] = [
				el('div', 'sandbox-auth-head', [icon('lock'), el('span', 'sandbox-auth-title', [t('sandbox.remoteAuthTitle')])]),
				el('div', 'sandbox-auth-hint', [t('sandbox.remoteAuthHint')]),
				form
			];
			if (this.remoteUnlockError) {
				cardChildren.push(el('div', 'sandbox-auth-error', [this.remoteUnlockError]));
			}
			this.body.appendChild(el('div', 'sandbox-auth-card', cardChildren));
			return;
		}

		const cfg = this.remoteConfig;
		this.statusBadge.textContent = t('sandbox.remoteUnlocked');
		this.statusBadge.classList.add('ok');
		this.statusBadge.classList.remove('warn');

		const lockBtn = el('button', 'sandbox-secondary-btn', [icon('lock'), el('span', '', [t('sandbox.remoteLock')])]);
		lockBtn.type = 'button';
		lockBtn.addEventListener('click', () => {
			this.clearRemoteSession();
			this.render();
		});
		this.body.appendChild(
			el('div', 'sandbox-remote-bar', [
				el('span', 'sandbox-remote-bar-label', [t('sandbox.remoteUnlocked')]),
				lockBtn
			])
		);

		// 1. Sandbox & Network & Remote Path Scope settings
		this.body.appendChild(this.settingsSection(cfg, ''));

		// 2. Commands & PATH Directories
		const addCmdBtn = actionButton('terminal', t('sandbox.addCommand'), () => void this.addCommand());
		const addPathBtn = actionButton('folder-library', t('sandbox.addPathDir'), () => void this.addPathDir());
		const cmdSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [t('sandbox.commandsTitle')]),
				el('span', 'sandbox-section-actions', [addCmdBtn, addPathBtn])
			])
		]);
		const cmdList = el('div', 'sandbox-list');
		const commands = cfg.allowedCommands ?? [];
		const pathDirs = cfg.pathDirs ?? [];
		if (commands.length === 0 && pathDirs.length === 0) {
			cmdList.appendChild(el('div', 'sandbox-empty', [t('sandbox.noCommands')]));
		} else {
			for (const entry of commands) {
				cmdList.appendChild(this.remoteCommandRow(entry));
			}
			for (const dir of pathDirs) {
				cmdList.appendChild(this.pathDirRow(dir));
			}
		}
		cmdSection.appendChild(cmdList);
		this.body.appendChild(cmdSection);

		// 3. Extra Added Folders (RW / RO)
		this.body.appendChild(this.extraFoldersSection(cfg, false));
	}

	private extraFoldersSection(cfg: SandboxPluginConfig, clickable: boolean): HTMLElement {
		const addRwBtn = actionButton('new-folder', t('sandbox.addRwFolder'), () => void this.pickAndAddFolder('rw'));
		const addRoBtn = actionButton('eye', t('sandbox.addRoFolder'), () => void this.pickAndAddFolder('ro'));
		const foldersSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [t('sandbox.extraFoldersTitle')]),
				el('span', 'sandbox-section-actions', [addRwBtn, addRoBtn])
			])
		]);
		const folderList = el('div', 'sandbox-list');
		const rwPaths = cfg.allowedPaths ?? [];
		const roPaths = cfg.readablePaths ?? [];
		if (rwPaths.length === 0 && roPaths.length === 0) {
			folderList.appendChild(el('div', 'sandbox-empty', [t('sandbox.noExtraFolders')]));
		} else {
			for (const dir of rwPaths) {
				folderList.appendChild(this.folderRow(dir, 'rw', clickable));
			}
			for (const dir of roPaths) {
				folderList.appendChild(this.folderRow(dir, 'ro', clickable));
			}
		}
		foldersSection.appendChild(folderList);
		return foldersSection;
	}

	private settingsSection(cfg: SandboxPluginConfig, backendDesc: string): HTMLElement {
		const settingsSection = el('div', 'sandbox-section', [
			el('div', 'sandbox-section-header', [
				el('span', 'sandbox-section-title', [t('sandbox.settingsTitle')])
			])
		]);
		settingsSection.appendChild(
			this.toggleRow(
				t('sandbox.enabledLabel'),
				t('sandbox.enabledDesc'),
				cfg.enabled,
				(checked) => void this.saveConfig({ enabled: checked })
			)
		);

		const currentNetMode = resolveNetworkMode(cfg);
		const netSelect = document.createElement('select');
		netSelect.className = 'sandbox-select';
		for (const mode of NETWORK_MODES) {
			const opt = document.createElement('option');
			opt.value = mode;
			opt.textContent = networkModeLabel(mode);
			opt.selected = currentNetMode === mode;
			netSelect.appendChild(opt);
		}
		netSelect.addEventListener('change', () => {
			const nextMode = netSelect.value as SandboxNetworkMode;
			void this.saveConfig({ networkMode: nextMode, networkAccess: nextMode !== 'none' });
		});
		settingsSection.appendChild(
			el('div', 'sandbox-setting-row', [
				el('div', 'sandbox-setting-text', [
					el('div', 'sandbox-row-title', [t('sandbox.networkModeLabel')]),
					el('div', 'sandbox-row-sub', [t('sandbox.networkModeDesc')])
				]),
				netSelect
			])
		);

		const modeSelect = document.createElement('select');
		modeSelect.className = 'sandbox-select';
		for (const mode of LOCAL_MODES) {
			const opt = document.createElement('option');
			opt.value = mode;
			opt.textContent = mode;
			opt.selected = cfg.localMode === mode;
			modeSelect.appendChild(opt);
		}
		modeSelect.addEventListener('change', () => {
			void this.saveConfig({ localMode: modeSelect.value });
		});
		settingsSection.appendChild(
			el('div', 'sandbox-setting-row', [
				el('div', 'sandbox-setting-text', [
					el('div', 'sandbox-row-title', [t('sandbox.localModeLabel')]),
					...(backendDesc ? [el('div', 'sandbox-row-sub', [backendDesc])] : [])
				]),
				modeSelect
			])
		);

		return settingsSection;
	}

	private workspaceRow(dir: string): HTMLElement {
		const cfg = this.snapshot?.config;
		const globalOn = cfg?.globalSandbox ?? false;
		const manualList = cfg?.sandboxedFolders ?? [];
		const folderSandboxed = globalOn || manualList.includes(dir);
		const badges: HTMLElement[] = [
			el('span', 'sandbox-tag ok', [t('sandbox.tagWorkspace')]),
			folderSandboxed
				? el('span', 'sandbox-tag ok', [globalOn ? 'RW' : t('sandbox.tagFolderSandboxed')])
				: el('span', 'sandbox-tag warn', [t('sandbox.tagFolderUnsandboxed')])
		];
		const main = el('div', 'sandbox-row-main', [
			el('div', 'sandbox-row-title', [baseName(dir), ...badges]),
			el('div', 'sandbox-row-sub', [dir])
		]);
		main.addEventListener('click', () => this.callbacks.onOpenFolder(dir));
		const children: HTMLElement[] = [icon('root-folder'), main];
		if (!globalOn && cfg) {
			const toggleBtn = actionButton(
				folderSandboxed ? 'shield' : 'unlock',
				folderSandboxed ? t('sandbox.disableFolderSandbox') : t('sandbox.enableFolderSandbox'),
				() => {
					const nextFolders = folderSandboxed
						? manualList.filter((p) => p !== dir)
						: [...manualList, dir];
					void this.saveConfig({ sandboxedFolders: nextFolders });
				}
			);
			children.push(toggleBtn);
		}
		const row = el('div', 'sandbox-row clickable', children);
		row.title = dir;
		return row;
	}

	private commandRow(cmd: ResolvedSandboxCommand): HTMLElement {
		const removeBtn = actionButton('close', t('sandbox.removeCommand'), () => {
			const cfg = this.currentConfig();
			if (!cfg) return;
			void this.saveConfig({
				allowedCommands: (cfg.allowedCommands ?? []).filter((c) => c !== cmd.entry)
			});
		});
		const found = Boolean(cmd.executable);
		const tag = el('span', found ? 'sandbox-tag ok' : 'sandbox-tag warn', [
			found ? t('sandbox.tagCommand') : t('sandbox.tagNotFound')
		]);
		const sub = cmd.executable ?? t('sandbox.commandNotFoundHint');
		const main = el('div', 'sandbox-row-main', [
			el('div', 'sandbox-row-title', [cmd.entry, tag]),
			el('div', 'sandbox-row-sub', [sub])
		]);
		const row = el('div', 'sandbox-row', [icon('terminal'), main, removeBtn]);
		row.title = cmd.grantedDirs.length > 0 ? `${sub}\n${cmd.grantedDirs.join('\n')}` : sub;
		return row;
	}

	private remoteCommandRow(entry: string): HTMLElement {
		const removeBtn = actionButton('close', t('sandbox.removeCommand'), () => {
			const cfg = this.currentConfig();
			if (!cfg) return;
			void this.saveConfig({
				allowedCommands: (cfg.allowedCommands ?? []).filter((c) => c !== entry)
			});
		});
		const main = el('div', 'sandbox-row-main', [
			el('div', 'sandbox-row-title', [entry, el('span', 'sandbox-tag ok', [t('sandbox.tagCommand')])])
		]);
		const row = el('div', 'sandbox-row', [icon('terminal'), main, removeBtn]);
		row.title = entry;
		return row;
	}

	private pathDirRow(dir: string): HTMLElement {
		const removeBtn = actionButton('close', t('sandbox.removePathDir'), () => {
			const cfg = this.currentConfig();
			if (!cfg) return;
			void this.saveConfig({
				pathDirs: (cfg.pathDirs ?? []).filter((p) => p !== dir)
			});
		});
		const main = el('div', 'sandbox-row-main', [
			el('div', 'sandbox-row-title', [
				baseName(dir),
				el('span', 'sandbox-tag', ['PATH']),
				el('span', 'sandbox-tag', ['RO'])
			]),
			el('div', 'sandbox-row-sub', [dir])
		]);
		const row = el('div', 'sandbox-row', [icon('folder-library'), main, removeBtn]);
		row.title = dir;
		return row;
	}

	private folderRow(dir: string, kind: 'rw' | 'ro', clickable: boolean): HTMLElement {
		const removeBtn = actionButton('close', t('sandbox.removeFolder'), () => {
			const cfg = this.currentConfig();
			if (!cfg) return;
			if (kind === 'rw') {
				void this.saveConfig({ allowedPaths: cfg.allowedPaths.filter((p) => p !== dir) });
			} else {
				void this.saveConfig({ readablePaths: cfg.readablePaths.filter((p) => p !== dir) });
			}
		});
		const main = el('div', 'sandbox-row-main', [
			el('div', 'sandbox-row-title', [
				baseName(dir),
				el('span', kind === 'rw' ? 'sandbox-tag ok' : 'sandbox-tag', [kind === 'rw' ? 'RW' : 'RO'])
			]),
			el('div', 'sandbox-row-sub', [dir])
		]);
		if (clickable) {
			main.addEventListener('click', () => this.callbacks.onOpenFolder(dir));
		}
		const row = el('div', clickable ? 'sandbox-row clickable' : 'sandbox-row', [icon('folder'), main, removeBtn]);
		row.title = dir;
		return row;
	}

	private toggleRow(
		label: string,
		desc: string,
		checked: boolean,
		onChange: (next: boolean) => void
	): HTMLElement {
		const input = document.createElement('input');
		input.type = 'checkbox';
		input.checked = checked;
		input.addEventListener('change', () => onChange(input.checked));
		const row = el('label', 'sandbox-setting-row', [
			el('div', 'sandbox-setting-text', [
				el('div', 'sandbox-row-title', [label]),
				el('div', 'sandbox-row-sub', [desc])
			]),
			input
		]);
		return row;
	}
}
