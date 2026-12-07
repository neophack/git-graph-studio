// The terminal session sync (module 11 + docs/ggs-remote-plan.md §8.6 #5 — the remote
// terminal page's missing half): the terminals that run in the instance are one backend
// list, and the terminal page MIRRORS it. A remote session arriving at the terminal page
// adopts the PC's shells (the 64 KB tail replayed, output followed live, input shared)
// instead of spawning a private shell beside them; a terminal opened anywhere appears on
// every open terminal page; one that died retires everywhere; the shared geometry
// (`pty-resized`) deforms every frontend along; and a page reload never kills a shell the
// page had merely adopted. The §6.6 follow's drop/return rides adopted sessions too.
import { beforeEach, describe, expect, it } from 'vitest';

import { TerminalView } from '../src/features/terminal';
import { pickSessionId, planSessionSync } from '../src/features/terminal/sessionSync';
import { backend } from './tauriMock';
import { flush, until } from './helpers';

/** The scripted PTY backend: the session table pty_list answers, the tails pty_tail
 *  replays, and the broadcasts the real backend rides every mutation. */
interface Scripted {
	sessions: { id: number; name: string }[];
	tails: Map<number, string>;
}

let pty: Scripted;

/** The fake xterm instances the setup mock records, newest last. */
function terms(): { written: string[]; cols: number; rows: number; type(data: string): void; pressKey(): void }[] {
	return (globalThis as unknown as { __xterms: never[] }).__xterms as never[];
}

function writtenOf(index: number): string {
	return (terms()[index]?.written ?? []).join('');
}

/** The terminal list's row labels, as renderList paints them. */
function rowLabels(view: TerminalView): string[] {
	return Array.from(view.element.querySelectorAll('.terminal-tabs .row .label')).map((label) => label.textContent ?? '');
}

beforeEach(() => {
	pty = { sessions: [], tails: new Map() };
	backend.on('pty_list', () => pty.sessions.map((session) => ({ ...session })));
	backend.on('pty_tail', ({ id }) => pty.tails.get(id as number) ?? '');
	backend.on('pty_write', () => null);
	backend.on('pty_resize', ({ id, cols, rows }) => {
		backend.emit(`studio://pty-resized-${id}`, { cols, rows });
		return null;
	});
	backend.on('pty_create', ({ id }) => {
		pty.sessions.push({ id: id as number, name: 'git-bash' });
		backend.emit('studio://pty-sessions-changed', undefined);
		return 'git-bash';
	});
	backend.on('pty_kill', ({ id }) => {
		pty.sessions = pty.sessions.filter((session) => session.id !== id);
		backend.emit(`studio://pty-exit-${id}`, undefined);
		backend.emit('studio://pty-sessions-changed', undefined);
		return null;
	});
});

describe('the session-sync planner', () => {
	it('adopts backend sessions this frontend does not hold, and only those', () => {
		const plan = planSessionSync(
			[{ id: 1, attached: true }, { id: 2, attached: false }],
			[{ id: 1, name: 'a' }, { id: 2, name: 'b' }, { id: 3, name: 'c' }]
		);
		expect(plan.adopt).toEqual([{ id: 3, name: 'c' }]);
		expect(plan.retire).toEqual([]);
	});

	it('retires an adopted session the backend no longer lists', () => {
		const held = [{ id: 7, attached: true }, { id: 8, attached: true }];
		const plan = planSessionSync(held, [{ id: 8, name: 'b' }]);
		expect(plan.adopt).toEqual([]);
		expect(plan.retire).toEqual([held[0]]);
	});

	it('never retires a session this frontend created — its spawn may still be in flight', () => {
		const held = [{ id: 9, attached: false }];
		const plan = planSessionSync(held, []);
		expect(plan.retire).toEqual([]);
		// A created session IS the backend's once the spawn lands; the exit event owns its end.
		expect(planSessionSync(held, [{ id: 9, name: 'x' }]).adopt).toEqual([]);
	});

	it('the id pick skips every id the live list holds — a collision retires nothing', () => {
		// Each page draws its own random id base; when it lands on a number another
		// page's shell runs under, the pick steps past it instead of replacing (killing)
		// that shell. E-2's other half is the backend's refusal of a live replacement.
		expect(pickSessionId(100, [])).toBe(100);
		expect(pickSessionId(100, [100, 101, 103])).toBe(102);
		expect(pickSessionId(100, [99, 100, 101, 102])).toBe(103);
		expect(pickSessionId(Number.NaN, [])).toBe(0); // a degenerate base stays a valid id
	});
});

describe('the terminal page mirrors the instance\'s terminals (§8.6 #5)', () => {
	it('adopts the PC\'s shells — tail replayed, output live, never a spawn of its own', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }, { id: 9, name: 'powershell' }];
		pty.tails.set(7, 'MINGW64 $ ');
		pty.tails.set(9, 'PS> ');
		const view = new TerminalView();
		await view.shown();
		expect(backend.callsTo('pty_create')).toEqual([]); // the bug this fixes: no private shell
		expect(view.sessionCount()).toBe(2);
		expect(rowLabels(view)).toEqual(['git-bash', 'powershell']);
		expect(writtenOf(0)).toContain('MINGW64 $ ');
		expect(writtenOf(1)).toContain('PS> ');
		// Live output reaches the adopted terms.
		backend.emit('studio://pty-output-7', 'cargo build\r\n');
		await flush();
		expect(writtenOf(0)).toContain('cargo build\r\n');
		// Typing writes the shared shell.
		terms()[0]!.type('ls\r');
		expect(backend.callsTo('pty_write')).toContainEqual({ id: 7, data: 'ls\r' });
	});

	it('an empty instance keeps the old behaviour — the first shown terminal is created', async () => {
		const view = new TerminalView();
		await view.shown();
		expect(backend.callsTo('pty_create')).toHaveLength(1);
		expect(view.sessionCount()).toBe(1);
		// The spawn's own sessions-changed announcement must not adopt the fresh session a
		// second time.
		await flush();
		expect(view.sessionCount()).toBe(1);
	});

	it('two concurrent creates draw two different ids — never one id twice', async () => {
		// The "Terminal N is already owned by a running session" refusal: two creates
		// started together used to read the same fresh id base before the live list
		// settled and requested the SAME id twice; the backend accepted the first and
		// refused the second. The create queue makes the draw and the spawn one step.
		const view = new TerminalView();
		await Promise.all([view.create(), view.create()]);
		const ids = backend.callsTo('pty_create').map((call) => call.id);
		expect(ids).toHaveLength(2);
		expect(new Set(ids).size).toBe(2);
		expect(view.sessionCount()).toBe(2);
	});

	it('two concurrent shown() calls open one terminal, not two colliding spawns', async () => {
		// A boot auto-open racing a user click, both waiting out xterm's lazy chunk:
		// each shown() queues a first-open spawn behind the other's, and the queue's
		// re-check lets only the first through.
		const view = new TerminalView();
		await Promise.all([view.shown(), view.shown()]);
		expect(backend.callsTo('pty_create')).toHaveLength(1);
		expect(view.sessionCount()).toBe(1);
	});

	it('a failed spawn does not poison the create queue — the next create still opens a shell', async () => {
		let refused = true;
		backend.on('pty_create', () => {
			if (refused) {
				refused = false;
				throw new Error('Terminal 1 is already owned by a running session');
			}
			return 'git-bash';
		});
		const view = new TerminalView();
		await view.create();
		expect(view.sessionCount()).toBe(1); // the refused shell stays as its exited row
		await view.create();
		expect(backend.callsTo('pty_create')).toHaveLength(2);
		expect(view.sessionCount()).toBe(2);
	});

	it('the shell is writable while the spawn is still in flight — the CPR answer survives a slow first spawn', async () => {
		// The first-open hang (2026-12-05): ConPTY's very first output is a cursor-position
		// query (`ESC[6n` — conhost's own, every shell's) and conhost passes NO shell output
		// through until the terminal answers it (`ESC[r;cR`, riding onData → pty_write).
		// With the input wiring hung on `await pty_create`, a slow first spawn dropped the
		// answer and the shell sat blocked forever behind a terminal that never printed a
		// prompt. The wiring is up before the spawn is issued — typing (the query's answer
		// included) reaches the session even while pty_create is still pending.
		let release: (() => void) | null = null;
		const gate = new Promise<void>((resolve) => {
			release = resolve;
		});
		backend.on('pty_create', async ({ id }) => {
			await gate;
			pty.sessions.push({ id: id as number, name: 'git-bash' });
			backend.emit('studio://pty-sessions-changed', undefined);
			return 'git-bash';
		});
		const view = new TerminalView();
		const shown = view.shown();
		await flush(); // the wiring is up; the spawn is still gated
		terms()[0]!.type('\x1b[1;1R');
		expect(backend.callsTo('pty_write')).toContainEqual({ id: expect.any(Number), data: '\x1b[1;1R' });
		release?.();
		await shown;
		expect(view.sessionCount()).toBe(1);
	});

	it('a fresh terminal stays silent until the shell itself speaks — no placeholder line', () => {
		const view = new TerminalView();
		void view.shown();
		return flush().then(() => {
			expect(writtenOf(0)).toBe('');
		});
	});

	it('a refused spawn is told in the view — the error in red, an exited row', async () => {
		// The spawn refusal keeps its exited row and its red text — a first open that
		// cannot come up still says why, never a silent blank.
		backend.on('pty_create', () => {
			throw new Error('Could not start the shell: refused');
		});
		const view = new TerminalView();
		await view.shown();
		expect(writtenOf(0)).toContain('Could not start the shell: refused');
		expect(rowLabels(view)).toEqual(['shell (exited)']);
	});

	it('a shell opened for a folder spawns IN it — the cwd rides pty_create, not a cd line', async () => {
		// The Explorer's "Open in Integrated Terminal": the shell's own working directory
		// is the folder, the way VS Code's terminal opens — no `cd` typed into a shell
		// that started at the workspace root.
		const view = new TerminalView();
		await view.create('C:\\repo\\sub');
		expect(backend.callsTo('pty_create')).toEqual([expect.objectContaining({ cwd: 'C:\\repo\\sub' })]);
	});

	it('a terminal opened at the PC appears on an open terminal page', async () => {
		pty.sessions = [{ id: 5, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown();
		pty.sessions.push({ id: 11, name: 'powershell' });
		pty.tails.set(11, 'PS> ');
		backend.emit('studio://pty-sessions-changed', undefined);
		await until(() => view.sessionCount() === 2);
		expect(rowLabels(view)).toEqual(['git-bash', 'powershell']);
		expect(writtenOf(1)).toContain('PS> ');
		// The arrival did not steal the active terminal.
		expect(backend.callsTo('pty_create')).toEqual([]);
	});

	it('a terminal killed at the PC retires here — exit message and list both settle', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown();
		pty.sessions = [];
		backend.emit('studio://pty-exit-7', undefined);
		backend.emit('studio://pty-sessions-changed', undefined);
		await until(() => view.sessionCount() === 0);
	});

	it('the shared geometry deforms the local terminal, and the echo does not loop', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown();
		backend.emit('studio://pty-resized-7', { cols: 120, rows: 40 });
		expect(terms()[0]!.cols).toBe(120);
		expect(terms()[0]!.rows).toBe(40);
		// The adoption's echo rides the debounce and lands as a same-size resize — one
		// pty_resize, no ping-pong (the backend's change gate answers this shape too).
		await until(() => backend.callsTo('pty_resize').length > 0);
		expect(backend.callsTo('pty_resize')).toContainEqual({ id: 7, cols: 120, rows: 40 });
		const resizes = backend.callsTo('pty_resize').length;
		await flush();
		expect(backend.callsTo('pty_resize').length).toBe(resizes);
	});

	it('a page reload kills only the shells this frontend created — an adopted one lives', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown(); // adopted 7
		// window-level unload handlers outlive the views of earlier tests in this file — the
		// assertion that matters is WHICH shells die: never the adopted one.
		window.dispatchEvent(new Event('beforeunload'));
		expect(backend.callsTo('pty_kill').map((args) => args.id)).not.toContain(7);

		pty.sessions = []; // an instance with nothing running: the view creates its own
		const own = new TerminalView();
		await own.shown();
		const created = backend.callsTo('pty_create').at(-1)!.id as number;
		window.dispatchEvent(new Event('beforeunload'));
		expect(backend.callsTo('pty_kill').map((args) => args.id)).toContain(created);
	});

	it('killing an adopted terminal is the deliberate act that kills the shared shell', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown();
		await view.killActive();
		expect(backend.callsTo('pty_kill')).toContainEqual({ id: 7 });
		expect(view.sessionCount()).toBe(0);
	});
});

describe('the page follow over adopted sessions (§6.6)', () => {
	it('leaving drops the output subscription after the grace, returning catches up from the tail', async () => {
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		pty.tails.set(7, 'the replayed tail');
		const view = new TerminalView();
		await view.shown();
		expect(view.outputSubscribed(7)).toBe(true);
		view.setOutputFollow(false, 0);
		await flush();
		expect(view.outputSubscribed(7)).toBe(false);
		// Away: output crosses unheard.
		backend.emit('studio://pty-output-7', 'while away');
		await flush();
		expect(writtenOf(0)).not.toContain('while away');
		view.setOutputFollow(true);
		await until(() => view.outputSubscribed(7));
		expect(writtenOf(0)).toContain('the replayed tail');
	});

	it('a session adopted inside the grace window is taken on the return — never frozen', async () => {
		// The grace-window hole: the timer never fired, `dropped` stayed false, and the
		// return used to re-subscribe only "if dropped" — a terminal that appeared (and was
		// born unsubscribed) mid-grace kept a null output listener forever.
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		pty.tails.set(7, 'pc prompt');
		const view = new TerminalView();
		await view.shown();
		view.setOutputFollow(false, 30_000); // the grace starts; nothing is dropped yet
		pty.sessions.push({ id: 9, name: 'powershell' });
		pty.tails.set(9, 'the adopted tail');
		backend.emit('studio://pty-sessions-changed', undefined);
		await until(() => view.sessionCount() === 2);
		expect(view.outputSubscribed(9)).toBe(false); // born away, born unsubscribed
		view.setOutputFollow(true); // inside the grace — the timer never fired
		await until(() => view.outputSubscribed(9));
		expect(view.outputSubscribed(7)).toBe(true); // the held session kept its stream
		expect(writtenOf(1)).toContain('the adopted tail'); // it missed everything since birth
		backend.emit('studio://pty-output-9', 'live after the return');
		await flush();
		expect(writtenOf(1)).toContain('live after the return');
	});

	it('a return subscribes before the tail fetch — nothing crosses the gap unheard', async () => {
		// The catch-up used to fetch the tail first and subscribe after: whatever the shell
		// printed while the snapshot was in flight was lost (a frozen stretch of output).
		// Now the subscription goes up first, holds the events, and flushes after the tail.
		pty.sessions = [{ id: 7, name: 'git-bash' }];
		const view = new TerminalView();
		await view.shown();
		view.setOutputFollow(false, 0);
		await flush();
		expect(view.outputSubscribed(7)).toBe(false);
		let release: (() => void) | null = null;
		const gate = new Promise<void>((resolve) => { release = resolve; });
		backend.on('pty_tail', async () => {
			await gate;
			return 'the replayed tail';
		});
		view.setOutputFollow(true);
		await flush(2); // the subscription is up; the tail snapshot is still in flight
		expect(view.outputSubscribed(7)).toBe(true);
		backend.emit('studio://pty-output-7', 'live in the gap');
		release!();
		await until(() => writtenOf(0).includes('live in the gap'));
		// The tail repaints first, the held chunk follows — order and nothing lost.
		expect(terms()[0]!.written).toEqual(['the replayed tail', 'live in the gap']);
	});
});
