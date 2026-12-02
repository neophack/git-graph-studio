mod net_proxy;

use std::path::{Path, PathBuf};
use std::process::Command;

use hanafubuki_agent_sandbox::{
    helper_dispatch, AgentWindowsSandbox, Sandbox, SandboxPolicy,
};
use net_proxy::{patch_macos_seatbelt_network, start_filtering_proxy, NetworkMode};
use serde::{Deserialize, Serialize};

const POLICY_CACHE_VERSION: u32 = 2;

#[derive(Serialize)]
struct StatusOutput {
    available: bool,
    backend: Option<String>,
    reason: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct CachedWrapPrefix {
    version: u32,
    prefix: Vec<String>,
}

fn detect_sandbox() -> Sandbox {
    let base = Sandbox::detect();
    base.with_windows_sandbox(Some(AgentWindowsSandbox::Unelevated))
}

fn print_status() -> i32 {
    let sandbox = detect_sandbox();
    let out = match sandbox.status() {
        hanafubuki_agent_sandbox::SandboxStatus::Available { backend } => StatusOutput {
            available: true,
            backend: Some(backend),
            reason: None,
        },
        hanafubuki_agent_sandbox::SandboxStatus::Unavailable { reason } => StatusOutput {
            available: false,
            backend: None,
            reason: Some(reason),
        },
    };
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_owned())
    );
    0
}

fn fnv1a_hash(
    mode: &str,
    ro_roots: &[PathBuf],
    rw_roots: &[PathBuf],
    binds: &[(PathBuf, String)],
    network_mode: NetworkMode,
) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    };
    mix(env!("CARGO_PKG_VERSION").as_bytes());
    mix(&POLICY_CACHE_VERSION.to_le_bytes());
    mix(mode.as_bytes());
    mix(network_mode.as_str().as_bytes());
    for p in ro_roots {
        mix(b"RO:");
        mix(p.to_string_lossy().as_bytes());
    }
    for p in rw_roots {
        mix(b"RW:");
        mix(p.to_string_lossy().as_bytes());
    }
    for (host, guest) in binds {
        mix(b"BIND:");
        mix(host.to_string_lossy().as_bytes());
        mix(b"->");
        mix(guest.as_bytes());
    }
    format!("{h:016x}")
}

fn load_cached_prefix(cache_dir: &Path, key: &str) -> Option<Vec<String>> {
    let path = cache_dir.join(format!("{key}.json"));
    let text = std::fs::read_to_string(path).ok()?;
    let entry: CachedWrapPrefix = serde_json::from_str(&text).ok()?;
    if entry.version != POLICY_CACHE_VERSION || entry.prefix.is_empty() {
        return None;
    }
    // Verify the wrapper program in the cached prefix still exists.
    let prog = &entry.prefix[0];
    if Path::new(prog).is_absolute() && !Path::new(prog).is_file() {
        return None;
    }
    Some(entry.prefix)
}

fn save_cached_prefix(cache_dir: &Path, key: &str, prefix: &[String]) {
    if prefix.is_empty() {
        return;
    }
    if std::fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let payload = match serde_json::to_string(&CachedWrapPrefix {
        version: POLICY_CACHE_VERSION,
        prefix: prefix.to_vec(),
    }) {
        Ok(s) => s,
        Err(_) => return,
    };
    let final_path = cache_dir.join(format!("{key}.json"));
    let tmp_path = cache_dir.join(format!("{key}.{}.tmp", std::process::id()));
    if std::fs::write(&tmp_path, payload).is_ok() {
        let _ = std::fs::rename(&tmp_path, &final_path);
    }
}

fn exec_or_status(mut cmd: Command, prog: &str) -> i32 {
    #[cfg(unix)]
    {
        // Replace `ggs-sandbox` in-place via `execvp` on Unix: eliminates the extra
        // resident wrapper process, saves memory, and preserves native signal delivery.
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("ggs-sandbox: failed to exec {prog}: {err}");
        127
    }
    #[cfg(not(unix))]
    {
        spawn_and_wait(cmd, prog)
    }
}

fn spawn_and_wait(mut cmd: Command, prog: &str) -> i32 {
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("ggs-sandbox: failed to spawn {prog}: {err}");
            127
        }
    }
}

fn run_sandboxed(args: &[String]) -> i32 {
    let mut mode = String::from("plugin");
    let mut ro_roots: Vec<PathBuf> = Vec::new();
    let mut rw_roots: Vec<PathBuf> = Vec::new();
    let mut binds: Vec<(PathBuf, String)> = Vec::new();
    let mut network_mode = NetworkMode::None;
    let mut cache_dir: Option<PathBuf> = std::env::var_os("GGS_SANDBOX_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut command: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                command.extend_from_slice(&args[i + 1..]);
                break;
            }
            "--mode" => {
                if let Some(val) = args.get(i + 1) {
                    mode = val.clone();
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: --mode requires a value");
                    return 2;
                }
            }
            "--cache-dir" => {
                if let Some(val) = args.get(i + 1) {
                    if !val.trim().is_empty() {
                        cache_dir = Some(PathBuf::from(val));
                    }
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: --cache-dir requires a path");
                    return 2;
                }
            }
            "--ro" => {
                if let Some(val) = args.get(i + 1) {
                    ro_roots.push(PathBuf::from(val));
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: --ro requires a path");
                    return 2;
                }
            }
            "--rw" | "--allow" | "--root" => {
                if let Some(val) = args.get(i + 1) {
                    rw_roots.push(PathBuf::from(val));
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: {} requires a path", args[i]);
                    return 2;
                }
            }
            "--bind" => {
                if let Some(val) = args.get(i + 1) {
                    if let Some((host, guest)) = val.rsplit_once(':') {
                        let host_path = PathBuf::from(host);
                        if !rw_roots.contains(&host_path) {
                            rw_roots.push(host_path.clone());
                        }
                        if !guest.is_empty() {
                            binds.push((host_path, guest.to_owned()));
                        }
                    }
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: --bind requires <host_dir>:<guest_dir>");
                    return 2;
                }
            }
            "--network" => {
                network_mode = NetworkMode::All;
                i += 1;
            }
            "--network-mode" => {
                if let Some(val) = args.get(i + 1) {
                    let Some(parsed) = NetworkMode::parse(val) else {
                        eprintln!(
                            "ggs-sandbox: invalid --network-mode {val} (expected all|external|internal|none)"
                        );
                        return 2;
                    };
                    network_mode = parsed;
                    i += 2;
                } else {
                    eprintln!("ggs-sandbox: --network-mode requires a value");
                    return 2;
                }
            }
            other => {
                eprintln!("ggs-sandbox: unknown flag {other}");
                return 2;
            }
        }
    }

    if command.is_empty() {
        eprintln!("ggs-sandbox: missing command after --");
        return 2;
    }

    let os_network = network_mode.os_network_enabled();
    let proxy_port = if network_mode.needs_proxy() {
        match start_filtering_proxy(network_mode) {
            Ok(port) => Some(port),
            Err(err) => {
                eprintln!("ggs-sandbox: {err}");
                return 126;
            }
        }
    } else {
        None
    };

    let cache_key = if !network_mode.needs_proxy() {
        cache_dir
            .as_ref()
            .map(|_| fnv1a_hash(&mode, &ro_roots, &rw_roots, &binds, network_mode))
    } else {
        None
    };
    let mut wrapped =
        if let (Some(dir), Some(key)) = (cache_dir.as_deref(), cache_key.as_deref()) {
            if let Some(mut cached_prefix) = load_cached_prefix(dir, key) {
                cached_prefix.extend(command);
                cached_prefix
            } else {
                let policy = build_policy(&mode, ro_roots, rw_roots, os_network);
                let sandbox = detect_sandbox();
                let full = match sandbox.wrap(&policy, command.clone()) {
                    Ok(argv) => argv,
                    Err(err) => {
                        eprintln!("ggs-sandbox: {err}");
                        return 126;
                    }
                };
                if full.len() > command.len()
                    && full[full.len() - command.len()..] == command[..]
                {
                    save_cached_prefix(dir, key, &full[..full.len() - command.len()]);
                }
                full
            }
        } else {
            let policy = build_policy(&mode, ro_roots, rw_roots, os_network);
            let sandbox = detect_sandbox();
            match sandbox.wrap(&policy, command) {
                Ok(argv) => argv,
                Err(err) => {
                    eprintln!("ggs-sandbox: {err}");
                    return 126;
                }
            }
        };

    if let Some(port) = proxy_port {
        if let Err(err) = patch_macos_seatbelt_network(&mut wrapped, network_mode, port) {
            eprintln!("ggs-sandbox: {err}");
            return 126;
        }
    }

    let Some((prog, rest)) = wrapped.split_first() else {
        eprintln!("ggs-sandbox: empty wrapped command");
        return 126;
    };

    let mut cmd = Command::new(prog);
    cmd.args(rest);
    cmd.env("GGS_SANDBOX_NETWORK_MODE", network_mode.as_str());
    if let Some((host, guest)) = binds.first() {
        cmd.env("GGS_SANDBOX_BIND_SOURCE", host);
        cmd.env("GGS_SANDBOX_BIND_TARGET", guest);
    }
    if let Some(port) = proxy_port {
        for (k, v) in net_proxy::proxy_env_pairs(port) {
            cmd.env(k, v);
        }
        return spawn_and_wait(cmd, prog);
    }
    exec_or_status(cmd, prog)
}

fn build_policy(
    mode: &str,
    ro_roots: Vec<PathBuf>,
    rw_roots: Vec<PathBuf>,
    network_access: bool,
) -> SandboxPolicy {
    match mode {
        "read-only" => SandboxPolicy::ReadOnly,
        "workspace-write" => SandboxPolicy::WorkspaceWrite {
            writable_roots: rw_roots,
            network_access,
        },
        "full-access" | "off" => SandboxPolicy::FullAccess,
        _ => SandboxPolicy::Plugin {
            readable_roots: ro_roots,
            writable_roots: rw_roots,
            network_access,
        },
    }
}

fn main() {
    helper_dispatch();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("status") => print_status(),
        Some("run") => run_sandboxed(&args[1..]),
        _ => {
            eprintln!(
                "usage: ggs-sandbox <status|run --mode <plugin|workspace-write|read-only> [--cache-dir <dir>] [--ro <dir>] [--rw <dir>] [--network|--network-mode <all|external|internal|none>] -- <cmd> ...>"
            );
            2
        }
    };
    std::process::exit(code);
}
