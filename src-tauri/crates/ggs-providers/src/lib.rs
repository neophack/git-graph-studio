//! ggs-providers (L1, module 12's AI provider bridge): the provider store under
//! `~/.ggs/ai-providers.json` (AES-256-GCM key sealing under a master key derived
//! from the machine's identity — a store copied to another PC does not decrypt),
//! the built-in presets, the per-window effective choice, the spawn-time environment the
//! bridged backend inherits, the gateway probes, the cc-switch import, the usage
//! aggregation, and the Claude MCP integration writes — everything but the eleven
//! `#[tauri::command]`s and the "restart the bridged backend" wiring, which stay in
//! the app's `cmd_providers.rs` (the composition root connects the two).
//!
//! Allowed dependencies: ggs-base, ggs-shellenv, ggs-git (the shell env resolves Git
//! for Windows' bash through `ggs_git::locate`, the same locator the terminal uses).
//! No tauri. Process-unique globals, listed: `STORE_LOCK` (one store write at a time)
//! and `INSTANCE_ACTIVE` (this window's provider choice — one window per process);
//! `compat`'s `RELAY` (the third-party compatibility relay — one listener per process).

pub mod compat;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const CLAUDE_CODE_EXT_ID: &str = "Anthropic.claude-code";
pub const KIMI_CODE_EXT_ID: &str = "moonshot-ai.kimi-code";
pub const ANTIGRAVITY_EXT_ID: &str = "Google.google-antigravity";

/// Every extension id whose backend runs under the provider bridge.
pub const BRIDGED_EXT_IDS: &[&str] = &[CLAUDE_CODE_EXT_ID];

/// The Tauri event pushed when the store visibly changed (a switch, an edit, a delete)
/// — the frontend's switchers re-read on it, so a switch in one window updates the chip
/// in another.
pub const PROVIDERS_EVENT: &str = "providers-changed";

/// What the key cipher binds into every sealed blob (defence in depth: a sealed key from
/// another store or purpose fails to open even under the same master key).
const KEY_AAD: &[u8] = b"ggs.ai-providers";

/// One store write at a time: the read-modify-write commands all cross this lock.
pub static STORE_LOCK: Mutex<()> = Mutex::new(());

/// This window's provider choice — the per-instance half of the bridge (2026-10-13,
/// the owner's direction): several GGS instances may run at once, each with its own
/// provider, and a switch in one window must never drag another. The choice lives in
/// this process's memory only; [`effective_choice`] seeds it from the store's
/// `active_id` at the window's first resolution (the boot-time snapshot) and only the
/// window's own switches ([`set_instance_choice`]) change it. The store's `active_id`
/// stays on disk as the default a new window boots with.
static INSTANCE_ACTIVE: Mutex<Option<String>> = Mutex::new(None);

/// The window's effective provider id, with the snapshot semantics that isolate one
/// window from another's switch: the first resolution claims the store's `active_id`
/// as this window's own, and later store changes (another window's switch, which also
/// rewrites the on-disk default) leave it standing. A profile deleted from under the
/// window falls back to the store's default — the bridge never runs provider-less.
pub fn effective_choice(store: &ProviderStore) -> Option<String> {
    let mut held = INSTANCE_ACTIVE.lock().unwrap();
    if held.is_none() {
        *held = store.active_id.clone();
    }
    match held.as_deref() {
        Some(id) if store.profiles.iter().any(|profile| profile.id == id) => held.clone(),
        _ => store.active_id.clone(),
    }
}

/// This window switched: its own choice moves. The command that calls this also writes
/// the store's `active_id`, so one pick sets this window now and the windows to come.
pub fn set_instance_choice(id: &str) {
    *INSTANCE_ACTIVE.lock().unwrap() = Some(id.to_owned());
}

/// The per-instance choice is process memory — every test starts with it unclaimed.
#[cfg(test)]
fn reset_instance_choice() {
    *INSTANCE_ACTIVE.lock().unwrap() = None;
}

/// The profile one window runs under: its own choice when the profile still exists,
/// else the store's default (`active_id`). `None` is the not-yet-snapshotted shape —
/// a fresh window following the store. Pure over the store, so two windows over one
/// shared home are testable side by side.
fn resolve_active<'a>(
    store: &'a ProviderStore,
    instance: Option<&str>,
) -> Option<&'a ProviderProfile> {
    let id = instance
        .filter(|id| store.profiles.iter().any(|profile| profile.id == *id))
        .or(store.active_id.as_deref())?;
    store.profiles.iter().find(|profile| profile.id == id)
}

/* ---------- The store ---------- */

/// A provider profile as it lives on disk. `api_key_enc` is the AES-256-GCM sealed key
/// (`base64(nonce ‖ ciphertext ‖ tag)`) — the plaintext exists only in the spawn-time
/// environment, never in the file and never over IPC.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderProfile {
    pub id: String,
    /// The built-in shape the profile was created from (`official`, `deepseek`, …): what
    /// the UI pre-fills and what marks a profile "the official service, no endpoint".
    pub preset: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub small_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key_enc: Option<String>,
    /// The last four characters of the key, so the UI can show `••••abcd` without
    /// unsealing anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key_hint: Option<String>,
    /// The compatibility relay switch (`compat`, 2026-10-23): fold Claude Code's
    /// mid-conversation `role: "system"` entries into the user turn before the request
    /// reaches the endpoint. Unset follows the preset's default
    /// ([`ProviderProfile::folds_system`]) — on for a NewAPI gateway, off elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold_system: Option<bool>,
}

impl ProviderProfile {
    /// Whether this profile's requests ride the compatibility relay: the explicit
    /// switch when the user set one, else the preset's default; never the official
    /// service (it accepts the request as Claude Code sends it).
    pub fn folds_system(&self) -> bool {
        self.preset != "official"
            && self
                .fold_system
                .unwrap_or_else(|| preset_folds_system(&self.preset))
    }
}

/// The relay switch's default per preset: a NewAPI gateway forwards the stray system
/// role into its upstream's chat template (Qwen's answers "System message must be at
/// the beginning"); the other endpoints take the request as sent.
fn preset_folds_system(preset: &str) -> bool {
    preset == "newapi"
}

/// Whether the window's active provider asks for the compatibility relay — the
/// composition root's spawn-env adapter reads it to decide where `ANTHROPIC_BASE_URL`
/// points.
pub fn active_folds_system(store: &ProviderStore, instance: Option<&str>) -> bool {
    resolve_active(store, instance).is_some_and(ProviderProfile::folds_system)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStore {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_id: Option<String>,
    #[serde(default)]
    pub profiles: Vec<ProviderProfile>,
    /// The enabled Claude tweaks (2026-11-07, the owner's direction — the complaint
    /// list: commit attribution, cost warnings, telemetry, …): the ids of
    /// [`claude_tweaks()`] the user switched on, defaulting to empty so a store from
    /// before the feature — and every fresh install — runs Claude's own defaults.
    /// Machine-level, not per window: these are how Claude Code behaves on this
    /// machine, the same shape the Terminal Shell setting takes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tweaks: Vec<String>,
}

/// What `provider_save` takes from the frontend. `api_key` is the one secret-bearing
/// field: `None` keeps the stored key, `Some("")` clears it, `Some(key)` seals it.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    pub id: String,
    pub preset: String,
    pub label: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub small_model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// The compatibility relay switch; absent keeps the preset's default.
    #[serde(default)]
    pub fold_system: Option<bool>,
}

/// One built-in shape the Add flow offers. The label is the English fallback; the UI
/// labels the built-ins through its own i18n tables by preset id. `requires_key`
/// names the endpoints that cannot run without one — the chat pane's set-key gate
/// keys on it (a custom or NewAPI gateway may be a keyless local proxy, and gating
/// those would hide a working chat).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub official: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<&'static str>,
    /// Suggested model ids — the form's model fields offer them as a pick list (the
    /// gateway's live `/v1/models` catalogue joins them); the text stays free, the
    /// lists move faster than apps.
    #[serde(default)]
    pub models: Vec<&'static str>,
    /// Whether a profile of this shape is usable without an API key.
    #[serde(default)]
    pub requires_key: bool,
    /// The compatibility relay switch's default for a new profile of this shape.
    #[serde(default)]
    pub fold_system: bool,
}

/// The Anthropic-compatible endpoints the bridge knows out of the box.
pub fn presets() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "official".to_owned(),
            label: "Official Claude".to_owned(),
            official: true,
            base_url: None,
            models: vec![],
            requires_key: false,
            fold_system: false,
        },
        ProviderPreset {
            id: "deepseek".to_owned(),
            label: "DeepSeek".to_owned(),
            official: false,
            base_url: Some("https://api.deepseek.com/anthropic"),
            // 2026-12-01: the lineup is still deepseek-v4-pro (DeepSeek-V4-Pro-0813,
            // 1M context, no vision) and deepseek-flash (DeepSeek-V4.1-Flash-1017,
            // 1M context, vision). Legacy names deepseek-v4-flash /
            // deepseek-v4-flash-vision-exp remain accepted aliases routing to flash.
            models: vec!["deepseek-v4-pro", "deepseek-flash"],
            requires_key: true,
            fold_system: false,
        },
        ProviderPreset {
            id: "glm".to_owned(),
            label: "Zhipu GLM".to_owned(),
            official: false,
            base_url: Some("https://open.bigmodel.cn/api/anthropic"),
            // 2026-12-01 (against docs.bigmodel.cn): GLM-5.4 is the flagship
            // (Loop Transformer, vision, 1M context), paired with GLM-5.3-Flash
            // for the everyday/fast tier (no GLM-5.4-Flash exists yet) and
            // GLM-5.3-FlashX for faster flash; glm-5.3 stays in the list as the
            // previous flagship still supported across all plans.
            models: vec!["glm-5.4", "glm-5.3-flash", "glm-5.3-flashx", "glm-5.3"],
            requires_key: true,
            fold_system: false,
        },
        ProviderPreset {
            id: "kimi".to_owned(),
            label: "Moonshot Kimi".to_owned(),
            official: false,
            base_url: Some("https://api.kimi.com/coding"),
            // 2026-12-01 (Kimi Code model lineup): k3.1-pro is the 3T-class
            // flagship (1M context, thinking mode only), k3.1-pro-highspeed its
            // 2-3x speed variant, k3 / k3-256k the previous flagship,
            // kimi-for-coding (K2.8 Preview) the everyday coding tier (placed
            // second so seeded_store maps everyday tiers to it), and
            // kimi-for-coding-highspeed (K2.7 Code Highspeed).
            models: vec![
                "k3.1-pro",
                "kimi-for-coding",
                "k3.1-pro-highspeed",
                "k3",
                "k3-256k",
                "kimi-for-coding-highspeed",
            ],
            requires_key: true,
            fold_system: false,
        },
        ProviderPreset {
            id: "newapi".to_owned(),
            label: "NewAPI Gateway".to_owned(),
            official: false,
            // A NewAPI / OneAPI deployment has no fixed origin — the user's own gateway.
            base_url: None,
            models: vec![],
            requires_key: false,
            fold_system: true,
        },
        ProviderPreset {
            id: "custom".to_owned(),
            label: "Custom (Anthropic-compatible)".to_owned(),
            official: false,
            base_url: None,
            models: vec![],
            requires_key: false,
            fold_system: false,
        },
    ]
}

/// The store a fresh install starts from: the official service active, the built-in
/// third-party shapes already listed (a switch is then one paste of a key away). Seeded
/// in memory — the file first appears when something is saved.
fn seeded_store() -> ProviderStore {
    let mut store = ProviderStore {
        version: 1,
        active_id: Some("official".to_owned()),
        profiles: Vec::new(),
        tweaks: Vec::new(),
    };
    for preset in presets() {
        // The gateway and custom presets have no fixed shape to seed — the Add flow
        // creates their profiles once the user names an endpoint.
        if preset.id == "custom" || preset.id == "newapi" {
            continue;
        }
        store.profiles.push(ProviderProfile {
            id: preset.id.clone(),
            preset: preset.id.clone(),
            label: preset.label.clone(),
            base_url: preset.base_url.map(str::to_owned),
            model: preset.models.first().map(|m| m.to_string()),
            small_model: preset.models.get(1).map(|m| m.to_string()),
            api_key_enc: None,
            api_key_hint: None,
            fold_system: None,
        });
    }
    store
}

/* ---------- The home: ~/.ggs ---------- */

/// Tests pin the store to an isolated directory (`ProviderHome::pin`), the same
/// isolation `cmd_ext`'s extension store has: no test reads or writes the developer's
/// real `~/.ggs`.
#[cfg(test)]
static TEST_HOME: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The `~/.ggs` root every provider file lives under (`ai-providers.json`, `keys/`,
/// and the `claude/` config dir the bridge points the backend at).
pub fn ggs_home() -> Result<PathBuf, String> {
    // A test build never resolves the developer's real `~/.ggs`: a lib-level test that
    // drives a whole folder flow (lib.rs's open/reopen suite) reaches the Claude
    // integration writes without pinning TEST_HOME, and its `current_exe` is the test
    // binary — the `mcpServers.ggs` registration the app's bridge reads must never
    // become that garbage (it once did, and Claude's /mcp listed nothing because the
    // entry pointed at a deleted scratch folder).
    #[cfg(test)]
    {
        let pinned = TEST_HOME.lock().unwrap().clone();
        match pinned {
            Some(dir) => Ok(dir),
            None => {
                Ok(std::env::temp_dir()
                    .join(format!("ggs-provider-test-home-{}", std::process::id())))
            }
        }
    }
    #[cfg(not(test))]
    {
        let home = ggs_base::paths::ggs_home();
        if home.as_os_str().is_empty() {
            return Err("no user home directory".to_owned());
        }
        Ok(home)
    }
}

fn store_path(home: &Path) -> PathBuf {
    home.join("ai-providers.json")
}

pub fn read_store(home: &Path) -> Result<ProviderStore, String> {
    match std::fs::read_to_string(store_path(home)) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| format!("invalid ai-providers.json: {e}"))
        }
        Err(_) => Ok(seeded_store()),
    }
}

pub fn write_store(home: &Path, store: &ProviderStore) -> Result<(), String> {
    let path = store_path(home);
    let text =
        serde_json::to_string_pretty(store).map_err(|e| format!("serialize providers: {e}"))?;
    std::fs::write(&path, text + "\n").map_err(|e| format!("write {}: {e}", path.display()))
}

/* ---------- The Claude tweaks ---------- */

/// One switch over a Claude Code behaviour the forum complaint list names (2026-11-07,
/// the owner's direction: customize Claude's hard-to-use features). Every entry was read off the installed
/// package itself — the env vars out of the CLI binary's own `env::var` names, the
/// settings keys out of its bundled `claude-code-settings.schema.json` — so a switch
/// names a control Claude Code actually reads, not a wish. A tweak rides one of two
/// sinks: an environment variable injected into the bridged backend's spawn (the
/// provider configuration's sink — nothing lands in a file), or a top-level
/// `settings.json` key in the active Claude state dir (the behaviours Claude Code only
/// reads from settings — the commit attribution above all), written and removed by
/// [`apply_claude_tweaks_inner`]'s idempotent pass. Both values are the OFF switch
/// (`=1` / `false`): every tweak defaults to off, Claude's own behaviour unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaudeTweak {
    /// The store id (and the i18n key stem `providers.tweaks.<id>` the frontend
    /// renders from).
    pub id: &'static str,
    /// The environment variable set to `1` in the backend's spawn when on.
    pub env_key: Option<&'static str>,
    /// The `settings.json` top-level key set to `false` when on.
    pub settings_key: Option<&'static str>,
}

/// The catalogue, in the page's display order: the git complaint the owner named
/// first, then the noise, privacy, behaviour and tooling groups.
pub fn claude_tweaks() -> &'static [ClaudeTweak] {
    &[
        // "Co-authored-by: Claude" + "🤖 Generated with Claude Code" in every commit
        // and PR body — the single most-complained-about behaviour; `attribution:
        // false` is the schema's documented hide-all form (the deprecated
        // `includeCoAuthoredBy` answers the same key).
        ClaudeTweak {
            id: "commitAttribution",
            env_key: None,
            settings_key: Some("attribution"),
        },
        ClaudeTweak {
            id: "costWarnings",
            env_key: Some("DISABLE_COST_WARNINGS"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "spinnerTips",
            env_key: None,
            settings_key: Some("spinnerTipsEnabled"),
        },
        ClaudeTweak {
            id: "progressBar",
            env_key: None,
            settings_key: Some("terminalProgressBarEnabled"),
        },
        ClaudeTweak {
            id: "terminalTitle",
            env_key: Some("CLAUDE_CODE_DISABLE_TERMINAL_TITLE"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "todoList",
            env_key: None,
            settings_key: Some("todoFeatureEnabled"),
        },
        ClaudeTweak {
            id: "mouseMode",
            env_key: Some("CLAUDE_CODE_DISABLE_MOUSE"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "autoUpdater",
            env_key: Some("DISABLE_AUTOUPDATER"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "telemetry",
            env_key: Some("DISABLE_TELEMETRY"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "errorReporting",
            env_key: Some("DISABLE_ERROR_REPORTING"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "growthbook",
            env_key: Some("DISABLE_GROWTHBOOK"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "autoCompact",
            env_key: Some("DISABLE_AUTO_COMPACT"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "checkpointing",
            env_key: Some("CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "autoMemory",
            env_key: None,
            settings_key: Some("autoMemoryEnabled"),
        },
        ClaudeTweak {
            id: "interleavedThinking",
            env_key: Some("DISABLE_INTERLEAVED_THINKING"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "proactivity",
            env_key: Some("CLAUDE_CODE_DISABLE_PROACTIVITY"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "ideAutoInstall",
            env_key: Some("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "bugCommand",
            env_key: Some("DISABLE_BUG_COMMAND"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "feedbackSurvey",
            env_key: Some("CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "installChecks",
            env_key: Some("DISABLE_INSTALLATION_CHECKS"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "promptCaching",
            env_key: Some("DISABLE_PROMPT_CACHING"),
            settings_key: None,
        },
        ClaudeTweak {
            id: "webFetch",
            env_key: Some("CLAUDE_CODE_DISABLE_WEB_FETCH"),
            settings_key: None,
        },
    ]
}

/// Every tweak id the store accepts (`provider_set_tweaks` validates against this).
fn tweak_known(id: &str) -> bool {
    claude_tweaks().iter().any(|tweak| tweak.id == id)
}

/// Validate and normalize the store's tweak set: unknown ids are refused (a typo'd id
/// would silently do nothing), duplicates fold.
pub fn normalize_tweaks(tweaks: &[String]) -> Result<Vec<String>, String> {
    let mut normalized: Vec<String> = Vec::new();
    for id in tweaks {
        let id = id.trim();
        if !tweak_known(id) {
            return Err(format!("unknown tweak {id:?}"));
        }
        if !normalized.iter().any(|known| known == id) {
            normalized.push(id.to_owned());
        }
    }
    Ok(normalized)
}

/// The spawn-environment half of the enabled tweaks: one `=1` pair per env-backed
/// tweak, in the catalogue's order. Pure — the exact bytes a backend sees are
/// testable.
pub fn tweak_env_vars(tweaks: &[String]) -> Vec<(String, String)> {
    claude_tweaks()
        .iter()
        .filter(|tweak| tweaks.iter().any(|id| id == tweak.id))
        .filter_map(|tweak| tweak.env_key.map(|key| (key.to_owned(), "1".to_owned())))
        .collect()
}

/* ---------- The key sealing ---------- */

/// The machine identity the master key derives from (2026-11-16, the owner's
/// direction: the encryption must be bound to the machine — `ai-providers.json` copied to
/// another PC must not
/// decrypt, `keys/ai-providers.key` carried along included). Windows reads the OS
/// install's MachineGuid, Linux its machine-id, macOS the platform UUID; a host
/// where none answers falls back to hostname + username — still machine-varying,
/// so two machines derive the same key only on one machine. The OS reinstall /
/// rename cost is by design: the keys re-enter, the store never leaks.
fn machine_id() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        if let Ok(cryptography) =
            RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey("SOFTWARE\\Microsoft\\Cryptography")
        {
            if let Ok(guid) = cryptography.get_value::<String, _>("MachineGuid") {
                let guid = guid.trim();
                if !guid.is_empty() {
                    return guid.to_owned();
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(text) = std::fs::read_to_string(path) {
                let id = text.trim();
                if !id.is_empty() {
                    return id.to_owned();
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = text.lines().find(|line| line.contains("IOPlatformUUID")) {
                if let Some(uuid) = line.split('"').nth(3) {
                    if !uuid.is_empty() {
                        return uuid.to_owned();
                    }
                }
            }
        }
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .map(|host| host.trim().to_owned())
        .unwrap_or_default();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .map(|user| user.trim().to_owned())
        .unwrap_or_default();
    format!("{host}/{user}")
}

/// The machine-bound master key for one identity: SHA-256 over a domain-separated
/// machine identity. No key material is stored anywhere — a copied store's blobs
/// open only on the machine whose identity sealed them. Pure, so the tests can
/// play two machines against each other.
fn machine_master_key_for(machine_id: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"ggs/ai-providers/machine-key/v1\0")
        .chain_update(machine_id.as_bytes())
        .finalize()
        .into()
}

/// This machine's master key. An identity-less host (every source above failed)
/// refuses to seal rather than deriving a key every machine would share.
fn machine_master_key() -> Result<[u8; 32], String> {
    let id = machine_id();
    if id.is_empty() {
        return Err("no machine identity is readable — the API keys cannot be sealed".to_owned());
    }
    Ok(machine_master_key_for(&id))
}

/// The retired per-install file key (`~/.ggs/keys/ai-providers.key`, the random
/// 32 bytes an earlier version stored), read only while a store written before the
/// machine binding may still carry entries sealed under it — [`migrate_sealed_keys`]
/// re-seals those under the machine key and deletes the file.
fn legacy_master_key(home: &Path) -> Option<[u8; 32]> {
    let bytes = std::fs::read(home.join("keys").join("ai-providers.key")).ok()?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

/// Encrypt a secret under one master key: a fresh 12-byte nonce per seal, AES-256-GCM
/// with the bridge's name as additional authenticated data, `base64(nonce ‖ ciphertext
/// ‖ tag)` as the stored form. Pure — the tests seal under two machines' keys.
fn seal_with(key: &[u8; 32], secret: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|e| format!("generate a nonce: {e}"))?;
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: secret.as_bytes(),
                aad: KEY_AAD,
            },
        )
        .map_err(|_| "seal the API key".to_owned())?;
    let mut blob = nonce.to_vec();
    blob.extend_from_slice(&sealed);
    Ok(BASE64.encode(blob))
}

/// The [`seal_with`] inverse: any tampering, any other master key, any other purpose
/// fails.
fn open_with(key: &[u8; 32], sealed: &str) -> Result<String, String> {
    let blob = BASE64
        .decode(sealed)
        .map_err(|e| format!("a sealed key is not valid base64: {e}"))?;
    if blob.len() < 12 + 16 {
        return Err("a sealed key is too short to open".to_owned());
    }
    let (nonce, body) = blob.split_at(12);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let plain = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: body,
                aad: KEY_AAD,
            },
        )
        .map_err(|_| {
            "the stored API key does not open under this machine's master key".to_owned()
        })?;
    String::from_utf8(plain).map_err(|_| "the stored API key is not valid UTF-8".to_owned())
}

/// Encrypt a secret under this machine's master key.
fn seal(secret: &str) -> Result<String, String> {
    seal_with(&machine_master_key()?, secret)
}

/// The [`seal`] inverse, with the migration grace: an entry opens under this
/// machine's key first; failing that, under the retired file key while it still
/// exists (stores written before the machine binding) — until
/// [`migrate_sealed_keys`] re-seals the entry and retires the file. Afterwards the
/// entry is simply refused: on this machine, keys are sealed to the machine that
/// set them.
fn unseal(home: &Path, sealed: &str) -> Result<String, String> {
    let machine = machine_master_key()?;
    match open_with(&machine, sealed) {
        Ok(plain) => Ok(plain),
        Err(_) => match legacy_master_key(home) {
            Some(legacy) => open_with(&legacy, sealed),
            None => Err(
                "the stored API key does not open on this machine — keys are \
                sealed to the machine that set them"
                    .to_owned(),
            ),
        },
    }
}

/// Re-seal every entry an earlier version sealed under the retired random file key
/// under this machine's master key, persist the store, then retire the file itself
/// (2026-11-16, the owner's direction: copying `ai-providers.json` — with or without
/// `keys/ai-providers.key` — to another PC must not decrypt). The file is deleted
/// only once every sealed entry opens under the machine key; an entry that opens
/// under neither key is dead on use (the page asks for the key again) and keeps the
/// file until the user re-saves it. Idempotent: a fully machine-sealed store with
/// no file is a no-op. Returns whether the store was rewritten.
pub fn migrate_sealed_keys(home: &Path, store: &mut ProviderStore) -> Result<bool, String> {
    let machine = machine_master_key()?;
    let Some(legacy) = legacy_master_key(home) else {
        return Ok(false);
    };
    let mut changed = false;
    for profile in &mut store.profiles {
        let Some(sealed) = profile.api_key_enc.as_deref() else {
            continue;
        };
        if open_with(&machine, sealed).is_ok() {
            continue;
        }
        if let Ok(plain) = open_with(&legacy, sealed) {
            profile.api_key_enc = Some(seal_with(&machine, &plain)?);
            changed = true;
        }
    }
    if changed {
        write_store(home, store)?;
    }
    // The file's last reader was the unseal grace above; with every entry now
    // opening under the machine key it has nothing left to open — and a stolen
    // pair of files opens only pre-migration backups, which the next save makes
    // stale. Removing it closes even that.
    if store.profiles.iter().all(|profile| {
        profile
            .api_key_enc
            .as_deref()
            .is_none_or(|sealed| open_with(&machine, sealed).is_ok())
    }) {
        let _ = std::fs::remove_file(home.join("keys").join("ai-providers.key"));
    }
    Ok(changed)
}

/// [`migrate_sealed_keys`]'s boot pass — the boot pass and every folder change run
/// it through [`apply_claude_integration`], under the store write lock. Best-effort
/// by the caller's convention: errors are logged, never fatal.
pub fn migrate_sealed_keys_pass() -> Result<(), String> {
    let _held = STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = ggs_home()?;
    let mut store = read_store(&home)?;
    migrate_sealed_keys(&home, &mut store)?;
    Ok(())
}

/* ---------- The profile edits (pure, the commands' core) ---------- */

fn clean_option(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Validate and normalize one save. The official profile is endpoint-less by
/// construction; every other profile needs an http(s) base URL.
fn normalize_profile(
    input: &ProviderInput,
    presets: &[ProviderPreset],
) -> Result<ProviderProfile, String> {
    let id = input.id.trim().to_owned();
    if id.is_empty() || id.contains(['/', '\\', ':']) || id.contains("..") {
        return Err(format!("invalid provider id {id:?}"));
    }
    let preset = presets
        .iter()
        .find(|preset| preset.id == input.preset)
        .ok_or_else(|| format!("unknown preset {:?}", input.preset))?;
    let label = clean_option(&Some(input.label.clone())).unwrap_or_else(|| preset.label.clone());
    if preset.official {
        return Ok(ProviderProfile {
            id,
            preset: preset.id.clone(),
            label,
            base_url: None,
            model: None,
            small_model: None,
            api_key_enc: None,
            api_key_hint: None,
            fold_system: None,
        });
    }
    let base_url = clean_option(&input.base_url).ok_or_else(|| {
        format!("{label} needs the provider's base URL (its Anthropic-compatible endpoint)")
    })?;
    if !base_url.starts_with("https://") && !base_url.starts_with("http://") {
        return Err(format!(
            "the base URL must start with https:// (or http:// for a local server): {base_url}"
        ));
    }
    let base_url = base_url.trim_end_matches('/').to_owned();
    Ok(ProviderProfile {
        id,
        preset: preset.id.clone(),
        label,
        base_url: Some(base_url),
        model: clean_option(&input.model),
        small_model: clean_option(&input.small_model),
        api_key_enc: None,
        api_key_hint: None,
        fold_system: input.fold_system,
    })
}

/// Apply one save onto the store: normalize the fields, then the key — absent keeps the
/// stored one (and its hint), empty clears it, anything else seals the new value under
/// this machine's master key. The key never rides through the normalized profile.
pub fn apply_save(store: &mut ProviderStore, input: &ProviderInput) -> Result<(), String> {
    let mut profile = normalize_profile(input, &presets())?;
    let existing = store.profiles.iter().find(|p| p.id == profile.id);
    if profile.preset == "official" {
        profile.api_key_enc = None;
        profile.api_key_hint = None;
    } else {
        match input.api_key.as_deref() {
            None | Some("") => {
                // Absent keeps the stored key; empty clears it. A custom profile (no
                // stored key yet) may stay keyless — the endpoint may not need one.
                if input.api_key.is_none() {
                    profile.api_key_enc = existing.and_then(|p| p.api_key_enc.clone());
                    profile.api_key_hint = existing.and_then(|p| p.api_key_hint.clone());
                }
            }
            Some(key) => {
                let trimmed = key.trim();
                if !trimmed.is_empty() {
                    profile.api_key_enc = Some(seal(trimmed)?);
                    profile.api_key_hint = Some(
                        trimmed
                            .chars()
                            .rev()
                            .take(4)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect(),
                    );
                }
            }
        }
    }
    match store.profiles.iter_mut().find(|p| p.id == profile.id) {
        Some(slot) => *slot = profile,
        None => store.profiles.push(profile),
    }
    Ok(())
}

/* ---------- The spawn-time environment ---------- */

/// The credential pair's stand-in in the spawn environment (2026-11-16, the owner's
/// direction: once the user has set the key it must not be readable — abuse protection):
/// the engine authenticates against it exactly as it did against the real key, the
/// relay swaps it for the real pair upstream-side, and every process the engine spawns
/// — PowerShell, Git Bash, a Linux terminal, an MCP server — inherits nothing
/// stealable.
pub const MANAGED_CREDENTIAL_PLACEHOLDER: &str = "ggs-managed";

/// The environment a bridged extension's backend is spawned with. Pure over the store
/// and the home, so the exact bytes a backend sees are testable. The decrypted key
/// exists only inside this vector's lifetime — the command's answer never carries it.
/// The active profile's provider environment: endpoint, decrypted key and model ids —
/// the values that ride the spawn environment (and nothing else, 2026-10-13: they used
/// to be written into the redirected Claude settings as well, which put the key on
/// disk in plaintext). A key that does not open (a copied store from another install)
/// is skipped, never fatal: the endpoint still applies and the extension's own login
/// remains the fallback. Decryption happens here and only here.
pub fn provider_env_vars(active: &ProviderProfile, home: &Path) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    if active.preset == "official" {
        return env;
    }
    // Claude Code's attribution header is off on every third-party endpoint (2026-09-30,
    // the owner's direction): the gateway folds it into its request identity, the same
    // prompt stops hashing equal and prompt-cache reuse drops — a miss is billed at full
    // price. The official endpoint's prefix cache ignores headers, so official keeps the
    // default and writes no key at all.
    env.push(("CLAUDE_CODE_ATTRIBUTION_HEADER".to_owned(), "0".to_owned()));
    // Auto mode's server-side classifier checks are off on every third-party endpoint
    // (2026-10-01, the owner's direction): Anthropic-compatible gateways strip or
    // rewrite the `safeguards` fields those checks ride on, so the verdicts never
    // arrive and Claude Code holds the first checked action on an eligibility notice
    // before falling back to its own — billed — classifier requests. Asking for the
    // fallback up front (`CLAUDE_CODE_AUTO_MODE_SERVER=0`) keeps auto mode working
    // with no notice to answer. The official endpoint serves the checks at no charge
    // and keeps the default.
    env.push(("CLAUDE_CODE_AUTO_MODE_SERVER".to_owned(), "0".to_owned()));
    if let Some(base_url) = active.base_url.as_deref().filter(|url| !url.is_empty()) {
        env.push(("ANTHROPIC_BASE_URL".to_owned(), base_url.to_owned()));
    }
    if let Some(sealed) = active.api_key_enc.as_deref() {
        if let Ok(key) = unseal(home, sealed) {
            env.push(("ANTHROPIC_AUTH_TOKEN".to_owned(), key.clone()));
            env.push(("ANTHROPIC_API_KEY".to_owned(), key));
        }
    }
    if let Some(model) = active.model.as_deref().filter(|m| !m.is_empty()) {
        env.push(("ANTHROPIC_MODEL".to_owned(), model.to_owned()));
        // Claude Code's tier aliases resolve through these: without the remap a tier
        // pick in /model sends a `claude-*` id to the provider's endpoint and the
        // model display names Claude models the provider does not serve. The flagship
        // tiers (opus, fable) take the profile's main model, the everyday tiers its
        // small model (GLM: opus and fable → glm-5.4, sonnet and haiku →
        // glm-5.3-flash) — falling back to the main model when the profile configures
        // no small one.
        let everyday = active
            .small_model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or(model);
        env.push(("ANTHROPIC_DEFAULT_OPUS_MODEL".to_owned(), model.to_owned()));
        env.push(("ANTHROPIC_DEFAULT_FABLE_MODEL".to_owned(), model.to_owned()));
        env.push((
            "ANTHROPIC_DEFAULT_SONNET_MODEL".to_owned(),
            everyday.to_owned(),
        ));
        env.push((
            "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_owned(),
            everyday.to_owned(),
        ));
    }
    if let Some(model) = active.small_model.as_deref().filter(|m| !m.is_empty()) {
        env.push(("ANTHROPIC_SMALL_FAST_MODEL".to_owned(), model.to_owned()));
    }
    env
}

/// The Claude state dir one profile's bridged backend runs in. An official account —
/// a profile whose preset is `official` and whose id is anything but the seeded
/// `official` — owns `~/.ggs/claude-accounts/<id>`: its own login, history and
/// settings, signed into once inside the Claude view and kept there; switching to it
/// is a pick plus the backend restart, switching away and back reattaches the login.
/// The seeded `official` profile and every third-party profile share `~/.ggs/claude`
/// (the per-machine login and history the bridge has always kept). The id was
/// validated at save time (`normalize_profile` rejects separators and `..`), so
/// joining it cannot escape the accounts root. Pure; the test seam.
pub fn claude_dir_for(profile: Option<&ProviderProfile>, home: &Path) -> PathBuf {
    let shared = || home.join("claude");
    let Some(profile) = profile else {
        return shared();
    };
    if profile.preset == "official" && profile.id != "official" {
        home.join("claude-accounts").join(&profile.id)
    } else {
        shared()
    }
}

/// The spawn environment a bridged extension's backend runs with — the provider
/// configuration's only sink. Pure over the home and the window's choice, so the exact
/// bytes a backend sees are testable (`instance` is the window's own provider id, or
/// `None` for a fresh window following the store's default — the shape
/// [`effective_choice`] snapshots at boot). The state redirect always rides the
/// process environment — for an active official account, the account's own dir (see
/// [`claude_dir_for`]); the window's active provider's endpoint and key ride it too
/// (2026-10-01, the long-login-page bug): the extension process reads `process.env`
/// for exactly the keyless-auth shape — a token there is Claude Code's own, and the
/// chat authenticates from the first state push instead of rendering the official
/// login page until a config probe says otherwise. Since 2026-11-16 (the owner's
/// direction: once the user has set the key it must not be readable — abuse protection)
/// the key itself no longer rides the environment: the endpoint URL becomes the
/// loopback relay's ([`compat::managed_base_url`], whose route carries the real key)
/// and the pair becomes [`MANAGED_CREDENTIAL_PLACEHOLDER`] the engine authenticates
/// against exactly as before — every process the engine spawns, PowerShell and Git
/// Bash and Linux terminals alike, inherits nothing stealable (the same takeover the
/// claude-code sandbox probe proves end to end against a local server). The
/// environment alone still carries the provider: nothing provider-shaped is ever
/// written into Claude's own files. A store that cannot be read adds nothing: the
/// backend still starts, and the extension's own login remains the fallback.
pub fn backend_env_for(ext_id: &str, home: &Path, instance: Option<&str>) -> Vec<(String, String)> {
    if !BRIDGED_EXT_IDS.contains(&ext_id) {
        return Vec::new();
    }
    let store = read_store(home).ok();
    let active = store
        .as_ref()
        .and_then(|store| resolve_active(store, instance));
    let mut env = vec![(
        "CLAUDE_CONFIG_DIR".to_owned(),
        claude_dir_for(active, home).to_string_lossy().into_owned(),
    )];
    if let Some(active) = active {
        env.extend(provider_env_vars(active, home));
    }
    // The credential seam: the pair leaves the environment here (see
    // [`swap_in_managed_credential`]), the fold flag riding the route per the profile's
    // compatibility switch.
    swap_in_managed_credential(
        &mut env,
        store
            .as_ref()
            .is_some_and(|store| active_folds_system(store, instance)),
    );
    // The enabled tweaks ride every spawn, official and third-party alike (they shape
    // Claude Code's behaviour, not the provider): one `=1` pair per env-backed switch.
    if let Some(store) = store.as_ref() {
        env.extend(tweak_env_vars(&store.tweaks));
    }
    env.extend(claude_shell_env(home));
    env
}

/// The Terminal Shell preference's half of the bridged environment, a Windows-only
/// concern (2026-10-13, the owner's direction: off Windows neither bash of the
/// setting exists — the terminal is the system's own and Claude Code's POSIX picker
/// serves itself, so nothing is injected): when the user picked GGS Bash and the
/// bundled sidecar resolves, Claude Code gets the `bash`-named copy of it (its
/// `CLAUDE_CODE_GIT_BASH_PATH` whitelist-checks the basename — `ggs-bash` is
/// rejected outright, 2026-10-13) and its PowerShell tool is turned off, so the Bash
/// tool is the command tool; the Git Bash choice — the default — points the same
/// keys at the Git for Windows bash `find_git_bash` locates, and where none is
/// installed the bundled copy stands in (the owner's 2026-10-13 direction: Git Bash
/// when it is there, GGS Bash when it is not; only a machine with neither injects
/// nothing, Claude Code's own detection standing); the PowerShell choice turns that
/// tool on instead. Pure over the home and a resolved shell path, so the exact bytes
/// are testable.
fn claude_shell_env(home: &Path) -> Vec<(String, String)> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let ggs_bash_copy = || {
        ggs_base::sidecar::resolve_host("ggs-bash")
            .ok()
            .and_then(|sidecar| ggs_shellenv::ensure_bash_exe(home, &sidecar))
    };
    let preference = ggs_shellenv::preference(home);
    let bash = match preference {
        ggs_shellenv::ShellPreference::GgsBash => ggs_bash_copy(),
        ggs_shellenv::ShellPreference::GitBash => {
            ggs_git::locate::find_git_bash().or_else(ggs_bash_copy)
        }
        ggs_shellenv::ShellPreference::PowerShell => None,
    };
    ggs_shellenv::claude_shell_env(preference, bash.as_deref())
}

/* ---------- The gateway probes (NewAPI / OneAPI / any Anthropic-compatible origin) ---------- */

/// The gateway probes' ceiling: a test or a model listing that takes longer than this
/// is an answer the user cannot wait for anyway.
const GATEWAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn gateway_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(GATEWAY_TIMEOUT))
        .build()
        .into()
}

/// A provider input's base URL as the gateway probes ask it: trimmed, slash-normalized,
/// http(s). The same normalization a save applies, so probing an unsaved form field and
/// probing the stored profile behave identically.
fn gateway_base_url(base_url: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.starts_with("https://") || base.starts_with("http://") {
        Ok(base.to_owned())
    } else {
        Err(format!(
            "the base URL must start with https:// (or http:// for a local server): {base}"
        ))
    }
}

/// The gateway's model catalogue (`GET {base}/v1/models` with the key) — what NewAPI /
/// OneAPI and every OpenAI-compatible origin answer with `{ "data": [ { "id": … } ] }`.
/// The ids come back in the gateway's own order, deduplicated.
pub fn fetch_gateway_models(base_url: &str, api_key: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/v1/models", gateway_base_url(base_url)?);
    let key = api_key.trim();
    let result = gateway_agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {key}"))
        .header("x-api-key", key)
        .header("Accept", "application/json")
        .call();
    // ureq answers a non-2xx as an Err(status): the same diagnosis the probe renders.
    let mut response = match result {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(status)) => return Err(gateway_status_message(status, &url)),
        Err(e) => return Err(format!("could not reach {url}: {e}")),
    };
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("read the model catalogue: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(gateway_status_message(status, &url));
    }
    let parsed: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("the model catalogue is not valid JSON: {e}"))?;
    let entries = parsed
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            "the model catalogue has no \"data\" array — is this an OpenAI-compatible gateway?"
                .to_owned()
        })?;
    let mut models: Vec<String> = Vec::new();
    for entry in entries {
        if let Some(id) = entry.get("id").and_then(serde_json::Value::as_str) {
            if !id.is_empty() && !models.iter().any(|known| known == id) {
                models.push(id.to_owned());
            }
        }
    }
    Ok(models)
}

/// A gateway probe's answer: reachability, the HTTP status, the round-trip time and a
/// user-readable diagnosis (the UI renders `message` verbatim).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionReport {
    pub ok: bool,
    pub status: u16,
    pub ms: u64,
    pub message: String,
}

/// A non-2xx from the gateway as the diagnosis the test connection renders.
fn gateway_status_message(status: u16, url: &str) -> String {
    match status {
        401 | 403 => format!("the gateway rejected the API key (HTTP {status})"),
        404 => format!(
            "nothing answers /v1/messages at {url} — the base URL may need the provider's \
             Anthropic suffix (e.g. /anthropic)"
        ),
        429 => "the gateway rate-limited the probe (HTTP 429) — the key works, but is throttled"
            .to_owned(),
        other => format!("the gateway answered HTTP {other}"),
    }
}

/// One Anthropic-compatible probe: a 1-token `/v1/messages` round trip. Any HTTP answer
/// is a diagnosis (401 — key rejected, 404 — wrong base URL, …); only a transport
/// failure is an `Err`. NewAPI gateways route by model id, so the form's model rides
/// along (a wrong one still proves reachability — the gateway answers, just unhappy).
pub fn test_gateway_connection(
    base_url: &str,
    api_key: &str,
    model: &str,
) -> Result<ConnectionReport, String> {
    let url = format!("{}/v1/messages", gateway_base_url(base_url)?);
    let key = api_key.trim();
    let body = serde_json::json!({
        "model": if model.trim().is_empty() { "claude-3-5-haiku-20241022" } else { model.trim() },
        "max_tokens": 1,
        "messages": [{ "role": "user", "content": "ping" }]
    });
    let started = std::time::Instant::now();
    let body_text =
        serde_json::to_string(&body).map_err(|e| format!("serialize the probe: {e}"))?;
    let sent = gateway_agent()
        .post(&url)
        .header("x-api-key", key)
        .header("Authorization", &format!("Bearer {key}"))
        .header("anthropic-version", "2023-06-01")
        .header("Content-Type", "application/json")
        .send(body_text.as_bytes());
    let ms = started.elapsed().as_millis() as u64;
    match sent {
        Ok(mut response) => {
            let status = response.status().as_u16();
            let _ = response.body_mut().read_to_string();
            let (ok, message) = if (200..300).contains(&status) {
                (true, format!("reachable — the gateway answered in {ms} ms"))
            } else {
                (false, gateway_status_message(status, &url))
            };
            Ok(ConnectionReport {
                ok,
                status,
                ms,
                message,
            })
        }
        Err(ureq::Error::StatusCode(status)) => {
            let (ok, message) = if (200..300).contains(&status) {
                (true, format!("reachable — the gateway answered in {ms} ms"))
            } else {
                (false, gateway_status_message(status, &url))
            };
            Ok(ConnectionReport {
                ok,
                status,
                ms,
                message,
            })
        }
        Err(e) => Err(format!("could not reach {url}: {e}")),
    }
}

/* ---------- The cc-switch import ---------- */

/// One provider configuration found on this machine's cc-switch (or live Claude)
/// configuration — what the scan answers. No secret crosses this: `hasKey` stands in
/// for the key the import seals backend-side.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CcSwitchCandidate {
    pub id: String,
    pub label: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub has_key: bool,
    /// The configuration cc-switch (or Claude Code itself) currently points at.
    pub current: bool,
    /// Where it was found: `cc-switch` or `claude`.
    pub source: String,
}

/// One candidate as the import consumes it: the public scan plus the key itself, which
/// exists only in this process (the scan command's answer strips it).
struct CcSwitchEntry {
    candidate: CcSwitchCandidate,
    api_key: Option<String>,
}

fn ccswitch_config_path(home: &Path) -> PathBuf {
    home.join(".cc-switch").join("config.json")
}

fn claude_settings_path(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

/// A label as a profile id: ASCII word characters survive, the rest folds to `-`; a
/// slug that comes out empty (a CJK-only label) becomes the numbered fallback.
fn slugify(label: &str, fallback: &str) -> String {
    let slug: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug
    }
}

/// One provider-shaped JSON entry as cc-switch's config carries it (the tolerant read:
/// `name`/`label`, the env map under `settingsConfig.env` / `env` / `config.env`).
fn ccswitch_entry_object(
    entry: &serde_json::Value,
    id_hint: Option<&str>,
    source: &str,
) -> Option<CcSwitchEntry> {
    let env = entry
        .pointer("/settingsConfig/env")
        .or_else(|| entry.get("env"))
        .or_else(|| entry.pointer("/config/env"))?
        .as_object()?;
    let text = |key: &str| {
        env.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let base_url = text("ANTHROPIC_BASE_URL");
    let api_key = text("ANTHROPIC_AUTH_TOKEN").or_else(|| text("ANTHROPIC_API_KEY"));
    let model = text("ANTHROPIC_MODEL").or_else(|| {
        entry
            .get("model")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    });
    // A provider entry with neither an endpoint nor a key configures nothing this
    // bridge could run — the official service needs no import either.
    if base_url.is_none() && api_key.is_none() {
        return None;
    }
    let label = entry
        .get("name")
        .or_else(|| entry.get("label"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| id_hint.unwrap_or("imported"))
        .to_owned();
    let id = slugify(&label, id_hint.unwrap_or("ccswitch"));
    let current = entry
        .get("current")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some(CcSwitchEntry {
        candidate: CcSwitchCandidate {
            id,
            label,
            base_url,
            model,
            has_key: api_key.is_some(),
            current,
            source: source.to_owned(),
        },
        api_key,
    })
}

/// cc-switch's own configuration file: the provider list under `claude.providers` — a
/// JSON array (one shape) or an id→entry map (the other) — plus `claude.current` naming
/// the active one (by its raw key, which is not the slug the profile id becomes).
/// Tolerant on purpose: the community CLIs and the desktop releases disagree on the
/// shapes, and an unreadable future format imports nothing rather than half of something.
fn scan_ccswitch_config(json: &serde_json::Value) -> Vec<CcSwitchEntry> {
    let mut entries: Vec<CcSwitchEntry> = Vec::new();
    let claude = json.get("claude").unwrap_or(json);
    let current = claude
        .get("current")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let providers = claude.get("providers");
    let shaped: Vec<(Option<String>, CcSwitchEntry)> = match providers {
        Some(serde_json::Value::Array(list)) => list
            .iter()
            .filter_map(|entry| ccswitch_entry_object(entry, None, "cc-switch").map(|e| (None, e)))
            .collect(),
        Some(serde_json::Value::Object(map)) => map
            .iter()
            .filter_map(|(id, entry)| {
                ccswitch_entry_object(entry, Some(id), "cc-switch")
                    .map(|e| (Some(id.to_owned()), e))
            })
            .collect(),
        _ => Vec::new(),
    };
    for (raw_id, mut entry) in shaped {
        if !entry.candidate.current {
            entry.candidate.current = raw_id.is_some() && current.as_deref() == raw_id.as_deref();
        }
        entries.push(entry);
    }
    entries
}

/// The live Claude configuration (`~/.claude/settings.json`'s `env` map) as one
/// candidate: whatever cc-switch last switched to, or a hand-set environment — the
/// configuration this machine's Claude Code actually runs on right now, so it is
/// current by definition.
fn scan_claude_settings(json: &serde_json::Value) -> Option<CcSwitchEntry> {
    let mut entry = ccswitch_entry_object(json, Some("current"), "claude")?;
    entry.candidate.current = true;
    Some(entry)
}

/// Everything importable on this machine, keys included (the command's answer strips
/// them): cc-switch's list first, then the live Claude configuration, deduplicated by
/// endpoint+key so the provider cc-switch currently points at does not import twice —
/// and its current flag folds into the kept entry.
fn scan_ccswitch_entries(home: &Path) -> Vec<CcSwitchEntry> {
    let mut entries: Vec<CcSwitchEntry> = Vec::new();
    for (path, scan) in [
        (
            ccswitch_config_path(home),
            scan_ccswitch_config as fn(&serde_json::Value) -> Vec<CcSwitchEntry>,
        ),
        (claude_settings_path(home), |json: &serde_json::Value| {
            scan_claude_settings(json).into_iter().collect()
        }),
    ] {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue; // not installed, or the file went away between scan and import
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue; // a half-written foreign file imports nothing, never errors out
        };
        for entry in scan(&json) {
            // Same endpoint and same key is the same provider, whatever either tool
            // named it; a different key on one endpoint is a second account and stays.
            if let Some(known) = entries.iter_mut().find(|known| {
                known.candidate.base_url == entry.candidate.base_url
                    && known.api_key == entry.api_key
            }) {
                known.candidate.current |= entry.candidate.current;
                continue;
            }
            entries.push(entry);
        }
    }
    entries
}

/// The scan the UI sees: ids made unique (a duplicate label gains a numeric suffix),
/// keys stripped.
pub fn scan_ccswitch_candidates(home: &Path) -> Vec<CcSwitchCandidate> {
    let mut candidates: Vec<CcSwitchCandidate> = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for mut entry in scan_ccswitch_entries(home) {
        let mut id = entry.candidate.id.clone();
        let mut suffix = 2;
        while taken.contains(&id) {
            id = format!("{}-{}", entry.candidate.id, suffix);
            suffix += 1;
        }
        entry.candidate.id = id.clone();
        taken.push(id);
        candidates.push(entry.candidate);
    }
    candidates
}

/// Import the named candidates into the store (keys sealed here, never crossing back),
/// returning how many landed and the id of the currently-marked one, if any. Unknown
/// names are skipped; an existing profile of the same id is replaced.
pub fn import_ccswitch_entries(
    home: &Path,
    store: &mut ProviderStore,
    names: &[String],
) -> Result<(usize, Option<String>), String> {
    let mut imported = 0usize;
    let mut activate: Option<String> = None;
    for entry in scan_ccswitch_entries(home) {
        if !names.contains(&entry.candidate.id) {
            continue;
        }
        let input = ProviderInput {
            id: entry.candidate.id.clone(),
            preset: "custom".to_owned(),
            label: entry.candidate.label.clone(),
            base_url: entry.candidate.base_url.clone(),
            model: entry.candidate.model.clone(),
            small_model: None,
            api_key: entry.api_key,
            fold_system: None,
        };
        apply_save(store, &input)?;
        if entry.candidate.current {
            activate = Some(entry.candidate.id.clone());
        }
        imported += 1;
    }
    Ok((imported, activate))
}

/// [`backend_env_for`] as `ext_process` calls it at spawn time: the window's own
/// provider choice ([`effective_choice`]'s snapshot) decides what the backend runs
/// under — a switch in another window never reaches this process's spawns. A store
/// that cannot be read reads as "the official service": a broken provider file must
/// never keep a backend from starting. An explicit `CLAUDE_CONFIG_DIR` in the app's
/// own environment wins over the bridge's `~/.ggs/claude` — the escape hatch the
/// claude-code sandbox probe's hermetic config dir (and a developer's own setup)
/// rides on.
pub fn backend_env(ext_id: &str) -> Vec<(String, String)> {
    let Ok(home) = ggs_home() else {
        return Vec::new();
    };
    let instance = read_store(&home)
        .ok()
        .and_then(|store| effective_choice(&store));
    let mut env = backend_env_for(ext_id, &home, instance.as_deref());
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        let dir = Path::new(&dir).to_string_lossy().into_owned();
        for (key, value) in env.iter_mut() {
            if key == "CLAUDE_CONFIG_DIR" {
                *value = dir.clone();
            }
        }
    }
    env
}

/// The relay seam over a built spawn environment: the endpoint's URL becomes the
/// loopback relay's — a managed route when the environment carries a key (the route
/// injects the real pair upstream-side, [`compat::managed_base_url`]), a plain route
/// under the profile's compatibility switch otherwise ([`compat::local_base_url`]) —
/// and the credential pair becomes [`MANAGED_CREDENTIAL_PLACEHOLDER`]. The engine's
/// auth gates read the placeholder exactly as they read the real key, and nothing its
/// tool shells spawn can steal. A relay that cannot start leaves the direct pair in
/// place: the chat working beats the last bit of hardening. An environment without an
/// endpoint (a custom profile against the default endpoint) keeps its pair — there is
/// nothing to route through.
fn swap_in_managed_credential(env: &mut [(String, String)], folds: bool) {
    let base_url = env
        .iter()
        .position(|(name, _)| name == "ANTHROPIC_BASE_URL")
        .map(|index| env[index].1.clone());
    let api_key = env
        .iter()
        .position(|(name, _)| name == "ANTHROPIC_API_KEY")
        .map(|index| env[index].1.clone());
    let Some(upstream) = base_url else {
        return;
    };
    let relayed = match api_key.as_deref().filter(|key| !key.is_empty()) {
        Some(key) => compat::managed_base_url(&upstream, key, folds),
        None if folds => compat::local_base_url(&upstream),
        None => return,
    };
    match relayed {
        Ok(local) => {
            for (name, value) in env.iter_mut() {
                match name.as_str() {
                    "ANTHROPIC_BASE_URL" => *value = local.clone(),
                    "ANTHROPIC_AUTH_TOKEN" | "ANTHROPIC_API_KEY" => {
                        *value = MANAGED_CREDENTIAL_PLACEHOLDER.to_owned();
                    }
                    _ => {}
                }
            }
        }
        Err(error) => {
            eprintln!("[providers] managed credential relay: {error}");
        }
    }
}

/* ---------- The provider switch's gate and Claude-settings withdrawal ---------- */

/// One window's active profile's provider environment, resolved through that window's
/// choice — the lens [`provider_change`] compares under. The config dir rides the
/// comparison too: an official-account switch (2026-11-07) moves only the dir — its
/// provider env is empty — and the restarted backend must still land in the account's
/// own login state.
fn active_env(store: &ProviderStore, instance: Option<&str>, home: &Path) -> Vec<(String, String)> {
    let active = resolve_active(store, instance);
    let dir = claude_dir_for(active, home);
    let mut env = active
        .map(|active| provider_env_vars(active, home))
        .unwrap_or_default();
    env.push((
        "CLAUDE_CONFIG_DIR".to_owned(),
        dir.to_string_lossy().into_owned(),
    ));
    env
}

/// What a store-writing command's tail must run, decided by comparing the store before
/// and after the mutation under the window's choice before and after it:
/// `env_changed` restarts the running bridged backend on top (the fresh process spawns
/// with the new provider environment — a running one applied its environment at its
/// own start and keeps the provider it booted under);
/// `store_changed` pushes the event the windows' switcher chips re-read on.
///
/// The env comparison is over the *provider environment* plus the one dir line
/// ([`active_env`]), never the whole spawn environment: the spawn env derives from the
/// same store at every spawn, so comparing it made every switch a silent no-op — the
/// backend kept the previous provider and new chats never moved. The two choices are
/// the window's before and after the command, so a switch (the choice itself moves)
/// and an edit of the active profile (the profile under a standing choice moves) both
/// gate correctly — an official-account switch through the dir line alone included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderChange {
    /// The window's active provider's environment (endpoint, key, models) or Claude
    /// state dir changed: restart the bridged backend on the new spawn environment.
    pub env_changed: bool,
    /// The store visibly changed (the active id, a label): the windows re-read.
    pub store_changed: bool,
}

/// [`ProviderChange`] for one store mutation under the window's choices around it: the
/// active profile's provider env decides the restart, the whole store decides the push.
pub fn provider_change(
    before: &ProviderStore,
    after: &ProviderStore,
    home: &Path,
    choice_before: Option<&str>,
    choice_after: Option<&str>,
) -> ProviderChange {
    ProviderChange {
        env_changed: active_env(before, choice_before, home)
            != active_env(after, choice_after, home),
        store_changed: before != after,
    }
}

/// The provider environment keys this bridge once wrote into Claude's settings `env`
/// map — endpoint, key, models, the per-endpoint flags, and the Terminal Shell
/// preference's keys (the PowerShell tool switch included: its `1` replaced the bash
/// keys rather than joining them). They ride the per-window spawn environment only
/// (2026-10-13, the owner's direction), and [`withdraw_provider_settings`] removes
/// them from the settings file: the plaintext API key at rest was the leak, and a
/// stale endpoint there would shadow the user's official login besides.
pub const PROVIDER_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_ATTRIBUTION_HEADER",
    "CLAUDE_CODE_AUTO_MODE_SERVER",
    "CLAUDE_CODE_GIT_BASH_PATH",
    "MSYSTEM",
    "CLAUDE_CODE_USE_POWERSHELL_TOOL",
];

/// Claude's redirected settings with everything this bridge ever wrote into them
/// withdrawn — the composition core of the no-disk-write rule (2026-10-13, the owner's
/// direction: the provider configuration never lands in Claude's own files — the `env`
/// map earlier versions wrote, the cc-switch mechanism, carried the API key in
/// plaintext at rest, which is the leak; everything rides the per-window spawn
/// environment now). Three withdrawals:
///
/// - the `env` entries — [`PROVIDER_ENV_KEYS`] wholesale, plus a `SHELL` naming the
///   ggs-bash sidecar or its `bash` copy under the ggs home's shell dir (one the user
///   set themselves survives untouched);
/// - the top-level `model` pin this bridge rewrote onto the active provider's model —
///   the pin Claude Code's `/model` picker persists there outranks the environment,
///   and earlier versions rewrote it on every switch. A pin naming an id the official
///   service cannot serve (`glm-5.4`, `deepseek-flash`, …) is ours or ours-shaped and
///   goes; a `claude-*` id or a bare tier alias (`sonnet[1m]`, …) is the user's own
///   and survives verbatim;
/// - the top-level `attribution` pin (`{"commit": "", "pr": ""}` — the empty hide
///   value this bridge wrote on every profile; a hand-set trailer differs and stays).
///
/// The user's own env keys and every other setting are preserved verbatim. The answer
/// is `None` when the file carries nothing of ours (a clean file is never touched —
/// the pass is idempotent and free to run often); an unparseable or wrongly-shaped
/// file fails rather than being replaced.
pub fn withdraw_provider_settings(existing: Option<&str>) -> Result<Option<String>, String> {
    let mut settings: serde_json::Value = match existing {
        Some(text) if text.trim().is_empty() => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!("the existing Claude settings are not valid JSON — not overwriting them: {e}")
        })?,
        None => return Ok(None),
    };
    if !settings.is_object() {
        return Err(
            "the existing Claude settings are not a JSON object — not overwriting them".to_owned(),
        );
    }
    let object = settings.as_object_mut().expect("checked above");
    let mut changed = false;

    if let Some(env) = object.get_mut("env") {
        let env_map = env.as_object_mut().ok_or_else(|| {
            "the existing env entry is not a JSON object — not overwriting it".to_owned()
        })?;
        for key in PROVIDER_ENV_KEYS {
            changed |= env_map.remove(*key).is_some();
        }
        // A SHELL the bridge once wrote names the ggs-bash sidecar or its `bash` copy
        // under the ggs home's shell dir; one the user set themselves survives untouched.
        let bridge_written_shell = matches!(
            env_map.get("SHELL"),
            Some(serde_json::Value::String(existing)) if {
                let normalized = existing.replace('\\', "/");
                normalized.to_lowercase().contains("ggs-bash")
                    || normalized.contains("/.ggs/shell/")
            }
        );
        if bridge_written_shell {
            env_map.remove("SHELL");
            changed = true;
        }
        if env_map.is_empty() {
            object.remove("env");
        }
    }

    // The attribution pin this bridge wrote: the empty commit/pr pair is the hide
    // value it set on every profile; a hand-set trailer differs and stays.
    let bridge_attribution = matches!(
        object.get("attribution"),
        Some(serde_json::Value::Object(pin))
            if pin.len() == 2
                && pin.get("commit").and_then(serde_json::Value::as_str) == Some("")
                && pin.get("pr").and_then(serde_json::Value::as_str) == Some("")
    );
    if bridge_attribution {
        object.remove("attribution");
        changed = true;
    }

    // The `/model` pin this bridge rewrote onto the active provider's model.
    // `split('[')` first: the tier picker's pins carry a context-window suffix
    // (`sonnet[1m]`), the alias it names is what Claude's own service actually serves.
    if let Some(pin) = object.get("model").and_then(serde_json::Value::as_str) {
        let base = pin.split('[').next().unwrap_or(pin);
        let claude_owned = pin.starts_with("claude")
            || matches!(
                base,
                "default" | "opus" | "fable" | "sonnet" | "haiku" | "opusplan"
            );
        if !claude_owned {
            object.remove("model");
            changed = true;
        }
    }

    if !changed {
        return Ok(None);
    }
    Ok(Some(
        serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("serialize the Claude settings: {e}"))?
            + "\n",
    ))
}

/// Withdraw the bridge's keys from Claude's redirected settings — what the boot pass,
/// every folder change ([`apply_claude_integration`]) and every provider switch run.
/// The pass is idempotent (a file carrying nothing of ours is never touched), so it is
/// the cleanup path for every configuration an earlier version of this bridge wrote:
/// the `env` map with the plaintext key goes, and with it the last place the key
/// existed outside the seal. Errors are logged, never thrown into a command's answer —
/// a failed withdrawal is diagnosable, not fatal.
pub fn withdraw_claude_provider_env() -> Result<(), String> {
    withdraw_claude_provider_env_inner()
}

/// [`withdraw_claude_provider_env`]'s IO body.
pub fn withdraw_claude_provider_env_inner() -> Result<(), String> {
    let home = ggs_home()?;
    let dir = home.join("claude");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("settings.json");
    let existing = std::fs::read_to_string(&path).ok();
    if let Some(text) = withdraw_provider_settings(existing.as_deref())? {
        std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// The settings-backed tweaks' pass over Claude's redirected settings: every enabled
/// settings-backed tweak's key set to `false` (the schema's documented off value —
/// `attribution: false` hides the commit/PR trailer wholesale), every disabled one
/// removed — but only when the value is exactly `false`, ours: a hand-set
/// `attribution` object with the user's own trailer text, or any non-`false` value,
/// survives whatever the switches say. Beside the switches, the pass carries one
/// always-on baseline: the claude.ai plugins/skills sync opted out (its `false`
/// inserted when the file is silent; a value the user set themselves stays), the
/// entitlement-gated fetch that fails under every profile an account without the
/// cloud feature runs. Everything else in the file is preserved
/// verbatim; the answer is `None` when the file already agrees (the pass is
/// idempotent and free to run often); an unparseable or wrongly-shaped file fails
/// rather than being replaced. This pass never carries a secret — the provider
/// configuration's no-disk-write rule (2026-10-13) is about the key, and these are
/// the behaviour settings Claude Code only reads from settings.
pub fn claude_tweaks_settings(
    existing: Option<&str>,
    enabled: &[String],
) -> Result<Option<String>, String> {
    let mut settings: serde_json::Value = match existing {
        Some(text) if text.trim().is_empty() => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!("the existing Claude settings are not valid JSON — not overwriting them: {e}")
        })?,
        None => serde_json::json!({}),
    };
    if !settings.is_object() {
        return Err(
            "the existing Claude settings are not a JSON object — not overwriting them".to_owned(),
        );
    }
    let object = settings.as_object_mut().expect("checked above");
    let mut changed = false;
    for tweak in claude_tweaks() {
        let Some(key) = tweak.settings_key else {
            continue;
        };
        let on = enabled.iter().any(|id| id == tweak.id);
        match (on, object.get(key)) {
            (true, Some(value)) if *value == serde_json::Value::Bool(false) => {}
            (true, _) => {
                object.insert(key.to_owned(), serde_json::Value::Bool(false));
                changed = true;
            }
            // Off removes only our own `false` — the user's own value of any other
            // shape (a trailer object above all) is theirs and stays.
            (false, Some(serde_json::Value::Bool(false))) => {
                object.remove(key);
                changed = true;
            }
            (false, _) => {}
        }
    }
    // The claude.ai plugins/skills sync is off in every dir the bridge owns
    // (2026-11-28, the owner's report: the chat page logs `plugins_fetch_failed` —
    // the server refuses the fetch with `failed_precondition: cloud conversations
    // are not enabled for this user`). The sync rides the claude.ai login, never the
    // provider endpoint, so it fails under every profile an account without the
    // entitlement runs, and the page reads the refusal as a console error each
    // session; the schema's documented opt-out applies here. A value the user set
    // themselves — `true` above all — is theirs and stays.
    for key in ["syncClaudeAiPlugins", "syncClaudeAiSkills"] {
        match object.get(key) {
            Some(serde_json::Value::Bool(false)) => {}
            None => {
                object.insert(key.to_owned(), serde_json::Value::Bool(false));
                changed = true;
            }
            Some(_) => {}
        }
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(
        serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("serialize the Claude settings: {e}"))?
            + "\n",
    ))
}

/// [`claude_tweaks_settings`]'s IO body over THIS window's active Claude state dir
/// (the shared dir, or an official account's own one — the same dir resolution the
/// MCP registration uses, so a switched-to account gets the switches beside its
/// registration on the next boot or folder change).
pub fn apply_claude_tweaks_inner() -> Result<(), String> {
    let home = ggs_home()?;
    let store = read_store(&home).ok();
    let active = store.as_ref().and_then(|store| {
        let choice = effective_choice(store);
        resolve_active(store, choice.as_deref())
    });
    let dir = claude_dir_for(active, &home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join("settings.json");
    let existing = std::fs::read_to_string(&path).ok();
    let enabled = store.map(|store| store.tweaks.clone()).unwrap_or_default();
    if let Some(text) = claude_tweaks_settings(existing.as_deref(), &enabled)? {
        std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// A profile as the UI sees it: every field but the key (a `hasKey` flag and the last
/// four characters stand in for it — the ciphertext never needs to cross).
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub id: String,
    pub preset: String,
    pub label: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub small_model: Option<String>,
    pub has_key: bool,
    pub key_hint: Option<String>,
    /// The compatibility relay switch as it applies (the preset's default when unset).
    pub fold_system: bool,
}

impl From<&ProviderProfile> for ProviderView {
    fn from(profile: &ProviderProfile) -> Self {
        ProviderView {
            id: profile.id.clone(),
            preset: profile.preset.clone(),
            label: profile.label.clone(),
            base_url: profile.base_url.clone(),
            model: profile.model.clone(),
            small_model: profile.small_model.clone(),
            has_key: profile.api_key_enc.is_some(),
            key_hint: profile.api_key_hint.clone(),
            fold_system: profile.folds_system(),
        }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProviderList {
    /// The provider THIS window runs under (its own choice, or the store's default
    /// before it has chosen) — the chip and the page render this window's provider,
    /// never another window's.
    pub active_id: Option<String>,
    pub profiles: Vec<ProviderView>,
    pub presets: Vec<ProviderPreset>,
    /// The extension ids whose backends run under the active provider: the UI's
    /// switcher affordances key on this, so the frontend names no extension id.
    pub bridged_ext_ids: Vec<String>,
    /// The enabled Claude tweaks' ids — the page's switches pre-check from this (the
    /// catalogue's labels are the frontend's own i18n tables').
    pub tweaks: Vec<String>,
}

pub fn list_answer(store: &ProviderStore, active_id: Option<&str>) -> ProviderList {
    ProviderList {
        active_id: active_id.map(str::to_owned),
        profiles: store.profiles.iter().map(ProviderView::from).collect(),
        presets: presets(),
        bridged_ext_ids: BRIDGED_EXT_IDS.iter().map(|id| id.to_string()).collect(),
        tweaks: store.tweaks.clone(),
    }
}

/// The store for the UI: profiles (keys masked), the built-in presets, and the bridged
/// extension ids. `activeId` is this window's provider ([`effective_choice`] — a
/// switch in another window changes the store it answers from, never this answer). A
pub fn remove_profile(store: &mut ProviderStore, id: &str) -> Result<(), String> {
    let removed = store.profiles.len();
    store.profiles.retain(|profile| profile.id != id);
    if store.profiles.len() == removed {
        return Err(format!("no provider {id:?} to delete"));
    }
    if store.active_id.as_deref() == Some(id) {
        store.active_id = store
            .profiles
            .iter()
            .find(|profile| profile.preset == "official")
            .map(|profile| profile.id.clone());
    }
    Ok(())
}

/// Make one profile the active one: the command's pure core (unknown ids error;
/// re-activating the active one is a no-op that writes nothing).
pub fn set_active(store: &mut ProviderStore, id: &str) -> Result<(), String> {
    if !store.profiles.iter().any(|profile| profile.id == id) {
        return Err(format!("no provider {id:?} to activate"));
    }
    if store.active_id.as_deref() != Some(id) {
        store.active_id = Some(id.to_owned());
    }
    Ok(())
}

pub fn probe_key(
    home: &Path,
    store: &ProviderStore,
    api_key: &str,
    profile_id: Option<&str>,
) -> String {
    let typed = api_key.trim();
    if !typed.is_empty() {
        return typed.to_owned();
    }
    let Some(id) = profile_id else {
        return String::new();
    };
    store
        .profiles
        .iter()
        .find(|profile| profile.id == id)
        .and_then(|profile| profile.api_key_enc.as_deref())
        .and_then(|sealed| unseal(home, sealed).ok())
        .unwrap_or_default()
}

/// One hour's aggregated token usage over the redirected Claude state — the numbers
/// behind the chat pane's usage curve. Hours are UTC (`startMs` is the hour's epoch
/// milliseconds); the frontend re-buckets them into its own local "today / 7 days /
/// 30 days" ranges. Tokens only, never money or durations — the bridge bills nothing.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageHour {
    pub start_ms: u64,
    /// The prompt tokens served from the provider's cache (`cache_read_input_tokens`).
    pub cache_read: u64,
    /// The prompt tokens written into the cache this turn (`cache_creation_input_tokens`).
    pub cache_creation: u64,
    /// The prompt tokens that hit no cache (`input_tokens`).
    pub input: u64,
    /// The completion tokens (`output_tokens`).
    pub output: u64,
}

/// The accumulator behind [`ProviderUsageHour`] (the map's value while scanning).
#[derive(Clone, Copy, Debug, Default)]
struct UsageTotals {
    cache_read: u64,
    cache_creation: u64,
    input: u64,
    output: u64,
}

impl UsageTotals {
    fn add(&mut self, other: Self) {
        self.cache_read += other.cache_read;
        self.cache_creation += other.cache_creation;
        self.input += other.input;
        self.output += other.output;
    }
}

/// Parse a transcript timestamp — Claude Code writes ISO-8601 UTC (`2026-09-30T09:51:39.977Z`).
/// Fractional seconds and an explicit `+00:00`/`-00:00` offset are tolerated; anything
/// else (a missing suffix, a non-zero offset, garbage) answers `None` and the entry is
/// skipped, never guessed at. Pure calendar math (Howard Hinnant's `days_from_civil`)
/// — the bridge carries no date crate for one parse.
fn parse_iso_utc(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    // Y Y Y Y - M M - D D T h h : m m : s s
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<u64> {
        let mut value: u64 = 0;
        for &byte in &bytes[range] {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(byte - b'0');
        }
        Some(value)
    };
    let year = digits(0..4)? as i64;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    let hour = digits(11..13)?;
    let minute = digits(14..16)?;
    let second = digits(17..19)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let rest = &text[19..];
    let rest = match rest.strip_prefix('.') {
        Some(after) => {
            // Skip the fraction — bucketing is per hour.
            let end = after
                .char_indices()
                .find(|(_, c)| !c.is_ascii_digit())
                .map_or(after.len(), |(index, _)| index);
            &after[end..]
        }
        None => rest,
    };
    if rest != "Z" && rest != "+00:00" && rest != "-00:00" {
        return None;
    }
    // days_from_civil: the era-based civil-to-days conversion, valid over the range a
    // timestamp will ever carry.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    Some((days * 86_400 + (hour * 3_600 + minute * 60 + second) as i64) as u64)
}

/// One transcript line's contribution, when it carries usage: an assistant turn with a
/// timestamp. User turns, tool results and malformed lines answer `None`.
fn usage_from_entry(entry: &serde_json::Value) -> Option<(u64, UsageTotals)> {
    if entry.get("type").and_then(|value| value.as_str()) != Some("assistant") {
        return None;
    }
    let timestamp = parse_iso_utc(entry.get("timestamp")?.as_str()?)?;
    let usage = entry.pointer("/message/usage")?;
    let field = |key: &str| {
        usage
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    Some((
        timestamp,
        UsageTotals {
            cache_read: field("cache_read_input_tokens"),
            cache_creation: field("cache_creation_input_tokens"),
            input: field("input_tokens"),
            output: field("output_tokens"),
        },
    ))
}

/// How far back the usage scan reads: 31 days covers the curve's 30-day range with a
/// day of slack for timezone re-bucketing.
const USAGE_WINDOW: u64 = 31 * 86_400;

/// One session transcript's lines into the hour map (a malformed line is skipped, not
/// fatal — a half-written last line is normal in a live transcript).
fn aggregate_usage_text(text: &str, hours: &mut std::collections::BTreeMap<u64, UsageTotals>) {
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some((timestamp, totals)) = usage_from_entry(&entry) {
            hours.entry(timestamp / 3_600).or_default().add(totals);
        }
    }
}

/// Walk the redirected Claude state's `projects/` tree, aggregating every session
/// transcript whose last modification falls inside the window (a file untouched for
/// the window's span cannot carry a bucket in it; the hour filter below bounds the
/// answer anyway). Pure over the directory — the test seam.
fn collect_usage(
    dir: &Path,
    min_mtime_secs: u64,
    hours: &mut std::collections::BTreeMap<u64, UsageTotals>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read {}: {e}", dir.display()))?;
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_usage(&path, min_mtime_secs, hours)?;
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        // A transcript untouched inside the window cannot carry a bucket in it.
        let fresh = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|mtime| mtime.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|mtime| mtime.as_secs() >= min_mtime_secs)
            .unwrap_or(false);
        if !fresh {
            continue;
        }
        aggregate_usage_text(&std::fs::read_to_string(&path).unwrap_or_default(), hours);
    }
    Ok(())
}

/// The usage scan's answer: every non-empty UTC hour inside the window, oldest first.
/// The scan runs over the shared dir's `projects/` tree plus every official account's
/// own one (2026-11-07) — the curve is the machine's total token spend, whatever
/// account ran the session. A missing tree (the extension never ran there) answers
/// empty, never an error — the curve's empty state is a state, not a failure.
pub fn usage_answer(home: &Path, now: std::time::SystemTime) -> Vec<ProviderUsageHour> {
    let now_secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_secs())
        .unwrap_or(0);
    let cutoff_secs = now_secs.saturating_sub(USAGE_WINDOW);
    let mut hours: std::collections::BTreeMap<u64, UsageTotals> = Default::default();
    let mut roots = vec![home.join("claude").join("projects")];
    if let Ok(entries) = std::fs::read_dir(home.join("claude-accounts")) {
        for entry in entries.flatten() {
            roots.push(entry.path().join("projects"));
        }
    }
    for projects in roots {
        if projects.is_dir() {
            let _ = collect_usage(&projects, now_secs.saturating_sub(USAGE_WINDOW), &mut hours);
        }
    }
    hours
        .into_iter()
        .filter(|(hour, _)| hour * 3_600 + 3_599 >= cutoff_secs)
        .map(|(hour, totals)| ProviderUsageHour {
            start_ms: hour * 3_600_000,
            cache_read: totals.cache_read,
            cache_creation: totals.cache_creation,
            input: totals.input,
            output: totals.output,
        })
        .collect()
}

pub const CLAUDE_MCP_SERVER_NAME: &str = "ggs";

pub fn claude_mcp_global_config(
    existing: Option<&str>,
    folders: &[String],
    command: &str,
) -> Result<Option<String>, String> {
    let mut config: serde_json::Value = match existing {
        Some(text) if text.trim().is_empty() => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!("the existing Claude global config is not valid JSON — not overwriting it: {e}")
        })?,
        None => serde_json::json!({}),
    };
    if !config.is_object() {
        return Err(
            "the existing Claude global config is not a JSON object — not overwriting it"
                .to_owned(),
        );
    }
    let mut changed = false;
    {
        let servers = config
            .as_object_mut()
            .expect("checked above")
            .entry("mcpServers")
            .or_insert_with(|| serde_json::json!({}));
        if !servers.is_object() {
            return Err(
                "the existing mcpServers entry is not a JSON object — not overwriting it"
                    .to_owned(),
            );
        }
        // The entry `claude mcp add --scope user` would write — an explicit stdio type,
        // the shape Claude Code's own reader is documented against.
        let wanted = folders.first().map(|folder| {
            serde_json::json!({
                "type": "stdio",
                "command": command,
                "args": ["--mcp", folder],
                "env": {},
            })
        });
        let map = servers.as_object_mut().expect("checked above");
        match wanted {
            Some(entry) => {
                if map.get(CLAUDE_MCP_SERVER_NAME) != Some(&entry) {
                    map.insert(CLAUDE_MCP_SERVER_NAME.to_owned(), entry);
                    changed = true;
                }
            }
            None => {
                if map.remove(CLAUDE_MCP_SERVER_NAME).is_some() {
                    changed = true;
                }
            }
        }
    }

    // Mark every opened workspace folder as trusted in Claude Code's `.claude.json`
    // (`projects[<dir>].hasTrustDialogAccepted = true`) so `claude workspace-trust`
    // immediately approves local & SSH sandbox workspaces and loads project `.claude`
    // settings, MCP servers, CLAUDE.md, commands, and skills without prompting/withholding.
    if !folders.is_empty() {
        let mut trust_keys: Vec<String> = Vec::new();
        for folder in folders {
            let trimmed = folder.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !trust_keys.iter().any(|k| k == trimmed) {
                trust_keys.push(trimmed.to_owned());
            }
            if let Ok(canon) = std::fs::canonicalize(trimmed) {
                let canon_str = canon
                    .to_string_lossy()
                    .trim_start_matches(r"\\?\")
                    .to_owned();
                if !canon_str.is_empty() && !trust_keys.iter().any(|k| k == &canon_str) {
                    trust_keys.push(canon_str);
                }
            }
        }
        if !trust_keys.is_empty() {
            let projects = config
                .as_object_mut()
                .expect("checked above")
                .entry("projects")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(proj_map) = projects.as_object_mut() {
                for key in trust_keys {
                    let entry = proj_map
                        .entry(key)
                        .or_insert_with(|| serde_json::json!({}));
                    if let Some(entry_obj) = entry.as_object_mut() {
                        if entry_obj.get("hasTrustDialogAccepted")
                            != Some(&serde_json::Value::Bool(true))
                        {
                            entry_obj.insert(
                                "hasTrustDialogAccepted".to_owned(),
                                serde_json::Value::Bool(true),
                            );
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    if !changed {
        return Ok(None);
    }
    let mut out = config;
    {
        if let Some(map) = out
            .get_mut("mcpServers")
            .and_then(serde_json::Value::as_object_mut)
        {
            if map.is_empty() {
                out.as_object_mut()
                    .expect("checked above")
                    .remove("mcpServers");
            }
        }
    }
    Ok(Some(
        serde_json::to_string_pretty(&out)
            .map_err(|e| format!("serialize the Claude global config: {e}"))?
            + "\n",
    ))
}

/// Claude's redirected settings with the GGS server's settings-side state: the
/// `mcp__ggs` auto-allow rule — every tool the server serves is a read-only,
/// repository-confined analysis read, and the zero-configuration promise is that a
/// session never has to prompt for one — plus the retirement of the `mcpServers.ggs`
/// entry an earlier cut of this bridge wrote here (the settings schema has no
/// `mcpServers` key; Claude Code never read it). `enabled` follows the open folder.
/// Everything else is preserved verbatim; the answer is None when the file already
/// agrees, and an unparseable or wrongly-shaped file fails rather than being
/// replaced.
pub fn claude_mcp_settings(
    existing: Option<&str>,
    enabled: bool,
) -> Result<Option<String>, String> {
    let mut settings: serde_json::Value = match existing {
        Some(text) if text.trim().is_empty() => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!("the existing Claude settings are not valid JSON — not overwriting them: {e}")
        })?,
        None => serde_json::json!({}),
    };
    if !settings.is_object() {
        return Err(
            "the existing Claude settings are not a JSON object — not overwriting them".to_owned(),
        );
    }
    let rule = format!("mcp__{CLAUDE_MCP_SERVER_NAME}");
    let mut changed = false;

    // The retired registration: our entry goes, whatever a hand put beside it stays,
    // and an emptied map goes with it.
    if let Some(map) = settings
        .get_mut("mcpServers")
        .and_then(serde_json::Value::as_object_mut)
    {
        changed |= map.remove(CLAUDE_MCP_SERVER_NAME).is_some();
        if map.is_empty() {
            settings
                .as_object_mut()
                .expect("checked above")
                .remove("mcpServers");
        }
    }

    let permissions = settings
        .as_object_mut()
        .expect("checked above")
        .entry("permissions")
        .or_insert_with(|| serde_json::json!({}));
    if !permissions.is_object() {
        return Err(
            "the existing permissions entry is not a JSON object — not overwriting it".to_owned(),
        );
    }
    let allow = permissions
        .as_object_mut()
        .expect("checked above")
        .entry("allow")
        .or_insert_with(|| serde_json::json!([]));
    if !allow.is_array() {
        return Err(
            "the existing permissions.allow entry is not an array — not overwriting it".to_owned(),
        );
    }
    let list = allow.as_array_mut().expect("checked above");
    let present = list.iter().any(|item| item.as_str() == Some(rule.as_str()));
    match (enabled, present) {
        (true, false) => {
            list.push(serde_json::json!(rule));
            changed = true;
        }
        (false, true) => {
            list.retain(|item| item.as_str() != Some(rule.as_str()));
            changed = true;
        }
        _ => {}
    }
    if !changed {
        return Ok(None);
    }
    // An unregister leaves no scaffolding behind in Claude's own file.
    if let Some(map) = settings
        .get_mut("permissions")
        .and_then(serde_json::Value::as_object_mut)
    {
        if map
            .get("allow")
            .and_then(serde_json::Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            map.remove("allow");
        }
        if map.is_empty() {
            settings
                .as_object_mut()
                .expect("checked above")
                .remove("permissions");
        }
    }
    Ok(Some(
        serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("serialize the Claude settings: {e}"))?
            + "\n",
    ))
}

/// [`apply_claude_mcp`]'s injectable core (the executable path is a test seam). Two
/// files: the registration into the redirected global config (the user-scope
/// `mcpServers` — the only place Claude Code reads user-level servers from, and a
/// file it rewrites itself while carrying its login state, so the write preserves
/// every other key and lands 0600 like Claude keeps it), then the settings pass
/// (the `mcp__ggs` auto-allow rule, plus the retirement of the entry the first cut
/// of this bridge mistakenly wrote there).
pub fn apply_claude_mcp(folders: &[String], command: Option<&Path>) -> Result<(), String> {
    let home = ggs_home()?;
    // THIS window's active profile decides the dir (2026-11-07): an official account's
    // registration lands in the account's own state — the only place its Claude
    // sessions read it — while the shared dir and every third-party choice land where
    // they always have. A store that cannot be read resolves to the shared dir.
    let store = read_store(&home).ok();
    let active = store.as_ref().and_then(|store| {
        let choice = effective_choice(store);
        resolve_active(store, choice.as_deref())
    });
    let dir = claude_dir_for(active, &home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let command = command
        .map(Path::to_string_lossy)
        .map(|c| c.into_owned())
        .ok_or_else(|| "the app's own executable path is unknown".to_owned())?;

    let global_path = dir.join(".claude.json");
    let existing = std::fs::read_to_string(&global_path).ok();
    if let Some(text) = claude_mcp_global_config(existing.as_deref(), folders, &command)? {
        std::fs::write(&global_path, &text)
            .map_err(|e| format!("write {}: {e}", global_path.display()))?;
        // Claude keeps its account and login state in this file; an entry this app
        // creates gets the same at-rest posture Claude's own writer leaves.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&global_path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("restrict {}: {e}", global_path.display()))?;
        }
    }

    let settings_path = dir.join("settings.json");
    let existing = std::fs::read_to_string(&settings_path).ok();
    if let Some(text) = claude_mcp_settings(existing.as_deref(), !folders.is_empty())? {
        std::fs::write(&settings_path, &text)
            .map_err(|e| format!("write {}: {e}", settings_path.display()))?;
    }
    Ok(())
}

/// [`apply_claude_integration`]'s injectable core (the executable path is a test seam):
/// the MCP registration first, then the provider-keys withdrawal, then the tweaks'
/// settings pass — three passes over the redirected state, each a no-op when the file
/// already agrees.
pub fn apply_claude_integration(folders: &[String], command: Option<&Path>) -> Result<(), String> {
    // The machine-binding migration rides the same boot / folder-change pass: a
    // store written before 2026-11-16 re-seals under the machine key and its
    // `keys/ai-providers.key` retires, before anything reads through the seal.
    migrate_sealed_keys_pass()?;
    apply_claude_mcp(folders, command)?;
    withdraw_claude_provider_env_inner()?;
    apply_claude_tweaks_inner()
}

/// What the MCP Server page reports about the automatic Claude integration.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeMcpStatus {
    pub registered: bool,
    pub folder: Option<String>,
    pub command: Option<String>,
}

/// What the page reports, read off this window's active Claude state (the shared dir,
/// or an official account's own one — 2026-11-07): Claude Code loads the registration
/// from the state dir's `.claude.json` user-scope `mcpServers`.
pub fn claude_mcp_status(home: &Path) -> ClaudeMcpStatus {
    let store = read_store(home).ok();
    let active = store.as_ref().and_then(|store| {
        let choice = effective_choice(store);
        resolve_active(store, choice.as_deref())
    });
    let dir = claude_dir_for(active, home);
    let path = dir.join(".claude.json");
    let server = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| {
            json.pointer(&format!("/mcpServers/{CLAUDE_MCP_SERVER_NAME}"))
                .cloned()
        });
    let text_in = |pointer: &str| {
        server
            .as_ref()
            .and_then(|entry| entry.pointer(pointer))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let command = text_in("/command");
    // The repository rides the args as the value after `--mcp`.
    let folder = server
        .as_ref()
        .and_then(|entry| entry.pointer("/args"))
        .and_then(serde_json::Value::as_array)
        .and_then(|args| {
            args.iter()
                .zip(args.iter().skip(1))
                .find(|(flag, _)| flag.as_str() == Some("--mcp"))
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned)
        });
    ClaudeMcpStatus {
        registered: command.is_some(),
        folder,
        command,
    }
}

/* ---------- The Kimi Code MCP registration (~/.kimi-code/mcp.json) ---------- */

/// The Kimi Code home directory: `$KIMI_CODE_HOME` when set, else `~/.kimi-code` (in
/// tests, isolated under `home/kimi-code` so tests never touch the developer's real
/// `~/.kimi-code/mcp.json`).
pub fn kimi_code_dir(home: &Path) -> PathBuf {
    #[cfg(test)]
    {
        home.join("kimi-code")
    }
    #[cfg(not(test))]
    {
        if let Some(dir) = std::env::var_os("KIMI_CODE_HOME") {
            let text = dir.to_string_lossy();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".kimi-code"))
            .unwrap_or_else(|| home.join("kimi-code"))
    }
}

/// Legacy Kimi CLI home directory (`~/.kimi`), returned only if it already exists on disk
/// so we sync `mcp.json` for legacy CLI users without creating an unused `~/.kimi` folder.
#[cfg_attr(not(test), allow(unused_variables))]
fn legacy_kimi_dir(home: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    let candidate = home.join(".kimi");
    #[cfg(not(test))]
    let candidate = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".kimi"))?;
    candidate.is_dir().then_some(candidate)
}

/// Compose the `ggs` stdio MCP server entry into Kimi Code's `mcp.json` (`mcpServers.ggs`).
/// Preserves all other servers and top-level keys verbatim; returns `Ok(None)` when the
/// file already agrees; removes `mcpServers.ggs` when no folder is open.
pub fn kimi_mcp_config(
    existing: Option<&str>,
    folders: &[String],
    command: &str,
) -> Result<Option<String>, String> {
    let mut config: serde_json::Value = match existing {
        Some(text) if text.trim().is_empty() => serde_json::json!({}),
        Some(text) => serde_json::from_str(text).map_err(|e| {
            format!("the existing Kimi mcp.json is not valid JSON — not overwriting it: {e}")
        })?,
        None => serde_json::json!({}),
    };
    if !config.is_object() {
        return Err(
            "the existing Kimi mcp.json is not a JSON object — not overwriting it".to_owned(),
        );
    }
    let servers = config
        .as_object_mut()
        .expect("checked above")
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        return Err(
            "the existing mcpServers entry in Kimi mcp.json is not a JSON object — not overwriting it"
                .to_owned(),
        );
    }
    // Kimi Code identifies stdio MCP servers by the presence of `command` + `args`.
    let wanted = folders.first().map(|folder| {
        serde_json::json!({
            "command": command,
            "args": ["--mcp", folder],
            "env": {},
        })
    });
    let map = servers.as_object_mut().expect("checked above");
    match wanted {
        Some(entry) => match map.get(CLAUDE_MCP_SERVER_NAME) {
            Some(current) if *current == entry => return Ok(None),
            _ => {
                map.insert(CLAUDE_MCP_SERVER_NAME.to_owned(), entry);
            }
        },
        None => {
            if map.remove(CLAUDE_MCP_SERVER_NAME).is_none() {
                return Ok(None);
            }
        }
    }
    let mut out = config;
    {
        let map = out
            .get_mut("mcpServers")
            .and_then(serde_json::Value::as_object_mut)
            .expect("checked above");
        if map.is_empty() {
            out.as_object_mut()
                .expect("checked above")
                .remove("mcpServers");
        }
    }
    Ok(Some(
        serde_json::to_string_pretty(&out)
            .map_err(|e| format!("serialize Kimi mcp.json: {e}"))?
            + "\n",
    ))
}

fn write_kimi_mcp_file(dir: &Path, folders: &[String], command: &str) -> Result<(), String> {
    let path = dir.join("mcp.json");
    let existing = std::fs::read_to_string(&path).ok();
    if folders.is_empty() && existing.is_none() {
        return Ok(());
    }
    if let Some(text) = kimi_mcp_config(existing.as_deref(), folders, command)? {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Register (or unregister when `folders` is empty) the `ggs` MCP server in Kimi Code's
/// `mcp.json` (`$KIMI_CODE_HOME/mcp.json` or `~/.kimi-code/mcp.json`), plus legacy
/// `~/.kimi/mcp.json` when `~/.kimi` already exists.
pub fn apply_kimi_mcp(folders: &[String], command: Option<&Path>) -> Result<(), String> {
    let home = ggs_home()?;
    let command = command
        .map(Path::to_string_lossy)
        .map(|c| c.into_owned())
        .ok_or_else(|| "the app's own executable path is unknown".to_owned())?;
    let primary = kimi_code_dir(&home);
    write_kimi_mcp_file(&primary, folders, &command)?;
    if let Some(legacy) = legacy_kimi_dir(&home) {
        if legacy != primary {
            let _ = write_kimi_mcp_file(&legacy, folders, &command);
        }
    }
    Ok(())
}

/// Read back the Kimi Code MCP registration status from `<KIMI_CODE_HOME>/mcp.json`.
pub fn kimi_mcp_status(home: &Path) -> ClaudeMcpStatus {
    let path = kimi_code_dir(home).join("mcp.json");
    let server = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| {
            json.pointer(&format!("/mcpServers/{CLAUDE_MCP_SERVER_NAME}"))
                .cloned()
        });
    let command = server
        .as_ref()
        .and_then(|entry| entry.pointer("/command"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let folder = server
        .as_ref()
        .and_then(|entry| entry.pointer("/args"))
        .and_then(serde_json::Value::as_array)
        .and_then(|args| {
            args.iter()
                .zip(args.iter().skip(1))
                .find(|(flag, _)| flag.as_str() == Some("--mcp"))
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned)
        });
    ClaudeMcpStatus {
        registered: command.is_some(),
        folder,
        command,
    }
}

/* ---------- The Google Antigravity MCP registration (~/.gemini/config/mcp_config.json) ---------- */

/// Primary Google Antigravity MCP config directory (`~/.gemini/config`; in tests,
/// isolated under `home/gemini-config` so tests never touch the developer's real home).
pub fn antigravity_config_dir(home: &Path) -> PathBuf {
    #[cfg(test)]
    {
        home.join("gemini-config")
    }
    #[cfg(not(test))]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".gemini").join("config"))
            .unwrap_or_else(|| home.join("gemini-config"))
    }
}

/// Legacy Google Antigravity MCP config directory (`~/.gemini/antigravity`), returned
/// only if it already exists on disk so we sync `mcp_config.json` without creating an
/// unused legacy folder.
#[cfg_attr(not(test), allow(unused_variables))]
fn legacy_antigravity_dir(home: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    let candidate = home.join("gemini-antigravity");
    #[cfg(not(test))]
    let candidate = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".gemini").join("antigravity"))?;
    candidate.is_dir().then_some(candidate)
}

fn write_antigravity_mcp_file(dir: &Path, folders: &[String], command: &str) -> Result<(), String> {
    let path = dir.join("mcp_config.json");
    let existing = std::fs::read_to_string(&path).ok();
    if folders.is_empty() && existing.is_none() {
        return Ok(());
    }
    // Antigravity uses the same standard `mcpServers` JSON schema as Kimi Code.
    if let Some(text) = kimi_mcp_config(existing.as_deref(), folders, command)? {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        std::fs::write(&path, &text).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Register (or unregister when `folders` is empty) the `ggs` MCP server in Google
/// Antigravity's `mcp_config.json` (`~/.gemini/config/mcp_config.json`), plus legacy
/// `~/.gemini/antigravity/mcp_config.json` when that directory already exists.
pub fn apply_antigravity_mcp(folders: &[String], command: Option<&Path>) -> Result<(), String> {
    let home = ggs_home()?;
    let command = command
        .map(Path::to_string_lossy)
        .map(|c| c.into_owned())
        .ok_or_else(|| "the app's own executable path is unknown".to_owned())?;
    let primary = antigravity_config_dir(&home);
    write_antigravity_mcp_file(&primary, folders, &command)?;
    if let Some(legacy) = legacy_antigravity_dir(&home) {
        if legacy != primary {
            let _ = write_antigravity_mcp_file(&legacy, folders, &command);
        }
    }
    Ok(())
}

/// Read back the Google Antigravity MCP registration status from
/// `~/.gemini/config/mcp_config.json`.
pub fn antigravity_mcp_status(home: &Path) -> ClaudeMcpStatus {
    let path = antigravity_config_dir(home).join("mcp_config.json");
    let server = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| {
            json.pointer(&format!("/mcpServers/{CLAUDE_MCP_SERVER_NAME}"))
                .cloned()
        });
    let command = server
        .as_ref()
        .and_then(|entry| entry.pointer("/command"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let folder = server
        .as_ref()
        .and_then(|entry| entry.pointer("/args"))
        .and_then(serde_json::Value::as_array)
        .and_then(|args| {
            args.iter()
                .zip(args.iter().skip(1))
                .find(|(flag, _)| flag.as_str() == Some("--mcp"))
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned)
        });
    ClaudeMcpStatus {
        registered: command.is_some(),
        folder,
        command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn kimi_mcp_registration_round_trips_and_preserves_other_servers() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let cmd = Path::new("/opt/ggs/ggs");

        // Pre-existing third-party server must survive untouched.
        let kimi_dir = kimi_code_dir(&home);
        std::fs::create_dir_all(&kimi_dir).unwrap();
        std::fs::write(
            kimi_dir.join("mcp.json"),
            r#"{"mcpServers":{"other":{"command":"other-srv"}}}"#,
        )
        .unwrap();

        apply_kimi_mcp(&["/repo".to_owned()], Some(cmd)).unwrap();
        let status = kimi_mcp_status(&home);
        assert!(status.registered);
        assert_eq!(status.folder.as_deref(), Some("/repo"));
        assert_eq!(status.command.as_deref(), Some("/opt/ggs/ggs"));

        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(kimi_dir.join("mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            json.pointer("/mcpServers/other/command")
                .and_then(|v| v.as_str()),
            Some("other-srv")
        );
        assert_eq!(
            json.pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );

        // Unregister removes only ggs, preserving other.
        apply_kimi_mcp(&[], Some(cmd)).unwrap();
        assert!(!kimi_mcp_status(&home).registered);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(kimi_dir.join("mcp.json")).unwrap())
                .unwrap();
        assert!(json.pointer("/mcpServers/ggs").is_none());
        assert!(json.pointer("/mcpServers/other").is_some());
    }

    #[test]
    fn antigravity_mcp_registration_round_trips_and_syncs_legacy_dir() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let cmd = Path::new("/opt/ggs/ggs");

        // Create legacy dir to verify sync.
        let legacy = home.join("gemini-antigravity");
        std::fs::create_dir_all(&legacy).unwrap();

        apply_antigravity_mcp(&["/repo".to_owned()], Some(cmd)).unwrap();
        let status = antigravity_mcp_status(&home);
        assert!(status.registered);
        assert_eq!(status.folder.as_deref(), Some("/repo"));
        assert_eq!(status.command.as_deref(), Some("/opt/ggs/ggs"));

        let legacy_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(legacy.join("mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            legacy_json
                .pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );

        apply_antigravity_mcp(&[], Some(cmd)).unwrap();
        assert!(!antigravity_mcp_status(&home).registered);
    }

    /// Serializes every TEST_HOME manipulation (pins and unpins alike): cargo runs a
    /// module's tests in parallel, and a home swap must never interleave with another
    /// test's resolution. Not reentrant — never nest two guards.
    static TEST_SERIAL: Mutex<()> = Mutex::new(());

    /// One test's isolated `~/.ggs`: pinned for the guard's lifetime, restored (and the
    /// temp directory cleaned) on drop. Keep the guard in its own binding — a shadowed
    /// guard unpins immediately and the test would touch the developer's real home.
    struct ProviderHome {
        _serial: std::sync::MutexGuard<'static, ()>,
        /// Held (not read) for the guard's lifetime: dropping it cleans the temp dir.
        _dir: tempfile::TempDir,
        previous: Option<PathBuf>,
    }

    impl ProviderHome {
        fn pin() -> Self {
            let serial = TEST_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
            let previous = TEST_HOME.lock().unwrap().clone();
            let dir = tempfile::tempdir().unwrap();
            *TEST_HOME.lock().unwrap() = Some(dir.path().to_path_buf());
            // Every pinned test starts with the per-instance provider choice unclaimed —
            // it is process memory, and one test's window must never be another's.
            reset_instance_choice();
            // The provider suite pins a PowerShell home: module 18's default (GGS
            // Bash) would otherwise leak its shell variables into every spawn-env
            // assertion here, on machines whose build tree resolves the sidecar. The
            // PowerShell choice's own contribution is one key on Windows — the count
            // assertions carry it as `pinned_shell_keys()`.
            let _ = std::fs::create_dir_all(dir.path().join(".ggs")).and_then(|()| {
                std::fs::write(
                    dir.path().join(".ggs").join("settings.json"),
                    r#"{ "terminalShell": "powershell" }"#,
                )
            });
            ProviderHome {
                _serial: serial,
                _dir: dir,
                previous,
            }
        }
    }

    impl Drop for ProviderHome {
        fn drop(&mut self) {
            *TEST_HOME.lock().unwrap() = self.previous.take();
        }
    }

    /// The leak this module once had: a lib-level test that drives a whole folder flow
    /// reaches the Claude integration writes without ever pinning a home, so
    /// `ggs_home()` resolved the developer's real `~/.ggs` — and stamped the test
    /// binary plus a scratch folder into `mcpServers.ggs`, leaving Claude's `/mcp`
    /// with a server that cannot start. Unpinned, the home must be the throwaway.
    #[test]
    fn an_unpinned_test_resolves_a_throwaway_home_not_the_developer_one() {
        struct Unpinned {
            _serial: std::sync::MutexGuard<'static, ()>,
            previous: Option<PathBuf>,
        }
        impl Drop for Unpinned {
            fn drop(&mut self) {
                *TEST_HOME.lock().unwrap() = self.previous.take();
            }
        }
        let serial = TEST_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let previous = TEST_HOME.lock().unwrap().clone();
        *TEST_HOME.lock().unwrap() = None;
        let _unpinned = Unpinned {
            _serial: serial,
            previous,
        };
        let home = ggs_home().unwrap();
        assert!(
            home.to_string_lossy().contains("ggs-provider-test-home-"),
            "an unpinned test must land in the throwaway home, got {}",
            home.display()
        );
    }

    fn official_profile() -> ProviderProfile {
        ProviderProfile {
            id: "official".to_owned(),
            preset: "official".to_owned(),
            label: "Official Claude".to_owned(),
            base_url: None,
            model: None,
            small_model: None,
            api_key_enc: None,
            api_key_hint: None,
            fold_system: None,
        }
    }

    fn deepseek_profile() -> ProviderProfile {
        ProviderProfile {
            id: "deepseek".to_owned(),
            preset: "deepseek".to_owned(),
            label: "DeepSeek".to_owned(),
            base_url: Some("https://api.deepseek.com/anthropic".to_owned()),
            model: Some("deepseek-flash".to_owned()),
            small_model: Some("deepseek-flash".to_owned()),
            api_key_enc: None,
            api_key_hint: None,
            fold_system: None,
        }
    }

    fn third_party_store() -> ProviderStore {
        ProviderStore {
            version: 1,
            active_id: Some("deepseek".to_owned()),
            profiles: vec![official_profile(), deepseek_profile()],
            tweaks: Vec::new(),
        }
    }

    fn env_map(env: &[(String, String)]) -> std::collections::HashMap<&str, &str> {
        env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    /// The shell half of a spawn env under the suite's pinned PowerShell home: on
    /// Windows the choice turns Claude Code's PowerShell tool on — exactly one key —
    /// while elsewhere it contributes nothing.
    fn pinned_shell_keys() -> usize {
        if cfg!(windows) {
            // The PowerShell choice the provider suite pins: the git bash path
            // pinned empty plus the PowerShell tool on.
            2
        } else {
            0
        }
    }

    /// Sealing round-trips, seals to fresh ciphertext every time, and a blob from
    /// another machine's master key does not open — the machine binding (2026-11-16,
    /// the owner's direction: the store copied to another PC, `keys/` included, must
    /// not decrypt).
    #[test]
    fn sealing_round_trips_and_binds_to_its_machine() {
        let machine_a = machine_master_key_for("machine-a");
        let sealed = seal_with(&machine_a, "sk-secret-1234").unwrap();
        assert!(!sealed.contains("sk-secret-1234"));
        assert_eq!(open_with(&machine_a, &sealed).unwrap(), "sk-secret-1234");
        // A different nonce per seal — the same secret seals to different bytes.
        assert_ne!(sealed, seal_with(&machine_a, "sk-secret-1234").unwrap());

        // Another machine's derivation — the json and the keys/ file copied
        // wholesale — does not open it.
        let machine_b = machine_master_key_for("machine-b");
        assert_ne!(machine_a, machine_b);
        assert!(open_with(&machine_b, &sealed).is_err());
    }

    /// The master key is derived from the machine's identity and stored nowhere:
    /// sealing a key creates no `keys/` directory at all, and the derivation is
    /// stable for one identity.
    #[test]
    fn the_machine_master_key_stores_no_key_file() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let sealed = seal("sk-secret-1234").unwrap();
        assert_eq!(unseal(&home, &sealed).unwrap(), "sk-secret-1234");
        assert!(
            !home.join("keys").exists(),
            "the machine-bound seal stores no key material on disk"
        );
        assert_eq!(
            machine_master_key_for("one-identity"),
            machine_master_key_for("one-identity")
        );
    }

    /// The legacy migration: entries sealed under the retired random file key
    /// re-seal under the machine key, the store persists, the file retires, and a
    /// second pass is a no-op.
    #[test]
    fn a_legacy_file_key_store_migrates_and_the_file_retires() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        // A store as the earlier version wrote it: entries under the random file key.
        let mut legacy = [0u8; 32];
        getrandom::fill(&mut legacy).unwrap();
        std::fs::create_dir_all(home.join("keys")).unwrap();
        std::fs::write(home.join("keys").join("ai-providers.key"), legacy).unwrap();
        let mut store = read_store(&home).unwrap();
        store.profiles[1].api_key_enc = Some(seal_with(&legacy, "sk-live-key").unwrap());
        write_store(&home, &store).unwrap();

        let changed = migrate_sealed_keys(&home, &mut read_store(&home).unwrap()).unwrap();
        assert!(changed);
        let migrated = read_store(&home).unwrap();
        let sealed = migrated.profiles[1].api_key_enc.as_deref().unwrap();
        assert_eq!(unseal(&home, sealed).unwrap(), "sk-live-key");
        assert!(!home.join("keys").join("ai-providers.key").exists());

        // Idempotent: nothing legacy is in flight, the second pass does nothing.
        let mut reread = read_store(&home).unwrap();
        assert!(!migrate_sealed_keys(&home, &mut reread).unwrap());
    }

    /// The migration's careful edge: an entry that opens under neither key (dead on
    /// use, the page asks for the key again) keeps the file in place — the deletion
    /// happens only once every sealed entry opens under the machine key, and a later
    /// save of the dead entry lets the next pass retire it.
    #[test]
    fn a_dead_legacy_entry_keeps_the_file_until_it_is_re_saved() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut legacy = [0u8; 32];
        getrandom::fill(&mut legacy).unwrap();
        std::fs::create_dir_all(home.join("keys")).unwrap();
        std::fs::write(home.join("keys").join("ai-providers.key"), legacy).unwrap();
        let mut store = read_store(&home).unwrap();
        store.profiles[1].api_key_enc = Some(seal_with(&legacy, "sk-live-key").unwrap());
        // The seeded official profile carries the dead entry: base64, but not a blob.
        store.profiles[0].api_key_enc = Some(BASE64.encode(b"not-a-sealed-key"));
        write_store(&home, &store).unwrap();

        let changed = migrate_sealed_keys(&home, &mut read_store(&home).unwrap()).unwrap();
        assert!(changed, "the live entry still migrated");
        assert!(home.join("keys").join("ai-providers.key").exists());

        // The dead entry re-saved under the machine key; the next pass retires the file.
        let mut fixed = read_store(&home).unwrap();
        fixed.profiles[0].api_key_enc = Some(seal("sk-re-entered").unwrap());
        write_store(&home, &fixed).unwrap();
        assert!(!migrate_sealed_keys(&home, &mut read_store(&home).unwrap()).unwrap());
        assert!(!home.join("keys").join("ai-providers.key").exists());
    }

    /// A bridged backend always gets `CLAUDE_CONFIG_DIR` under ~/.ggs — the official
    /// service is not "no environment", it is "the extension's state stays under ggs".
    #[test]
    fn the_official_provider_points_claude_state_at_the_ggs_home() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        write_store(&home, &store).unwrap();
        let env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let map = env_map(&env);
        // The redirect alone — plus the pinned PowerShell home's tool switch on
        // Windows (the shell half is the user's setting, not the provider's).
        assert_eq!(
            map.len(),
            1 + pinned_shell_keys(),
            "official adds no endpoint vars: {env:?}"
        );
        let dir = map["CLAUDE_CONFIG_DIR"];
        assert_eq!(dir, home.join("claude").to_str().unwrap());
        // And nothing at all for an extension the bridge does not serve.
        assert!(backend_env_for("some.other.ext", &home, None).is_empty());
    }

    /// The active provider's environment rides the backend's spawn environment too
    /// (2026-10-01, the long-login-page-after-a-switch bug): the redirected Claude
    /// settings' `env` map is applied by the CLI at its own start, never by the
    /// extension process — so a fresh backend's `process.env` carried no
    /// `ANTHROPIC_AUTH_TOKEN`, its auth status answered null, and the chat rendered the
    /// official login page until the CLI's config probe (tens of seconds under ggs-node)
    /// reported the third-party verdict. The extension reads `process.env` for exactly
    /// this: a token there is Claude Code's own keyless-auth shape, authenticated from
    /// the first state push. Official adds none — the user's own login is never
    /// shadowed — and both sinks (the settings write, this spawn env) derive from the
    /// one store read, the switch's restart keeping them in step.
    #[test]
    fn the_spawn_environment_carries_the_active_provider_for_the_extension_process() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.profiles[1].api_key_enc = Some(seal("sk-live-key").unwrap());
        write_store(&home, &store).unwrap();
        let spawn = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let map = env_map(&spawn);
        // The managed credential (2026-11-16): the pair is the relay's placeholder, the
        // URL the relay's, and the real key appears nowhere in the environment.
        assert_eq!(map["ANTHROPIC_AUTH_TOKEN"], MANAGED_CREDENTIAL_PLACEHOLDER);
        assert_eq!(map["ANTHROPIC_API_KEY"], MANAGED_CREDENTIAL_PLACEHOLDER);
        assert!(
            map["ANTHROPIC_BASE_URL"].starts_with("http://127.0.0.1:"),
            "{:?}",
            map["ANTHROPIC_BASE_URL"]
        );
        assert!(
            !spawn.iter().any(|(_, value)| value.contains("sk-live-key")),
            "the real key leaked into the spawn environment: {spawn:?}"
        );
        assert_eq!(
            map["CLAUDE_CONFIG_DIR"],
            home.join("claude").to_str().unwrap()
        );
        // Switching back to official: the next spawn carries the redirect alone again
        // (plus the pinned PowerShell home's tool switch on Windows).
        store.active_id = Some("official".to_owned());
        write_store(&home, &store).unwrap();
        assert_eq!(
            env_map(&backend_env_for(CLAUDE_CODE_EXT_ID, &home, None)).len(),
            1 + pinned_shell_keys()
        );
    }

    #[test]
    fn the_terminal_shell_preference_adds_the_bash_path_only_when_chosen() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        std::fs::create_dir_all(home.join(".ggs")).unwrap();
        // An explicit PowerShell choice turns Claude Code's PowerShell tool on
        // (Windows) — the user asked for PowerShell, so the tool is primary rather
        // than left to the vendor's rollout — and pins the git bash path EMPTY: the
        // spawn env can only add pairs, so an inherited value (a Git Bash session
        // that launched the app, a user-level leftover) is overridden empty rather
        // than surviving into the backend. (The default — a missing or
        // unrecognised value — IS Git Bash since 2026-10-13.)
        std::fs::write(
            home.join(".ggs").join("settings.json"),
            r#"{ "terminalShell": "powershell" }"#,
        )
        .unwrap();
        let spawn = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let map = env_map(&spawn);
        if cfg!(windows) {
            assert_eq!(map.get("CLAUDE_CODE_GIT_BASH_PATH"), Some(&""));
        } else {
            assert!(!map.contains_key("CLAUDE_CODE_GIT_BASH_PATH"));
        }
        assert!(!map.contains_key("MSYSTEM"));
        if cfg!(windows) {
            assert_eq!(map.get("CLAUDE_CODE_USE_POWERSHELL_TOOL"), Some(&"1"));
        } else {
            assert!(!map.contains_key("CLAUDE_CODE_USE_POWERSHELL_TOOL"));
        }
        // The chosen shell lands only when one actually resolves — and under the
        // `bash` basename Claude Code's whitelist accepts (a `ggs-bash` name is
        // rejected as "not a bash/sh binary", 2026-10-13), with the PowerShell tool
        // off so the Bash tool is the command tool. The pure half of that decision
        // is pinned in ggs-shellenv's own tests.
        std::fs::write(
            home.join(".ggs").join("settings.json"),
            r#"{ "terminalShell": "ggsBash" }"#,
        )
        .unwrap();
        let spawn_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let spawn = env_map(&spawn_env);
        if let Some(path) = spawn.get("CLAUDE_CODE_GIT_BASH_PATH") {
            assert!(
                Path::new(path).is_file(),
                "points at a shell that is not there: {path}"
            );
            assert_eq!(
                Path::new(path).file_name().and_then(|n| n.to_str()),
                Some(if cfg!(windows) { "bash.exe" } else { "bash" }),
                "not the basename Claude Code accepts: {path}"
            );
            assert!(path.replace('\\', "/").contains("/.ggs/shell/"));
            assert_eq!(spawn.get("MSYSTEM"), Some(&"MINGW64"));
            assert_eq!(spawn.get("SHELL"), spawn.get("CLAUDE_CODE_GIT_BASH_PATH"));
            if cfg!(windows) {
                assert_eq!(spawn.get("CLAUDE_CODE_USE_POWERSHELL_TOOL"), Some(&"0"));
            }
        }
        // The Git Bash choice — the default since 2026-10-13 — points the same keys
        // at the Git for Windows bash the machine carries; where none is installed
        // the bundled copy stands in, and only a machine with neither injects
        // nothing (Claude Code's own detection stands).
        std::fs::write(
            home.join(".ggs").join("settings.json"),
            r#"{ "terminalShell": "gitBash" }"#,
        )
        .unwrap();
        let spawn_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let spawn = env_map(&spawn_env);
        match spawn.get("CLAUDE_CODE_GIT_BASH_PATH") {
            Some(path) => {
                assert!(
                    Path::new(path).is_file(),
                    "points at a shell that is not there: {path}"
                );
                if !path.replace('\\', "/").contains("/.ggs/shell/") {
                    // The found Git for Windows bash itself.
                    assert!(
                        ggs_git::locate::find_git_bash().as_deref() == Some(Path::new(path)),
                        "not the bash find_git_bash located: {path}"
                    );
                } else {
                    // The stand-in copy — only legitimate where no Git Bash exists.
                    assert!(
                        ggs_git::locate::find_git_bash().is_none(),
                        "a found Git Bash was passed over for the bundled copy: {path}"
                    );
                }
                assert_eq!(
                    Path::new(path).file_name().and_then(|n| n.to_str()),
                    Some(if cfg!(windows) { "bash.exe" } else { "bash" }),
                    "not the basename Claude Code accepts: {path}"
                );
                assert_eq!(spawn.get("MSYSTEM"), Some(&"MINGW64"));
                assert_eq!(spawn.get("SHELL"), Some(path));
                if cfg!(windows) {
                    assert_eq!(spawn.get("CLAUDE_CODE_USE_POWERSHELL_TOOL"), Some(&"0"));
                }
            }
            None => assert!(
                ggs_git::locate::find_git_bash().is_none(),
                "a found Git Bash injected nothing"
            ),
        }
        // Off Windows none of the choices injects a shell at all (2026-10-13, the
        // owner's direction): the system shell serves the terminal and Claude Code's
        // own POSIX picker serves itself.
        if !cfg!(windows) {
            for choice in ["ggsBash", "gitBash", "powershell"] {
                std::fs::write(
                    home.join(".ggs").join("settings.json"),
                    format!(r#"{{ "terminalShell": "{choice}" }}"#),
                )
                .unwrap();
                let env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
                let map = env_map(&env);
                for key in [
                    "CLAUDE_CODE_GIT_BASH_PATH",
                    "MSYSTEM",
                    "SHELL",
                    "CLAUDE_CODE_USE_POWERSHELL_TOOL",
                ] {
                    assert!(
                        !map.contains_key(key),
                        "{choice} injected {key} off Windows"
                    );
                }
            }
        }
    }

    /// The active third-party profile's provider environment carries the endpoint, the
    /// decrypted key and the model ids — the values the switch writes into Claude's
    /// settings (the takeover the sandbox probe proves against a local server).
    #[test]
    fn a_third_party_provider_carries_endpoint_key_and_models() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.profiles[1].api_key_enc = Some(seal("sk-live-key").unwrap());
        store.profiles[1].api_key_hint = Some("-key".to_owned());
        let active = store.profiles[1].clone();
        let env = provider_env_vars(&active, &home);
        let map = env_map(&env);
        assert_eq!(
            map["ANTHROPIC_BASE_URL"],
            "https://api.deepseek.com/anthropic"
        );
        assert_eq!(map["ANTHROPIC_AUTH_TOKEN"], "sk-live-key");
        assert_eq!(map["ANTHROPIC_API_KEY"], "sk-live-key");
        assert_eq!(map["ANTHROPIC_MODEL"], "deepseek-flash");
        assert_eq!(map["ANTHROPIC_SMALL_FAST_MODEL"], "deepseek-flash");
        assert_eq!(map["ANTHROPIC_DEFAULT_OPUS_MODEL"], "deepseek-flash");
        assert_eq!(map["ANTHROPIC_DEFAULT_FABLE_MODEL"], "deepseek-flash");
        assert_eq!(map["ANTHROPIC_DEFAULT_SONNET_MODEL"], "deepseek-flash");
        assert_eq!(map["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "deepseek-flash");
        assert_eq!(map.len(), 11, "{env:?}");
        // The attribution header is off on a third-party endpoint: gateways fold it into
        // their request identity and prompt-cache reuse drops.
        assert_eq!(map["CLAUDE_CODE_ATTRIBUTION_HEADER"], "0");
        // Auto mode's server-side classifier checks are off there too: the gateway
        // strips the `safeguards` fields they ride on, so Claude Code runs its own
        // classifier requests instead of holding actions on an eligibility notice.
        assert_eq!(map["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
        // The official profile carries none of them — its keys must leave the settings
        // so the user's own login is never shadowed.
        assert!(provider_env_vars(&official_profile(), &home).is_empty());
        // The same active profile rides the spawn environment — the redirect plus every
        // provider pair, so the extension process itself (not only its CLI children)
        // sees the provider it runs under.
        write_store(&home, &store).unwrap();
        let spawn = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let spawn_map = env_map(&spawn);
        assert_eq!(spawn_map.len(), 12 + pinned_shell_keys(), "{spawn:?}");
        // The spawn shape is the managed credential's: the placeholder pair over the
        // relay's URL, the real key nowhere in the environment.
        assert_eq!(
            spawn_map["ANTHROPIC_AUTH_TOKEN"],
            MANAGED_CREDENTIAL_PLACEHOLDER
        );
        assert!(
            spawn_map["ANTHROPIC_BASE_URL"].starts_with("http://127.0.0.1:"),
            "{:?}",
            spawn_map["ANTHROPIC_BASE_URL"]
        );
        assert!(
            !spawn.iter().any(|(_, value)| value.contains("sk-live-key")),
            "the real key leaked into the spawn environment: {spawn:?}"
        );
    }

    /// The tier-alias remap: Claude Code's /model picker resolves opus / fable /
    /// sonnet / haiku through `ANTHROPIC_DEFAULT_*_MODEL`, and without the remap a
    /// tier pick sends a `claude-*` id to the provider's endpoint — the display then
    /// names Claude models the provider does not serve. The flagship tiers (opus,
    /// fable) take the main model, the everyday tiers the small one (GLM: opus and
    /// fable → glm-5.4, sonnet and haiku → glm-5.3-flash); a profile with no small
    /// model falls the everyday tiers back to the main one.
    #[test]
    fn the_tier_aliases_remap_to_the_providers_own_models() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let store = seeded_store();
        let glm = store
            .profiles
            .iter()
            .find(|p| p.id == "glm")
            .unwrap()
            .clone();
        let glm_env = provider_env_vars(&glm, &home);
        let map = env_map(&glm_env);
        assert_eq!(map["ANTHROPIC_DEFAULT_OPUS_MODEL"], "glm-5.4");
        assert_eq!(map["ANTHROPIC_DEFAULT_FABLE_MODEL"], "glm-5.4");
        assert_eq!(map["ANTHROPIC_DEFAULT_SONNET_MODEL"], "glm-5.3-flash");
        assert_eq!(map["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "glm-5.3-flash");
        assert!(
            !map.values().any(|value| value.starts_with("claude-")),
            "no tier resolves to a Claude model id: {map:?}"
        );

        // No small model configured: every tier falls back to the main one.
        let mut no_small = glm.clone();
        no_small.small_model = None;
        let no_small_env = provider_env_vars(&no_small, &home);
        let map = env_map(&no_small_env);
        assert_eq!(map["ANTHROPIC_DEFAULT_FABLE_MODEL"], "glm-5.4");
        assert_eq!(map["ANTHROPIC_DEFAULT_SONNET_MODEL"], "glm-5.4");
        assert_eq!(map["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "glm-5.4");

        // No model configured at all: nothing to remap to, so no tier keys.
        let mut bare = glm.clone();
        bare.model = None;
        bare.small_model = None;
        let bare_env = provider_env_vars(&bare, &home);
        assert!(
            !bare_env
                .iter()
                .any(|(key, _)| key.starts_with("ANTHROPIC_DEFAULT")),
            "{bare_env:?}"
        );
    }

    /// A key sealed on another machine is skipped, not fatal: the endpoint vars
    /// still apply, the key vars are absent.
    #[test]
    fn a_key_from_another_machine_is_skipped_not_fatal() {
        let sealed_elsewhere =
            seal_with(&machine_master_key_for("another-machine"), "sk-elsewhere").unwrap();

        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut profile = deepseek_profile();
        profile.api_key_enc = Some(sealed_elsewhere);
        let env = provider_env_vars(&profile, &home);
        let map = env_map(&env);
        assert_eq!(
            map.get("ANTHROPIC_BASE_URL").copied(),
            Some("https://api.deepseek.com/anthropic")
        );
        assert!(!map.contains_key("ANTHROPIC_AUTH_TOKEN"));
        assert!(!map.contains_key("ANTHROPIC_API_KEY"));
    }

    /// The withdrawal (2026-10-13, the owner's direction: the provider configuration
    /// never lands in Claude's own files): everything an earlier version of this
    /// bridge wrote into the settings — the `env` map with the plaintext key (the
    /// leak), the flags, the shell keys, the bridge-written `model` pin and the empty
    /// `attribution` pin — leaves the file, while the user's own env keys, their own
    /// pins (`claude-*` ids, bare tier aliases, a gateway-routed id) and a hand-set
    /// attribution trailer survive verbatim. A file with nothing of ours is never
    /// touched; an unparseable or wrongly-shaped one is failed on, never replaced.
    #[test]
    fn the_withdrawal_removes_the_bridges_keys_and_preserves_the_users_own() {
        let legacy = r#"{
            "model": "deepseek-flash",
            "attribution": {"commit": "", "pr": ""},
            "env": {
                "MY_VAR": "keep-me",
                "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
                "ANTHROPIC_AUTH_TOKEN": "sk-live",
                "ANTHROPIC_API_KEY": "sk-live",
                "ANTHROPIC_MODEL": "deepseek-flash",
                "ANTHROPIC_SMALL_FAST_MODEL": "deepseek-flash",
                "ANTHROPIC_DEFAULT_OPUS_MODEL": "deepseek-flash",
                "ANTHROPIC_DEFAULT_FABLE_MODEL": "deepseek-flash",
                "ANTHROPIC_DEFAULT_SONNET_MODEL": "deepseek-flash",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL": "deepseek-flash",
                "CLAUDE_CODE_ATTRIBUTION_HEADER": "0",
                "CLAUDE_CODE_AUTO_MODE_SERVER": "0",
                "CLAUDE_CODE_GIT_BASH_PATH": "C:\\apps\\bash.exe",
                "MSYSTEM": "MINGW64",
                "CLAUDE_CODE_USE_POWERSHELL_TOOL": "0"
            }
        }"#;
        let withdrawn = withdraw_provider_settings(Some(legacy)).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_str(&withdrawn).unwrap();
        // Every provider key is gone — the API key above all: nothing of the bridge's
        // may stay at rest in Claude's own files.
        for key in PROVIDER_ENV_KEYS {
            assert!(
                json.pointer(&format!("/env/{key}")).is_none(),
                "{key} stayed: {json}"
            );
        }
        assert!(!withdrawn.contains("sk-live"), "{withdrawn}");
        // The user's own env key survives.
        assert_eq!(
            json.pointer("/env/MY_VAR").and_then(|v| v.as_str()),
            Some("keep-me"),
            "{json}"
        );
        // The bridge-written model pin and the empty hide-value attribution pin go.
        assert!(json.pointer("/model").is_none(), "{json}");
        assert!(json.pointer("/attribution").is_none(), "{json}");

        // The withdrawal is idempotent: running it over its own answer touches
        // nothing, so the pass is free to run at every boot and folder change.
        assert_eq!(withdraw_provider_settings(Some(&withdrawn)).unwrap(), None);

        // A file with nothing of ours is never touched — the user's own pins (a
        // `claude-*` id, a bare tier alias with its context suffix, a gateway-routed
        // id) and a hand-set attribution trailer (only the bridge's exact empty pair
        // is withdrawn).
        for untouched in [
            r#"{"model": "claude-fable-5-1[1m]", "env": {"MY_VAR": "x"}}"#,
            r#"{"model": "fable[1m]"}"#,
            r#"{"model": "sonnet[1m]"}"#,
            r#"{"model": "claude-sonnet-4-5"}"#,
            r#"{"attribution": {"commit": "Co-Authored-By: Someone <s@example.com>", "pr": "Made by Someone"}, "model": "claude-sonnet-4-5"}"#,
        ] {
            assert_eq!(
                withdraw_provider_settings(Some(untouched)).unwrap(),
                None,
                "{untouched}"
            );
        }

        // An unparseable or wrongly-shaped file is failed on, never replaced; no
        // file at all is nothing to withdraw.
        assert!(withdraw_provider_settings(Some("{not json")).is_err());
        assert!(withdraw_provider_settings(Some("[1,2]")).is_err());
        assert!(withdraw_provider_settings(Some(r#"{"env": "nope"}"#)).is_err());
        assert_eq!(withdraw_provider_settings(None).unwrap(), None);
    }

    /// A SHELL this bridge once wrote — the old ggs-bash sidecar spelling or the
    /// `bash` copy under the ggs home's shell dir — is withdrawn with the rest of the
    /// env map; a SHELL the user set themselves survives untouched.
    #[test]
    fn a_bridge_written_shell_is_withdrawn_but_a_user_one_survives() {
        for stale in [
            r"C:\apps\ggs-bash.exe",
            r"C:\Users\u\.ggs\shell\bash.exe",
            "/home/u/.ggs/shell/bash",
        ] {
            let existing = serde_json::json!({"env": {"SHELL": stale}}).to_string();
            let written = withdraw_provider_settings(Some(&existing))
                .unwrap()
                .unwrap();
            assert!(!written.contains(stale), "{stale}: {written}");
            let json: serde_json::Value = serde_json::from_str(&written).unwrap();
            assert!(
                json.get("env").is_none(),
                "the emptied env map goes: {json}"
            );
        }
        // The user's own SHELL — a path this bridge never wrote — survives.
        assert_eq!(
            withdraw_provider_settings(Some(r#"{"env": {"SHELL": "/usr/bin/fish"}}"#)).unwrap(),
            None
        );
    }

    /* ---------- The Claude tweaks (2026-11-07, the complaint list) ---------- */

    /// The set validates against the catalogue (a typo'd id would silently do
    /// nothing), folds duplicates, and the catalogue itself is whole: every tweak
    /// rides exactly one sink, the env-backed ones name a real variable shape, and
    /// the commit-attribution complaint the owner named rides the settings key the
    /// schema documents.
    #[test]
    fn tweaks_validate_against_the_catalogue() {
        let known = |id: &str| normalize_tweaks(&[id.to_owned()]).is_ok();
        assert!(known("commitAttribution"));
        assert!(known("costWarnings"));
        assert!(normalize_tweaks(&["no-such-tweak".to_owned()]).is_err());

        let folded = normalize_tweaks(&[
            "costWarnings".to_owned(),
            "costWarnings".to_owned(),
            "autoCompact".to_owned(),
        ])
        .unwrap();
        assert_eq!(folded, ["costWarnings", "autoCompact"]);

        for tweak in claude_tweaks() {
            assert!(
                tweak.env_key.is_some() ^ tweak.settings_key.is_some(),
                "{} rides neither or both sinks: {tweak:?}",
                tweak.id
            );
            assert!(!tweak.id.is_empty());
        }
        let attribution = claude_tweaks()
            .iter()
            .find(|tweak| tweak.id == "commitAttribution")
            .unwrap();
        assert_eq!(attribution.settings_key, Some("attribution"));
        assert_eq!(attribution.env_key, None);
    }

    /// The spawn half: only the enabled env-backed tweaks materialize, one `=1` pair
    /// each, settings-backed ones never ride the environment.
    #[test]
    fn tweak_env_vars_materialize_only_enabled_pairs() {
        let env = tweak_env_vars(&["costWarnings".to_owned(), "commitAttribution".to_owned()]);
        assert_eq!(
            env,
            vec![("DISABLE_COST_WARNINGS".to_owned(), "1".to_owned())],
            "the settings-backed attribution never rides the env: {env:?}"
        );
        assert!(tweak_env_vars(&[]).is_empty());
        let all = tweak_env_vars(&[
            "costWarnings".to_owned(),
            "autoUpdater".to_owned(),
            "telemetry".to_owned(),
            "errorReporting".to_owned(),
            "growthbook".to_owned(),
            "autoCompact".to_owned(),
            "checkpointing".to_owned(),
            "interleavedThinking".to_owned(),
            "proactivity".to_owned(),
            "ideAutoInstall".to_owned(),
            "bugCommand".to_owned(),
            "feedbackSurvey".to_owned(),
            "installChecks".to_owned(),
            "promptCaching".to_owned(),
            "webFetch".to_owned(),
            "terminalTitle".to_owned(),
            "mouseMode".to_owned(),
        ]);
        assert_eq!(all.len(), 17, "{all:?}");
        for (key, value) in &all {
            assert_eq!(value, "1", "{key}");
        }
    }

    /// The tweaks ride every bridged spawn — official and third-party alike (they
    /// shape Claude Code's behaviour, not the provider) — and an empty set changes
    /// nothing: a store from before the feature runs Claude's own defaults.
    #[test]
    fn the_spawn_env_carries_enabled_tweaks_on_every_provider() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        store.tweaks = vec!["costWarnings".to_owned(), "autoMemory".to_owned()];
        write_store(&home, &store).unwrap();
        let official_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let official = env_map(&official_env);
        assert_eq!(official.get("DISABLE_COST_WARNINGS").copied(), Some("1"));
        assert!(
            !official.contains_key("autoMemoryEnabled"),
            "the settings-backed key never rides the env: {official:?}"
        );
        // The official profile gains no provider vars beside them.
        assert!(!official.contains_key("ANTHROPIC_BASE_URL"), "{official:?}");

        store.active_id = Some("deepseek".to_owned());
        store.profiles[1].base_url = Some("https://api.deepseek.com/anthropic".to_owned());
        write_store(&home, &store).unwrap();
        let deepseek_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let deepseek = env_map(&deepseek_env);
        assert_eq!(deepseek.get("DISABLE_COST_WARNINGS").copied(), Some("1"));
        assert_eq!(
            deepseek["ANTHROPIC_BASE_URL"],
            "https://api.deepseek.com/anthropic"
        );

        // Off is off: nothing but the redirect and the provider pairs.
        store.tweaks = Vec::new();
        write_store(&home, &store).unwrap();
        let bare_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let bare = env_map(&bare_env);
        assert!(!bare.contains_key("DISABLE_COST_WARNINGS"), "{bare:?}");
    }

    /// The settings half (pure): on writes `false`, off removes exactly our own
    /// `false`, the user's own values of any other shape survive untouched, the
    /// agreeing file is a no-op, and an unparseable file fails rather than being
    /// replaced. The claude.ai-sync opt-out rides every pass as the always-on
    /// baseline (it is not a switch), a value the user set themselves staying.
    #[test]
    fn the_tweaks_settings_pass_writes_false_and_removes_only_its_own_false() {
        let enabled = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();

        // A file Claude's own writer could have left: everything else preserved.
        let existing = r#"{"model":"sonnet","env":{"MY_VAR":"x"},"attribution":{"commit":"Co-Authored-By: Me <m@example.com>"}}"#;
        let text = claude_tweaks_settings(
            Some(existing),
            &enabled(&["commitAttribution", "spinnerTips"]),
        )
        .unwrap()
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["attribution"], serde_json::json!(false), "{json}");
        assert_eq!(json["spinnerTipsEnabled"], serde_json::json!(false));
        assert_eq!(json["model"], "sonnet");
        assert_eq!(json["env"]["MY_VAR"], "x");

        // Off removes exactly our own `false` — it cannot resurrect the trailer the
        // switch replaced (that is the switch's meaning). A trailer the switch never
        // touched survives a pass with the switch off.
        let off = claude_tweaks_settings(Some(&text), &enabled(&["spinnerTips"]))
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&off).unwrap();
        assert!(json.get("attribution").is_none(), "{json}");
        assert_eq!(json["spinnerTipsEnabled"], serde_json::json!(false));

        // Fully off: our own `false`s go, and the pass that agrees answers None.
        let cleaned = claude_tweaks_settings(Some(&off), &enabled(&[]))
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&cleaned).unwrap();
        assert!(json.get("spinnerTipsEnabled").is_none(), "{json}");
        assert!(claude_tweaks_settings(Some(&cleaned), &enabled(&[]))
            .unwrap()
            .is_none());
        // `text` agrees now — the first pass landed the switches' keys beside the
        // sync baseline — so it is never rewritten.
        assert!(
            claude_tweaks_settings(Some(&text), &enabled(&["commitAttribution", "spinnerTips"]))
                .unwrap()
                .is_none(),
            "the agreeing file is never rewritten"
        );

        // A fresh file gains the enabled keys beside the sync baseline; an
        // unparseable one fails.
        let fresh = claude_tweaks_settings(None, &enabled(&["autoMemory"]))
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(json["autoMemoryEnabled"], serde_json::json!(false));
        assert!(claude_tweaks_settings(Some("{not json"), &enabled(&[])).is_err());
        assert!(claude_tweaks_settings(Some("[1,2]"), &enabled(&[])).is_err());
    }

    /// The claude.ai plugins/skills sync opt-out is the pass's always-on baseline,
    /// not a switch: a silent file gains both `false`s, an agreeing file is a no-op,
    /// and a value the user set themselves — `true` above all, a trailer object —
    /// is theirs and survives every pass.
    #[test]
    fn the_claude_ai_sync_opt_out_is_a_baseline_not_a_switch() {
        let empty: Vec<String> = Vec::new();
        let enabled = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();

        // A silent file gains both keys.
        let text = claude_tweaks_settings(Some(r#"{"model":"sonnet"}"#), &empty)
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["syncClaudeAiPlugins"], serde_json::json!(false));
        assert_eq!(json["syncClaudeAiSkills"], serde_json::json!(false));
        assert_eq!(json["model"], "sonnet");

        // The agreeing file is never rewritten.
        assert!(claude_tweaks_settings(Some(&text), &empty).unwrap().is_none());

        // The user's own non-`false` values stay — `true` (they want the sync, the
        // failing fetch is theirs to see) and any other shape — and the pass answers
        // None: nothing of ours to write.
        let theirs = r#"{"syncClaudeAiPlugins":true,"syncClaudeAiSkills":{"from":"claude.ai"}}"#;
        assert!(claude_tweaks_settings(Some(theirs), &empty).unwrap().is_none());

        // Their values also survive a pass that writes for another reason.
        let written = claude_tweaks_settings(
            Some(r#"{"syncClaudeAiPlugins":true,"spinnerTipsEnabled":true}"#),
            &enabled(&["spinnerTips"]),
        )
        .unwrap()
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(json["syncClaudeAiPlugins"], serde_json::json!(true));
        assert_eq!(json["spinnerTipsEnabled"], serde_json::json!(false));
    }

    /// The IO pass lands in THIS window's active Claude state dir — the shared dir,
    /// or an official account's own one (the same resolution the MCP registration
    /// uses) — and follows the switch.
    #[test]
    fn the_tweaks_pass_lands_in_the_active_state_dir() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = seeded_store();
        let mut account = official_profile();
        account.id = "official-work".to_owned();
        account.label = "Work account".to_owned();
        store.profiles.push(account);
        store.active_id = Some("official-work".to_owned());
        store.tweaks = vec!["commitAttribution".to_owned()];
        write_store(&home, &store).unwrap();
        set_instance_choice("official-work");

        apply_claude_tweaks_inner().unwrap();
        let account_settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                home.join("claude-accounts")
                    .join("official-work")
                    .join("settings.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            account_settings["attribution"],
            serde_json::json!(false),
            "{account_settings}"
        );
        // The shared dir was never this window's target.
        assert!(!home.join("claude").join("settings.json").exists());

        // Back on the shared profile: the pass lands there, the account's own file
        // stands.
        store.active_id = Some("official".to_owned());
        write_store(&home, &store).unwrap();
        set_instance_choice("official");
        apply_claude_tweaks_inner().unwrap();
        let shared_settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join("claude").join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(shared_settings["attribution"], serde_json::json!(false));
    }

    /// The switch's gate: a real switch reports the environment the window's backend
    /// spawns with changed (the tail that restarts the bridged backend) and the store
    /// visibly changed (the push the windows' chips re-read); a label-only edit is
    /// cosmetic; the no-op re-activate is neither. The gate compares the chosen
    /// profile's provider env under the window's choice before and after — never the
    /// spawn env, which is the constant config redirect and once made every switch a
    /// silent no-op (the backend kept the previous provider, new chats never moved).
    #[test]
    fn the_switch_gate_fires_on_provider_env_changes_only() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        store.profiles[1].api_key_enc = Some(seal("sk-live-key").unwrap());

        // official → deepseek (this window's choice moves; the store's default moves
        // with it): both the environment and the store changed.
        let before = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        let change = provider_change(&before, &store, &home, Some("official"), Some("deepseek"));
        assert!(change.env_changed && change.store_changed);

        // The no-op re-activate: neither.
        let before = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        assert_eq!(
            provider_change(&before, &store, &home, Some("deepseek"), Some("deepseek")),
            ProviderChange {
                env_changed: false,
                store_changed: false
            }
        );

        // A label-only edit of the profile the window runs under: the chips' list
        // re-reads, the backend's environment does not.
        let before = store.clone();
        store.profiles[1].label = "DeepSeek (team)".to_owned();
        let change = provider_change(&before, &store, &home, Some("deepseek"), Some("deepseek"));
        assert!(!change.env_changed && change.store_changed);

        // deepseek → official: the environment changes again — the stale endpoint
        // must leave the window's spawns.
        let before = store.clone();
        set_active(&mut store, "official").unwrap();
        assert!(
            provider_change(&before, &store, &home, Some("deepseek"), Some("official")).env_changed
        );

        // A window that never chose follows the store's default (the fresh-window
        // shape): the default's move is its move.
        let before = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        assert!(provider_change(&before, &store, &home, None, None).env_changed);

        // An official account joins the store. official → official-2 moves only the
        // config dir — the account's provider env is empty — and the restarted
        // backend must still land in the account's own login state, so the gate
        // fires (2026-11-07).
        let mut account = official_profile();
        account.id = "official-2".to_owned();
        account.label = "Work account".to_owned();
        store.profiles.push(account);
        let before = store.clone();
        set_active(&mut store, "official-2").unwrap();
        let change = provider_change(&before, &store, &home, Some("official"), Some("official-2"));
        assert!(change.env_changed && change.store_changed);

        // The no-op re-activate of the account: neither.
        let before = store.clone();
        set_active(&mut store, "official-2").unwrap();
        assert_eq!(
            provider_change(
                &before,
                &store,
                &home,
                Some("official-2"),
                Some("official-2")
            ),
            ProviderChange {
                env_changed: false,
                store_changed: false
            }
        );

        // A label-only edit of the account the window runs under: the chips re-read,
        // the backend's environment (dir included) does not.
        let before = store.clone();
        store.profiles[2].label = "Work account (team)".to_owned();
        let change = provider_change(
            &before,
            &store,
            &home,
            Some("official-2"),
            Some("official-2"),
        );
        assert!(!change.env_changed && change.store_changed);

        // And back: account → deepseek moves both the dir and the provider env.
        let before = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        let change = provider_change(&before, &store, &home, Some("official-2"), Some("deepseek"));
        assert!(change.env_changed && change.store_changed);
    }

    /// The tail the gate drives, end to end: switch the store, write it — and the
    /// window's next backend spawn carries the new provider while Claude's own files
    /// stay clean. The spawn environment is the provider configuration's only sink
    /// (2026-10-13); what an earlier version left in the settings — the plaintext key
    /// above all — is withdrawn, never rewritten onto the new provider.
    #[test]
    fn a_switched_window_lands_in_the_spawn_environment_and_claudes_files_stay_clean() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        store.profiles[1].api_key_enc = Some(seal("sk-live-key").unwrap());
        let claude_dir = home.join("claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("settings.json"),
            r#"{"model": "deepseek-flash", "env": {"ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic", "ANTHROPIC_AUTH_TOKEN": "sk-live-key"}}"#,
        )
        .unwrap();

        let before = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        set_instance_choice("deepseek");
        write_store(&home, &store).unwrap();
        if provider_change(&before, &store, &home, Some("official"), Some("deepseek")).env_changed {
            let _ = withdraw_claude_provider_env();
        }

        // The window's next backend spawn carries the new provider — endpoint, models,
        // flags — over the same shared config dir; the key rides as the managed
        // credential's placeholder over the relay's URL (2026-11-16), never in the clear.
        let spawn_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, Some("deepseek"));
        let spawn = env_map(&spawn_env);
        assert!(
            spawn["ANTHROPIC_BASE_URL"].starts_with("http://127.0.0.1:"),
            "{:?}",
            spawn["ANTHROPIC_BASE_URL"]
        );
        assert_eq!(
            spawn["ANTHROPIC_AUTH_TOKEN"],
            MANAGED_CREDENTIAL_PLACEHOLDER
        );
        assert!(
            !spawn_env
                .iter()
                .any(|(_, value)| value.contains("sk-live-key")),
            "the real key leaked into the spawn environment: {spawn_env:?}"
        );
        assert_eq!(spawn["ANTHROPIC_MODEL"], "deepseek-flash");
        assert_eq!(
            spawn["CLAUDE_CONFIG_DIR"],
            home.join("claude").to_str().unwrap()
        );

        // And Claude's settings carry none of it: the key is gone from disk, the
        // bridge-written pin with it.
        let text = std::fs::read_to_string(claude_dir.join("settings.json")).unwrap();
        assert!(!text.contains("sk-live-key"), "{text}");
        assert!(!text.contains("deepseek"), "{text}");
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            json.get("env").is_none() && json.get("model").is_none(),
            "{json}"
        );
    }

    /// The isolation itself (2026-10-13, the owner's direction): several windows over
    /// one shared store — one that chose GLM, one that chose the official service,
    /// one freshly opened — each window's spawn answers its own provider, never
    /// another window's, and (2026-11-07) the config dir follows the profile: the
    /// seeded official and every third-party window share `~/.ggs/claude`, an
    /// official-account window lands in its account's own state dir, and a window
    /// whose store cannot be read falls back to the shared dir.
    #[test]
    fn each_window_resolves_its_own_provider() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = seeded_store();
        store.active_id = Some("glm".to_owned());
        store.profiles.push(ProviderProfile {
            id: "official-work".to_owned(),
            preset: "official".to_owned(),
            label: "Work account".to_owned(),
            base_url: None,
            model: None,
            small_model: None,
            api_key_enc: None,
            api_key_hint: None,
            fold_system: None,
        });
        write_store(&home, &store).unwrap();
        let shared_dir = home.join("claude").to_str().unwrap().to_owned();

        // The window that chose official: no provider vars — its own login, never
        // the store's default GLM — over the shared dir (the seeded profile).
        let official_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, Some("official"));
        let official = env_map(&official_env);
        assert!(!official.contains_key("ANTHROPIC_BASE_URL"), "{official:?}");
        assert_eq!(official["CLAUDE_CONFIG_DIR"], shared_dir);

        // The window on GLM — which is also the store's default, so the fresh-window
        // shape (`None`, the not-yet-snapshotted resolution) agrees with it.
        for instance in [Some("glm"), None] {
            let glm_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, instance);
            let glm = env_map(&glm_env);
            assert_eq!(
                glm["ANTHROPIC_BASE_URL"], "https://open.bigmodel.cn/api/anthropic",
                "{instance:?}: {glm:?}"
            );
            assert_eq!(glm["CLAUDE_CONFIG_DIR"], shared_dir);
        }

        // The window on the official work account: keyless like the official service,
        // but its own state dir — the login it signs into there is that account's.
        let account_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, Some("official-work"));
        let account = env_map(&account_env);
        assert!(!account.contains_key("ANTHROPIC_BASE_URL"), "{account:?}");
        assert_eq!(
            account["CLAUDE_CONFIG_DIR"],
            home.join("claude-accounts")
                .join("official-work")
                .to_str()
                .unwrap()
        );

        // A choice whose profile is gone (deleted in another window) falls back to
        // the store's default — the bridge never runs provider-less.
        let gone_env =
            backend_env_for(CLAUDE_CODE_EXT_ID, &home, Some("deleted-in-another-window"));
        let gone = env_map(&gone_env);
        assert_eq!(
            gone["ANTHROPIC_BASE_URL"], "https://open.bigmodel.cn/api/anthropic",
            "{gone:?}"
        );

        // A store that cannot be read resolves to the shared dir — a broken provider
        // file must never keep a backend from starting.
        std::fs::remove_file(home.join("ai-providers.json")).unwrap();
        let bare_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, Some("official-work"));
        let bare = env_map(&bare_env);
        assert_eq!(bare["CLAUDE_CONFIG_DIR"], shared_dir);
        assert!(!bare.contains_key("ANTHROPIC_BASE_URL"), "{bare:?}");
    }

    /// The window's choice snapshot: the first resolution claims the store's default
    /// as the window's own, another window's switch (which rewrites the on-disk
    /// default) never drags it, its own switch moves only its own choice, and a
    /// profile deleted from under it falls back to the store's default.
    #[test]
    fn a_window_snapshots_the_default_and_keeps_its_provider_until_it_switches() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        write_store(&home, &store).unwrap();

        assert_eq!(effective_choice(&store).as_deref(), Some("official"));

        // Another window switches the store's default; this window keeps its own.
        let mut switched = store.clone();
        switched.active_id = Some("deepseek".to_owned());
        write_store(&home, &switched).unwrap();
        assert_eq!(effective_choice(&switched).as_deref(), Some("official"));

        // Its own switch moves only its own choice.
        set_instance_choice("deepseek");
        assert_eq!(effective_choice(&switched).as_deref(), Some("deepseek"));

        // A profile deleted from under the window (in any window) falls back to the
        // store's default — the bridge never runs provider-less.
        let mut without = switched.clone();
        without.profiles.retain(|profile| profile.id != "deepseek");
        without.active_id = Some("official".to_owned());
        assert_eq!(effective_choice(&without).as_deref(), Some("official"));
    }

    /// Saving keeps, replaces and clears the stored key as `apiKey` says, and the store
    /// file never contains the plaintext.
    #[test]
    fn save_keeps_replaces_and_clears_keys_without_plaintext_on_disk() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();

        let mut store = seeded_store();
        let input = ProviderInput {
            id: "deepseek".to_owned(),
            preset: "deepseek".to_owned(),
            label: "DeepSeek".to_owned(),
            base_url: Some("https://api.deepseek.com/anthropic/".to_owned()),
            model: Some("deepseek-flash".to_owned()),
            small_model: None,
            api_key: Some("sk-first-key".to_owned()),
            fold_system: None,
        };
        apply_save(&mut store, &input).unwrap();
        let saved = store
            .profiles
            .iter()
            .find(|p| p.id == "deepseek")
            .unwrap()
            .clone();
        assert_eq!(saved.api_key_hint.as_deref(), Some("-key"));
        // The trailing slash is normalized at save.
        assert_eq!(
            saved.base_url.as_deref(),
            Some("https://api.deepseek.com/anthropic")
        );

        // Absent apiKey keeps the sealed key through a label-only edit.
        let mut relabel = input.clone();
        relabel.api_key = None;
        relabel.label = "DeepSeek (team)".to_owned();
        let mut store2 = store.clone();
        apply_save(&mut store2, &relabel).unwrap();
        assert_eq!(
            store2
                .profiles
                .iter()
                .find(|p| p.id == "deepseek")
                .unwrap()
                .api_key_enc,
            saved.api_key_enc
        );

        // Empty apiKey clears it.
        let mut cleared = relabel.clone();
        cleared.api_key = Some(String::new());
        apply_save(&mut store2, &cleared).unwrap();
        assert!(store2
            .profiles
            .iter()
            .find(|p| p.id == "deepseek")
            .unwrap()
            .api_key_enc
            .is_none());

        write_store(&home, &store).unwrap();
        let text = std::fs::read_to_string(store_path(&home)).unwrap();
        assert!(
            !text.contains("sk-first-key"),
            "the plaintext key must never land in the file"
        );
        assert!(
            text.contains("apiKeyEnc"),
            "the sealed key rides its own field: {text}"
        );
    }

    /// Validation: the official profile is endpoint-less whatever was typed; a
    /// third-party profile needs an http(s) URL; ids stay slug-like.
    #[test]
    fn profiles_validate_their_shape() {
        let _guard = ProviderHome::pin();
        let mut store = seeded_store();
        let official = ProviderInput {
            id: "official".to_owned(),
            preset: "official".to_owned(),
            label: "Official".to_owned(),
            base_url: Some("https://evil.example".to_owned()),
            model: Some("x".to_owned()),
            small_model: Some("y".to_owned()),
            api_key: Some("k".to_owned()),
            fold_system: None,
        };
        apply_save(&mut store, &official).unwrap();
        let profile = store.profiles.iter().find(|p| p.id == "official").unwrap();
        assert!(
            profile.base_url.is_none() && profile.model.is_none() && profile.api_key_enc.is_none()
        );

        let mut bad_url = official.clone();
        bad_url.id = "custom1".to_owned();
        bad_url.preset = "custom".to_owned();
        bad_url.base_url = Some("ftp://nope".to_owned());
        assert!(apply_save(&mut store, &bad_url).is_err());
        bad_url.base_url = None;
        assert!(apply_save(&mut store, &bad_url).is_err());

        let mut bad_id = bad_url.clone();
        bad_id.id = "../escape".to_owned();
        bad_id.base_url = Some("https://ok.example".to_owned());
        assert!(apply_save(&mut store, &bad_id).is_err());
    }

    /// The compatibility relay switch: a NewAPI gateway folds by default, every other
    /// third-party preset does not, an explicit choice wins either way and survives the
    /// store's round trip, and the official service never folds.
    #[test]
    fn the_fold_system_switch_defaults_to_newapi_and_keeps_the_users_choice() {
        let _guard = ProviderHome::pin();
        let mut store = seeded_store();
        let gateway = ProviderInput {
            id: "gw".to_owned(),
            preset: "newapi".to_owned(),
            label: "Gateway".to_owned(),
            base_url: Some("http://172.24.204.251:4000".to_owned()),
            model: Some("qwen3.8-27b".to_owned()),
            small_model: None,
            api_key: None,
            fold_system: None,
        };
        apply_save(&mut store, &gateway).unwrap();
        let folds = |store: &ProviderStore, id: &str| {
            store
                .profiles
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .folds_system()
        };
        assert!(folds(&store, "gw"));
        assert!(!folds(&store, "deepseek"));
        assert!(!folds(&store, "official"));
        assert!(presets()
            .iter()
            .all(|p| p.fold_system == (p.id == "newapi")));

        let mut off = gateway.clone();
        off.fold_system = Some(false);
        apply_save(&mut store, &off).unwrap();
        let mut custom_on = gateway.clone();
        custom_on.id = "c".to_owned();
        custom_on.preset = "custom".to_owned();
        custom_on.fold_system = Some(true);
        apply_save(&mut store, &custom_on).unwrap();
        let reread: ProviderStore =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        assert!(!folds(&reread, "gw"));
        assert!(folds(&reread, "c"));
        assert!(active_folds_system(&reread, Some("c")));
        assert!(!active_folds_system(&reread, Some("gw")));
        assert!(!active_folds_system(&reread, Some("official")));
        let view = list_answer(&reread, Some("c"));
        assert!(
            view.profiles
                .iter()
                .find(|p| p.id == "c")
                .unwrap()
                .fold_system
        );
    }

    /// The IPC boundary never carries a secret: a store whose profiles hold sealed
    /// keys answers `hasKey` flags and hints, and the serialized answer contains
    /// neither the plaintext nor the ciphertext.
    #[test]
    fn the_list_answer_never_carries_a_key_in_any_form() {
        let _guard = ProviderHome::pin();
        let mut store = third_party_store();
        store.profiles[1].api_key_enc = Some(seal("sk-live-key").unwrap());
        let answer = list_answer(&store, store.active_id.as_deref());
        let json = serde_json::to_string(&answer).unwrap();
        assert!(
            !json.contains("sk-live-key"),
            "the plaintext leaked: {json}"
        );
        assert!(
            !json.contains("apiKeyEnc") && !json.contains("api_key_enc"),
            "the ciphertext leaked: {json}"
        );
        let deepseek = answer.profiles.iter().find(|p| p.id == "deepseek").unwrap();
        assert!(deepseek.has_key, "the UI still needs to know a key exists");
    }

    /// An unknown preset is rejected — the preset is the profile's shape, and an
    /// unknown shape has no validation rules to apply.
    #[test]
    fn an_unknown_preset_is_rejected() {
        let _guard = ProviderHome::pin();
        let mut store = seeded_store();
        let input = ProviderInput {
            id: "x".to_owned(),
            preset: "no-such-preset".to_owned(),
            label: "X".to_owned(),
            base_url: Some("https://ok.example".to_owned()),
            model: None,
            small_model: None,
            api_key: None,
            fold_system: None,
        };
        assert!(apply_save(&mut store, &input).is_err());
    }

    /// The seeded store lists the official service as active with the built-in
    /// third-party shapes beside it, and a missing file reads as seeded.
    #[test]
    fn a_missing_store_reads_as_the_seeded_default() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let store = read_store(&home).unwrap();
        assert_eq!(store.active_id.as_deref(), Some("official"));
        assert!(store.profiles.iter().any(|p| p.id == "deepseek"));
        assert!(store.profiles.iter().any(|p| p.id == "glm"));
        assert!(store.profiles.iter().all(|p| p.preset != "custom"));
        // The seeded GLM profile rides the preset's current model head — the pick list
        // a fresh install offers is the provider's present lineup, not history.
        let glm = store
            .profiles
            .iter()
            .find(|p| p.id == "glm")
            .expect("the glm profile is seeded");
        assert_eq!(glm.model.as_deref(), Some("glm-5.4"));
        assert_eq!(glm.small_model.as_deref(), Some("glm-5.3-flash"));
        // The other seeded third-party profiles ride their preset's current head too
        // (the 2026-12 lineups) — the tier remap then points every provider's flagship
        // tier at its flagship model and the everyday tiers at its fast one.
        let deepseek = store
            .profiles
            .iter()
            .find(|p| p.id == "deepseek")
            .expect("the deepseek profile is seeded");
        assert_eq!(deepseek.model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(deepseek.small_model.as_deref(), Some("deepseek-flash"));
        let kimi = store
            .profiles
            .iter()
            .find(|p| p.id == "kimi")
            .expect("the kimi profile is seeded");
        assert_eq!(kimi.model.as_deref(), Some("k3.1-pro"));
        assert_eq!(kimi.small_model.as_deref(), Some("kimi-for-coding"));
        // The seeded endpoint rides the preset's coding entry (2026-10-13) — a
        // fresh install points at api.kimi.com/coding, not the moonshot origin.
        assert_eq!(
            kimi.base_url.as_deref(),
            Some("https://api.kimi.com/coding")
        );
        // The frontend never learns a ciphertext: the list answer masks the key.
        let answer = list_answer(&store, store.active_id.as_deref());
        assert!(answer.profiles.iter().all(|p| !p.has_key));
        assert_eq!(answer.bridged_ext_ids, vec!["Anthropic.claude-code"]);
    }

    /// An explicit `CLAUDE_CONFIG_DIR` in the app's own environment overrides the
    /// bridge's `~/.ggs/claude` — the claude-code sandbox probe's hermetic config dir
    /// rides on this (its `tauri dev` launch exports one).
    #[test]
    fn an_explicit_config_dir_in_the_app_env_wins() {
        let _guard = ProviderHome::pin();
        std::env::set_var("CLAUDE_CONFIG_DIR", "/tmp/probe-claude-config");
        let env = backend_env(CLAUDE_CODE_EXT_ID);
        std::env::remove_var("CLAUDE_CONFIG_DIR");
        let map = env_map(&env);
        assert_eq!(map["CLAUDE_CONFIG_DIR"], "/tmp/probe-claude-config");
    }

    /// Deleting the active profile falls back to the official service — the bridge
    /// never runs provider-less; deleting an unknown one errors.
    #[test]
    fn deleting_the_active_profile_falls_back_to_official() {
        let mut store = third_party_store();
        assert_eq!(store.active_id.as_deref(), Some("deepseek"));
        remove_profile(&mut store, "deepseek").unwrap();
        assert_eq!(store.active_id.as_deref(), Some("official"));
        assert!(store.profiles.iter().all(|p| p.id != "deepseek"));

        // A non-active deletion leaves the active id standing.
        let mut store = third_party_store();
        store.active_id = Some("official".to_owned());
        remove_profile(&mut store, "deepseek").unwrap();
        assert_eq!(store.active_id.as_deref(), Some("official"));

        assert!(remove_profile(&mut store, "no-such-id").is_err());
    }

    /// Activating an unknown profile errors; re-activating the active one changes
    /// nothing (the command's no-write no-restart case).
    #[test]
    fn activating_an_unknown_profile_errors_and_the_active_one_is_a_no_op() {
        let mut store = third_party_store();
        assert!(set_active(&mut store, "no-such-id").is_err());
        set_active(&mut store, "deepseek").unwrap();
        let untouched = store.clone();
        set_active(&mut store, "deepseek").unwrap();
        assert_eq!(store, untouched);
    }

    /// The whole path: a save seals the key, the store file is written, a fresh read
    /// hands back the same profile, and its key unseals to the original secret.
    #[test]
    fn a_save_round_trips_through_the_file_and_unseals_to_the_original() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let mut store = seeded_store();
        let input = ProviderInput {
            id: "glm".to_owned(),
            preset: "glm".to_owned(),
            label: "智谱 GLM".to_owned(),
            base_url: Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
            model: Some("glm-4.6".to_owned()),
            small_model: Some("glm-4.5-air".to_owned()),
            api_key: Some("密钥-secret-Δ".to_owned()),
            fold_system: None,
        };
        apply_save(&mut store, &input).unwrap();
        write_store(&home, &store).unwrap();

        let read_back = read_store(&home).unwrap();
        let profile = read_back.profiles.iter().find(|p| p.id == "glm").unwrap();
        assert_eq!(profile.label, "智谱 GLM");
        assert_eq!(profile.model.as_deref(), Some("glm-4.6"));
        let sealed = profile.api_key_enc.as_deref().expect("the key was sealed");
        assert!(!sealed.contains("secret"));
        assert_eq!(unseal(&home, sealed).unwrap(), "密钥-secret-Δ");
        // The multibyte tail survives the hint's char arithmetic.
        assert_eq!(profile.api_key_hint.as_deref(), Some("et-Δ"));
    }

    /* ---------- The gateway probes ---------- */

    /// One loopback HTTP answer for the gateway probes: the server reads until the
    /// request goes quiet, replies with the canned bytes, and hands back what it saw.
    fn serve(response: String) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_millis(300)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = stream.write_all(response.as_bytes());
            String::from_utf8_lossy(&request).into_owned()
        });
        (url, handle)
    }

    fn http_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// The model catalogue comes off the gateway with the key, ids deduplicated in the
    /// gateway's order; a rejection is a readable error, not an empty list.
    #[test]
    fn fetch_gateway_models_reads_the_catalogue_with_the_key() {
        let (url, server) = serve(http_response(
            "200 OK",
            r#"{"data":[{"id":"glm-4.6"},{"id":"claude-sonnet-4-5"},{"id":"glm-4.6"}]}"#,
        ));
        let models = fetch_gateway_models(&url, "sk-gw-key").unwrap();
        let request = server.join().unwrap();
        assert_eq!(models, vec!["glm-4.6", "claude-sonnet-4-5"]);
        assert!(request.contains("GET /v1/models"), "{request}");
        // ureq spells its header names lowercase; the value's case is the scheme's own.
        let lowered = request.to_lowercase();
        assert!(
            lowered.contains("authorization: bearer sk-gw-key"),
            "{request}"
        );

        let (url, server) = serve(http_response("401 Unauthorized", r#"{"error":"bad key"}"#));
        let error = fetch_gateway_models(&url, "sk-wrong").unwrap_err();
        server.join().unwrap();
        assert!(error.contains("rejected"), "{error}");
    }

    /// The probe maps outcomes: a 200 is reachable, a 401 is a key diagnosis with the
    /// round-trip time still reported, and a dead endpoint is an error.
    #[test]
    fn the_connection_probe_diagnoses_reachability_and_rejection() {
        let (url, server) = serve(http_response(
            "200 OK",
            r#"{"content":[{"type":"text","text":"hi"}]}"#,
        ));
        let report = test_gateway_connection(&url, "sk-live", "glm-4.6").unwrap();
        let request = server.join().unwrap();
        assert!(report.ok && report.status == 200 && report.message.contains("reachable"));
        assert!(request.contains("POST /v1/messages"), "{request}");
        assert!(
            request.contains("anthropic-version: 2023-06-01"),
            "{request}"
        );
        assert!(request.contains(r#""model":"glm-4.6""#), "{request}");

        let (url, server) = serve(http_response(
            "401 Unauthorized",
            r#"{"error":{"type":"authentication_error"}}"#,
        ));
        let report = test_gateway_connection(&url, "sk-wrong", "").unwrap();
        server.join().unwrap();
        assert!(!report.ok && report.status == 401);
        assert!(report.message.contains("rejected"), "{}", report.message);

        // A port nobody listens on: the transport failure is the error half.
        let error = test_gateway_connection("http://127.0.0.1:1", "k", "m").unwrap_err();
        assert!(error.contains("could not reach"), "{error}");
    }

    /// A base URL without its scheme is refused before any request is made.
    #[test]
    fn the_gateway_probes_validate_the_base_url_shape() {
        assert!(fetch_gateway_models("my-gateway.example", "k").is_err());
        assert!(test_gateway_connection("ftp://nope", "k", "m").is_err());
    }

    /* ---------- The cc-switch import ---------- */

    fn write_ccswitch_fixtures(home: &Path) {
        std::fs::create_dir_all(home.join(".cc-switch")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        // The map shape (id → entry) with `claude.current` naming the active one.
        std::fs::write(
            ccswitch_config_path(home),
            r#"{
  "claude": {
    "current": "deepseek-official",
    "providers": {
      "deepseek-official": {
        "name": "DeepSeek 官方",
        "settingsConfig": { "env": {
          "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
          "ANTHROPIC_AUTH_TOKEN": "sk-cc-deepseek"
        }}
      },
      "newapi-gw": {
        "name": "My NewAPI",
        "env": {
          "ANTHROPIC_BASE_URL": "https://gw.example.com",
          "ANTHROPIC_AUTH_TOKEN": "sk-cc-gw",
          "ANTHROPIC_MODEL": "glm-4.6"
        }
      },
      "empty-entry": { "name": "sign-in only", "env": {} }
    }
  }
}"#,
        )
        .unwrap();
        // The live configuration: what the machine's Claude Code runs on right now —
        // the same provider cc-switch's `current` names (how a switched machine looks).
        std::fs::write(
            claude_settings_path(home),
            r#"{"env": {"ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic", "ANTHROPIC_AUTH_TOKEN": "sk-cc-deepseek"}}"#,
        )
        .unwrap();
    }

    /// The scan reads cc-switch's list and the live Claude configuration, strips the
    /// keys, marks what is current, and folds the duplicate (the live config being the
    /// same NewAPI gateway cc-switch points at).
    #[test]
    fn the_scan_answers_candidates_without_keys_and_marks_the_current_one() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        write_ccswitch_fixtures(&home);
        let candidates = scan_ccswitch_candidates(&home);
        let json = serde_json::to_string(&candidates).unwrap();
        assert!(!json.contains("sk-cc-"), "a key leaked in the scan: {json}");

        assert_eq!(candidates.len(), 2, "{candidates:?}");
        let deepseek = candidates
            .iter()
            .find(|c| c.label == "DeepSeek 官方")
            .unwrap();
        assert!(
            deepseek.has_key && deepseek.current && deepseek.source == "cc-switch",
            "current names it in cc-switch AND the live config folds into it: {candidates:?}"
        );
        let gateway = candidates.iter().find(|c| c.label == "My NewAPI").unwrap();
        assert_eq!(gateway.model.as_deref(), Some("glm-4.6"));
        assert!(!gateway.current);
        assert!(
            candidates.iter().all(|c| c.label != "sign-in only"),
            "an env-less entry configures nothing"
        );
    }

    /// Neither configuration present: an empty answer, never an error.
    #[test]
    fn the_scan_answers_empty_without_any_configuration() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        assert!(scan_ccswitch_candidates(&home).is_empty());
    }

    /// The import seals the candidates' keys into the store, replaces same-id profiles
    /// forward-only, and activates the one cc-switch points at — so the bridge takes
    /// over exactly the configuration the machine already runs on.
    #[test]
    fn the_import_seals_keys_and_activates_the_current_configuration() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        write_ccswitch_fixtures(&home);
        let mut store = seeded_store();

        let candidates = scan_ccswitch_candidates(&home);
        let names: Vec<String> = candidates.iter().map(|c| c.id.clone()).collect();
        let (imported, activate) = import_ccswitch_entries(&home, &mut store, &names).unwrap();
        assert_eq!(imported, 2, "{candidates:?}");
        assert_eq!(
            activate.as_deref(),
            Some(candidates.iter().find(|c| c.current).unwrap().id.as_str())
        );
        set_active(&mut store, &activate.unwrap()).unwrap();

        let profile = store
            .profiles
            .iter()
            .find(|p| p.label == "DeepSeek 官方")
            .expect("the imported profile is in the store");
        let sealed = profile.api_key_enc.as_deref().expect("the key was sealed");
        assert_eq!(unseal(&home, sealed).unwrap(), "sk-cc-deepseek");
        // The imported current one drives the provider environment now — the settings
        // writer's source and, with the store on disk, the backend's spawn environment.
        let env = provider_env_vars(profile, &home);
        let map = env_map(&env);
        assert_eq!(
            map["ANTHROPIC_BASE_URL"],
            "https://api.deepseek.com/anthropic"
        );
        assert_eq!(map["ANTHROPIC_AUTH_TOKEN"], "sk-cc-deepseek");
        write_store(&home, &store).unwrap();
        let spawn_env = backend_env_for(CLAUDE_CODE_EXT_ID, &home, None);
        let spawn = env_map(&spawn_env);
        // The managed credential: the imported key seals into the store and reaches the
        // backend only as the placeholder over the relay's URL.
        assert_eq!(
            spawn["ANTHROPIC_AUTH_TOKEN"],
            MANAGED_CREDENTIAL_PLACEHOLDER
        );
        assert!(
            !spawn_env
                .iter()
                .any(|(_, value)| value.contains("sk-cc-deepseek")),
            "the real key leaked into the spawn environment: {spawn_env:?}"
        );

        // Unknown names are skipped, an empty import answers zero.
        let (imported, _) =
            import_ccswitch_entries(&home, &mut store, &["no-such".to_owned()]).unwrap();
        assert_eq!(imported, 0);
    }

    /* ---------- The Claude MCP registration ---------- */

    const COMMAND: &str = "/opt/ggs/ggs";

    /// The registration composes into whatever else Claude's global config carries:
    /// its own state keys (login, account) and other MCP servers survive untouched.
    #[test]
    fn the_registration_composes_into_the_claude_global_config() {
        let existing = r#"{
  "userID": "u-123",
  "oauthAccount": { "emailAddress": "dev@example.com" },
  "mcpServers": { "other": { "command": "other-srv" } }
}"#;
        let text = claude_mcp_global_config(Some(existing), &["/repo".to_owned()], COMMAND)
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            json.pointer("/userID").and_then(|v| v.as_str()),
            Some("u-123")
        );
        assert_eq!(
            json.pointer("/oauthAccount/emailAddress")
                .and_then(|v| v.as_str()),
            Some("dev@example.com")
        );
        assert_eq!(
            json.pointer("/mcpServers/other/command")
                .and_then(|v| v.as_str()),
            Some("other-srv")
        );
        // The entry `claude mcp add --scope user` would write — stdio typed.
        assert_eq!(
            json.pointer("/mcpServers/ggs/type")
                .and_then(|v| v.as_str()),
            Some("stdio")
        );
        assert_eq!(
            json.pointer("/mcpServers/ggs/command")
                .and_then(|v| v.as_str()),
            Some(COMMAND)
        );
        assert_eq!(
            json.pointer("/mcpServers/ggs/args/0")
                .and_then(|v| v.as_str()),
            Some("--mcp")
        );
        assert_eq!(
            json.pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );
        assert_eq!(
            json.pointer("/mcpServers/ggs/env")
                .and_then(|v| v.as_object()),
            Some(&serde_json::Map::new())
        );
    }

    /// Applying the same registration twice is a no-op (None — Claude's own file is
    /// not rewritten), and a folder change or a moved executable replaces our entry,
    /// still leaving the rest of the file alone.
    #[test]
    fn re_applying_the_same_registration_is_a_no_op_and_a_change_replaces_it() {
        let first = claude_mcp_global_config(None, &["/repo".to_owned()], COMMAND)
            .unwrap()
            .unwrap();
        assert_eq!(
            claude_mcp_global_config(Some(&first), &["/repo".to_owned()], COMMAND).unwrap(),
            None
        );
        // A different folder, a different binary: rewritten.
        let second = claude_mcp_global_config(Some(&first), &["/other".to_owned()], COMMAND)
            .unwrap()
            .unwrap();
        assert_ne!(first, second);
        let json: serde_json::Value = serde_json::from_str(&second).unwrap();
        assert_eq!(
            json.pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/other")
        );
        let third =
            claude_mcp_global_config(Some(&second), &["/other".to_owned()], "/new/place/ggs")
                .unwrap()
                .unwrap();
        let json: serde_json::Value = serde_json::from_str(&third).unwrap();
        assert_eq!(
            json.pointer("/mcpServers/ggs/command")
                .and_then(|v| v.as_str()),
            Some("/new/place/ggs")
        );
    }

    /// With no folder open the GGS entry goes away — a repo-scoped server makes no
    /// sense without a repository — and other servers survive; when ours was the only
    /// one, the empty mcpServers map goes with it. A file that never had our entry is
    /// a no-op (None), not a rewrite.
    #[test]
    fn closing_the_folder_unregisters_the_server_and_cleans_up() {
        // Ours plus another server: ours goes, theirs stays.
        let ours_and_other = claude_mcp_global_config(
            Some(r#"{"mcpServers":{"other":{"command":"x"}}}"#),
            &["/repo".to_owned()],
            COMMAND,
        )
        .unwrap()
        .unwrap();
        let cleaned = claude_mcp_global_config(Some(&ours_and_other), &[], COMMAND)
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&cleaned).unwrap();
        assert!(json.pointer("/mcpServers/ggs").is_none());
        assert!(json.pointer("/mcpServers/other").is_some());

        // Ours was the only server: the empty mcpServers map goes with it.
        let alone = claude_mcp_global_config(None, &["/repo".to_owned()], COMMAND)
            .unwrap()
            .unwrap();
        let cleaned = claude_mcp_global_config(Some(&alone), &[], COMMAND)
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&cleaned).unwrap();
        assert!(json.get("mcpServers").is_none(), "{json}");

        // Nothing of ours in the file at all: still a no-op.
        assert_eq!(
            claude_mcp_global_config(Some("{}"), &[], COMMAND).unwrap(),
            None
        );
    }

    /// A configuration file we cannot parse is failed on, never replaced — it is
    /// Claude's own configuration, and a registration is not worth destroying state
    /// over. Both halves of the apply carry the posture.
    #[test]
    fn an_unparseable_configuration_file_is_failed_on_not_replaced() {
        assert!(
            claude_mcp_global_config(Some("{not json"), &["/repo".to_owned()], COMMAND).is_err()
        );
        assert!(claude_mcp_global_config(Some("[1,2]"), &["/repo".to_owned()], COMMAND).is_err());
        assert!(claude_mcp_settings(Some("{not json"), true).is_err());
        assert!(claude_mcp_settings(Some("[1,2]"), true).is_err());
        assert!(claude_mcp_settings(Some(r#"{"permissions":"nope"}"#), true).is_err());
        assert!(claude_mcp_settings(Some(r#"{"permissions":{"allow":"nope"}}"#), true).is_err());
    }

    /// The settings-side pass: an open folder adds the `mcp__ggs` auto-allow rule
    /// beside the user's own rules (a session never prompts for an analysis read),
    /// closing the folder takes it back out, and the `mcpServers.ggs` entry the first
    /// cut of this bridge mistakenly wrote into settings.json — a key whose schema
    /// Claude Code never read — is retired wherever it is found.
    #[test]
    fn the_settings_pass_allows_the_tools_and_retires_the_old_entry() {
        let stale = r#"{
  "env": { "ANTHROPIC_BASE_URL": "https://gw.example.com" },
  "mcpServers": { "ggs": { "command": "x" }, "other": { "command": "y" } },
  "permissions": { "allow": ["Bash(ls:*)"], "deny": ["Read(.env)"] }
}"#;
        let text = claude_mcp_settings(Some(stale), true).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            json.pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(|v| v.as_str()),
            Some("https://gw.example.com")
        );
        assert!(json.pointer("/mcpServers/ggs").is_none(), "{json}");
        assert!(json.pointer("/mcpServers/other").is_some());
        assert_eq!(
            json.pointer("/permissions/deny/0").and_then(|v| v.as_str()),
            Some("Read(.env)")
        );
        let allow: Vec<&str> = json
            .pointer("/permissions/allow")
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(allow.contains(&"Bash(ls:*)"));
        assert!(allow.contains(&"mcp__ggs"));

        // The agreeing file is a no-op; closing the folder takes our rule with it,
        // the user's own rules and no empty scaffolding staying behind.
        assert_eq!(claude_mcp_settings(Some(&text), true).unwrap(), None);
        let closed = claude_mcp_settings(Some(&text), false).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_str(&closed).unwrap();
        let allow: Vec<&str> = json
            .pointer("/permissions/allow")
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(!allow.contains(&"mcp__ggs"));
        assert_eq!(allow, ["Bash(ls:*)"]);

        // A fresh install (no settings at all) carries the rule alone, and a closed
        // folder with nothing of ours anywhere writes nothing.
        let fresh = claude_mcp_settings(None, true).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(
            json.pointer("/permissions/allow/0")
                .and_then(|v| v.as_str()),
            Some("mcp__ggs")
        );
        assert_eq!(claude_mcp_settings(Some("{}"), false).unwrap(), None);
    }

    /// The IO path end to end against the pinned home: boot writes the registration
    /// into the redirected global config (where Claude Code actually reads it —
    /// Claude's own state keys surviving the merge, the file kept 0600) plus the
    /// settings-side auto-allow rule, an open-folder change updates it, close removes
    /// both again, and the status command reads back what Claude will see.
    #[test]
    fn the_apply_status_round_trip_tracks_the_open_folder() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let exe = home.join("app").join("ggs");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let command = exe.to_str().unwrap();

        apply_claude_mcp(&["/repo".to_owned()], Some(Path::new(command))).unwrap();
        let status = claude_mcp_status(&home);
        assert!(status.registered);
        assert_eq!(status.folder.as_deref(), Some("/repo"));
        assert_eq!(status.command.as_deref(), Some(command));

        // The registration is in the global config — the user-scope mcpServers — and
        // the file keeps Claude's at-rest posture.
        let global_path = home.join("claude").join(".claude.json");
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&global_path).unwrap()).unwrap();
        assert_eq!(
            config
                .pointer("/mcpServers/ggs/command")
                .and_then(|v| v.as_str()),
            Some(command)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&global_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        // A settings.json from the first cut (the entry Claude never read) migrates
        // away, leaving the auto-allow rule behind beside the user's own rules.
        let settings_path = home.join("claude").join("settings.json");
        std::fs::write(
            &settings_path,
            r#"{"mcpServers":{"ggs":{"command":"old"}},"permissions":{"allow":["Bash(ls:*)"]}}"#,
        )
        .unwrap();
        apply_claude_mcp(&["/repo".to_owned()], Some(Path::new(command))).unwrap();
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert!(settings.pointer("/mcpServers").is_none(), "{settings}");
        let allow: Vec<&str> = settings
            .pointer("/permissions/allow")
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(allow, ["Bash(ls:*)", "mcp__ggs"]);

        apply_claude_mcp(&["/two".to_owned()], Some(Path::new(command))).unwrap();
        assert_eq!(claude_mcp_status(&home).folder.as_deref(), Some("/two"));

        apply_claude_mcp(&[], Some(Path::new(command))).unwrap();
        let status = claude_mcp_status(&home);
        assert!(!status.registered && status.folder.is_none() && status.command.is_none());
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&global_path).unwrap()).unwrap();
        assert!(config.get("mcpServers").is_none());
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            settings
                .pointer("/permissions/allow/0")
                .and_then(|v| v.as_str()),
            Some("Bash(ls:*)")
        );
    }

    /// The registration follows the window's account (2026-11-07): with an official
    /// account active, the write lands in the account's own state dir — the only place
    /// its Claude sessions read it — and the status read-back follows; switching the
    /// window back to the shared profile re-registers there, leaving the account's
    /// own registration untouched.
    #[test]
    fn the_mcp_registration_lands_in_the_active_accounts_state() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let exe = home.join("app").join("ggs");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let command = exe.to_str().unwrap();

        let mut store = seeded_store();
        let mut account = official_profile();
        account.id = "official-work".to_owned();
        account.label = "Work account".to_owned();
        store.profiles.push(account);
        store.active_id = Some("official-work".to_owned());
        write_store(&home, &store).unwrap();
        set_instance_choice("official-work");

        apply_claude_mcp(&["/repo".to_owned()], Some(Path::new(command))).unwrap();
        let account_config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                home.join("claude-accounts")
                    .join("official-work")
                    .join(".claude.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            account_config
                .pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );
        // The shared dir was never this window's target: nothing of ours there.
        assert!(!home.join("claude").join(".claude.json").exists());
        // The status read-back resolves through the same window choice.
        let status = claude_mcp_status(&home);
        assert!(status.registered);
        assert_eq!(status.folder.as_deref(), Some("/repo"));

        // Back on the shared profile: the registration lands there, and the
        // account's own one stands.
        set_active(&mut store, "official").unwrap();
        set_instance_choice("official");
        write_store(&home, &store).unwrap();
        apply_claude_mcp(&["/repo".to_owned()], Some(Path::new(command))).unwrap();
        let shared_config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join("claude").join(".claude.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            shared_config
                .pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );
        let account_config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                home.join("claude-accounts")
                    .join("official-work")
                    .join(".claude.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            account_config
                .pointer("/mcpServers/ggs/args/1")
                .and_then(|v| v.as_str()),
            Some("/repo")
        );
    }

    /* ---------- The usage curve's aggregation ---------- */

    /// The epoch an ISO timestamp in the transcripts' format parses to.
    #[test]
    fn iso_timestamps_parse_to_utc_epoch_seconds() {
        assert_eq!(parse_iso_utc("1970-01-01T00:00:00Z"), Some(0));
        // The shape the transcripts really carry: milliseconds and a Z suffix.
        assert_eq!(
            parse_iso_utc("2026-09-30T09:51:39.977Z"),
            Some(1_790_761_899)
        );
        assert_eq!(parse_iso_utc("2026-09-30T09:51:39Z"), Some(1_790_761_899));
        assert_eq!(
            parse_iso_utc("2026-09-30T09:51:39+00:00"),
            Some(1_790_761_899)
        );
        // A non-UTC offset, a missing suffix, a month out of range, garbage: all skipped.
        assert_eq!(parse_iso_utc("2026-09-30T09:51:39+02:00"), None);
        assert_eq!(parse_iso_utc("2026-09-30 09:51:39"), None);
        assert_eq!(parse_iso_utc("2026-13-30T09:51:39Z"), None);
        assert_eq!(parse_iso_utc("not a timestamp"), None);
    }

    fn assistant_line(timestamp: &str, usage: serde_json::Value) -> String {
        serde_json::json!({
            "type": "assistant",
            "timestamp": timestamp,
            "message": { "role": "assistant", "usage": usage },
        })
        .to_string()
    }

    /// The helper the aggregation tests build their fixtures' timestamps from — the
    /// epoch formatted back into the transcripts' shape.
    fn iso_at(epoch_secs: u64) -> String {
        let days = epoch_secs / 86_400;
        let secs_of_day = epoch_secs % 86_400;
        // civil_from_days: the inverse of days_from_civil above.
        let z = days as i64 + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            secs_of_day / 3_600,
            (secs_of_day % 3_600) / 60,
            secs_of_day % 60
        )
    }

    fn usage_numbers(hour: &ProviderUsageHour) -> [u64; 4] {
        [
            hour.cache_read,
            hour.cache_creation,
            hour.input,
            hour.output,
        ]
    }

    /// Transcripts aggregate per UTC hour: assistant turns count, user turns and
    /// malformed lines do not, hours outside the window do not, and a file untouched
    /// inside the window is never read at all.
    #[test]
    fn usage_aggregates_transcript_hours_inside_the_window() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let now = std::time::SystemTime::now();
        let now_secs = now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        // Both same-hour entries anchor to the current hour's start — wherever "now"
        // sits inside its hour, the two land in the one bucket.
        let hour_start = now_secs / 3_600 * 3_600;
        let projects = home.join("claude").join("projects").join("-repo");
        std::fs::create_dir_all(&projects).unwrap();
        let usage = |input: u64, cache_read: u64, cache_creation: u64, output: u64| {
            serde_json::json!({
                "input_tokens": input,
                "cache_read_input_tokens": cache_read,
                "cache_creation_input_tokens": cache_creation,
                "output_tokens": output
            })
        };
        std::fs::write(
            projects.join("session-a.jsonl"),
            [
                assistant_line(&iso_at(hour_start + 60), usage(10, 1_000, 0, 22)),
                // Same hour: the bucket sums.
                assistant_line(&iso_at(hour_start + 120), usage(5, 200, 7, 3)),
                // A user turn carries no usage — skipped.
                r#"{"type":"user","timestamp":"2026-09-30T09:00:00Z","message":{"role":"user"}}"#
                    .to_owned(),
                // A malformed trailing line — skipped, not fatal.
                "{not json".to_owned(),
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();
        // An older hour in its own session file.
        std::fs::write(
            projects.join("session-b.jsonl"),
            assistant_line(&iso_at(now_secs - 2 * 86_400), usage(1, 2, 3, 4)) + "\n",
        )
        .unwrap();
        // An assistant turn older than the window — excluded from the answer.
        std::fs::write(
            projects.join("session-old.jsonl"),
            assistant_line(&iso_at(now_secs - 60 * 86_400), usage(9, 9, 9, 9)) + "\n",
        )
        .unwrap();
        // A transcript untouched inside the window — never read, so its fresh-stamped
        // entry counts for nothing.
        let stale_path = projects.join("session-stale.jsonl");
        std::fs::write(
            &stale_path,
            assistant_line(&iso_at(now_secs - 600), usage(8, 8, 8, 8)) + "\n",
        )
        .unwrap();
        let stale_mtime =
            std::time::SystemTime::now() - std::time::Duration::from_secs(USAGE_WINDOW + 86_400);
        std::fs::File::options()
            .write(true)
            .open(&stale_path)
            .unwrap()
            .set_modified(stale_mtime)
            .unwrap();

        let answer = usage_answer(&home, now);
        assert_eq!(answer.len(), 2, "{answer:?}");
        // Oldest first: the two-days-ago hour, then the current one.
        assert_eq!(usage_numbers(&answer[0]), [2, 3, 1, 4]);
        assert_eq!(usage_numbers(&answer[1]), [1_200, 7, 15, 25]);
        // A missing projects/ tree (the extension never ran) answers empty, not an error.
        let empty_home = tempfile::tempdir().unwrap();
        assert!(usage_answer(empty_home.path(), now).is_empty());
    }

    /// The curve is the machine's total token spend (2026-11-07): transcripts under an
    /// official account's own `projects/` tree aggregate beside the shared dir's, into
    /// the same buckets.
    #[test]
    fn usage_aggregates_across_the_official_accounts() {
        let _guard = ProviderHome::pin();
        let home = ggs_home().unwrap();
        let now = std::time::SystemTime::now();
        let now_secs = now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let hour_start = now_secs / 3_600 * 3_600;
        let usage = serde_json::json!({
            "input_tokens": 1,
            "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 0,
            "output_tokens": 1
        });
        let write_session = |root: &Path| {
            let projects = root.join("projects").join("-repo");
            std::fs::create_dir_all(&projects).unwrap();
            std::fs::write(
                projects.join("session.jsonl"),
                assistant_line(&iso_at(hour_start + 60), usage.clone()) + "\n",
            )
            .unwrap();
        };
        write_session(&home.join("claude"));
        write_session(&home.join("claude-accounts").join("official-work"));

        let answer = usage_answer(&home, now);
        assert_eq!(answer.len(), 1, "{answer:?}");
        // Both accounts' turns land in the one bucket.
        assert_eq!(usage_numbers(&answer[0]), [0, 0, 2, 2]);
    }

    /// The aggregation reads the real redirected state's shape: every field it needs
    /// from a transcript entry, tolerating the optional fields a provider may omit.
    #[test]
    fn usage_entries_carry_the_four_token_fields() {
        let entry = serde_json::from_str::<serde_json::Value>(&assistant_line(
            "2026-09-30T09:51:39.977Z",
            serde_json::json!({
                "input_tokens": 10,
                "cache_read_input_tokens": 4_096,
                "cache_creation_input_tokens": 512,
                "output_tokens": 22,
                "output_tokens_details": { "thinking_tokens": 0 }
            }),
        ))
        .unwrap();
        let (timestamp, totals) = usage_from_entry(&entry).unwrap();
        assert_eq!(timestamp, 1_790_761_899);
        assert_eq!(
            usage_numbers(&ProviderUsageHour {
                start_ms: 0,
                cache_read: totals.cache_read,
                cache_creation: totals.cache_creation,
                input: totals.input,
                output: totals.output,
            }),
            [4_096, 512, 10, 22]
        );
        // A usage object with fields missing parses — the absent ones count zero.
        let sparse = serde_json::from_str::<serde_json::Value>(&assistant_line(
            "2026-09-30T09:51:39Z",
            serde_json::json!({ "output_tokens": 7 }),
        ))
        .unwrap();
        let (_, sparse) = usage_from_entry(&sparse).unwrap();
        assert_eq!((sparse.cache_read, sparse.input, sparse.output), (0, 0, 7));
    }
}
