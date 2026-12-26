// The commit input: the message box, the commit action and its aftermath, and the sub-repo commit boxes.


import { invoke } from '../../platform/ipc/core';
import { gitCommit, gitStageAll, scmRemotes, scmUndoLastCommit, type RemoteInfo } from '../../platform/ipc/scm';
import { t, trText } from '../../platform/i18n';
import { applyBusyState, confirmDialog, el, icon, notify, quickPick, showContextMenu } from '../../platform/ui/index';
import { SubRepoState } from './view';
import type { SourceControlView } from './view';

/** The commitInput concern of SourceControlView — assigned onto the prototype by the module facade. */
export const commitInputMethods: ThisType<SourceControlView> = {
	commitAction(state: { changes: number; branch: string | null; shortHash: string; ahead: number; behind: number; upstream: string | null }): 'commit' | 'publish' | 'push' | 'sync' | 'idle' {
		if (state.changes > 0) return 'commit';
		if (!state.upstream) return state.branch !== null && state.shortHash !== '' ? 'publish' : 'idle';
		if (state.behind > 0) return 'sync';
		if (state.ahead > 0) return 'push';
		return 'idle';
	},

	commitBox(): HTMLElement {
		const box = el('div', 'scm-input');
		const input = el('textarea', 'input');
		input.placeholder = this.placeholder();
		input.rows = 1;
		input.value = this.message;
		input.spellcheck = false;
		const grow = () => {
			input.style.height = 'auto';
			input.style.height = `${Math.min(140, input.scrollHeight + 2)}px`;
		};
		input.addEventListener('input', () => {
			this.message = input.value;
			grow();
		});
		input.addEventListener('keydown', (event) => {
			if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
				event.preventDefault();
				void this.commit();
			}
		});
		const action = this.commitAction({ changes: this.changes.length, branch: this.branch, shortHash: this.shortHash, ahead: this.ahead, behind: this.behind, upstream: this.upstream });
		const commit = el('button', 'button', [icon('check'), trText('Commit')]);
		commit.dataset.busyKey = 'commit';
		const commitBusy = this.busy.isBusy('commit');
		if (action === 'commit') {
			// Live whatever the message says: a click without one warns and focuses the box.
			commit.addEventListener('click', () => void this.commit());
			const more = el('button', 'button more', [icon('chevron-down')]);
			more.title = trText('More Commit Actions...');
			more.disabled = commitBusy;
			more.addEventListener('click', (event) => {
				if (this.busy.isBusy('commit')) return;
				const rect = more.getBoundingClientRect();
				showContextMenu(rect.left, rect.bottom, [
					{ label: 'Commit', run: () => void this.commit() },
					{ label: 'Commit & Push', run: () => void this.commit({}, () => this.afterCommit('scm_push', { remote: null, setUpstream: false, force: false })) },
					{ label: 'Commit & Sync', run: () => void this.commit({}, () => this.afterCommit('scm_sync', { rebase: false })) },
					{ label: 'Commit Staged', disabled: this.changes.every((c) => c.staged === null), run: () => void this.commit({ stagedOnly: true }) },
					{ label: 'Commit All', run: () => void this.commit({ all: true }) },
					'separator',
				{ label: 'Commit (Amend)', run: () => void this.commit({ amend: true }) },
				{ label: 'Commit Staged (Amend)', run: () => void this.commit({ amend: true, stagedOnly: true }) },
				'separator',
				{ label: 'Commit (Signed Off)', run: () => void this.commit({ signoff: true }) },
				{ label: 'Commit Staged (Signed Off)', disabled: this.changes.every((c) => c.staged === null), run: () => void this.commit({ signoff: true, stagedOnly: true }) }
			]);
			event.stopPropagation();
		});
		if (commitBusy) applyBusyState(commit, true);
		box.append(input, el('div', 'commit-row', [commit, more]));
	} else {
			// A clean tree turns the button into the repository's server action; the chevron is
			// gone - there is no commit to configure.
			commit.innerHTML = '';
			if (action === 'publish') {
				commit.append(icon('cloud-upload'), trText('Publish Branch'));
				commit.title = trText('Publish the branch to its remote (push, setting the upstream)');
				commit.addEventListener('click', () => void this.publishBranch());
			} else if (action === 'push') {
				commit.append(icon('cloud-upload'), `Push ${this.ahead}`);
				commit.title = `Push ${this.ahead} commit${this.ahead === 1 ? '' : 's'} to ${this.upstream}`;
				commit.addEventListener('click', () => void this.run('scm_push', { remote: null, setUpstream: false, force: false }, ['commit']));
			} else if (action === 'sync') {
				commit.append(icon('sync'), trText('Sync Changes'), ...(this.ahead > 0 ? [String(this.ahead)] : []));
				commit.title = `Pull ${this.behind} and push ${this.ahead} commits from/to ${this.upstream}`;
				commit.addEventListener('click', () => void this.run('scm_sync', { rebase: false }, ['commit']));
			} else {
				commit.append(icon('check'), trText('Commit'));
				commit.disabled = true;
				commit.title = trText('Nothing to commit - the branch is up to date with its upstream');
			}
			if (commitBusy) applyBusyState(commit, true);
			box.append(input, el('div', 'commit-row single', [commit]));
		}
		requestAnimationFrame(grow);
		return box;
	},

	/** The remote a publish pushes to: `null` keeps the backend's own pick — the only
	 *  remote, or whatever it answers. Several remotes ask, because the silent
	 *  "first remote" guess publishes the branch to the wrong server. */
	async pickPublishRemote(repo?: string): Promise<string | null> {
		let remotes: RemoteInfo[];
		try {
			remotes = (await scmRemotes(repo)) ?? [];
		} catch {
			return null; // no answer: the backend's own push names a remotes problem itself
		}
		if (remotes.length <= 1) return null;
		return await quickPick(
			remotes.map((r) => ({ label: r.name, description: r.url, icon: 'cloud', value: r.name })),
			'Pick a remote to publish the branch to'
		);
	},

	/** Publish Branch (the clean tree's cloud-upload button): push setting the upstream,
	 *  the remote picked when the repository has several. */
	async publishBranch(): Promise<void> {
		if (this.busy.isBusy('commit')) return;
		const remote = await this.pickPublishRemote();
		await this.run('scm_push', { remote, setUpstream: true, force: false }, ['commit']);
	},

	async subPublishBranch(sub: SubRepoState): Promise<void> {
		const key = `sub:${sub.repoPath}:commit`;
		if (this.busy.isBusy(key)) return;
		const remote = await this.pickPublishRemote(sub.repoPath);
		await this.subRun(sub, 'scm_push', { remote, setUpstream: true, force: false }, [key]);
	},

	async afterCommit(command: string, args: Record<string, unknown>): Promise<void> {
		const endProgress = this.progress.begin();
		const endBusy = this.busy.begin(['commit']);
		const endGit = this.onGitBusy?.() ?? (() => undefined);
		try {
			await invoke(command, args);
		} catch (error) {
			notify('error', String(error));
		} finally {
			endGit();
			endProgress();
			endBusy();
		}
		this.onChanged?.();
	},

	async commit(options: { amend?: boolean; all?: boolean; stagedOnly?: boolean; signoff?: boolean } = {}, followUp: (() => Promise<void>) | null = null): Promise<void> {
		if (this.busy.isBusy('commit')) return;
		const amend = options.amend === true;
		const message = this.message.trim();
		if (message === '' && !amend) {
			notify('warning', t('scm.commit.needMessage'));
			this.content.querySelector<HTMLTextAreaElement>('textarea')?.focus();
			return;
		}
		const staged = this.changes.some((c) => c.staged !== null);
		if (!staged && !amend) {
			if (options.stagedOnly || this.changes.length === 0) {
				notify('info', t('scm.commit.none'));
				return;
			}
			if (!options.all) {
				const confirmed = await confirmDialog(t('scm.commit.noStaged.confirm'), 'Yes', 'info');
				if (!confirmed) return;
			}
		}
		const endBusy = this.busy.begin(['commit']);
		const endProgress = this.progress.begin();
		const endGit = this.onGitBusy?.(t('scm.busy.committing')) ?? (() => undefined);
		let committed = false;
		try {
			if ((!staged && !amend) || (options.all && !options.stagedOnly)) {
				await gitStageAll();
			}
			// An amend with an empty box keeps the last commit's message (the backend's --no-edit path);
			// `signoff` adds the Signed-off-by trailer on either path.
			await gitCommit(message, amend, options.signoff === true);
			this.message = '';
			committed = true;
		} catch (error) {
			notify('error', String(error));
		} finally {
			await this.refresh();
			endGit();
			endProgress();
			endBusy();
		}
		if (!committed) return;
		this.onChanged?.();
		if (followUp) await followUp();
	},

	/** Undo Last Commit: soft-reset past it and carry its message back into the box — the
	 *  commit stands ready to re-word and re-commit, VS Code's undo behaviour. */
	async undoCommit(): Promise<void> {
		if (this.busy.isBusy('commit')) return;
		await this.busy.track(['commit'], () => this.progress.track(async () => {
			try {
				this.message = await scmUndoLastCommit();
			} catch (error) {
				notify('error', String(error));
			}
			await this.refresh();
			this.onChanged?.();
		}));
	},

	subCommitBox(sub: SubRepoState): HTMLElement {
		const box = el('div', 'scm-input');
		const input = el('textarea', 'input');
		input.placeholder = `Message (Ctrl+Enter to commit${sub.branch ? ` on "${sub.branch}"` : ''})`;
		input.rows = 1;
		input.value = sub.message;
		input.spellcheck = false;
		const grow = () => {
			input.style.height = 'auto';
			input.style.height = `${Math.min(140, input.scrollHeight + 2)}px`;
		};
		input.addEventListener('input', () => {
			sub.message = input.value;
			grow();
		});
		input.addEventListener('keydown', (event) => {
			if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
				event.preventDefault();
				void this.subCommit(sub);
			}
		});
		// The same one-button-for-commit-and-push as the main repository's box, over this
		// submodule's own branch state - the sections read as one product, not two toolkits.
		const action = this.commitAction({ changes: sub.changes.length, branch: sub.branch, shortHash: sub.shortHash, ahead: sub.ahead, behind: sub.behind, upstream: sub.upstream });
		const commitKey = `sub:${sub.repoPath}:commit`;
		const commitBusy = this.busy.isBusy(commitKey);
		const commit = el('button', 'button', [icon('check'), trText('Commit')]);
		commit.dataset.busyKey = commitKey;
		if (action === 'commit') {
			// Live whatever the message says: a click without one warns and focuses the box.
			commit.addEventListener('click', () => void this.subCommit(sub));
			const more = el('button', 'button more', [icon('chevron-down')]);
			more.title = trText('More Commit Actions...');
			more.disabled = commitBusy;
			more.addEventListener('click', (event) => {
				if (this.busy.isBusy(commitKey)) return;
				const rect = more.getBoundingClientRect();
				showContextMenu(rect.left, rect.bottom, [
					{ label: 'Commit', run: () => void this.subCommit(sub) },
					{ label: 'Commit & Push', run: () => void this.subCommit(sub, {}, () => this.subRun(sub, 'scm_push', { remote: null, setUpstream: false, force: false }, [commitKey])) },
					{ label: 'Commit & Sync', run: () => void this.subCommit(sub, {}, () => this.subRun(sub, 'scm_sync', { rebase: false }, [commitKey])) },
					{ label: 'Commit Staged', disabled: sub.changes.every((c) => c.staged === null), run: () => void this.subCommit(sub, { stagedOnly: true }) },
					{ label: 'Commit All', run: () => void this.subCommit(sub, { all: true }) },
					'separator',
					{ label: 'Commit (Amend)', run: () => void this.subCommit(sub, { amend: true }) },
					{ label: 'Commit Staged (Amend)', run: () => void this.subCommit(sub, { amend: true, stagedOnly: true }) },
					'separator',
					{ label: 'Commit (Signed Off)', run: () => void this.subCommit(sub, { signoff: true }) },
					{ label: 'Commit Staged (Signed Off)', disabled: sub.changes.every((c) => c.staged === null), run: () => void this.subCommit(sub, { signoff: true, stagedOnly: true }) }
				]);
				event.stopPropagation();
			});
			if (commitBusy) applyBusyState(commit, true);
			box.append(input, el('div', 'commit-row', [commit, more]));
		} else {
			commit.innerHTML = '';
			if (action === 'publish') {
				commit.append(icon('cloud-upload'), trText('Publish Branch'));
				commit.title = trText('Publish the branch to its remote (push, setting the upstream)');
				commit.addEventListener('click', () => void this.subPublishBranch(sub));
			} else if (action === 'push') {
				commit.append(icon('cloud-upload'), `Push ${sub.ahead}`);
				commit.title = `Push ${sub.ahead} commit${sub.ahead === 1 ? '' : 's'} to ${sub.upstream}`;
				commit.addEventListener('click', () => void this.subRun(sub, 'scm_push', { remote: null, setUpstream: false, force: false }, [commitKey]));
			} else if (action === 'sync') {
				commit.append(icon('sync'), trText('Sync Changes'), ...(sub.ahead > 0 ? [String(sub.ahead)] : []));
				commit.title = `Pull ${sub.behind} and push ${sub.ahead} commits from/to ${sub.upstream}`;
				commit.addEventListener('click', () => void this.subRun(sub, 'scm_sync', { rebase: false }, [commitKey]));
			} else {
				commit.append(icon('check'), trText('Commit'));
				commit.disabled = true;
				commit.title = trText('Nothing to commit - the branch is up to date with its upstream');
			}
			if (commitBusy) applyBusyState(commit, true);
			box.append(input, el('div', 'commit-row single', [commit]));
		}
		requestAnimationFrame(grow);
		return box;
	},

	async subCommit(sub: SubRepoState, options: { amend?: boolean; all?: boolean; stagedOnly?: boolean; signoff?: boolean } = {}, followUp: (() => Promise<void>) | null = null): Promise<void> {
		const commitKey = `sub:${sub.repoPath}:commit`;
		if (this.busy.isBusy(commitKey)) return;
		const amend = options.amend === true;
		const message = sub.message.trim();
		if (message === '' && !amend) {
			notify('warning', t('scm.commit.needMessage'));
			return;
		}
		const staged = sub.changes.some((c) => c.staged !== null);
		if (!staged && !amend) {
			if (options.stagedOnly || sub.changes.length === 0) {
				notify('info', t('scm.commit.none'));
				return;
			}
			if (!options.all) {
				const confirmed = await confirmDialog(t('scm.commit.noStaged.confirm'), 'Yes', 'info');
				if (!confirmed) return;
			}
		}
		const endBusy = this.busy.begin([commitKey]);
		const endProgress = this.progress.begin();
		const endGit = this.onGitBusy?.(t('scm.busy.committing')) ?? (() => undefined);
		let committed = false;
		try {
			if ((!staged && !amend) || (options.all && !options.stagedOnly)) {
				await gitStageAll(sub.repoPath);
			}
			await gitCommit(message, amend, options.signoff === true, sub.repoPath);
			sub.message = '';
			committed = true;
		} catch (error) {
			notify('error', String(error));
		} finally {
			await this.refresh();
			endGit();
			endProgress();
			endBusy();
		}
		if (!committed) return;
		this.onChanged?.();
		if (followUp) await followUp();
	},

	async subUndoCommit(sub: SubRepoState): Promise<void> {
		const commitKey = `sub:${sub.repoPath}:commit`;
		if (this.busy.isBusy(commitKey)) return;
		await this.busy.track([commitKey], () => this.progress.track(async () => {
			try {
				sub.message = await scmUndoLastCommit(sub.repoPath);
			} catch (error) {
				notify('error', String(error));
			}
			await this.refresh();
			this.onChanged?.();
		}));
	},

	placeholder(): string {
		return `Message (Ctrl+Enter to commit${this.branch ? ` on "${this.branch}"` : ''})`;
	},
};
