//! The per-root analysis index (module 17's state half): one `AnalysisIndex` owns the
//! built analyses. Nothing builds on a folder open (a large tree's analysis is the
//! heaviest thing the app holds): the first analysis command builds it on demand
//! (`ensure_blocking`, every core — the user is waiting), the explicit rebuild does the
//! same, watcher batches update a resident analysis file by file, and `release_idle`
//! drops one nobody has used for a while, so the memory goes back once the analysis is
//! done. The streaming report
//! runners (`run_metrics` / `run_dead_code` / `run_security`) push their rows in batches
//! with a cancellation generation — the search view's rhythm (plan §3.4): a first batch
//! lands fast, and a newer run retires the older one. Progress reaches the frontend
//! through the ggs-base push seams (`BatchSink` over the command channel, the
//! `studio://analysis-index` event over `EventSink`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use ggs_base::sink::BatchSink;

use crate::deadcode::DeadRow;
use crate::metrics::MetricRow;
use crate::security::{self, Finding};
use crate::AnalysisData;

/// The event the Analysis sidebar listens to; the payload is an [`AnalysisStatus`].
pub const ANALYSIS_INDEX_EVENT: &str = "studio://analysis-index";

/// Rows per streamed batch — small enough that the first batch lands in milliseconds,
/// large enough that the channel is not the bottleneck (the metrics report batches by
/// file, which lands the same rhythm).
pub(crate) const REPORT_BATCH: usize = 256;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AnalysisState {
    Empty,
    Building,
    Ready,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisStatus {
    pub state: AnalysisState,
    pub done: usize,
    pub total: usize,
    pub files: usize,
    pub symbols: usize,
    pub calls: usize,
}

impl AnalysisStatus {
    fn empty() -> AnalysisStatus {
        AnalysisStatus {
            state: AnalysisState::Empty,
            done: 0,
            total: 0,
            files: 0,
            symbols: 0,
            calls: 0,
        }
    }
}

/// What a rebuild pushes over its channel: progress batches, then exactly one `done`.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum AnalysisIndexEvent {
    Progress {
        done: usize,
        total: usize,
    },
    Done {
        files: usize,
        symbols: usize,
        calls: usize,
        cancelled: bool,
    },
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum MetricsEvent {
    Batch {
        rows: Vec<MetricRow>,
    },
    Done {
        files: usize,
        functions: usize,
        cancelled: bool,
    },
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum DeadCodeEvent {
    Batch { rows: Vec<DeadRow> },
    Done { found: usize, cancelled: bool },
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum SecurityEvent {
    Batch {
        findings: Vec<Finding>,
    },
    Done {
        files: usize,
        findings: usize,
        cancelled: bool,
    },
}

/// The per-root analyses plus their build state. The generation counter cancels a running
/// build or report the way the symbol index's does; `last_used` is what `release_idle`
/// ages an analysis by, and `ensure` serializes the on-demand builds so two commands
/// arriving together share one build instead of cancelling each other's.
pub struct AnalysisIndex {
    analyses: Mutex<HashMap<String, Arc<Mutex<AnalysisData>>>>,
    progress: Mutex<HashMap<String, AnalysisStatus>>,
    last_used: Mutex<HashMap<String, Instant>>,
    ensure: Mutex<()>,
    generation: AtomicU64,
}

impl Default for AnalysisIndex {
    fn default() -> Self {
        AnalysisIndex::new()
    }
}

impl AnalysisIndex {
    pub fn new() -> AnalysisIndex {
        AnalysisIndex {
            analyses: Mutex::new(HashMap::new()),
            progress: Mutex::new(HashMap::new()),
            last_used: Mutex::new(HashMap::new()),
            ensure: Mutex::new(()),
            generation: AtomicU64::new(0),
        }
    }

    /// Stop the running build or report (a folder switch or a newer run).
    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn status(&self, root: &str) -> AnalysisStatus {
        self.progress
            .lock()
            .unwrap()
            .get(root)
            .cloned()
            .unwrap_or_else(AnalysisStatus::empty)
    }

    fn note(&self, root: &str, status: AnalysisStatus) {
        self.progress
            .lock()
            .unwrap()
            .insert(root.to_owned(), status);
    }

    fn data(&self, root: &str) -> Option<Arc<Mutex<AnalysisData>>> {
        self.analyses.lock().unwrap().get(root).cloned()
    }

    /// Install a finished analysis only if `generation` is still current. Checking the
    /// generation under the `analyses` lock prevents a build that raced a folder switch
    /// (`cancel()` + `clear()`) from re-inserting stale data into a cleared map.
    fn install_if_current(
        &self,
        root: &str,
        data: AnalysisData,
        generation: u64,
    ) -> Option<AnalysisStatus> {
        let stats = ready_status(&data);
        let mut analyses = self.analyses.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) != generation {
            drop(analyses);
            drop(data);
            return None;
        }
        analyses.insert(root.to_owned(), Arc::new(Mutex::new(data)));
        self.note(root, stats.clone());
        self.touch(root);
        Some(stats)
    }

    /// Mark a root's analysis as used now: `release_idle` measures from here.
    fn touch(&self, root: &str) {
        self.last_used
            .lock()
            .unwrap()
            .insert(root.to_owned(), Instant::now());
    }

    /// Drop a root's analysis (the folder closed).
    pub fn remove(&self, root: &str) {
        let dropped = self.analyses.lock().unwrap().remove(root);
        self.progress.lock().unwrap().remove(root);
        self.last_used.lock().unwrap().remove(root);
        drop(dropped);
    }

    /// Drop every root's analysis (a folder switch: the old folder's analysis must not
    /// stay resident behind the new one).
    pub fn clear(&self) {
        let dropped: Vec<_> = self.analyses.lock().unwrap().drain().collect();
        self.progress.lock().unwrap().clear();
        self.last_used.lock().unwrap().clear();
        drop(dropped);
    }

    /// The analysis of a root, built now when none is resident — what every analysis
    /// command answers from. Concurrent callers wait for the one build in flight; a
    /// cancelled build (a folder switch) answers an error.
    pub fn ensure_blocking(
        &self,
        sink: Option<&dyn ggs_base::sink::EventSink>,
        root: &str,
    ) -> Result<Arc<Mutex<AnalysisData>>, String> {
        self.ensure_with_batches(sink, root, None)
    }

    /// The analysis of a root, built now when none is resident — and while a build runs,
    /// `during_build` sees every parsed batch (the streaming reports' hook: their per-file
    /// rows land while the index is still parsing, the click's first answer being rows
    /// instead of a spinner). A resident analysis answers without calling the hook; the
    /// hook's data is the build's partial (walk order, no derived tables — files and
    /// names only). Concurrent callers wait for the one build in flight; a cancelled
    /// build (a folder switch, a newer rebuild) answers an error.
    pub fn ensure_with_batches(
        &self,
        sink: Option<&dyn ggs_base::sink::EventSink>,
        root: &str,
        during_build: Option<&mut (dyn FnMut(&AnalysisData) + Send)>,
    ) -> Result<Arc<Mutex<AnalysisData>>, String> {
        if let Some(data) = self.analysis(root) {
            return Ok(data);
        }
        let _building = self
            .ensure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(data) = self.analysis(root) {
            return Ok(data);
        }
        self.build_on_blocking(sink, root, None, during_build, index_threads(false))?;
        self.analysis(root)
            .ok_or_else(|| "The code analysis was cancelled".to_owned())
    }

    /// Drop every analysis no one has used for `idle`, answering the released roots (their
    /// status is `Empty` again). One still held — a report streaming its rows — counts as
    /// used now, so a long report is never pulled from under itself and its idle time
    /// starts when it finishes. The analyses drop after the locks are released: tearing
    /// down a large one takes a while, and other roots' queries must not wait it out.
    pub fn release_idle(&self, idle: Duration) -> Vec<String> {
        let now = Instant::now();
        let mut dropped = Vec::new();
        let mut released = Vec::new();
        {
            let mut analyses = self.analyses.lock().unwrap();
            let mut last_used = self.last_used.lock().unwrap();
            let roots: Vec<String> = analyses.keys().cloned().collect();
            for root in roots {
                let in_use = analyses
                    .get(&root)
                    .is_some_and(|data| Arc::strong_count(data) > 1);
                let last = *last_used.entry(root.clone()).or_insert(now);
                if in_use {
                    last_used.insert(root.clone(), now);
                } else if now.duration_since(last) >= idle {
                    dropped.extend(analyses.remove(&root));
                    last_used.remove(&root);
                    released.push(root);
                }
            }
        }
        {
            let mut progress = self.progress.lock().unwrap();
            for root in &released {
                progress.remove(root);
            }
        }
        drop(dropped);
        released
    }

    /// An explicit rebuild (the sidebar's button, `analysis_rebuild`, the MCP start): the
    /// user or the script is waiting, so every core is fair game.
    pub fn build_blocking(
        &self,
        sink: Option<&dyn ggs_base::sink::EventSink>,
        root: &str,
        channel: Option<&mut dyn BatchSink<AnalysisIndexEvent>>,
    ) -> Result<AnalysisStatus, String> {
        self.build_on_blocking(sink, root, channel, None, index_threads(false))
    }

    fn build_on_blocking(
        &self,
        sink: Option<&dyn ggs_base::sink::EventSink>,
        root: &str,
        channel: Option<&mut dyn BatchSink<AnalysisIndexEvent>>,
        during_build: Option<&mut (dyn FnMut(&AnalysisData) + Send)>,
        threads: usize,
    ) -> Result<AnalysisStatus, String> {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let is_current = || self.generation.load(Ordering::SeqCst) == generation;
        // The report callback meets the &mut BatchSink through a Mutex (the symbol index's
        // bridge — the callback must stay Fn + Sync across rayon workers).
        let channel = channel.map(Mutex::new);
        let report = |done: usize, total: usize| {
            self.note(
                root,
                AnalysisStatus {
                    state: AnalysisState::Building,
                    done,
                    total,
                    files: 0,
                    symbols: 0,
                    calls: 0,
                },
            );
            if let Some(channel) = &channel {
                let _ = channel
                    .lock()
                    .unwrap()
                    .send(AnalysisIndexEvent::Progress { done, total });
            }
            if let Some(sink) = sink {
                if let Ok(payload) = serde_json::to_value(self.status(root)) {
                    sink.emit(ANALYSIS_INDEX_EVENT, payload);
                }
            }
        };
        let built = AnalysisData::build_streaming(root, threads, &report, &|| !is_current(), during_build);
        // A cancelled build leaves the previous analysis standing, like the symbol index —
        // and its STATUS too: the progress report left "Building N/M" on the note, and a
        // cancelled build never clears it (a report run bumps the same generation, so
        // "open a report while a rebuild streams" strands the stale counter forever).
        let data = match built {
            Some(data) => data,
            None => {
                if let Some(existing) = self.data(root) {
                    // The cancelled build's generation was retired, the installed
                    // analysis stands: restore its READY status over the stranded
                    // "Building N/M" note.
                    let status = existing.lock().map(|data| ready_status(&data));
                    if let Ok(status) = status {
                        self.note(root, status);
                    }
                } else {
                    self.note(root, AnalysisStatus::empty());
                }
                if let Some(sink) = sink {
                    if let Ok(payload) = serde_json::to_value(self.status(root)) {
                        sink.emit(ANALYSIS_INDEX_EVENT, payload);
                    }
                }
                if let Some(channel) = &channel {
                    let _ = channel.lock().unwrap().send(AnalysisIndexEvent::Done {
                        files: 0,
                        symbols: 0,
                        calls: 0,
                        cancelled: true,
                    });
                }
                return Err("cancelled".to_owned());
            }
        };
        let Some(stats) = self.install_if_current(root, data, generation) else {
            if let Some(channel) = &channel {
                let _ = channel.lock().unwrap().send(AnalysisIndexEvent::Done {
                    files: 0,
                    symbols: 0,
                    calls: 0,
                    cancelled: true,
                });
            }
            return Err("cancelled".to_owned());
        };
        if let Some(channel) = &channel {
            let _ = channel.lock().unwrap().send(AnalysisIndexEvent::Done {
                files: stats.files,
                symbols: stats.symbols,
                calls: stats.calls,
                cancelled: false,
            });
        }
        if let Some(sink) = sink {
            if let Ok(payload) = serde_json::to_value(self.status(root)) {
                sink.emit(ANALYSIS_INDEX_EVENT, payload);
            }
        }
        Ok(stats)
    }

    /// Apply a watcher batch to the root's analysis on a background thread.
    pub fn apply_changes(
        self: &Arc<Self>,
        sink: Option<Arc<dyn ggs_base::sink::EventSink>>,
        root: &str,
        paths: Vec<String>,
    ) {
        let index = Arc::clone(self);
        let root = root.to_owned();
        std::thread::spawn(move || {
            if !index.apply_changes_blocking(&root, &paths) {
                return;
            }
            if let Some(sink) = sink.as_deref() {
                if let Ok(payload) = serde_json::to_value(index.status(&root)) {
                    sink.emit(ANALYSIS_INDEX_EVENT, payload);
                }
            }
        });
    }

    /// Synchronously apply changed file paths to the resident analysis index.
    pub fn apply_changes_blocking(&self, root: &str, paths: &[String]) -> bool {
        let Some(data) = self.data(root) else {
            return false;
        };
        let status = {
            let mut guard = data.lock().unwrap();
            guard.apply_changes(paths);
            ready_status(&guard)
        };
        // Only publish the updated status if this exact analysis instance is still
        // resident (not removed by a concurrent `clear()`/`remove()`/`release_idle()`).
        let analyses = self.analyses.lock().unwrap();
        if analyses
            .get(root)
            .is_some_and(|current| Arc::ptr_eq(current, &data))
        {
            self.note(root, status);
            true
        } else {
            false
        }
    }

    /// The analysis of a root, when one is resident (counts as a use).
    pub fn analysis(&self, root: &str) -> Option<Arc<Mutex<AnalysisData>>> {
        let data = self.data(root)?;
        self.touch(root);
        Some(data)
    }

    /// Claim the next run generation for a streaming report: a newer report (or a build,
    /// or a folder switch) retires the caller at its next batch.
    fn begin_run(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_current_run(&self, run: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == run
    }
}

/// How many threads a build may take — the symbol index's budget, reached through its
/// public helper so the two indexes always agree.
fn index_threads(background: bool) -> usize {
    ggs_index::symbols::index::SymbolIndex::index_threads(background)
}

fn ready_status(data: &AnalysisData) -> AnalysisStatus {
    AnalysisStatus {
        state: AnalysisState::Ready,
        done: data.file_count(),
        total: data.file_count(),
        files: data.file_count(),
        symbols: data.symbol_count(),
        calls: data.call_count(),
    }
}

/* ---------- The streaming report runners ---------- */

/// Every function and method with its measured shape, streamed in batches. The batch
/// is a slice of files: the rows build under the lock, the big-code-analysis columns
/// enrich outside it (a re-read per report, the security scan's rhythm), and each
/// batch drops before the next — a large tree's whole row set never sits in memory.
pub fn run_metrics(
    index: &AnalysisIndex,
    data: &Arc<Mutex<AnalysisData>>,
    refs_of: &dyn Fn(&str) -> usize,
    sink: &mut dyn BatchSink<MetricsEvent>,
) {
    let run = index.begin_run();
    let mut start = 0usize;
    let mut processed = 0usize;
    let mut functions = 0usize;
    loop {
        if !index.is_current_run(run) {
            let _ = sink.send(MetricsEvent::Done {
                files: 0,
                functions: 0,
                cancelled: true,
            });
            return;
        }
        // Rows for this batch of files under the lock (the index already measured the
        // shape); the enrichment parses outside it, so the analysis keeps serving queries.
        // Re-check `data.files().len()` under the lock on every batch so a concurrent
        // `apply_changes` deleting files never panics on an out-of-bounds slice.
        let (rows, batch_len, done) = {
            let data = data.lock().unwrap();
            let files = data.files();
            if start >= files.len() {
                (Vec::new(), 0, true)
            } else {
                let end = (start + REPORT_BATCH).min(files.len());
                let rows = crate::metrics::rows_for_files(&data, &files[start..end], refs_of);
                (rows, end - start, end >= files.len())
            }
        };
        if batch_len == 0 {
            break;
        }
        processed += batch_len;
        functions += rows.len();
        let _ = sink.send(MetricsEvent::Batch { rows });
        start += batch_len;
        if done {
            break;
        }
    }
    let _ = sink.send(MetricsEvent::Done {
        files: processed,
        functions,
        cancelled: false,
    });
}

/// Declarations no call site in the workspace spells, streamed in batches — the rule
/// read straight off the project volumes' snapshot (`deadcode::dead_rows_streaming`):
/// no Code Analysis engine behind the report, the volumes' own catalogue and
/// occurrence lists answering, the masked token walk confirming. Each batch crosses
/// as it fills.
pub fn run_dead_code(
    index: &AnalysisIndex,
    root: &str,
    catalogue: &crate::deadcode::DeadCatalogue,
    include_exported: bool,
    sink: &mut dyn BatchSink<DeadCodeEvent>,
) {
    let run = index.begin_run();
    let is_current = || index.is_current_run(run);
    let mut batch: Vec<DeadRow> = Vec::with_capacity(REPORT_BATCH);
    let found = crate::deadcode::dead_rows_streaming(
        root,
        catalogue,
        include_exported,
        &is_current,
        |row| {
            if batch.len() >= REPORT_BATCH {
                let _ = sink.send(DeadCodeEvent::Batch {
                    rows: std::mem::take(&mut batch),
                });
            }
            batch.push(row);
        },
    );
    if !is_current() {
        let _ = sink.send(DeadCodeEvent::Done {
            found: 0,
            cancelled: true,
        });
        return;
    }
    if !batch.is_empty() {
        let _ = sink.send(DeadCodeEvent::Batch { rows: batch });
    }
    let _ = sink.send(DeadCodeEvent::Done {
        found,
        cancelled: false,
    });
}

/// The rule-based security scan (secrets, dangerous and weak-crypto APIs), streamed in
/// batches over the snapshot's file list. Pattern rules and call rules both read the
/// file's text — one read per file, a report run, never the engine.
pub fn run_security(
    index: &AnalysisIndex,
    root: &str,
    files: &[String],
    sink: &mut dyn BatchSink<SecurityEvent>,
) {
    let run = index.begin_run();
    let mut scanned = 0usize;
    let mut total = 0usize;
    for batch in files.chunks(REPORT_BATCH) {
        if !index.is_current_run(run) {
            let _ = sink.send(SecurityEvent::Done {
                files: 0,
                findings: 0,
                cancelled: true,
            });
            return;
        }
        let (done, found) = security_scan_files(root, batch, sink);
        scanned += done;
        total += found;
    }
    let _ = sink.send(SecurityEvent::Done {
        files: scanned,
        findings: total,
        cancelled: false,
    });
}

/// Scan a slice of the store's files (each re-read — the rules need the raw text),
/// sending every file's findings as its own batch; answers (files scanned, findings).
/// Secrets are usually ASCII: a non-UTF-8 file decodes lossily and stays scannable,
/// instead of silently dropping out of the scan whole.
pub fn security_scan_files(
    root: &str,
    files: &[String],
    sink: &mut dyn BatchSink<SecurityEvent>,
) -> (usize, usize) {
    use rayon::prelude::*;
    let results: Vec<(bool, Vec<Finding>)> = files
        .par_iter()
        .map(|path| {
            let Ok(bytes) = std::fs::read(std::path::Path::new(root).join(path)) else {
                return (false, Vec::new());
            };
            let text = String::from_utf8_lossy(&bytes);
            let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            (true, security::scan_file(path, ext, &text))
        })
        .collect();
    let mut scanned = 0usize;
    let mut found = 0usize;
    for (ok, findings) in results {
        if !ok {
            continue;
        }
        scanned += 1;
        found += findings.len();
        if !findings.is_empty() {
            let _ = sink.send(SecurityEvent::Batch { findings });
        }
    }
    (scanned, found)
}

#[cfg(test)]
mod tests {
    use ggs_index::symbols::store::SymbolStore;
    use super::*;

    fn write(root: &std::path::Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap_or(root)).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn seeded() -> (tempfile::TempDir, Arc<AnalysisIndex>, String) {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.rs", "pub fn start() -> u32 { middle() + helper() }\nfn middle() -> u32 { helper() }\nfn helper() -> u32 { 7 }\nfn orphan() -> u32 { 0 }\n");
        let index = Arc::new(AnalysisIndex::new());
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        (dir, index, root)
    }

    #[test]
    fn build_publishes_status_and_serves_queries() {
        let (_dir, index, root) = seeded();
        let status = index.status(&root);
        assert_eq!(status.state, AnalysisState::Ready);
        assert_eq!(status.files, 1);
        assert_eq!(status.symbols, 4);
        assert_eq!(status.calls, 3);

        let data = index.analysis(&root).unwrap();
        let graph = data
            .lock()
            .unwrap()
            .call_graph("helper", None, crate::Direction::Callers, 2);
        // helper is called by middle (direct) and start (through middle, depth 2).
        assert_eq!(graph.nodes.len(), 3);
        let names: Vec<&str> = graph.nodes.iter().map(|n| n.name.as_str()).collect();
        assert!(
            names.contains(&"start") && names.contains(&"middle"),
            "{names:?}"
        );

        // The whole seed sits in one file, so the store-backed module overview has no
        // cross-file edge — the pipeline reads the volumes, never the engine.
        let store = ggs_index::symbols::store::SymbolStore::build(&root, 4, &|_, _| {}, &|| false)
            .unwrap();
        let facts = store.dependency_facts();
        let overview = crate::modules::module_overview(&facts, None, 0, &[]);
        assert!(overview.edges.is_empty());
        assert!(!overview.nodes.is_empty());

        index.remove(&root);
        assert_eq!(index.status(&root).state, AnalysisState::Empty);
    }

    #[test]
    fn ensure_builds_on_demand_and_reuses_the_resident_analysis() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "a.rs",
            "fn helper() -> u32 { 7 }\nfn user() { helper(); }\n",
        );
        let index = AnalysisIndex::new();
        let root = dir.path().display().to_string();
        assert_eq!(index.status(&root).state, AnalysisState::Empty);
        assert!(
            index.analysis(&root).is_none(),
            "nothing is built before a use"
        );

        let first = index.ensure_blocking(None, &root).unwrap();
        assert_eq!(index.status(&root).state, AnalysisState::Ready);
        let second = index.ensure_blocking(None, &root).unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "a resident analysis is not rebuilt"
        );
    }

    #[test]
    fn the_streaming_build_feeds_the_report_hook_per_batch() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..300 {
            write(
                dir.path(),
                &format!("f{i:03}.rs"),
                "fn one() -> u32 { 0 }\nfn two() -> u32 { one() }\n",
            );
        }
        let index = AnalysisIndex::new();
        let root = dir.path().display().to_string();
        let mut seen: Vec<usize> = Vec::new();
        let mut hooked_symbols = 0usize;
        let mut hook = |data: &AnalysisData| {
            seen.push(data.file_count());
            // Each call carries the accumulated partial (its derived tables absent —
            // `symbol_count` derives), so the last snapshot is the whole tree's count.
            hooked_symbols = data.files().iter().map(|f| f.symbols.len()).sum::<usize>();
        };
        index.ensure_with_batches(None, &root, Some(&mut hook)).unwrap();
        // 300 files parse as 256 + 44: the hook sees every batch's growth, so a report
        // riding it answers after the FIRST batch — the click's first rows are one parse
        // batch away, not the whole tree away.
        assert_eq!(seen, vec![256, 300], "{seen:?}");
        assert_eq!(hooked_symbols, 600);
        // The finished build is installed and serves like any other.
        assert_eq!(index.status(&root).state, AnalysisState::Ready);
        let data = index.analysis(&root).unwrap();
        assert_eq!(data.lock().unwrap().lookup("one").len(), 300);
    }

    #[test]
    fn a_resident_analysis_never_calls_the_streaming_hook() {
        let (_dir, index, root) = seeded();
        let mut calls = 0usize;
        index
            .ensure_with_batches(None, &root, Some(&mut |_| calls += 1))
            .unwrap();
        assert_eq!(calls, 0, "a resident analysis answers without the hook");
    }

    #[test]
    fn the_streaming_hook_answers_what_the_resident_report_answers() {
        use ggs_base::sink::VecSink;
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "a.rs",
            "pub fn start() -> u32 { helper() }\nfn helper() -> u32 { 7 }\n",
        );
        write(dir.path(), "b.rs", "fn lonely() -> u32 { 0 }\n");
        let index = Arc::new(AnalysisIndex::new());
        let root = dir.path().display().to_string();
        let refs = |_: &str| 3usize;

        // The cold path: every batch's rows stream through the hook. Metrics is the
        // one report still riding the build — dead code and security read the project
        // volumes' store instead (see the test below).
        let mut streamed_rows: Vec<MetricRow> = Vec::new();
        let mut streamed_functions = 0usize;
        let mut consumed = 0usize;
        {
            let mut hook = |data: &AnalysisData| {
                let files = data.files();
                if files.len() > consumed {
                    let rows = crate::metrics::rows_for_files(data, &files[consumed..], &refs);
                    streamed_functions += rows.len();
                    streamed_rows.extend(rows);
                    consumed = files.len();
                }
            };
            index.ensure_with_batches(None, &root, Some(&mut hook)).unwrap();
        }

        // The resident path over the same corpus: the ordinary whole-report run.
        let data = index.analysis(&root).unwrap();
        let mut whole = VecSink(Vec::new());
        run_metrics(&index, &data, &refs, &mut whole);
        let mut resident_rows: Vec<MetricRow> = whole
            .0
            .iter()
            .flat_map(|event| match event {
                MetricsEvent::Batch { rows } => rows.clone(),
                _ => Vec::new(),
            })
            .collect();
        let mut resident_functions = 0usize;
        for event in &whole.0 {
            if let MetricsEvent::Done { functions, .. } = event {
                resident_functions = *functions;
            }
        }

        // The rows a streaming page showed mid-build are exactly the resident rows —
        // path, name and line identify them; the count the Done carries agrees too.
        let key = |row: &MetricRow| (row.path.clone(), row.name.clone(), row.line);
        streamed_rows.sort_by_key(|row| key(row));
        resident_rows.sort_by_key(|row| key(row));
        assert_eq!(streamed_rows, resident_rows);
        assert_eq!(streamed_functions, resident_functions);
        assert!(streamed_functions >= 3);
    }

    #[test]
    fn the_store_reports_answer_without_the_engine() {
        use ggs_base::sink::VecSink;
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "a.rs",
            "pub fn start() -> u32 { helper() }\nfn helper() -> u32 { 7 }\nfn lonely() -> u32 { 0 }\n",
        );
        write(
            dir.path(),
            "b.py",
            "API_KEY = 'super-secret-value-123'\ndef run(cmd):\n    import os\n    os.system(cmd)\n",
        );
        let index = AnalysisIndex::new();
        let root = dir.path().display().to_string();
        let store = SymbolStore::build(&root, 4, &|_, _| {}, &|| false).unwrap();

        // Dead code over the store: lonely is the only uncalled declaration, and no
        // analysis engine ever had to build for the answer.
        let catalogue = crate::deadcode::dead_catalogue(&store);
        let mut dead = VecSink(Vec::new());
        run_dead_code(&index, &root, &catalogue, false, &mut dead);
        let mut rows = Vec::new();
        let mut found = None;
        for event in &dead.0 {
            match event {
                DeadCodeEvent::Batch { rows: batch } => rows.extend(batch.clone()),
                DeadCodeEvent::Done { found: total, .. } => found = Some(*total),
            }
        }
        assert_eq!(found, Some(1));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "lonely");

        // Security over the store's file table: the secret pattern and the os.system
        // call rule both land, the scanner reading the masked call sites.
        let files: Vec<String> = store
            .files_with_counts()
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        let mut security = VecSink(Vec::new());
        run_security(&index, &root, &files, &mut security);
        let mut findings = Vec::new();
        for event in &security.0 {
            if let SecurityEvent::Batch { findings: batch } = event {
                findings.extend(batch.clone());
            }
        }
        let rules: Vec<&str> = findings.iter().map(|f| f.rule_id.as_str()).collect();
        assert!(rules.contains(&"SEC-003"), "{rules:?}");
        assert!(rules.contains(&"DANG-004"), "{rules:?}");
    }

    #[test]
    fn concurrent_ensures_share_one_build() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..200 {
            write(
                dir.path(),
                &format!("f{i:03}.rs"),
                "fn f() -> u32 { g() }\nfn g() -> u32 { 0 }\n",
            );
        }
        let index = Arc::new(AnalysisIndex::new());
        let root = dir.path().display().to_string();
        let callers: Vec<_> = (0..4)
            .map(|_| {
                let index = Arc::clone(&index);
                let root = root.clone();
                std::thread::spawn(move || index.ensure_blocking(None, &root))
            })
            .collect();
        let built: Vec<_> = callers
            .into_iter()
            .map(|caller| {
                caller
                    .join()
                    .unwrap()
                    .expect("no caller is cancelled by another")
            })
            .collect();
        assert!(built.windows(2).all(|pair| Arc::ptr_eq(&pair[0], &pair[1])));
    }

    #[test]
    fn release_idle_drops_an_unused_analysis_but_never_one_in_use() {
        let (_dir, index, root) = seeded();
        // Held by a running report: not released, however long it has been idle.
        let held = index.analysis(&root).unwrap();
        assert!(index.release_idle(Duration::ZERO).is_empty());
        assert!(index.analysis(&root).is_some());
        drop(held);

        // Used just now: a long idle window keeps it.
        assert!(index.release_idle(Duration::from_secs(3600)).is_empty());

        // Idle past the window: released, status back to Empty, memory gone.
        let weak = Arc::downgrade(&index.analysis(&root).unwrap());
        assert_eq!(index.release_idle(Duration::ZERO), vec![root.clone()]);
        assert!(weak.upgrade().is_none(), "the analysis data was dropped");
        assert_eq!(index.status(&root).state, AnalysisState::Empty);

        // The next use builds it again.
        index.ensure_blocking(None, &root).unwrap();
        assert_eq!(index.status(&root).state, AnalysisState::Ready);
    }

    #[test]
    fn clear_drops_every_root() {
        let (_dir, index, root) = seeded();
        index.clear();
        assert!(index.analysis(&root).is_none());
        assert_eq!(index.status(&root).state, AnalysisState::Empty);
    }

    #[test]
    fn watcher_batches_reach_the_analysis() {
        let (dir, index, root) = seeded();
        write(dir.path(), "b.rs", "fn extra() { helper(); }\n");
        index.apply_changes(None, &root, vec!["b.rs".to_owned()]);
        let mut landed = false;
        for _ in 0..100 {
            let data = index.analysis(&root).unwrap();
            if data.lock().unwrap().lookup("extra").len() == 1 {
                landed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(landed, "the watcher batch reached the analysis");
    }

    #[test]
    fn a_cancelled_build_keeps_the_ready_analysis() {
        let (_dir, index, root) = seeded();
        let big = tempfile::tempdir().unwrap();
        for i in 0..1500 {
            write(
                big.path(),
                &format!("f{i:04}.rs"),
                "fn big() -> u32 { 0 }\n",
            );
        }
        let big_root = big.path().display().to_string();
        let builder = {
            let index = Arc::clone(&index);
            std::thread::spawn(move || index.build_blocking(None, &big_root, None))
        };
        std::thread::sleep(std::time::Duration::from_millis(5));
        index.cancel();
        let _ = builder.join().unwrap();
        // Whichever way the big build ended, the seeded root's analysis still serves.
        let data = index.analysis(&root).unwrap();
        assert_eq!(data.lock().unwrap().lookup("helper").len(), 1);
    }

    #[test]
    fn the_report_runners_stream_batches_through_a_sink() {
        use ggs_base::sink::VecSink;
        let (_dir, index, root) = seeded();
        let data = index.analysis(&root).unwrap();

        let mut metrics_sink = VecSink(Vec::new());
        run_metrics(&index, &data, &|_| 0, &mut metrics_sink);
        assert!(metrics_sink.0.len() >= 2);
        assert!(matches!(
            metrics_sink.0.last(),
            Some(MetricsEvent::Done { cancelled: false, .. })
        ));

        // The dead code and security runners read the project volumes' snapshot: the
        // catalogue under the store's lock, the file list beside it.
        let store = SymbolStore::build(&root, 4, &|_, _| {}, &|| false).unwrap();
        let catalogue = crate::deadcode::dead_catalogue(&store);
        let files: Vec<String> = store
            .files_with_counts()
            .into_iter()
            .map(|(path, _)| path)
            .collect();

        let mut dead_sink = VecSink(Vec::new());
        run_dead_code(&index, &root, &catalogue, false, &mut dead_sink);
        assert!(matches!(
            dead_sink.0.last(),
            Some(DeadCodeEvent::Done { .. })
        ));

        let mut security_sink = VecSink(Vec::new());
        run_security(&index, &root, &files, &mut security_sink);
        assert!(matches!(
            security_sink.0.last(),
            Some(SecurityEvent::Done { .. })
        ));
    }

    #[test]
    fn a_non_utf8_file_still_scans_for_secrets() {
        use ggs_base::sink::VecSink;
        let dir = tempfile::tempdir().unwrap();
        // GBK bytes for the text "Chinese comment" — invalid as UTF-8, so the old
        // read_to_string skipped
        // the file whole and the ASCII secret inside it never reached the scanner. Lossy
        // decoding keeps the ASCII line, and SEC-003 must report it.
        let mut gbk = vec![0xD6, 0xD0, 0xCE, 0xC4, 0xD7, 0xA2, 0xCA, 0xCD, b'\n'];
        gbk.extend_from_slice(b"API_KEY = 'super-secret-value-123'\n");
        std::fs::write(dir.path().join("secret.rs"), &gbk).unwrap();
        let index = Arc::new(AnalysisIndex::new());
        let root = dir.path().display().to_string();
        index.build_blocking(None, &root, None).unwrap();
        let data = index.analysis(&root).unwrap();
        assert_eq!(data.lock().unwrap().files().len(), 1, "the file is counted");

        // The scan reads the volumes' file table widened by the tree walk (the store's
        // decoder refuses the GBK file; the scan reads it lossily and finds the secret).
        let store = SymbolStore::build(&root, 4, &|_, _| {}, &|| false).unwrap();
        let files = crate::AnalysisData::report_files(
            &root,
            store
                .files_with_counts()
                .into_iter()
                .map(|(path, _)| path)
                .collect(),
        );
        let mut sink = VecSink(Vec::new());
        run_security(&index, &root, &files, &mut sink);
        let findings: Vec<_> = sink
            .0
            .iter()
            .flat_map(|event| match event {
                SecurityEvent::Batch { findings } => findings.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert!(
            findings.iter().any(|f| f.rule_id == "SEC-003"),
            "{findings:?}"
        );
    }
}
