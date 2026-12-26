//! Cross-platform OS-level extension sandbox configuration, command/PATH allowlist
//! resolution, Global Sandbox directory confinement, and plugin binary wrapping.
//!
//! Invokes the standalone GPL-3.0 `ggs.sandbox` plugin binary (`hanafubuki-agent-sandbox`)
//! as an external subprocess so the MIT-licensed GGS core remains cleanly decoupled.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Network access policy enforced inside the OS sandbox.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxNetworkMode {
    /// Full network access (both external internet and internal/LAN).
    #[default]
    All,
    /// External internet only (blocks loopback, RFC1918 private LAN, CGNAT, link-local, ULA).
    External,
    /// Internal/LAN only (allows loopback & private LAN ranges, blocks public internet).
    Internal,
    /// No network access at all.
    None,
}

impl SandboxNetworkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::External => "external",
            Self::Internal => "internal",
            Self::None => "none",
        }
    }

    pub fn allows_any_network(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Remote path visibility policy for `ggs-remote` sessions.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RemotePathScope {
    /// Remote sessions may only view/access paths allowed by the sandbox.
    #[default]
    SandboxOnly,
    /// Remote sessions may view/access all paths on this machine.
    All,
}

impl RemotePathScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SandboxOnly => "sandbox-only",
            Self::All => "all",
        }
    }
}

/// Policy settings stored in `~/.ggs/sandbox/config.json` (shared by the `ggs.sandbox`
/// extension, the Sandbox sidebar, and local extension process wrapping).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SandboxPluginConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_local_mode")]
    pub local_mode: String,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub readable_paths: Vec<String>,
    /// Folders explicitly opted into OS sandboxing when `global_sandbox` is disabled.
    /// When `global_sandbox` is enabled, all currently open workspace roots are
    /// automatically sandboxed (tracked separately in runtime workspace roots, never
    /// auto-added to user-managed `allowed_paths`); when `global_sandbox` is off,
    /// opening a folder does NOT sandbox it until the user manually enables sandbox.
    #[serde(default)]
    pub sandboxed_folders: Vec<String>,
    /// System command names (e.g. `git`, `python3`, `cargo`) or executable paths granted
    /// read-only access inside the sandbox so those commands can execute directly.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Directories from system `PATH` (or custom executable directories) granted read-only
    /// access inside the sandbox.
    #[serde(default)]
    pub path_dirs: Vec<String>,
    /// Granular network access mode (`all`, `external`, `internal`, `none`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_mode: Option<SandboxNetworkMode>,
    /// Legacy boolean kept in sync with `network_mode` (`network_mode != None`).
    #[serde(default = "default_true")]
    pub network_access: bool,
    /// When enabled, GGS itself is confined to only access the currently open workspace
    /// directories plus user-manually-added `allowed_paths` (read/write) and
    /// `readable_paths` (read-only).
    #[serde(default)]
    pub global_sandbox: bool,
    /// Whether `ggs-remote` sessions are restricted to sandbox paths only (`sandbox-only`)
    /// or allowed to view all paths on this machine (`all`).
    #[serde(default)]
    pub remote_path_scope: RemotePathScope,
}

fn default_true() -> bool {
    true
}

fn default_local_mode() -> String {
    "plugin".to_owned()
}

impl SandboxPluginConfig {
    /// Resolve the effective network mode, migrating legacy `networkAccess: false` configs.
    pub fn effective_network_mode(&self) -> SandboxNetworkMode {
        match self.network_mode {
            Some(mode) => mode,
            None => {
                if self.network_access {
                    SandboxNetworkMode::All
                } else {
                    SandboxNetworkMode::None
                }
            }
        }
    }

    /// Normalize `network_mode` and legacy `network_access` so they always agree.
    pub fn normalize(&mut self) {
        let mode = self.effective_network_mode();
        self.network_mode = Some(mode);
        self.network_access = mode.allows_any_network();
    }

    /// Whether OS sandboxing is enabled for a specific workspace folder path.
    /// - When `global_sandbox` is ON: all opened folders are sandboxed.
    /// - When `global_sandbox` is OFF: only folders manually enabled in `sandboxed_folders`.
    pub fn is_folder_sandboxed(&self, folder: &str) -> bool {
        let trimmed = folder.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.global_sandbox {
            return true;
        }
        let target = lenient_canonical(Path::new(trimmed));
        self.sandboxed_folders.iter().any(|entry| {
            let e = entry.trim();
            if e.is_empty() {
                return false;
            }
            if e == trimmed {
                return true;
            }
            let root = lenient_canonical(Path::new(e));
            target == root || target.starts_with(&root)
        })
    }

    /// Whether OS sandbox wrapping should be applied for processes/terminals running in
    /// the given workspace roots.
    pub fn is_sandbox_active_for_roots(&self, workspace_roots: &[String]) -> bool {
        if !self.enabled || matches!(self.local_mode.as_str(), "off" | "full-access") {
            return false;
        }
        if self.global_sandbox {
            return true;
        }
        workspace_roots
            .iter()
            .any(|root| self.is_folder_sandboxed(root))
    }

    /// Collect all directories currently permitted by the sandbox policy (used for
    /// `remote_path_scope == SandboxOnly` filtering).
    pub fn all_sandbox_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in self
            .allowed_paths
            .iter()
            .chain(self.readable_paths.iter())
            .chain(self.sandboxed_folders.iter())
        {
            let trimmed = p.trim();
            if !trimmed.is_empty() && !out.iter().any(|e| e == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
        out
    }
}

impl Default for SandboxPluginConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            local_mode: default_local_mode(),
            allowed_paths: Vec::new(),
            readable_paths: Vec::new(),
            sandboxed_folders: Vec::new(),
            allowed_commands: Vec::new(),
            path_dirs: Vec::new(),
            network_mode: Some(SandboxNetworkMode::All),
            network_access: true,
            global_sandbox: false,
            remote_path_scope: RemotePathScope::SandboxOnly,
        }
    }
}

/// Directory storing sandbox configuration and state (`<ggs_home>/sandbox/`).
pub fn sandbox_config_dir(ggs_home: &Path) -> PathBuf {
    ggs_home.join("sandbox")
}

/// Canonical config file path (`<ggs_home>/sandbox/config.json`).
pub fn sandbox_config_path(ggs_home: &Path) -> PathBuf {
    sandbox_config_dir(ggs_home).join("config.json")
}

#[derive(Clone)]
struct CachedConfigEntry {
    stamp: Option<(std::time::SystemTime, u64)>,
    config: SandboxPluginConfig,
}

fn config_cache() -> &'static Mutex<HashMap<PathBuf, CachedConfigEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedConfigEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serializes read-modify-write and write operations on `config.json` so concurrent
/// updates (e.g. `ensure_sandbox_allowed_path` racing `write_sandbox_plugin_config`)
/// never lose each other's changes or poison the in-memory cache with stale reads.
fn config_io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn file_stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

/// Read `<ggs_home>/sandbox/config.json` (returning defaults if absent or invalid).
/// Uses a lightweight `(mtime, size)`-validated in-memory cache so hot-path filesystem
/// guards avoid repeated file reads and JSON parses.
pub fn read_sandbox_plugin_config(ggs_home: &Path) -> SandboxPluginConfig {
    let path = sandbox_config_path(ggs_home);
    let stamp = file_stamp(&path);
    {
        let cache = config_cache().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = cache.get(&path) {
            if hit.stamp == stamp {
                return hit.config.clone();
            }
        }
    }
    let cfg = if stamp.is_some() {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<SandboxPluginConfig>(&s).ok())
            .map(|mut c| {
                c.normalize();
                c
            })
            .unwrap_or_default()
    } else {
        SandboxPluginConfig::default()
    };
    // Re-check disk stamp before populating the cache so a slow read that raced a
    // concurrent write never overwrites the newer cached config.
    if file_stamp(&path) == stamp {
        config_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                path,
                CachedConfigEntry {
                    stamp,
                    config: cfg.clone(),
                },
            );
    }
    cfg
}

fn write_sandbox_plugin_config_locked(
    ggs_home: &Path,
    cfg: &SandboxPluginConfig,
) -> Result<(), String> {
    let mut normalized = cfg.clone();
    normalized.normalize();
    let dir = sandbox_config_dir(ggs_home);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create sandbox config dir {}: {e}", dir.display()))?;
    let path = sandbox_config_path(ggs_home);
    let payload = serde_json::to_string_pretty(&normalized)
        .map_err(|e| format!("serialize sandbox config: {e}"))?;
    ggs_base::fsx::atomic_write(&path, format!("{payload}\n").as_bytes())?;
    let stamp = file_stamp(&path);
    config_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(
            path,
            CachedConfigEntry {
                stamp,
                config: normalized,
            },
        );
    Ok(())
}

/// Persist `<ggs_home>/sandbox/config.json` atomically and refresh the in-memory cache.
pub fn write_sandbox_plugin_config(
    ggs_home: &Path,
    cfg: &SandboxPluginConfig,
) -> Result<(), String> {
    let _io = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());
    write_sandbox_plugin_config_locked(ggs_home, cfg)
}

/// Currently open local workspace roots tracked in-memory for the sandbox (kept strictly
/// separate from user-manually-added extra `allowed_paths`).
static CURRENT_WORKSPACE_ROOTS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

/// Currently open standalone file (File > Open File...), tracked in-memory so Global
/// Sandbox allows reading/saving it without polluting `allowed_paths`.
static CURRENT_SINGLE_FILE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn workspace_roots_slot() -> &'static Mutex<Vec<String>> {
    CURRENT_WORKSPACE_ROOTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn single_file_slot() -> &'static Mutex<Option<String>> {
    CURRENT_SINGLE_FILE.get_or_init(|| Mutex::new(None))
}

fn clean_unique_paths(roots: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in roots {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Update the active local workspace roots for sandbox wrapping and Global Sandbox
/// confinement. Returns `true` when the root set actually changed.
pub fn set_current_workspace_roots(roots: &[String]) -> bool {
    let cleaned = clean_unique_paths(roots);
    let mut guard = workspace_roots_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if *guard == cleaned {
        return false;
    }
    *guard = cleaned;
    true
}

/// Snapshot of the currently open local workspace roots.
pub fn current_workspace_roots() -> Vec<String> {
    workspace_roots_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Update the active standalone file path (File > Open File...). Returns `true` when changed.
pub fn set_current_single_file(path: Option<&str>) -> bool {
    let cleaned = path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut guard = single_file_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if *guard == cleaned {
        return false;
    }
    *guard = cleaned;
    true
}

/// Snapshot of the currently open standalone file path, if any.
pub fn current_single_file() -> Option<String> {
    single_file_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Ensure `path` is listed in `allowed_paths` inside `<ggs_home>/sandbox/config.json`.
/// Preserves all existing settings and returns `Ok(true)` if the path was newly added.
pub fn ensure_sandbox_allowed_path(ggs_home: &Path, path: &str) -> Result<bool, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let _io = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut cfg = read_sandbox_plugin_config(ggs_home);
    if cfg.allowed_paths.iter().any(|existing| existing == trimmed) {
        return Ok(false);
    }
    cfg.allowed_paths.push(trimmed.to_owned());
    write_sandbox_plugin_config_locked(ggs_home, &cfg)?;
    Ok(true)
}

fn push_unique_dir(out: &mut Vec<PathBuf>, dir: PathBuf) {
    if dir.is_dir() && !out.iter().any(|existing| existing == &dir) {
        out.push(dir);
    }
}

/// Collect existing executable search directories from `PATH` plus common platform CLI
/// directories (e.g. Homebrew on macOS GUI launches) so users can pick them in the UI
/// and command names resolve reliably. Cached per process for fast sandbox wrapping.
pub fn system_path_dirs() -> Vec<String> {
    static CACHE: OnceLock<Vec<String>> = OnceLock::new();
    CACHE.get_or_init(compute_system_path_dirs).clone()
}

fn compute_system_path_dirs() -> Vec<String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(raw_path) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&raw_path) {
            push_unique_dir(&mut dirs, p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        for extra in [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/local/sbin",
            "/opt/local/bin",
            "/usr/bin",
            "/bin",
        ] {
            push_unique_dir(&mut dirs, PathBuf::from(extra));
        }
    }
    #[cfg(target_os = "linux")]
    {
        for extra in [
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/home/linuxbrew/.linuxbrew/bin",
        ] {
            push_unique_dir(&mut dirs, PathBuf::from(extra));
        }
    }
    #[cfg(windows)]
    {
        for base_env in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(base_env) {
                push_unique_dir(&mut dirs, PathBuf::from(&base).join("Git").join("cmd"));
                push_unique_dir(&mut dirs, PathBuf::from(&base).join("Git").join("bin"));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        for rel in [".cargo/bin", ".local/bin"] {
            push_unique_dir(&mut dirs, home.join(rel));
        }
    }
    dirs.into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

fn is_broad_system_root(dir: &Path) -> bool {
    if dir.parent().is_none() {
        return true;
    }
    let s = dir.to_string_lossy();
    let trimmed = s.trim_end_matches(['/', '\\']);
    if matches!(
        trimmed,
        "" | "/"
            | "/usr"
            | "/usr/local"
            | "/opt"
            | "/Users"
            | "/home"
            | "/Library"
            | "/Applications"
            | "/System"
            | "/var"
            | "/private"
            | "/private/var"
    ) {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        if dir == home {
            return true;
        }
    }
    #[cfg(windows)]
    {
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(":\\program files")
            || lower.ends_with(":\\program files (x86)")
            || lower.ends_with(":\\windows")
            || lower.ends_with(":\\users")
        {
            return true;
        }
    }
    false
}

/// Companion read-only directories needed when allowing a `PATH` directory in the sandbox
/// (e.g. Homebrew symlinks inside `/opt/homebrew/bin` point into `/opt/homebrew/Cellar`,
/// rustup proxies in `~/.cargo/bin` read `~/.rustup`, and `~/.local/bin` symlinks point
/// into `~/.local/share` or `~/.local/pipx`).
pub fn expand_path_dir_ro_roots(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    push_unique_dir(&mut out, dir.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(dir) {
        push_unique_dir(&mut out, canon);
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let normalized = dir.to_string_lossy().replace('\\', "/");
        if normalized.ends_with("/.cargo/bin") {
            push_unique_dir(&mut out, home.join(".cargo"));
            push_unique_dir(&mut out, home.join(".rustup"));
        } else if normalized.ends_with("/.local/bin") {
            push_unique_dir(&mut out, home.join(".local").join("share"));
            push_unique_dir(&mut out, home.join(".local").join("pipx"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let s = dir.to_string_lossy();
        if s.starts_with("/opt/homebrew") {
            for extra in ["/opt/homebrew/Cellar", "/opt/homebrew/opt", "/opt/homebrew/lib"] {
                push_unique_dir(&mut out, PathBuf::from(extra));
            }
        } else if s.starts_with("/usr/local") {
            for extra in ["/usr/local/Cellar", "/usr/local/opt", "/usr/local/lib"] {
                push_unique_dir(&mut out, PathBuf::from(extra));
            }
        } else if s == "/usr/bin" {
            for extra in [
                "/Library/Developer/CommandLineTools",
                "/Applications/Xcode.app/Contents/Developer",
            ] {
                push_unique_dir(&mut out, PathBuf::from(extra));
            }
        }
    }
    out
}

/// Collect executable directories configured in `cfg.path_dirs` and parent directories of
/// `cfg.allowed_commands` so sandboxed terminals and child processes can resolve those
/// commands via `PATH` even when shell rc files (`~/.zshrc`) are outside the sandbox.
pub fn collect_sandbox_path_dirs(cfg: &SandboxPluginConfig) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for raw in &cfg.path_dirs {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            push_unique_dir(&mut dirs, PathBuf::from(trimmed));
        }
    }
    for cmd in &cfg.allowed_commands {
        let (exe, _) = resolve_sandbox_command(cmd);
        if let Some(exe_path) = exe {
            let dir = if exe_path.is_dir() {
                exe_path
            } else if let Some(parent) = exe_path.parent() {
                parent.to_path_buf()
            } else {
                continue;
            };
            push_unique_dir(&mut dirs, dir);
        }
    }
    dirs
}

/// Merge `extra_dirs` into an existing `PATH` value (appending any missing entries while
/// preserving existing order). Returns `None` when `extra_dirs` is empty.
pub fn merge_path_env(
    base: Option<&std::ffi::OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<std::ffi::OsString> {
    if extra_dirs.is_empty() {
        return None;
    }
    let mut combined: Vec<PathBuf> = base
        .map(std::env::split_paths)
        .map(|iter| iter.collect())
        .unwrap_or_default();
    let mut changed = false;
    for dir in extra_dirs {
        if !combined.iter().any(|existing| existing == dir) {
            combined.push(dir.clone());
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    std::env::join_paths(combined).ok()
}

/// Resolve a user-configured command name (e.g. `git`, `python3`, `rg`) or executable/dir
/// path into `(resolved_executable, read_only_dirs_to_grant)`. Cached in-memory to avoid
/// repeated PATH scans and symlink canonicalization on every child spawn.
pub fn resolve_sandbox_command(entry: &str) -> (Option<PathBuf>, Vec<PathBuf>) {
    type ResolvedCommandCache = HashMap<String, (Option<PathBuf>, Vec<PathBuf>)>;
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return (None, Vec::new());
    }
    static CACHE: OnceLock<Mutex<ResolvedCommandCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap_or_else(|p| p.into_inner()).get(trimmed) {
        return hit.clone();
    }
    let resolved = resolve_sandbox_command_uncached(trimmed);
    cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(trimmed.to_owned(), resolved.clone());
    resolved
}

fn resolve_sandbox_command_uncached(trimmed: &str) -> (Option<PathBuf>, Vec<PathBuf>) {
    let candidate = Path::new(trimmed);
    let has_sep = trimmed.contains('/') || trimmed.contains('\\');
    let resolved_exe: Option<PathBuf> = if has_sep || candidate.is_absolute() {
        if candidate.is_dir() {
            return (
                Some(candidate.to_path_buf()),
                expand_path_dir_ro_roots(candidate),
            );
        }
        if candidate.is_file() {
            Some(candidate.to_path_buf())
        } else {
            None
        }
    } else {
        find_command_in_path(trimmed)
    };

    let Some(exe) = resolved_exe else {
        return (None, Vec::new());
    };

    let mut dirs = Vec::new();
    if let Some(parent) = exe.parent() {
        push_unique_dir(&mut dirs, parent.to_path_buf());
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        {
            let parent_norm = parent.to_string_lossy().replace('\\', "/");
            if parent_norm.ends_with("/.cargo/bin") {
                push_unique_dir(&mut dirs, home.join(".rustup"));
            } else if parent_norm.ends_with("/.local/bin") {
                push_unique_dir(&mut dirs, home.join(".local").join("share"));
                push_unique_dir(&mut dirs, home.join(".local").join("pipx"));
            }
        }
        if let Some(prefix) = parent.parent() {
            let parent_name = parent
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(parent_name.as_str(), "bin" | "cmd" | "scripts")
                && !is_broad_system_root(prefix)
            {
                push_unique_dir(&mut dirs, prefix.to_path_buf());
            }
        }
    }

    if let Ok(canon) = std::fs::canonicalize(&exe) {
        if let Some(cparent) = canon.parent() {
            push_unique_dir(&mut dirs, cparent.to_path_buf());
            if let Some(cprefix) = cparent.parent() {
                let cname = cparent
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(cname.as_str(), "bin" | "cmd" | "scripts")
                    && !is_broad_system_root(cprefix)
                {
                    push_unique_dir(&mut dirs, cprefix.to_path_buf());
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let cs = canon.to_string_lossy();
            if cs.starts_with("/opt/homebrew") {
                for extra in ["/opt/homebrew/opt", "/opt/homebrew/lib"] {
                    push_unique_dir(&mut dirs, PathBuf::from(extra));
                }
            } else if cs.starts_with("/usr/local") {
                for extra in ["/usr/local/opt", "/usr/local/lib"] {
                    push_unique_dir(&mut dirs, PathBuf::from(extra));
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if exe.starts_with("/usr/bin") {
            for extra in [
                "/Library/Developer/CommandLineTools",
                "/Applications/Xcode.app/Contents/Developer",
            ] {
                push_unique_dir(&mut dirs, PathBuf::from(extra));
            }
            if let Some(dev_dir) = std::env::var_os("DEVELOPER_DIR") {
                push_unique_dir(&mut dirs, PathBuf::from(dev_dir));
            }
        }
    }

    (Some(exe), dirs)
}

fn find_command_in_path(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let exts: Vec<String> = {
        let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
        raw.split(';')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    };

    for dir_str in system_path_dirs() {
        let dir = Path::new(&dir_str);
        let direct = dir.join(name);
        if is_executable_file(&direct) {
            return Some(direct);
        }
        #[cfg(windows)]
        {
            for ext in &exts {
                let candidate = dir.join(format!("{name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Probe `<plugin_bin> status` (cached per binary `(path, mtime, size)`) to verify the OS
/// sandbox backend can actually be nested/created in this environment before wrapping child
/// processes. Keying by file stamp ensures plugin upgrades immediately invalidate stale cache.
pub fn sandbox_plugin_available(plugin_bin: &Path) -> bool {
    type AvailabilityCache = HashMap<PathBuf, (Option<(std::time::SystemTime, u64)>, bool)>;
    static CACHE: OnceLock<Mutex<AvailabilityCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let stamp = file_stamp(plugin_bin);
    if let Some((cached_stamp, available)) = cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(plugin_bin)
        .copied()
    {
        if cached_stamp == stamp && stamp.is_some() {
            return available;
        }
    }
    let mut cmd = Command::new(plugin_bin);
    cmd.arg("status")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let available = cmd
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
        .and_then(|val| val.get("available").and_then(Value::as_bool))
        .unwrap_or(false);
    if stamp.is_some() {
        cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(plugin_bin.to_path_buf(), (stamp, available));
    }
    available
}

/// Human-readable OS sandbox backend label for the Sandbox sidebar.
pub fn sandbox_backend_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS Seatbelt (hanafubuki-agent-sandbox)"
    } else if cfg!(target_os = "linux") {
        "Linux Landlock LSM (hanafubuki-agent-sandbox)"
    } else if cfg!(windows) {
        "Windows AppContainer / Job (hanafubuki-agent-sandbox)"
    } else {
        "OS Sandbox"
    }
}

/// Current VSIX platform tag matching `extensions-src/ggs-sandbox/build.mjs`.
pub fn current_platform_tag() -> &'static str {
    if cfg!(windows) {
        if cfg!(target_arch = "aarch64") {
            "win32-arm64"
        } else {
            "win32-x64"
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "darwin-arm64"
        } else {
            "darwin-x64"
        }
    } else if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

fn is_sandbox_ext_dir_name(name: &str) -> bool {
    name == "ggs.sandbox" || name.starts_with("ggs.sandbox-")
}

/// Return the installed sandbox extension id (`ggs.sandbox`).
pub fn installed_sandbox_plugin_id(ggs_home: &Path) -> Option<String> {
    let ext_dir = ggs_home.join("extensions");
    let entries = std::fs::read_dir(&ext_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        if p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_sandbox_ext_dir_name)
        {
            return Some("ggs.sandbox".to_owned());
        }
    }
    None
}

/// Whether the `sandbox` extension is installed under `<ggs_home>/extensions/`.
pub fn is_sandbox_plugin_installed(ggs_home: &Path) -> bool {
    installed_sandbox_plugin_id(ggs_home).is_some()
}

/// Locate the installed `ggs.sandbox` plugin binary under
/// `<ggs_home>/extensions/ggs.sandbox*/bin/<platform>/(ggs-sandbox|sandbox)(.exe)`.
pub fn find_installed_sandbox_plugin_bin(ggs_home: &Path) -> Option<PathBuf> {
    let ext_dir = ggs_home.join("extensions");
    let entries = std::fs::read_dir(&ext_dir).ok()?;
    let plat = current_platform_tag();
    let exe_names: &[&str] = if cfg!(windows) {
        &["ggs-sandbox.exe", "sandbox.exe"]
    } else {
        &["ggs-sandbox", "sandbox"]
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_sandbox_ext_dir_name)
        })
        .filter_map(|p| {
            let bin_dir = p.join("bin").join(plat);
            exe_names
                .iter()
                .map(|exe| bin_dir.join(exe))
                .find(|bin| bin.is_file())
        })
        .collect();
    matches.sort();
    matches.pop()
}

/// Lexically normalize `.` and `..` components without touching the filesystem.
fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve `path` leniently by lexically folding `.`/`..` first, then canonicalizing its
/// nearest existing ancestor and re-appending any non-existent normal trailing components
/// (prevents `..` traversal bypasses inside non-existent subpaths as well as symlink escapes).
fn lenient_canonical(path: &Path) -> PathBuf {
    let normalized = lexical_normalize(path);
    if let Ok(canon) = std::fs::canonicalize(&normalized) {
        return canon;
    }
    let mut cur = normalized;
    let mut tail = Vec::new();
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        if !cur.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&cur).unwrap_or(cur);
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

/// Return true when `path` is a materialized revision temp blob created by this
/// process (`<temp_dir>/git-graph-studio-hex-<pid>-<seq>/<file>`). Only read-only
/// access is ever permitted via this carve-out so HexCompareView can inspect binary
/// diffs while Global Sandbox is enabled.
fn is_own_studio_temp_blob(path: &Path) -> bool {
    use std::path::Component;
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    if path.file_name().is_none() {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(dir_name) = parent.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let prefix = format!("git-graph-studio-hex-{}-", std::process::id());
    if !dir_name.starts_with(&prefix) {
        return false;
    }
    let Some(grandparent) = parent.parent() else {
        return false;
    };
    let temp = std::env::temp_dir();
    if grandparent == temp {
        return true;
    }
    lenient_canonical(grandparent) == lenient_canonical(&temp)
}

/// Enforce Global Sandbox directory confinement when `global_sandbox` is enabled.
/// Returns `Ok(())` when global sandbox is off or `path` is inside the currently open
/// workspace, the currently open standalone file, a manually added allowed directory,
/// or (read-only) one of this process's own materialized hex-diff temp blobs.
pub fn check_global_sandbox_path(ggs_home: &Path, path: &Path, write: bool) -> Result<(), String> {
    let cfg = read_sandbox_plugin_config(ggs_home);
    if !cfg.global_sandbox {
        return Ok(());
    }
    let candidate = lenient_canonical(path);
    if !write && is_own_studio_temp_blob(&candidate) {
        return Ok(());
    }
    if let Some(single) = current_single_file() {
        let single_canon = lenient_canonical(Path::new(&single));
        if candidate == single_canon {
            return Ok(());
        }
    }
    let workspace_roots = current_workspace_roots();
    let mut allowed: Vec<&str> = workspace_roots
        .iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect();
    allowed.extend(
        cfg.allowed_paths
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty()),
    );
    if !write {
        allowed.extend(
            cfg.readable_paths
                .iter()
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty()),
        );
    }
    for dir in allowed {
        let root = lenient_canonical(Path::new(dir));
        if candidate == root || candidate.starts_with(&root) {
            return Ok(());
        }
    }
    Err(format!(
        "GLOBAL_SANDBOX_DENIED: 全局沙盒已开启，禁止访问允许目录之外的路径 ({})",
        path.display()
    ))
}

/// Wrap `binary` + `args` using the installed `ggs.sandbox` plugin binary
/// (`hanafubuki-agent-sandbox`) with the configured network mode (`all`, `external`,
/// `internal`, or `none`).
pub fn wrap_with_sandbox_plugin(
    plugin_bin: &Path,
    mode: &str,
    ro_paths: &[PathBuf],
    rw_paths: &[PathBuf],
    network_mode: SandboxNetworkMode,
    binary: &str,
    args: &[String],
) -> (String, Vec<String>) {
    let cache_dir = ggs_base::paths::ggs_home()
        .join("cache")
        .join("sandbox-policy");
    let mut out_args = vec![
        "run".to_owned(),
        "--mode".to_owned(),
        mode.to_owned(),
        "--cache-dir".to_owned(),
        cache_dir.to_string_lossy().into_owned(),
        "--network-mode".to_owned(),
        network_mode.as_str().to_owned(),
    ];
    for p in ro_paths {
        out_args.push("--ro".to_owned());
        out_args.push(p.to_string_lossy().into_owned());
    }
    for p in rw_paths {
        out_args.push("--rw".to_owned());
        out_args.push(p.to_string_lossy().into_owned());
    }
    out_args.push("--".to_owned());
    out_args.push(binary.to_owned());
    out_args.extend(args.iter().cloned());
    (plugin_bin.to_string_lossy().into_owned(), out_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    // `CURRENT_WORKSPACE_ROOTS` is process-wide and cargo runs tests on parallel
    // threads; every test whose confinement checks read or write it takes this lock,
    // or one test's roots answer another test's `check_global_sandbox_path`.
    static ROOTS_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn detects_installed_sandbox_plugin_by_canonical_name() {
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path();
        assert!(!is_sandbox_plugin_installed(ggs_home));
        assert_eq!(installed_sandbox_plugin_id(ggs_home), None);

        let ext_dir = ggs_home.join("extensions").join("ggs.sandbox-0.1.0");
        std::fs::create_dir_all(&ext_dir).unwrap();
        assert!(is_sandbox_plugin_installed(ggs_home));
        assert_eq!(
            installed_sandbox_plugin_id(ggs_home).as_deref(),
            Some("ggs.sandbox")
        );
    }

    #[test]
    fn global_sandbox_confines_paths_to_allowed_and_readable_dirs() {
        let _roots = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        let rw_dir = tmp.path().join("allowed_rw");
        let ro_dir = tmp.path().join("allowed_ro");
        let outside_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&ggs_home).unwrap();
        std::fs::create_dir_all(&rw_dir).unwrap();
        std::fs::create_dir_all(&ro_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let cfg = SandboxPluginConfig {
            enabled: true,
            local_mode: "plugin".to_owned(),
            allowed_paths: vec![rw_dir.to_string_lossy().into_owned()],
            readable_paths: vec![ro_dir.to_string_lossy().into_owned()],
            sandboxed_folders: Vec::new(),
            allowed_commands: Vec::new(),
            path_dirs: Vec::new(),
            network_mode: Some(SandboxNetworkMode::External),
            network_access: true,
            global_sandbox: true,
            remote_path_scope: RemotePathScope::SandboxOnly,
        };
        write_sandbox_plugin_config(&ggs_home, &cfg).unwrap();
        assert!(sandbox_config_path(&ggs_home).is_file());

        let reloaded = read_sandbox_plugin_config(&ggs_home);
        assert_eq!(reloaded.effective_network_mode(), SandboxNetworkMode::External);

        assert!(check_global_sandbox_path(&ggs_home, &rw_dir.join("a.txt"), false).is_ok());
        assert!(check_global_sandbox_path(&ggs_home, &rw_dir.join("a.txt"), true).is_ok());
        assert!(check_global_sandbox_path(&ggs_home, &ro_dir.join("b.txt"), false).is_ok());
        assert!(check_global_sandbox_path(&ggs_home, &ro_dir.join("b.txt"), true).is_err());
        assert!(check_global_sandbox_path(&ggs_home, &outside_dir.join("c.txt"), false).is_err());

        // Current workspace roots are allowed (RW) even when not present in allowed_paths.
        set_current_workspace_roots(&[outside_dir.to_string_lossy().into_owned()]);
        assert!(check_global_sandbox_path(&ggs_home, &outside_dir.join("c.txt"), false).is_ok());
        assert!(check_global_sandbox_path(&ggs_home, &outside_dir.join("c.txt"), true).is_ok());
        set_current_workspace_roots(&[]);
    }

    #[test]
    fn manual_per_folder_sandbox_requires_opt_in_when_global_sandbox_is_off() {
        let _roots = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        let folder_a = tmp.path().join("project_a");
        let folder_b = tmp.path().join("project_b");
        std::fs::create_dir_all(&ggs_home).unwrap();
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let a_str = folder_a.to_string_lossy().into_owned();
        let b_str = folder_b.to_string_lossy().into_owned();

        let mut cfg = SandboxPluginConfig {
            global_sandbox: false,
            sandboxed_folders: vec![a_str.clone()],
            ..Default::default()
        };
        write_sandbox_plugin_config(&ggs_home, &cfg).unwrap();

        assert!(cfg.is_folder_sandboxed(&a_str));
        assert!(!cfg.is_folder_sandboxed(&b_str));
        assert!(cfg.is_sandbox_active_for_roots(std::slice::from_ref(&a_str)));
        assert!(!cfg.is_sandbox_active_for_roots(std::slice::from_ref(&b_str)));

        cfg.global_sandbox = true;
        write_sandbox_plugin_config(&ggs_home, &cfg).unwrap();
        set_current_workspace_roots(std::slice::from_ref(&b_str));
        let reloaded = read_sandbox_plugin_config(&ggs_home);
        assert!(reloaded.allowed_paths.is_empty());
        assert!(check_global_sandbox_path(&ggs_home, &folder_b.join("file.rs"), true).is_ok());
        assert!(reloaded.is_sandbox_active_for_roots(&[b_str]));
        set_current_workspace_roots(&[]);
    }

    #[test]
    fn migrates_legacy_network_access_bool_to_network_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path();
        std::fs::create_dir_all(sandbox_config_dir(ggs_home)).unwrap();
        std::fs::write(
            sandbox_config_path(ggs_home),
            r#"{"enabled":true,"localMode":"plugin","networkAccess":false}"#,
        )
        .unwrap();
        let cfg = read_sandbox_plugin_config(ggs_home);
        assert_eq!(cfg.effective_network_mode(), SandboxNetworkMode::None);
        assert!(!cfg.network_access);
    }

    #[test]
    fn wrap_passes_network_mode_flag() {
        let (prog, args) = wrap_with_sandbox_plugin(
            Path::new("/bin/ggs-sandbox"),
            "plugin",
            &[],
            &[],
            SandboxNetworkMode::Internal,
            "/usr/bin/env",
            &["FOO=1".to_owned()],
        );
        assert_eq!(prog, "/bin/ggs-sandbox");
        let pos = args.iter().position(|a| a == "--network-mode").unwrap();
        assert_eq!(args[pos + 1], "internal");
    }

    #[test]
    fn resolves_system_command_to_executable_and_dirs() {
        let cmd = if cfg!(windows) { "cmd" } else { "sh" };
        let (exe, dirs) = resolve_sandbox_command(cmd);
        assert!(exe.is_some(), "expected {cmd} to resolve in PATH");
        assert!(!dirs.is_empty(), "expected at least one granted dir for {cmd}");
    }

    #[test]
    fn global_sandbox_blocks_dotdot_traversal_in_nonexistent_subpaths() {
        // Its "must be denied" verdicts assume the process-wide roots hold nothing.
        let _roots = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        let allowed = tmp.path().join("allowed");
        let secret = tmp.path().join("secret");
        std::fs::create_dir_all(&ggs_home).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&secret).unwrap();

        let cfg = SandboxPluginConfig {
            allowed_paths: vec![allowed.to_string_lossy().into_owned()],
            global_sandbox: true,
            ..SandboxPluginConfig::default()
        };
        write_sandbox_plugin_config(&ggs_home, &cfg).unwrap();

        // A path with `..` after a non-existent segment MUST NOT bypass confinement.
        let escape = allowed
            .join("does_not_exist")
            .join("..")
            .join("..")
            .join("secret")
            .join("token.txt");
        assert!(
            check_global_sandbox_path(&ggs_home, &escape, false).is_err(),
            "dotdot traversal through non-existent dir must be denied"
        );
        // Legitimate nested non-existent path inside allowed still passes.
        let ok_nested = allowed.join("new_sub").join(".").join("file.txt");
        assert!(check_global_sandbox_path(&ggs_home, &ok_nested, true).is_ok());
    }

    #[test]
    fn concurrent_ensure_sandbox_allowed_path_preserves_all_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        std::fs::create_dir_all(&ggs_home).unwrap();
        let paths: Vec<String> = (0..8)
            .map(|i| tmp.path().join(format!("dir_{i}")).to_string_lossy().into_owned())
            .collect();
        std::thread::scope(|scope| {
            for p in &paths {
                let home = ggs_home.as_path();
                scope.spawn(move || {
                    ensure_sandbox_allowed_path(home, p).unwrap();
                });
            }
        });
        let cfg = read_sandbox_plugin_config(&ggs_home);
        for p in &paths {
            assert!(
                cfg.allowed_paths.contains(p),
                "missing concurrently added path {p} in {:?}",
                cfg.allowed_paths
            );
        }
    }

    #[test]
    fn global_sandbox_allows_read_only_own_temp_blobs_only() {
        let _roots = ROOTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let ggs_home = tmp.path().join("ggs_home");
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir_all(&ggs_home).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        let cfg = SandboxPluginConfig {
            allowed_paths: vec![allowed.to_string_lossy().into_owned()],
            global_sandbox: true,
            ..SandboxPluginConfig::default()
        };
        write_sandbox_plugin_config(&ggs_home, &cfg).unwrap();

        let own_dir = std::env::temp_dir().join(format!(
            "git-graph-studio-hex-{}-testblob",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&own_dir);
        std::fs::create_dir_all(&own_dir).unwrap();
        let own_blob = own_dir.join("archive.bin");
        std::fs::write(&own_blob, b"\x00\x01").unwrap();

        let other_pid_blob = std::env::temp_dir()
            .join("git-graph-studio-hex-99999999-0")
            .join("archive.bin");
        let random_temp = std::env::temp_dir().join("unrelated-ggs-secret.txt");

        assert!(check_global_sandbox_path(&ggs_home, &own_blob, false).is_ok());
        assert!(check_global_sandbox_path(&ggs_home, &own_blob, true).is_err());
        assert!(check_global_sandbox_path(&ggs_home, &other_pid_blob, false).is_err());
        assert!(check_global_sandbox_path(&ggs_home, &random_temp, false).is_err());
        let _ = std::fs::remove_dir_all(&own_dir);
    }
}
