//! ggs-ext (L1, module 12's engine): the extension store — `.vsix` packages installed
//! under an explicit store directory (`~/.ggs/extensions/{id}-{version}/`, resolved by
//! the app), their runtime `manifest.json` and the backend the install derives from the
//! package itself (`resolve_node_binaries`), the `ggs://` page-serving core with the
//! boot-script composition, the workspace-confined `ext_fs` and the pages' byte services,
//! the frame's code preload, the extension logs, and the Node environment facts.
//!
//! Allowed dependencies: ggs-base, ggs-proto, ggs-git, ggs-testkit (dev; plan §4.3 of
//! docs/architecture-restructure-plan.md). No tauri — the `#[tauri::command]` adapters,
//! the store-directory resolution (the app-data migration, the resource roots, the test
//! pin) and the `HostHooks` installation stay in the app's `cmd_ext.rs` /
//! `ext_process.rs`. Global mutable state: `process::SPAWN_ENV_SOURCES` and
//! `routing`'s routes/journal tables are process-unique (one extension host per
//! process — every app instance constructs its own `ExtHost`); `child`'s registry is
//! the one process-wide child table.
//!
//! Every engine function takes its store directory (or extensions home) explicitly —
//! `ExtStore::at(dir)` is a directory argument, not a singleton (the plan's P3-9).

pub mod child;
pub mod fsapi;
pub mod gallery;
pub mod loadcode;
pub mod log;
pub mod nodeenv;
pub mod page;
pub mod process;
pub mod routing;
pub mod store;
pub mod vsix;
pub mod webview;

// The test suites that moved with the engine, kept at the crate root so their original
// `use super::*` keeps meaning "the store's whole surface".
#[cfg(test)]
mod ext_asset_tests;
#[cfg(test)]
mod install_tests;
#[cfg(test)]
mod vsix_tests;
/// The git-returning scratch helpers for the byte services' tests — the same extension
/// ggs-git's own tests carry (its testkit_ext); duplicated here because the helpers
/// cannot live in ggs-testkit (a dev-dependency cycle would build two copies of a
/// domain crate).
#[cfg(test)]
pub(crate) mod test_git;

pub use fsapi::{
    confine_to_roots, ext_fs_core, ext_page_file_chunk_core, ext_page_revision_bytes_core,
    ExtFsEntry, ExtPageBytes,
};
pub use loadcode::{load_code_from, ExtCodeBundle};
pub use log::{append_bounded_log, append_host_log, host_log_path, log_extensions};
pub use nodeenv::{node_env, ExtNodeEnv};
pub use page::{compose_page, content_type, ext_not_found, serve_ext_asset_from, serve_workspace_asset};
pub use store::{
    bundled_offer, bundled_packages_in, bundled_vsix_packages_in, find_installed,
    host_platform_key, install_from_vsix_into, install_missing_bundled_in, installed_dir,
    list_installed, process_backed_ids, refresh_bundled_installs_in, repair_exec_bits,
    sweep_remnants, uninstall, BackendDecl, BUNDLED_FORMAT, BundledPackage, ExtInfo,
    ExtStoragePaths, StudioExtMeta, StudioManifest,
};
pub use vsix::{compare_versions, read_vsix_manifest, resolve_node_binaries, safe_join, VsixManifest};
pub use webview::{
    bootstrap_csrf_token, loopback_asset, parse_loopback_asset, webview_document,
    webview_document_with_assets, webview_document_with_workspace_assets,
};

pub use process::{
    add_spawn_env_source, find_node_host_script, find_node_runtime, instance_id, ExtHost,
    HostHooks, ProcessInfo, BACKEND_STATE_EVENT, HOST_REQUEST_EVENT, HOST_STATE_EVENT,
};

/// The real-Node host opt-in (`GGS_REAL_NODE=1`): it decides whether a plain VSIX with
/// the packers' engine layout derives its `.node` itself as the backend (a real Node
/// runtime loads it as the NAPI addon it is) — the install-time half of the policy the
/// app's `ext_process` applies when it spawns. The environment is the policy's single
/// source; this read is pure, no process knowledge.
pub fn real_node_allowed() -> bool {
    std::env::var("GGS_REAL_NODE")
        .map(|value| !value.is_empty() && value != "0")
        .unwrap_or(false)
}

/// Whether `node` extension backends should run on a real Node.js runtime (`node-host.cjs`)
/// instead of the bundled pure-Rust `ggs-node` (Boa) sidecar. `ggs-node` (Boa) is the
/// default host so the app never depends on a system Node installation. The choice is the
/// Settings dialog's `extensionHost` row (`~/.ggs/settings.json` — the same file the
/// terminal-shell spawn path reads, consulted fresh on every start so a flip applies to
/// newly started backends); the `GGS_REAL_NODE` / `GGS_USE_BOA` environment variables
/// override it for diagnosis, tests and CI. Where neither names a side, Boa serves.
pub fn prefer_real_node() -> bool {
    if let Ok(val) = std::env::var("GGS_USE_BOA") {
        if !val.is_empty() && val != "0" && !val.eq_ignore_ascii_case("false") {
            return false;
        }
    }
    if let Ok(val) = std::env::var("GGS_REAL_NODE") {
        if val == "0" || val.eq_ignore_ascii_case("false") {
            return false;
        }
        if !val.is_empty() {
            return true;
        }
    }
    settings_prefer_real_node()
}

/// The Settings dialog's `extensionHost: "node"` (`systemNode` is accepted as the same
/// pick): a real Node.js hosts `node` backends. Unset, unreadable or any other value
/// keeps the bundled Boa sidecar. A tiny read per backend start — the file is a few
/// hundred bytes and the spawn path is cold.
fn settings_prefer_real_node() -> bool {
    use std::path::PathBuf;
    let root = std::env::var("GGS_SETTINGS_DIR").ok().map(PathBuf::from).or_else(
        || {
            std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .ok()
                .map(|home| PathBuf::from(home).join(".ggs"))
        },
    );
    let Some(root) = root else {
        return false;
    };
    std::fs::read_to_string(root.join("settings.json"))
        .ok()
        .and_then(|text| real_node_of_settings_text(&text))
        .unwrap_or(false)
}

/// The pure half of [`settings_prefer_real_node`]: the `"extensionHost"` pick a settings
/// document names, `Some(true)` for a real Node. `None` — keep the bundled sidecar — for
/// anything the document does not name.
fn real_node_of_settings_text(text: &str) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    match value.get("extensionHost")?.as_str()? {
        "node" | "systemNode" => Some(true),
        "bundled" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod node_host_policy_tests {
    #[test]
    fn boa_is_the_default_node_host() {
        if std::env::var("GGS_REAL_NODE").is_err() && std::env::var("GGS_USE_BOA").is_err() {
            assert!(!super::prefer_real_node());
        }
    }

    #[test]
    fn the_settings_file_picks_the_real_node_host() {
        // The Settings dialog's row: only the `extensionHost` key speaks, and only its
        // two spellings answer — every other document keeps the bundled sidecar.
        assert_eq!(
            super::real_node_of_settings_text(r#"{"extensionHost": "node"}"#),
            Some(true)
        );
        assert_eq!(
            super::real_node_of_settings_text(r#"{"extensionHost": "systemNode"}"#),
            Some(true)
        );
        assert_eq!(
            super::real_node_of_settings_text(r#"{"extensionHost": "bundled"}"#),
            Some(false)
        );
        assert_eq!(
            super::real_node_of_settings_text(r#"{"theme": "dark-modern"}"#),
            None
        );
        assert_eq!(super::real_node_of_settings_text("not json"), None);
    }
}
