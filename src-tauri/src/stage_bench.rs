//! Stage-by-stage timing of everything the app does between launch and a usable window, so
//! optimization effort lands on the slowest stage instead of guesses. Run with:
//! `cargo test --release stage_bench -- --ignored --nocapture`
#![cfg(test)]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ggs_fs::{cached_file_list, walk_files, FileListCache};
use ggs_git::runner::Git;

fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// The repository this crate lives in, as a stand-in for a freshly opened folder.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .unwrap()
}

/// The pre-optimization walk: a single-threaded depth-first pass, kept here as the baseline
/// `walk_files` is measured against.
fn serial_walk(root: &str, skipped: &[&str], cap: usize) -> Vec<String> {
    let root_path = PathBuf::from(root);
    let mut files = Vec::new();
    let mut pending = vec![root_path.clone()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                if !skipped.contains(&name.as_str()) {
                    pending.push(entry.path());
                }
            } else if kind.is_file() {
                if let Ok(relative) = entry.path().strip_prefix(&root_path) {
                    files.push(relative.to_string_lossy().replace('\\', "/"));
                    if files.len() >= cap {
                        return files;
                    }
                }
            }
        }
    }
    files
}

#[test]
#[ignore = "measurement, not an assertion: prints per-stage timings"]
fn stage_timings() {
    let root = repo_root();
    let root_str = root
        .display()
        .to_string()
        .trim_start_matches(r"\\?\")
        .to_string();
    println!("== stage timings on {root_str} ==");

    // list_dir of the root: the explorer's first paint waits on exactly this.
    let t = Instant::now();
    let entries = fs::read_dir(&root).unwrap().count();
    println!(
        "{:>28} {:>10.1} ms ({} entries)",
        "list_dir(root)",
        ms(t),
        entries
    );

    // The Quick Open walk: old serial baseline, new parallel walk (cold and OS-warm), cache hit.
    const SKIPPED: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        "out",
        "dist",
        ".svn",
        ".hg",
        "bower_components",
    ];
    let t = Instant::now();
    let serial = serial_walk(&root_str, SKIPPED, 20_000);
    println!(
        "{:>28} {:>10.1} ms ({} files)",
        "list_files(serial, cold)",
        ms(t),
        serial.len()
    );
    let t = Instant::now();
    let parallel = walk_files(&root_str);
    println!(
        "{:>28} {:>10.1} ms ({} files)",
        "list_files(parallel, warm)",
        ms(t),
        parallel.len()
    );
    let t = Instant::now();
    let _ = walk_files(&root_str);
    println!("{:>28} {:>10.1} ms", "list_files(parallel, warm2)", ms(t));
    let cache = FileListCache::default();
    let t = Instant::now();
    let _ = cached_file_list(&cache, &root_str, Duration::from_secs(5), walk_files);
    println!("{:>28} {:>10.1} ms", "list_files(cache miss)", ms(t));
    let t = Instant::now();
    let _ = cached_file_list(&cache, &root_str, Duration::from_secs(5), walk_files);
    println!("{:>28} {:>10.1} ms", "list_files(cache hit)", ms(t));

    // The SCM refresh and the status-bar branch: separate git subprocesses, as the commands run them.
    let git = Git::new(&root);
    for args in [
        vec!["status", "--porcelain", "--untracked-files=all"],
        vec!["rev-parse", "--short", "HEAD"],
        vec!["symbolic-ref", "--short", "-q", "HEAD"],
        vec![
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
        vec!["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    ] {
        let t = Instant::now();
        let _ = git.output(&args);
        println!("{:>28} {:>10.1} ms", format!("git {}", args[0]), ms(t));
    }

    // repo_head as the command runs it now: one `git status --porcelain=v2 --branch`.
    let t = Instant::now();
    let _ = git.output(&["status", "--porcelain=v2", "--branch"]);
    println!("{:>28} {:>10.1} ms", "repo_head(1x git)", ms(t));
}

#[test]
#[ignore = "Linux kernel stress benchmark against /tmp/linux-kernel"]
fn linux_kernel_bench() {
    use std::path::Path;
    use ggs_fs::DEFAULT_FILE_LIST_TTL;
    use ggs_index::compare::compare_roots;
    use ggs_index::fuzzy::fuzzy_hits;
    use ggs_index::search::{search_first_batch_ms, search_literal};
    use ggs_index::symbols::index::{classified_references_with_options, SymbolIndex};

    let root = PathBuf::from(
        std::env::var("GGS_BENCH_REPO").unwrap_or_else(|_| "/tmp/linux-kernel".to_string()),
    );
    if !root.is_dir() {
        panic!("Linux kernel repo not found at {}", root.display());
    }
    let root_str = root.display().to_string();
    println!("== Linux kernel stress benchmark on {root_str} ==");

    // 1. walk_files + FileListCache on full 97k-file Linux kernel
    let cache = FileListCache::default();
    let t = Instant::now();
    let files = cached_file_list(&cache, &root_str, DEFAULT_FILE_LIST_TTL, walk_files);
    println!("{:>34} {:>10.1} ms ({} files)", "walk_files (cold/miss)", ms(t), files.len());

    let t = Instant::now();
    let files_hit = cached_file_list(&cache, &root_str, DEFAULT_FILE_LIST_TTL, walk_files);
    println!("{:>34} {:>10.3} ms ({} files)", "walk_files (cache hit)", ms(t), files_hit.len());

    // 2. Quick Open fuzzy_hits on all 97k files (parallel Rayon + O(N) Top-K)
    for q in ["sched", "amdgpu_drv", "drivers/gpu/drm/amd"] {
        let t = Instant::now();
        let hits = fuzzy_hits(&files, q, 60);
        println!("{:>34} {:>10.1} ms ({} hits)", format!("fuzzy_hits({q})"), ms(t), hits.len());
    }

    // 3. Streaming workspace search on full 97k files (first batch latency + full scan)
    let first_ms = search_first_batch_ms(&files, &root_str, "start_kernel").unwrap();
    let t = Instant::now();
    let outcome = search_literal(&files, &root_str, "start_kernel").unwrap();
    let total_hits: usize = outcome.files.iter().map(|f| f.matches.len()).sum();
    println!(
        "{:>34} {:>10.1} ms (first_batch={:.1} ms, {} files, {} hits, scanned={}, trunc={})",
        "search_literal(start_kernel)",
        ms(t),
        first_ms,
        outcome.files.len(),
        total_hits,
        outcome.scanned,
        outcome.truncated
    );

    // 4. Folder compare on kernel/ subdir (parallel walk + streaming hash)
    let kernel_sub = root.join("kernel");
    let kernel_str = kernel_sub.display().to_string();
    if kernel_sub.is_dir() {
        let t = Instant::now();
        let diff = compare_roots(&kernel_str, &kernel_str, "", "").unwrap();
        println!(
            "{:>34} {:>10.1} ms ({} entries)",
            "compare_roots(kernel/ vs kernel/)",
            ms(t),
            diff.len()
        );
    }

    // 5. Parallel import_graph with PathIndex on kernel/ + mm/
    let subset: Vec<String> = files
        .iter()
        .filter(|f| f.starts_with("kernel/") || f.starts_with("mm/"))
        .cloned()
        .collect();
    let t = Instant::now();
    let ig = ggs_analysis::imports::import_graph(&root_str, &subset);
    println!(
        "{:>34} {:>10.1} ms ({} files -> {} edges, {} cycles)",
        "import_graph(kernel/+mm/)",
        ms(t),
        subset.len(),
        ig.edges.len(),
        ig.cycles.len()
    );

    // 6. SymbolIndex on kernel/ (using isolated temp home so /tmp/linux-kernel stays clean)
    let tmp_home = std::env::temp_dir().join("ggs-linux-bench-home");
    let _ = fs::remove_dir_all(&tmp_home);
    let _ = fs::create_dir_all(&tmp_home);
    let index = SymbolIndex::with_home(tmp_home.clone());
    let t = Instant::now();
    index.ensure_blocking(None, &kernel_str).unwrap();
    let status = index.status(&kernel_str);
    println!(
        "{:>34} {:>10.1} ms ({} files, {} symbols)",
        "SymbolIndex::build(kernel/)",
        ms(t),
        status.files,
        status.symbols
    );

    let t = Instant::now();
    let defs = index.lookup(&kernel_str, "schedule").unwrap_or_default();
    println!("{:>34} {:>10.3} ms ({} defs)", "SymbolIndex::lookup(schedule)", ms(t), defs.len());

    let t = Instant::now();
    let matched = index.matching(&kernel_str, "sched", 1_000).unwrap_or_default();
    println!("{:>34} {:>10.2} ms ({} syms)", "SymbolIndex::matching(sched,1k)", ms(t), matched.len());

    let t = Instant::now();
    let tree_capped = index.matching(&kernel_str, "", 50_000).unwrap_or_default();
    println!("{:>34} {:>10.2} ms ({} syms)", "symbol_tree capped(50k)", ms(t), tree_capped.len());

    let t = Instant::now();
    let refs = classified_references_with_options(&index, &kernel_str, "printk", false).unwrap_or_default();
    let ref_sites: usize = refs.iter().map(|g| g.matches.len()).sum();
    println!(
        "{:>34} {:>10.1} ms ({} files, {} sites)",
        "classified_refs(printk, bounded)",
        ms(t),
        refs.len(),
        ref_sites
    );
    let _ = fs::remove_dir_all(&tmp_home);

    // 7. Git status on full 97k-file Linux kernel repo
    let git = Git::new(Path::new(&root_str));
    let t = Instant::now();
    let _ = git.output(&["status", "--porcelain=v2", "--branch"]);
    println!("{:>34} {:>10.1} ms", "git status --porcelain=v2", ms(t));
}
