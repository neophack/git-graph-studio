//! Shared `~/.ggs/sandbox/config.json` reader/writer and remote path visibility enforcement
//! for `ggs-remote` (synchronized with `ggs-sandbox` in the GGS desktop app).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::paths::{write_private, Paths};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SandboxConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_local_mode")]
    pub local_mode: String,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub readable_paths: Vec<String>,
    #[serde(default)]
    pub sandboxed_folders: Vec<String>,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    #[serde(default)]
    pub path_dirs: Vec<String>,
    #[serde(default = "default_network_mode")]
    pub network_mode: String,
    #[serde(default = "default_true")]
    pub network_access: bool,
    #[serde(default)]
    pub global_sandbox: bool,
    #[serde(default = "default_remote_path_scope")]
    pub remote_path_scope: String,
}

fn default_true() -> bool {
    true
}

fn default_local_mode() -> String {
    "plugin".to_owned()
}

fn default_network_mode() -> String {
    "all".to_owned()
}

fn default_remote_path_scope() -> String {
    "sandbox-only".to_owned()
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            local_mode: default_local_mode(),
            allowed_paths: Vec::new(),
            readable_paths: Vec::new(),
            sandboxed_folders: Vec::new(),
            allowed_commands: Vec::new(),
            path_dirs: Vec::new(),
            network_mode: default_network_mode(),
            network_access: true,
            global_sandbox: false,
            remote_path_scope: default_remote_path_scope(),
        }
    }
}

impl SandboxConfig {
    pub fn path(paths: &Paths) -> PathBuf {
        paths.ggs_home.join("sandbox").join("config.json")
    }

    pub fn load(paths: &Paths) -> Self {
        let file = Self::path(paths);
        if let Ok(text) = std::fs::read_to_string(&file) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&text) {
                cfg.normalize();
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self, paths: &Paths) -> Result<(), String> {
        let mut normalized = self.clone();
        normalized.normalize();
        let file = Self::path(paths);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create sandbox config dir: {e}"))?;
        }
        let payload = serde_json::to_string_pretty(&normalized)
            .map_err(|e| format!("serialize sandbox config: {e}"))?;
        write_private(&file, format!("{payload}\n").as_bytes())
            .map_err(|e| format!("write sandbox config: {e}"))
    }

    pub fn normalize(&mut self) {
        if !matches!(
            self.network_mode.as_str(),
            "all" | "external" | "internal" | "none"
        ) {
            self.network_mode = if self.network_access {
                "all".to_owned()
            } else {
                "none".to_owned()
            };
        }
        self.network_access = self.network_mode != "none";
        if !matches!(self.remote_path_scope.as_str(), "sandbox-only" | "all") {
            self.remote_path_scope = "sandbox-only".to_owned();
        }
        if !matches!(
            self.local_mode.as_str(),
            "plugin" | "workspace-write" | "read-only" | "off" | "full-access"
        ) {
            self.local_mode = "plugin".to_owned();
        }
    }

    pub fn apply_patch(&mut self, patch: &serde_json::Value) -> Result<(), String> {
        let Some(obj) = patch.as_object() else {
            return Err("patch must be a JSON object".into());
        };
        if let Some(v) = obj.get("enabled").and_then(|v| v.as_bool()) {
            self.enabled = v;
        }
        if let Some(v) = obj.get("globalSandbox").and_then(|v| v.as_bool()) {
            self.global_sandbox = v;
        }
        if let Some(v) = obj.get("localMode").and_then(|v| v.as_str()) {
            if !matches!(v, "plugin" | "workspace-write" | "read-only" | "off") {
                return Err(format!("invalid localMode: {v}"));
            }
            self.local_mode = v.to_owned();
        }
        if let Some(v) = obj.get("networkMode").and_then(|v| v.as_str()) {
            if !matches!(v, "all" | "external" | "internal" | "none") {
                return Err(format!("invalid networkMode: {v}"));
            }
            self.network_mode = v.to_owned();
            self.network_access = v != "none";
        }
        if let Some(v) = obj.get("remotePathScope").and_then(|v| v.as_str()) {
            if !matches!(v, "sandbox-only" | "all") {
                return Err(format!("invalid remotePathScope: {v}"));
            }
            self.remote_path_scope = v.to_owned();
        }
        for (key, target) in [
            ("allowedPaths", &mut self.allowed_paths),
            ("readablePaths", &mut self.readable_paths),
            ("sandboxedFolders", &mut self.sandboxed_folders),
            ("allowedCommands", &mut self.allowed_commands),
            ("pathDirs", &mut self.path_dirs),
        ] {
            if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                let mut cleaned = Vec::new();
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() && !cleaned.iter().any(|e| e == trimmed) {
                            cleaned.push(trimmed.to_owned());
                        }
                    }
                }
                *target = cleaned;
            }
        }
        self.normalize();
        Ok(())
    }

    /// Whether a remote session is allowed to view/open `path` under the configured
    /// `remote_path_scope` (`all` vs `sandbox-only`).
    pub fn remote_path_allowed(&self, path: &str) -> bool {
        if self.remote_path_scope == "all" {
            return true;
        }
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let roots: Vec<&str> = self
            .allowed_paths
            .iter()
            .chain(self.readable_paths.iter())
            .chain(self.sandboxed_folders.iter())
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        if roots.is_empty() {
            return false;
        }
        let candidate = lenient_canonical(Path::new(trimmed));
        roots.into_iter().any(|dir| {
            let root = lenient_canonical(Path::new(dir));
            candidate == root || candidate.starts_with(&root)
        })
    }

    pub fn filter_remote_folders(&self, folders: &[String]) -> Vec<String> {
        if self.remote_path_scope == "all" {
            return folders.to_vec();
        }
        folders
            .iter()
            .filter(|f| self.remote_path_allowed(f))
            .cloned()
            .collect()
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_config_patch_and_remote_path_filtering() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::at(dir.path().join("remote"), dir.path().to_path_buf());
        let allowed = dir.path().join("work");
        let outside = dir.path().join("secret");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut cfg = SandboxConfig::load(&paths);
        cfg.apply_patch(&serde_json::json!({
            "globalSandbox": true,
            "networkMode": "external",
            "remotePathScope": "sandbox-only",
            "allowedPaths": [allowed.to_string_lossy()]
        }))
        .unwrap();
        cfg.save(&paths).unwrap();

        let reloaded = SandboxConfig::load(&paths);
        assert!(reloaded.global_sandbox);
        assert_eq!(reloaded.network_mode, "external");
        assert_eq!(reloaded.remote_path_scope, "sandbox-only");
        assert!(reloaded.remote_path_allowed(&allowed.join("sub").to_string_lossy()));
        assert!(!reloaded.remote_path_allowed(&outside.to_string_lossy()));

        // A `..` traversal through a non-existent segment must be rejected.
        let escape = allowed
            .join("nonexistent")
            .join("..")
            .join("..")
            .join("secret");
        assert!(
            !reloaded.remote_path_allowed(&escape.to_string_lossy()),
            "dotdot traversal through non-existent dir must be rejected"
        );

        let mut all_cfg = reloaded;
        all_cfg
            .apply_patch(&serde_json::json!({ "remotePathScope": "all" }))
            .unwrap();
        assert!(all_cfg.remote_path_allowed(&outside.to_string_lossy()));
    }
}
