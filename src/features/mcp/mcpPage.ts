// The MCP Server page (module 16): how to point an AI client at this repository's
// `ggs --mcp` bridge — the command line and the stdio configuration snippet (one shape
// per client: Claude Code / Desktop, Cursor, VS Code, Windsurf) with copy buttons, the
// tool catalogue the bridge answers `tools/list` with (searchable, each row expanding
// into its `tools/call` shape), the integrations' state, and the recent calls read back
// from the JSONL log under ~/.ggs/logs/mcp.log — with their latency and error summary
// and a filter down to the failed ones.

import { antigravityMcpStatus, claudeMcpStatus, kimiMcpStatus, type ClaudeMcpStatus, type McpLogEntry, mcpLog, type McpToolInfo, mcpTools } from '../../platform/ipc/mcp';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';

import { t, tf } from '../../platform/i18n';
import { actionButton, el, icon } from '../../platform/ui/index';
import type { AnalysisPageView } from '../analysis/types';

type ClientPreset = 'claude' | 'cursor' | 'vscode' | 'windsurf';

function commandSnippet(folder: string): string {
	const quoted = /\s/.test(folder) ? `"${folder}"` : folder;
	return `ggs --mcp ${quoted}`;
}

function configSnippet(folder: string, preset: ClientPreset): string {
	if (preset === 'vscode') {
		return JSON.stringify(
			{
				servers: {
					ggs: {
						type: 'stdio',
						command: 'ggs',
						args: ['--mcp', folder]
					}
				}
			},
			null,
			2
		);
	}
	return JSON.stringify(
		{
			mcpServers: {
				ggs: {
					command: 'ggs',
					args: ['--mcp', folder]
				}
			}
		},
		null,
		2
	);
}

/** The configuration file each client reads its snippet from (a path, never translated). */
const PRESET_FILES: Record<ClientPreset, string> = {
	claude: '~/.claude.json / claude_desktop_config.json',
	cursor: '~/.cursor/mcp.json',
	vscode: '.vscode/mcp.json',
	windsurf: '~/.codeium/windsurf/mcp_config.json'
};

const PRESETS: ClientPreset[] = ['claude', 'cursor', 'vscode', 'windsurf'];

export class McpPage implements AnalysisPageView {
	private tools: McpToolInfo[] = [];
	private log: McpLogEntry[] = [];
	private claude: ClaudeMcpStatus | null = null;
	private kimi: ClaudeMcpStatus | null = null;
	private antigravity: ClaudeMcpStatus | null = null;
	private error: string | null = null;
	private loading = true;
	private clientPreset: ClientPreset = 'claude';
	private toolQuery = '';
	private expandedTool: string | null = null;
	private logFilter: 'all' | 'errors' = 'all';
	private readonly body: HTMLElement;

	onOpen: ((path: string, line: number) => void) | null = null;

	constructor(container: HTMLElement) {
		container.classList.add('an-page');
		this.body = el('div', 'an-list');
		container.append(
			el('div', 'an-header', [
				icon('plug'),
				el('span', 'an-title', [t('mcp.tool')]),
				el('div', 'actions', [
					actionButton('refresh', t('mcp.refresh'), () => void this.load())
				])
			]),
			this.body
		);
		this.render();
		void this.load();
	}

	private async load(): Promise<void> {
		this.loading = true;
		this.error = null;
		this.render();
		try {
			const [tools, log, claude, kimi, antigravity] = await Promise.all([
				mcpTools(),
				mcpLog(),
				claudeMcpStatus(),
				kimiMcpStatus(),
				antigravityMcpStatus()
			]);
			this.tools = tools ?? [];
			this.log = log ?? [];
			this.claude = claude;
			this.kimi = kimi;
			this.antigravity = antigravity;
		} catch (error) {
			this.error = String(error);
		}
		this.loading = false;
		this.render();
	}

	private copyButton(text: string, label: string): HTMLElement {
		let resetTimer: ReturnType<typeof setTimeout> | null = null;
		const button = actionButton('copy', label, () => {
			void writeText(text).then(
				() => {
					button.title = t('mcp.copied');
					const ic = button.querySelector('.codicon');
					if (ic) ic.className = 'codicon codicon-check';
					button.classList.add('active');
					if (resetTimer !== null) clearTimeout(resetTimer);
					resetTimer = setTimeout(() => {
						resetTimer = null;
						button.title = label;
						const iconEl = button.querySelector('.codicon');
						if (iconEl) iconEl.className = 'codicon codicon-copy';
						button.classList.remove('active');
					}, 1600);
				},
				() => { /* clipboard unavailable */ }
			);
		});
		return button;
	}

	private static when(time: number): string {
		const date = new Date(time);
		return Number.isFinite(date.getTime()) ? date.toLocaleString() : String(time);
	}

	private renderIntegration(kind: 'claude' | 'kimi' | 'antigravity', status: ClaudeMcpStatus | null): void {
		this.body.appendChild(el('div', 'an-section', [t(`mcp.${kind}.title`)]));
		if (status === null) {
			this.body.appendChild(el('div', 'an-empty', [t(`mcp.${kind}.unknown`)]));
		} else if (status.registered && status.folder) {
			const row = el('div', 'an-row an-mcp-entry');
			row.title = `${t(`mcp.${kind}.registered`)}: ${status.folder}\n${t(`mcp.${kind}.registered.hint`)}`;
			row.append(
				icon('check'),
				el('div', 'an-mcp-stack', [
					el('span', 'label', [t(`mcp.${kind}.registered`)]),
					el('span', 'description', [status.folder])
				]),
				el('span', 'tail', [t('mcp.claude.serverName')])
			);
			this.body.appendChild(row);
			this.body.appendChild(el('div', 'an-empty an-note', [t(`mcp.${kind}.registered.note`)]));
		} else {
			const row = el('div', 'an-empty');
			row.append(icon('info'), el('span', '', [' ', t(`mcp.${kind}.notRegistered`)]));
			this.body.appendChild(row);
		}
	}

	render(): void {
		this.body.textContent = '';
		if (this.loading) {
			this.body.appendChild(el('div', 'an-empty', [`${t('analysis.page.loading')}…`]));
			return;
		}
		if (this.error) {
			this.body.appendChild(el('div', 'an-empty', [this.error]));
			return;
		}

		const targetFolder = this.claude?.folder || this.kimi?.folder || this.antigravity?.folder || '/path/to/your/project';
		const cmdText = commandSnippet(targetFolder);
		const cfgText = configSnippet(targetFolder, this.clientPreset);

		this.body.appendChild(el('div', 'an-section', [t('mcp.setup')]));
		const presetRow = el('div', 'an-codebar');
		presetRow.style.gap = '6px';
		presetRow.style.flexWrap = 'wrap';
		for (const key of PRESETS) {
			const btn = el('button', 'button secondary' + (this.clientPreset === key ? ' active' : ''), [t(`mcp.client.${key}`)]) as HTMLButtonElement;
			btn.type = 'button';
			btn.addEventListener('click', () => {
				this.clientPreset = key;
				this.render();
			});
			presetRow.appendChild(btn);
		}
		this.body.appendChild(presetRow);

		const command = el('div', 'an-codebar', [
			el('span', 'an-codebar-label', [t('mcp.setup.command')]),
			el('div', 'actions', [this.copyButton(cmdText, t('mcp.copy'))])
		]);
		command.title = t('mcp.copy');
		this.body.append(command, el('code', 'an-code', [cmdText]));

		const config = el('div', 'an-codebar', [
			el('span', 'an-codebar-label', [`${t('mcp.setup.config')} (${PRESET_FILES[this.clientPreset]})`]),
			el('div', 'actions', [this.copyButton(cfgText, t('mcp.copy'))])
		]);
		this.body.append(
			config,
			el('code', 'an-code', [cfgText]),
			el('div', 'an-empty an-note', [t('mcp.setup.hint')])
		);

		this.renderIntegration('claude', this.claude);
		this.renderIntegration('kimi', this.kimi);
		this.renderIntegration('antigravity', this.antigravity);

		const q = this.toolQuery.trim().toLowerCase();
		const filteredTools = q === ''
			? this.tools
			: this.tools.filter((tool) => tool.name.toLowerCase().includes(q) || tool.description.toLowerCase().includes(q));

		this.body.appendChild(el('div', 'an-section', [
			q === '' ? tf('mcp.tools', this.tools.length) : `${tf('mcp.tools', this.tools.length)} · ${tf('mcp.tools.shown', filteredTools.length)}`
		]));
		// The filter re-renders the page per keystroke; the rebuilt input takes the focus
		// back with the caret at its end, so typing continues.
		const searchInput = el('input', 'input mcp-tool-filter') as HTMLInputElement;
		searchInput.type = 'text';
		searchInput.placeholder = t('mcp.tools.filter');
		searchInput.setAttribute('aria-label', t('mcp.tools.filter'));
		searchInput.value = this.toolQuery;
		searchInput.style.margin = '4px 8px';
		searchInput.addEventListener('input', () => {
			this.toolQuery = searchInput.value;
			this.render();
			const nextInput = this.body.querySelector<HTMLInputElement>('input.mcp-tool-filter');
			if (nextInput) {
				nextInput.focus();
				nextInput.setSelectionRange(nextInput.value.length, nextInput.value.length);
			}
		});
		searchInput.addEventListener('keydown', (e) => e.stopPropagation());
		this.body.appendChild(searchInput);

		for (const tool of filteredTools) {
			const expanded = this.expandedTool === tool.name;
			const row = el('div', 'an-row an-mcp-tool');
			row.style.cursor = 'pointer';
			row.title = `${tool.name}\n${tool.description}`;
			row.append(
				icon(expanded ? 'chevron-down' : 'tools'),
				el('div', 'an-mcp-stack', [
					el('span', 'label', [tool.name]),
					el('span', 'description', [tool.description])
				]),
				el('div', 'actions', [this.copyButton(tool.name, tf('mcp.tool.copy', tool.name))])
			);
			row.addEventListener('click', () => {
				this.expandedTool = expanded ? null : tool.name;
				this.render();
			});
			this.body.appendChild(row);
			if (expanded) {
				const detail = el('code', 'an-code', [
					JSON.stringify({ method: 'tools/call', params: { name: tool.name, arguments: {} } }, null, 2)
				]);
				this.body.appendChild(detail);
			}
		}

		// The call log: its latency and error summary over every entry, and a filter down
		// to the failed calls.
		const errCount = this.log.filter((e) => !e.ok).length;
		const avgMs = this.log.length > 0 ? Math.round(this.log.reduce((s, e) => s + e.ms, 0) / this.log.length) : 0;
		const maxMs = this.log.length > 0 ? Math.max(...this.log.map((e) => e.ms)) : 0;
		const shownLog = this.logFilter === 'errors' ? this.log.filter((e) => !e.ok) : this.log;

		this.body.appendChild(el('div', 'an-section', [
			`${tf('mcp.log', this.log.length)} · ${tf('mcp.log.stats', avgMs, maxMs, errCount)}`
		]));
		const logControls = el('div', 'an-codebar');
		logControls.style.gap = '6px';
		const allBtn = el('button', 'button secondary' + (this.logFilter === 'all' ? ' active' : ''), [tf('mcp.log.all', this.log.length)]) as HTMLButtonElement;
		allBtn.type = 'button';
		allBtn.addEventListener('click', () => { this.logFilter = 'all'; this.render(); });
		const errBtn = el('button', 'button secondary' + (this.logFilter === 'errors' ? ' active' : ''), [tf('mcp.log.errors', errCount)]) as HTMLButtonElement;
		errBtn.type = 'button';
		errBtn.addEventListener('click', () => { this.logFilter = 'errors'; this.render(); });
		logControls.append(allBtn, errBtn);
		this.body.appendChild(logControls);

		if (shownLog.length === 0) {
			this.body.appendChild(el('div', 'an-empty', [this.logFilter === 'errors' ? t('mcp.log.noErrors') : t('mcp.log.empty')]));
			return;
		}
		for (const entry of shownLog) {
			const when = McpPage.when(entry.time);
			const dur = tf('mcp.ms', entry.ms);
			const row = el('div', `an-row an-mcp-entry ${entry.ok ? '' : 'an-sev-error'}`);
			row.title = `${entry.tool} (${dur}) — ${when}${entry.args ? `\n${entry.args}` : ''}`;
			row.append(
				icon(entry.ok ? 'check' : 'error'),
				el('div', 'an-mcp-stack', [
					el('span', 'label', [entry.tool]),
					el('span', 'description', [entry.args ? `${when} · ${entry.args}` : when])
				]),
				el('span', 'tail', [dur])
			);
			this.body.appendChild(row);
		}
	}
}
