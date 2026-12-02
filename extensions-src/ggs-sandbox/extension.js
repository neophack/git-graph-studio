'use strict';

const vscode = require('vscode');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFile } = require('node:child_process');

let extensionPath = '';

function ggsHome() {
	return path.join(os.homedir(), '.ggs');
}

function configFilePath() {
	return path.join(ggsHome(), 'sandbox', 'config.json');
}

function platformTag() {
	const p = process.platform === 'win32' ? 'win32' : process.platform === 'darwin' ? 'darwin' : 'linux';
	const a = process.arch === 'arm64' ? 'arm64' : 'x64';
	return `${p}-${a}`;
}

function binaryPath() {
	const name = process.platform === 'win32' ? 'ggs-sandbox.exe' : 'ggs-sandbox';
	return path.join(extensionPath, 'bin', platformTag(), name);
}

function readExistingDiskConfig() {
	try {
		const target = configFilePath();
		if (fs.existsSync(target)) {
			const parsed = JSON.parse(fs.readFileSync(target, 'utf8'));
			if (parsed && typeof parsed === 'object') return parsed;
		}
	} catch {
		// Ignore malformed config
	}
	return null;
}

function resolveNetworkMode(fromDisk, cfg) {
	const valid = new Set(['all', 'external', 'internal', 'none']);
	if (typeof fromDisk.networkMode === 'string' && valid.has(fromDisk.networkMode)) {
		return fromDisk.networkMode;
	}
	const cfgMode = cfg.get('networkMode');
	if (typeof cfgMode === 'string' && valid.has(cfgMode)) {
		return cfgMode;
	}
	if (typeof fromDisk.networkAccess === 'boolean') {
		return fromDisk.networkAccess ? 'all' : 'none';
	}
	return 'all';
}

function readConfigPayload(existing) {
	const cfg = vscode.workspace.getConfiguration('ggsSandbox');
	const fromDisk = existing || {};
	const pickList = (key) => {
		const v = cfg.get(key);
		if (Array.isArray(v) && v.length > 0) return v;
		return Array.isArray(fromDisk[key]) ? fromDisk[key] : [];
	};
	const networkMode = resolveNetworkMode(fromDisk, cfg);
	return {
		enabled: fromDisk.enabled ?? cfg.get('enabled', true),
		globalSandbox: fromDisk.globalSandbox ?? cfg.get('globalSandbox', false),
		localMode: fromDisk.localMode ?? cfg.get('localMode', 'plugin'),
		allowedPaths: pickList('allowedPaths'),
		readablePaths: pickList('readablePaths'),
		allowedCommands: pickList('allowedCommands'),
		pathDirs: pickList('pathDirs'),
		networkMode,
		networkAccess: networkMode !== 'none',
		pluginPath: extensionPath
	};
}

function syncConfigToDisk() {
	try {
		const target = configFilePath();
		fs.mkdirSync(path.dirname(target), { recursive: true });
		const existing = readExistingDiskConfig();
		fs.writeFileSync(target, JSON.stringify(readConfigPayload(existing), null, 2) + '\n', 'utf8');
	} catch {
		// Non-fatal in restricted frames
	}
}

function queryBackendStatus() {
	return new Promise((resolve) => {
		const bin = binaryPath();
		execFile(bin, ['status'], { timeout: 5000 }, (err, stdout, stderr) => {
			if (err) {
				resolve({ available: false, backend: null, reason: String(stderr || err.message || err) });
				return;
			}
			try {
				resolve(JSON.parse(String(stdout).trim()));
			} catch {
				resolve({ available: false, backend: null, reason: String(stdout || 'invalid status output') });
			}
		});
	});
}

async function configureFlow() {
	const cfg = vscode.workspace.getConfiguration('ggsSandbox');
	const allowed = [...(Array.isArray(cfg.get('allowedPaths')) ? cfg.get('allowedPaths') : [])];
	const localMode = cfg.get('localMode', 'plugin');
	const networkMode = cfg.get('networkMode', 'all');
	const pick = await vscode.window.showQuickPick(
		[
			{ label: '+ Add Allowed Local Path (Read/Write)', value: 'add-rw' },
			...(allowed.length > 0 ? [{ label: `- Remove Allowed Path (${allowed.length} configured)`, value: 'remove-rw' }] : []),
			{ label: `Sandbox Mode: ${localMode}`, value: 'mode' },
			{ label: `Network Mode: ${networkMode}`, value: 'network' },
			{ label: 'Show Sandbox Status', value: 'status' }
		],
		{ title: 'GGS Sandbox Configuration' }
	);
	if (!pick) return;

	if (pick.value === 'add-rw') {
		const selected = await vscode.window.showOpenDialog({
			canSelectFiles: false,
			canSelectFolders: true,
			canSelectMany: false,
			openLabel: 'Allow in Sandbox'
		});
		if (!selected || !selected[0]) return;
		const dir = selected[0].fsPath;
		if (!allowed.includes(dir)) {
			allowed.push(dir);
			await cfg.update('allowedPaths', allowed, vscode.ConfigurationTarget.Global);
			syncConfigToDisk();
			vscode.window.showInformationMessage(`Sandbox allowed path added: ${dir}`);
		}
	} else if (pick.value === 'remove-rw') {
		const target = await vscode.window.showQuickPick(
			allowed.map((p) => ({ label: p, value: p })),
			{ title: 'Select Path to Remove' }
		);
		if (!target) return;
		const next = allowed.filter((p) => p !== target.value);
		await cfg.update('allowedPaths', next, vscode.ConfigurationTarget.Global);
		syncConfigToDisk();
		vscode.window.showInformationMessage(`Sandbox allowed path removed: ${target.value}`);
	} else if (pick.value === 'mode') {
		const nextMode = await vscode.window.showQuickPick(
			[
				{ label: 'plugin', description: 'Strict allowlist (only workspace + allowedPaths)' },
				{ label: 'workspace-write', description: 'Read system/workspace, write only workspace + allowedPaths' },
				{ label: 'read-only', description: 'Read-only sandbox' },
				{ label: 'off', description: 'Disable sandbox' }
			],
			{ title: 'Select Sandbox Mode' }
		);
		if (!nextMode) return;
		await cfg.update('localMode', nextMode.label, vscode.ConfigurationTarget.Global);
		syncConfigToDisk();
		vscode.window.showInformationMessage(`Sandbox mode set to: ${nextMode.label}`);
	} else if (pick.value === 'network') {
		const nextNet = await vscode.window.showQuickPick(
			[
				{ label: 'all', description: 'Allow all network access (internet + LAN)' },
				{ label: 'external', description: 'External internet only (block LAN & localhost)' },
				{ label: 'internal', description: 'Internal LAN / localhost only (block internet)' },
				{ label: 'none', description: 'No network access' }
			],
			{ title: 'Select Sandbox Network Mode' }
		);
		if (!nextNet) return;
		await cfg.update('networkMode', nextNet.label, vscode.ConfigurationTarget.Global);
		syncConfigToDisk();
		vscode.window.showInformationMessage(`Sandbox network mode set to: ${nextNet.label}`);
	} else if (pick.value === 'status') {
		await showStatus();
	}
}

async function showStatus() {
	const st = await queryBackendStatus();
	if (st.available) {
		vscode.window.showInformationMessage(`GGS Sandbox active: ${st.backend}`);
	} else {
		vscode.window.showWarningMessage(`GGS Sandbox unavailable: ${st.reason || 'unknown'}`);
	}
}

function activate(context) {
	extensionPath = context.extensionPath;
	syncConfigToDisk();
	context.subscriptions.push(
		vscode.commands.registerCommand('ggsSandbox.configure', configureFlow),
		vscode.commands.registerCommand('ggsSandbox.status', showStatus),
		vscode.workspace.onDidChangeConfiguration((event) => {
			if (event.affectsConfiguration('ggsSandbox')) {
				syncConfigToDisk();
			}
		})
	);
}

function deactivate() {}

module.exports = { activate, deactivate };
