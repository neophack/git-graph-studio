//! GGS Bash — the bundled bash-like shell (`ggs-bash`, module 18) and Git Graph
//! Studio's default terminal shell. Pure Rust, zero dependencies: the lexer, parser and
//! interpreter in this module, the POSIX line tools as built-in applets (an `awk`
//! interpreter included), a small BRE/ERE engine for `grep`/`sed`, and Git Bash's path
//! dialect (`msys.rs`): `/c/...` drive paths, `/dev/null`, `/tmp`, a colon-separated
//! `PATH`, `~/.bashrc` at startup, the colored `user@host ~/path` prompt. A
//! clean Windows machine has no bash — this one ships with the app: the integrated
//! terminal runs it (the Terminal Shell setting, GGS Bash by default) and the bridged
//! claude-code backend is pointed at it through `CLAUDE_CODE_GIT_BASH_PATH` with
//! `MSYSTEM=MINGW64` — at a `bash`-named copy under `~/.ggs/shell/`, because Claude
//! Code whitelist-checks the basename and rejects the sidecar's own name — with its
//! PowerShell tool off (`CLAUDE_CODE_USE_POWERSHELL_TOOL=0`), so shell commands are
//! written exactly as on Git Bash.
//!
//! The language: quotes and all the `$` forms, pipes, redirections (heredocs,
//! here-strings), process substitution `<(cmd)`/`>(cmd)` (temp-file backed),
//! `&&`/`||`, `if`/`for`/`while`/`until`/`case`, functions, subshells,
//! `set -e`/`-x`, aliases, indexed and associative arrays, brace expansion,
//! traps, `break N`/`continue N` levels and job control; not implemented:
//! `select`, `getopts`, nested associative values. An unsupported construct
//! fails with a clear syntax error instead of misbehaving.

pub mod applets;
pub mod archive;
pub mod arith;
pub mod ast;
pub mod awk;
pub mod builtins;
pub mod exec;
pub mod expand;
pub mod glob;
pub mod history;
pub mod lex;
pub mod lineedit;
pub mod localtime;
pub mod msys;
pub mod parse;
pub mod regexlite;
pub mod sysinfo;

use exec::{ExecError, Io, Shell};

/// Run one command line (or a whole script) against a fresh shell — the seam every test
/// drives. Returns the last command's exit status; stderr goes to the process's own.
pub fn run_string(line: &str, io: &Io) -> i32 {
    run_with(Shell::new("ggs-bash"), line, io)
}

/// [`run_string`] over a given shell (tests pin the cwd and variables).
pub fn run_with(mut shell: Shell, line: &str, io: &Io) -> i32 {
    match parse::parse_script(line) {
        Ok(script) => match shell.exec_script(&script, io) {
            Ok(status) => status,
            Err(error) => {
                report(&error, io);
                match error {
                    ExecError::Exit(code) => code,
                    _ => 1,
                }
            }
        },
        Err(error) => {
            io.err_str(&format!("ggs-bash: syntax: {error:?}\n"));
            2
        }
    }
}

fn report(error: &ExecError, io: &Io) {
    if let Some(message) = error.message() {
        io.err_str(&format!("ggs-bash: {message}\n"));
    }
}

/* ---------- The binary's entry ---------- */

/// `ggs-bash`'s main: `-c 'cmd'`, a script file, or the interactive REPL reading stdin.
pub fn run_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_main_args(&args) {
        MainRequest::Version => {
            println!("ggs-bash (Git Graph Studio) 1.0");
            0
        }
        MainRequest::Help => {
            print_help();
            0
        }
        MainRequest::Error(message) => {
            eprintln!("ggs-bash: {message}");
            2
        }
        MainRequest::Command {
            string,
            arg0,
            args,
            opts,
        } => {
            let mut shell = Shell::new(arg0.as_deref().unwrap_or("ggs-bash"));
            shell.args = args;
            opts.apply(&mut shell);
            run_string_owning(shell, &string, &Io::default())
        }
        MainRequest::Script {
            path,
            args,
            opts,
        } => {
            let mut shell = Shell::new(&path);
            shell.args = args;
            opts.apply(&mut shell);
            let io = Io::default();
            match std::fs::read_to_string(&path) {
                Ok(text) => run_string_owning(shell, &text, &io),
                Err(error) => {
                    eprintln!("ggs-bash: {path}: {error}");
                    127
                }
            }
        }
        MainRequest::Stdin { opts } => {
            let mut shell = Shell::new("ggs-bash");
            opts.apply(&mut shell);
            shell.interactive = opts.interactive || is_stdin_tty();
            let io = Io::default();
            if shell.interactive {
                repl(shell, &io, &opts)
            } else {
                // A script on stdin (the `curl … | bash` shape and the harness pipe).
                let mut text = String::new();
                use std::io::Read;
                let _ = std::io::stdin().read_to_string(&mut text);
                run_string_owning(shell, &text, &io)
            }
        }
    }
}

#[derive(Default, Clone)]
struct LaunchOpts {
    interactive: bool,
    login: bool,
    norc: bool,
    noprofile: bool,
    rcfile: Option<String>,
    errexit: bool,
    nounset: bool,
    xtrace: bool,
    noglob: bool,
    noexec: bool,
    pipefail: bool,
    noclobber: bool,
}

impl LaunchOpts {
    fn apply(&self, shell: &mut Shell) {
        shell.interactive = self.interactive;
        if self.errexit {
            shell.errexit = true;
        }
        if self.nounset {
            shell.nounset = true;
        }
        if self.xtrace {
            shell.xtrace = true;
        }
        if self.noglob {
            shell.noglob = true;
        }
        if self.noexec {
            shell.noexec = true;
        }
        if self.pipefail {
            shell.pipefail = true;
        }
        if self.noclobber {
            shell.noclobber = true;
        }
    }
}

/// The parsed command line. Git Bash's invocation dialect holds: the login/interactive
/// flags ride around `-c` in any order (`-c -l cmd`, `-lc cmd`, `--login -c cmd` are the
/// same run — a harness's `bash -c -l pwd` must not try to execute `-l`), and the words
/// after a `-c` string are positional parameters, the first of them `$0`. Split out of
/// [`run_main`] so the dialect is unit-testable without spawning a process.
enum MainRequest {
    Command {
        string: String,
        arg0: Option<String>,
        args: Vec<String>,
        opts: LaunchOpts,
    },
    Script {
        path: String,
        args: Vec<String>,
        opts: LaunchOpts,
    },
    /// No command and no script: the REPL on a terminal, a piped script otherwise.
    Stdin {
        opts: LaunchOpts,
    },
    Version,
    Help,
    Error(String),
}

fn parse_main_args(args: &[String]) -> MainRequest {
    let mut opts = LaunchOpts::default();
    let mut want_command = false;
    let mut command: Option<String> = None;
    let mut trailing: Vec<String> = Vec::new();
    let mut options_open = true;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if command.is_some() {
            // After the -c string everything is positional, option-shaped or not.
            trailing.push(arg.clone());
        } else if options_open && arg == "--" {
            options_open = false;
        } else if options_open && arg.len() > 1 && arg.starts_with('-') {
            if let Some(long) = arg.strip_prefix("--") {
                match long {
                    "login" => opts.login = true,
                    "norc" => opts.norc = true,
                    "noprofile" => opts.noprofile = true,
                    "posix" => {}
                    "rcfile" | "init-file" => {
                        index += 1;
                        opts.rcfile = args.get(index).cloned();
                    }
                    "help" => return MainRequest::Help,
                    "version" => return MainRequest::Version,
                    other => return MainRequest::Error(format!("--{other}: unsupported option")),
                }
            } else {
                let chars: Vec<char> = arg[1..].chars().collect();
                let mut ci = 0;
                while ci < chars.len() {
                    match chars[ci] {
                        'c' => want_command = true,
                        'i' => opts.interactive = true,
                        'l' => opts.login = true,
                        's' => {} // stdin flag: accepted
                        'e' => opts.errexit = true,
                        'u' => opts.nounset = true,
                        'x' => opts.xtrace = true,
                        'f' => opts.noglob = true,
                        'n' => opts.noexec = true,
                        'C' => opts.noclobber = true,
                        'o' => {
                            let opt_name = if ci + 1 < chars.len() {
                                chars[ci + 1..].iter().collect()
                            } else {
                                index += 1;
                                args.get(index).cloned().unwrap_or_default()
                            };
                            match opt_name.as_str() {
                                "errexit" => opts.errexit = true,
                                "nounset" => opts.nounset = true,
                                "xtrace" => opts.xtrace = true,
                                "noglob" => opts.noglob = true,
                                "noexec" => opts.noexec = true,
                                "pipefail" => opts.pipefail = true,
                                "noclobber" => opts.noclobber = true,
                                _ => {}
                            }
                            break;
                        }
                        'E' | 'm' | 'b' => {}
                        'v' => return MainRequest::Version,
                        'h' => return MainRequest::Help,
                        other => {
                            return MainRequest::Error(format!("-{other}: unsupported option"))
                        }
                    }
                    ci += 1;
                }
            }
        } else if want_command {
            command = Some(arg.clone());
        } else {
            // The script file closes the line: its arguments follow, dashes included.
            return MainRequest::Script {
                path: arg.clone(),
                args: args[index + 1..].to_vec(),
                opts,
            };
        }
        index += 1;
    }
    if let Some(string) = command {
        let (arg0, args) = match trailing.split_first() {
            Some((zero, rest)) => (Some(zero.clone()), rest.to_vec()),
            None => (None, Vec::new()),
        };
        return MainRequest::Command {
            string,
            arg0,
            args,
            opts,
        };
    }
    if want_command {
        return MainRequest::Error("-c: a command string is required".to_owned());
    }
    MainRequest::Stdin { opts }
}

fn run_string_owning(mut shell: Shell, text: &str, io: &Io) -> i32 {
    let code = match parse::parse_script(text) {
        Ok(script) => match shell.exec_script(&script, io) {
            Ok(status) => status,
            Err(ExecError::Exit(code)) => code,
            Err(error) => {
                report(&error, io);
                1
            }
        },
        Err(error) => {
            io.err_str(&format!(
                "ggs-bash: syntax: {error:?}
"
            ));
            2
        }
    };
    shell.run_exit_trap(io);
    code
}

/// `bash` / `sh` typed inside the shell (a builtin: a clean Windows machine has neither
/// binary, and `bash script.sh`, `bash -c '…'`, `sh -c '…'` are what scripts and AI
/// shell tools reach for). The child is a fresh shell over the parent's exported
/// environment and cwd — functions, aliases and plain variables do not cross, exactly as
/// with a real child process.
pub(crate) fn run_nested(parent: &Shell, io: &Io, name: &str, args: &[String]) -> i32 {
    let mut child = parent.clone();
    child.funcs.clear();
    child.aliases.clear();
    child.locals.clear();
    child.traps.clear();
    child.arrays.clear();
    child.assoc.clear();
    child.jobs = Default::default();
    child.vars.retain(|_, var| var.exported);
    child.args = Vec::new();
    child.arg0 = name.to_owned();
    child.status = 0;
    child.errexit = false;
    child.xtrace = false;
    child.interactive = false;
    match parse_main_args(args) {
        MainRequest::Version => {
            io.out_str(
                "ggs-bash (Git Graph Studio) 1.0
",
            );
            0
        }
        MainRequest::Help => {
            io.out_str(
                "usage: bash [-l] [-c command | script.sh [args...]]
",
            );
            0
        }
        MainRequest::Error(message) => {
            io.err_str(&format!(
                "{name}: {message}
"
            ));
            2
        }
        MainRequest::Command {
            string, arg0, args, opts
        } => {
            if let Some(zero) = arg0 {
                child.arg0 = zero;
            }
            child.args = args;
            opts.apply(&mut child);
            run_string_owning(child, &string, io)
        }
        MainRequest::Script { path, args, opts } => {
            child.arg0 = path.clone();
            child.args = args;
            opts.apply(&mut child);
            match std::fs::read_to_string(child.resolve_working_path(&path)) {
                Ok(text) => run_string_owning(child, &text, io),
                Err(error) => {
                    io.err_str(&format!(
                        "{name}: {path}: {error}
"
                    ));
                    127
                }
            }
        }
        MainRequest::Stdin { opts } => {
            opts.apply(&mut child);
            if opts.interactive && matches!(io.stdin, exec::Source::Inherit) && is_stdin_tty() {
                child.interactive = true;
                return repl(child, io, &opts);
            }
            let text = io.clone().read_all_stdin();
            run_string_owning(child, &text, io)
        }
    }
}

fn source_if_exists(shell: &mut Shell, path: &std::path::Path, io: &Io) {
    if path.is_file() {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(script) = parse::parse_script(&text) {
                let _ = shell.exec_script(&script, io);
            }
        }
    }
}

/// The interactive loop: a prompt per logical line, continuation while the input is
/// syntactically incomplete (an open quote, `if` without `fi`, a pending heredoc).
/// ConPTY provides the line discipline and the echo; the shell reads whole lines.
/// Git Bash's startup contract holds: `~/.bash_profile` / `~/.bashrc` run first, and
/// the default prompt is Git Bash's shape — green `user@host`, yellow `~`-shortened
/// path — without the `MINGW64` segment.
fn repl(mut shell: Shell, io: &Io, opts: &LaunchOpts) -> i32 {
    if let Some(home) = shell.get_var("HOME") {
        if opts.login && !opts.noprofile {
            let profile = ["/.bash_profile", "/.bash_login", "/.profile"]
                .iter()
                .map(|rel| shell.resolve_working_path(&format!("{home}{rel}")))
                .find(|p| p.is_file());
            if let Some(profile) = profile {
                source_if_exists(&mut shell, &profile, io);
            }
        }
        if !opts.norc {
            let rc = match &opts.rcfile {
                Some(custom) => shell.resolve_working_path(custom),
                None => shell.resolve_working_path(&format!("{home}/.bashrc")),
            };
            source_if_exists(&mut shell, &rc, io);
        }
    }
    // The session's history starts where the last session's file left off (module
    // history): Up-arrow recalls across terminals, the way a standalone Git Bash
    // behaves. The save rides every exit of the loop — `exit`, EOF, a failure — so
    // the next terminal inherits this one's lines.
    let loaded = history::load(&mut shell);
    let status = repl_loop(&mut shell, io);
    history::save(&shell, loaded);
    status
}

fn repl_loop(shell: &mut Shell, io: &Io) -> i32 {
    let mut pending = String::new();
    loop {
        shell.report_finished_jobs(io);
        if pending.is_empty() {
            if let Some(prompt_cmd) = shell.get_var("PROMPT_COMMAND") {
                if !prompt_cmd.trim().is_empty() {
                    let saved = shell.status;
                    let _ = run_with_status(shell, &prompt_cmd, io);
                    shell.status = saved;
                }
            }
        }
        let prompt = if pending.is_empty() {
            prompt(shell)
        } else {
            shell.get_var("PS2").unwrap_or_else(|| "> ".to_owned())
        };
        // The line editor (history, kill keys, Tab completion) on a raw-capable
        // terminal, plain buffered reads otherwise.
        let line = match lineedit::read_line(shell, &prompt, io) {
            lineedit::ReadLine::Line(line) => line,
            lineedit::ReadLine::Eof => {
                io.out_str(
                    "
",
                );
                return shell.status;
            }
            lineedit::ReadLine::Interrupted => {
                pending.clear();
                continue;
            }
            lineedit::ReadLine::Failed => return 1,
        };
        if line.trim() == "exit" || line.trim().starts_with("exit ") {
            let code = line
                .split_whitespace()
                .nth(1)
                .and_then(|n| n.parse().ok())
                .unwrap_or(shell.status);
            shell.run_exit_trap(io);
            return code;
        }
        let line = match lineedit::expand_history(&line, &shell.history) {
            Ok(Some(expanded)) => {
                io.out_str(&expanded);
                expanded
            }
            Ok(None) => line,
            Err(message) => {
                io.err_str(&format!("ggs-bash: {message}\n"));
                continue;
            }
        };
        pending.push_str(&line);
        if !parse::is_complete(&pending) {
            continue;
        }
        let source = std::mem::take(&mut pending);
        let trimmed = source.trim();
        if !trimmed.is_empty()
            && shell
                .history
                .last()
                .map(|last| last != trimmed)
                .unwrap_or(true)
        {
            shell.history.push(trimmed.to_owned());
        }
        let _ = run_with_status(shell, &source, io);
    }
}

/// The default prompt: Git Bash's shape without its `MINGW64` segment (the owner's
/// direction, 2026-10-10 — the shell is GGS Bash, not an MSYS2 environment; `uname` and
/// `MSYSTEM` still answer MINGW64 for scripts that probe the dialect): `user@host
/// ~/path`, then `$ ` on the next line. A hand-set `PS1` wins, with the standard Bash
/// prompt escapes (`\u \h \H \w \W \$ \n \r \t \T \@ \A \s \v \V \e \033 \[ \] \\`).
fn prompt(shell: &Shell) -> String {
    if let Some(custom) = shell.get_var("PS1") {
        return expand_ps1(shell, &custom);
    }
    let user = shell
        .get_var("USERNAME")
        .or_else(|| shell.get_var("USER"))
        .unwrap_or_else(|| "user".to_owned())
        .to_lowercase();
    let host = shell
        .get_var("COMPUTERNAME")
        .or_else(|| shell.get_var("HOSTNAME"))
        .unwrap_or_else(|| "localhost".to_owned())
        .to_lowercase();
    let path = msys::display_cwd(&shell.cwd, shell.get_var("HOME").as_deref());
    format!("\x1b[32m{user}@{host}\x1b[0m \x1b[33m{path}\x1b[0m\n$ ")
}

fn expand_ps1(shell: &Shell, spec: &str) -> String {
    let user = shell
        .get_var("USERNAME")
        .or_else(|| shell.get_var("USER"))
        .unwrap_or_default();
    let full_host = shell
        .get_var("COMPUTERNAME")
        .or_else(|| shell.get_var("HOSTNAME"))
        .unwrap_or_default();
    let short_host = full_host.split('.').next().unwrap_or(&full_host);
    let cwd_display = msys::display_cwd(&shell.cwd, shell.get_var("HOME").as_deref());
    let cwd_base = if cwd_display == "~" || cwd_display == "/" {
        cwd_display.clone()
    } else {
        cwd_display
            .rsplit('/')
            .next()
            .unwrap_or(&cwd_display)
            .to_owned()
    };
    let now = localtime::local_now();
    let mut out = String::with_capacity(spec.len());
    let mut chars = spec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('u') => out.push_str(&user),
            Some('h') => out.push_str(short_host),
            Some('H') => out.push_str(&full_host),
            Some('w') => out.push_str(&cwd_display),
            Some('W') => out.push_str(&cwd_base),
            Some('$') => out.push('$'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('e') => out.push('\x1b'),
            Some('[') | Some(']') => {} // non-printing delimiters
            Some('\\') => out.push('\\'),
            Some('s') => out.push_str("ggs-bash"),
            Some('v') => out.push_str("5.2"),
            Some('V') => out.push_str("5.2.26"),
            Some('t') => out.push_str(&format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second)),
            Some('T') => {
                let h = if now.hour.is_multiple_of(12) { 12 } else { now.hour % 12 };
                out.push_str(&format!("{h:02}:{:02}:{:02}", now.minute, now.second));
            }
            Some('A') => out.push_str(&format!("{:02}:{:02}", now.hour, now.minute)),
            Some('@') => {
                let h = if now.hour.is_multiple_of(12) { 12 } else { now.hour % 12 };
                let ampm = if now.hour < 12 { "AM" } else { "PM" };
                out.push_str(&format!("{h:02}:{:02} {ampm}", now.minute));
            }
            Some('0') => {
                let mut oct = String::from("0");
                for _ in 0..2 {
                    if let Some(d) = chars.peek().copied().filter(|d| ('0'..='7').contains(d)) {
                        oct.push(d);
                        chars.next();
                    }
                }
                if let Ok(byte) = u8::from_str_radix(&oct, 8) {
                    out.push(byte as char);
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn run_with_status(shell: &mut Shell, line: &str, io: &Io) -> i32 {
    match parse::parse_script(line) {
        Ok(script) => match shell.exec_script(&script, io) {
            Ok(status) => status,
            Err(ExecError::Exit(code)) => std::process::exit(code),
            Err(error) => {
                report(&error, io);
                1
            }
        },
        Err(error) => {
            io.err_str(&format!("ggs-bash: {error:?}\n"));
            2
        }
    }
}

fn print_help() {
    println!("ggs-bash — Git Graph Studio's bundled bash-like shell");
    println!();
    println!("usage: ggs-bash [-i] [-l] [-c command | script.sh [args...]]");
    println!();
    println!("POSIX-shaped command language: pipes, redirections, heredocs, && || ;,");
    println!("if / for / while / until / case, functions, command substitution, the");
    println!("common builtins and the built-in line tools (grep, sed, find, ls, ...).");
}

#[cfg(unix)]
fn is_stdin_tty() -> bool {
    // The REPL only engages for a real terminal; piped stdin is a script.
    unsafe { libc_isatty(0) == 1 }
}

#[cfg(unix)]
extern "C" {
    // The same signature applets.rs declares — `clashing_extern_declarations`
    // (a -D warnings error on Linux) fires the moment the two disagree.
    #[link_name = "isatty"]
    fn libc_isatty(fd: i32) -> i32;
}

#[cfg(windows)]
fn is_stdin_tty() -> bool {
    // On Windows, a piped stdin is the harness case; ConPTY stdin is a console.
    // GetConsoleMode succeeding means a console is attached.
    #[repr(C)]
    struct ConsoleMode {
        mode: u32,
    }
    extern "system" {
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn GetStdHandle(which: i32) -> *mut core::ffi::c_void;
    }
    unsafe {
        let handle = GetStdHandle(-10); // STD_INPUT_HANDLE
        let mut mode = ConsoleMode { mode: 0 };
        GetConsoleMode(handle, &mut mode.mode) == 1
    }
}

/* ---------- The test harness ---------- */

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A shell run with stdout captured — every behaviour test's frame.
    pub struct Captured {
        pub stdout: Arc<Mutex<Vec<u8>>>,
        pub stderr: Arc<Mutex<Vec<u8>>>,
        pub io: Io,
    }

    pub fn capture_io() -> Captured {
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let io = Io {
            stdin: exec::Source::Null,
            stdout: exec::Sink::Capture(stdout.clone()),
            stderr: exec::Sink::Capture(stderr.clone()),
        };
        Captured { stdout, stderr, io }
    }

    pub fn out_text(captured: &Captured) -> String {
        String::from_utf8_lossy(&captured.stdout.lock().unwrap()).into_owned()
    }

    pub fn err_text(captured: &Captured) -> String {
        String::from_utf8_lossy(&captured.stderr.lock().unwrap()).into_owned()
    }

    pub fn shell_in(dir: &std::path::Path) -> Shell {
        let mut shell = Shell::new("ggs-bash");
        shell.cwd = dir.to_path_buf();
        shell
    }

    pub fn run_in(dir: &std::path::Path, line: &str) -> (String, String, i32) {
        let captured = capture_io();
        let mut shell = shell_in(dir);
        let status = match parse::parse_script(line) {
            Ok(script) => shell.exec_script(&script, &captured.io).unwrap_or(1),
            Err(error) => {
                captured.io.err_str(&format!("{error:?}"));
                2
            }
        };
        (out_text(&captured), err_text(&captured), status)
    }

    #[test]
    fn pipelines_redirects_and_substitutions_behave() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(dir.path(), "echo hello | tr a-z A-Z; echo $((2+3))");
        assert_eq!(status, 0);
        assert_eq!(out, "HELLO\n5\n");
        let (out, _, _) = run_in(dir.path(), "x=world; echo \"hi $x\" $(echo there)");
        assert_eq!(out, "hi world there\n");
        let (_, _, status) = run_in(dir.path(), "false && echo no; true || echo no");
        assert_eq!(status, 0);
    }

    #[test]
    fn redirections_write_files_and_read_them_back() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, _, status) = run_in(
            dir.path(),
            "echo one > f.txt && echo two >> f.txt && cat f.txt",
        );
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "one\ntwo\n"
        );
        let (out, _, _) = run_in(dir.path(), "cat < f.txt | wc -l");
        assert_eq!(out.trim(), "2");
    }

    #[test]
    fn heredocs_feed_commands() {
        let dir = tempfile::TempDir::new().unwrap();
        let name = dir.path().join("h.txt");
        // A quoted delimiter leaves $name alone; an unquoted one expands it.
        let (out, _, _) = run_in(dir.path(), "name=you; cat <<EOF\nhi $name\nEOF");
        assert_eq!(out, "hi you\n");
        let _ = name;
        let (_, _, status) = run_in(dir.path(), "cat <<'EOF' > quoted.txt\n$literal\nEOF");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("quoted.txt")).unwrap(),
            "$literal\n"
        );
    }

    #[test]
    fn control_flow_and_functions_run() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(
            dir.path(),
            "for i in 1 2 3; do echo n$i; done; if true; then echo yes; else echo no; fi",
        );
        assert_eq!(status, 0);
        assert_eq!(out, "n1\nn2\nn3\nyes\n");
        let (out, _, _) = run_in(dir.path(), "greet() { echo \"hi $1\"; }; greet bob");
        assert_eq!(out, "hi bob\n");
        let (out, _, _) = run_in(
            dir.path(),
            "case abc in a*) echo star ;; *) echo other ;; esac",
        );
        assert_eq!(out, "star\n");
        let (out, _, _) = run_in(
            dir.path(),
            "i=0; while [ $i -lt 3 ]; do i=$((i+1)); done; echo $i",
        );
        assert_eq!(out, "3\n");
    }

    #[test]
    fn set_e_stops_a_failing_script() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(dir.path(), "set -e; echo one; false; echo two");
        assert_eq!(status, 1);
        assert_eq!(out, "one\n");
        // A condition context never trips it.
        let (_, _, status) = run_in(dir.path(), "set -e; if false; then :; fi; true");
        assert_eq!(status, 0);
    }

    #[test]
    fn conditions_evaluate_posix_style() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, _, status) = run_in(dir.path(), "[ 1 -lt 2 ] && [ -d . ]");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "[[ hello == hel* ]] && [[ ! -z hello ]]");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "[[ 3 -gt 4 ]] || false");
        assert_eq!(status, 1);
    }

    #[test]
    fn applets_cover_the_posix_line_tools() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "beta\nalpha\nalpha\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "cat a.txt | sort | uniq -c");
        assert_eq!(out, "      2 alpha\n      1 beta\n");
        let (out, _, _) = run_in(dir.path(), "grep -c alpha a.txt");
        assert_eq!(out.trim(), "2");
        let (out, _, _) = run_in(
            dir.path(),
            "sed s/alpha/first/ a.txt | head -n 2 | tail -n 1",
        );
        assert_eq!(out, "first\n");
    }

    #[test]
    fn external_programs_spawn_through_the_pipe() {
        // `git` is a prerequisite of the app itself, so it is the one external every
        // environment running these tests can rely on.
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(dir.path(), "git --version | cut -d' ' -f1");
        assert_eq!(status, 0, "git --version must run");
        assert_eq!(out.trim(), "git");
    }

    #[test]
    fn subshells_isolate_and_backgrounding_returns() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "x=1; (x=2; echo inner $x); echo outer $x");
        assert_eq!(out, "inner 2\nouter 1\n");
        let (_, _, status) = run_in(dir.path(), "sleep 0 &");
        assert_eq!(status, 0);
    }

    #[test]
    fn git_bash_path_dialect_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        // `pwd` answers in the MSYS form and `cd` accepts it back.
        let (out, _, status) = run_in(dir.path(), "pwd");
        assert_eq!(status, 0);
        let msys_cwd = out.trim_end_matches('\n').to_owned();
        assert!(msys_cwd.starts_with('/'), "{msys_cwd}");
        let (out, _, _) = run_in(dir.path(), &format!("cd {msys_cwd} && pwd"));
        assert_eq!(out.trim_end_matches('\n'), msys_cwd);
        // /dev/null swallows.
        let (_, err, status) = run_in(dir.path(), "echo hi 2>/dev/null");
        assert_eq!((status, err.is_empty()), (0, true));
        // $PATH presents colon-joined and round-trips through assignment.
        let (out, _, _) = run_in(dir.path(), r#"echo "$PATH" | grep -c :"#);
        assert_eq!(out.trim(), "1");
        let (_, _, status) = run_in(dir.path(), r#"PATH="$PATH:/nowhere" git --version"#);
        assert_eq!(status, 0, "a rewritten PATH must still find git");
    }

    #[test]
    fn git_bash_tool_parity_batch() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("one.txt"), "a\nb\n").unwrap();
        std::fs::write(dir.path().join("two.txt"), "a\nc\n").unwrap();
        // diff spots the changed line.
        let (out, _, status) = run_in(dir.path(), "diff one.txt two.txt");
        assert_eq!(status, 1);
        assert!(out.contains("< b") && out.contains("> c"), "{out}");
        let (_, _, status) = run_in(dir.path(), "diff one.txt one.txt");
        assert_eq!(status, 0);
        // tee taps the pipe.
        let (out, _, _) = run_in(dir.path(), "printf x | tee tapped.txt | wc -c");
        assert_eq!(out.trim(), "1");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tapped.txt")).unwrap(),
            "x"
        );
        // xargs runs the lines as arguments.
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\n' | xargs echo got:");
        assert_eq!(out, "got: a b\n");
        // checksums verify.
        let _ = run_in(dir.path(), "sha256sum one.txt > sums.txt");
        let (out, _, status) = run_in(dir.path(), "sha256sum -c sums.txt");
        assert_eq!(status, 0, "{out}");
        assert!(out.contains("one.txt: OK"));
        // uname answers the MINGW64 shape on Windows.
        if cfg!(windows) {
            let (out, _, _) = run_in(dir.path(), "uname -s");
            assert!(out.starts_with("MINGW64_NT-"), "{out}");
        }
    }

    #[test]
    fn find_runs_exec_and_delete() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("keep.rs"), "").unwrap();
        std::fs::write(dir.path().join("drop.tmp"), "").unwrap();
        let (out, _, _) = run_in(dir.path(), "find . -name '*.rs' -exec basename {} ;");
        assert_eq!(out.trim(), "keep.rs");
        let (_, _, status) = run_in(dir.path(), "find . -name '*.tmp' -delete");
        assert_eq!(status, 0);
        assert!(!dir.path().join("drop.tmp").exists());
        assert!(dir.path().join("keep.rs").exists());
    }

    #[test]
    fn sed_edits_files_in_place() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("f.txt"), "alpha\nbeta\n").unwrap();
        let (_, _, status) = run_in(dir.path(), "sed -i s/alpha/first/ f.txt");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "first\nbeta\n"
        );
    }

    #[test]
    fn awk_counts_through_the_pipeline() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            r#"printf 'a x\nb y\na z\n' | awk '{ c[$1]++ } END { print c["a"], c["b"] }'"#,
        );
        assert_eq!(out.trim(), "2 1");
    }

    #[test]
    fn process_substitution_feeds_comparisons() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        // `diff file <(cmd)`: the substituted file carries the command's output.
        let (out, _, status) = run_in(dir.path(), r#"diff a.txt <(printf 'one\ntwo\n')"#);
        assert_eq!(status, 0, "{out}");
        let (out, _, status) = run_in(dir.path(), r#"diff a.txt <(printf 'one\nTWO\n')"#);
        assert_eq!(status, 1);
        assert!(out.contains("< two") && out.contains("> TWO"), "{out}");
        // grep over one: `grep x <(echo yx)` must see the content.
        let (out, _, _) = run_in(dir.path(), r#"grep y <(echo xy)"#);
        assert_eq!(out, "xy\n");
    }

    #[test]
    fn scripts_execute_by_shebang() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("build.sh"),
            "#!/usr/bin/env bash\necho \"args: $1 $2\"\nexit 7\n",
        )
        .unwrap();
        let (out, _, status) = run_in(dir.path(), "./build.sh one two");
        assert_eq!(out, "args: one two\n");
        assert_eq!(status, 7);
    }

    #[test]
    #[cfg(windows)]
    fn batch_scripts_run_from_the_shell_cwd() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("x.bat"),
            "@echo off\r\necho bat-ran %1\r\nexit /b 7\r\n",
        )
        .unwrap();
        // `shell_in` moves only the shell's cwd — the process cwd stays behind in the
        // cargo harness dir, exactly the trap `anchor_program` closes: Windows resolves
        // a relative application path against the *process* cwd, so without anchoring
        // this would spawn `<harness dir>\x.bat` and cmd.exe would report it missing.
        let (out, err, status) = run_in(dir.path(), "./x.bat one");
        assert_eq!(status, 7, "{out}{err}");
        assert!(out.contains("bat-ran one"), "{out}{err}");
    }

    #[test]
    #[cfg(windows)]
    fn batch_scripts_resolve_after_cd() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join("sub").join("y.bat"),
            "@echo off\r\necho from-sub\r\n",
        )
        .unwrap();
        let (out, err, status) = run_in(dir.path(), "cd sub && ./y.bat");
        assert_eq!(status, 0, "{out}{err}");
        assert!(out.contains("from-sub"), "{out}{err}");
    }

    #[test]
    #[cfg(windows)]
    fn patext_completes_an_extensionless_name() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("z.bat"), "@echo off\r\necho completed\r\n").unwrap();
        let (out, err, status) = run_in(dir.path(), "./z");
        assert_eq!(status, 0, "{out}{err}");
        assert!(out.contains("completed"), "{out}{err}");
    }

    #[test]
    #[cfg(windows)]
    fn a_missing_batch_reports_not_found_not_cmd_noise() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, status) = run_in(dir.path(), "./nope.bat");
        assert_eq!(status, 127, "{out}{err}");
        assert!(err.contains("command not found"), "{out}{err}");
    }

    #[test]
    fn grep_prints_context_windows() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("log.txt"),
            "l1\nl2\nhit\nl4\nl5\nl6\nhit2\nl8\n",
        )
        .unwrap();
        let (out, _, _) = run_in(dir.path(), "grep -A 1 -B 1 hit log.txt");
        assert!(out.contains("l2\nhit\nl4"), "{out}");
        assert!(out.contains("--"), "{out}");
        assert!(out.contains("l6\nhit2\nl8"), "{out}");
    }

    #[test]
    fn sort_keys_and_base64_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("t.txt"), "b:2\na:9\nc:1\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "sort -t: -k2,2n t.txt");
        assert_eq!(out, "c:1\nb:2\na:9\n");
        let (out, _, _) = run_in(dir.path(), r#"printf 'hello' | base64"#);
        assert_eq!(out.trim(), "aGVsbG8=");
        let (out, _, _) = run_in(dir.path(), r#"printf 'aGVsbG8=' | base64 -d"#);
        assert_eq!(out, "hello");
    }

    #[test]
    fn archives_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("x.txt"), "content-here").unwrap();
        let (_, _, status) = run_in(dir.path(), "tar -czf pack.tgz x.txt");
        assert_eq!(status, 0);
        std::fs::remove_file(dir.path().join("x.txt")).unwrap();
        let (_, _, status) = run_in(dir.path(), "tar -xzf pack.tgz");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("x.txt")).unwrap(),
            "content-here"
        );
        let (out, _, _) = run_in(dir.path(), "tar -tzf pack.tgz");
        assert!(out.contains("x.txt"), "{out}");
        // gunzip path
        let (_, _, status) = run_in(dir.path(), "gzip x.txt");
        assert_eq!(status, 0);
        assert!(dir.path().join("x.txt.gz").exists());
        let (_, _, status) = run_in(dir.path(), "gunzip x.txt.gz");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("x.txt")).unwrap(),
            "content-here"
        );
    }

    #[test]
    fn the_invocation_dialect_parses_like_git_bash() {
        // The harness shapes: the login/interactive flags ride around -c in any order
        // (`bash -c -l pwd` runs pwd — a harness's Bash tool hit `-l: command not
        // found` when -c grabbed the flag as its string, 2026-10-11).
        let as_strings = |argv: &[&str]| argv.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for argv in [
            &["-l", "-c", "cmd"][..],
            &["-c", "-l", "cmd"][..],
            &["-lc", "cmd"][..],
            &["-ilc", "cmd"][..],
            &["-c", "-i", "-l", "cmd"][..],
            &["--login", "-c", "cmd"][..],
            &["-c", "--", "cmd"][..],
        ] {
            match parse_main_args(&as_strings(argv)) {
                MainRequest::Command { string, .. } => assert_eq!(string, "cmd"),
                _ => panic!("{argv:?}: the flags must parse, the word must be the command"),
            }
        }
        // Words after the -c string are positional ($0, $1…), option-shaped or not.
        match parse_main_args(&as_strings(&["-c", "cmd", "-i", "AA", "BB"])) {
            MainRequest::Command {
                string, arg0, args, ..
            } => {
                assert_eq!(string, "cmd");
                assert_eq!(arg0.as_deref(), Some("-i"));
                assert_eq!(args, vec!["AA".to_owned(), "BB".to_owned()]);
            }
            _ => panic!("the trailing words are positional"),
        }
        // A script file closes the line: its arguments follow, dashes included.
        match parse_main_args(&as_strings(&["build.sh", "-x"])) {
            MainRequest::Script { path, args, .. } => {
                assert_eq!(path, "build.sh");
                assert_eq!(args, vec!["-x".to_owned()]);
            }
            _ => panic!("the script file takes the rest as its arguments"),
        }
        // An unknown option is an error (bash's exit-2 shape), never a command name.
        assert!(matches!(
            parse_main_args(&as_strings(&["-Z"])),
            MainRequest::Error(_)
        ));
        assert!(matches!(
            parse_main_args(&as_strings(&["--bogus"])),
            MainRequest::Error(_)
        ));
        assert!(matches!(
            parse_main_args(&as_strings(&["-c"])),
            MainRequest::Error(_)
        ));
        // Bare invocation reads stdin; -i forces the interactive REPL.
        assert!(matches!(
            parse_main_args(&[]),
            MainRequest::Stdin {
                opts: LaunchOpts { interactive: false, .. }
            }
        ));
        assert!(matches!(
            parse_main_args(&as_strings(&["-i"])),
            MainRequest::Stdin {
                opts: LaunchOpts { interactive: true, .. }
            }
        ));
        assert!(matches!(
            parse_main_args(&as_strings(&["-v"])),
            MainRequest::Version
        ));
        assert!(matches!(
            parse_main_args(&as_strings(&["--help"])),
            MainRequest::Help
        ));
    }

    #[test]
    fn file_operations_create_copy_move_remove_and_link() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_, _, status) = run_in(
            dir.path(),
            "mkdir -p a/b && echo data > a/b/f.txt && touch top.txt",
        );
        assert_eq!(status, 0);
        assert!(dir.path().join("a/b").is_dir());
        assert!(dir.path().join("top.txt").is_file());
        // cp a file and, with -r, a tree; a directory without -r is refused.
        let (_, _, status) = run_in(dir.path(), "cp a/b/f.txt copy.txt && cp -r a tree");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("copy.txt")).unwrap(),
            "data\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tree/b/f.txt")).unwrap(),
            "data\n"
        );
        let (_, err, status) = run_in(dir.path(), "cp a plain");
        assert_eq!(status, 1);
        assert!(err.contains("directory"), "{err}");
        // cp/mv into a directory keep the name.
        let (_, _, status) = run_in(
            dir.path(),
            "cp copy.txt a/b && mv copy.txt moved.txt && mv moved.txt a/b",
        );
        assert_eq!(status, 0);
        assert!(dir.path().join("a/b/copy.txt").is_file());
        assert!(dir.path().join("a/b/moved.txt").is_file());
        // rm needs -r for a non-empty directory; rmdir takes an empty one.
        let (_, _, status) = run_in(
            dir.path(),
            "rm tree/b/f.txt && rmdir tree/b && rm -r tree && rm top.txt",
        );
        assert_eq!(status, 0);
        assert!(!dir.path().join("tree").exists());
        assert!(!dir.path().join("top.txt").exists());
        // rm -f forgives the missing; without -f the missing is a failure.
        let (_, _, status) = run_in(dir.path(), "rm -f gone.txt");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "rm gone.txt");
        assert_eq!(status, 1);
        // ln -s: a real symlink where the OS grants it, and Git Bash's own
        // default fallback — a COPY of the target — where it does not.
        let (_, _, status) = run_in(dir.path(), "ln -s a/b/f.txt link.txt");
        assert_eq!(status, 0);
        assert!(dir.path().join("link.txt").is_file());
        let content = std::fs::read_to_string(dir.path().join("link.txt")).unwrap();
        assert_eq!(content, "data\n", "{content}");
        // chmod MODE FILE: the mode word is never a file (chmod +x works), a missing
        // file fails.
        let (_, _, status) = run_in(dir.path(), "chmod +x a/b/f.txt && chmod 755 a/b/f.txt");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "chmod +x missing.bin");
        assert_eq!(status, 1);
    }

    #[test]
    fn ls_lists_hides_sorts_and_orders_by_time() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("b.txt"), "").unwrap();
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        std::fs::write(dir.path().join(".hidden"), "").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        // Plain: sorted case-insensitively, dotfiles hidden.
        let (out, _, status) = run_in(dir.path(), "ls");
        assert_eq!(status, 0);
        assert_eq!(out, "a.txt\nb.txt\nsub\n");
        // -a adds the dot entries, -r reverses, a file argument lists itself.
        let (out, _, _) = run_in(dir.path(), "ls -a");
        assert!(
            out.contains(".hidden\n") && out.contains(".\n") && out.contains("..\n"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "ls -r");
        assert_eq!(out, "sub\nb.txt\na.txt\n");
        let (out, _, _) = run_in(dir.path(), "ls a.txt");
        assert_eq!(out, "a.txt\n");
        let (_, _, status) = run_in(dir.path(), "ls missing-xyz");
        assert_eq!(status, 2);
        // -t newest first, mtimes pinned through the file handles (no sleeping).
        let a = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("a.txt"))
            .unwrap();
        a.set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
        )
        .unwrap();
        let b = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("b.txt"))
            .unwrap();
        b.set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000),
        )
        .unwrap();
        let (out, _, _) = run_in(dir.path(), "ls -t");
        let names: Vec<&str> = out.lines().collect();
        assert_eq!(names, vec!["sub", "b.txt", "a.txt"], "{out}");
        // -l's long form: mode, size, stamp, name — directories read drwxr-xr-x.
        let (out, _, _) = run_in(dir.path(), "ls -l a.txt");
        assert!(
            out.starts_with("-rw-r--r--") && out.trim_end().ends_with(" a.txt"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "ls -l");
        assert!(
            out.lines()
                .any(|line| line.starts_with("drwxr-xr-x") && line.ends_with(" sub")),
            "{out}"
        );
    }

    #[test]
    fn environment_and_path_applets_answer() {
        let dir = tempfile::TempDir::new().unwrap();
        // env lists the exported variables; a VAR=word prefix rides the one command.
        let (out, _, _) = run_in(dir.path(), "export GGS_MARK=hello; env | grep ^GGS_MARK=");
        assert_eq!(out, "GGS_MARK=hello\n");
        let (out, _, _) = run_in(dir.path(), "env GGS_EXTRA=1 | grep ^GGS_EXTRA=");
        assert_eq!(out, "GGS_EXTRA=1\n");
        // which: builtins and applets answer with the shell itself, PATH programs with
        // their path, strangers with a failure.
        let (_, _, status) = run_in(dir.path(), "which ls");
        assert_eq!(status, 0);
        let (out, _, status) = run_in(dir.path(), "which git");
        assert_eq!(status, 0);
        assert!(out.to_lowercase().contains("git"), "{out}");
        let (_, _, status) = run_in(dir.path(), "which no-such-command-xyz");
        assert_eq!(status, 1);
        // type classifies: function, alias, builtin, applet, PATH, missing.
        let (out, _, _) = run_in(dir.path(), "f() { :; }; alias q='ls'; type f q cd grep");
        assert_eq!(out, "f is a function\nq is aliased to `ls`\ncd is a shell builtin\ngrep is a ggs-bash applet\n");
        let (_, _, status) = run_in(dir.path(), "type no-such-command-xyz");
        assert_eq!(status, 1);
        // command -v answers membership WITHOUT running anything (a probe run of `cd`
        // changed the directory; of `set` it dumped the environment).
        let (out, _, status) = run_in(dir.path(), "command -v set cd grep");
        assert_eq!(status, 0);
        assert_eq!(out, "set\ncd\ngrep\n");
        let (out, _, _) = run_in(dir.path(), "command -v cd; pwd");
        assert_eq!(out, format!("cd\n{}\n", msys::to_msys(dir.path())));
        // du -s totals the KiB blocks, -h humanizes.
        std::fs::create_dir_all(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("d/f.bin"), "abcd").unwrap();
        let (out, _, _) = run_in(dir.path(), "du -s d");
        assert!(out.starts_with("1\t"), "{out}");
        let (out, _, _) = run_in(dir.path(), "du -sh d");
        assert!(out.starts_with("1.0K\t"), "{out}");
    }

    #[test]
    fn date_seq_clear_and_identity_applets() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(dir.path(), "date +%Y");
        assert_eq!(status, 0);
        let year = out.trim();
        assert!(year.len() == 4 && year.starts_with("20"), "{year}");
        let (out, _, _) = run_in(dir.path(), "date +%F");
        let text = out.trim();
        assert!(
            text.len() == 10 && &text[4..5] == "-" && &text[7..8] == "-",
            "{text}"
        );
        let (out, _, _) = run_in(dir.path(), "seq 3");
        assert_eq!(out, "1\n2\n3\n");
        let (out, _, _) = run_in(dir.path(), "seq 2 4");
        assert_eq!(out, "2\n3\n4\n");
        let (out, _, _) = run_in(dir.path(), "seq 5 -2 1");
        assert_eq!(out, "5\n3\n1\n");
        let (out, _, _) = run_in(dir.path(), "clear");
        assert_eq!(out, "\x1b[2J\x1b[H");
        let (_, _, status) = run_in(dir.path(), "whoami");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "hostname");
        assert_eq!(status, 0);
    }

    #[test]
    fn path_applets_translate_between_the_dialects() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "basename /a/b/c.txt; basename /a/b/c.txt .txt");
        assert_eq!(out, "c.txt\nc\n");
        let (out, _, _) = run_in(
            dir.path(),
            "dirname /a/b/c.txt; dirname plain.txt; dirname /a/",
        );
        assert_eq!(out, "/a/b\n.\n/\n");
        // realpath and readlink -f answer the canonical path in the MSYS dialect (no
        // \\?\ prefix, no backslashes); a missing path fails.
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let expected = format!("{}\n", msys::to_msys(&canonical));
        let (out, _, status) = run_in(dir.path(), "realpath .");
        assert_eq!(status, 0);
        assert_eq!(out, expected);
        let (out, _, status) = run_in(dir.path(), "readlink -f .");
        assert_eq!(status, 0);
        assert_eq!(out, expected);
        let (_, _, status) = run_in(dir.path(), "realpath missing-xyz");
        assert_eq!(status, 1);
        // cygpath: -u (default) / -w / -m.
        let (out, _, _) = run_in(
            dir.path(),
            "cygpath /c/foo/bar; cygpath -u 'C:/foo/bar'; cygpath -m /c/foo/bar",
        );
        assert_eq!(out, "/c/foo/bar\n/c/foo/bar\nC:/foo/bar\n");
        let (out, _, _) = run_in(dir.path(), "cygpath -w /c/foo/bar");
        assert_eq!(out, "C:\\foo\\bar\n");
    }

    #[test]
    fn checksums_digest_files_and_verify_listings() {
        let dir = tempfile::TempDir::new().unwrap();
        // The reference vectors, through stdin and through a file.
        let (out, _, _) = run_in(dir.path(), "printf '' | md5sum");
        assert_eq!(out, "d41d8cd98f00b204e9800998ecf8427e *-\n");
        let (out, _, _) = run_in(dir.path(), "printf abc | sha1sum");
        assert_eq!(out, "a9993e364706816aba3e25717850c26c9cd0d89d *-\n");
        std::fs::write(dir.path().join("f.txt"), "abc").unwrap();
        let (out, _, _) = run_in(dir.path(), "md5sum f.txt");
        assert_eq!(out, "900150983cd24fb0d6963f7d28e17f72 *f.txt\n");
        // -c verifies, and a tampered file fails the check.
        let (_, _, status) = run_in(dir.path(), "md5sum f.txt > sums.md5");
        assert_eq!(status, 0);
        let (out, _, status) = run_in(dir.path(), "md5sum -c sums.md5");
        assert_eq!(status, 0);
        assert!(out.contains("f.txt: OK"), "{out}");
        std::fs::write(dir.path().join("f.txt"), "tampered").unwrap();
        let (out, _, status) = run_in(dir.path(), "md5sum -c sums.md5");
        assert_eq!(status, 1);
        assert!(out.contains("f.txt: FAILED"), "{out}");
    }

    #[test]
    fn timeout_runs_kills_and_reports_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        // A fast command answers its own status; a missing one is 127.
        let (_, _, status) = run_in(dir.path(), "timeout 5 git --version");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "timeout 1 no-such-command-xyz");
        assert_eq!(status, 127);
        // Expiry is 124 (GNU's own code): the shell's own sidecar sleeps past the
        // deadline. The binary sits beside the test harness when cargo built it.
        // The sidecar-expiry case (timeout 0.2 <this-binary> -c "sleep 5" -> 124)
        // lives in tests/cli.rs, where CARGO_BIN_EXE_ggs-bash is defined.
    }

    #[test]
    fn unzip_lists_and_extracts_confined() {
        let dir = tempfile::TempDir::new().unwrap();
        // A hand-built stored zip: "dir/hi.txt" carrying "hello".
        let mut zip: Vec<u8> = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&[0x14, 0x00, 0x00, 0x00, 0x00, 0x00]); // version, flags, method 0
        zip.extend_from_slice(&[0, 0, 0, 0]); // time/date
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc (unchecked on the read path)
        zip.extend_from_slice(&5u32.to_le_bytes()); // compressed
        zip.extend_from_slice(&5u32.to_le_bytes()); // uncompressed
        zip.extend_from_slice(&10u16.to_le_bytes()); // name length
        zip.extend_from_slice(&0u16.to_le_bytes()); // extra length
        zip.extend_from_slice(b"dir/hi.txt");
        zip.extend_from_slice(b"hello");
        std::fs::write(dir.path().join("pack.zip"), &zip).unwrap();
        // -l lists, -d extracts into a target, a second run needs -o.
        let (out, _, status) = run_in(dir.path(), "unzip -l pack.zip");
        assert_eq!(status, 0);
        assert!(out.contains("dir/hi.txt"), "{out}");
        let (_, _, status) = run_in(dir.path(), "unzip pack.zip -d out");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("out/dir/hi.txt")).unwrap(),
            "hello"
        );
        let (_, err, _) = run_in(dir.path(), "unzip pack.zip -d out");
        assert!(err.contains("exists"), "{err}");
        let (_, _, status) = run_in(dir.path(), "unzip -o pack.zip -d out");
        assert_eq!(status, 0);
    }

    #[test]
    fn grep_flags_cover_the_git_bash_set() {
        let dir = tempfile::TempDir::new().unwrap();
        // -o prints only the matched parts; -E switches to ERE.
        let (out, _, _) = run_in(dir.path(), "printf 'ab12cd34\n' | grep -oE '[0-9]+'");
        assert_eq!(out, "12\n34\n");
        // -v inverts, -n numbers, -i folds case, -q stays quiet.
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\n' | grep -v a");
        assert_eq!(out, "b\n");
        let (out, _, _) = run_in(dir.path(), "printf 'x\nhit\n' | grep -n hit");
        assert_eq!(out, "2:hit\n");
        let (out, _, _) = run_in(dir.path(), "printf 'HIT\n' | grep -i hit");
        assert_eq!(out, "HIT\n");
        let (out, _, status) = run_in(dir.path(), "printf 'hit\n' | grep -q hit");
        assert_eq!((status, out.is_empty()), (0, true));
        let (_, _, status) = run_in(dir.path(), "printf 'miss\n' | grep -q hit");
        assert_eq!(status, 1);
        // -r walks, labelling every hit; --include/--exclude filter the walk's names.
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.rs"), "hit\n").unwrap();
        std::fs::write(dir.path().join("a.txt"), "hit\n").unwrap();
        std::fs::write(dir.path().join("sub/b.rs"), "hit\n").unwrap();
        let (out, _, status) = run_in(dir.path(), "grep -r hit .");
        assert_eq!(status, 0);
        assert!(
            out.contains("a.rs:hit") && out.contains("b.rs:hit") && out.contains("a.txt:hit"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "grep -r --include='*.rs' hit .");
        assert!(
            out.contains("a.rs:hit") && out.contains("b.rs:hit") && !out.contains("a.txt"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "grep -r --exclude='*.txt' hit .");
        assert!(out.contains("a.rs:hit") && !out.contains("a.txt"), "{out}");
        // -C centers the context window; -l names the files only; no match is 1.
        std::fs::write(dir.path().join("log.txt"), "l1\nhit\nl3\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "grep -C 1 hit log.txt");
        assert_eq!(out, "l1\nhit\nl3\n");
        let (out, _, _) = run_in(dir.path(), "grep -l hit log.txt a.rs");
        assert_eq!(out, "log.txt\na.rs\n");
        let (_, _, status) = run_in(dir.path(), "grep zzz log.txt");
        assert_eq!(status, 1);
    }

    #[test]
    fn find_expression_language_covers_the_git_bash_set() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("f1.rs"), "").unwrap();
        std::fs::write(dir.path().join("f2.txt"), "").unwrap();
        std::fs::write(dir.path().join("sub/f3.rs"), "").unwrap();
        // The root echoes as typed (GNU's shape): `find .` answers `./…`.
        let (out, _, status) = run_in(dir.path(), "find . -name 'f1.rs'");
        assert_eq!(status, 0);
        assert_eq!(out, "./f1.rs\n");
        // -o unions, parentheses group, ! negates.
        let (out, _, _) = run_in(dir.path(), "find . -name '*.rs' -o -name '*.txt'");
        assert!(
            out.contains("./f1.rs") && out.contains("./f2.txt") && out.contains("./sub/f3.rs"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "find . \\( -name '*.txt' \\)");
        assert_eq!(out, "./f2.txt\n");
        let (out, _, _) = run_in(dir.path(), "find . ! -name '*.rs'");
        assert!(
            out.contains("./f2.txt") && !out.contains("f1.rs") && !out.contains("f3.rs"),
            "{out}"
        );
        // -path matches the displayed path, -type the kind, -maxdepth the depth.
        let (out, _, _) = run_in(dir.path(), "find . -path './sub/*'");
        assert_eq!(out, "./sub/f3.rs\n");
        let (out, _, _) = run_in(dir.path(), "find . -type d");
        assert_eq!(out, ".\n./sub\n");
        let (out, _, _) = run_in(dir.path(), "find . -maxdepth 1 -name '*.rs'");
        assert_eq!(out, "./f1.rs\n");
        // -mtime counts whole days of age: +n older, -n newer, n exact.
        let ten_days = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        let old = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("f1.rs"))
            .unwrap();
        old.set_modified(ten_days).unwrap();
        let (out, _, _) = run_in(dir.path(), "find . -name 'f*.rs' -mtime +5");
        assert_eq!(out, "./f1.rs\n");
        let (out, _, _) = run_in(dir.path(), "find . -name 'f*.rs' -mtime +50");
        assert_eq!(out, "");
        let (out, _, _) = run_in(dir.path(), "find . -name 'f*.rs' -mtime -5");
        assert_eq!(out, "./sub/f3.rs\n");
    }

    #[test]
    fn sed_sort_head_and_xargs_flags() {
        let dir = tempfile::TempDir::new().unwrap();
        // Multiple -e scripts chain; addresses and the global flag behave.
        let (out, _, _) = run_in(dir.path(), "printf 'ab\n' | sed -e s/a/A/ -e s/b/B/");
        assert_eq!(out, "AB\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\nc\n' | sed 2d");
        assert_eq!(out, "a\nc\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\n' | sed -n '$p'");
        assert_eq!(out, "b\n");
        let (out, _, _) = run_in(dir.path(), "printf 'aaa\n' | sed 's/a/b/g'");
        assert_eq!(out, "bbb\n");
        // sort: -n numeric, -r reverse, -u unique, -o writes a file.
        let (out, _, _) = run_in(dir.path(), "printf '10\n9\n' | sort -n");
        assert_eq!(out, "9\n10\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\n' | sort -r");
        assert_eq!(out, "b\na\n");
        let (out, _, _) = run_in(dir.path(), "printf 'b\na\na\n' | sort -u");
        assert_eq!(out, "a\nb\n");
        std::fs::write(dir.path().join("nums.txt"), "2\n1\n").unwrap();
        let (out, _, status) = run_in(dir.path(), "sort -o sorted.txt nums.txt");
        assert_eq!(status, 0);
        assert!(out.is_empty(), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sorted.txt")).unwrap(),
            "1\n2\n"
        );
        // The spaced flag forms parse too: -t with its delimiter, -k with its key,
        // cut -d/-f (a bare "-t"/"-f" must not be eaten by the glued strip).
        let (out, _, _) = run_in(dir.path(), "printf 'b:2\na:1\n' | sort -t : -k 2");
        assert_eq!(out, "a:1\nb:2\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a:b:c\n' | cut -d : -f 2");
        assert_eq!(out, "b\n");
        // head -c counts bytes, glued or spaced.
        let (out, _, _) = run_in(dir.path(), "printf 'hello' | head -c 3");
        assert_eq!(out, "hel");
        let (out, _, _) = run_in(dir.path(), "printf 'hello' | head -c3");
        assert_eq!(out, "hel");
        // xargs: -n batches, -0 splits on NUL, -I substitutes, -r skips the empty run
        // (without -r GNU runs the command once bare).
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\nc\n' | xargs -n 2 echo");
        assert_eq!(out, "a b\nc\n");
        std::fs::write(dir.path().join("nul.bin"), b"a\0b\0").unwrap();
        let (out, _, _) = run_in(dir.path(), "xargs -0 echo < nul.bin");
        assert_eq!(out, "a b\n");
        let (out, _, _) = run_in(dir.path(), "printf 'f.txt\n' | xargs -I {} echo got-{}");
        assert_eq!(out, "got-f.txt\n");
        let (out, _, _) = run_in(dir.path(), "printf '' | xargs -r echo ran");
        assert_eq!(out, "");
        let (out, _, _) = run_in(dir.path(), "printf '' | xargs echo ran");
        assert_eq!(out, "ran\n");
    }

    #[test]
    fn variables_export_unset_and_scope() {
        let dir = tempfile::TempDir::new().unwrap();
        // export marks and lists; unset removes; ${x:-word} sees the removal.
        let (out, _, _) = run_in(dir.path(), "export GGS_V=42; export | grep GGS_V");
        assert_eq!(out, "declare -x GGS_V=\"42\"\n");
        let (out, _, _) = run_in(dir.path(), "u=1; unset u; echo \"[${u:-gone}]\"");
        assert_eq!(out, "[gone]\n");
        // A VAR=word prefix scopes to the one command, then the variable is gone again.
        let (out, _, _) = run_in(
            dir.path(),
            "GGS_PX=bar env | grep ^GGS_PX=; echo \"[${GGS_PX:-gone}]\"",
        );
        assert_eq!(out, "GGS_PX=bar\n[gone]\n");
        // local scopes inside a function and dies with it.
        let (out, _, _) = run_in(
            dir.path(),
            "x=global; f() { local x=inner; echo $x; }; f; echo $x",
        );
        assert_eq!(out, "inner\nglobal\n");
        // shift walks the positional parameters.
        let (out, _, _) = run_in(
            dir.path(),
            "f() { echo \"$1/$2\"; shift; echo \"$1/$#\"; }; f a b c",
        );
        assert_eq!(out, "a/b\nb/2\n");
    }

    #[test]
    fn alias_read_source_eval_and_command() {
        let dir = tempfile::TempDir::new().unwrap();
        // alias splices its words into command position; unalias removes it.
        let (out, _, _) = run_in(dir.path(), "alias hi='echo hello'; hi there");
        assert_eq!(out, "hello there\n");
        let (out, _, _) = run_in(dir.path(), "alias hi='echo hello'; alias hi");
        assert_eq!(out, "alias hi='echo hello'\n");
        let (_, _, status) = run_in(dir.path(), "alias hi='echo hello'; unalias hi; hi");
        assert_eq!(status, 127);
        // read splits on IFS (the last name takes the rest); EOF is 1.
        std::fs::write(dir.path().join("line.txt"), "a b c\n").unwrap();
        let (out, _, status) = run_in(dir.path(), "read x y < line.txt; echo \"$x/$y\"");
        assert_eq!(status, 0);
        assert_eq!(out, "a/b c\n");
        let (_, _, status) = run_in(dir.path(), "read x < /dev/null");
        assert_eq!(status, 1);
        // source runs a file in this shell (`.` is the same builtin); return unwinds it.
        std::fs::write(
            dir.path().join("lib.sh"),
            "libvar=42\nlibfn() { echo inlib; }\n",
        )
        .unwrap();
        let (out, _, _) = run_in(dir.path(), "source lib.sh; echo $libvar; libfn");
        assert_eq!(out, "42\ninlib\n");
        let (out, _, _) = run_in(dir.path(), ". lib.sh; echo $libvar");
        assert_eq!(out, "42\n");
        std::fs::write(dir.path().join("r.sh"), "return 3\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "source r.sh; echo $?");
        assert_eq!(out, "3\n");
        // eval parses its joined arguments; command skips functions and aliases.
        let (out, _, _) = run_in(dir.path(), "eval \"evar=5\"; echo $evar");
        assert_eq!(out, "5\n");
        let (out, _, _) = run_in(
            dir.path(),
            "echo() { printf 'shadowed\n'; }; echo direct; command echo bypass",
        );
        assert_eq!(out, "shadowed\nbypass\n");
    }

    #[test]
    fn set_flags_break_continue_return_and_history() {
        let dir = tempfile::TempDir::new().unwrap();
        // set -x traces to stderr, set +x stops.
        let (out, err, _) = run_in(dir.path(), "set -x; echo traced; set +x; echo quiet");
        assert_eq!(out, "traced\nquiet\n");
        assert!(
            err.contains("+ echo traced") && !err.contains("+ echo quiet"),
            "{err}"
        );
        // set -f keeps a glob literal.
        std::fs::write(dir.path().join("only.rs"), "").unwrap();
        let (out, _, _) = run_in(dir.path(), "set -f; echo *.rs; set +f; echo *.rs");
        assert_eq!(out, "*.rs\nonly.rs\n");
        // break and continue steer the loop; return sets the function's status.
        let (out, _, _) = run_in(
            dir.path(),
            "for i in a b c d; do [ $i = b ] && continue; [ $i = d ] && break; echo $i; done",
        );
        assert_eq!(out, "a\nc\n");
        let (out, _, _) = run_in(dir.path(), "f() { return 3; }; f; echo $?");
        assert_eq!(out, "3\n");
        // history lists the interactive log, numbered.
        let captured = capture_io();
        let mut shell = shell_in(dir.path());
        shell.history.push("echo one".to_owned());
        let status = run_with(shell, "history", &captured.io);
        assert_eq!(status, 0);
        assert_eq!(out_text(&captured), "    1  echo one\n");
    }

    #[test]
    fn until_herestrings_and_output_process_substitution() {
        let dir = tempfile::TempDir::new().unwrap();
        // until loops while the condition FAILS.
        let (out, _, _) = run_in(
            dir.path(),
            "i=0; until [ $i -ge 3 ]; do i=$((i+1)); done; echo $i",
        );
        assert_eq!(out, "3\n");
        // <<< feeds the word (expanded) plus a newline as stdin.
        let (out, _, _) = run_in(dir.path(), "cat <<< hello");
        assert_eq!(out, "hello\n");
        let (out, _, _) = run_in(dir.path(), "w=world; tr a-z A-Z <<< \"hi $w\"");
        assert_eq!(out, "HI WORLD\n");
        // >(cmd) consumes the redirect's file once the producer finishes, writing to
        // the command's own stdout.
        let (out, _, status) = run_in(dir.path(), "echo hi > >(tr a-z A-Z)");
        assert_eq!(status, 0);
        assert_eq!(out, "HI\n");
        let (_, _, status) = run_in(dir.path(), "printf 'x\ny\n' > >(wc -l > count.txt)");
        assert_eq!(status, 0);
        assert!(std::fs::read_to_string(dir.path().join("count.txt"))
            .unwrap()
            .contains('2'));
        // The <(cmd) temp file is cleaned up at the pipeline's tail.
        let (out, _, _) = run_in(dir.path(), "cat <(printf 'psub-marker\n')");
        assert_eq!(out, "psub-marker\n");
        let (out, _, _) = run_in(dir.path(), "echo <(printf 'x')");
        let shown = out.trim();
        assert!(shown.contains("ggs-psub-"), "{shown}");
        assert!(
            !std::path::Path::new(shown).exists(),
            "the <(cmd) temp file leaked: {shown}"
        );
    }

    #[test]
    fn parameter_expansions_cover_the_forms() {
        let dir = tempfile::TempDir::new().unwrap();
        // :- defaults, := assigns, :+ alternates, ${#x} lengths.
        let (out, _, _) = run_in(
            dir.path(),
            "echo ${missing:-def}; x=; echo ${x:-def}; x=val; echo ${x:-def}",
        );
        assert_eq!(out, "def\ndef\nval\n");
        let (out, _, _) = run_in(dir.path(), "echo ${y:=assigned}; echo $y");
        assert_eq!(out, "assigned\nassigned\n");
        let (out, _, _) = run_in(
            dir.path(),
            "x=val; echo ${x:+alt}; unset z; echo \"a${z:+alt}b\"",
        );
        assert_eq!(out, "alt\nab\n");
        let (out, _, _) = run_in(dir.path(), "x=hello; echo ${#x}");
        assert_eq!(out, "5\n");
        // $? the last status, $#/$@ the positionals, $0 the shell's own name.
        let (out, _, _) = run_in(dir.path(), "false; echo $?; true; echo $?");
        assert_eq!(out, "1\n0\n");
        let (out, _, _) = run_in(dir.path(), "f() { echo \"$#|$@\"; }; f a b c");
        assert_eq!(out, "3|a b c\n");
        let (out, _, _) = run_in(
            dir.path(),
            "f() { for a in \"$@\"; do echo \"[$a]\"; done; }; f 'x y' z",
        );
        assert_eq!(out, "[x y]\n[z]\n");
        let (out, _, _) = run_in(dir.path(), "echo $0");
        assert_eq!(out, "ggs-bash\n");
    }
    #[test]
    fn bash_and_sh_run_as_nested_shells() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, status) = run_in(dir.path(), "bash -c 'echo hi $0 $1' zero one");
        assert_eq!(
            (out.as_str(), status),
            (
                "hi zero one
",
                0
            )
        );
        let (out, _, _) = run_in(dir.path(), "sh -c 'echo nested; exit 3'; echo status=$?");
        assert_eq!(
            out,
            "nested
status=3
"
        );
        std::fs::write(
            dir.path().join("s.sh"),
            "echo script $1 $2
",
        )
        .unwrap();
        let (out, _, _) = run_in(dir.path(), "bash s.sh a b");
        assert_eq!(
            out,
            "script a b
"
        );
        // Plain variables and functions stay in the parent; exported ones cross.
        let (out, _, _) = run_in(
            dir.path(),
            "plain=1; export shared=2; f() { :; }; bash -c 'echo [$plain][$shared]; type f >/dev/null 2>&1 && echo fn'",
        );
        assert_eq!(
            out,
            "[][2]
"
        );
        let (out, _, _) = run_in(dir.path(), "echo 'echo piped' | bash");
        assert_eq!(
            out,
            "piped
"
        );
        let (_, err, status) = run_in(dir.path(), "bash missing.sh");
        assert_eq!(status, 127);
        assert!(err.contains("missing.sh"));
        let (out, _, _) = run_in(dir.path(), "command -v bash sh");
        assert_eq!(
            out,
            "bash
sh
"
        );
    }

    #[test]
    fn less_and_more_print_whole_inputs() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("f.txt"),
            "a
b
",
        )
        .unwrap();
        let (out, _, _) = run_in(dir.path(), "less -R f.txt");
        assert_eq!(
            out,
            "a
b
"
        );
        let (out, _, _) = run_in(dir.path(), "cat f.txt | more");
        assert_eq!(
            out,
            "a
b
"
        );
        let (out, _, _) = run_in(dir.path(), "less -N f.txt");
        assert_eq!(
            out,
            "     1  a
     2  b
"
        );
    }
    #[test]
    fn brace_expansion_covers_lists_sequences_and_nesting() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "echo {a,b,c} x{1,2}y {1..5} {a..e} {01..03}");
        assert_eq!(
            out,
            "a b c x1y x2y 1 2 3 4 5 a b c d e 01 02 03
"
        );
        let (out, _, _) = run_in(dir.path(), "echo {1..10..3} {5..1..2} {a,b{1,2}}");
        assert_eq!(
            out,
            "1 4 7 10 5 3 1 a b1 b2
"
        );
        // Literal braces stay: no comma, no sequence, quoted, or a `find` placeholder.
        let (out, _, _) = run_in(dir.path(), "echo {} {a} '{x,y}' \"{x,y}\" ${HOME:+{p,q}}");
        assert!(out.starts_with("{} {a} {x,y} {x,y}"));
        let (out, _, _) = run_in(
            dir.path(),
            "x=B; echo pre{a,$x}post; mkdir -p d/{s,t}; ls d",
        );
        assert_eq!(
            out,
            "preapost preBpost
s
t
"
        );
    }
    #[test]
    fn trap_exit_and_multi_level_loop_control() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "bash -c \"trap 'echo bye' EXIT; echo work; trap -p\"",
        );
        assert_eq!(out, "work\ntrap -- 'echo bye' EXIT\nbye\n");
        let (out, _, _) = run_in(
            dir.path(),
            "bash -c \"trap 'echo cleanup' EXIT; exit 4\"; echo rc=$?",
        );
        assert_eq!(out, "cleanup\nrc=4\n");
        let (out, _, _) = run_in(
            dir.path(),
            "bash -c \"trap 'echo no' EXIT; trap - EXIT; echo x\"",
        );
        assert_eq!(out, "x\n");
        let (out, _, _) = run_in(
            dir.path(),
            "for i in 1 2 3; do for j in a b; do [ $j = b ] && continue 2; echo $i$j; done; done; for i in 1 2; do for j in a b; do echo $i$j; break 2; done; done",
        );
        assert_eq!(out, "1a\n2a\n3a\n1a\n");
    }
    #[test]
    fn arrays_cover_literals_elements_and_expansions() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "a=(one two 'three four'); echo ${a[0]} ${a[1]} ${#a[@]} ${#a[2]}; for x in \"${a[@]}\"; do echo \"[$x]\"; done",
        );
        assert_eq!(out, "one two 3 10\n[one]\n[two]\n[three four]\n");
        let (out, _, _) = run_in(
            dir.path(),
            "a=(x y); a+=(z); a[5]=w; b[1]=q; echo ${#a[@]} ${a[-1]} \"${!b[@]}\" $a; unset 'a[0]'; echo ${a[@]}",
        );
        assert_eq!(
            out,
            "6 w 0 1 x
y z w
"
        );
    }

    #[test]
    fn parameter_operators_trim_replace_slice_and_case() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "f=/a/b/file.tar.gz; echo ${f##*/} ${f%/*} ${f%.*} ${f%%.*} ${f#/a/} ${f/b/X} ${f//[ab]/_} ${f/#\\/a/Z} ${f/%gz/zip}",
        );
        assert_eq!(
            out,
            "file.tar.gz /a/b /a/b/file.tar /a/b/file b/file.tar.gz /a/X/file.tar.gz /_/_/file.t_r.gz Z/b/file.tar.gz /a/b/file.tar.zip\n"
        );
        let (out, _, _) = run_in(
            dir.path(),
            "s=Hello; echo ${s:1:3} ${s: -2} ${s:2} ${s^^} ${s,,} ${s^} ${s/l/L} \"${s// /_}\"; set -- a b c d; echo \"${@:2:2}\" ${#s}",
        );
        assert_eq!(out, "ell lo llo HELLO hello Hello HeLlo Hello\nb c 5\n");
        let (out, _, _) = run_in(
            dir.path(),
            "x=\"a b c\"; echo \"${x/ /-}\" ${x:-no} ${y:-no} ${x:+yes}",
        );
        assert_eq!(out, "a-b c a b c no yes\n");
    }

    #[test]
    fn declare_and_mapfile_manage_arrays() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "declare -a l=(p q); declare -x E=1; printf 'a\\nb\\n' > lines.txt; mapfile -t m < lines.txt; echo ${l[1]} ${#m[@]} ${m[1]}; bash -c 'echo [${l[0]}] $E'",
        );
        assert_eq!(out, "q 2 b\n[] 1\n");
    }
    #[test]
    fn associative_arrays_hold_string_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, _) = run_in(
            dir.path(),
            "declare -A m; m[one]=1; m[two]=2; k=three; m[$k]=3; m+=([four]=4); echo ${m[one]} ${m[$k]} ${#m[@]}; echo ${!m[@]}; echo ${m[@]}; unset 'm[two]'; echo ${#m[@]}; declare -A n=([a]=x [b]=y); for key in \"${!n[@]}\"; do echo \"$key=${n[$key]}\"; done",
        );
        assert_eq!(err, "");
        assert_eq!(out, "1 3 4\none two three four\n1 2 3 4\n3\na=x\nb=y\n");
    }

    #[test]
    fn arithmetic_command_let_and_c_for() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, _) = run_in(
            dir.path(),
            "i=0; ((i++)); ((i += 5)); echo $i; let 'j = i * 2' k=3; echo $j $k; if (( i > 5 && j == 12 )); then echo big; fi; ((0)) || echo zero; for ((n=0; n<4; n++)); do ((n == 2)) && continue; echo -n \"$n \"; done; echo; s=0; for (( ; s<3; )); do ((s++)); done; echo $s; echo $((2**10)) $((7&3|8)) $((x=4, x*x))",
        );
        assert_eq!(err, "");
        assert_eq!(out, "6\n12 3\nbig\nzero\n0 1 3 \n3\n1024 11 16\n");
    }

    #[test]
    fn subscripts_with_variables_and_read_array() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, _) = run_in(
            dir.path(),
            "i=2; a[$i]=two; a[i+1]=three; a[0]=zero; echo ${a[2]} ${a[3]} ${#a[@]}; echo 'x y  z' | { read -a w; echo ${#w[@]} ${w[2]}; }; w2=(p q); idx=1; echo ${w2[$idx]} ${w2[idx-1]}; w2[idx]+=Q; echo ${w2[1]}",
        );
        assert_eq!(err, "");
        assert_eq!(out, "two three 4\n3 z\nq p\nqQ\n");
    }

    #[test]
    fn background_jobs_wait_and_report() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, status) = run_in(
            dir.path(),
            "(sleep 0.2; echo slow) & echo started; wait; echo after; true & wait %1; echo rc=$?; sleep 0.1 & jobs; wait; jobs",
        );
        assert_eq!(err, "");
        assert_eq!(status, 0);
        assert!(out.starts_with("started\nslow\nafter\n"));
        assert!(out.contains("rc=0\n"));
        assert!(out.contains("Running"));
    }

    #[test]
    fn find_walks_preorder_and_batches_exec_plus() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("a/x")).unwrap();
        std::fs::create_dir(dir.path().join("b")).unwrap();
        std::fs::write(dir.path().join("a/x/y"), "").unwrap();
        std::fs::write(dir.path().join("f1"), "").unwrap();
        std::fs::write(dir.path().join("f2"), "").unwrap();
        // Pre-order: the root itself first, then each subtree depth-first, names
        // sorted — GNU's walk (`find _t` answered only the children before).
        let (out, _, status) = run_in(dir.path(), "find .");
        assert_eq!(status, 0);
        assert_eq!(out, ".\n./a\n./a/x\n./a/x/y\n./b\n./f1\n./f2\n");
        // The root is a candidate like any other: -maxdepth 0 answers it alone.
        let (out, _, _) = run_in(dir.path(), "find . -maxdepth 0");
        assert_eq!(out, ".\n");
        // `-exec {} +` runs ONE command over the whole batch — a single echo line.
        let (out, _, status) = run_in(dir.path(), "find . -name 'f*' -exec echo {} +");
        assert_eq!(status, 0);
        assert_eq!(out, "./f1 ./f2\n");
        // No matches, no run.
        let (out, _, status) = run_in(dir.path(), "find . -name 'zz*' -exec echo {} +");
        assert_eq!((status, out.as_str()), (0, ""));
    }

    #[test]
    fn awk_blank_records_the_in_operator_and_print_redirects() {
        let dir = tempfile::TempDir::new().unwrap();
        // Every input line — blank ones included — is a record.
        let (out, _, _) = run_in(
            dir.path(),
            "printf 'a\n\nb\n' | awk '{ print NR \":\" NF \":\" $0 }'",
        );
        assert_eq!(out, "1:1:a\n2:0:\n3:1:b\n");
        // `in` is an operator keyword, both polarities; a plain `2 in a` used to
        // concatenate into "2".
        let (out, _, _) = run_in(
            dir.path(),
            "printf '' | awk 'BEGIN { a[1]=7; print (2 in a); if (1 in a) print \"yes\"; if (!(2 in a)) print \"no\" }'",
        );
        assert_eq!(out, "0\nyes\nno\n");
        // `$0 ~ /re/` matches; a `/` after `)` divides.
        let (out, _, _) = run_in(
            dir.path(),
            "printf 'ax\nbx\n' | awk '($0 ~ /a/) && /x/ { print ($1 \"!\") }'",
        );
        assert_eq!(out, "ax!\n");
        let (out, _, _) = run_in(dir.path(), "printf '' | awk 'BEGIN { print (2+2)/2 }'");
        assert_eq!(out, "2\n");
        // print > file truncates; >> appends.
        let (_, _, status) = run_in(
            dir.path(),
            "printf '' | awk 'BEGIN { print \"one\" > \"f.txt\" }'",
        );
        assert_eq!(status, 0);
        let (_, _, status) = run_in(
            dir.path(),
            "printf '' | awk 'BEGIN { print \"two\" >> \"f.txt\" }'",
        );
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "one\ntwo\n"
        );
    }

    #[test]
    fn name_indirection_reads_through_the_variable() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "x=hello; y=x; echo ${!y}");
        assert_eq!(out, "hello\n");
        let (out, _, _) = run_in(dir.path(), "a=b; b=done; echo ${!a}");
        assert_eq!(out, "done\n");
    }

    #[test]
    fn ifs_field_splitting_follows_posix() {
        let dir = tempfile::TempDir::new().unwrap();
        // Only unquoted expansion results split — literal text never does, whatever
        // IFS holds.
        let (out, _, _) = run_in(dir.path(), "IFS=:; set -- a::b; echo literal=$#");
        assert_eq!(out, "literal=1\n");
        // An unquoted expansion splits on the non-whitespace delimiters, adjacent
        // ones leaving an empty field between them.
        let (out, _, _) = run_in(dir.path(), "IFS=:; v=a::b; set -- $v; echo split=$# 2=[$2]");
        assert_eq!(out, "split=3 2=[]\n");
        // IFS whitespace before a delimiter merges into it instead of adding empties.
        let (out, _, _) = run_in(dir.path(), "IFS=' :'; v='a :: b'; set -- $v; echo mixed=$#");
        assert_eq!(out, "mixed=3\n");
        // `"$*"` joins with the FIRST IFS character; unquoted `$@` re-joins the same
        // way and the IFS loop breaks it apart again.
        let (out, _, _) = run_in(dir.path(), "IFS=:; set -- a b c; echo \"$*\"");
        assert_eq!(out, "a:b:c\n");
        let (out, _, _) = run_in(
            dir.path(),
            "IFS=:; set -- a b c; for x in $@; do echo \"[$x]\"; done",
        );
        assert_eq!(out, "[a]\n[b]\n[c]\n");
        // IFS set but empty glues nothing.
        let (out, _, _) = run_in(dir.path(), "IFS=; set -- a b; echo \"$*\"x");
        assert_eq!(out, "abx\n");
        // Glob characters in unquoted literal text still glob.
        std::fs::write(dir.path().join("g.txt"), "").unwrap();
        let (out, _, _) = run_in(dir.path(), "echo *.txt");
        assert_eq!(out, "g.txt\n");
    }

    #[test]
    fn timeout_carries_the_pipelines_streams() {
        let dir = tempfile::TempDir::new().unwrap();
        // The wrapped command runs against the shell's Io, not the process's stdio:
        // its stdout reaches the capture and the pipeline's stdin reaches it.
        let (out, _, status) = run_in(dir.path(), "timeout 5 git --version");
        assert_eq!(status, 0);
        assert!(out.starts_with("git version"), "{out}");
        let (out, _, status) = run_in(
            dir.path(),
            "printf 'needle\n' | timeout 5 git hash-object --stdin",
        );
        assert_eq!(status, 0);
        assert_eq!(out.trim().len(), 40, "{out}");
    }

    #[test]
    fn the_default_prompt_carries_no_mingw64_segment() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut shell = shell_in(dir.path());
        // An inherited PS1 would take over the default; the test reads the default.
        shell
            .vars
            .retain(|name, _| !name.eq_ignore_ascii_case("PS1"));
        shell.set_var("USERNAME", "Alice");
        shell.set_var("COMPUTERNAME", "BOX");
        let shown = prompt(&shell);
        assert!(!shown.contains("MINGW64"), "{shown:?}");
        assert!(shown.contains("alice@box"), "{shown:?}");
        assert!(shown.ends_with("\n$ "), "{shown:?}");
    }

    #[test]
    fn sed_substitution_is_byte_safe_and_anchors_once() {
        let dir = tempfile::TempDir::new().unwrap();
        // Multibyte text in front of a /g match: every match is replaced, nothing after
        // the first one is lost (byte offsets were added to a character cursor).
        let (out, _, _) = run_in(dir.path(), "echo '中文a中文a' | sed 's/a/b/g'");
        assert_eq!(out, "中文b中文b\n");
        let (out, _, _) = run_in(dir.path(), "echo 'é1é2' | sed 's/[0-9]/#/'");
        assert_eq!(out, "é#é2\n");
        // `^` anchors at the line start once, not at every restart of the scan.
        let (out, _, _) = run_in(dir.path(), "echo aaa | sed 's/^a/b/g'");
        assert_eq!(out, "baa\n");
        // An empty match right after a match is no match (GNU).
        let (out, _, _) = run_in(dir.path(), "echo xab | sed 's/x*/-/g'");
        assert_eq!(out, "-a-b-\n");
        // In place, the file keeps every line whole.
        std::fs::write(dir.path().join("f.txt"), "中文a\n中文a\n").unwrap();
        let (_, err, status) = run_in(dir.path(), "sed -i 's/a/b/g' f.txt");
        assert_eq!(status, 0, "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "中文b\n中文b\n"
        );
    }

    #[test]
    fn sed_ranges_follow_posix() {
        let dir = tempfile::TempDir::new().unwrap();
        // A regex end address is tried from the line AFTER the opening one.
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\na\nc\n' | sed -n '/a/,/a/p'");
        assert_eq!(out, "a\nb\na\n");
        let (out, _, _) = run_in(
            dir.path(),
            "printf '%s\n' --- 't: 1' --- body | sed -n '/^---$/,/^---$/p'",
        );
        assert_eq!(out, "---\nt: 1\n---\n");
        // A line-number end at or before the opening line: exactly that one line.
        let (out, _, _) = run_in(dir.path(), "printf '1\n2\n3\n4\n' | sed -n '3,2p'");
        assert_eq!(out, "3\n");
        let (out, _, _) = run_in(dir.path(), "printf '1\n2\n3\n4\n' | sed -n '2,3p'");
        assert_eq!(out, "2\n3\n");
    }

    #[test]
    fn find_mindepth_and_delete_keep_the_root() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("d/x")).unwrap();
        std::fs::write(dir.path().join("d/x/f"), "").unwrap();
        std::fs::write(dir.path().join("d/g"), "").unwrap();
        std::fs::write(dir.path().join("1"), "").unwrap();
        // -mindepth 1 leaves the root out of the candidates.
        let (out, _, _) = run_in(dir.path(), "find . -mindepth 1 -maxdepth 1");
        assert_eq!(out, "./1\n./d\n");
        let (out, _, _) = run_in(dir.path(), "find d -mindepth 2");
        assert_eq!(out, "d/x/f\n");
        // `-mindepth 1 -delete` empties the directory and keeps it.
        let (_, err, status) = run_in(dir.path(), "find d -mindepth 1 -delete");
        assert_eq!(status, 0, "{err}");
        assert!(dir.path().join("d").is_dir());
        assert_eq!(std::fs::read_dir(dir.path().join("d")).unwrap().count(), 0);
        // `find . -delete` never tries to remove `.` itself.
        let (out, err, _) = run_in(dir.path(), "cd d && touch q && find . -delete; echo rc=$?");
        assert_eq!(out, "rc=0\n", "{err}");
        assert!(dir.path().join("d").is_dir());
        assert!(!dir.path().join("d/q").exists());
    }

    #[test]
    fn grep_word_and_label_flags() {
        let dir = tempfile::TempDir::new().unwrap();
        // -w with -i on a fixed string folds case in the word test too.
        let (out, _, _) = run_in(dir.path(), "printf 'FOO bar\nfoobar\n' | grep -iwF foo");
        assert_eq!(out, "FOO bar\n");
        // -o under -w prints only the word-bounded matches.
        let (out, _, _) = run_in(dir.path(), "echo 'cat category cat' | grep -ow cat");
        assert_eq!(out, "cat\ncat\n");
        // Folded fixed-string spans stay on the line's own characters.
        let (out, _, _) = run_in(dir.path(), "echo 'x ÄB y' | grep -oiF äb");
        assert_eq!(out, "ÄB\n");
        // -H forces the file label, -h drops it.
        std::fs::write(dir.path().join("a.txt"), "k\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "k\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "grep -H k a.txt");
        assert_eq!(out, "a.txt:k\n");
        let (out, _, _) = run_in(dir.path(), "grep -h k a.txt b.txt");
        assert_eq!(out, "k\nk\n");
    }

    #[test]
    fn head_streams_stdin_byte_exact() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), r"printf 'a\r\nb\r\n' | head -1");
        assert_eq!(out, "a\r\n");
        let (out, _, _) = run_in(dir.path(), "printf 'abc' | head -n 5");
        assert_eq!(out, "abc");
        let (out, _, _) = run_in(dir.path(), "printf 'abc' | head -c 10");
        assert_eq!(out, "abc");
        let (out, _, _) = run_in(dir.path(), "printf 'abcdef\n' | head -c 3");
        assert_eq!(out, "abc");
        // head closes its end after the count, and the endless producer stops.
        let (out, _, _) = run_in(dir.path(), "while :; do echo y; done | head -2");
        assert_eq!(out, "y\ny\n");
    }

    #[test]
    fn awk_match_counts_characters_and_gsub_skips_adjacent_empty_matches() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "echo '中文ab' | awk '{ print match($0, /ab/), RSTART, RLENGTH }'",
        );
        assert_eq!(out, "3 3 2\n");
        let (out, _, _) = run_in(dir.path(), "echo xab | awk '{ gsub(/x*/, \"-\"); print }'");
        assert_eq!(out, "-a-b-\n");
        let (out, _, _) = run_in(dir.path(), "echo aaa | awk '{ gsub(/^a/, \"b\"); print }'");
        assert_eq!(out, "baa\n");
    }

    #[test]
    fn printf_formats_numbers_like_bash() {
        let dir = tempfile::TempDir::new().unwrap();
        // The reused format's missing numeric argument is 0, not an error.
        let (out, _, status) = run_in(dir.path(), "printf '%s=%d\\n' a 1 b");
        assert_eq!((out.as_str(), status), ("a=1\nb=0\n", 0));
        // A bad number reports, formats as 0, and the run goes on with status 1.
        let (out, err, _) = run_in(dir.path(), "printf '%d|' 7 x; echo \" rc=$?\"");
        assert_eq!(out, "7|0| rc=1\n");
        assert!(err.contains("invalid number"), "{err}");
        let (out, _, _) = run_in(
            dir.path(),
            "printf '%05d %x %.2f %b\\n' -42 255 3.14159 'a\\tb'",
        );
        assert_eq!(out, "-0042 ff 3.14 a\tb\n");
        let (out, _, _) = run_in(dir.path(), "printf '%d\\n' \"'A\"");
        assert_eq!(out, "65\n");
    }

    #[test]
    fn unquoted_at_under_an_empty_ifs_keeps_one_field_per_argument() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "f() { IFS=; set -- $@; echo $#; }; f x y");
        assert_eq!(out, "2\n");
    }

    #[test]
    fn dev_null_redirects_touch_only_the_named_stream() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, err, _) = run_in(dir.path(), "ls no-such-file 2>/dev/null; echo done");
        assert_eq!((out.as_str(), err.as_str()), ("done\n", ""));
        let (out, _, _) = run_in(dir.path(), "echo kept 3>/dev/null");
        assert_eq!(out, "kept\n");
        let (out, _, _) = run_in(dir.path(), "echo gone >/dev/null; echo shown");
        assert_eq!(out, "shown\n");
    }

    #[test]
    fn read_walks_pipes_herestrings_and_files_line_by_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "printf 'a\nb\nc\n' | while read x; do echo \"[$x]\"; done",
        );
        assert_eq!(out, "[a]\n[b]\n[c]\n");
        let (out, _, _) = run_in(
            dir.path(),
            "t=$(printf 'p\nq'); while read x; do echo \"<$x>\"; done <<< \"$t\"",
        );
        assert_eq!(out, "<p>\n<q>\n");
        std::fs::write(dir.path().join("lines.txt"), "1\n2\n").unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "while read x; do echo \"$x!\"; done < lines.txt",
        );
        assert_eq!(out, "1!\n2!\n");
    }

    #[test]
    fn exit_inside_subshells_stays_inside() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "(exit 3); echo \"after $?\"");
        assert_eq!(out, "after 3\n");
        let (out, _, _) = run_in(dir.path(), "x=$(exit 5); echo \"sub $?\"");
        assert_eq!(out, "sub 5\n");
        let (out, _, _) = run_in(dir.path(), "echo | exit 4; echo \"pipe $?\"");
        assert_eq!(out, "pipe 4\n");
    }

    #[test]
    fn parameter_operators_distinguish_unset_from_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(dir.path(), "e=; echo \"[${e-d}][${e:-d}][${u-d}]\"");
        assert_eq!(out, "[][d][d]\n");
        let (out, _, _) = run_in(dir.path(), "e=; echo \"[${e+a}][${e:+a}][${u+a}]\"");
        assert_eq!(out, "[a][][]\n");
        // The operator's word keeps its spaces, and `\}` does not close the brace.
        let (out, _, _) = run_in(dir.path(), "echo \"${z:-a b c}\"");
        assert_eq!(out, "a b c\n");
        let (out, _, _) = run_in(dir.path(), r"echo ${q:-a\}b}");
        assert_eq!(out, "a}b\n");
        let (out, _, _) = run_in(dir.path(), "set -- 4 5; echo $(( $1 + $2 )) $(( $# * 10 ))");
        assert_eq!(out, "9 20\n");
    }

    #[test]
    fn sort_keys_and_tr_squeeze() {
        let dir = tempfile::TempDir::new().unwrap();
        // Default fields are blank runs; a bare -kN runs to the line end.
        let (out, _, _) = run_in(dir.path(), "printf 'x  2\ny 10\nz 1\n' | sort -k2n");
        assert_eq!(out, "z 1\nx  2\ny 10\n");
        // Keys compare one by one.
        let (out, _, _) = run_in(dir.path(), "printf 'b 1\na 1\nc 0\n' | sort -k2,2 -k1,1");
        assert_eq!(out, "c 0\na 1\nb 1\n");
        let (out, _, _) = run_in(dir.path(), "printf '%s\\n' 1.5 -2 10 | sort -n");
        assert_eq!(out, "-2\n1.5\n10\n");
        // -s squeezes the translated set's repeats.
        let (out, _, _) = run_in(dir.path(), "echo aaabbb | tr -s ab xy");
        assert_eq!(out, "xy\n");
        let (out, _, _) = run_in(dir.path(), "echo 'a   b' | tr -s ' '");
        assert_eq!(out, "a b\n");
    }

    #[test]
    fn a_prefix_assignment_does_not_outlive_its_command() {
        let dir = tempfile::TempDir::new().unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "PATH=/nowhere:$PATH git --version >/dev/null; case \"$PATH\" in /nowhere*) echo leaked;; *) echo clean;; esac",
        );
        assert_eq!(out, "clean\n");
    }

    #[test]
    fn msys_paths_resolve_across_the_shell() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("f.txt"), "hello").unwrap();
        // The dialect reaches every path-taking surface: the applets,
        // redirections, and `source` — none may hand Windows the literal text.
        let msys = super::msys::to_msys(dir.path());
        let (out, _, status) = run_in(dir.path(), &format!("cat '{msys}/f.txt'"));
        assert_eq!((out.as_str(), status), ("hello", 0));
        let (out, _, _) = run_in(dir.path(), &format!("ls '{msys}'"));
        assert_eq!(out, "f.txt\n");
        let (out, _, _) = run_in(
            dir.path(),
            &format!("echo hi > '{msys}/out.txt'; cat '{msys}/out.txt'"),
        );
        assert_eq!(out, "hi\n");
        // `/tmp` crosses on every platform (the user's temp dir on Windows).
        let (out, _, _) = run_in(
            dir.path(),
            "echo ride > /tmp/ggs-bash-dialect.tmp; cat /tmp/ggs-bash-dialect.tmp; rm /tmp/ggs-bash-dialect.tmp",
        );
        assert_eq!(out, "ride\n");
        let script = dir.path().join("env.sh");
        std::fs::write(&script, "DIALECT=1\n").unwrap();
        let msys_script = super::msys::to_msys(&script);
        let (out, _, _) = run_in(dir.path(), &format!(". '{msys_script}'; echo $DIALECT"));
        assert_eq!(out, "1\n");
    }

    #[cfg(windows)]
    #[test]
    fn drive_roots_answer_in_the_dialect() {
        // The drive root lists through its MSYS spelling; the miss reports the
        // POSIX text with exit 2; a bare `/c` is the root and pwd answers
        // without a trailing slash.
        let (out, _, status) = run_in(std::path::Path::new("."), "ls /c/ | wc -l");
        assert_eq!(status, 0);
        assert!(out.trim().parse::<usize>().unwrap() > 0, "{out}");
        let (_, err, status) = run_in(std::path::Path::new("."), "ls /c/definitely-not-here-xyz");
        assert_eq!(status, 2);
        assert!(
            err.contains(
                "ls: cannot access '/c/definitely-not-here-xyz': No such file or directory"
            ),
            "{err}"
        );
        let (out, _, status) = run_in(std::path::Path::new("."), "cd /c && pwd");
        assert_eq!((out.trim(), status), ("/c", 0));
    }

    #[test]
    fn ls_rows_and_errors_match_gnu_shapes() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x".repeat(2049)).unwrap();
        std::fs::write(dir.path().join("tool.exe"), "z").unwrap();
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "user".to_owned());
        // File operands print one row each, no total, the size right-aligned to
        // the listing's own width and the owner/group columns GNU prints.
        let (out, _, _) = run_in(dir.path(), "ls -l a.txt tool.exe");
        let mut rows = out.lines();
        let a = rows.next().unwrap_or_default();
        assert!(
            a.starts_with(&format!("-rw-r--r-- 1 {user} 1049089 2049 ")) && a.ends_with(" a.txt"),
            "{out}"
        );
        let tool = rows.next().unwrap_or_default();
        assert!(
            tool.starts_with(&format!("-rwxr-xr-x 1 {user} 1049089    1 "))
                && tool.ends_with(" tool.exe"),
            "{out}"
        );
        // A dir operand answers with its header, `total` (2049 B is four 1-K
        // blocks) and bare names; the old timestamp prints its year.
        let a_handle = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("a.txt"))
            .unwrap();
        a_handle
            .set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            )
            .unwrap();
        // No dotfiles: the total is the two files' blocks alone (2049 B is four
        // 1-K blocks), the old timestamp prints its year, and the exe carries
        // its execute bits.
        let (out, _, _) = run_in(dir.path(), "ls -l");
        assert!(out.starts_with("total 5\n"), "{out}");
        assert!(
            out.contains(" 2023 a.txt\n") || out.contains(" 2023 a.txt\r\n"),
            "{out}"
        );
        assert!(out.ends_with(" tool.exe\n"), "{out}");
        // -a adds the dot entries, sorted ahead of the names.
        let (out, _, _) = run_in(dir.path(), "ls -a");
        let names: Vec<&str> = out.lines().collect();
        assert_eq!(names.first(), Some(&"."), "{out}");
        assert_eq!(names.get(1), Some(&".."), "{out}");
        // The miss is GNU's own line and exit code.
        let (_, err, status) = run_in(dir.path(), "ls missing-xyz");
        assert_eq!(
            (err.as_str(), status),
            (
                "ls: cannot access 'missing-xyz': No such file or directory\n",
                2
            )
        );
    }

    #[cfg(windows)]
    #[test]
    fn unknown_commands_fall_back_to_the_local_git_bash() {
        let layout = tempfile::TempDir::new().unwrap();
        let cmd = layout.path().join("cmd");
        let usr_bin = layout.path().join("usr").join("bin");
        std::fs::create_dir_all(&cmd).unwrap();
        std::fs::create_dir_all(&usr_bin).unwrap();
        std::fs::write(cmd.join("git.exe"), "").unwrap();
        std::fs::write(usr_bin.join("chroot.exe"), "").unwrap();
        let cmd_msys = super::msys::to_msys(&cmd);
        // A command neither an applet nor the PATH carries answers from the Git
        // install's usr/bin, and `which` reports Git Bash's own spelling. (`chroot`
        // is the probe — a command the applet list never grew to cover.)
        let (out, _, status) = run_in(layout.path(), &format!("PATH='{cmd_msys}' which chroot"));
        assert_eq!((out.as_str(), status), ("/usr/bin/chroot\n", 0));
        // The PATH itself still outranks the fallback.
        std::fs::write(cmd.join("probe.exe"), "").unwrap();
        let (out, _, status) = run_in(layout.path(), &format!("PATH='{cmd_msys}' which probe"));
        assert_eq!(status, 0);
        assert!(out.to_lowercase().contains("probe"), "{out}");
        // And nothing installs from nothing.
        let (_, _, status) = run_in(
            layout.path(),
            &format!("PATH='{cmd_msys}' which still-missing-xyz"),
        );
        assert_eq!(status, 1);
    }

    #[test]
    fn the_parity_batch_text_tools_match_git_bash_shapes() {
        let dir = tempfile::TempDir::new().unwrap();
        // nl — GNU's default: width 6, right-justified, tab, non-empty lines only;
        // an unnumbered line carries the blank field plus one space.
        run_in(dir.path(), "printf 'one\\n\\nfour\\n' > a.txt");
        let (out, _, status) = run_in(dir.path(), "nl a.txt");
        assert_eq!(status, 0);
        assert_eq!(out, "     1\tone\n       \n     2\tfour\n");
        let (out, _, _) = run_in(dir.path(), "nl -ba a.txt");
        assert_eq!(out, "     1\tone\n     2\t\n     3\tfour\n");
        let (out, _, _) = run_in(dir.path(), "nl -w3 -s' :: ' a.txt");
        assert_eq!(out, "  1 :: one\n       \n  2 :: four\n");
        // tac reverses the records.
        let (out, _, _) = run_in(dir.path(), "tac a.txt");
        assert_eq!(out, "four\n\none\n");
        // expr answers the arithmetic and string forms.
        let (out, _, status) = run_in(dir.path(), "expr 1 + 2 \\* 3");
        assert_eq!((out.as_str(), status), ("7\n", 0));
        let (out, _, _) = run_in(dir.path(), "expr abc : 'a\\(b\\)c'");
        assert_eq!(out, "b\n");
        assert_eq!(run_in(dir.path(), "expr length hello").0, "5\n");
        assert_eq!(run_in(dir.path(), "expr index abcdef c").0, "3\n");
        assert_eq!(run_in(dir.path(), "expr substr hello 2 3").0, "ell\n");
        let (_, _, status) = run_in(dir.path(), "expr 1 / 0");
        assert_eq!(status, 2);
        // paste — columns joined by the delimiter list, the last one repeating.
        run_in(dir.path(), "printf 'a b\\nc d\\n' > c1");
        run_in(dir.path(), "printf 'a x\\nc y\\nd z\\n' > c2");
        let (out, _, status) = run_in(dir.path(), "paste c1 c2");
        assert_eq!(status, 0);
        assert_eq!(out, "a b\ta x\nc d\tc y\n\td z\n");
        let (out, _, _) = run_in(dir.path(), "paste -sd, a.txt");
        assert_eq!(out, "one,,four\n");
        let (out, _, _) = run_in(dir.path(), "paste -d'|\\n' c1 c2");
        assert_eq!(out, "a b|a x\nc d|c y\n|d z\n");
        // join — the merge walk, -a's unpaired lines, -v's pairless view.
        run_in(dir.path(), "printf '1 one\\n2 two\\n4 four\\n' > j1");
        run_in(dir.path(), "printf '1 first\\n2 second\\n3 third\\n' > j2");
        let (out, _, status) = run_in(dir.path(), "join j1 j2");
        assert_eq!(status, 0);
        assert_eq!(out, "1 one first\n2 two second\n");
        let (out, _, _) = run_in(dir.path(), "join -a1 j1 j2");
        assert_eq!(out, "1 one first\n2 two second\n4 four\n");
        let (out, _, _) = run_in(dir.path(), "join -v 2 j1 j2");
        assert_eq!(out, "3 third\n");
        let (out, _, _) = run_in(dir.path(), "join -t, -1 1 -2 1 <(echo 1,x) <(echo 1,y)");
        assert_eq!(out, "1,x,y\n");
        // comm's three columns.
        let (out, _, _) = run_in(dir.path(), "comm c1 c2");
        assert_eq!(out, "a b\n\ta x\nc d\n\tc y\n\td z\n");
        run_in(dir.path(), "printf 's\n' > c3");
        let (out, _, status) = run_in(dir.path(), "comm -12 c3 c3");
        assert_eq!((out.as_str(), status), ("s\n", 0));
        let (out, _, _) = run_in(dir.path(), "comm -23 c1 c2");
        assert_eq!(out, "a b\nc d\n");
        // fold -s keeps the blank at the line's end.
        let (out, _, _) = run_in(dir.path(), "printf 'aaa bbb ccc\\n' | fold -w7 -s");
        assert_eq!(out, "aaa \nbbb ccc\n");
        // expand honours a stop list; unexpand only leads by default.
        let (out, _, _) = run_in(dir.path(), "printf 'a\\tb\\tc\\n' | expand -t 4,8");
        assert_eq!(out, "a   b   c\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a   b\\n' | unexpand -t 4");
        assert_eq!(out, "a\tb\n");
        let (out, _, _) = run_in(dir.path(), "printf 'ab        cd\\n' | unexpand -a -t 4,8");
        assert_eq!(out, "ab\t\t  cd\n");
        // tsort's topological order.
        let (out, _, status) = run_in(dir.path(), "printf 'a b b c\\n' | tsort");
        assert_eq!((out.as_str(), status), ("a\nb\nc\n", 0));
        let (_, _, status) = run_in(dir.path(), "printf 'a b b a\\n' | tsort");
        assert_eq!(status, 1);
        // factor, numfmt, printenv.
        let (out, _, _) = run_in(dir.path(), "factor 84");
        assert_eq!(out, "84: 2 2 3 7\n");
        let (out, _, status) = run_in(dir.path(), "numfmt --to=iec 1536");
        assert_eq!((out.as_str(), status), ("1.5K\n", 0));
        assert_eq!(run_in(dir.path(), "numfmt --to=iec-i 1536").0, "1.5Ki\n");
        assert_eq!(run_in(dir.path(), "numfmt --to=si 1536").0, "1.6K\n");
        assert_eq!(run_in(dir.path(), "numfmt --from=iec 1.5K").0, "1536\n");
        assert_eq!(run_in(dir.path(), "numfmt --to=iec 1024").0, "1.0K\n");
        // printenv answers an exported var with the value a Git Bash session sees (the
        // msys PATH form) and exits 1 for an unset one. PATH is set in the shell, not
        // read off the inherited environment: its key's spelling is the runner's choice
        // (`PATH` from a bash parent, `Path` from pwsh — 2026-10-15, the CI Windows
        // runner's spelling emptied this and failed the suite while every local,
        // bash-spawned run passed).
        let (out, _, status) =
            run_in(dir.path(), "PATH='C:\\a;C:\\b'; export PATH; printenv PATH");
        assert_eq!((out.as_str(), status), ("/c/a:/c/b\n", 0));
        let (_, _, status) = run_in(dir.path(), "printenv GGS_DEFINITELY_UNSET_VAR");
        assert_eq!(status, 1);
        // column -t aligns to the widest cell.
        let (out, _, _) = run_in(dir.path(), "printf 'a bb\\nccc d\\n' | column -t");
        assert_eq!(out, "a    bb\nccc  d\n");
        // cmp — GNU's first-difference wording.
        run_in(dir.path(), "printf 'abc' > p1");
        run_in(dir.path(), "printf 'abd' > p2");
        let (out, _, status) = run_in(dir.path(), "cmp p1 p2");
        assert_eq!((out.as_str(), status), ("‘p1’ ‘p2’ differ: byte 3, line 1\n", 1));
        assert_eq!(run_in(dir.path(), "cmp -s p1 p1").2, 0);
        let (out, _, _) = run_in(dir.path(), "cmp -l p1 p2");
        assert_eq!(out, "3 143 144\n");
        // egrep/fgrep — the deprecated spellings still answer.
        let (out, _, _) = run_in(dir.path(), "printf 'a1b\\n' | egrep 'a[0-9]b'");
        assert_eq!(out, "a1b\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a.b\\n' | fgrep 'a.b'");
        assert_eq!(out, "a.b\n");
        // shuf -e/-n and yes through a pipe.
        let (out, _, _) = run_in(dir.path(), "shuf -e a -n 1");
        assert_eq!(out, "a\n");
        let (out, _, _) = run_in(dir.path(), "yes hello | head -2");
        assert_eq!(out, "hello\nhello\n");
        // dir/vdir ride the ls planner.
        let (out, _, _) = run_in(dir.path(), "dir a.txt");
        assert_eq!(out, "a.txt\n");
        let (out, _, _) = run_in(dir.path(), "vdir a.txt");
        assert!(out.starts_with("-rw"), "{out}");
    }

    #[test]
    fn the_parity_batch_byte_viewers_match_git_bash_shapes() {
        let dir = tempfile::TempDir::new().unwrap();
        run_in(dir.path(), "printf 'ABCD' > b.bin");
        // od — GNU's default octal words (little-endian pairs, as x86 reads them),
        // -c's cells, -A d -t x1's hex line.
        let (out, _, status) = run_in(dir.path(), "od b.bin");
        assert_eq!(status, 0);
        assert_eq!(out, "0000000 041101 042103\n0000004\n");
        let (out, _, _) = run_in(dir.path(), "od -c b.bin");
        assert_eq!(out, "0000000   A   B   C   D\n0000004\n");
        let (out, _, _) = run_in(dir.path(), "od -A d -t x1 b.bin");
        assert_eq!(out, "0000000 41 42 43 44\n0000004\n");
        let (out, _, _) = run_in(dir.path(), "printf 'x\\ny\\n' | od -c | head -1");
        assert_eq!(out, "0000000   x  \\n   y  \\n\n");
        // xxd — the offset, group and ASCII column widths are GNU vim's own.
        run_in(dir.path(), "printf 'ABCD1234' > x.bin");
        let (out, _, status) = run_in(dir.path(), "xxd x.bin");
        assert_eq!(status, 0);
        assert_eq!(out, "00000000: 4142 4344 3132 3334                      ABCD1234\n");
        let (out, _, _) = run_in(dir.path(), "xxd -p x.bin");
        assert_eq!(out, "4142434431323334\n");
        let (out, _, _) = run_in(dir.path(), "xxd -g1 x.bin | head -1");
        assert_eq!(
            out,
            "00000000: 41 42 43 44 31 32 33 34                          ABCD1234\n"
        );
        let (out, _, _) = run_in(dir.path(), "printf 'hi' | xxd -p | xxd -r -p");
        assert_eq!(out, "hi");
        // cksum/sum — the POSIX CRC and BSD/SysV checksums, byte-checked
        // against a live Git Bash.
        run_in(dir.path(), "printf 'hello' > h.txt");
        let (out, _, status) = run_in(dir.path(), "cksum h.txt");
        assert_eq!((out.as_str(), status), ("3287646509 5 h.txt\n", 0));
        let (out, _, _) = run_in(dir.path(), "sum h.txt");
        assert_eq!(out, "08403     1\n");
        let (out, _, _) = run_in(dir.path(), "sum -s h.txt");
        assert_eq!(out, "532 1 h.txt\n");
        // The digest family — the sums themselves are the hashes.rs vectors.
        let (out, _, _) = run_in(dir.path(), "sha224sum h.txt");
        assert!(
            out.starts_with("ea09ae9cc6768c50fcee903ed054556e5bfc8347907f12598aa24193 *h.txt"),
            "{out}"
        );
        let (out, _, _) = run_in(dir.path(), "b2sum h.txt");
        assert!(
            out.starts_with("e4cfa39a3d37be31c59609e807970799caa68a19bfaa15135f165085e01d41a6"),
            "{out}"
        );
        // A Git Bash-written list (the `*` binary marker) verifies.
        run_in(
            dir.path(),
            "printf 'ea09ae9cc6768c50fcee903ed054556e5bfc8347907f12598aa24193 *h.txt\\n' > list.sha",
        );
        let (out, _, status) = run_in(dir.path(), "sha224sum -c list.sha");
        assert_eq!((out.as_str(), status), ("h.txt: OK\n", 0));
        // base32.
        let (out, _, _) = run_in(dir.path(), "printf 'hi' | base32");
        assert_eq!(out, "NBUQ====\n");
        let (out, _, _) = run_in(dir.path(), "printf 'NBUQ====' | base32 -d");
        assert_eq!(out, "hi");
        // zcat rides the gzip inflater.
        let (out, _, status) = run_in(dir.path(), "gzip -c h.txt | zcat");
        assert_eq!((out.as_str(), status), ("hello", 0));
        // iconv — the UTF-16/UTF-8 crossing with BOM handling.
        let (out, _, status) = run_in(
            dir.path(),
            "printf 'caf\\xc3\\xa9' | iconv -f utf-8 -t utf-16le | od -An -t x1",
        );
        assert_eq!(status, 0);
        assert_eq!(out.split_whitespace().collect::<String>(), "630061006600e900");
        let (out, _, _) = run_in(
            dir.path(),
            "printf '\\xff\\xfeh\\x00i\\x00' | iconv -f utf-16 -t utf-8",
        );
        assert_eq!(out, "hi");
        let (_, err, status) = run_in(dir.path(), "printf 'a\\x80b' | iconv -f ascii -t utf-8");
        assert_eq!(status, 1);
        assert!(err.contains("illegal input sequence"), "{err}");
        // cp936/GBK crosses through Win32's own converter now — a Windows answer; the
        // non-Windows codepage stub refuses the conversion.
        #[cfg(windows)]
        {
            let (out, _, status) = run_in(dir.path(), "iconv -f utf-8 -t cp936 h.txt");
            assert_eq!(status, 0);
            assert_eq!(out, "hello");
        }
        // The dos2unix family.
        run_in(dir.path(), "printf 'a\\r\\nb\\n' > crlf.txt");
        let (_, _, status) = run_in(dir.path(), "dos2unix crlf.txt");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read(dir.path().join("crlf.txt")).unwrap(),
            b"a\nb\n"
        );
        run_in(dir.path(), "printf 'a\\r\\nb\\n' > lf.txt");
        run_in(dir.path(), "unix2dos lf.txt");
        assert_eq!(
            std::fs::read(dir.path().join("lf.txt")).unwrap(),
            b"a\r\nb\r\n"
        );
    }

    #[test]
    fn the_parity_batch_file_tools_operate() {
        let dir = tempfile::TempDir::new().unwrap();
        // stat -c's tokens and the default shape's columns.
        run_in(dir.path(), "printf '12345678' > t.bin");
        let (out, _, status) = run_in(dir.path(), "stat -c '%s|%F|%a|%n' t.bin");
        assert_eq!((out.as_str(), status), ("8|regular file|644|t.bin\n", 0));
        let (out, _, _) = run_in(dir.path(), "stat -c '%A|%h' t.bin");
        assert!(out.starts_with("-rw-r--r--|1"), "{out}");
        let (out, _, _) = run_in(dir.path(), "stat t.bin");
        assert!(out.contains("  File: t.bin"), "{out}");
        assert!(out.contains("  Size: 8"), "{out}");
        assert!(out.contains("Access: (0644/-rw-r--r--)"), "{out}");
        assert!(out.contains("Modify: 20"), "{out}");
        // file's heuristics — text, scripts.
        run_in(dir.path(), "printf '#!/bin/sh\\necho hi\\n' > s.sh");
        let (out, _, status) = run_in(dir.path(), "file s.sh");
        assert_eq!(
            (out.as_str(), status),
            ("s.sh: POSIX shell script, ASCII text executable\n", 0)
        );
        let (out, _, _) = run_in(dir.path(), "file t.bin");
        assert_eq!(out, "t.bin: ASCII text, with no line terminators\n");
        // truncate sets, grows and shrinks.
        let (_, _, status) = run_in(dir.path(), "truncate -s 4 t.bin");
        assert_eq!(status, 0);
        assert_eq!(std::fs::read(dir.path().join("t.bin")).unwrap(), b"1234");
        run_in(dir.path(), "truncate -s +4 t.bin");
        assert_eq!(
            std::fs::read(dir.path().join("t.bin")).unwrap(),
            b"1234\x00\x00\x00\x00"
        );
        // mktemp fills its X-run and answers in the MSYS dialect.
        let (out, _, status) = run_in(dir.path(), "mktemp");
        assert_eq!(status, 0);
        let made = shell_in(dir.path()).resolve_working_path(out.trim());
        assert!(made.is_file(), "{out}");
        assert!(!out.trim().contains('X'), "{out}");
        let (out, _, _) = run_in(dir.path(), "mktemp -d run.XXXXXX");
        assert!(
            shell_in(dir.path())
                .resolve_working_path(out.trim())
                .is_dir()
        );
        // link/unlink — the hard link pair.
        run_in(dir.path(), "printf 'data' > src.txt");
        let (_, _, status) = run_in(dir.path(), "link src.txt hard.txt");
        assert_eq!(status, 0);
        assert!(dir.path().join("hard.txt").is_file());
        let (_, _, status) = run_in(dir.path(), "unlink hard.txt");
        assert_eq!(status, 0);
        assert!(!dir.path().join("hard.txt").exists());
        // install — copies and -d's directories.
        let (_, _, status) = run_in(dir.path(), "install -d sub/inner");
        assert_eq!(status, 0);
        assert!(dir.path().join("sub/inner").is_dir());
        let (_, _, status) = run_in(dir.path(), "install src.txt sub/copied.txt");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read(dir.path().join("sub/copied.txt")).unwrap(),
            b"data"
        );
        // dd — the record counts and the stats line read on stderr.
        run_in(dir.path(), "printf 'ABCDEFGH' | dd bs=2 count=3 2>dd.err");
        let (out, _, status) = run_in(dir.path(), "cat dd.err");
        assert_eq!(status, 0);
        assert!(out.starts_with("3+0 records in\n3+0 records out\n"), "{out}");
        assert!(out.contains("6 bytes copied"), "{out}");
        // split — the GNU suffix ladder.
        run_in(dir.path(), "seq 1 5 > nums");
        let (_, _, status) = run_in(dir.path(), "split -l2 nums part_");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("part_aa")).unwrap(),
            "1\n2\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("part_ac")).unwrap(),
            "5\n"
        );
        // shred removes with -u.
        run_in(dir.path(), "printf 'secret' > gone.txt");
        run_in(dir.path(), "shred -u gone.txt");
        assert!(!dir.path().join("gone.txt").exists());
        // dircolors emits the eval-able pair.
        let (out, _, status) = run_in(dir.path(), "dircolors -b");
        assert_eq!(status, 0);
        assert!(out.starts_with("LS_COLORS='"), "{out}");
        assert!(out.ends_with("';\nexport LS_COLORS\n"), "{out}");
        // nohup/nice/stdbuf pass the command through.
        let (out, _, status) = run_in(dir.path(), "nice echo nice-ok");
        assert_eq!((out.as_str(), status), ("nice-ok\n", 0));
        let (out, _, _) = run_in(dir.path(), "stdbuf -oL echo stdbuf-ok");
        assert_eq!(out, "stdbuf-ok\n");
        let (out, _, status) = run_in(dir.path(), "nohup echo nohup-ok");
        assert_eq!((out.as_str(), status), ("nohup-ok\n", 0));
        // tput's capabilities.
        let (out, _, _) = run_in(dir.path(), "tput setaf 1 | od -An -c | tr -d ' '");
        assert!(out.contains("033[31m"), "{out}");
        let (_, err, status) = run_in(dir.path(), "tput not-a-capability");
        assert_eq!(status, 2);
        assert!(err.contains("unknown terminfo capability"), "{err}");
        // chown refuses the way Git Bash does.
        let (_, err, status) = run_in(dir.path(), "chown user src.txt");
        assert_eq!(status, 1);
        assert_eq!(err, "chown: invalid user: ‘user’\n");
    }

    #[test]
    fn bash_language_syntax_and_expansion_parity() {
        let dir = tempfile::TempDir::new().unwrap();
        // $'...' ANSI-C quoting
        let (out, _, status) = run_in(dir.path(), r"printf '%s' $'a\tb\x41\u0042\'c'");
        assert_eq!((out.as_str(), status), ("a\tbAB'c", 0));
        // base#num arithmetic
        let (out, _, _) = run_in(dir.path(), "echo $((16#ff + 2#1010 + 8#10))");
        assert_eq!(out, "273\n");
        // |&, &>>, >| with noclobber, 2>&-
        let (out, _, _) = run_in(dir.path(), "(echo out; echo err >&2) |& grep -c e");
        assert_eq!(out.trim(), "1");
        let (out, _, _) = run_in(
            dir.path(),
            "echo first > nc.txt; set -C; echo second > nc.txt 2>/dev/null; echo rc=$?; echo over >| nc.txt; cat nc.txt",
        );
        assert_eq!(out, "rc=1\nover\n");
        let (out, _, _) = run_in(
            dir.path(),
            "echo a > both.txt; (echo b; echo c >&2) &>> both.txt; cat both.txt",
        );
        assert_eq!(out, "a\nb\nc\n");
        // set -o pipefail & PIPESTATUS
        let (out, _, status) = run_in(dir.path(), "set -o pipefail; false | true");
        assert_eq!((out.as_str(), status), ("", 1));
        let (out, _, _) = run_in(
            dir.path(),
            "(exit 3) | true | (exit 7); echo ${PIPESTATUS[0]} ${PIPESTATUS[1]} ${PIPESTATUS[2]}",
        );
        assert_eq!(out, "3 0 7\n");
        // set -u (nounset) & ${var:?msg}
        let (_, err, status) = run_in(dir.path(), "set -u; echo $UNSET_VAR_XYZ");
        assert_ne!(status, 0);
        assert!(err.contains("unbound variable"), "{err}");
        let (_, err, status) = run_in(dir.path(), "echo ${MISSING_XYZ:?custom error}");
        assert_ne!(status, 0);
        assert!(err.contains("custom error"), "{err}");
        // ${!prefix*} / ${!prefix@} and ${var@Q/U/u/L/A/a} — any ambient variable the
        // prefix would honestly match is unset first (the CI's backend step exports
        // GGS_PERF_FILES, and the Windows job is the one that runs this suite).
        let (out, _, _) = run_in(
            dir.path(),
            "unset ${!GGS_P@}; GGS_P1=1; GGS_P2=2; echo ${!GGS_P*}; s='hi world'; echo \"${s@U}|${s@u}|${s@L}|${s@Q}\"",
        );
        assert_eq!(out, "GGS_P1 GGS_P2\nHI WORLD|Hi world|hi world|'hi world'\n");
        // function name { ... } without () & implicit for x; do over "$@"
        let (out, _, _) = run_in(
            dir.path(),
            "function collect { for x; do echo \"[$x]\"; done; }; collect 'a b' c",
        );
        assert_eq!(out, "[a b]\n[c]\n");
        // [[ =~ ]] + BASH_REMATCH, [[ -v var ]], nocasematch
        let (out, _, _) = run_in(
            dir.path(),
            r"if [[ 'ver-12.34' =~ ver-([0-9]+)\.([0-9]+) ]]; then echo ${BASH_REMATCH[0]}:${BASH_REMATCH[1]}:${BASH_REMATCH[2]}; fi",
        );
        assert_eq!(out, "ver-12.34:12:34\n");
        let (out, _, _) = run_in(
            dir.path(),
            "shopt -s nocasematch; [[ HELLO == hel* ]] && echo yes; case FOO in foo) echo c;; esac",
        );
        assert_eq!(out, "yes\nc\n");
        let (out, _, _) = run_in(
            dir.path(),
            "set_var=; [[ -v set_var ]] && echo set; [[ -v no_such_xyz ]] || echo unset",
        );
        assert_eq!(out, "set\nunset\n");
        // shopt -s globstar nullglob dotglob
        std::fs::create_dir_all(dir.path().join("g/sub")).unwrap();
        std::fs::write(dir.path().join("g/a.rs"), "").unwrap();
        std::fs::write(dir.path().join("g/sub/b.rs"), "").unwrap();
        let (out, _, _) = run_in(dir.path(), "shopt -s globstar; echo g/**/*.rs");
        assert_eq!(out, "g/a.rs g/sub/b.rs\n");
        let (out, _, _) = run_in(dir.path(), "shopt -s nullglob; echo *.nonexistent_xyz");
        assert_eq!(out, "\n");
        // ERR trap & special variables
        let (out, _, _) = run_in(
            dir.path(),
            "trap 'echo trapped' ERR; false; echo ${BASH_VERSINFO[0]} ${#RANDOM} $SECONDS",
        );
        assert!(out.starts_with("trapped\n5 "), "{out}");
    }

    #[test]
    fn bash_builtins_and_ps1_parity() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        // pushd / popd / dirs
        let (out, _, status) = run_in(dir.path(), "pushd sub >/dev/null; basename $(pwd); popd >/dev/null; dirs -c");
        assert_eq!((out.as_str(), status), ("sub\n", 0));
        // getopts
        let (out, _, _) = run_in(
            dir.path(),
            "f() { OPTIND=1; while getopts ':ab:' opt; do echo \"$opt:$OPTARG\"; done; }; f -a -b val",
        );
        assert_eq!(out, "a:\nb:val\n");
        // readonly & declare -i/-l/-u/-p
        let (out, err, _) = run_in(
            dir.path(),
            "readonly RO=1; RO=2; declare -i n=2+3; declare -l lo=AbC; declare -u hi=AbC; echo $RO $n $lo $hi",
        );
        assert_eq!(out, "1 5 abc ABC\n");
        assert!(err.contains("readonly variable"), "{err}");
        // printf -v, %q, * width; echo -ne; type -t
        let (out, _, _) = run_in(
            dir.path(),
            "printf -v pv '%*s|%q' 5 hi 'a b'; echo -ne \"$pv\\n\"; type -t cd grep if",
        );
        assert_eq!(out, "   hi|'a b'\nbuiltin\nfile\nkeyword\n");
        // source with positional args & read -n/-d
        std::fs::write(dir.path().join("sargs.sh"), "echo sourced:$1:$2\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "source sargs.sh x y");
        assert_eq!(out, "sourced:x:y\n");
        let (out, _, _) = run_in(dir.path(), "printf 'abcdef' | { read -n 3 v; echo $v; }");
        assert_eq!(out, "abc\n");
        // umask, builtin, exec redirect
        let (out, _, _) = run_in(dir.path(), "umask 027; umask; umask -S");
        assert_eq!(out, "0027\nu=rwx,g=rx,o=\n");
        let (out, _, _) = run_in(dir.path(), "echo() { :; }; builtin echo real");
        assert_eq!(out, "real\n");
        let (_, _, status) = run_in(dir.path(), "exec > redirected.txt; echo persisted");
        assert_eq!(status, 0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("redirected.txt")).unwrap(),
            "persisted\n"
        );
        // PS1 expansion escapes
        let mut shell = shell_in(dir.path());
        shell.set_var("USERNAME", "dev");
        shell.set_var("COMPUTERNAME", "host.local");
        shell.set_var("PS1", r"\u@\h(\H) \W \s \v \$ ");
        let rendered = prompt(&shell);
        assert!(rendered.starts_with("dev@host(host.local) "), "{rendered}");
        assert!(rendered.ends_with(" ggs-bash 5.2 $ "), "{rendered}");
    }

    #[test]
    fn coreutils_and_awk_parity_upgrades() {
        let dir = tempfile::TempDir::new().unwrap();
        // rev & strings
        let (out, _, _) = run_in(dir.path(), "printf 'abc\n123\n' | rev");
        assert_eq!(out, "cba\n321\n");
        std::fs::write(dir.path().join("bin.dat"), b"\x00hi\x00hello\x00\x01world!\x00").unwrap();
        let (out, _, _) = run_in(dir.path(), "strings -n 5 bin.dat");
        assert_eq!(out, "hello\nworld!\n");
        // tr -c and POSIX classes
        let (out, _, _) = run_in(dir.path(), "printf 'Hello 123!' | tr '[:lower:]' '[:upper:]'");
        assert_eq!(out, "HELLO 123!");
        let (out, _, _) = run_in(dir.path(), "printf 'a1b2c3' | tr -cd '[:digit:]'");
        assert_eq!(out, "123");
        // grep -e (multiple), -m, -L, -x, --exclude-dir
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\nc\n' | grep -e a -e c");
        assert_eq!(out, "a\nc\n");
        let (out, _, _) = run_in(dir.path(), "printf 'x\nx\nx\n' | grep -m 2 x");
        assert_eq!(out, "x\nx\n");
        let (out, _, _) = run_in(dir.path(), "printf 'ab\nabc\n' | grep -x ab");
        assert_eq!(out, "ab\n");
        std::fs::write(dir.path().join("m1.txt"), "hit\n").unwrap();
        std::fs::write(dir.path().join("m2.txt"), "miss\n").unwrap();
        let (out, _, _) = run_in(dir.path(), "grep -L hit m1.txt m2.txt");
        assert_eq!(out, "m2.txt\n");
        // find -iname, -empty, -size, -prune, -print0
        std::fs::create_dir_all(dir.path().join("skip")).unwrap();
        std::fs::write(dir.path().join("skip/s.txt"), "x").unwrap();
        std::fs::write(dir.path().join("BIG.TXT"), "x".repeat(20)).unwrap();
        std::fs::write(dir.path().join("empty.txt"), "").unwrap();
        let (out, _, _) = run_in(dir.path(), "find . -iname 'big.txt'");
        assert_eq!(out, "./BIG.TXT\n");
        let (out, _, _) = run_in(dir.path(), "find . -type f -empty");
        assert_eq!(out, "./empty.txt\n");
        let (out, _, _) = run_in(dir.path(), "find . -type f -size +10c -name 'BIG*'");
        assert_eq!(out, "./BIG.TXT\n");
        let (out, _, _) = run_in(dir.path(), "find . -name skip -prune -o -name 's.txt' -print");
        assert_eq!(out, "./skip\n");
        // ls -S, -p, -R, --color=never
        let (out, _, _) = run_in(dir.path(), "ls -p --color=never skip");
        assert_eq!(out, "s.txt\n");
        let (out, _, _) = run_in(dir.path(), "ls -S BIG.TXT empty.txt");
        assert_eq!(out, "BIG.TXT\nempty.txt\n");
        // diff -i, -w, -B, -r
        std::fs::write(dir.path().join("d1.txt"), "Hello  World\n\n").unwrap();
        std::fs::write(dir.path().join("d2.txt"), "hello world\n").unwrap();
        let (_, _, status) = run_in(dir.path(), "diff -iwB d1.txt d2.txt");
        assert_eq!(status, 0);
        // uniq -i, -D
        let (out, _, _) = run_in(dir.path(), "printf 'a\nA\nb\n' | uniq -i");
        assert_eq!(out, "a\nb\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a\na\nb\n' | uniq -D");
        assert_eq!(out, "a\na\n");
        // sort -V, -h, -c
        let (out, _, _) = run_in(dir.path(), "printf 'v10\nv2\nv1\n' | sort -V");
        assert_eq!(out, "v1\nv2\nv10\n");
        let (out, _, _) = run_in(dir.path(), "printf '2K\n500\n1M\n' | sort -h");
        assert_eq!(out, "500\n2K\n1M\n");
        let (_, _, status) = run_in(dir.path(), "printf '1\n2\n3\n' | sort -nc");
        assert_eq!(status, 0);
        let (_, _, status) = run_in(dir.path(), "printf '2\n1\n' | sort -nc");
        assert_eq!(status, 1);
        // sed =, !, s///2, h/g/x, a\
        let (out, _, _) = run_in(dir.path(), "printf 'a a a\n' | sed 's/a/X/2'");
        assert_eq!(out, "a X a\n");
        let (out, _, _) = run_in(dir.path(), "printf 'x\ny\n' | sed -n '1!p'");
        assert_eq!(out, "y\n");
        let (out, _, _) = run_in(dir.path(), "printf 'one\ntwo\n' | sed -n '1h;2{x;p;x;p}'");
        assert_eq!(out, "one\ntwo\n");
        let (out, _, _) = run_in(dir.path(), "printf 'a\nb\n' | sed '1a\\\nmid'");
        assert_eq!(out, "a\nmid\nb\n");
        // date -u -d, head -n -1, wc -L/-m, cut --output-delimiter, env -i, basename -a -s, cygpath -p, ln hard link
        let (out, _, status) = run_in(dir.path(), "date -u -d '2025-01-15T00:00:00Z' +%F");
        assert_eq!((out.as_str(), status), ("2025-01-15\n", 0));
        let (out, _, _) = run_in(dir.path(), "printf '1\n2\n3\n' | head -n -1");
        assert_eq!(out, "1\n2\n");
        let (out, _, _) = run_in(dir.path(), "printf 'hi\nhello\n' | wc -L");
        assert_eq!(out.trim(), "5");
        let (out, _, _) = run_in(dir.path(), "printf 'a:b:c\n' | cut -d: -f1,3 --output-delimiter='|'");
        assert_eq!(out, "a|c\n");
        let (out, _, _) = run_in(dir.path(), "env -i ONLY=1");
        assert_eq!(out, "ONLY=1\n");
        let (out, _, _) = run_in(dir.path(), "basename -a -s .rs a/x.rs b/y.rs");
        assert_eq!(out, "x\ny\n");
        let (out, _, _) = run_in(dir.path(), "cygpath -wp /c/a:/d/b");
        assert_eq!(out, "C:\\a;D:\\b\n");
        let (_, _, status) = run_in(dir.path(), "ln BIG.TXT hardlink.txt");
        assert_eq!(status, 0);
        assert!(dir.path().join("hardlink.txt").exists());
        let (out, _, status) = run_in(dir.path(), "sleep 0s && timeout 5s echo ok");
        assert_eq!((out.as_str(), status), ("ok\n", 0));
        // awk independent FNR across files + math builtins
        std::fs::write(dir.path().join("f1.awk"), "a\nb\n").unwrap();
        std::fs::write(dir.path().join("f2.awk"), "c\n").unwrap();
        let (out, _, _) = run_in(
            dir.path(),
            "awk '{ print NR, FNR, $1 }' f1.awk f2.awk",
        );
        assert_eq!(out, "1 1 a\n2 2 b\n3 1 c\n");
        let (out, _, _) = run_in(dir.path(), "awk 'BEGIN { print int(exp(0)), int(cos(0)) }'");
        assert_eq!(out, "1 1\n");
    }
}
