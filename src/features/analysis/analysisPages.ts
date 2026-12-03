// The Analysis result pages (module 17), one editor tab per tool: three streaming
// reports (Complexity & Hotspots, Dead Code, Security Scan) over the shared
// batch-then-done channel rhythm, the Import Graph list, and the Module Analysis page —
// the workspace's cross-file calls as the layered architecture overview the backend
// builds from the symbol store's dependency facts (`analysis_module_overview`: module
// and file cards with coupling metrics, every kept dependency a call-count-labelled
// arrow, the mermaid source along for the export), rendered on the native SVG board of
// moduleDiagram.ts (wheel zoom, drag pan, a zoom toolbar, the selection states and
// the right-click navigation) beside a collapsible tree of module dependencies → file
// pairs → call sites. Both views cap what they draw and the tree renders lazily, so no
// workspace size can stall the page. Loaded lazily behind the Analysis sidebar; nothing
// here belongs to the first-paint bundle.

import { Channel } from '../../platform/ipc/core';
import {
	analysisDeadCode,
	analysisImportGraph,
	analysisMetrics,
	analysisMetricsFiltered,
	analysisModuleEdgeDetail,
	analysisModuleOverview,
	analysisSecurity,
	type AnalysisStatus,
	type DeadCodeEvent,
	type DeadRow,
	type Finding,
	type ImportGraphData,
	type MetricRow,
	type MetricsEvent,
	type MetricsFilter,
	type ModuleEdge,
	type ModuleEdgeDetail,
	type ModuleEdgeTypes,
	type ModuleNode,
	type ModuleOverview,
	type SecurityEvent
} from '../../platform/ipc/analysis';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { workspaceSymbols, type WsSymbol } from '../../platform/ipc/search';

import { t, tf } from '../../platform/i18n';
import { KIND_ICONS, type DefinitionSubject } from '../search';
import { analysisTool, type AnalysisToolId } from './analysisTools';
import type { AnalysisPageView } from './types';
import { McpPage } from '../mcp';
import { DiagramView, moduleLabel } from './moduleDiagram';
import { actionButton, basename, el, icon, showContextMenu, type MenuEntry } from '../../platform/ui/index';

/* ---------- The backend shapes ---------- */

/** The editor's `openAnalysisPage` entry: build the page a tool's tab hosts. The
 *  Module Analysis tool takes a folder scope — the folders the Explorer's pick
 *  named; empty is the whole workspace. */
export function createAnalysisPage(tool: AnalysisToolId, container: HTMLElement, folders?: string[]): AnalysisPageView {
	switch (tool) {
		case 'modules': return new ModulePage(container, folders ?? []);
		case 'metrics': return new MetricsPage(container);
		case 'deadcode': return new DeadCodePage(container);
		case 'security': return new SecurityPage(container);
		case 'imports': return new ImportsPage(container);
		case 'mcp': return new McpPage(container);
	}
}

/* ---------- The shared page kit ---------- */

/** A page that streams `batch` / `done` rows over a channel, with a filter, a rerun
 *  action and the loading / empty / error states every report shares. Rows render into
 *  one flat list; subclasses decide what a row and a match are. */
/** How many streamed rows a report page retains: the page sorts and filters the
 *  retained window, and counts every row the backend sent — on a workspace whose
 *  report has more rows than this, the window keeps the renderer's memory flat and
 *  the footer says so (the totals stay exact). */
const RETAIN_ROWS = 20_000;
const REPORT_RENDER_PAGE = 500;

abstract class ReportPage<T> implements AnalysisPageView {
	protected rows: T[] = [];
	/** Every row the stream carried, retained or not — the honest total. */
	protected streamed = 0;
	protected filter = '';
	protected renderLimit = REPORT_RENDER_PAGE;
	private renderRaf: number | null = null;
	protected error: string | null = null;
	protected running = false;
	protected summary = '';
	protected runId = 0;
	/** The analysis index's latest status push: while a cold build parses under a
	 *  report, the building line says where it is instead of a bare spinner. */
	private buildStatus: AnalysisStatus | null = null;
	private readonly title: HTMLElement;
	private readonly filterInput: HTMLInputElement;
	private readonly progress: HTMLElement;
	private readonly buildingLine: HTMLElement;
	protected readonly list: HTMLElement;

	onOpen: ((path: string, line: number) => void) | null = null;
	onShowDefinition: ((subject: DefinitionSubject) => void) | null = null;

	constructor(container: HTMLElement, toolId: AnalysisToolId, extraControls: (HTMLElement | null)[] = []) {
		const tool = analysisTool(toolId);
		container.classList.add('an-page');
		this.title = el('span', 'an-title');
		this.filterInput = el('input', 'an-filter') as HTMLInputElement;
		this.filterInput.type = 'search';
		this.filterInput.placeholder = t('analysis.page.filter');
		this.filterInput.setAttribute('aria-label', t('analysis.page.filter'));
		let filterTimer: ReturnType<typeof setTimeout> | null = null;
		this.filterInput.addEventListener('input', () => {
			if (filterTimer !== null) clearTimeout(filterTimer);
			filterTimer = setTimeout(() => {
				filterTimer = null;
				this.filter = this.filterInput.value.trim().toLowerCase();
				this.renderLimit = REPORT_RENDER_PAGE;
				this.render();
			}, 100);
		});
		const header = el('div', 'an-header', [
			icon(tool.icon),
			this.title,
			this.filterInput,
			...extraControls,
			el('div', 'actions', [
				actionButton('refresh', t('analysis.page.rerun'), () => void this.start())
			])
		]);
		this.progress = el('div', 'an-progress');
		this.buildingLine = el('div', 'an-building');
		this.list = el('div', 'an-list');
		container.append(header, this.progress, this.buildingLine, this.list);
		this.render();
		// The report runs on open: the index is already built by then, so the first
		// batch is a query away, not a parse away — and on a cold index the build
		// streams the per-file reports itself, rows landing as files parse.
		void this.start();
	}

	/** The index status pushes (the editor area routes them): the building line's
	 *  live counts. Painted directly — a progress push must not re-render the list. */
	noteBuildStatus(status: AnalysisStatus | null): void {
		this.buildStatus = status;
		this.paintBuilding();
	}

	/** The building line under the progress bar: visible only while this page waits
	 *  on a build that is actually running. */
	private paintBuilding(): void {
		const status = this.buildStatus;
		this.buildingLine.textContent = this.running && status?.state === 'building'
			? tf('analysis.page.building', status.done, status.total)
			: '';
	}

	/** The typed channel + invoke of the report command. */
	protected abstract fetch(run: number): Promise<void>;

	/** One result row; clicks preview in the Definition panel via `this.showDefinition`. */
	protected abstract renderRow(row: T): HTMLElement;

	/** Whether a row survives the filter box. */
	protected abstract matches(row: T): boolean;

	/** What the title says once the stream ends (the subclass has the counters). */
	protected abstract doneTitle(): string;

	protected open(path: string, line: number): void {
		this.onOpen?.(path, line);
	}

	/** Preview a symbol or location in the bottom panel's Definition page, falling back
	 *  to opening the file in the editor when no Definition handler is wired. */
	protected showDefinition(subject: DefinitionSubject): void {
		if (this.onShowDefinition) {
			this.onShowDefinition(subject);
		} else {
			this.open(subject.path, subject.line + 1);
		}
	}

	protected async start(): Promise<void> {
		const run = ++this.runId;
		this.cancelScheduledRender();
		this.rows = [];
		this.streamed = 0;
		this.renderLimit = REPORT_RENDER_PAGE;
		this.error = null;
		this.summary = '';
		this.running = true;
		this.render();
		try {
			await this.fetch(run);
		} catch (error) {
			if (run === this.runId) this.error = String(error);
		}
		if (run !== this.runId) return; // a newer run took over
		this.cancelScheduledRender();
		this.running = false;
		this.render();
	}

	/** Coalesce streaming batch paints to at most one per animation frame so heavy
	 *  analyses on huge repos never block the main thread. */
	protected scheduleRender(): void {
		if (typeof requestAnimationFrame !== 'function') {
			this.render();
			return;
		}
		if (this.renderRaf !== null) return;
		this.renderRaf = requestAnimationFrame(() => {
			this.renderRaf = null;
			this.render();
		});
	}

	private cancelScheduledRender(): void {
		if (this.renderRaf !== null && typeof cancelAnimationFrame === 'function') {
			cancelAnimationFrame(this.renderRaf);
		}
		this.renderRaf = null;
	}

	/** Guard against a stale channel message after a rerun. */
	protected isCurrent(run: number): boolean {
		return run === this.runId;
	}

	/** Count a batch and keep its rows while the window has room. */
	protected retain(incoming: T[]): void {
		this.streamed += incoming.length;
		const room = RETAIN_ROWS - this.rows.length;
		if (room > 0) this.rows.push(...incoming.slice(0, room));
	}

	protected renderListRows(visible: T[]): void {
		const cap = Math.min(visible.length, this.renderLimit);
		const frag = document.createDocumentFragment();
		for (let i = 0; i < cap; i++) frag.appendChild(this.renderRow(visible[i]!));
		this.list.appendChild(frag);
		if (visible.length > cap) {
			const more = el('button', 'an-more an-more-btn', [tf('analysis.page.more', visible.length - cap)]) as HTMLButtonElement;
			more.type = 'button';
			more.addEventListener('click', () => {
				this.renderLimit += REPORT_RENDER_PAGE;
				this.render();
			});
			this.list.appendChild(more);
		}
	}

	render(): void {
		this.progress.classList.toggle('running', this.running);
		this.paintBuilding();
		this.title.textContent = this.running
			? `${t('analysis.page.loading')}…`
			: this.error
				? t('analysis.page.error')
				: this.doneTitle();
		this.list.textContent = '';
		if (!this.running && !this.error && this.rows.length === 0) {
			this.list.appendChild(el('div', 'an-empty', [t('analysis.page.empty')]));
			return;
		}
		const visible = this.rows.filter((row) => this.matches(row));
		this.renderListRows(visible);
		if (this.streamed > this.rows.length) {
			this.list.appendChild(el('div', 'an-more', [tf('analysis.page.retained', this.rows.length, this.streamed)]));
		}
	}
}

/* ---------- Complexity & Hotspots ---------- */

/** The dimensions the rows can be sorted by — one per column the rows carry,
 *  biggest first (name goes alphabetically), hotspot the default because it is
 *  the page's own ranking. The big-code-analysis columns push unmeasured rows
 *  to the end; maintainability is the one column where smaller is worse, so it
 *  runs ascending — the least maintainable function leads. */
const METRIC_SORTS = [
	{ id: 'hotspot', key: 'analysis.metrics.sort.hotspot', compare: (a: MetricRow, b: MetricRow) => b.hotspot - a.hotspot || b.complexity - a.complexity },
	{ id: 'complexity', key: 'analysis.metrics.sort.complexity', compare: (a: MetricRow, b: MetricRow) => b.complexity - a.complexity || b.hotspot - a.hotspot },
	{ id: 'cognitive', key: 'analysis.metrics.sort.cognitive', compare: (a: MetricRow, b: MetricRow) => (b.cognitive ?? -1) - (a.cognitive ?? -1) || b.complexity - a.complexity },
	{ id: 'mi', key: 'analysis.metrics.sort.mi', compare: (a: MetricRow, b: MetricRow) => (a.mi ?? 101) - (b.mi ?? 101) || b.complexity - a.complexity },
	{ id: 'lines', key: 'analysis.metrics.sort.lines', compare: (a: MetricRow, b: MetricRow) => b.lines - a.lines || b.hotspot - a.hotspot },
	{ id: 'params', key: 'analysis.metrics.sort.params', compare: (a: MetricRow, b: MetricRow) => b.params - a.params || b.hotspot - a.hotspot },
	{ id: 'nesting', key: 'analysis.metrics.sort.nesting', compare: (a: MetricRow, b: MetricRow) => b.nesting - a.nesting || b.hotspot - a.hotspot },
	{ id: 'refs', key: 'analysis.metrics.sort.refs', compare: (a: MetricRow, b: MetricRow) => b.refs - a.refs || b.hotspot - a.hotspot },
	{ id: 'name', key: 'analysis.metrics.sort.name', compare: (a: MetricRow, b: MetricRow) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()) || a.path.localeCompare(b.path) }
] as const;
type MetricSortId = typeof METRIC_SORTS[number]['id'];

const METRIC_PRESETS: readonly {
	id: string;
	labelKey: 'analysis.metrics.preset.all' | 'analysis.metrics.preset.highComplexity' | 'analysis.metrics.preset.highCognitive' | 'analysis.metrics.preset.lowMi' | 'analysis.metrics.preset.deepNesting' | 'analysis.metrics.preset.longFn' | 'analysis.metrics.preset.manyParams';
	titleKey?: 'analysis.metrics.preset.highComplexityTitle' | 'analysis.metrics.preset.highCognitiveTitle' | 'analysis.metrics.preset.lowMiTitle' | 'analysis.metrics.preset.deepNestingTitle' | 'analysis.metrics.preset.longFnTitle' | 'analysis.metrics.preset.manyParamsTitle';
	filter: MetricsFilter;
}[] = [
	{ id: 'all', labelKey: 'analysis.metrics.preset.all', filter: {} },
	{ id: 'highC', labelKey: 'analysis.metrics.preset.highComplexity', titleKey: 'analysis.metrics.preset.highComplexityTitle', filter: { minComplexity: 15 } },
	{ id: 'highCog', labelKey: 'analysis.metrics.preset.highCognitive', titleKey: 'analysis.metrics.preset.highCognitiveTitle', filter: { minCognitive: 20 } },
	{ id: 'lowMi', labelKey: 'analysis.metrics.preset.lowMi', titleKey: 'analysis.metrics.preset.lowMiTitle', filter: { maxMi: 55 } },
	{ id: 'deepNest', labelKey: 'analysis.metrics.preset.deepNesting', titleKey: 'analysis.metrics.preset.deepNestingTitle', filter: { minNesting: 4 } },
	{ id: 'longFn', labelKey: 'analysis.metrics.preset.longFn', titleKey: 'analysis.metrics.preset.longFnTitle', filter: { minLines: 80 } },
	{ id: 'manyParams', labelKey: 'analysis.metrics.preset.manyParams', titleKey: 'analysis.metrics.preset.manyParamsTitle', filter: { minParams: 6 } }
];

type NumericFilterKey = 'minComplexity' | 'minCognitive' | 'maxMi' | 'minNesting' | 'minLines' | 'minParams' | 'minRefs';

class MetricsPage extends ReportPage<MetricRow> {
	private sort: MetricSortId = 'hotspot';
	private metricsFilter: MetricsFilter = {};
	private activePreset = 'all';
	private filterOpen = false;
	private backendFiltered: MetricRow[] | null = null;
	private filterQueryToken = 0;
	private filterDebounce: ReturnType<typeof setTimeout> | null = null;

	private readonly filterToggleBtn: HTMLButtonElement;
	private readonly filterBadgeEl: HTMLElement;
	private readonly ribbonEl: HTMLElement;
	private readonly kpiHost: HTMLElement;
	private readonly resetBtn: HTMLButtonElement;
	private readonly filterDrawer: HTMLElement;
	private readonly presetButtons = new Map<string, HTMLButtonElement>();
	private readonly numInputs = new Map<NumericFilterKey, HTMLInputElement>();
	private readonly kindSelect: HTMLSelectElement;
	private readonly pathInput: HTMLInputElement;

	constructor(container: HTMLElement) {
		const sortSelect = el('select', 'an-sort') as HTMLSelectElement;
		for (const entry of METRIC_SORTS) {
			const option = el('option', undefined, [t(entry.key)]) as HTMLOptionElement;
			option.value = entry.id;
			sortSelect.appendChild(option);
		}
		sortSelect.value = 'hotspot';
		sortSelect.setAttribute('aria-label', t('analysis.metrics.sort'));
		sortSelect.addEventListener('change', () => {
			const picked = sortSelect.value as MetricSortId;
			if (METRIC_SORTS.some((entry) => entry.id === picked)) this.sort = picked;
			void this.resort();
		});

		const filterBadge = el('span', 'an-filter-badge');
		filterBadge.hidden = true;
		const filterToggleBtn = el('button', 'an-metrics-filter-btn', [
			icon('filter'),
			el('span', undefined, [t('analysis.metrics.filters')]),
			filterBadge
		]) as HTMLButtonElement;
		filterToggleBtn.type = 'button';
		filterToggleBtn.title = t('analysis.metrics.filtersTitle');

		super(container, 'metrics', [sortSelect, filterToggleBtn]);

		this.filterToggleBtn = filterToggleBtn;
		this.filterBadgeEl = filterBadge;
		this.filterToggleBtn.addEventListener('click', () => {
			this.filterOpen = !this.filterOpen;
			this.filterDrawer.hidden = !this.filterOpen;
			this.filterToggleBtn.classList.toggle('open', this.filterOpen);
		});

		// Quality-Gate Preset Pills + Live KPI Telemetry Ribbon
		const presetsWrap = el('div', 'an-metrics-presets');
		for (const preset of METRIC_PRESETS) {
			const btn = el('button', `an-preset-pill${preset.id === 'all' ? ' active' : ''}`, [t(preset.labelKey)]) as HTMLButtonElement;
			btn.type = 'button';
			if (preset.titleKey) btn.title = t(preset.titleKey);
			btn.addEventListener('click', () => this.applyPreset(preset.id));
			this.presetButtons.set(preset.id, btn);
			presetsWrap.appendChild(btn);
		}
		this.kpiHost = el('div', 'an-metrics-kpis');
		this.resetBtn = el('button', 'an-metrics-reset', [t('analysis.metrics.resetFilters')]) as HTMLButtonElement;
		this.resetBtn.type = 'button';
		this.resetBtn.hidden = true;
		this.resetBtn.addEventListener('click', () => this.resetAllFilters());
		this.ribbonEl = el('div', 'an-metrics-ribbon', [presetsWrap, this.kpiHost, this.resetBtn]);

		// Collapsible Precision Threshold Filter Drawer
		const makeNumField = (key: NumericFilterKey, labelKey: Parameters<typeof t>[0], max?: number) => {
			const input = el('input', 'an-mf-input') as HTMLInputElement;
			input.type = 'number';
			input.min = '0';
			if (max !== undefined) input.max = String(max);
			input.placeholder = '—';
			input.addEventListener('input', () => {
				const raw = input.value.trim();
				const parsed = raw === '' ? undefined : Number(raw);
				if (parsed !== undefined && !Number.isNaN(parsed)) this.metricsFilter[key] = parsed;
				else delete this.metricsFilter[key];
				this.activePreset = this.detectMatchingPreset();
				this.onMetricsFilterChanged();
			});
			this.numInputs.set(key, input);
			return el('label', 'an-mf-field', [el('span', 'an-mf-label', [t(labelKey)]), input]);
		};

		this.kindSelect = el('select', 'an-mf-select') as HTMLSelectElement;
		for (const [val, label] of [
			['', t('analysis.metrics.field.kindAll')],
			['function', 'function'],
			['method', 'method'],
			['constructor', 'constructor'],
			['closure', 'closure'],
			['macro', 'macro']
		] as const) {
			const opt = el('option', undefined, [label]) as HTMLOptionElement;
			opt.value = val;
			this.kindSelect.appendChild(opt);
		}
		this.kindSelect.addEventListener('change', () => {
			if (this.kindSelect.value) this.metricsFilter.kind = this.kindSelect.value;
			else delete this.metricsFilter.kind;
			this.activePreset = this.detectMatchingPreset();
			this.onMetricsFilterChanged();
		});

		this.pathInput = el('input', 'an-mf-input') as HTMLInputElement;
		this.pathInput.type = 'search';
		this.pathInput.placeholder = t('analysis.metrics.field.pathPrefixPlaceholder');
		this.pathInput.addEventListener('input', () => {
			const val = this.pathInput.value.trim();
			if (val) this.metricsFilter.pathPrefix = val;
			else delete this.metricsFilter.pathPrefix;
			this.activePreset = this.detectMatchingPreset();
			this.onMetricsFilterChanged();
		});

		this.filterDrawer = el('div', 'an-metrics-filters', [
			makeNumField('minComplexity', 'analysis.metrics.field.minComplexity'),
			makeNumField('minCognitive', 'analysis.metrics.field.minCognitive'),
			makeNumField('maxMi', 'analysis.metrics.field.maxMi', 100),
			makeNumField('minNesting', 'analysis.metrics.field.minNesting'),
			makeNumField('minLines', 'analysis.metrics.field.minLines'),
			makeNumField('minParams', 'analysis.metrics.field.minParams'),
			makeNumField('minRefs', 'analysis.metrics.field.minRefs'),
			el('label', 'an-mf-field', [el('span', 'an-mf-label', [t('analysis.metrics.field.kind')]), this.kindSelect]),
			el('label', 'an-mf-field wide', [el('span', 'an-mf-label', [t('analysis.metrics.field.pathPrefix')]), this.pathInput])
		]);
		this.filterDrawer.hidden = true;

		this.list.before(this.ribbonEl, this.filterDrawer);
		this.syncFilterChrome();
	}

	private activeMetricsFilterCount(): number {
		const f = this.metricsFilter;
		let n = 0;
		if (f.minComplexity !== undefined) n++;
		if (f.minCognitive !== undefined) n++;
		if (f.maxMi !== undefined) n++;
		if (f.minNesting !== undefined) n++;
		if (f.minLines !== undefined) n++;
		if (f.minParams !== undefined) n++;
		if (f.minRefs !== undefined) n++;
		if (f.kind) n++;
		if (f.pathPrefix) n++;
		return n;
	}

	private detectMatchingPreset(): string {
		if (this.activeMetricsFilterCount() === 0) return 'all';
		for (const p of METRIC_PRESETS) {
			if (p.id === 'all') continue;
			const keys = Object.keys(p.filter) as (keyof MetricsFilter)[];
			if (this.activeMetricsFilterCount() === keys.length && keys.every((k) => this.metricsFilter[k] === p.filter[k])) {
				return p.id;
			}
		}
		return '';
	}

	private applyPreset(presetId: string): void {
		const preset = METRIC_PRESETS.find((p) => p.id === presetId);
		if (!preset) return;
		this.metricsFilter = { ...preset.filter };
		this.activePreset = presetId;
		this.syncInputsFromFilter();
		this.onMetricsFilterChanged();
	}

	private resetAllFilters(): void {
		this.metricsFilter = {};
		this.activePreset = 'all';
		this.syncInputsFromFilter();
		this.onMetricsFilterChanged();
	}

	private syncInputsFromFilter(): void {
		for (const [key, input] of this.numInputs) {
			const v = this.metricsFilter[key];
			input.value = v === undefined ? '' : String(v);
		}
		this.kindSelect.value = this.metricsFilter.kind ?? '';
		this.pathInput.value = this.metricsFilter.pathPrefix ?? '';
	}

	private syncFilterChrome(): void {
		if (!this.filterToggleBtn) return;
		const count = this.activeMetricsFilterCount();
		this.filterToggleBtn.classList.toggle('has-active', count > 0);
		this.filterBadgeEl.hidden = count === 0;
		this.filterBadgeEl.textContent = count > 0 ? String(count) : '';
		this.resetBtn.hidden = count === 0;
		for (const [id, btn] of this.presetButtons) {
			btn.classList.toggle('active', id === this.activePreset);
		}
	}

	private onMetricsFilterChanged(): void {
		this.syncFilterChrome();
		if (this.filterDebounce !== null) {
			clearTimeout(this.filterDebounce);
			this.filterDebounce = null;
		}
		const count = this.activeMetricsFilterCount();
		if (count === 0 || this.streamed <= this.rows.length) {
			this.filterQueryToken++;
			this.backendFiltered = null;
			this.render();
			return;
		}
		// Massive repo where client retention window was capped: query backend directly
		// via `analysis_metrics_filtered` so no qualifying hotspot is missed.
		this.render();
		this.filterDebounce = setTimeout(() => {
			this.filterDebounce = null;
			void this.queryBackendFiltered();
		}, 140);
	}

	private async queryBackendFiltered(): Promise<void> {
		const token = ++this.filterQueryToken;
		const filterSnapshot: MetricsFilter = { ...this.metricsFilter };
		try {
			const rows = await analysisMetricsFiltered(filterSnapshot);
			if (token !== this.filterQueryToken) return;
			const entry = METRIC_SORTS.find((s) => s.id === this.sort) ?? METRIC_SORTS[0];
			rows.sort(entry.compare);
			this.backendFiltered = rows;
			this.render();
		} catch {
			if (token !== this.filterQueryToken) return;
			this.backendFiltered = null;
		}
	}

	protected async fetch(run: number): Promise<void> {
		this.backendFiltered = null;
		this.filterQueryToken++;
		const onEvent = new Channel<MetricsEvent>();
		onEvent.onmessage = (event) => {
			if (!this.isCurrent(run)) return;
			if (event.kind === 'batch') {
				this.retain(event.rows);
				this.scheduleRender();
			} else if (!event.cancelled) {
				this.summary = tf('analysis.metrics.summary', event.functions);
			}
		};
		await analysisMetrics(onEvent);
		await this.resort(false);
		if (this.isCurrent(run) && this.streamed > this.rows.length && this.activeMetricsFilterCount() > 0) {
			void this.queryBackendFiltered();
		}
	}

	private async resort(render = true): Promise<void> {
		const run = this.runId;
		const picked = this.sort;
		await new Promise((resolve) => setTimeout(resolve, 0));
		if (!this.isCurrent(run) || picked !== this.sort) return;
		const entry = METRIC_SORTS.find((sort) => sort.id === picked) ?? METRIC_SORTS[0];
		this.rows.sort(entry.compare);
		if (this.backendFiltered) this.backendFiltered.sort(entry.compare);
		if (render) this.render();
	}

	protected doneTitle(): string {
		return this.summary || t('analysis.tool.metrics');
	}

	protected matches(row: MetricRow): boolean {
		const f = this.metricsFilter;
		if (f) {
			if (f.minComplexity !== undefined && row.complexity < f.minComplexity) return false;
			if (f.minCognitive !== undefined && (row.cognitive === undefined || row.cognitive < f.minCognitive)) return false;
			if (f.maxMi !== undefined && (row.mi === undefined || row.mi > f.maxMi)) return false;
			if (f.minNesting !== undefined && row.nesting < f.minNesting) return false;
			if (f.minLines !== undefined && row.lines < f.minLines) return false;
			if (f.minParams !== undefined && row.params < f.minParams) return false;
			if (f.minRefs !== undefined && row.refs < f.minRefs) return false;
			if (f.kind && row.kind.toLowerCase() !== f.kind.toLowerCase()) return false;
			if (f.pathPrefix && !row.path.toLowerCase().startsWith(f.pathPrefix.toLowerCase())) return false;
		}
		if (!this.filter) return true;
		return row.name.toLowerCase().includes(this.filter)
			|| row.path.toLowerCase().includes(this.filter)
			|| (row.container ?? '').toLowerCase().includes(this.filter);
	}

	private matchesTextOnly(row: MetricRow): boolean {
		if (!this.filter) return true;
		return row.name.toLowerCase().includes(this.filter)
			|| row.path.toLowerCase().includes(this.filter)
			|| (row.container ?? '').toLowerCase().includes(this.filter);
	}

	override render(): void {
		super.render();
		if (!this.kpiHost) return;
		const source = this.backendFiltered ?? this.rows;
		const visible = this.backendFiltered
			? source.filter((r) => this.matchesTextOnly(r))
			: source.filter((r) => this.matches(r));

		if (this.backendFiltered && !this.running && !this.error) {
			this.list.textContent = '';
			if (visible.length === 0) {
				this.list.appendChild(el('div', 'an-empty', [t('analysis.page.empty')]));
			} else {
				this.renderListRows(visible);
			}
		}

		this.kpiHost.textContent = '';
		const total = Math.max(this.streamed, this.rows.length);
		if (total === 0) return;
		this.kpiHost.appendChild(el('span', 'an-kpi-chip', [
			el('strong', undefined, [String(visible.length)]),
			` / ${total}`
		]));
		if (visible.length > 0) {
			let sumC = 0;
			let sumMi = 0;
			let miCount = 0;
			for (const r of visible) {
				sumC += r.complexity;
				if (r.mi !== undefined) { sumMi += r.mi; miCount++; }
			}
			const avgC = sumC / visible.length;
			const cTone = avgC >= 15 ? ' danger' : avgC >= 8 ? ' warn' : ' ok';
			this.kpiHost.appendChild(el('span', `an-kpi-chip${cTone}`, [
				tf('analysis.metrics.kpi.avgC', ''),
				el('strong', undefined, [avgC.toFixed(1)])
			]));
			if (miCount > 0) {
				const avgMi = sumMi / miCount;
				const miTone = avgMi < 50 ? ' danger' : avgMi < 70 ? ' warn' : ' ok';
				this.kpiHost.appendChild(el('span', `an-kpi-chip${miTone}`, [
					tf('analysis.metrics.kpi.avgMi', ''),
					el('strong', undefined, [String(Math.round(avgMi))])
				]));
			}
		}
	}

	protected renderRow(row: MetricRow): HTMLElement {
		const label = row.container ? `${row.container}.${row.name}` : row.name;
		const metricsSummary = `C ${row.complexity} · L ${row.lines} · P ${row.params} · N ${row.nesting} · R ${row.refs} · H ${row.hotspot}`;
		const element = el('div', 'an-row an-report-row');
		element.title = row.cognitive === undefined
			? `${label}\n${row.path}:${row.line + 1}\n${metricsSummary}`
			: `${label}\n${row.path}:${row.line + 1}\n${metricsSummary}\n${tf('analysis.metrics.rich', row.cognitive, row.lloc ?? 0, row.halstead ?? 0, row.mi ?? 0)}`;
		const cCls = row.complexity >= 20 ? 'an-m-pill an-m-danger' : row.complexity >= 10 ? 'an-m-pill an-m-warn' : 'an-m-pill an-m-ok';
		const coCls = (row.cognitive ?? 0) >= 25 ? 'an-m-pill an-m-danger' : (row.cognitive ?? 0) >= 15 ? 'an-m-pill an-m-warn' : 'an-m-pill';
		const miCls = row.mi !== undefined
			? (row.mi <= 45 ? 'an-m-pill an-m-danger' : row.mi <= 65 ? 'an-m-pill an-m-warn' : 'an-m-pill an-m-ok')
			: 'an-m-pill';
		element.append(
			icon(KIND_ICONS[row.kind] ?? 'symbol-method'),
			el('div', 'an-report-main', [
				el('span', 'label', [label]),
				el('span', 'description', [`${row.path}:${row.line + 1}`])
			]),
			el('span', 'an-metrics', [
				el('span', cCls, [`C ${row.complexity}`]),
				...(row.cognitive !== undefined ? [el('span', coCls, [`Co ${row.cognitive}`])] : []),
				...(row.mi !== undefined ? [el('span', miCls, [`MI ${row.mi}`])] : []),
				el('span', undefined, [`L ${row.lines}`]),
				el('span', undefined, [`P ${row.params}`]),
				el('span', undefined, [`N ${row.nesting}`]),
				el('span', undefined, [`R ${row.refs}`])
			]),
			el('span', 'tail', [`H ${row.hotspot}`])
		);
		element.addEventListener('click', () => this.showDefinition({
			kind: row.kind,
			name: label,
			path: row.path,
			line: row.line,
			...(row.lines > 1 && { endLine: row.line + row.lines - 1 })
		}));
		return element;
	}
}

/* ---------- Dead Code ---------- */

type DeadSortId = 'lines' | 'name' | 'path';

class DeadCodePage extends ReportPage<DeadRow> {
	private includeExported = false;
	private kindFilter = '';
	private sortMode: DeadSortId = 'lines';
	private readonly ribbonEl: HTMLElement;
	private readonly kindHost: HTMLElement;
	private readonly kpiHost: HTMLElement;

	constructor(container: HTMLElement) {
		const checkbox = el('input') as HTMLInputElement;
		checkbox.type = 'checkbox';
		checkbox.id = 'an-dead-exported';
		checkbox.addEventListener('change', () => {
			this.includeExported = checkbox.checked;
			void this.start();
		});
		const label = el('label', 'an-option', [checkbox, t('analysis.deadcode.includeExported')]);
		const sortSelect = el('select', 'an-sort') as HTMLSelectElement;
		sortSelect.setAttribute('aria-label', t('analysis.deadcode.sort'));
		for (const [val, key] of [
			['lines', 'analysis.deadcode.sort.lines'],
			['name', 'analysis.deadcode.sort.name'],
			['path', 'analysis.deadcode.sort.path']
		] as const) {
			const opt = el('option', undefined, [t(key)]) as HTMLOptionElement;
			opt.value = val;
			sortSelect.appendChild(opt);
		}
		sortSelect.value = 'lines';
		sortSelect.addEventListener('change', () => {
			this.sortMode = sortSelect.value as DeadSortId;
			this.sortRows();
			this.render();
		});
		super(container, 'deadcode', [sortSelect, label]);
		this.kindHost = el('div', 'an-metrics-presets');
		this.kpiHost = el('div', 'an-metrics-kpis');
		this.ribbonEl = el('div', 'an-metrics-ribbon', [this.kindHost, this.kpiHost]);
		this.ribbonEl.hidden = true;
		this.list.before(this.ribbonEl);
	}

	private sortRows(): void {
		if (this.sortMode === 'lines') {
			this.rows.sort((a, b) => b.lines - a.lines || a.path.localeCompare(b.path) || a.line - b.line);
		} else if (this.sortMode === 'name') {
			this.rows.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()) || a.path.localeCompare(b.path));
		} else {
			this.rows.sort((a, b) => a.path.localeCompare(b.path) || a.line - b.line);
		}
	}

	protected async fetch(run: number): Promise<void> {
		const onEvent = new Channel<DeadCodeEvent>();
		onEvent.onmessage = (event) => {
			if (!this.isCurrent(run)) return;
			if (event.kind === 'batch') {
				this.retain(event.rows);
				this.scheduleRender();
			} else if (!event.cancelled) {
				this.summary = tf('analysis.deadcode.summary', event.found);
			}
		};
		await analysisDeadCode(this.includeExported, onEvent);
		if (this.isCurrent(run)) this.sortRows();
	}

	protected doneTitle(): string {
		return this.summary || t('analysis.tool.deadcode');
	}

	protected matches(row: DeadRow): boolean {
		if (this.kindFilter && row.kind !== this.kindFilter) return false;
		if (!this.filter) return true;
		return row.name.toLowerCase().includes(this.filter)
			|| row.path.toLowerCase().includes(this.filter)
			|| (row.container ?? '').toLowerCase().includes(this.filter);
	}

	override render(): void {
		super.render();
		if (!this.ribbonEl) return;
		if (this.rows.length === 0) {
			this.ribbonEl.hidden = true;
			return;
		}
		this.ribbonEl.hidden = false;
		const kindCounts = new Map<string, number>();
		let privateCount = 0;
		let exportedCount = 0;
		for (const row of this.rows) {
			kindCounts.set(row.kind, (kindCounts.get(row.kind) ?? 0) + 1);
			if (row.exported) exportedCount++;
			else privateCount++;
		}
		if (this.kindFilter && !kindCounts.has(this.kindFilter)) this.kindFilter = '';
		this.kindHost.textContent = '';
		const addPill = (id: string, text: string) => {
			const btn = el('button', `an-preset-pill${this.kindFilter === id ? ' active' : ''}`, [text]) as HTMLButtonElement;
			btn.type = 'button';
			btn.addEventListener('click', () => {
				this.kindFilter = id;
				this.render();
			});
			this.kindHost.appendChild(btn);
		};
		addPill('', `${t('analysis.deadcode.kind.all')} (${this.rows.length})`);
		for (const [kind, count] of [...kindCounts.entries()].sort((a, b) => b[1] - a[1]).slice(0, 6)) {
			addPill(kind, `${kind} (${count})`);
		}
		const visible = this.rows.filter((r) => this.matches(r));
		const reclaimable = visible.reduce((sum, r) => sum + r.lines, 0);
		this.kpiHost.textContent = '';
		this.kpiHost.append(
			el('span', 'an-kpi-chip warn', [tf('analysis.deadcode.kpi.reclaimable', reclaimable.toLocaleString())]),
			el('span', 'an-kpi-chip', [tf('analysis.deadcode.kpi.privateCount', privateCount)]),
			...(exportedCount > 0 ? [el('span', 'an-kpi-chip', [tf('analysis.deadcode.kpi.exportedCount', exportedCount)])] : [])
		);
	}

	protected renderRow(row: DeadRow): HTMLElement {
		const label = row.container ? `${row.container}.${row.name}` : row.name;
		const scopeNote = row.exported ? t('analysis.deadcode.exported') : t('analysis.deadcode.private');
		const element = el('div', 'an-row an-report-row');
		element.title = `${label} (${row.kind})\n${row.path}:${row.line + 1} · ${row.lines} ln\n${scopeNote}`;
		element.append(
			icon(KIND_ICONS[row.kind] ?? 'symbol-method'),
			el('div', 'an-report-main', [
				el('span', 'label', [label]),
				el('span', 'description', [`${row.path}:${row.line + 1}`])
			]),
			...(row.exported ? [el('span', 'an-chip', ['exported'])] : []),
			el('span', 'tail', [`${row.lines} ln`])
		);
		element.addEventListener('click', () => this.showDefinition({
			kind: row.kind,
			name: label,
			path: row.path,
			line: row.line,
			...(row.lines > 1 && { endLine: row.line + row.lines - 1 })
		}));
		return element;
	}
}

/* ---------- Security Scan ---------- */

const SEVERITY_ICONS: Record<string, string> = { error: 'error', warning: 'warning', info: 'info' };
const SEVERITY_ORDER: Record<string, number> = { error: 0, warning: 1, info: 2 };

class SecurityPage extends ReportPage<Finding> {
	private sevFilter: '' | 'error' | 'warning' | 'info' = '';
	private ruleFilter = '';
	private readonly ribbonEl: HTMLElement;
	private readonly sevHost: HTMLElement;
	private readonly ruleHost: HTMLElement;

	constructor(container: HTMLElement) {
		super(container, 'security');
		this.sevHost = el('div', 'an-metrics-presets');
		this.ruleHost = el('div', 'an-metrics-kpis');
		this.ribbonEl = el('div', 'an-metrics-ribbon', [this.sevHost, this.ruleHost]);
		this.ribbonEl.hidden = true;
		this.list.before(this.ribbonEl);
	}

	protected async fetch(run: number): Promise<void> {
		const onEvent = new Channel<SecurityEvent>();
		onEvent.onmessage = (event) => {
			if (!this.isCurrent(run)) return;
			if (event.kind === 'batch') {
				this.retain(event.findings);
				this.scheduleRender();
			} else if (!event.cancelled) {
				this.summary = tf('analysis.security.summary', event.findings);
			}
		};
		await analysisSecurity(onEvent);
		this.rows.sort((a, b) => (SEVERITY_ORDER[a.severity] - SEVERITY_ORDER[b.severity]) || a.path.localeCompare(b.path));
	}

	protected doneTitle(): string {
		return this.summary || t('analysis.tool.security');
	}

	protected matches(row: Finding): boolean {
		if (this.sevFilter && row.severity !== this.sevFilter) return false;
		if (this.ruleFilter && row.ruleId !== this.ruleFilter) return false;
		if (!this.filter) return true;
		return row.message.toLowerCase().includes(this.filter)
			|| row.ruleId.toLowerCase().includes(this.filter)
			|| row.path.toLowerCase().includes(this.filter)
			|| row.cwe.toLowerCase().includes(this.filter);
	}

	override render(): void {
		super.render();
		if (!this.ribbonEl) return;
		if (this.rows.length === 0) {
			this.ribbonEl.hidden = true;
			return;
		}
		this.ribbonEl.hidden = false;
		let errors = 0;
		let warnings = 0;
		let infos = 0;
		const ruleCounts = new Map<string, number>();
		for (const r of this.rows) {
			if (r.severity === 'error') errors++;
			else if (r.severity === 'warning') warnings++;
			else infos++;
			ruleCounts.set(r.ruleId, (ruleCounts.get(r.ruleId) ?? 0) + 1);
		}
		this.sevHost.textContent = '';
		const addSev = (val: '' | 'error' | 'warning' | 'info', label: string, tone = '') => {
			const btn = el('button', `an-preset-pill${tone ? ` ${tone}` : ''}${this.sevFilter === val ? ' active' : ''}`, [label]) as HTMLButtonElement;
			btn.type = 'button';
			btn.addEventListener('click', () => {
				this.sevFilter = val;
				this.render();
			});
			this.sevHost.appendChild(btn);
		};
		addSev('', tf('analysis.security.sev.all', this.rows.length));
		if (errors > 0) addSev('error', tf('analysis.security.sev.error', errors), 'an-pill-danger');
		if (warnings > 0) addSev('warning', tf('analysis.security.sev.warning', warnings), 'an-pill-warn');
		if (infos > 0) addSev('info', tf('analysis.security.sev.info', infos));

		this.ruleHost.textContent = '';
		for (const [ruleId, count] of [...ruleCounts.entries()].sort((a, b) => b[1] - a[1]).slice(0, 5)) {
			const chip = el('button', `an-preset-pill${this.ruleFilter === ruleId ? ' active' : ''}`, [`${ruleId} (${count})`]) as HTMLButtonElement;
			chip.type = 'button';
			chip.addEventListener('click', () => {
				this.ruleFilter = this.ruleFilter === ruleId ? '' : ruleId;
				this.render();
			});
			this.ruleHost.appendChild(chip);
		}
	}

	protected renderRow(row: Finding): HTMLElement {
		const element = el('div', `an-row an-report-row an-sev-${row.severity}`);
		element.title = `[${row.severity.toUpperCase()}] ${row.ruleId}${row.cwe ? ` (${row.cwe})` : ''}\n${row.message}\n${row.path}:${row.line + 1}`;
		element.append(
			icon(SEVERITY_ICONS[row.severity] ?? 'info'),
			el('div', 'an-report-main', [
				el('span', 'label', [row.message]),
				el('span', 'description', [`${row.path}:${row.line + 1}`])
			]),
			...(row.cwe ? [el('span', 'an-chip an-chip-muted', [row.cwe])] : []),
			el('span', 'an-chip', [row.ruleId])
		);
		element.addEventListener('click', () => this.showDefinition({
			kind: 'file',
			name: `${row.ruleId}: ${row.message}`,
			path: row.path,
			line: row.line
		}));
		return element;
	}
}

/* ---------- Module Analysis (9-volume interactive explorer) ---------- */

const DEPTH_OPTIONS = [
	{ value: 0, key: 'analysis.modules.depth.auto' },
	{ value: 1, key: 'analysis.modules.depth.l1' },
	{ value: 2, key: 'analysis.modules.depth.l2' },
	{ value: 3, key: 'analysis.modules.depth.files' }
] as const;

const EDGE_TYPE_OPTIONS: readonly { key: keyof ModuleEdgeTypes; labelKey: 'analysis.modules.edgeType.calls' | 'analysis.modules.edgeType.typeRefs' | 'analysis.modules.edgeType.baseRefs' | 'analysis.modules.edgeType.imports' }[] = [
	{ key: 'calls', labelKey: 'analysis.modules.edgeType.calls' },
	{ key: 'typeRefs', labelKey: 'analysis.modules.edgeType.typeRefs' },
	{ key: 'baseRefs', labelKey: 'analysis.modules.edgeType.baseRefs' },
	{ key: 'imports', labelKey: 'analysis.modules.edgeType.imports' }
];

const MAX_EDGE_DETAIL_CACHE = 50;

/** The Module Analysis page: nine-volume-backed layered architecture explorer with
 *  Netron-inspired interactive SVG canvas, progressive breadcrumb drill-down, depth
 *  selector, cycles-only & neighborhood isolation filters, resizable right-hand
 *  Properties Inspector drawer, and synchronized list view. */
class ModulePage implements AnalysisPageView {
	private overview: ModuleOverview | null = null;
	private loading = true;
	private error: string | null = null;
	private buildStatus: AnalysisStatus | null = null;
	private filter = '';
	private view: 'graph' | 'list' = 'graph';
	/** Active drill-down directory prefix (`null` = workspace root). */
	private scope: string | null = null;
	/** Grouping depth: 0=Auto, 1=L1, 2=L2, 3=Files. */
	private depth = 0;
	/** Enabled edge types: only function calls are enabled by default. */
	private edgeTypes: ModuleEdgeTypes = { calls: true, typeRefs: false, baseRefs: false, imports: false };
	private cyclesOnly = false;
	private highInstOnly = false;
	private hubsOnly = false;
	/** Optional neighborhood isolation target node id. */
	private focusedNodeId: string | null = null;
	private readonly healthHost: HTMLElement = el('div', 'an-mod-health');
	private selected: { kind: 'node' | 'edge'; id: string } | null = null;
	private edgeDetailCache = new Map<string, ModuleEdgeDetail>();
	private edgeDetailLoading = false;
	private edgeDetailToken = 0;
	private loadToken = 0;
	private inspectorWidth = 360;
	private readonly folders: string[];
	private symbolSearchToken = 0;
	private symbolResults: WsSymbol[] = [];
	private matchedSymbol: WsSymbol | null = null;

	private readonly drawing: DiagramView;
	private readonly title: HTMLElement;
	private readonly edgeFilterBar: HTMLElement;
	private readonly breadcrumbsBar: HTMLElement;
	private readonly statusHost: HTMLElement;
	private readonly workspace: HTMLElement;
	private readonly body: HTMLElement;
	private readonly inspectorSash: HTMLElement;
	private readonly inspector: HTMLElement;
	private readonly graphbar: HTMLElement;
	private readonly filterInput: HTMLInputElement;
	private readonly symbolInput: HTMLInputElement;
	private readonly symbolDropdown: HTMLElement;
	private readonly depthSelect: HTMLSelectElement;
	private readonly cyclesBtn: HTMLButtonElement;
	private readonly toggles: { graph: HTMLElement; list: HTMLElement };

	onOpen: ((path: string, line: number) => void) | null = null;
	onShowDefinition: ((subject: DefinitionSubject) => void) | null = null;

	constructor(container: HTMLElement, folders: string[]) {
		this.folders = folders;
		// When opened via right-click on a single folder, immediately scope into that
		// folder so the overview analyzes the modules *inside* it.
		if (folders.length === 1) {
			this.scope = folders[0]!;
		}
		container.classList.add('an-page', 'an-graph');
		this.title = el('span', 'an-title');
		this.filterInput = el('input', 'an-filter') as HTMLInputElement;
		this.filterInput.type = 'search';
		this.filterInput.placeholder = t('analysis.page.filter');
		this.filterInput.setAttribute('aria-label', t('analysis.page.filter'));
		let filterTimer: ReturnType<typeof setTimeout> | null = null;
		this.filterInput.addEventListener('input', () => {
			if (filterTimer !== null) clearTimeout(filterTimer);
			filterTimer = setTimeout(() => {
				filterTimer = null;
				this.filter = this.filterInput.value.trim().toLowerCase();
				this.render();
			}, 100);
		});
		this.filterInput.addEventListener('keydown', (event) => {
			if (event.key !== 'Enter') return;
			const { nodes } = this.visibleGraph();
			if (nodes.length === 0) return;
			const q = this.filter;
			const exact = q
				? nodes.find((n) => n.label.toLowerCase().includes(q) || n.id.toLowerCase().includes(q)) ?? nodes[0]
				: nodes[0];
			this.jumpTo(exact.id);
		});

		this.depthSelect = el('select', 'an-sort an-depth') as HTMLSelectElement;
		this.depthSelect.setAttribute('aria-label', t('analysis.modules.depth'));
		for (const opt of DEPTH_OPTIONS) {
			const o = el('option', undefined, [t(opt.key)]) as HTMLOptionElement;
			o.value = String(opt.value);
			this.depthSelect.appendChild(o);
		}
		this.depthSelect.value = '0';
		this.depthSelect.addEventListener('change', () => {
			this.depth = Number(this.depthSelect.value) || 0;
			void this.load();
		});

		this.cyclesBtn = el('button', 'an-cycles-btn') as HTMLButtonElement;
		this.cyclesBtn.hidden = true;
		this.cyclesBtn.addEventListener('click', () => {
			this.cyclesOnly = !this.cyclesOnly;
			this.cyclesBtn.classList.toggle('on', this.cyclesOnly);
			this.render();
		});

		const graphToggle = el('button', 'an-toggle on', [t('analysis.modules.view.graph')]);
		const listToggle = el('button', 'an-toggle', [t('analysis.modules.view.tree')]);
		graphToggle.addEventListener('click', () => this.setView('graph'));
		listToggle.addEventListener('click', () => this.setView('list'));
		this.toggles = { graph: graphToggle, list: listToggle };

		this.drawing = new DiagramView({
			onActivateNode: (node) => {
				if (node.kind === 'file') this.onOpen?.(node.id, 1);
				else if (node.expandable) this.drillInto(node.id);
			},
			onSelect: (hit) => {
				if (!hit || (this.selected && this.selected.kind === hit.kind && this.selected.id === hit.id)) {
					this.clearSelection();
				} else {
					this.selectElement(hit);
				}
			},
			onNodeContext: (x, y, id) => this.nodeMenu(x, y, id),
			onEdgeContext: (x, y, id) => this.edgeMenu(x, y, id),
			onEscape: () => {
				if (this.selected) this.clearSelection();
				else if (this.focusedNodeId) this.setFocusNode(null);
			}
		});

		this.edgeFilterBar = this.buildEdgeFilterBar();
		this.graphbar = el('div', 'an-graphbar');
		this.drawing.host.append(this.graphbar);
		this.breadcrumbsBar = el('div', 'an-breadcrumbs');
		this.statusHost = el('div');
		this.body = el('div', 'an-list');
		this.inspectorSash = el('div', 'an-insp-sash');
		this.inspectorSash.hidden = true;
		this.wireInspectorSash();
		this.inspector = el('aside', 'an-inspector');
		this.inspector.hidden = true;
		this.inspector.style.width = `${this.inspectorWidth}px`;
		this.workspace = el('div', 'an-mod-workspace', [this.drawing.host, this.body, this.inspectorSash, this.inspector]);

		this.symbolInput = el('input', 'an-sym-search') as HTMLInputElement;
		this.symbolInput.type = 'search';
		this.symbolInput.placeholder = t('analysis.modules.symbolSearch');
		this.symbolInput.setAttribute('aria-label', t('analysis.modules.symbolSearch'));
		this.symbolDropdown = el('div', 'an-sym-dropdown');
		this.symbolDropdown.hidden = true;
		const symbolWrap = el('div', 'an-sym-search-wrap', [
			icon('search'),
			this.symbolInput,
			this.symbolDropdown
		]);
		let symTimer: ReturnType<typeof setTimeout> | null = null;
		this.symbolInput.addEventListener('input', () => {
			if (symTimer !== null) clearTimeout(symTimer);
			const q = this.symbolInput.value.trim();
			if (!q) {
				this.symbolResults = [];
				this.symbolDropdown.hidden = true;
				return;
			}
			symTimer = setTimeout(() => {
				symTimer = null;
				void this.runSymbolSearch(q);
			}, 140);
		});
		this.symbolInput.addEventListener('focus', () => {
			if (this.symbolInput.value.trim() && this.symbolResults.length > 0) {
				this.symbolDropdown.hidden = false;
			}
		});
		this.symbolInput.addEventListener('keydown', (event) => {
			if (event.key === 'Escape') {
				this.symbolDropdown.hidden = true;
			} else if (event.key === 'Enter' && this.symbolResults.length > 0) {
				event.preventDefault();
				this.selectSearchedSymbol(this.symbolResults[0]!);
			}
		});
		document.addEventListener('pointerdown', (event) => {
			if (!symbolWrap.contains(event.target as Node)) this.symbolDropdown.hidden = true;
		});

		container.append(
			el('div', 'an-header', [
				icon('symbol-module'),
				this.title,
				symbolWrap,
				this.filterInput,
				this.depthSelect,
				this.cyclesBtn,
				el('div', 'an-toggles', [graphToggle, listToggle]),
				el('div', 'actions', [
					actionButton('copy', t('analysis.modules.copyMermaid'), () => this.copyMermaid()),
					actionButton('refresh', t('analysis.page.rerun'), () => void this.load())
				])
			]),
			this.edgeFilterBar,
			this.breadcrumbsBar,
			this.statusHost,
			this.workspace
		);
		this.render();
		void this.load();
	}

	private wireInspectorSash(): void {
		let startX = 0;
		let startW = this.inspectorWidth;
		const onMove = (event: PointerEvent) => {
			const maxW = Math.max(640, Math.floor(window.innerWidth * 0.72));
			const next = Math.max(260, Math.min(maxW, startW + (startX - event.clientX)));
			this.inspectorWidth = next;
			this.inspector.style.width = `${next}px`;
		};
		const onUp = () => {
			this.inspectorSash.classList.remove('active');
			window.removeEventListener('pointermove', onMove);
			window.removeEventListener('pointerup', onUp);
			window.removeEventListener('pointercancel', onUp);
		};
		this.inspectorSash.addEventListener('pointerdown', (event) => {
			if (event.button !== 0) return;
			event.preventDefault();
			startX = event.clientX;
			startW = this.inspector.offsetWidth || this.inspectorWidth;
			this.inspectorSash.classList.add('active');
			window.addEventListener('pointermove', onMove);
			window.addEventListener('pointerup', onUp);
			window.addEventListener('pointercancel', onUp);
		});
	}

	private setView(view: 'graph' | 'list'): void {
		if (this.view === view) return;
		this.view = view;
		this.toggles.graph.classList.toggle('on', view === 'graph');
		this.toggles.list.classList.toggle('on', view === 'list');
		this.render();
	}

	private drillInto(scope: string | null): void {
		const next = scope || null;
		if (next === this.scope) return;
		this.scope = next;
		this.selected = null;
		this.focusedNodeId = null;
		this.cyclesOnly = false;
		this.cyclesBtn.classList.remove('on');
		void this.load();
	}

	private setFocusNode(nodeId: string | null): void {
		const next = nodeId === this.focusedNodeId ? null : nodeId;
		this.focusedNodeId = next;
		if (next) this.selected = { kind: 'node', id: next };
		this.render();
		if (next) this.drawing.focusElement(next);
	}

	private buildEdgeFilterBar(): HTMLElement {
		const bar = el('div', 'an-edge-filters', [
			el('span', 'an-edge-filters-label', [t('analysis.modules.edgeTypes')])
		]);
		for (const opt of EDGE_TYPE_OPTIONS) {
			const checked = this.edgeTypes[opt.key];
			const cb = el('input') as HTMLInputElement;
			cb.type = 'checkbox';
			cb.checked = checked;
			const label = el('label', `an-edge-check${checked ? ' on' : ''}`, [
				cb,
				el('span', undefined, [t(opt.labelKey)])
			]);
			cb.addEventListener('change', () => {
				this.edgeTypes = { ...this.edgeTypes, [opt.key]: cb.checked };
				label.classList.toggle('on', cb.checked);
				void this.load();
			});
			bar.append(label);
		}
		bar.append(this.healthHost);
		return bar;
	}

	private async load(): Promise<void> {
		const token = ++this.loadToken;
		this.loading = true;
		this.error = null;
		this.selected = null;
		this.focusedNodeId = null;
		this.edgeDetailToken++;
		this.edgeDetailLoading = false;
		this.edgeDetailCache.clear();
		this.render();
		try {
			const overview = await analysisModuleOverview(this.scope, this.depth, this.folders, this.edgeTypes);
			if (token !== this.loadToken) return;
			this.overview = overview;
		} catch (error) {
			if (token !== this.loadToken) return;
			this.overview = null;
			this.error = String(error);
		}
		this.loading = false;
		this.render();
	}

	noteBuildStatus(status: AnalysisStatus | null): void {
		this.buildStatus = status;
		if (this.loading) this.render();
	}

	destroy(): void {
		this.drawing.destroy();
	}

	private visibleGraph(): { nodes: ModuleNode[]; edges: ModuleEdge[] } {
		const ov = this.overview;
		if (!ov) return { nodes: [], edges: [] };
		let nodes = ov.nodes;
		let edges = ov.edges;
		if (this.cyclesOnly) {
			const cycleIds = new Set(nodes.filter((n) => n.inCycle).map((n) => n.id));
			nodes = nodes.filter((n) => cycleIds.has(n.id));
			edges = edges.filter((e) => e.isCycle && cycleIds.has(e.from) && cycleIds.has(e.to));
		}
		if (this.highInstOnly) {
			const instIds = new Set(nodes.filter((n) => n.instability >= 0.75).map((n) => n.id));
			nodes = nodes.filter((n) => instIds.has(n.id));
			edges = edges.filter((e) => instIds.has(e.from) && instIds.has(e.to));
		}
		if (this.hubsOnly) {
			const hubIds = new Set(nodes.filter((n) => n.fanIn + n.fanOut >= 4).map((n) => n.id));
			nodes = nodes.filter((n) => hubIds.has(n.id));
			edges = edges.filter((e) => hubIds.has(e.from) && hubIds.has(e.to));
		}
		if (this.focusedNodeId) {
			const fid = this.focusedNodeId;
			const relatedEdges = edges.filter((e) => e.from === fid || e.to === fid);
			const keepIds = new Set<string>([fid]);
			for (const e of relatedEdges) {
				keepIds.add(e.from);
				keepIds.add(e.to);
			}
			nodes = nodes.filter((n) => keepIds.has(n.id));
			edges = relatedEdges;
		}
		if (this.filter) {
			const q = this.filter;
			const direct = new Set(nodes.filter((n) =>
				n.id.toLowerCase().includes(q) || n.label.toLowerCase().includes(q)
			).map((n) => n.id));
			const keptEdges = edges.filter((e) =>
				direct.has(e.from) || direct.has(e.to) || e.topSymbols.some((s) => s.toLowerCase().includes(q))
			);
			const keepNodes = new Set(direct);
			for (const e of keptEdges) {
				keepNodes.add(e.from);
				keepNodes.add(e.to);
			}
			nodes = nodes.filter((n) => keepNodes.has(n.id));
			edges = keptEdges;
		}
		return { nodes, edges };
	}

	render(): void {
		const ov = this.overview;
		this.title.textContent = this.loading
			? `${t('analysis.page.loading')}…`
			: this.error
				? t('analysis.page.error')
				: (ov ? tf('analysis.modules.summary', ov.nodes.length, ov.edges.length, ov.cycles.length) : '');

		const cycleCount = ov?.cycles.length ?? 0;
		if (cycleCount === 0 && this.cyclesOnly) {
			this.cyclesOnly = false;
		}
		this.cyclesBtn.hidden = cycleCount === 0;
		this.cyclesBtn.textContent = tf('analysis.modules.cyclesOnly', cycleCount);
		this.cyclesBtn.classList.toggle('on', this.cyclesOnly);
		this.renderHealthStrip();

		this.renderBreadcrumbs();
		this.statusHost.textContent = '';
		const status = (text: string, cls = 'an-empty') => this.statusHost.appendChild(el('div', cls, [text]));

		if (this.loading) {
			status(this.buildStatus?.state === 'building'
				? tf('analysis.page.building', this.buildStatus.done, this.buildStatus.total)
				: `${t('analysis.page.loading')}…`);
			this.drawing.setGraph([], []);
			this.updateGraphbar();
			this.renderInspector();
			this.syncView();
			return;
		}
		if (this.error) {
			status(this.error);
			this.drawing.setGraph([], []);
			this.updateGraphbar();
			this.renderInspector();
			this.syncView();
			return;
		}
		if (!ov || ov.nodes.length === 0) {
			status(t('analysis.modules.empty'));
			this.drawing.setGraph([], []);
			this.updateGraphbar();
			this.renderInspector();
			this.syncView();
			return;
		}

		const { nodes, edges } = this.visibleGraph();
		if (nodes.length === 0) {
			status(t('analysis.page.empty'));
		}

		if (this.view === 'graph') {
			this.drawing.setGraph(nodes, edges);
			this.applySelectionStates(nodes, edges);
		} else {
			this.renderList(nodes, edges, status);
		}
		this.updateGraphbar();
		this.renderInspector();
		this.syncView();
	}

	private renderHealthStrip(): void {
		this.healthHost.textContent = '';
		const ov = this.overview;
		if (this.loading || this.error || !ov || ov.nodes.length === 0) return;
		const highInstCount = ov.nodes.filter((n) => n.instability >= 0.75).length;
		const hubNodes = ov.nodes.filter((n) => n.fanIn + n.fanOut >= 4);
		if (highInstCount === 0 && this.highInstOnly) this.highInstOnly = false;
		if (hubNodes.length === 0 && this.hubsOnly) this.hubsOnly = false;
		if (highInstCount > 0) {
			const btn = el('button', `an-preset-pill${this.highInstOnly ? ' active' : ''}`, [tf('analysis.modules.health.highInst', highInstCount)]) as HTMLButtonElement;
			btn.type = 'button';
			btn.title = t('analysis.modules.health.highInstTitle');
			btn.addEventListener('click', () => { this.highInstOnly = !this.highInstOnly; this.render(); });
			this.healthHost.appendChild(btn);
		}
		if (hubNodes.length > 0) {
			const btn = el('button', `an-preset-pill${this.hubsOnly ? ' active' : ''}`, [tf('analysis.modules.health.hubsOnly', hubNodes.length)]) as HTMLButtonElement;
			btn.type = 'button';
			btn.title = t('analysis.modules.health.hubsOnlyTitle');
			btn.addEventListener('click', () => { this.hubsOnly = !this.hubsOnly; this.render(); });
			this.healthHost.appendChild(btn);
		}
		const avgInst = ov.nodes.reduce((sum, n) => sum + n.instability, 0) / ov.nodes.length;
		const instTone = avgInst >= 0.75 ? ' danger' : avgInst >= 0.45 ? ' warn' : ' ok';
		this.healthHost.appendChild(el('span', `an-kpi-chip${instTone}`, [tf('analysis.modules.health.avgInst', avgInst.toFixed(2))]));
		const topHub = ov.nodes.reduce((best, n) => (n.fanIn + n.fanOut > best.fanIn + best.fanOut ? n : best), ov.nodes[0]!);
		if (topHub.fanIn + topHub.fanOut > 0) {
			const hubBtn = el('button', 'an-kpi-chip an-kpi-link', [tf('analysis.modules.health.hub', moduleLabel(topHub.id))]) as HTMLButtonElement;
			hubBtn.type = 'button';
			hubBtn.title = tf('analysis.modules.health.hubTitle', topHub.fanIn, topHub.fanOut);
			hubBtn.addEventListener('click', () => this.jumpTo(topHub.id));
			this.healthHost.appendChild(hubBtn);
		}
	}

	private renderBreadcrumbs(): void {
		this.breadcrumbsBar.textContent = '';
		const crumbs = this.overview?.breadcrumbs ?? [];
		if (crumbs.length === 0 && this.folders.length === 0) {
			this.breadcrumbsBar.hidden = true;
			return;
		}
		this.breadcrumbsBar.hidden = false;
		if (this.folders.length === 1) {
			const baseFolder = this.folders[0]!;
			const baseSegments = baseFolder.split('/').filter(Boolean);
			const extraCrumbs = crumbs.length >= baseSegments.length && baseSegments.every((s, i) => crumbs[i] === s)
				? crumbs.slice(baseSegments.length)
				: [];
			const rootBtn = el('button', extraCrumbs.length === 0 ? 'an-crumb active' : 'an-crumb', [baseFolder]);
			rootBtn.addEventListener('click', () => this.drillInto(baseFolder));
			this.breadcrumbsBar.append(rootBtn);
			let acc = baseFolder;
			extraCrumbs.forEach((seg, idx) => {
				acc = `${acc}/${seg}`;
				const target = acc;
				this.breadcrumbsBar.append(icon('chevron-right'));
				const btn = el('button', idx === extraCrumbs.length - 1 ? 'an-crumb active' : 'an-crumb', [seg]);
				btn.addEventListener('click', () => this.drillInto(target));
				this.breadcrumbsBar.append(btn);
			});
			this.breadcrumbsBar.append(el('span', 'an-crumb-scope', [tf('analysis.modules.scopeChip', baseFolder)]));
			return;
		}
		const rootBtn = el('button', 'an-crumb', [t('analysis.modules.workspaceRoot')]);
		rootBtn.addEventListener('click', () => this.drillInto(null));
		this.breadcrumbsBar.append(rootBtn);
		let acc = '';
		crumbs.forEach((seg, idx) => {
			acc = acc ? `${acc}/${seg}` : seg;
			const target = acc;
			this.breadcrumbsBar.append(icon('chevron-right'));
			const btn = el('button', idx === crumbs.length - 1 ? 'an-crumb active' : 'an-crumb', [seg]);
			btn.addEventListener('click', () => this.drillInto(target));
			this.breadcrumbsBar.append(btn);
		});
		if (this.folders.length > 0) {
			this.breadcrumbsBar.append(el('span', 'an-crumb-scope', [tf('analysis.modules.scopeChip', this.folders.join(', '))]));
		}
	}

	private syncView(): void {
		const list = this.view === 'list';
		this.body.hidden = !list;
		this.drawing.host.hidden = list;
		this.drawing.host.parentElement?.parentElement?.classList.toggle('an-tree', list);
		if (!list) this.drawing.onShown();
	}

	private selectElement(hit: { kind: 'node' | 'edge'; id: string }): void {
		this.selected = hit;
		const { nodes, edges } = this.visibleGraph();
		this.applySelectionStates(nodes, edges);
		this.updateGraphbar();
		this.renderInspector();
		if (hit.kind === 'edge') {
			const edge = this.overview?.edges.find((e) => e.id === hit.id);
			if (edge) void this.loadEdgeDetail(edge);
		}
	}

	private clearSelection(): void {
		if (!this.selected) return;
		this.selected = null;
		this.matchedSymbol = null;
		this.edgeDetailToken++;
		this.edgeDetailLoading = false;
		this.drawing.setStates({}, {});
		this.updateGraphbar();
		this.renderInspector();
	}

	private findOwnerNode(filePath: string): ModuleNode | null {
		const nodes = this.overview?.nodes ?? [];
		const normalized = filePath.replaceAll('\\', '/').replace(/^\/+/, '');
		const exact = nodes.find((n) => n.id === normalized);
		if (exact) return exact;
		let best: ModuleNode | null = null;
		for (const node of nodes) {
			if (!node.id) continue;
			const prefix = node.id.endsWith('/') ? node.id : `${node.id}/`;
			if (normalized.startsWith(prefix) && (!best || node.id.length > best.id.length)) {
				best = node;
			}
		}
		if (best) return best;
		return nodes.find((n) => n.id === '') ?? null;
	}

	private async runSymbolSearch(query: string): Promise<void> {
		const token = ++this.symbolSearchToken;
		const rows = await workspaceSymbols(query, 60).catch(() => null);
		if (token !== this.symbolSearchToken) return;
		const activePrefix = this.scope ? `${this.scope.replace(/\/+$/, '')}/` : null;
		const folderPrefixes = this.folders.map((f) => `${f.replace(/\/+$/, '')}/`);
		const filtered = (rows ?? []).filter((sym) => {
			const p = sym.path.replaceAll('\\', '/');
			if (activePrefix && !p.startsWith(activePrefix) && p !== this.scope) return false;
			if (!activePrefix && folderPrefixes.length > 0 && !folderPrefixes.some((fp) => p.startsWith(fp))) return false;
			return true;
		});
		this.symbolResults = filtered;
		this.renderSymbolDropdown();
	}

	private renderSymbolDropdown(): void {
		this.symbolDropdown.textContent = '';
		if (this.symbolResults.length === 0) {
			this.symbolDropdown.append(el('div', 'an-sym-empty', [t('analysis.modules.symbolSearchEmpty')]));
			this.symbolDropdown.hidden = false;
			return;
		}
		for (const sym of this.symbolResults.slice(0, 40)) {
			const fullName = sym.container ? `${sym.container}.${sym.name}` : sym.name;
			const owner = this.findOwnerNode(sym.path);
			const item = el('div', 'an-sym-item', [
				icon(KIND_ICONS[sym.kind] ?? 'symbol-method'),
				el('div', 'an-sym-item-main', [
					el('span', 'an-sym-item-name', [fullName]),
					el('span', 'an-sym-item-path', [`${sym.path}:${sym.line + 1}`])
				]),
				...(owner ? [el('span', 'an-sym-item-mod', [moduleLabel(owner.id)])] : [])
			]);
			item.title = `${fullName} (${sym.kind})\n${sym.path}:${sym.line + 1}${owner ? `\nModule: ${moduleLabel(owner.id)}` : ''}`;
			item.addEventListener('click', () => this.selectSearchedSymbol(sym));
			this.symbolDropdown.append(item);
		}
		this.symbolDropdown.hidden = false;
	}

	private selectSearchedSymbol(sym: WsSymbol): void {
		this.symbolDropdown.hidden = true;
		this.matchedSymbol = sym;
		const owner = this.findOwnerNode(sym.path);
		if (owner) {
			if (this.filter) {
				this.filter = '';
				this.filterInput.value = '';
				this.render();
			}
			this.jumpTo(owner.id);
		} else {
			const fullName = sym.container ? `${sym.container}.${sym.name}` : sym.name;
			if (this.onShowDefinition) {
				this.onShowDefinition({ kind: sym.kind, name: fullName, path: sym.path, line: sym.line, ...(sym.endLine !== undefined && { endLine: sym.endLine }) });
			} else {
				this.onOpen?.(sym.path, sym.line + 1);
			}
		}
	}

	private applySelectionStates(nodes: ModuleNode[], edges: ModuleEdge[]): void {
		if (!this.selected) {
			this.drawing.setStates({}, {});
			return;
		}
		const nodeStates: Record<string, string[]> = {};
		const edgeStates: Record<string, string[]> = {};
		if (this.selected.kind === 'edge') {
			const edge = edges.find((e) => e.id === this.selected!.id);
			if (!edge) {
				this.drawing.setStates({}, {});
				return;
			}
			edgeStates[edge.id] = ['selected'];
			nodeStates[edge.from] = ['related', 'upstream'];
			nodeStates[edge.to] = ['related', 'downstream'];
		} else {
			const nid = this.selected.id;
			if (!nodes.some((n) => n.id === nid)) {
				this.drawing.setStates({}, {});
				return;
			}
			nodeStates[nid] = ['selected'];
			for (const e of edges) {
				if (e.from === nid) {
					edgeStates[e.id] = ['selected', 'downstream'];
					if (e.to !== nid) {
						nodeStates[e.to] = [...(nodeStates[e.to] ?? []), 'related', 'downstream'];
					}
				} else if (e.to === nid) {
					edgeStates[e.id] = ['selected', 'upstream'];
					if (e.from !== nid) {
						nodeStates[e.from] = [...(nodeStates[e.from] ?? []), 'related', 'upstream'];
					}
				}
			}
		}
		for (const n of nodes) if (!nodeStates[n.id]) nodeStates[n.id] = ['dim'];
		for (const e of edges) if (!edgeStates[e.id]) edgeStates[e.id] = ['dim'];
		this.drawing.setStates(nodeStates, edgeStates);
	}

	private async loadEdgeDetail(edge: ModuleEdge): Promise<void> {
		if (this.edgeDetailCache.has(edge.id)) {
			this.edgeDetailLoading = false;
			this.renderInspector();
			return;
		}
		const token = ++this.edgeDetailToken;
		this.edgeDetailLoading = true;
		this.renderInspector();
		try {
			const detail = await analysisModuleEdgeDetail(edge.from, edge.to, this.scope, this.depth, this.folders);
			if (token !== this.edgeDetailToken) return;
			if (this.edgeDetailCache.size >= MAX_EDGE_DETAIL_CACHE) {
				const oldest = this.edgeDetailCache.keys().next().value;
				if (oldest !== undefined) this.edgeDetailCache.delete(oldest);
			}
			this.edgeDetailCache.set(edge.id, detail);
		} catch {
			if (token !== this.edgeDetailToken) return;
		}
		this.edgeDetailLoading = false;
		this.renderInspector();
	}

	private renderInspectorSection(title: string, children: HTMLElement[], defaultOpen = true): HTMLElement {
		const sec = el('div', `an-insp-group${defaultOpen ? '' : ' collapsed'}`);
		const chevron = icon(defaultOpen ? 'chevron-down' : 'chevron-right');
		const head = el('button', 'an-insp-sec', [chevron, el('span', undefined, [title])]);
		const content = el('div', 'an-insp-group-body', children);
		head.addEventListener('click', () => {
			const isCollapsed = sec.classList.toggle('collapsed');
			chevron.className = `codicon codicon-${isCollapsed ? 'chevron-right' : 'chevron-down'}`;
		});
		sec.append(head, content);
		return sec;
	}

	private renderPropRow(label: string, value: string | HTMLElement): HTMLElement {
		return el('div', 'an-prop-row', [
			el('span', 'an-prop-key', [label]),
			typeof value === 'string' ? el('span', 'an-prop-val', [value]) : value
		]);
	}

	private renderInspector(): void {
		this.inspector.textContent = '';
		if (!this.selected || !this.overview) {
			this.inspector.hidden = true;
			this.inspectorSash.hidden = true;
			return;
		}
		this.inspector.hidden = false;
		this.inspectorSash.hidden = false;
		const ov = this.overview;

		if (this.selected.kind === 'node') {
			const node = ov.nodes.find((n) => n.id === this.selected!.id);
			if (!node) {
				this.inspector.hidden = true;
				this.inspectorSash.hidden = true;
				return;
			}
			const kindKey = node.kind === 'file'
				? 'analysis.modules.inspector.kind.file'
				: node.kind === 'external'
					? 'analysis.modules.inspector.kind.external'
					: 'analysis.modules.inspector.kind.module';

			const head = el('div', `an-insp-head kind-${node.kind}${node.inCycle ? ' cycle' : ''}`, [
				el('span', `an-insp-dot kind-${node.kind}${node.inCycle ? ' cycle' : ''}`),
				el('span', 'an-insp-title', [moduleLabel(node.id)]),
				actionButton('copy', t('analysis.modules.copyPath'), () => { void writeText(node.id).then(() => {}, () => {}); }),
				actionButton('close', t('analysis.modules.inspector.close'), () => this.clearSelection())
			]);

			const actions = el('div', 'an-insp-actions');
			if (node.expandable) {
				const drillBtn = el('button', 'button', [icon('folder-opened'), t('analysis.modules.drillIn')]);
				drillBtn.addEventListener('click', () => this.drillInto(node.id));
				actions.append(drillBtn);
			} else if (node.kind === 'file') {
				const openBtn = el('button', 'button', [icon('go-to-file'), t('analysis.modules.openFile')]);
				openBtn.addEventListener('click', () => this.onOpen?.(node.id, 1));
				actions.append(openBtn);
			}
			const isFocused = this.focusedNodeId === node.id;
			const focusBtn = el('button', `button secondary${isFocused ? ' active' : ''}`, [
				icon('filter'),
				isFocused ? t('analysis.modules.clearFocus') : t('analysis.modules.isolate')
			]);
			focusBtn.addEventListener('click', () => this.setFocusNode(node.id));
			actions.append(focusBtn);
			if (this.view === 'graph') {
				const centerBtn = actionButton('target', t('analysis.modules.centerNode'), () => this.drawing.focusElement(node.id));
				actions.append(centerBtn);
			}

			// Netron-style structured Properties table with visual instability gauge.
			const instClamped = Math.max(0, Math.min(1, node.instability));
			const instTier = node.inCycle ? 'cycle' : instClamped >= 0.75 ? 'high' : instClamped >= 0.35 ? 'mid' : 'low';
			const instDesc = instClamped >= 0.75
				? t('analysis.modules.inspector.unstable')
				: instClamped >= 0.35
					? t('analysis.modules.inspector.balanced')
					: t('analysis.modules.inspector.stable');
			const instVal = el('span', 'an-prop-val an-prop-inst', [
				el('span', 'an-inst-bar', [
					el('i', `an-inst-bar-fill ${instTier}`)
				]),
				el('span', undefined, [`${node.instability.toFixed(2)} (${instDesc})`])
			]);
			(instVal.querySelector('.an-inst-bar-fill') as HTMLElement).style.width = `${Math.max(4, Math.round(instClamped * 100))}%`;

			const propRows: HTMLElement[] = [
				this.renderPropRow(t('analysis.modules.inspector.kind'), t(kindKey)),
				this.renderPropRow(t('analysis.modules.inspector.layer'), `L${node.layer}`),
				this.renderPropRow(t('analysis.modules.inspector.files'), String(node.files)),
				this.renderPropRow(t('analysis.modules.inspector.symbols'), String(node.symbols)),
				this.renderPropRow(t('analysis.modules.inspector.coupling'), `↓ ${node.fanIn}  /  ↑ ${node.fanOut}`),
				this.renderPropRow(t('analysis.modules.inspector.instability'), instVal)
			];
			if (node.effectiveLines) {
				propRows.push(this.renderPropRow('Effective Lines (.ggs_sym)', `${node.effectiveLines} L`));
			}
			if (node.complexity) {
				propRows.push(this.renderPropRow('Control Flow (.ggs_sym)', `${node.complexity} br${node.gotoCount ? ` · ${node.gotoCount} goto` : ''}`));
			}
			if (node.tokenEvents) {
				propRows.push(this.renderPropRow('Token Density (.ggs_xr)', node.tokenEvents.toLocaleString()));
			}
			if (node.inCycle) {
				propRows.push(this.renderPropRow(
					t('analysis.modules.inspector.cycleTag'),
					el('span', 'an-chip an-chip-cycle', [t('analysis.modules.inspector.cycleTag')])
				));
			}

			const outEdges = ov.edges.filter((e) => e.from === node.id).sort((a, b) => b.weight - a.weight);
			const inEdges = ov.edges.filter((e) => e.to === node.id).sort((a, b) => b.weight - a.weight);
			const matched = this.matchedSymbol && this.findOwnerNode(this.matchedSymbol.path)?.id === node.id ? this.matchedSymbol : null;
			const bodyChildren: HTMLElement[] = [];
			if (matched) {
				const fullSymName = matched.container ? `${matched.container}.${matched.name}` : matched.name;
				const previewBtn = el('button', 'button', [icon('go-to-file'), t('analysis.modules.previewDef')]);
				previewBtn.addEventListener('click', () => {
					if (this.onShowDefinition) {
						this.onShowDefinition({ kind: matched.kind, name: fullSymName, path: matched.path, line: matched.line, ...(matched.endLine !== undefined && { endLine: matched.endLine }) });
					} else {
						this.onOpen?.(matched.path, matched.line + 1);
					}
				});
				const openSrcBtn = el('button', 'button secondary', [icon('file-code'), t('analysis.modules.openSource')]);
				openSrcBtn.addEventListener('click', () => this.onOpen?.(matched.path, matched.line + 1));
				bodyChildren.push(el('div', 'an-sym-match-banner', [
					el('div', 'an-sym-match-head', [
						icon(KIND_ICONS[matched.kind] ?? 'symbol-method'),
						el('span', 'an-sym-match-tag', [t('analysis.modules.symbolMatched')]),
						el('span', 'an-sym-match-kind', [matched.kind])
					]),
					el('div', 'an-sym-match-name', [fullSymName]),
					el('div', 'an-sym-match-path', [`${matched.path}:${matched.line + 1}`]),
					el('div', 'an-sym-match-actions', [previewBtn, openSrcBtn])
				]));
			}
			bodyChildren.push(
				actions,
				this.renderInspectorSection(t('analysis.modules.inspector.properties'), [
					el('div', 'an-prop-grid', propRows)
				])
			);
			const body = el('div', 'an-insp-body', bodyChildren);

			if (outEdges.length > 0) {
				body.append(this.renderInspectorSection(
					tf('analysis.modules.inspector.dependsOn', outEdges.length),
					outEdges.map((e) => this.renderInspectorEdgeRow(e, e.to, 'out'))
				));
			}
			if (inEdges.length > 0) {
				body.append(this.renderInspectorSection(
					tf('analysis.modules.inspector.usedBy', inEdges.length),
					inEdges.map((e) => this.renderInspectorEdgeRow(e, e.from, 'in'))
				));
			}
			if (node.topFiles.length > 0) {
				const maxSym = Math.max(1, ...node.topFiles.map((f) => f.symbols));
				const fileRows = node.topFiles.map((f) => {
					const bar = el('span', 'an-file-bar', [el('i')]);
					(bar.firstElementChild as HTMLElement).style.width = `${Math.max(8, Math.round((f.symbols / maxSym) * 100))}%`;
					const row = el('div', 'an-row an-insp-row', [
						icon('file-code'),
						el('span', 'label', [f.path]),
						bar,
						el('span', 'tail', [`${f.symbols}`])
					]);
					row.title = `${f.path} (${f.symbols} symbols)`;
					row.addEventListener('click', () => this.onOpen?.(f.path, 1));
					return row;
				});
				body.append(this.renderInspectorSection(
					tf('analysis.modules.inspector.keyFiles', node.topFiles.length),
					fileRows
				));
			}
			this.inspector.append(head, body);
			return;
		}

		// Edge Inspector (Netron tensor/connection style + L2 on-demand evidence).
		const edge = ov.edges.find((e) => e.id === this.selected!.id);
		if (!edge) {
			this.inspector.hidden = true;
			this.inspectorSash.hidden = true;
			return;
		}
		const head = el('div', `an-insp-head${edge.isCycle ? ' cycle' : ''}`, [
			icon(edge.isCycle ? 'sync' : 'arrow-right'),
			el('span', 'an-insp-title', [`${moduleLabel(edge.from)} → ${moduleLabel(edge.to)}`]),
			actionButton('copy', t('analysis.modules.copyPair'), () => { void writeText(`${edge.from} → ${edge.to}`).then(() => {}, () => {}); }),
			actionButton('close', t('analysis.modules.inspector.close'), () => this.clearSelection())
		]);

		const fromJump = el('button', 'an-endpoint-pill', [icon('symbol-module'), el('span', undefined, [moduleLabel(edge.from)])]);
		fromJump.addEventListener('click', () => this.jumpTo(edge.from));
		const toJump = el('button', 'an-endpoint-pill', [icon('symbol-module'), el('span', undefined, [moduleLabel(edge.to)])]);
		toJump.addEventListener('click', () => this.jumpTo(edge.to));
		const endpointsBar = el('div', 'an-endpoints-bar', [
			fromJump,
			el('span', 'an-arrow', ['→']),
			toJump
		]);

		const edgeProps: HTMLElement[] = [
			this.renderPropRow(t('analysis.modules.inspector.callRefs'), String(edge.callRefs ?? edge.symbolRefs)),
			this.renderPropRow(t('analysis.modules.inspector.typeRefs'), String(edge.typeRefs ?? 0)),
			this.renderPropRow(t('analysis.modules.inspector.baseRefs'), String(edge.baseRefs)),
			this.renderPropRow(t('analysis.modules.inspector.importRefs'), String(edge.importRefs ?? 0)),
			this.renderPropRow(t('analysis.modules.filePairs').replace('{0}', '').trim() || 'File Pairs', String(edge.filePairs))
		];
		if (edge.isCycle) {
			edgeProps.push(this.renderPropRow(
				t('analysis.modules.inspector.cycleTag'),
				el('span', 'an-chip an-chip-cycle', [t('analysis.modules.inspector.cycleTag')])
			));
		}

		const body = el('div', 'an-insp-body', [
			endpointsBar,
			this.renderInspectorSection(t('analysis.modules.inspector.properties'), [
				el('div', 'an-prop-grid', edgeProps)
			])
		]);

		if (edge.topSymbols.length > 0) {
			body.append(this.renderInspectorSection(
				t('analysis.modules.inspector.topSymbols'),
				[el('div', 'an-insp-chips', edge.topSymbols.map((s) => el('span', 'an-chip', [s])))]
			));
		}

		const detail = this.edgeDetailCache.get(edge.id);
		if (this.edgeDetailLoading && !detail) {
			body.append(el('div', 'an-insp-note', [t('analysis.modules.inspector.loadingDetail')]));
		} else if (detail) {
			if (detail.imports.length > 0) {
				const impRows = detail.imports.slice(0, 50).map((imp) => {
					const row = el('div', 'an-row an-insp-row', [
						icon('references'),
						el('div', 'an-insp-stack', [
							el('span', 'label', [`${imp.fromFile} → ${imp.toFile}`]),
							el('span', 'description', [imp.specifier])
						])
					]);
					row.title = `${imp.fromFile} → ${imp.toFile} (${imp.specifier})`;
					row.addEventListener('click', () => this.onOpen?.(imp.fromFile, 1));
					return row;
				});
				body.append(this.renderInspectorSection(
					tf('analysis.modules.inspector.imports', detail.imports.length),
					impRows
				));
			}
			const totalSites = detail.filePairs.reduce((sum, p) => sum + p.sites.length, 0);
			if (totalSites > 0) {
				const siteRows: HTMLElement[] = [];
				for (const pair of detail.filePairs.slice(0, 30)) {
					for (const site of pair.sites.slice(0, 15)) {
						const label = site.receiver ? `${site.receiver}.${site.symbol}` : site.symbol;
						const row = el('div', 'an-row an-insp-row', [
							icon('symbol-method'),
							el('div', 'an-insp-stack', [
								el('span', 'label', [label]),
								el('span', 'description', [`${pair.fromFile}:${site.line + 1}`])
							])
						]);
						row.title = `${label} — ${pair.fromFile}:${site.line + 1} → ${pair.toFile}`;
						row.addEventListener('click', () => {
							if (this.onShowDefinition) {
								this.onShowDefinition({
									kind: site.receiver ? 'method' : 'function',
									name: label,
									path: pair.fromFile,
									line: site.line
								});
							} else {
								this.onOpen?.(pair.fromFile, site.line + 1);
							}
						});
						siteRows.push(row);
					}
				}
				body.append(this.renderInspectorSection(
					tf('analysis.modules.inspector.callSites', totalSites),
					siteRows
				));
			}
			if (detail.imports.length === 0 && totalSites === 0) {
				body.append(el('div', 'an-insp-note', [t('analysis.modules.inspector.noDetail')]));
			}
		}
		this.inspector.append(head, body);
	}

	private renderInspectorEdgeRow(edge: ModuleEdge, targetId: string, dir: 'in' | 'out'): HTMLElement {
		const jumpBtn = actionButton('target', t('analysis.modules.centerNode'), () => this.jumpTo(targetId));
		jumpBtn.addEventListener('click', (ev) => ev.stopPropagation());
		const row = el('div', `an-row an-insp-row an-dir-${dir}${edge.isCycle ? ' an-cycle-row' : ''}`, [
			icon(edge.isCycle ? 'sync' : dir === 'out' ? 'arrow-right' : 'arrow-left'),
			el('span', 'label', [moduleLabel(targetId)]),
			el('span', 'an-weight-pill', [`${edge.weight}`]),
			jumpBtn
		]);
		row.addEventListener('click', () => this.selectElement({ kind: 'edge', id: edge.id }));
		return row;
	}

	private renderList(_nodes: ModuleNode[], edges: ModuleEdge[], status: (text: string, cls?: string) => void): void {
		this.body.textContent = '';
		if (edges.length === 0) {
			status(t('analysis.page.empty'));
			return;
		}
		this.body.appendChild(el('div', 'an-section', [tf('analysis.modules.dependencies', edges.length)]));
		for (const edge of edges.slice(0, 1000)) {
			const locateBtn = actionButton('target', t('analysis.modules.locateInGraph'), () => {
				this.setView('graph');
				this.selectElement({ kind: 'edge', id: edge.id });
				this.drawing.focusElement(edge.id);
			});
			locateBtn.addEventListener('click', (ev) => ev.stopPropagation());
			const row = el('div', `an-row an-branch${edge.isCycle ? ' an-cycle-row' : ''}`, [
				icon(edge.isCycle ? 'sync' : 'arrow-right'),
				el('div', 'an-branch-stack', [
					el('span', 'label', [moduleLabel(edge.from), el('span', 'an-arrow', [' → ']), moduleLabel(edge.to)]),
					...(edge.topSymbols.length > 0 ? [el('span', 'description', [edge.topSymbols.join(', ')])] : [])
				]),
				el('span', 'tail', [`${tf('analysis.modules.calls', edge.weight)} · ${tf('analysis.modules.filePairs', edge.filePairs)}`]),
				locateBtn
			]);
			row.addEventListener('click', () => this.selectElement({ kind: 'edge', id: edge.id }));
			this.body.appendChild(row);
		}
	}

	private jumpTo(nodeId: string): void {
		if (this.view !== 'graph') this.setView('graph');
		this.selectElement({ kind: 'node', id: nodeId });
		this.drawing.focusElement(nodeId);
	}

	private copyMermaid(): void {
		const mermaid = this.overview?.mermaid;
		if (!mermaid) return;
		void writeText(mermaid).then(() => {}, () => {});
	}

	private updateGraphbar(): void {
		this.graphbar.textContent = '';
		const legend = el('div', 'an-legend', [
			el('span', 'an-legend-item', [el('i', 'an-legend-dot kind-module'), t('analysis.modules.legend.module')]),
			el('span', 'an-legend-item', [el('i', 'an-legend-dot kind-file'), t('analysis.modules.legend.file')]),
			el('span', 'an-legend-item', [el('i', 'an-legend-dot kind-external'), t('analysis.modules.legend.external')]),
			el('span', 'an-legend-item', [el('i', 'an-legend-dot cycle'), t('analysis.modules.legend.cycle')]),
			el('span', 'an-legend-item an-legend-flow', [t('analysis.modules.legend.flow')])
		]);
		this.graphbar.appendChild(legend);

		if (this.folders.length > 0) {
			const chip = el('span', 'chip scope', [icon('folder'), el('span', undefined, [tf('analysis.modules.scopeChip', this.folders.join(', '))])]);
			chip.title = this.folders.join('\n');
			this.graphbar.appendChild(chip);
		}
		if (this.focusedNodeId) {
			this.graphbar.appendChild(this.graphbarChip(
				tf('analysis.modules.focusChip', moduleLabel(this.focusedNodeId)),
				'filter',
				t('analysis.modules.clearFocus'),
				() => this.setFocusNode(null)
			));
		}
		if (this.selected && this.overview) {
			if (this.selected.kind === 'node') {
				const node = this.overview.nodes.find((n) => n.id === this.selected!.id);
				if (node) {
					this.graphbar.appendChild(this.graphbarChip(
						tf('analysis.modules.selected', moduleLabel(node.id), node.fanOut, node.fanIn),
						'circle-filled',
						t('analysis.modules.clearSelection'),
						() => this.clearSelection()
					));
				}
			} else {
				const edge = this.overview.edges.find((e) => e.id === this.selected!.id);
				if (edge) {
					this.graphbar.appendChild(this.graphbarChip(
						tf('analysis.modules.selectedEdge', moduleLabel(edge.from), moduleLabel(edge.to), edge.weight),
						'arrow-right',
						t('analysis.modules.clearSelection'),
						() => this.clearSelection()
					));
				}
			}
		}
	}

	private graphbarChip(text: string, iconName: string, clearTitle: string, onClear: () => void): HTMLElement {
		const chip = el('span', 'chip', [icon(iconName), el('span', undefined, [text]), actionButton('close', clearTitle, onClear)]);
		chip.title = text;
		return chip;
	}

	private nodeMenu(x: number, y: number, id: string): void {
		const ov = this.overview;
		const node = ov?.nodes.find((n) => n.id === id);
		if (!ov || !node) return;
		const out = ov.edges.filter((e) => e.from === id);
		const inn = ov.edges.filter((e) => e.to === id);
		const neighbourItems = (list: ModuleEdge[], pick: (e: ModuleEdge) => string): MenuEntry[] =>
			list.slice(0, 30).map((e) => ({
				label: `${moduleLabel(pick(e))} (${tf('analysis.modules.calls', e.weight)})`,
				run: () => this.jumpTo(pick(e))
			}));
		const entries: MenuEntry[] = [
			...(node.expandable ? [{ label: t('analysis.modules.drillIn'), run: () => this.drillInto(node.id) }] : []),
			...(node.kind === 'file' ? [{ label: t('analysis.modules.openFile'), run: () => this.onOpen?.(node.id, 1) }] : []),
			{
				label: this.focusedNodeId === node.id ? t('analysis.modules.clearFocus') : t('analysis.modules.focus'),
				run: () => this.setFocusNode(node.id)
			},
			'separator',
			out.length > 0
				? { label: tf('analysis.modules.callsOut', out.length), submenu: neighbourItems(out, (e) => e.to) }
				: { label: tf('analysis.modules.callsOut', 0), disabled: true },
			inn.length > 0
				? { label: tf('analysis.modules.callsIn', inn.length), submenu: neighbourItems(inn, (e) => e.from) }
				: { label: tf('analysis.modules.callsIn', 0), disabled: true },
			'separator',
			{ label: t('analysis.modules.copyPath'), run: () => { void writeText(node.id).then(() => {}, () => {}); } }
		];
		showContextMenu(x, y, entries);
	}

	private edgeMenu(x: number, y: number, edgeId: string): void {
		const edge = this.overview?.edges.find((e) => e.id === edgeId);
		if (!edge) return;
		const entries: MenuEntry[] = [
			{ label: `${moduleLabel(edge.from)} → ${moduleLabel(edge.to)}`, disabled: true },
			'separator',
			{ label: t('analysis.modules.copyPair'), run: () => { void writeText(`${edge.from} → ${edge.to}`).then(() => {}, () => {}); } }
		];
		showContextMenu(x, y, entries);
	}
}

/* ---------- Import Graph ---------- */

class ImportsPage implements AnalysisPageView {
	private graph: ImportGraphData | null = null;
	private loading = true;
	private error: string | null = null;
	/** The index status push: while the page's load waits on a cold build, the
	 *  loading line names the build's live position. */
	private buildStatus: AnalysisStatus | null = null;
	private filter = '';
	private cyclesOnly = false;
	private hubFilter = '';
	private edgeRenderLimit = REPORT_RENDER_PAGE;
	private readonly title: HTMLElement;
	private readonly ribbonEl: HTMLElement;
	private readonly hubHost: HTMLElement;
	private readonly kpiHost: HTMLElement;
	private readonly body: HTMLElement;
	private readonly filterInput: HTMLInputElement;

	onOpen: ((path: string, line: number) => void) | null = null;
	onShowDefinition: ((subject: DefinitionSubject) => void) | null = null;

	constructor(container: HTMLElement) {
		container.classList.add('an-page');
		this.title = el('span', 'an-title');
		this.filterInput = el('input', 'an-filter') as HTMLInputElement;
		this.filterInput.type = 'search';
		this.filterInput.placeholder = t('analysis.page.filter');
		this.filterInput.setAttribute('aria-label', t('analysis.page.filter'));
		let filterTimer: ReturnType<typeof setTimeout> | null = null;
		this.filterInput.addEventListener('input', () => {
			if (filterTimer !== null) clearTimeout(filterTimer);
			filterTimer = setTimeout(() => {
				filterTimer = null;
				this.filter = this.filterInput.value.trim().toLowerCase();
				this.edgeRenderLimit = REPORT_RENDER_PAGE;
				this.render();
			}, 100);
		});
		this.hubHost = el('div', 'an-metrics-presets');
		this.kpiHost = el('div', 'an-metrics-kpis');
		this.ribbonEl = el('div', 'an-metrics-ribbon', [this.hubHost, this.kpiHost]);
		this.ribbonEl.hidden = true;
		this.body = el('div', 'an-list');
		container.append(
			el('div', 'an-header', [
				icon('type-hierarchy-sub'),
				this.title,
				this.filterInput,
				el('div', 'actions', [
					actionButton('refresh', t('analysis.page.rerun'), () => void this.load())
				])
			]),
			this.ribbonEl,
			this.body
		);
		this.render();
		void this.load();
	}

	private loadToken = 0;

	private async load(): Promise<void> {
		const token = ++this.loadToken;
		this.loading = true;
		this.error = null;
		this.cyclesOnly = false;
		this.hubFilter = '';
		this.edgeRenderLimit = REPORT_RENDER_PAGE;
		this.render();
		try {
			const graph = await analysisImportGraph();
			if (token !== this.loadToken) return;
			this.graph = graph;
		} catch (error) {
			if (token !== this.loadToken) return;
			this.graph = null;
			this.error = String(error);
		}
		this.loading = false;
		this.render();
	}

	/** The index status pushes (the editor area routes them): the loading state names
	 *  the build's live position; after the load they change nothing. */
	noteBuildStatus(status: AnalysisStatus | null): void {
		this.buildStatus = status;
		if (this.loading) this.render();
	}

	private showDefinition(path: string, line = 0): void {
		if (this.onShowDefinition) {
			this.onShowDefinition({ kind: 'file', name: basename(path), path, line });
		} else {
			this.onOpen?.(path, line + 1);
		}
	}

	render(): void {
		this.body.textContent = '';
		this.title.textContent = this.loading
			? `${t('analysis.page.loading')}…`
			: this.error
				? t('analysis.page.error')
				: (this.graph
					? tf('analysis.imports.summary', this.graph.edges.length, this.graph.cycles.length)
					: '');
		if (this.loading) {
			this.ribbonEl.hidden = true;
			this.body.appendChild(el('div', 'an-empty', [this.buildStatus?.state === 'building'
				? tf('analysis.page.building', this.buildStatus.done, this.buildStatus.total)
				: `${t('analysis.page.loading')}…`]));
			return;
		}
		if (this.error) {
			this.ribbonEl.hidden = true;
			this.body.appendChild(el('div', 'an-empty', [this.error]));
			return;
		}
		const graph = this.graph;
		if (!graph) {
			this.ribbonEl.hidden = true;
			return;
		}

		// Compute unique files & fan-in hubs for KPI + quick hub filter ribbon.
		const files = new Set<string>();
		const fanIn = new Map<string, number>();
		for (const [from, to] of graph.edges) {
			files.add(from);
			files.add(to);
			fanIn.set(to, (fanIn.get(to) ?? 0) + 1);
		}
		const topHubs = [...fanIn.entries()].sort((a, b) => b[1] - a[1]).slice(0, 4);
		this.ribbonEl.hidden = graph.edges.length === 0 && graph.cycles.length === 0;
		this.hubHost.textContent = '';
		if (graph.cycles.length > 0) {
			const cycBtn = el('button', `an-preset-pill an-pill-danger${this.cyclesOnly ? ' active' : ''}`, [tf('analysis.imports.cyclesOnly', graph.cycles.length)]) as HTMLButtonElement;
			cycBtn.type = 'button';
			cycBtn.addEventListener('click', () => { this.cyclesOnly = !this.cyclesOnly; this.render(); });
			this.hubHost.appendChild(cycBtn);
		}
		if (topHubs.length > 0) {
			this.hubHost.appendChild(el('span', 'an-edge-filters-label', [t('analysis.imports.topHubs')]));
			for (const [file, count] of topHubs) {
				const hubBtn = el('button', `an-preset-pill${this.hubFilter === file ? ' active' : ''}`, [`${basename(file)} (${count})`]) as HTMLButtonElement;
				hubBtn.type = 'button';
				hubBtn.title = `${file} — ${tf('analysis.imports.hubTitle', count)}`;
				hubBtn.addEventListener('click', () => {
					this.hubFilter = this.hubFilter === file ? '' : file;
					this.render();
				});
				this.hubHost.appendChild(hubBtn);
			}
		}
		this.kpiHost.textContent = '';
		this.kpiHost.append(
			el('span', 'an-kpi-chip', [tf('analysis.imports.kpi.files', files.size)]),
			el('span', `an-kpi-chip${graph.cycles.length > 0 ? ' danger' : ' ok'}`, [tf('analysis.imports.cycles', graph.cycles.length)])
		);

		const matches = (path: string) =>
			(!this.filter || path.toLowerCase().includes(this.filter))
			&& (!this.hubFilter || path === this.hubFilter);

		this.body.appendChild(el('div', 'an-section', [tf('analysis.imports.cycles', graph.cycles.length)]));
		const cycles = graph.cycles.filter((cycle) => cycle.some(matches));
		if (cycles.length === 0) {
			this.body.appendChild(el('div', 'an-empty', [t('analysis.imports.noCycles')]));
		} else {
			for (const cycle of cycles.slice(0, 200)) {
				const row = el('div', 'an-row an-cycle an-report-row');
				row.title = cycle.join(' → ');
				const chain = el('div', 'an-cycle-chain');
				cycle.forEach((file, index) => {
					const step = el('span', index === 0 ? 'label' : 'an-cycle-step', [file]);
					step.addEventListener('click', (event) => {
						event.stopPropagation();
						this.showDefinition(file);
					});
					chain.appendChild(step);
					if (index < cycle.length - 1) chain.appendChild(el('span', 'an-arrow', ['→']));
				});
				row.append(icon('sync'), chain);
				row.addEventListener('click', () => this.showDefinition(cycle[0]));
				this.body.appendChild(row);
			}
		}

		if (this.cyclesOnly) return;

		this.body.appendChild(el('div', 'an-section', [tf('analysis.imports.edges', graph.edges.length)]));
		const edges = graph.edges.filter(([from, to]) => matches(from) || matches(to));
		const cap = Math.min(edges.length, this.edgeRenderLimit);
		const frag = document.createDocumentFragment();
		for (let i = 0; i < cap; i++) {
			const [from, to] = edges[i]!;
			const row = el('div', 'an-row an-report-row');
			row.title = `${from} → ${to}`;
			row.append(
				icon('arrow-right'),
				el('div', 'an-report-main', [
					el('span', 'label', [from]),
					el('span', 'description', [`→ ${to}`])
				])
			);
			row.addEventListener('click', () => this.showDefinition(from));
			frag.appendChild(row);
		}
		this.body.appendChild(frag);
		if (edges.length > cap) {
			const more = el('button', 'an-more an-more-btn', [tf('analysis.page.more', edges.length - cap)]) as HTMLButtonElement;
			more.type = 'button';
			more.addEventListener('click', () => {
				this.edgeRenderLimit += REPORT_RENDER_PAGE;
				this.render();
			});
			this.body.appendChild(more);
		}
	}
}
