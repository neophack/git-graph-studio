//! The file-system watcher behind "external changes show up by themselves": one recursive
//! `notify` watch on the open folder, whose raw events are coalesced for a short debounce
//! window and then reported as one `FsChange` batch — the working-tree paths that changed
//! (repo-relative, forward slashes, capped), a flag for anything under `.git/`, which the
//! git-derived views (SCM, graph, status bar) refresh on without caring which ref moved,
//! and a flag for the index's own rewrite, the completing write of every staged-state
//! change a worktree need not move for (a stash apply's final correction, `stash push
//! --staged`, a terminal `git add` / `git reset`).
//!
//! The batch is handed to a callback; `main.rs` forwards it to the webview as the
//! `studio://fs-changed` event and drops the caches it invalidates (file list, symbols).
//! Each watcher also carries a live status cell (`fs_watcher_status` /
//! `studio://watcher-status`): the status bar's dot reads whether the watch still answers,
//! because a refused or degraded watch is exactly the state where the automatic refreshes
//! stop and only the Refresh actions remain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher as _};
use serde::Serialize;

/// How long after the last raw event a batch is reported. A git checkout or a build touches
/// hundreds of files in a burst; one refresh at the end of the burst is what the UI wants.
pub const DEBOUNCE: Duration = Duration::from_millis(100);
/// The longest a burst can postpone its batch. The quiet window resets on every event, so
/// a sustained writer (a build's log, a busy trace) would hold the batch forever; past this
/// cap the batch flushes even while events keep arriving, and the next burst continues the
/// story (VS Code's watcher flushes the same way).
pub const MAX_WINDOW: Duration = Duration::from_secs(2);
/// A batch never carries more paths than this; the flag says the list is incomplete and the
/// consumer does a full refresh instead of a per-path one.
pub const MAX_PATHS: usize = 200;

/// One coalesced burst of changes under the watched folder.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FsChange {
    /// The watched folder the batch came from (a batch from a just-closed folder is stale).
    pub root: String,
    /// Changed working-tree paths, repo-relative with forward slashes, sorted and unique.
    pub paths: Vec<String>,
    /// The paths of [`FsChange::paths`] the OS watch named as creations.
    pub created: Vec<String>,
    /// The paths of [`FsChange::paths`] the OS watch named as removals.
    pub deleted: Vec<String>,
    /// More paths changed than `paths` lists.
    pub truncated: bool,
    /// Something under `.git/` changed (index, HEAD, refs, a merge in progress…).
    pub git_changed: bool,
    /// The git index was rewritten (a stage, a reset, a stash's completing write). The
    /// working tree itself may not have moved — a `stash push --staged` or a `git add`
    /// touches only the index, and a stash apply's last phase corrects only the index —
    /// so without this flag the batch would be dropped and the git-derived views would
    /// keep their previous snapshot. Never carries paths and never sets
    /// [`FsChange::git_changed`]: a HEAD/refs write it is not.
    pub git_index_changed: bool,
}

/// Folders whose churn is noise to every consumer (the Explorer never shows them, the index
/// skips them): a build writing into `target/` must not refresh the SCM view a hundred times.
/// `.ggs` carries the analysis database, and it lives INSIDE the watched tree — its own
/// writes reporting as changes would feed the watch that made them (`apply_changes` saves on
/// every batch, every save is a new batch, forever), which the symbol window showed as its
/// content flickering without end (2026-11-21).
const NOISE_DIRS: &[&str] = &["node_modules", "target", ".svn", ".hg", ".ggs"];

/// Fold one raw event path into the batch being built. Pure, so the classification is unit
/// tested without a watcher: paths outside the root are dropped, `.git/` sets a flag (its
/// own paths are never listed — the index a dedicated flag, HEAD/refs the git-changed one),
/// noise folders are dropped, everything else is listed — and the OS watch's own kind
/// (`Create` / `Remove` / everything else) rides along: a creation lands in `created`, a
/// removal in `deleted`, both subsets of `paths`, so a consumer that wants the kind has it
/// and one that only refreshes keeps reading `paths` alone.
pub(crate) fn fold_path(batch: &mut FsChange, root: &Path, path: &Path, kind: &notify::EventKind) {
    let Ok(relative) = path.strip_prefix(root) else {
        return;
    };
    let all: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if all.is_empty() {
        return;
    }
    // A `.git` at ANY depth is a repository's own directory — the root's, or a nested
    // repository's / submodule's the SCM view also runs `git status` in. Its paths are never
    // working-tree paths: listing `sub/repo/.git/index.lock` made every nested-repo status
    // refresh trigger the next one, four `git status` a second forever (2026-10-22: the
    // Output view never stopped scrolling and the event storm stalled the window's drag).
    if let Some(at) = all.iter().position(|part| part == ".git") {
        // The index's own rewrite is a signal of its own: it is the completing write of
        // every staged-state change whose worktree half need not move (a stash apply's
        // final correction, `stash push --staged`, a terminal `git add` / `git reset`),
        // and dropping it left the git-derived views on their previous snapshot. It is
        // never a working-tree path, and never `git_changed` — a HEAD/refs write it is
        // not. `index.lock` is the write's transient half; the rename landing at `index`
        // is the completion, so the lock alone flags nothing.
        let head = all.get(at + 1).map(String::as_str).unwrap_or_default();
        if head == "index" {
            batch.git_index_changed = true;
        }
        let significant = matches!(
            head,
            "HEAD"
                | "ORIG_HEAD"
                | "FETCH_HEAD"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "REBASE_HEAD"
                | "REVERT_HEAD"
                | "MERGE_MSG"
                | "packed-refs"
                | "config"
                | "refs"
                | "worktrees"
                | "rebase-merge"
                | "rebase-apply"
        );
        if significant {
            batch.git_changed = true;
        }
        return;
    }
    if all.iter().any(|part| NOISE_DIRS.contains(&part.as_str())) {
        return;
    }
    if batch.paths.len() >= MAX_PATHS {
        batch.truncated = true;
        return;
    }
    let joined = all.join("/");
    // The kind rides the same fold: a creation or removal lands in its own list (sorted
    // and unique like `paths`, its own cap raising the same truncated flag), everything
    // else is a plain change.
    let kind_list = match kind {
        notify::EventKind::Create(_) => Some(&mut batch.created),
        notify::EventKind::Remove(_) => Some(&mut batch.deleted),
        _ => None,
    };
    if let Some(list) = kind_list {
        if list.len() >= MAX_PATHS {
            batch.truncated = true;
        } else if let Err(at) = list.binary_search(&joined) {
            list.insert(at, joined.clone());
        }
    }
    if batch.paths.len() >= MAX_PATHS {
        batch.truncated = true;
        return;
    }
    if let Err(at) = batch.paths.binary_search(&joined) {
        batch.paths.insert(at, joined);
    }
}

/// The live fact one `FolderWatcher` reports the status bar's dot: whether the OS watch
/// still answers, and what stopped it.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WatcherStatus {
    /// The watched folder, the spelling the app opened it with.
    pub root: String,
    /// The watch is installed and no error has arrived.
    pub running: bool,
    /// Present only while not running: the install refusal, or the mid-watch error.
    pub error: Option<String>,
}

/// The shared half of one watcher's status: the notify callback flips it, the status
/// query reads it. `running` starts true — the cell exists only after the watch installed
/// — and only ever falls; the first error wins, the later reports of a dead watch repeat.
#[derive(Debug)]
pub(crate) struct StatusCell {
    root: String,
    running: AtomicBool,
    error: Mutex<Option<String>>,
}

impl StatusCell {
    fn new(root: &str) -> Self {
        Self {
            root: root.to_owned(),
            running: AtomicBool::new(true),
            error: Mutex::new(None),
        }
    }

    /// Record a watch failure; answers whether this was the first one, so the caller
    /// pushes the status event on the transition and not on every repeat.
    pub(crate) fn mark_degraded(&self, error: String) -> bool {
        let mut slot = self
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.is_some() {
            return false;
        }
        *slot = Some(error);
        drop(slot);
        self.running.store(false, Ordering::SeqCst);
        true
    }

    fn snapshot(&self) -> WatcherStatus {
        WatcherStatus {
            root: self.root.clone(),
            running: self.running.load(Ordering::SeqCst),
            error: self
                .error
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        }
    }
}

/// A live watch on one folder. Dropping it stops the watcher thread.
pub struct FolderWatcher {
    _watcher: notify::RecommendedWatcher,
    stop: mpsc::Sender<()>,
    /// The live status the status query reads; shared with the notify callback, so a
    /// mid-watch error (a buffer overflow, the watched tree removed) marks the watch
    /// degraded. The OS delivers that failure as an `Err` event, which the fold must not
    /// lose: it is the moment the automatic refreshes stop.
    pub(crate) cell: std::sync::Arc<StatusCell>,
}

impl FolderWatcher {
    /// Watch `root` recursively, calling `on_change` with each debounced batch from a
    /// background thread, and `on_degrade` once if the watch fails after installing (the
    /// caller pushes the news to the status bar's dot). Returns an error when the OS
    /// refuses the watch (the app then falls back to its command-driven refreshes,
    /// exactly as before the watcher existed).
    pub fn new(
        root: &str,
        on_change: impl Fn(FsChange) + Send + 'static,
        on_degrade: impl Fn(WatcherStatus) + Send + 'static,
    ) -> Result<FolderWatcher, String> {
        const RAW_QUEUE_CAP: usize = 8192;
        let cell = std::sync::Arc::new(StatusCell::new(root));
        let degrade_cell = std::sync::Arc::clone(&cell);
        let overflowed = std::sync::Arc::new(AtomicBool::new(false));
        let overflowed_tx = std::sync::Arc::clone(&overflowed);
        let (raw_tx, raw_rx) = mpsc::sync_channel::<(PathBuf, notify::EventKind)>(RAW_QUEUE_CAP);
        let (stop, stopped) = mpsc::channel::<()>();
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                match result {
                    Ok(event) => {
                        // Pure reads (`Access`) are not changes; everything else is.
                        if matches!(event.kind, notify::EventKind::Access(_)) {
                            return;
                        }
                        for path in event.paths {
                            if let Err(mpsc::TrySendError::Full(_)) = raw_tx.try_send((path, event.kind)) {
                                overflowed_tx.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    Err(error) => {
                        if degrade_cell.mark_degraded(format!("{error}")) {
                            on_degrade(degrade_cell.snapshot());
                        }
                    }
                }
            })
            .map_err(|e| format!("Could not create the file watcher: {e}"))?;
        watcher
            .watch(Path::new(root), RecursiveMode::Recursive)
            .map_err(|e| format!("Could not watch {root}: {e}"))?;

        let root_path = PathBuf::from(root);
        // FSEvents reports every path in its canonical form (`/private/var/…` for a
        // `/var/…` root), so when the opened folder's spelling differs — a symlink on the
        // way — folding against the opened path alone drops every event and the watch
        // goes silent. The canonical spelling joins the fold as a second accepted prefix;
        // the batch still reports the root as opened, the spelling the workbench matches
        // on. (inotify / ReadDirectoryChangesW report paths under the watch root as it was
        // passed, so the opened spelling stays the primary one.)
        let canonical = std::fs::canonicalize(root).ok();
        let root_label = root.to_owned();
        std::thread::Builder::new()
            .name("fs-watcher".into())
            .spawn(move || {
                debounce_loop(
                    &root_path,
                    canonical.as_deref(),
                    &root_label,
                    &raw_rx,
                    &stopped,
                    Some(&overflowed),
                    DEBOUNCE,
                    MAX_WINDOW,
                    on_change,
                )
            })
            .map_err(|e| format!("Could not start the watcher thread: {e}"))?;
        Ok(FolderWatcher {
            _watcher: watcher,
            stop,
            cell,
        })
    }

    /// The watch's live status, for the status query's fold over the open roots.
    pub fn status(&self) -> WatcherStatus {
        self.cell.snapshot()
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

/// Collect raw paths until the stream has been quiet for `quiet_window`, then report the
/// batch — at most `max_window` after the burst began, whichever comes first, so a
/// sustained writer flushes its batch instead of postponing the refresh forever. Ends when
/// the watcher is dropped (the raw sender closes) or `stopped` fires. Events fold against
/// the opened root and — when its canonical spelling differs — against that too; the batch
/// reports the root as opened (`root_label`), the spelling consumers match on. The
/// production caller passes `(DEBOUNCE, MAX_WINDOW)`; the windows are parameters so the
/// sustained-writer test can pace the loop at a scale where CI-load scheduling noise
/// cannot split its burst.
#[allow(clippy::too_many_arguments)]
fn debounce_loop(
    root: &Path,
    canonical: Option<&Path>,
    root_label: &str,
    raw: &mpsc::Receiver<(PathBuf, notify::EventKind)>,
    stopped: &mpsc::Receiver<()>,
    overflowed: Option<&AtomicBool>,
    quiet_window: Duration,
    max_window: Duration,
    on_change: impl Fn(FsChange),
) {
    let fold = |batch: &mut FsChange, (path, kind): &(PathBuf, notify::EventKind)| {
        fold_path(batch, root, path, kind);
        if let Some(canonical) = canonical {
            if canonical != root {
                fold_path(batch, canonical, path, kind);
            }
        }
    };
    loop {
        // Idle: block until the first event of a burst.
        let first = match raw.recv() {
            Ok(event) => event,
            Err(_) => return,
        };
        if stopped.try_recv().is_ok() {
            return;
        }
        let mut batch = FsChange::default();
        fold(&mut batch, &first);
        // Burst: keep folding until the stream is quiet for the debounce window — at most
        // `max_window`, whichever comes first, so a sustained writer flushes its batch
        // instead of postponing the refresh forever.
        let mut quiet_since = Instant::now();
        let burst_started = Instant::now();
        loop {
            if stopped.try_recv().is_ok() {
                return;
            }
            let remaining_max = max_window.saturating_sub(burst_started.elapsed());
            if remaining_max.is_zero() {
                break;
            }
            let wait = quiet_window
                .saturating_sub(quiet_since.elapsed())
                .min(remaining_max);
            if wait.is_zero() {
                break;
            }
            match raw.recv_timeout(wait) {
                Ok(event) => {
                    fold(&mut batch, &event);
                    quiet_since = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        if overflowed.is_some_and(|flag| flag.swap(false, Ordering::Relaxed)) {
            batch.truncated = true;
        }
        if !batch.paths.is_empty()
            || !batch.created.is_empty()
            || !batch.deleted.is_empty()
            || batch.git_changed
            || batch.git_index_changed
            || batch.truncated
        {
            batch.root = root_label.to_owned();
            on_change(batch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a path under `root` from forward-slash segments with the platform's separator,
    /// so the test sees the same `Path` shapes the OS watcher hands over on Linux, macOS
    /// and Windows alike.
    fn under(root: &Path, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(root.to_path_buf(), |p, seg| p.join(seg))
    }

    /// The plain-modify kind most tests fold with (a write to an existing file).
    const MOD_KIND: notify::EventKind =
        notify::EventKind::Modify(notify::event::ModifyKind::Data(notify::event::DataChange::Any));
    /// The creation and removal kinds the kind tests fold with.
    const CREATE_KIND: notify::EventKind = notify::EventKind::Create(notify::event::CreateKind::File);
    const REMOVE_KIND: notify::EventKind = notify::EventKind::Remove(notify::event::RemoveKind::File);

    #[test]
    fn folds_paths_relative_flags_git_and_drops_noise() {
        let root = &std::env::temp_dir().join("repo");
        let elsewhere = &std::env::temp_dir().join("elsewhere");
        let mut batch = FsChange::default();
        fold_path(&mut batch, root, &under(root, "src/b.rs"), &MOD_KIND);
        fold_path(&mut batch, root, &under(root, "src/a.rs"), &MOD_KIND);
        fold_path(&mut batch, root, &under(root, "src/a.rs"), &MOD_KIND);
        fold_path(&mut batch, root, &under(root, ".git/refs/heads/main"), &MOD_KIND);
        fold_path(&mut batch, root, &under(root, "target/debug/x.o"), &MOD_KIND);
        fold_path(&mut batch, root, &under(root, "node_modules/m/index.js"), &MOD_KIND);
        fold_path(&mut batch, root, &under(elsewhere, "c.rs"), &MOD_KIND);
        assert_eq!(batch.paths, ["src/a.rs", "src/b.rs"]);
        assert!(batch.git_changed);
        assert!(!batch.truncated);

        // The index (rewritten by every `git status` the app itself runs), loose objects
        // and reflogs never count as a repository change: they are what the app's own
        // reads and writes produce. The index does carry its own flag — the completing
        // write of a stash apply, a staged-only push or a terminal `git add` — while the
        // lock's transient half flags nothing (the rename landing at `index` is the
        // completion) and HEAD-grade entries keep their own flag.
        let mut quiet = FsChange::default();
        for noise in [
            "objects/ab/cdef",
            "logs/HEAD",
            "hooks/pre-commit",
            "COMMIT_EDITMSG",
        ] {
            fold_path(&mut quiet, root, &under(root, &format!(".git/{noise}")), &MOD_KIND);
        }
        assert!(!quiet.git_changed);
        assert!(!quiet.git_index_changed);
        assert!(quiet.paths.is_empty());
        fold_path(&mut quiet, root, &under(root, ".git/index.lock"), &MOD_KIND);
        assert!(
            !quiet.git_index_changed,
            "the lock is the write's transient half"
        );
        fold_path(&mut quiet, root, &under(root, ".git/index"), &MOD_KIND);
        assert!(quiet.git_index_changed);
        assert!(
            !quiet.git_changed,
            "an index rewrite is not a HEAD/refs change"
        );
        assert!(quiet.paths.is_empty());
        for signal in [
            "HEAD",
            "MERGE_HEAD",
            "packed-refs",
            "refs/remotes/origin/main",
        ] {
            let mut change = FsChange::default();
            fold_path(&mut change, root, &under(root, &format!(".git/{signal}")), &MOD_KIND);
            assert!(change.git_changed, "{signal}");
        }
    }

    #[test]
    fn a_nested_repositorys_git_dir_is_never_a_working_tree_path() {
        // A nested repository (or a submodule with its own `.git` directory) the SCM view
        // runs `git status` in: its index.lock churn was listed as a changed file, and every
        // refresh triggered the next one.
        let root = &std::env::temp_dir().join("repo");
        let mut quiet = FsChange::default();
        for noise in [
            "sub/fixture-sub/.git",
            "sub/fixture-sub/.git/index",
            "sub/fixture-sub/.git/index.lock",
            "sub/fixture-sub/.git/objects/ab/cdef",
            ".git",
        ] {
            fold_path(&mut quiet, root, &under(root, noise), &MOD_KIND);
        }
        assert!(quiet.paths.is_empty(), "{:?}", quiet.paths);
        assert!(!quiet.git_changed);
        assert!(!quiet.truncated);

        // Its state moving still counts as a git change — the sub-repository rows refresh.
        let mut change = FsChange::default();
        fold_path(
            &mut change,
            root,
            &under(root, "sub/fixture-sub/.git/refs/heads/main"),
            &MOD_KIND,
        );
        assert!(change.git_changed);
        assert!(change.paths.is_empty());
        // A working file beside it is still listed.
        fold_path(&mut change, root, &under(root, "sub/fixture-sub/src/a.rs"), &MOD_KIND);
        assert_eq!(change.paths, ["sub/fixture-sub/src/a.rs"]);
    }

    /// The analysis database's own writes are never a change: the `.ggs` folder lives inside
    /// the watched tree, and every `apply_changes` save writes into it — a batch reporting
    /// those writes would trigger the next save, the refresh loop the symbol window's
    /// flicker rode (2026-11-21). A source file beside the folder still reports.
    #[test]
    fn the_analysis_folders_own_writes_are_never_a_change() {
        let root = &std::env::temp_dir().join("repo");
        let mut quiet = FsChange::default();
        for noise in [
            ".ggs/analysis/9f2c/project.ggs_sym",
            ".ggs/analysis/9f2c/project.ggs_xf",
            ".ggs/analysis/9f2c/project.ggs_xr",
            ".ggs/analysis/9f2c/project.ggs_xab",
            ".ggs/analysis/9f2c/symbols.bin.new",
        ] {
            fold_path(&mut quiet, root, &under(root, noise), &MOD_KIND);
        }
        assert!(quiet.paths.is_empty(), "{:?}", quiet.paths);
        assert!(!quiet.git_changed);
        assert!(!quiet.git_index_changed);
        assert!(!quiet.truncated);

        let mut change = FsChange::default();
        fold_path(&mut change, root, &under(root, "src/a.rs"), &MOD_KIND);
        assert_eq!(change.paths, ["src/a.rs"]);
    }

    #[test]
    fn caps_the_listed_paths_and_marks_the_batch_truncated() {
        let root = Path::new("/r");
        let mut batch = FsChange::default();
        for i in 0..(MAX_PATHS + 5) {
            fold_path(&mut batch, root, &root.join(format!("f{i}")), &MOD_KIND);
        }
        assert_eq!(batch.paths.len(), MAX_PATHS);
        assert!(batch.truncated);
    }

    /// An index-only burst is still emitted: the completing write of a stash apply (or a
    /// `stash push --staged`, a terminal `git add`) moves no working-tree path, and a
    /// batch dropped for naming nothing left the git-derived views on their previous
    /// snapshot — the Source Control view frozen mid-story until some unrelated file
    /// happened to change.
    #[test]
    fn an_index_only_burst_is_emitted_without_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (raw_tx, raw_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (batch_tx, batch_rx) = mpsc::channel();
        let watched = root.clone();
        let watcher = std::thread::spawn(move || {
            debounce_loop(
                &watched,
                None,
                "repo",
                &raw_rx,
                &stop_rx,
                None,
                Duration::from_millis(20),
                Duration::from_millis(200),
                move |batch| {
                    let _ = batch_tx.send(batch);
                },
            )
        });
        raw_tx
            .send((root.join(".git").join("index"), MOD_KIND))
            .expect("the watcher thread is alive");
        let batch = batch_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the index-only burst emitted within 2 s");
        assert!(batch.paths.is_empty());
        assert!(batch.git_index_changed);
        assert!(!batch.git_changed);
        assert!(!batch.truncated);
        assert_eq!(batch.root, "repo");
        // The loop only leaves its blocking recv when the raw channel disconnects.
        drop(raw_tx);
        stop_tx.send(()).ok();
        let _ = watcher.join();
    }

    #[test]
    fn a_batch_names_its_creations_and_removals_beside_the_plain_changes() {
        let root = &std::env::temp_dir().join("repo-kinds");
        let mut batch = FsChange::default();
        fold_path(&mut batch, root, &under(root, "src/new.rs"), &CREATE_KIND);
        fold_path(&mut batch, root, &under(root, "src/new.rs"), &CREATE_KIND);
        fold_path(&mut batch, root, &under(root, "src/gone.rs"), &REMOVE_KIND);
        fold_path(&mut batch, root, &under(root, "src/a.rs"), &MOD_KIND);
        // A write to a just-created file stays a creation, not a second class.
        fold_path(&mut batch, root, &under(root, "src/new.rs"), &MOD_KIND);
        assert_eq!(batch.paths, ["src/a.rs", "src/gone.rs", "src/new.rs"]);
        assert_eq!(batch.created, ["src/new.rs"]);
        assert_eq!(batch.deleted, ["src/gone.rs"]);
        assert!(!batch.truncated);
    }

    #[test]
    fn a_real_watch_reports_a_debounced_batch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        // The subfolder exists before the watch starts: inotify only covers a directory
        // created under a live watch once `notify` has registered it, which happens
        // asynchronously, so a file written into a brand-new folder can slip past the
        // recursive watch on Linux. That gap is `notify`'s, not what this test checks.
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = FolderWatcher::new(
            &root,
            move |change| {
                let _ = tx.send(change);
            },
            |_| {},
        )
        .unwrap();
        // The OS watch is registered asynchronously on some platforms; give it a moment.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.path().join("src").join("main.rs"), b"fn main() {}").unwrap();
        std::fs::write(dir.path().join("README.md"), b"#").unwrap();

        // The two writes usually coalesce into one debounced batch, but the OS's event
        // stream decides the boundaries — FSEvents most often splits the directory-level
        // event for `src` into an earlier batch of its own. The platform-independent
        // contract is that both files are reported, repo-relative, and never flagged as
        // git changes; collect batches until both have been seen, under the same 5 s
        // budget the one-batch form allowed.
        let mut seen: Vec<String> = Vec::new();
        let mut git_changed = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(seen.iter().any(|p| p == "src/main.rs") && seen.iter().any(|p| p == "README.md")) {
            let batch = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| {
                    panic!("the written files are reported within 5 s, got {seen:?}")
                });
            seen.extend(batch.paths);
            git_changed |= batch.git_changed;
        }
        assert!(!git_changed);
        drop(watcher);
    }

    /// The macOS shape of the silent-watch bug: FSEvents reports canonical paths, so a
    /// folder reached through a symlink (`/tmp/…`, `/var/…`, an alias) once delivered
    /// nothing — every event stripped against a prefix the paths never carried. Watching
    /// through the link must still report, under the link's own spelling.
    #[cfg(unix)]
    #[test]
    fn a_watch_through_a_symlinked_root_still_reports() {
        let dir = tempfile::tempdir().unwrap();
        let link = tempfile::tempdir_in(dir.path().parent().unwrap()).unwrap();
        let link_path = link.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &link_path).unwrap();
        let root = link_path.display().to_string();
        let (tx, rx) = mpsc::channel();
        let watcher = FolderWatcher::new(
            &root,
            move |change| {
                let _ = tx.send(change);
            },
            |_| {},
        )
        .unwrap();
        // The OS watch is registered asynchronously on some platforms; give it a moment.
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.path().join("through-link.txt"), b"#").unwrap();

        let batch = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a change batch within 5 s");
        assert_eq!(batch.root, root);
        assert_eq!(batch.paths, ["through-link.txt"]);
        drop(watcher);
    }

    /// A sustained writer resets the 100 ms quiet window on every event; without a cap the
    /// batch would only flush when the writer stopped. The maximum window ends the burst
    /// while events are still arriving.
    #[test]
    fn a_sustained_writer_flushes_at_the_maximum_window() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // The raw events carry absolute paths under the root, the way the OS watch reports
        // them — a bare relative name folds into nothing.
        let watched = root.clone();
        let (raw_tx, raw_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (batch_tx, batch_rx) = mpsc::channel();
        let watcher = std::thread::spawn(move || {
            debounce_loop(
                &root,
                None,
                "sustained",
                &raw_rx,
                &stop_rx,
                None,
                // The production windows (DEBOUNCE, MAX_WINDOW) scale up for the test's
                // pace: against a 50 ms writer cadence the 100 ms quiet window expired on
                // the first scheduler hiccup CI load produces (a macOS runner once split
                // the burst at 121 ms), so the quiet window sits at 400 ms — the burst
                // only breaks if one scheduling stall exceeds 350 ms — and the cap at
                // 1 s keeps the whole test quick.
                Duration::from_millis(400),
                Duration::from_secs(1),
                move |batch| {
                    let _ = batch_tx.send(batch);
                },
            )
        });
        // One event every 50 ms for 3 s: each one resets the quiet window, so only the
        // maximum-window cap can end the burst.
        let writer = std::thread::spawn(move || {
            for i in 0..60 {
                let path = watched.join(format!("log{i}.txt"));
                if raw_tx.send((path, MOD_KIND)).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = Instant::now();
        let batch = batch_rx
            .recv_timeout(Duration::from_secs(4))
            .expect("the sustained burst flushed within the cap");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(800),
            "the burst broke and coalesced at the quiet window ({elapsed:?})"
        );
        // Without the cap the batch would land only after the writer stops (~3.05 s: the
        // last event plus one quiet window); the cap flushes near 1 s.
        assert!(
            elapsed <= Duration::from_millis(1_400),
            "the sustained burst flushed at the cap, not when the writer stopped ({elapsed:?})"
        );
        assert!(!batch.paths.is_empty());
        stop_tx.send(()).ok();
        let _ = watcher.join();
        let _ = writer.join();
    }

    #[test]
    fn the_status_cell_reports_running_then_the_first_failure_alone() {
        let cell = StatusCell::new("C:\\repo");
        // A watch that installed answers, with nothing to report.
        assert!(cell.snapshot().running);
        assert_eq!(cell.snapshot().error, None);
        // The first failure degrades; the repeats of a dead watch change nothing — the
        // caller pushes the event on the transition, not on every report.
        assert!(cell.mark_degraded("buffer overflow".into()));
        assert!(!cell.mark_degraded("again".into()));
        let status = cell.snapshot();
        assert!(!status.running);
        assert_eq!(status.error.as_deref(), Some("buffer overflow"));
    }

    #[test]
    fn a_prequeued_event_storm_still_flushes_at_max_window() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (raw_tx, raw_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (batch_tx, batch_rx) = mpsc::channel();
        // Pre-queue a dense storm of events so recv_timeout(Duration::ZERO) would always
        // return Ok if max_window were not checked explicitly before recv_timeout.
        for i in 0..5000 {
            raw_tx
                .send((root.join(format!("storm_{i}.txt")), MOD_KIND))
                .unwrap();
        }
        let watched = root.clone();
        let watcher = std::thread::spawn(move || {
            debounce_loop(
                &watched,
                None,
                "storm",
                &raw_rx,
                &stop_rx,
                None,
                Duration::from_millis(20),
                Duration::from_millis(50),
                move |batch| {
                    let _ = batch_tx.send(batch);
                },
            )
        });
        let batch = batch_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the prequeued storm flushed at max_window");
        assert!(batch.truncated || !batch.paths.is_empty());
        stop_tx.send(()).ok();
        drop(raw_tx);
        let _ = watcher.join();
    }
}
