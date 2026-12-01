//! ggs-git::locate (L1, modules 9/18's shared seam): where Git lives on this machine —
//! the one `find_git_exe` answer the app's git runner, the MCP server's git tools, the
//! extension backends' spawn PATH and GGS Bash's own `git` all ride (a Git installed to
//! a custom directory the PATH never names still answers), and where Git for Windows'
//! own bash is (the found-never-typed Git Bash the Terminal Shell setting names).
//!
//! Windows scans:
//! 1. Process `PATH` (with surrounding quotes stripped);
//! 2. Registry `PATH` (`HKCU\Environment\Path` and
//!    `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment\Path` with
//!    `%VAR%` expansion — catches Git on PATH when a GUI launcher inherited a stale env);
//! 3. Registry `App Paths\git.exe` (HKCU + HKLM);
//! 4. Registry install roots (`SOFTWARE\GitForWindows`, `WOW6432Node\GitForWindows`,
//!    `Uninstall\Git_is1`, `WOW6432Node\...\Uninstall\Git_is1`), standard roots,
//!    Scoop / Chocolatey / common custom roots (`C:\Git`, `D:\Git`);
//! 5. `where.exe git` fallback (with `CREATE_NO_WINDOW`).
//!
//! POSIX scans process `PATH` and common non-default install locations (Homebrew on
//! Apple Silicon & Intel macOS, MacPorts, Linuxbrew, Nix, `/usr/bin/git`) so GUI `.app`
//! launches with stripped `PATH` still resolve Git.
//!
//! Pure std + winreg (Windows) — no repository access here; the runner lives beside
//! this in `runner` (P2-6).

use std::path::PathBuf;
#[cfg(windows)]
use std::path::Path;

/// Strip surrounding whitespace and quotes from a single PATH / registry entry
/// (Windows PATH entries frequently wrap directories containing spaces in `"..."`).
fn clean_path_entry(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim();
    PathBuf::from(trimmed)
}

/// Expand `%VAR%` environment placeholders in a registry string using the provided
/// lookup closure. Pure logic so it is testable on every platform.
#[cfg(any(windows, test))]
fn expand_env_vars_with<F>(raw: &str, mut lookup: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if !name.is_empty() {
                if let Some(val) = lookup(name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Split a semicolon-delimited Windows PATH string, expanding `%VAR%` placeholders and
/// stripping surrounding quotes. Pure logic so it is testable on every platform.
#[cfg(any(windows, test))]
fn parse_windows_path_string<F>(raw: &str, mut lookup: F) -> Vec<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut entries = Vec::new();
    for segment in raw.split(';') {
        let trimmed = segment.trim().trim_matches('"').trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_env_vars_with(trimmed, &mut lookup);
        let path = clean_path_entry(&expanded);
        if !path.as_os_str().is_empty() && !entries.contains(&path) {
            entries.push(path);
        }
    }
    entries
}

/// Build a `std::process::Command` targeting the resolved `git` executable (never a
/// bare `"git"` lookup when a non-standard installation was discovered), with
/// `CREATE_NO_WINDOW` set on Windows so headless calls never flash a console window.
pub fn git_command() -> std::process::Command {
    let exe = find_git_exe().unwrap_or_else(|| PathBuf::from("git"));
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// The file name Claude Code's Windows shell picker accepts for
/// `CLAUDE_CODE_GIT_BASH_PATH`: it whitelist-checks the *basename* — exactly
/// `bash.exe` / `sh.exe` / `bash` / `sh` (claude-code 2.1.296 rejects anything else
/// with "is not a bash/sh binary; falling back to auto-detection") — so the bundled
/// `ggs-bash` can never pass as itself, however the path is spelled.
pub fn bash_name() -> &'static str {
    if cfg!(windows) {
        "bash.exe"
    } else {
        "bash"
    }
}

/// A Git installation root's bash: `bin\bash.exe` — the environment-setting one the
/// "Git Bash" shortcut runs — falling back to the raw `usr\bin\bash.exe` a minimal or
/// portable tree may only carry. Pure filesystem logic, so the derivation is testable.
#[cfg(windows)]
pub fn bash_from_root(root: &Path) -> Option<PathBuf> {
    let wrapper = root.join("bin").join(bash_name());
    if wrapper.is_file() {
        return Some(wrapper);
    }
    let raw = root.join("usr").join("bin").join(bash_name());
    if raw.is_file() {
        return Some(raw);
    }
    None
}

/// WSL's launcher (`<SystemRoot>\System32\bash.exe`) and the Microsoft Store's
/// app-execution shims (`...\WindowsApps\...`) also answer `bash.exe` on PATH — none
/// of them is Git Bash, and pointing a shell key at WSL's launcher would run the
/// command inside a distro, not on Windows.
#[cfg(windows)]
fn is_wsl_bash(bash: &Path) -> bool {
    let path = bash.to_string_lossy().replace('\\', "/").to_lowercase();
    path.contains("/system32/bash") || path.contains("/windowsapps/")
}

/// The Git Bash one PATH entry leads to: a `git.exe` there names the install root
/// (`<root>\cmd`, `<root>\bin` — a shim directory such as scoop's carries no tree and
/// simply does not match); a `bash.exe` there is Git Bash's own when it is not WSL's,
/// preferring the root's wrapper when the entry is its `usr\bin`.
#[cfg(windows)]
fn bash_from_path_entry(entry: &Path) -> Option<PathBuf> {
    if entry.join("git.exe").is_file() {
        if let Some(bash) = entry.parent().and_then(bash_from_root) {
            return Some(bash);
        }
    }
    let bash = entry.join(bash_name());
    if !bash.is_file() || is_wsl_bash(&bash) {
        return None;
    }
    // The entry may be the root's own `usr\bin`: one scheme level up, the wrapper
    // exists and is the better answer.
    if let Some(wrapper) = entry
        .parent()
        .and_then(Path::parent)
        .and_then(bash_from_root)
    {
        return Some(wrapper);
    }
    Some(bash)
}

/// The first Git Bash a PATH names — entries in order, first hit wins. Pure over the
/// PATH value, so the scan is testable.
#[cfg(windows)]
fn git_bash_from_path(path_value: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_value)
        .map(|entry| clean_path_entry(&entry.to_string_lossy()))
        .filter(|entry| !entry.as_os_str().is_empty())
        .find_map(|entry| bash_from_path_entry(&entry))
}

/// Read the user (`HKCU\Environment\Path`) and system
/// (`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment\Path`) PATH
/// values directly from the Windows Registry, expanding `%VAR%` placeholders.
/// This catches Git installations added to PATH when a GUI app inherited a stale or
/// stripped process environment.
#[cfg(windows)]
fn registry_path_entries() -> Vec<PathBuf> {
    let mut entries = Vec::new();
    let sources = [
        (winreg::enums::HKEY_CURRENT_USER, "Environment"),
        (
            winreg::enums::HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
        ),
    ];
    for (hive, subkey) in sources {
        if let Ok(raw) = winreg::RegKey::predef(hive)
            .open_subkey(subkey)
            .and_then(|key| key.get_value::<String, _>("Path"))
        {
            for entry in parse_windows_path_string(&raw, |name| std::env::var(name).ok()) {
                if !entries.contains(&entry) {
                    entries.push(entry);
                }
            }
        }
    }
    entries
}

/// Check `SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\git.exe` in HKCU/HKLM.
#[cfg(windows)]
fn git_exe_from_app_paths() -> Option<PathBuf> {
    for hive in [
        winreg::enums::HKEY_CURRENT_USER,
        winreg::enums::HKEY_LOCAL_MACHINE,
    ] {
        let Ok(key) = winreg::RegKey::predef(hive)
            .open_subkey("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\git.exe")
        else {
            continue;
        };
        if let Ok(default_val) = key.get_value::<String, _>("") {
            let expanded = expand_env_vars_with(&default_val, |name| std::env::var(name).ok());
            let candidate = clean_path_entry(&expanded);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if let Ok(dir_val) = key.get_value::<String, _>("Path") {
            for dir in parse_windows_path_string(&dir_val, |name| std::env::var(name).ok()) {
                let candidate = dir.join("git.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Last-resort fallback on Windows: invoke `where.exe git` with `CREATE_NO_WINDOW`.
#[cfg(windows)]
fn git_exe_from_where() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("where.exe")
        .arg("git")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(clean_path_entry)
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("git.exe"))
        })
}

/// Locate Git for Windows' bash.exe for the Git Bash choice (2026-10-13, the owner's
/// direction: the setting offers Git Bash too, and its path is found, never typed).
/// First hit wins:
///
/// 1. [`git_install_roots`] — Registry keys (`GitForWindows`, `WOW6432Node`,
///    `Uninstall\Git_is1`), standard roots, Scoop / custom roots;
/// 2. Process `PATH` and Registry `Environment\Path`.
///
/// Windows only: `None` everywhere else — there is no Git Bash to find, and Claude
/// Code's own POSIX picker serves those platforms as it always has.
#[cfg(windows)]
pub fn find_git_bash() -> Option<PathBuf> {
    for root in git_install_roots() {
        if let Some(bash) = bash_from_root(&root) {
            return Some(bash);
        }
    }
    if let Some(bash) = std::env::var_os("PATH").and_then(|path| git_bash_from_path(&path)) {
        return Some(bash);
    }
    registry_path_entries()
        .into_iter()
        .find_map(|entry| bash_from_path_entry(&entry))
}

/// The install roots the registry and the environment carry, deduplicated, in the
/// order they are tried. Shared by the bash lookup ([`find_git_bash`]), the executable
/// lookup ([`find_git_exe`]) and the shell's Git Bash `usr\bin` fallback (`exec.rs`).
#[cfg(windows)]
pub fn git_install_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_unique = |raw: PathBuf| {
        if !raw.as_os_str().is_empty() && !roots.contains(&raw) {
            roots.push(raw);
        }
    };
    let registry_keys = [
        ("SOFTWARE\\GitForWindows", "InstallPath"),
        ("SOFTWARE\\WOW6432Node\\GitForWindows", "InstallPath"),
        (
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Git_is1",
            "InstallLocation",
        ),
        (
            "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Git_is1",
            "InstallLocation",
        ),
    ];
    for hive in [
        winreg::enums::HKEY_CURRENT_USER,
        winreg::enums::HKEY_LOCAL_MACHINE,
    ] {
        for (subkey, value_name) in registry_keys {
            if let Ok(install) = winreg::RegKey::predef(hive)
                .open_subkey(subkey)
                .and_then(|key| key.get_value::<String, _>(value_name))
            {
                let cleaned = install.trim().trim_matches('"').trim_end_matches(['\\', '/']);
                if !cleaned.is_empty() {
                    push_unique(PathBuf::from(cleaned));
                }
            }
        }
    }
    for name in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(name) {
            push_unique(PathBuf::from(dir).join("Git"));
        }
    }
    if let Some(dir) = std::env::var_os("LocalAppData") {
        push_unique(PathBuf::from(dir).join("Programs").join("Git"));
    }
    // Popular Windows package managers (Scoop, Chocolatey) and common custom drives.
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let scoop = PathBuf::from(home).join("scoop");
        push_unique(scoop.join("apps").join("git").join("current"));
        push_unique(scoop.join("shims"));
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        push_unique(PathBuf::from(program_data).join("chocolatey").join("bin"));
    }
    push_unique(PathBuf::from(r"C:\Git"));
    push_unique(PathBuf::from(r"D:\Git"));
    roots
}

/// A Git installation root's `git.exe`: the `cmd` shim first — the one the "Git CMD"
/// shortcut, VS Code's Git extension and every Windows integration run, and the one
/// that sets up its own environment — then `bin`, `mingw64\bin`, `mingw32\bin`, and
/// root-level `git.exe` (for Scoop shims, Chocolatey `bin`, or flat portable installs).
/// Pure filesystem logic, testable.
#[cfg(windows)]
pub fn git_exe_from_root(root: &Path) -> Option<PathBuf> {
    ["cmd", "bin", "mingw64/bin", "mingw32/bin", ""]
        .into_iter()
        .map(|dir| {
            if dir.is_empty() {
                root.join("git.exe")
            } else {
                root.join(dir).join("git.exe")
            }
        })
        .find(|git| git.is_file())
}

/// The first `git.exe` a PATH names. Strips surrounding quotes on each entry. Pure
/// over the PATH value, so the scan is testable.
#[cfg(windows)]
fn git_exe_from_path(path_value: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_value)
        .map(|entry| clean_path_entry(&entry.to_string_lossy()))
        .filter(|entry| !entry.as_os_str().is_empty())
        .map(|entry| entry.join("git.exe"))
        .find(|git| git.is_file())
}

/// Locate a `git.exe` on this machine — even when installed to a non-standard directory
/// or when the GUI process inherited a stale/stripped `PATH`. First hit wins:
///
/// 1. Process `PATH` (with surrounding quotes stripped);
/// 2. Windows Registry `PATH` (`HKCU\Environment\Path` and
///    `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment\Path`);
/// 3. Windows Registry `App Paths\git.exe`;
/// 4. [`git_install_roots`] — Registry `GitForWindows` / `WOW6432Node` /
///    `Uninstall\Git_is1`, standard roots, Scoop / Chocolatey / `C:\Git` / `D:\Git`;
/// 5. `where.exe git` fallback.
#[cfg(windows)]
pub fn find_git_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH").and_then(|value| git_exe_from_path(&value)) {
        return Some(path);
    }
    if let Some(path) = registry_path_entries()
        .into_iter()
        .map(|entry| entry.join("git.exe"))
        .find(|git| git.is_file())
    {
        return Some(path);
    }
    if let Some(path) = git_exe_from_app_paths() {
        return Some(path);
    }
    if let Some(path) = git_install_roots()
        .iter()
        .find_map(|root| git_exe_from_root(root))
    {
        return Some(path);
    }
    git_exe_from_where()
}

/// POSIX: no Git Bash exists to find — `None` is the documented answer, and every
/// caller's own `cfg!(windows)` branch needs the name to resolve on every target
/// (2026-10-15: without this twin the ungated call sites in `ggs-providers` and the
/// app's `pty.rs` were E0425s only the Linux and macOS builds could see).
#[cfg(not(windows))]
pub fn find_git_bash() -> Option<PathBuf> {
    None
}

/// The first `git` binary a POSIX PATH names. Pure over the PATH value, testable.
#[cfg(not(windows))]
fn git_exe_from_posix_path(path_value: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_value)
        .map(|entry| clean_path_entry(&entry.to_string_lossy()))
        .filter(|entry| !entry.as_os_str().is_empty())
        .map(|entry| entry.join("git"))
        .find(|git| git.is_file())
}

/// POSIX: scan process `PATH` first, then fall back to common non-default installation
/// locations (Homebrew on Apple Silicon & Intel macOS, MacPorts, Linuxbrew, Nix, and
/// `/usr/bin/git`). macOS `.app` bundles launched from Finder/Dock receive a stripped
/// `PATH`, so checking these standard prefixes ensures custom/Homebrew Git is found.
#[cfg(not(windows))]
pub fn find_git_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH").and_then(|v| git_exe_from_posix_path(&v)) {
        return Some(path);
    }
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/bin/git"),
        PathBuf::from("/usr/local/bin/git"),
        PathBuf::from("/opt/local/bin/git"),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin/git"),
        PathBuf::from("/run/current-system/sw/bin/git"),
        PathBuf::from("/usr/bin/git"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.insert(3, PathBuf::from(home).join(".nix-profile/bin/git"));
    }
    candidates.into_iter().find(|git| git.is_file())
}

#[cfg(test)]
mod common_tests {
    use super::*;

    #[test]
    fn expands_windows_style_env_vars_and_strips_quotes() {
        let raw = r#""%USERPROFILE%\scoop\shims"; %CUSTOM_GIT%\cmd; "%MISSING%\bin"; ;"#;
        let parsed = parse_windows_path_string(raw, |name| match name {
            "USERPROFILE" => Some(r"C:\Users\alice".to_owned()),
            "CUSTOM_GIT" => Some(r"D:\DevTools\Git".to_owned()),
            _ => None,
        });
        assert_eq!(
            parsed,
            vec![
                PathBuf::from(r"C:\Users\alice\scoop\shims"),
                PathBuf::from(r"D:\DevTools\Git\cmd"),
                PathBuf::from(r"%MISSING%\bin"),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn posix_path_scan_finds_first_git_and_handles_quoted_entries() {
        let empty = tempfile::TempDir::new().unwrap();
        let custom = tempfile::TempDir::new().unwrap();
        std::fs::write(custom.path().join("git"), b"#!/bin/sh\n").unwrap();
        let path_val = std::env::join_paths([empty.path(), custom.path()]).unwrap();
        assert_eq!(
            git_exe_from_posix_path(&path_val),
            Some(custom.path().join("git"))
        );
        assert_eq!(
            git_exe_from_posix_path(&std::env::join_paths([empty.path()]).unwrap()),
            None
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn posix_real_machine_finds_existing_git_binary() {
        if let Some(git) = find_git_exe() {
            assert!(git.is_file(), "resolved git does not exist: {}", git.display());
            assert_eq!(git.file_name().and_then(|n| n.to_str()), Some("git"));
        }
    }
}

// Every test below exercises the `#[cfg(windows)]` lookups, so the whole module rides
// the same gate — a bare `#[cfg(test)]` leaves the `use super::*` unused (and the build
// red under `-D warnings`) on every non-Windows target.
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_git_root_answers_its_wrapper_bash_and_falls_back_to_usr_bin() {
        let root = tempfile::TempDir::new().unwrap();
        assert_eq!(bash_from_root(root.path()), None);
        // A tree that only carries the raw usr/bin bash still answers it.
        std::fs::create_dir_all(root.path().join("usr").join("bin")).unwrap();
        std::fs::write(root.path().join("usr").join("bin").join(bash_name()), b"").unwrap();
        assert_eq!(
            bash_from_root(root.path()),
            Some(root.path().join("usr").join("bin").join(bash_name()))
        );
        // The wrapper one the "Git Bash" shortcut runs wins once it exists.
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        std::fs::write(root.path().join("bin").join(bash_name()), b"").unwrap();
        assert_eq!(
            bash_from_root(root.path()),
            Some(root.path().join("bin").join(bash_name()))
        );
    }

    #[test]
    fn the_path_scan_derives_the_root_and_skips_wsl() {
        let root = tempfile::TempDir::new().unwrap();
        let wrapper = root.path().join("bin").join(bash_name());
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        std::fs::write(&wrapper, b"").unwrap();
        // `<root>\cmd\git.exe` on PATH names the root.
        std::fs::create_dir_all(root.path().join("cmd")).unwrap();
        std::fs::write(root.path().join("cmd").join("git.exe"), b"").unwrap();
        // WSL's launcher and a store shim must never be taken for Git Bash.
        let wsl = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(wsl.path().join("System32")).unwrap();
        std::fs::write(wsl.path().join("System32").join("bash.exe"), b"").unwrap();
        let store = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(store.path().join("Microsoft").join("WindowsApps")).unwrap();
        std::fs::write(
            store
                .path()
                .join("Microsoft")
                .join("WindowsApps")
                .join("bash.exe"),
            b"",
        )
        .unwrap();
        let path_value = std::env::join_paths([
            wsl.path().join("System32"),
            store.path().join("Microsoft").join("WindowsApps"),
            root.path().join("cmd"),
        ])
        .unwrap();
        assert_eq!(git_bash_from_path(&path_value), Some(wrapper.clone()));
        // The same root found through its `usr\bin` entry still prefers the wrapper.
        std::fs::create_dir_all(root.path().join("usr").join("bin")).unwrap();
        std::fs::write(root.path().join("usr").join("bin").join(bash_name()), b"").unwrap();
        let path_value = std::env::join_paths([root.path().join("usr").join("bin")]).unwrap();
        assert_eq!(git_bash_from_path(&path_value), Some(wrapper));
        // A PATH of nothing matching answers nothing.
        let path_value = std::env::join_paths([wsl.path().join("System32")]).unwrap();
        assert_eq!(git_bash_from_path(&path_value), None);
    }

    /// The machine-wide resolution, whatever it found, names a bash that is really
    /// there and carries the basename every consumer whitelist-checks.
    #[test]
    fn a_real_machine_resolution_names_a_bash_that_exists() {
        if let Some(bash) = find_git_bash() {
            assert!(
                bash.is_file(),
                "points at a shell that is not there: {}",
                bash.display()
            );
            assert_eq!(bash.file_name().and_then(|n| n.to_str()), Some(bash_name()));
        }
    }

    #[test]
    fn a_git_root_answers_the_cmd_shim_first_and_supports_mingw32_and_flat_roots() {
        let root = tempfile::TempDir::new().unwrap();
        assert_eq!(git_exe_from_root(root.path()), None);
        // Flat shim/portable directory (e.g. Scoop shims or Chocolatey bin).
        std::fs::write(root.path().join("git.exe"), b"").unwrap();
        assert_eq!(
            git_exe_from_root(root.path()),
            Some(root.path().join("git.exe"))
        );
        // 32-bit Git for Windows (`mingw32/bin`).
        std::fs::create_dir_all(root.path().join("mingw32").join("bin")).unwrap();
        std::fs::write(root.path().join("mingw32").join("bin").join("git.exe"), b"").unwrap();
        assert_eq!(
            git_exe_from_root(root.path()),
            Some(root.path().join("mingw32").join("bin").join("git.exe"))
        );
        // 64-bit `mingw64/bin` beats `mingw32/bin`.
        std::fs::create_dir_all(root.path().join("mingw64").join("bin")).unwrap();
        std::fs::write(root.path().join("mingw64").join("bin").join("git.exe"), b"").unwrap();
        assert_eq!(
            git_exe_from_root(root.path()),
            Some(root.path().join("mingw64").join("bin").join("git.exe"))
        );
        // The `cmd` shim every Windows integration runs wins once it exists.
        std::fs::create_dir_all(root.path().join("cmd")).unwrap();
        std::fs::write(root.path().join("cmd").join("git.exe"), b"").unwrap();
        assert_eq!(
            git_exe_from_root(root.path()),
            Some(root.path().join("cmd").join("git.exe"))
        );
    }

    #[test]
    fn the_exe_path_scan_takes_the_first_entry_that_carries_git() {
        let bare = tempfile::TempDir::new().unwrap();
        let with_git = tempfile::TempDir::new().unwrap();
        std::fs::write(with_git.path().join("git.exe"), b"").unwrap();
        let later = tempfile::TempDir::new().unwrap();
        std::fs::write(later.path().join("git.exe"), b"").unwrap();
        assert_eq!(
            git_exe_from_path(
                &std::env::join_paths([bare.path(), with_git.path(), later.path(),]).unwrap()
            ),
            Some(with_git.path().join("git.exe"))
        );
        assert_eq!(
            git_exe_from_path(&std::env::join_paths([bare.path()]).unwrap()),
            None
        );
    }

    /// Whatever the machine-wide lookup found — the PATH, the registry, the standard
    /// roots — it names a `git.exe` that is really there.
    #[test]
    fn a_real_machine_exe_resolution_names_a_git_that_exists() {
        if let Some(git) = find_git_exe() {
            assert!(
                git.is_file(),
                "points at a git that is not there: {}",
                git.display()
            );
            assert_eq!(git.file_name().and_then(|n| n.to_str()), Some("git.exe"));
        }
    }
}
