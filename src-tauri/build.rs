//! Build script: Tauri's code generation, the Windows common-controls manifest side by
//! side, then the compile-time seam check (docs/ggs-development-plan.md §3.7): the
//! engine crate (`git-graph-core`) is named by nothing under `src/` at all — it lives in
//! the git-graph-rs package as `git-graph.node`, hosted by whatever N-API runtime loads
//! it (ggs-node's own build script exports that surface since the restructure's P2-9).
//! Any module of the app that names the crate fails the build here, so the coupling
//! cannot quietly spread back into the app.

use std::fs;
use std::path::Path;

fn main() {
    // `--icons-only` (used by `cargo clippy` / `cargo test --workspace`) stages 0-byte
    // placeholder sidecars under `../target/studio/bundled/binaries/`. Letting
    // `tauri_build::build()` copy those placeholders into `target/studio/cargo/<profile>/`
    // overwrites the real Cargo-built `ggs-node` / `ggs-bash` / `ggs-config` binaries (or
    // races their linking), breaking integration tests that spawn the sidecars. Skip
    // `externalBin` copying while any staged sidecar is a 0-byte placeholder; real builds
    // replace them with non-empty binaries and trigger a rerun via `rerun-if-changed`.
    let target_triple = std::env::var("TARGET").unwrap_or_default();
    let is_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let exe_suffix = if is_windows { ".exe" } else { "" };
    let sidecars: &[&str] = if is_windows {
        &["ggs-node", "ggs-bash", "ggs-config"]
    } else {
        &["ggs-node", "ggs-config"]
    };
    let mut has_placeholder_sidecar = false;
    for name in sidecars {
        let staged = format!("../target/studio/bundled/binaries/{name}-{target_triple}{exe_suffix}");
        println!("cargo:rerun-if-changed={staged}");
        if fs::metadata(&staged).map(|m| m.len() == 0).unwrap_or(false) {
            has_placeholder_sidecar = true;
        }
    }
    if has_placeholder_sidecar && std::env::var_os("TAURI_CONFIG").is_none() {
        std::env::set_var("TAURI_CONFIG", r#"{"bundle":{"externalBin":[]}}"#);
    }

    tauri_build::build();
    // The dialog plugin's message dialogs import `TaskDialogIndirect` from
    // common-controls v6 — an export the System32 v5 comctl32.dll lacks, so a
    // manifest-less exe dies at load with STATUS_ENTRYPOINT_NOT_FOUND. The app's
    // binaries get v6 through tauri-build's own embedded manifest resource; the lib's
    // test exe does not, so the side-by-side dependency is spelled for every target
    // here and link.exe writes it as an EXTERNAL manifest beside the exes that lack an
    // embedded one (the loader prefers an embedded manifest, so the shipped app
    // binary is untouched).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' publicKeyToken='6595b64144ccf1df' language='*' processorArchitecture='*'"
        );
    }
    println!("cargo:rerun-if-changed=src");
    let mut violations = Vec::new();
    visit(Path::new("src"), &mut violations);
    if !violations.is_empty() {
        panic!(
            "the app's own sources under src/ may not name git-graph-core (nothing in this \
             tree links it — the engine ships inside the package as git-graph.node, hosted by \
             the extension's N-API runtime); found references in:\n  {}",
            violations.join("\n  ")
        );
    }
}

fn visit(dir: &Path, violations: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("readable src directory") {
        let entry = entry.expect("readable src entry");
        let path = entry.path();
        if path.is_dir() {
            visit(&path, violations);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let content = fs::read_to_string(&path).expect("readable source file");
        if content.contains("git_graph_core") {
            violations.push(path.display().to_string());
        }
    }
}
