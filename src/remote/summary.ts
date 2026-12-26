// The content summary a frontend reports to its instance (docs/ggs-remote-plan.md §8.1,
// R21): open files with their dirty / active state and the pending SCM changes, which the
// Remote Access window picker shows per window. Polled cheaply and sent only on change; an
// instance without the command (or no daemon at all) costs one failed call, then silence.
import { remoteHostSetSummary } from '../platform/ipc/remote';
import { frontendId, remoteEnv } from './session';

export interface SummarySource {
	tabs(): { path: string; dirty: boolean; active: boolean }[];
	scmChanges(): number;
}

const EVERY_MS = 1500;

export function startSummaryReporter(source: SummarySource): () => void {
	// Only the PC window owns the instance summary; remote browsers must not poll it every 1.5s.
	if (remoteEnv()) return () => undefined;
	let last = '';
	let failed = false;
	const tick = () => {
		if (failed) return;
		const tabs = source.tabs();
		const summary = { tabs, terminals: 0, dirty: tabs.filter((t) => t.dirty).length, scmChanges: source.scmChanges() };
		const key = JSON.stringify(summary);
		if (key === last) return;
		last = key;
		remoteHostSetSummary(frontendId(), summary).catch(() => {
			failed = true;
		});
	};
	const timer = setInterval(tick, EVERY_MS);
	tick();
	return () => clearInterval(timer);
}
