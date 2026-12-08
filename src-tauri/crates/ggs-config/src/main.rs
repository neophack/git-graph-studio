//! `ggs-config` (module 19): the one-command Remote Access setup — the SSH-and-then-a-
//! single-word flow the owner asked for (2026-10-13): install the tray daemon, set the
//! access password, optionally connect a relay, print the links. No window ever opens.
//!
//! The classic single-binary trick: it answers under whichever name a symlink or copy
//! points at. Before configuring, it runs the app's own headless bundled-extension
//! install (2026-10-24, the owner's direction: run remote right after install, no UI
//! launch needed) — `ggs --install-bundled` beside this executable — so the bundled
//! packages reach the store on a fresh machine and `find_daemon` finds the installed
//! extension's own binary, recording its directory (the daemon retires only if the
//! extension is truly gone). Best-effort: no app binary beside this one, or a failed
//! install, configures as before, off the extract-from-VSIX path. (2026-12-08, the
//! owner's direction: the `ggs config` subcommand spelling retired — the bare word read
//! as the folder a plain `ggs <path>` launch opens.)

/// The app binary beside this one, when it exists: `ggs` (the installed layout's
/// `mainBinaryName`) or `git-graph-studio` (the dev tree's cargo name), `.exe`
/// suffixed on Windows.
fn sibling_app() -> Option<std::path::PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let names: &[&str] = if cfg!(windows) {
        &["ggs.exe", "git-graph-studio.exe"]
    } else {
        &["ggs", "git-graph-studio"]
    };
    names
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The store install first. The child's stdio is inherited, so the install's own
    // lines print ahead of the configurator's, as the app-side branch always printed
    // them; its failures never block the configuration.
    if let Some(app) = sibling_app() {
        let _ = std::process::Command::new(app)
            .arg("--install-bundled")
            .status();
    }
    std::process::exit(ggs_config::run(&args));
}
