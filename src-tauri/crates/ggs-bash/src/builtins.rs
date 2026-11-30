//! The shell builtins — the commands that need the shell's own state (`cd`, `export`,
//! `return`) or must run in-process to mean anything (`eval`, `source`). Everything
//! else an interactive user types is either an applet (`applets.rs`) or an external
//! program. [`run_builtin`] answers `None` for names it does not own, which is how the
//! dispatcher falls through.

use std::path::Path;

use super::exec::{ExecError, ExecResult, Io, Shell};
use super::parse;

/// The names [`run_builtin`] answers — `type` and `command -v` test membership without
/// executing anything (a probe run of `set` would print the whole environment).
pub const BUILTIN_NAMES: &[&str] = &[
    ":",
    "true",
    "false",
    "echo",
    "printf",
    "cd",
    "pwd",
    "pushd",
    "popd",
    "dirs",
    "export",
    "readonly",
    "unset",
    "set",
    "shopt",
    "shift",
    "exit",
    "return",
    "break",
    "continue",
    "type",
    "alias",
    "unalias",
    "local",
    "read",
    "getopts",
    "source",
    ".",
    "eval",
    "exec",
    "builtin",
    "test",
    "[",
    "command",
    "wait",
    "history",
    "hash",
    "umask",
    "ulimit",
    "times",
    "help",
    "bash",
    "sh",
    "trap",
    "declare",
    "typeset",
    "mapfile",
    "readarray",
    "((",
    "let",
    "jobs",
    "fg",
    "bg",
    "disown",
    "kill",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

/// Run `name` as a builtin, if it is one.
pub fn run_builtin(shell: &mut Shell, io: &Io, name: &str, args: &[String]) -> Option<ExecResult> {
    let result = match name {
        ":" => Ok(0),
        "true" => Ok(0),
        "false" => Ok(1),
        "echo" => echo(shell, io, args),
        "printf" => printf(shell, io, args),
        "cd" => cd(shell, io, args),
        "pwd" => pwd_command(shell, io, args),
        "pushd" => pushd(shell, io, args),
        "popd" => popd(shell, io, args),
        "dirs" => dirs_command(shell, io, args),
        "history" => history_command(shell, io, args),
        "export" => export(shell, io, args),
        "readonly" => readonly_command(shell, io, args),
        "unset" => unset(shell, io, args),
        "set" => set(shell, io, args),
        "shopt" => shopt_command(shell, io, args),
        "shift" => shift(shell, args),
        "exit" => Err(ExecError::Exit(
            args.first()
                .and_then(|n| n.parse().ok())
                .unwrap_or(shell.status),
        )),
        "return" => Err(ExecError::Return(
            args.first()
                .and_then(|n| n.parse().ok())
                .unwrap_or(shell.status),
        )),
        "break" => Err(ExecError::Break(loop_levels(args))),
        "continue" => Err(ExecError::Continue(loop_levels(args))),
        "trap" => trap(shell, io, args),
        "declare" | "typeset" => declare(shell, io, args),
        "((" => Ok(match args.first().and_then(|v| v.parse::<i64>().ok()) {
            Some(0) | None => 1,
            Some(_) => 0,
        }),
        "let" => let_command(shell, io, args),
        "jobs" => jobs_command(shell, io, args),
        "fg" => fg_command(shell, io, args),
        "bg" => bg_command(shell, io, args),
        "disown" => disown_command(shell, args),
        "kill" => kill_command(shell, io, args),
        "mapfile" | "readarray" => mapfile(shell, io, args),
        "type" => type_of(shell, io, args),
        "alias" => alias(shell, io, args),
        "unalias" => unalias(shell, args),
        "local" => local(shell, io, args),
        "read" => read(shell, io, args),
        "getopts" => getopts_command(shell, io, args),
        "source" | "." => source(shell, io, args),
        "eval" => eval(shell, io, args),
        "exec" => exec_builtin(shell, io, args),
        "builtin" => builtin_command(shell, io, args),
        "test" => test_command(shell, io, args, false),
        "[" => {
            let mut words = args.to_vec();
            if words.last().map(String::as_str) == Some("]") {
                words.pop();
            }
            test_command(shell, io, &words, false)
        }
        "command" => command(shell, io, args),
        "wait" => wait_command(shell, io, args),
        "hash" => hash_command(shell, io, args),
        "umask" => umask_command(shell, io, args),
        "ulimit" => ulimit_command(io, args),
        "times" => {
            io.out_str("0m0.000s 0m0.000s\n0m0.000s 0m0.000s\n");
            Ok(0)
        }
        "help" => {
            let mut names: Vec<&str> = BUILTIN_NAMES.to_vec();
            names.sort();
            io.out_str(&format!("ggs-bash builtins: {}\n", names.join(" ")));
            Ok(0)
        }
        "bash" | "sh" => Ok(super::run_nested(shell, io, name, args)),
        _ => return None,
    };
    Some(result)
}

/* ---------- Output builtins ---------- */

/// `declare` / `typeset`: `-a` arrays, `-A` associative, `-x` export, `-r` readonly,
/// `-i` integer, `-l` lowercase, `-u` uppercase, `-p` print, `-f`/`-F` functions.
fn declare(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut array = false;
    let mut assoc = false;
    let mut export = false;
    let mut readonly = false;
    let mut integer = false;
    let mut lower = false;
    let mut upper = false;
    let mut print_mode = false;
    let mut func_names_only = false;
    let mut func_mode = false;
    let mut names: Vec<&String> = Vec::new();
    for arg in args {
        if arg == "--" {
            continue;
        }
        if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) {
            for flag in flags.chars() {
                match flag {
                    'a' => array = true,
                    'A' => assoc = true,
                    'x' => export = true,
                    'r' => readonly = true,
                    'i' => integer = true,
                    'l' => {
                        lower = true;
                        upper = false;
                    }
                    'u' => {
                        upper = true;
                        lower = false;
                    }
                    'p' => print_mode = true,
                    'f' => func_mode = true,
                    'F' => func_names_only = true,
                    _ => {}
                }
            }
        } else {
            names.push(arg);
        }
    }
    if func_names_only || func_mode {
        let mut fn_names: Vec<&String> = shell.funcs.keys().collect();
        fn_names.sort();
        if names.is_empty() {
            for name in fn_names {
                if func_names_only {
                    io.out_str(&format!("declare -f {name}\n"));
                } else {
                    io.out_str(&format!("{name} () \n{{ \n    ...\n}}\n"));
                }
            }
            return Ok(0);
        }
        let mut status = 0;
        for wanted in names {
            if shell.funcs.contains_key(wanted) {
                io.out_str(&format!("declare -f {wanted}\n"));
            } else {
                status = 1;
            }
        }
        return Ok(status);
    }
    if print_mode {
        let print_one = |shell: &Shell, name: &str| -> Option<String> {
            if let Some(items) = shell.arrays.get(name) {
                let body: Vec<String> = items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!("[{i}]=\"{v}\""))
                    .collect();
                return Some(format!("declare -a {name}=({})\n", body.join(" ")));
            }
            if let Some(entries) = shell.assoc.get(name) {
                let body: Vec<String> = entries
                    .iter()
                    .map(|(k, v)| format!("[{k}]=\"{v}\""))
                    .collect();
                return Some(format!("declare -A {name}=({})\n", body.join(" ")));
            }
            let var = shell.vars.get(name)?;
            let mut attrs = String::new();
            if shell.int_vars.contains(name) {
                attrs.push('i');
            }
            if shell.lower_vars.contains(name) {
                attrs.push('l');
            }
            if shell.upper_vars.contains(name) {
                attrs.push('u');
            }
            if shell.readonly_vars.contains(name) {
                attrs.push('r');
            }
            if var.exported {
                attrs.push('x');
            }
            let flag_str = if attrs.is_empty() {
                "--".to_owned()
            } else {
                format!("-{attrs}")
            };
            Some(format!("declare {flag_str} {name}=\"{}\"\n", var.value))
        };
        if names.is_empty() {
            for name in shell.vars.keys() {
                if let Some(line) = print_one(shell, name) {
                    io.out_str(&line);
                }
            }
            for name in shell.arrays.keys() {
                if let Some(line) = print_one(shell, name) {
                    io.out_str(&line);
                }
            }
            for name in shell.assoc.keys() {
                if let Some(line) = print_one(shell, name) {
                    io.out_str(&line);
                }
            }
            return Ok(0);
        }
        let mut status = 0;
        for name in names {
            match print_one(shell, name) {
                Some(line) => io.out_str(&line),
                None => {
                    io.err_str(&format!("ggs-bash: declare: {name}: not found\n"));
                    status = 1;
                }
            }
        }
        return Ok(status);
    }
    let mut status = 0;
    for arg in names {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        if value.is_some() && shell.readonly_vars.contains(name) {
            io.err_str(&format!("ggs-bash: {name}: readonly variable\n"));
            status = 1;
            continue;
        }
        if integer {
            shell.int_vars.insert(name.to_owned());
        }
        if lower {
            shell.lower_vars.insert(name.to_owned());
            shell.upper_vars.remove(name);
        }
        if upper {
            shell.upper_vars.insert(name.to_owned());
            shell.lower_vars.remove(name);
        }
        match value {
            Some(list) if assoc && list.starts_with('(') && list.ends_with(')') => {
                shell.vars.remove(name);
                shell.arrays.remove(name);
                shell.assoc.insert(name.to_owned(), Vec::new());
                for item in list[1..list.len() - 1].split_whitespace() {
                    if let Some((key, text)) =
                        item.strip_prefix('[').and_then(|r| r.split_once("]="))
                    {
                        shell.assoc_set(name, key, text.to_owned(), false);
                    }
                }
            }
            None if assoc => {
                shell.vars.remove(name);
                shell.arrays.remove(name);
                shell.assoc.entry(name.to_owned()).or_default();
            }
            Some(list) if list.starts_with('(') && list.ends_with(')') => {
                let items = list[1..list.len() - 1]
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                shell.vars.remove(name);
                shell.arrays.insert(name.to_owned(), items);
            }
            Some(text) if array => {
                shell.vars.remove(name);
                shell.arrays.insert(name.to_owned(), vec![text.to_owned()]);
            }
            Some(text) => {
                let val = if integer || shell.int_vars.contains(name) {
                    super::expand::eval_arith(shell, text, io)
                        .unwrap_or(0)
                        .to_string()
                } else {
                    text.to_owned()
                };
                shell.set_var(name, &val);
            }
            None if array => {
                shell.arrays.entry(name.to_owned()).or_default();
            }
            None => {}
        }
        if export {
            if let Some(text) = shell.get_var(name) {
                shell.export_var(name, Some(&text));
            } else {
                shell.export_var(name, Some(""));
            }
        }
        if readonly {
            shell.readonly_vars.insert(name.to_owned());
        }
    }
    Ok(status)
}

/// `mapfile [-t] [name]` / `readarray`: stdin's lines into an array (`MAPFILE` by default).
fn mapfile(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut trim = false;
    let mut name = "MAPFILE".to_owned();
    for arg in args {
        match arg.as_str() {
            "-t" => trim = true,
            flag if flag.starts_with('-') => {}
            other => name = other.to_owned(),
        }
    }
    let text = io.clone().read_all_stdin();
    let items: Vec<String> = text
        .split_inclusive('\n')
        .map(|line| {
            if trim {
                line.trim_end_matches(['\n', '\r']).to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect();
    shell.vars.remove(&name);
    shell.arrays.insert(name, items);
    Ok(0)
}

/// `let expr…`: each argument an arithmetic expression; the status is that of the last
/// (0 when it is nonzero, as in bash).
fn let_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut last = 0;
    for arg in args {
        match super::expand::eval_arith(shell, arg, io) {
            Ok(value) => last = value,
            Err(error) => {
                if let Some(message) = error.message() {
                    io.err_str(&format!("let: {message}\n"));
                }
                return Ok(1);
            }
        }
    }
    Ok(i32::from(last == 0))
}

/// `%n`, `n` or nothing (the newest job) → a job id.
fn job_id(shell: &Shell, spec: Option<&String>) -> Option<usize> {
    let table = shell.jobs.lock().unwrap();
    match spec {
        None => table.list.last().map(|j| j.id),
        Some(text) => {
            let n: usize = text.trim_start_matches('%').parse().ok()?;
            table.list.iter().find(|j| j.id == n).map(|j| j.id)
        }
    }
}

/// Wait for one job and take it out of the table; its exit status.
fn join_job(shell: &Shell, id: usize) -> Option<i32> {
    let (handle, status) = {
        let mut table = shell.jobs.lock().unwrap();
        let at = table.list.iter().position(|j| j.id == id)?;
        let job = &mut table.list[at];
        (job.handle.take(), job.status.clone())
    };
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    let code = (*status.lock().unwrap()).unwrap_or(0);
    shell.jobs.lock().unwrap().list.retain(|j| j.id != id);
    Some(code)
}

fn wait_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if args.is_empty() {
        let ids: Vec<usize> = shell
            .jobs
            .lock()
            .unwrap()
            .list
            .iter()
            .map(|j| j.id)
            .collect();
        for id in ids {
            join_job(shell, id);
        }
        return Ok(0);
    }
    let mut status = 0;
    for spec in args {
        match job_id(shell, Some(spec)).and_then(|id| join_job(shell, id)) {
            Some(code) => status = code,
            None => {
                io.err_str(&format!("wait: {spec}: no such job\n"));
                status = 127;
            }
        }
    }
    Ok(status)
}

fn jobs_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let pids_only = args.iter().any(|a| a == "-p");
    let mut table = shell.jobs.lock().unwrap();
    let newest = table.list.last().map(|j| j.id);
    let mut finished = Vec::new();
    for job in &table.list {
        let state = match *job.status.lock().unwrap() {
            None => "Running".to_owned(),
            Some(0) => "Done".to_owned(),
            Some(code) => format!("Exit {code}"),
        };
        if pids_only {
            io.out_str(&format!("{}\n", job.id));
        } else {
            let mark = if Some(job.id) == newest { '+' } else { '-' };
            io.out_str(&format!("[{}]{mark}  {state:<24}{}\n", job.id, job.text));
        }
        if job.status.lock().unwrap().is_some() {
            finished.push(job.id);
        }
    }
    table.list.retain(|j| !finished.contains(&j.id));
    Ok(0)
}

fn fg_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let Some(id) = job_id(shell, args.first()) else {
        io.err_str("fg: no such job\n");
        return Ok(1);
    };
    if let Some(job) = shell.jobs.lock().unwrap().list.iter().find(|j| j.id == id) {
        io.out_str(&format!("{}\n", job.text.trim_end_matches(" &")));
    }
    Ok(join_job(shell, id).unwrap_or(1))
}

fn bg_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    match job_id(shell, args.first()) {
        Some(id) => {
            // Jobs start in the background and stay there: nothing to resume.
            if let Some(job) = shell.jobs.lock().unwrap().list.iter().find(|j| j.id == id) {
                io.out_str(&format!("[{id}]+ {}\n", job.text));
            }
            Ok(0)
        }
        None => {
            io.err_str("bg: no such job\n");
            Ok(1)
        }
    }
}

fn disown_command(shell: &mut Shell, args: &[String]) -> ExecResult {
    match job_id(shell, args.first()) {
        Some(id) => {
            shell.jobs.lock().unwrap().list.retain(|j| j.id != id);
            Ok(0)
        }
        None => Ok(1),
    }
}

/// `kill [-SIG] pid…` for real processes (`taskkill` on Windows); a `%job` is a thread of
/// this shell and cannot be signalled.
fn kill_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut status = 0;
    for arg in args {
        if arg.starts_with('-') {
            continue;
        }
        if arg.starts_with('%') {
            io.err_str(&format!("kill: {arg}: in-shell jobs cannot be signalled\n"));
            status = 1;
            continue;
        }
        let _ = &shell;
        let outcome = if cfg!(windows) {
            std::process::Command::new("taskkill")
                .args(["/PID", arg, "/F"])
                .output()
        } else {
            std::process::Command::new("kill").arg(arg).output()
        };
        match outcome {
            Ok(out) if out.status.success() => {}
            _ => {
                io.err_str(&format!("kill: ({arg}) - No such process\n"));
                status = 1;
            }
        }
    }
    Ok(status)
}

/// `break N` / `continue N`: the number of loop levels (at least one).
fn loop_levels(args: &[String]) -> u32 {
    args.first()
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n >= 1)
        .unwrap_or(1)
}

/// `trap 'cmd' SIG…`, `trap - SIG…` (reset), `trap -p` / `trap` (list). Signal names
/// normalise (`SIGINT`, `int`, `2` → `INT`; `0` → `EXIT`); `EXIT` fires at shell end.
fn trap(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    fn normalize(name: &str) -> String {
        let upper = name.to_uppercase();
        let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
        match bare {
            "0" => "EXIT".to_owned(),
            "1" => "HUP".to_owned(),
            "2" => "INT".to_owned(),
            "15" => "TERM".to_owned(),
            other => other.to_owned(),
        }
    }
    let args: Vec<&String> = args.iter().filter(|a| a.as_str() != "--").collect();
    if args.is_empty() || args[0] == "-p" {
        let mut names: Vec<&String> = shell.traps.keys().collect();
        names.sort();
        for name in names {
            io.out_str(&format!(
                "trap -- '{}' {name}
",
                shell.traps[name]
            ));
        }
        return Ok(0);
    }
    if args[0] == "-l" {
        io.out_str(
            "EXIT HUP INT QUIT TERM ERR DEBUG RETURN
",
        );
        return Ok(0);
    }
    let (action, signals) = if args.len() == 1 {
        ("-".to_owned(), &args[..])
    } else {
        (args[0].clone(), &args[1..])
    };
    for signal in signals {
        let name = normalize(signal);
        if action == "-" {
            shell.traps.remove(&name);
        } else {
            shell.traps.insert(name, action.clone());
        }
    }
    Ok(0)
}

fn echo(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut newline = true;
    let mut interpret = false;
    let mut rest = args;
    while let Some(first) = rest.first() {
        if let Some(flags) = first.strip_prefix('-') {
            if !flags.is_empty() && flags.chars().all(|c| matches!(c, 'n' | 'e' | 'E')) {
                for c in flags.chars() {
                    match c {
                        'n' => newline = false,
                        'e' => interpret = true,
                        'E' => interpret = false,
                        _ => {}
                    }
                }
                rest = &rest[1..];
                continue;
            }
        }
        break;
    }
    let _ = shell;
    let mut text = rest.join(" ");
    if interpret {
        text = unescape(&text);
    }
    io.out_str(&text);
    if newline {
        io.out_str("\n");
    }
    Ok(0)
}

fn printf(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut target_var: Option<String> = None;
    let mut rest = args;
    if rest.first().map(String::as_str) == Some("-v") && rest.len() >= 2 {
        target_var = Some(rest[1].clone());
        rest = &rest[2..];
    }
    if rest.first().map(String::as_str) == Some("--") {
        rest = &rest[1..];
    }
    let Some(format) = rest.first() else {
        return Ok(1);
    };
    let mut out: Vec<u8> = Vec::new();
    let mut arg_at = 1usize;
    let mut status = 0;
    loop {
        let before = arg_at;
        if let Err(code) = printf_pass(format, rest, &mut arg_at, &mut out, &mut status, io) {
            if let Some(var) = target_var {
                shell.set_var(&var, &String::from_utf8_lossy(&out));
            } else {
                io.write_out(&out);
            }
            return Ok(code);
        }
        if arg_at >= rest.len() || arg_at == before {
            break;
        }
    }
    if let Some(var) = target_var {
        shell.set_var(&var, &String::from_utf8_lossy(&out));
    } else {
        io.write_out(&out);
    }
    Ok(status)
}

/// A numeric printf argument: a missing one is 0 (`printf '%s=%d\n' a 1 b` ends with
/// `b=0`), `'c` / `"c` is the character's code (POSIX), anything unparsable reports
/// and reads as 0 with the status turned to 1.
fn printf_number(arg: &str, status: &mut i32, io: &Io) -> f64 {
    let text = arg.trim();
    if text.is_empty() {
        return 0.0;
    }
    if let Some(quoted) = text.strip_prefix(['\'', '"']) {
        return quoted.chars().next().map_or(0.0, |c| c as u32 as f64);
    }
    let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16).ok().map(|n| n as f64),
        None => text.strip_prefix('+').unwrap_or(text).parse::<f64>().ok(),
    };
    parsed.unwrap_or_else(|| {
        io.err_str(&format!("printf: {arg}: invalid number\n"));
        *status = 1;
        0.0
    })
}

fn printf_pass(
    format: &str,
    args: &[String],
    arg_at: &mut usize,
    out: &mut Vec<u8>,
    status: &mut i32,
    io: &Io,
) -> Result<(), i32> {
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            if c == '\\' {
                let mut probe = String::from("\\");
                if let Some(next) = chars.next() {
                    probe.push(next);
                    let takes_digit = |c: char| -> bool {
                        if next == 'x' {
                            c.is_ascii_hexdigit()
                        } else {
                            c.is_ascii_digit()
                        }
                    };
                    while probe.chars().count() < 4 {
                        match chars.peek() {
                            Some(c) if takes_digit(*c) => {
                                probe.push(chars.next().unwrap());
                            }
                            _ => break,
                        }
                    }
                }
                out.extend_from_slice(&unescape_bytes(&probe));
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            continue;
        }
        let mut left = false;
        let mut zero = false;
        let mut plus = false;
        let mut space = false;
        let mut alt = false;
        let mut width = 0usize;
        let mut precision: Option<usize> = None;
        let mut in_precision = false;
        let mut verb: Option<char> = None;
        while verb.is_none() {
            match chars.next() {
                Some('-') if width == 0 && !in_precision => left = true,
                Some('0') if width == 0 && !in_precision => zero = true,
                Some('+') if width == 0 && !in_precision => plus = true,
                Some(' ') if width == 0 && !in_precision => space = true,
                Some('#') if width == 0 && !in_precision => alt = true,
                Some('*') => {
                    let dyn_arg = args.get(*arg_at).cloned().unwrap_or_default();
                    if *arg_at < args.len() {
                        *arg_at += 1;
                    }
                    let val = printf_number(&dyn_arg, status, io).trunc() as i64;
                    if in_precision {
                        if val >= 0 {
                            precision = Some(val as usize);
                        }
                    } else if val < 0 {
                        left = true;
                        width = val.unsigned_abs() as usize;
                    } else {
                        width = val as usize;
                    }
                }
                Some(d) if d.is_ascii_digit() => {
                    if in_precision {
                        precision =
                            Some(precision.unwrap_or(0) * 10 + d.to_digit(10).unwrap() as usize);
                    } else {
                        width = width * 10 + d.to_digit(10).unwrap() as usize;
                    }
                }
                Some('.') => in_precision = true,
                Some('%') => {
                    out.push(b'%');
                    verb = Some('\0');
                }
                Some(v) => verb = Some(v),
                None => verb = Some('\0'),
            }
        }
        if verb == Some('\0') {
            continue;
        }
        let verb = verb.unwrap();
        let arg = args.get(*arg_at).cloned().unwrap_or_default();
        if *arg_at < args.len() {
            *arg_at += 1;
        }
        let piece = match verb {
            's' => {
                let mut text: String = arg.chars().take(precision.unwrap_or(usize::MAX)).collect();
                text = pad(&text, width, left, false);
                text
            }
            'q' => {
                let quoted = super::expand::shell_quote_single(&arg);
                pad(&quoted, width, left, false)
            }
            'b' => {
                let mut text = unescape(&arg);
                if let Some(precision) = precision {
                    text = text.chars().take(precision).collect();
                }
                pad(&text, width, left, false)
            }
            'd' | 'i' | 'u' => {
                let n = printf_number(&arg, status, io).trunc() as i64;
                let signed = format!("{n:+}");
                let body = if plus {
                    signed
                } else if space && n >= 0 {
                    format!(" {n}")
                } else {
                    n.to_string()
                };
                pad_number(&body, width, left, zero)
            }
            'x' => {
                let n = printf_number(&arg, status, io).trunc() as i64;
                let digits = radix(n, 16);
                let body = if alt && n != 0 {
                    format!("0x{digits}")
                } else {
                    digits
                };
                pad_number(&body, width, left, zero)
            }
            'X' => {
                let n = printf_number(&arg, status, io).trunc() as i64;
                let digits = radix(n, 16).to_uppercase();
                let body = if alt && n != 0 {
                    format!("0X{digits}")
                } else {
                    digits
                };
                pad_number(&body, width, left, zero)
            }
            'o' => {
                let n = printf_number(&arg, status, io).trunc() as i64;
                let digits = radix(n, 8);
                let body = if alt {
                    format!("0{digits}")
                } else {
                    digits
                };
                pad_number(&body, width, left, zero)
            }
            'f' | 'F' => {
                let value = printf_number(&arg, status, io);
                let text = format!("{value:.prec$}", prec = precision.unwrap_or(6));
                pad_number(&text, width, left, zero)
            }
            'e' | 'E' => {
                let value = printf_number(&arg, status, io);
                let text = if verb == 'E' {
                    format!("{value:.prec$E}", prec = precision.unwrap_or(6))
                } else {
                    format!("{value:.prec$e}", prec = precision.unwrap_or(6))
                };
                pad_number(&text, width, left, zero)
            }
            'g' | 'G' => {
                let value = printf_number(&arg, status, io);
                let text = format!("{value}");
                let text = if verb == 'G' { text.to_uppercase() } else { text };
                pad_number(&text, width, left, zero)
            }
            'c' => arg.chars().next().map(String::from).unwrap_or_default(),
            other => {
                io.err_str(&format!("printf: %{other}: unsupported\n"));
                return Err(1);
            }
        };
        out.extend_from_slice(piece.as_bytes());
    }
    Ok(())
}

fn pad(text: &str, width: usize, left: bool, zero: bool) -> String {
    let len = text.chars().count();
    if len >= width {
        return text.to_owned();
    }
    let fill = if zero { '0' } else { ' ' };
    let padding: String = fill.to_string().repeat(width - len);
    if left {
        format!("{text}{padding}")
    } else {
        format!("{padding}{text}")
    }
}

/// Zero-padding for numbers: the fill goes after the sign, so `%05d` of -42 is
/// `-0042`, not `00-42`.
fn pad_number(text: &str, width: usize, left: bool, zero: bool) -> String {
    if !zero || left {
        return pad(text, width, left, false);
    }
    let unsigned = text.strip_prefix(['-', '+']);
    let (sign, digits) = match unsigned {
        Some(rest) => (&text[..1], rest),
        None => ("", text),
    };
    let body = pad(digits, width.saturating_sub(sign.len()), false, true);
    format!("{sign}{body}")
}

fn radix(value: i64, base: i64) -> String {
    if value == 0 {
        return "0".to_owned();
    }
    let negative = value < 0;
    let mut digits = Vec::new();
    let mut rest = value.unsigned_abs();
    while rest > 0 {
        digits.push(std::char::from_digit((rest % base as u64) as u32, base as u32).unwrap_or('0'));
        rest /= base as u64;
    }
    if negative {
        digits.push('-');
    }
    digits.into_iter().rev().collect()
}

pub fn unescape(text: &str) -> String {
    String::from_utf8_lossy(&unescape_bytes(text)).into_owned()
}

/// The byte core of [`unescape`] — printf's format accumulates raw bytes so a
/// split UTF-8 pair (`\xc3` `\xa9`) survives as bytes.
pub fn unescape_bytes(text: &str) -> Vec<u8> {
    // The escapes name BYTES (`\xc3` is one byte of a UTF-8 pair, not the code
    // point U+00C3) — the walk accumulates bytes and the string is assembled
    // from them at the end.
    let mut out: Vec<u8> = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('r') => out.push(b'\r'),
            Some('a') => out.push(0x07),
            Some('b') => out.push(0x08),
            Some('f') => out.push(0x0c),
            Some('v') => out.push(0x0b),
            // \xHH — GNU printf's hexadecimal byte escapes.
            Some('x') => {
                let mut value = String::new();
                for hex in chars.by_ref().take(2) {
                    if hex.is_ascii_hexdigit() {
                        value.push(hex);
                    } else {
                        break;
                    }
                }
                match u8::from_str_radix(&value, 16) {
                    Ok(byte) => out.push(byte),
                    Err(_) => out.extend_from_slice(b"\\x"),
                }
            }
            // \NNN — the one-to-three-digit octal byte escape.
            Some(first) if first.is_ascii_digit() => {
                let mut digits = String::new();
                digits.push(first);
                for digit in chars.by_ref().take(2) {
                    if digit.is_ascii_digit() {
                        digits.push(digit);
                    } else {
                        break;
                    }
                }
                match u8::from_str_radix(&digits, 8) {
                    Ok(byte) => out.push(byte),
                    Err(_) => out.extend_from_slice(digits.as_bytes()),
                }
            }
            Some('\\') => out.push(b'\\'),
            Some(other) => {
                let mut buf = [0u8; 4];
                out.push(b'\\');
                out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => out.push(b'\\'),
        }
    }
    out
}

/* ---------- State builtins ---------- */

fn pwd_command(shell: &Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut windows_form = false;
    let mut physical = false;
    for arg in args {
        match arg.as_str() {
            "-W" => windows_form = true,
            "-P" => physical = true,
            "-L" => physical = false,
            _ => {}
        }
    }
    let path = if physical {
        std::fs::canonicalize(&shell.cwd).unwrap_or_else(|_| shell.cwd.clone())
    } else {
        shell.cwd.clone()
    };
    if windows_form {
        io.out_str(&format!("{}\n", path.display()));
    } else {
        io.out_str(&format!("{}\n", super::msys::to_msys(&path)));
    }
    Ok(0)
}

fn history_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "-c" => {
                shell.history.clear();
                return Ok(0);
            }
            "-d" => {
                if let Some(idx) = args.get(1).and_then(|s| s.parse::<usize>().ok()) {
                    if idx >= 1 && idx <= shell.history.len() {
                        shell.history.remove(idx - 1);
                        return Ok(0);
                    }
                }
                io.err_str("history: position out of range\n");
                return Ok(1);
            }
            "-a" | "-w" => {
                super::history::save(shell, 0);
                return Ok(0);
            }
            "-r" | "-n" => {
                let _ = super::history::load(shell);
                return Ok(0);
            }
            num if num.chars().all(|c| c.is_ascii_digit()) => {
                if let Ok(n) = num.parse::<usize>() {
                    let start = shell.history.len().saturating_sub(n);
                    for (offset, line) in shell.history[start..].iter().enumerate() {
                        io.out_str(&format!("{:>5}  {line}\n", start + offset + 1));
                    }
                    return Ok(0);
                }
            }
            _ => {}
        }
    }
    for (index, line) in shell.history.iter().enumerate() {
        io.out_str(&format!("{:>5}  {line}\n", index + 1));
    }
    Ok(0)
}

fn cd_to(shell: &mut Shell, io: &Io, target: &str, physical: bool) -> ExecResult {
    let mut next = shell.resolve_working_path(target);
    if physical {
        next = std::fs::canonicalize(&next).unwrap_or(next);
    } else {
        let mut folded: Vec<String> = Vec::new();
        for component in next.iter() {
            match component.to_str() {
                Some(".") => {}
                Some("..") => {
                    folded.pop();
                }
                other => folded.push(other.unwrap_or_default().to_owned()),
            }
        }
        next = folded.iter().collect();
    }
    if !next.is_dir() {
        io.err_str(&format!("cd: {target}: no such directory\n"));
        return Ok(1);
    }
    let old = super::msys::to_msys(&shell.cwd);
    shell.set_var("OLDPWD", &old);
    shell.set_var("PWD", &super::msys::to_msys(&next));
    shell.cwd = next;
    Ok(0)
}

fn cd(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut physical = false;
    let mut positional: Option<String> = None;
    let mut only_pos = false;
    for arg in args {
        if !only_pos && arg == "--" {
            only_pos = true;
            continue;
        }
        if !only_pos && arg == "-P" {
            physical = true;
            continue;
        }
        if !only_pos && arg == "-L" {
            physical = false;
            continue;
        }
        if positional.is_none() {
            positional = Some(arg.clone());
        }
    }
    let target = match positional {
        Some(dir) => dir,
        None => match shell
            .get_var("HOME")
            .or_else(|| shell.get_var("USERPROFILE"))
        {
            Some(home) => home,
            None => {
                io.err_str("cd: no HOME\n");
                return Ok(1);
            }
        },
    };
    let target = if target == "-" {
        match shell.get_var("OLDPWD") {
            Some(previous) => {
                io.out_str(&format!("{previous}\n"));
                previous
            }
            None => {
                io.err_str("cd: no OLDPWD\n");
                return Ok(1);
            }
        }
    } else {
        target
    };
    cd_to(shell, io, &target, physical)
}

fn print_dir_stack(shell: &Shell, io: &Io, long: bool, per_line: bool, numbered: bool) {
    let home = shell.get_var("HOME");
    let fmt = |p: &Path| -> String {
        if long {
            super::msys::to_msys(p)
        } else {
            super::msys::display_cwd(p, home.as_deref())
        }
    };
    let mut entries = vec![fmt(&shell.cwd)];
    for p in shell.dir_stack.iter().rev() {
        entries.push(fmt(p));
    }
    if numbered {
        for (i, e) in entries.iter().enumerate() {
            io.out_str(&format!(" {i}  {e}\n"));
        }
    } else if per_line {
        for e in entries {
            io.out_str(&format!("{e}\n"));
        }
    } else {
        io.out_str(&format!("{}\n", entries.join(" ")));
    }
}

fn pushd(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let no_cd = args.iter().any(|a| a == "-n");
    let target = args.iter().find(|a| !a.starts_with('-')).cloned();
    match target {
        Some(dir) => {
            if no_cd {
                let resolved = shell.resolve_working_path(&dir);
                shell.dir_stack.push(resolved);
            } else {
                let prev = shell.cwd.clone();
                let rc = cd_to(shell, io, &dir, false)?;
                if rc != 0 {
                    return Ok(rc);
                }
                shell.dir_stack.push(prev);
            }
            print_dir_stack(shell, io, false, false, false);
            Ok(0)
        }
        None => {
            let Some(top) = shell.dir_stack.pop() else {
                io.err_str("pushd: no other directory\n");
                return Ok(1);
            };
            let prev = shell.cwd.clone();
            let top_str = super::msys::to_msys(&top);
            let rc = cd_to(shell, io, &top_str, false)?;
            if rc != 0 {
                shell.dir_stack.push(top);
                return Ok(rc);
            }
            shell.dir_stack.push(prev);
            print_dir_stack(shell, io, false, false, false);
            Ok(0)
        }
    }
}

fn popd(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let no_cd = args.iter().any(|a| a == "-n");
    let Some(top) = shell.dir_stack.pop() else {
        io.err_str("popd: directory stack empty\n");
        return Ok(1);
    };
    if !no_cd {
        let top_str = super::msys::to_msys(&top);
        let rc = cd_to(shell, io, &top_str, false)?;
        if rc != 0 {
            return Ok(rc);
        }
    }
    print_dir_stack(shell, io, false, false, false);
    Ok(0)
}

fn dirs_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut long = false;
    let mut per_line = false;
    let mut numbered = false;
    for arg in args {
        if let Some(flags) = arg.strip_prefix('-') {
            for c in flags.chars() {
                match c {
                    'c' => {
                        shell.dir_stack.clear();
                        return Ok(0);
                    }
                    'l' => long = true,
                    'p' => per_line = true,
                    'v' => numbered = true,
                    _ => {}
                }
            }
        }
    }
    print_dir_stack(shell, io, long, per_line, numbered);
    Ok(0)
}

fn export(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let print_only = args.is_empty() || (args.len() == 1 && args[0] == "-p");
    if print_only {
        for (name, var) in &shell.vars {
            if var.exported {
                io.out_str(&format!("declare -x {name}=\"{}\"\n", var.value));
            }
        }
        return Ok(0);
    }
    let mut status = 0;
    let mut unexport = false;
    for arg in args {
        if arg == "-n" {
            unexport = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        match arg.split_once('=') {
            Some((name, value)) => {
                if shell.readonly_vars.contains(name) {
                    io.err_str(&format!("ggs-bash: {name}: readonly variable\n"));
                    status = 1;
                    continue;
                }
                shell.export_var(name, Some(value));
            }
            None => {
                if unexport {
                    if let Some(var) = shell.vars.get_mut(arg) {
                        var.exported = false;
                    }
                } else if shell.vars.keys().any(|k| k.eq_ignore_ascii_case(arg)) {
                    shell.export_var(arg, None);
                } else {
                    shell.export_var(arg, Some(""));
                }
            }
        }
    }
    Ok(status)
}

fn readonly_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let print_only = args.is_empty() || (args.len() == 1 && args[0] == "-p");
    if print_only {
        let mut names: Vec<&String> = shell.readonly_vars.iter().collect();
        names.sort();
        for name in names {
            if let Some(val) = shell.get_var(name) {
                io.out_str(&format!("declare -r {name}=\"{val}\"\n"));
            } else {
                io.out_str(&format!("declare -r {name}\n"));
            }
        }
        return Ok(0);
    }
    let mut status = 0;
    for arg in args {
        if arg.starts_with('-') {
            continue;
        }
        match arg.split_once('=') {
            Some((name, value)) => {
                if shell.readonly_vars.contains(name) {
                    io.err_str(&format!("ggs-bash: {name}: readonly variable\n"));
                    status = 1;
                    continue;
                }
                shell.set_var(name, value);
                shell.readonly_vars.insert(name.to_owned());
            }
            None => {
                shell.readonly_vars.insert(arg.clone());
            }
        }
    }
    Ok(status)
}

fn unset(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut func_only = false;
    let mut var_only = false;
    let mut status = 0;
    for arg in args {
        if arg == "-f" {
            func_only = true;
            continue;
        }
        if arg == "-v" {
            var_only = true;
            continue;
        }
        if arg == "--" || arg.starts_with('-') {
            continue;
        }
        if func_only {
            shell.funcs.remove(arg);
            continue;
        }
        if let Some((base, index)) = super::expand::split_subscript(arg) {
            if shell.readonly_vars.contains(base) {
                io.err_str(&format!(
                    "ggs-bash: unset: {base}: cannot unset: readonly variable\n"
                ));
                status = 1;
                continue;
            }
            if let Some(entries) = shell.assoc.get_mut(base) {
                let key = index.trim_matches(|c| c == '"' || c == '\'');
                entries.retain(|(k, _)| k != key);
                continue;
            }
            if let (Some(items), Ok(at)) = (shell.arrays.get_mut(base), index.parse::<usize>()) {
                if at < items.len() {
                    items.remove(at);
                }
            }
            continue;
        }
        if shell.readonly_vars.contains(arg) {
            io.err_str(&format!(
                "ggs-bash: unset: {arg}: cannot unset: readonly variable\n"
            ));
            status = 1;
            continue;
        }
        let removed_var = shell.vars.remove(arg).is_some()
            | shell.arrays.remove(arg).is_some()
            | shell.assoc.remove(arg).is_some();
        for frame in shell.locals.iter_mut() {
            frame.remove(arg);
        }
        if !removed_var && !var_only {
            shell.funcs.remove(arg);
        }
    }
    Ok(status)
}

fn set_named_option(shell: &mut Shell, name: &str, on: bool) -> bool {
    match name {
        "errexit" => shell.errexit = on,
        "xtrace" => shell.xtrace = on,
        "noglob" => shell.noglob = on,
        "nounset" => shell.nounset = on,
        "pipefail" => shell.pipefail = on,
        "noclobber" => shell.noclobber = on,
        "noexec" => shell.noexec = on,
        "allexport" | "braceexpand" | "emacs" | "hashall" | "histexpand" | "history"
        | "ignoreeof" | "interactive-comments" | "monitor" | "notify" | "posix" | "vi"
        | "verbose" | "errtrace" | "functrace" => {}
        _ => return false,
    }
    true
}

fn set(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if args.is_empty() {
        for (name, var) in &shell.vars {
            io.out_str(&format!("{name}={}\n", var.value));
        }
        return Ok(0);
    }
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            shell.args = args[index + 1..].to_vec();
            return Ok(0);
        }
        if !arg.starts_with(['-', '+']) {
            shell.args = args[index..].to_vec();
            return Ok(0);
        }
        let turn_on = !arg.starts_with('+');
        let flag = &arg[1..];
        if flag.is_empty() || flag == "-" {
            break;
        }
        if flag == "o" {
            if let Some(opt_name) = args.get(index + 1) {
                if !set_named_option(shell, opt_name, turn_on) {
                    io.err_str(&format!("set: {opt_name}: invalid option name\n"));
                    return Ok(2);
                }
                index += 2;
                continue;
            }
            let opts = [
                ("errexit", shell.errexit),
                ("noclobber", shell.noclobber),
                ("noexec", shell.noexec),
                ("noglob", shell.noglob),
                ("nounset", shell.nounset),
                ("pipefail", shell.pipefail),
                ("xtrace", shell.xtrace),
            ];
            for (name, val) in opts {
                if turn_on {
                    io.out_str(&format!("{name:<16}\t{}\n", if val { "on" } else { "off" }));
                } else {
                    io.out_str(&format!("set {}o {name}\n", if val { "-" } else { "+" }));
                }
            }
            index += 1;
            continue;
        }
        let chars: Vec<char> = flag.chars().collect();
        let mut ci = 0;
        while ci < chars.len() {
            match chars[ci] {
                'e' => shell.errexit = turn_on,
                'x' => shell.xtrace = turn_on,
                'f' => shell.noglob = turn_on,
                'u' => shell.nounset = turn_on,
                'C' => shell.noclobber = turn_on,
                'n' => shell.noexec = turn_on,
                'o' => {
                    let rest: String = chars[ci + 1..].iter().collect();
                    let opt_name = if !rest.is_empty() {
                        rest
                    } else if let Some(next) = args.get(index + 1) {
                        index += 1;
                        next.clone()
                    } else {
                        break;
                    };
                    if !set_named_option(shell, &opt_name, turn_on) {
                        io.err_str(&format!("set: {opt_name}: invalid option name\n"));
                        return Ok(2);
                    }
                    break;
                }
                'a' | 'b' | 'B' | 'E' | 'h' | 'H' | 'm' | 'T' | 'v' => {}
                other => {
                    io.err_str(&format!("set: -{other}: unsupported\n"));
                    return Ok(2);
                }
            }
            ci += 1;
        }
        index += 1;
    }
    Ok(0)
}

fn shopt_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut set_flag = false;
    let mut unset_flag = false;
    let mut quiet = false;
    let mut print_reusable = false;
    let mut names: Vec<&String> = Vec::new();
    for arg in args {
        if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) {
            for c in flags.chars() {
                match c {
                    's' => set_flag = true,
                    'u' => unset_flag = true,
                    'q' => quiet = true,
                    'p' => print_reusable = true,
                    'o' => {}
                    _ => {}
                }
            }
        } else {
            names.push(arg);
        }
    }
    let get_opt = |shell: &Shell, name: &str| -> Option<bool> {
        Some(match name {
            "nullglob" => shell.shopt_nullglob,
            "dotglob" => shell.shopt_dotglob,
            "failglob" => shell.shopt_failglob,
            "globstar" => shell.shopt_globstar,
            "nocasematch" => shell.shopt_nocasematch,
            "nocaseglob" => shell.shopt_nocaseglob,
            "expand_aliases" | "extglob" | "cmdhist" | "histappend" | "checkwinsize"
            | "progcomp" | "sourcepath" => true,
            _ => return None,
        })
    };
    let set_opt = |shell: &mut Shell, name: &str, val: bool| -> bool {
        match name {
            "nullglob" => shell.shopt_nullglob = val,
            "dotglob" => shell.shopt_dotglob = val,
            "failglob" => shell.shopt_failglob = val,
            "globstar" => shell.shopt_globstar = val,
            "nocasematch" => shell.shopt_nocasematch = val,
            "nocaseglob" => shell.shopt_nocaseglob = val,
            "expand_aliases" | "extglob" | "cmdhist" | "histappend" | "checkwinsize"
            | "progcomp" | "sourcepath" => {}
            _ => return false,
        }
        true
    };
    if set_flag || unset_flag {
        let val = set_flag;
        if names.is_empty() {
            let all = [
                "dotglob",
                "failglob",
                "globstar",
                "nocaseglob",
                "nocasematch",
                "nullglob",
            ];
            for name in all {
                if get_opt(shell, name) == Some(val) && !quiet {
                    if print_reusable {
                        io.out_str(&format!("shopt {} {name}\n", if val { "-s" } else { "-u" }));
                    } else {
                        io.out_str(&format!("{name:<16}\t{}\n", if val { "on" } else { "off" }));
                    }
                }
            }
            return Ok(0);
        }
        let mut status = 0;
        for name in names {
            if !set_opt(shell, name, val) {
                io.err_str(&format!(
                    "ggs-bash: shopt: {name}: invalid shell option name\n"
                ));
                status = 1;
            }
        }
        return Ok(status);
    }
    let targets: Vec<String> = if names.is_empty() {
        vec![
            "dotglob".to_owned(),
            "failglob".to_owned(),
            "globstar".to_owned(),
            "nocaseglob".to_owned(),
            "nocasematch".to_owned(),
            "nullglob".to_owned(),
        ]
    } else {
        names.into_iter().cloned().collect()
    };
    let mut status = 0;
    for name in &targets {
        match get_opt(shell, name) {
            Some(val) => {
                if !val {
                    status = 1;
                }
                if !quiet {
                    if print_reusable {
                        io.out_str(&format!("shopt {} {name}\n", if val { "-s" } else { "-u" }));
                    } else {
                        io.out_str(&format!("{name:<16}\t{}\n", if val { "on" } else { "off" }));
                    }
                }
            }
            None => {
                if !quiet {
                    io.err_str(&format!(
                        "ggs-bash: shopt: {name}: invalid shell option name\n"
                    ));
                }
                status = 1;
            }
        }
    }
    Ok(status)
}

fn shift(shell: &mut Shell, args: &[String]) -> ExecResult {
    let count = args
        .first()
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(1);
    if count > shell.args.len() {
        return Ok(1);
    }
    shell.args.drain(..count);
    Ok(0)
}

fn type_of(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut type_only = false;
    let mut path_only = false;
    let mut all = false;
    let mut names: Vec<&String> = Vec::new();
    for arg in args {
        if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) {
            for c in flags.chars() {
                match c {
                    't' => type_only = true,
                    'p' | 'P' => path_only = true,
                    'a' => all = true,
                    _ => {}
                }
            }
        } else {
            names.push(arg);
        }
    }
    const KEYWORDS: &[&str] = &[
        "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
        "in", "function", "{", "}", "!", "[[", "]]",
    ];
    let mut status = 0;
    for name in names {
        let mut found = false;
        if shell.aliases.contains_key(name) {
            found = true;
            if type_only {
                io.out_str("alias\n");
            } else if !path_only {
                io.out_str(&format!("{name} is aliased to `{}`\n", shell.aliases[name]));
            }
            if !all {
                continue;
            }
        }
        if KEYWORDS.contains(&name.as_str()) {
            found = true;
            if type_only {
                io.out_str("keyword\n");
            } else if !path_only {
                io.out_str(&format!("{name} is a shell keyword\n"));
            }
            if !all {
                continue;
            }
        }
        if shell.funcs.contains_key(name) {
            found = true;
            if type_only {
                io.out_str("function\n");
            } else if !path_only {
                io.out_str(&format!("{name} is a function\n"));
            }
            if !all {
                continue;
            }
        }
        if is_builtin(name) {
            found = true;
            if type_only {
                io.out_str("builtin\n");
            } else if !path_only {
                io.out_str(&format!("{name} is a shell builtin\n"));
            }
            if !all {
                continue;
            }
        }
        if super::applets::is_applet(name) {
            found = true;
            if type_only {
                io.out_str("file\n");
            } else if path_only {
                io.out_str(&format!("/usr/bin/{name}\n"));
            } else {
                io.out_str(&format!("{name} is a ggs-bash applet\n"));
            }
            if !all {
                continue;
            }
        }
        if let Some(path) = super::exec::resolve_on_path(name, &shell.path_var()) {
            found = true;
            if type_only {
                io.out_str("file\n");
            } else if path_only {
                io.out_str(&format!("{}\n", super::msys::to_msys(&path)));
            } else {
                io.out_str(&format!("{name} is {}\n", path.display()));
            }
        }
        if !found {
            if !type_only && !path_only {
                io.err_str(&format!("type: {name}: not found\n"));
            }
            status = 1;
        }
    }
    Ok(status)
}

fn alias(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if args.is_empty() {
        for (name, value) in &shell.aliases {
            io.out_str(&format!("alias {name}='{value}'\n"));
        }
        return Ok(0);
    }
    for arg in args {
        match arg.split_once('=') {
            Some((name, value)) => {
                shell.aliases.insert(name.to_owned(), value.to_owned());
            }
            None => match shell.aliases.get(arg) {
                Some(value) => io.out_str(&format!("alias {arg}='{value}'\n")),
                None => {
                    io.err_str(&format!("alias: {arg}: not found\n"));
                    return Ok(1);
                }
            },
        }
    }
    Ok(0)
}

fn unalias(shell: &mut Shell, args: &[String]) -> ExecResult {
    let mut status = 0;
    for arg in args {
        if arg == "-a" {
            shell.aliases.clear();
            continue;
        }
        if shell.aliases.remove(arg).is_none() {
            status = 1;
        }
    }
    Ok(status)
}

fn local(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let Some(frame) = shell.locals.last_mut() else {
        io.err_str("local: only inside a function\n");
        return Ok(1);
    };
    let assoc = args.iter().any(|a| a.starts_with('-') && a.contains('A'));
    let array = args.iter().any(|a| a.starts_with('-') && a.contains('a'));
    for arg in args {
        if arg.starts_with('-') {
            continue;
        }
        if assoc || array {
            let name = arg.split('=').next().unwrap_or(arg).to_owned();
            if assoc {
                shell.assoc.entry(name).or_default();
            } else {
                shell.arrays.entry(name).or_default();
            }
            continue;
        }
        match arg.split_once('=') {
            Some((name, value)) => {
                frame.insert(name.to_owned(), value.to_owned());
            }
            None => {
                frame.entry(arg.clone()).or_default();
            }
        }
    }
    Ok(0)
}

fn read(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut raw = false;
    let mut into_array = false;
    let mut names: Vec<String> = Vec::new();
    let mut prompt = String::new();
    let mut delim: Option<u8> = None;
    let mut nchars: Option<usize> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-r" => raw = true,
            "-s" => {}
            "-a" => {
                into_array = true;
                if let Some(arr_name) = args.get(index + 1) {
                    names.push(arr_name.clone());
                    index += 1;
                }
            }
            "-p" => {
                index += 1;
                if let Some(text) = args.get(index) {
                    prompt = text.clone();
                }
            }
            "-d" => {
                index += 1;
                if let Some(d) = args.get(index) {
                    delim = Some(d.as_bytes().first().copied().unwrap_or(0));
                }
            }
            "-n" | "-N" => {
                index += 1;
                if let Some(n) = args.get(index).and_then(|s| s.parse::<usize>().ok()) {
                    nchars = Some(n);
                }
            }
            "-t" | "-u" => {
                index += 1;
            }
            "--" => {
                index += 1;
                while index < args.len() {
                    names.push(args[index].clone());
                    index += 1;
                }
                break;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                for c in other[1..].chars() {
                    if c == 'r' {
                        raw = true;
                    } else if c == 'a' {
                        into_array = true;
                    }
                }
            }
            other => names.push(other.to_owned()),
        }
        index += 1;
    }
    if names.is_empty() {
        names.push("REPLY".to_owned());
    }
    if !prompt.is_empty() {
        io.err_str(&prompt);
    }
    let mut line_io = io.clone();
    let raw_line = if let Some(limit) = nchars {
        let all = line_io.read_all_stdin();
        if all.is_empty() {
            return Ok(1);
        }
        all.chars().take(limit).collect::<String>()
    } else if let Some(delim_byte) = delim {
        let bytes = line_io.read_all_stdin_bytes();
        if bytes.is_empty() {
            return Ok(1);
        }
        let end = bytes
            .iter()
            .position(|&b| b == delim_byte)
            .unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    } else {
        let Some(line) = line_io.read_one_line() else {
            return Ok(1);
        };
        line
    };
    let line = if raw {
        raw_line
    } else {
        let mut out = String::with_capacity(raw_line.len());
        let mut chars = raw_line.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else {
                out.push(c);
            }
        }
        out
    };
    let ifs: Vec<char> = shell
        .get_var("IFS")
        .unwrap_or_else(|| " \t\n".to_owned())
        .chars()
        .collect();
    if ifs.is_empty() {
        if into_array {
            let name = names[0].clone();
            shell.vars.remove(&name);
            shell.arrays.insert(
                name,
                if line.is_empty() {
                    Vec::new()
                } else {
                    vec![line]
                },
            );
        } else {
            shell.set_var(&names[0], &line);
            for extra in &names[1..] {
                shell.set_var(extra, "");
            }
        }
        return Ok(0);
    }
    let fields: Vec<&str> = line
        .split(|c| ifs.contains(&c))
        .filter(|f| !f.is_empty())
        .collect();
    if into_array {
        let name = names[0].clone();
        shell.vars.remove(&name);
        shell
            .arrays
            .insert(name, fields.iter().map(|f| (*f).to_owned()).collect());
        return Ok(0);
    }
    let joiner = ifs
        .first()
        .map(|c| c.to_string())
        .unwrap_or_else(|| " ".to_owned());
    for (slot, name) in names.iter().enumerate() {
        let value = if slot + 1 == names.len() && fields.len() > names.len() {
            fields[slot..].join(&joiner)
        } else {
            fields
                .get(slot)
                .map(|f| (*f).to_owned())
                .unwrap_or_default()
        };
        shell.set_var(name, &value);
    }
    Ok(0)
}

/// `getopts optstring name [arg...]`: POSIX/Bash option parser using `OPTIND`/`OPTARG`.
fn getopts_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if args.len() < 2 {
        io.err_str("getopts: usage: getopts optstring name [arg ...]\n");
        return Ok(2);
    }
    let optstring = &args[0];
    let var_name = &args[1];
    let silent = optstring.starts_with(':');
    let spec = optstring.strip_prefix(':').unwrap_or(optstring);
    let source_args: Vec<String> = if args.len() > 2 {
        args[2..].to_vec()
    } else {
        shell.args.clone()
    };
    let optind: usize = shell
        .get_var("OPTIND")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);
    if optind > source_args.len() {
        shell.set_var(var_name, "?");
        shell.vars.remove("OPTARG");
        return Ok(1);
    }
    let current = &source_args[optind - 1];
    if current == "--" {
        shell.set_var("OPTIND", &(optind + 1).to_string());
        shell.set_var(var_name, "?");
        shell.vars.remove("OPTARG");
        return Ok(1);
    }
    if !current.starts_with('-') || current == "-" {
        shell.set_var(var_name, "?");
        shell.vars.remove("OPTARG");
        return Ok(1);
    }
    let chars: Vec<char> = current[1..].chars().collect();
    let offset = shell.getopts_char_offset;
    let Some(&opt_char) = chars.get(offset) else {
        shell.set_var("OPTIND", &(optind + 1).to_string());
        shell.set_var(var_name, "?");
        return Ok(1);
    };
    let spec_chars: Vec<char> = spec.chars().collect();
    let found = spec_chars.iter().position(|&c| c == opt_char && c != ':');
    let Some(pos) = found else {
        if offset + 1 < chars.len() {
            shell.getopts_char_offset = offset + 1;
        } else {
            shell.set_var("OPTIND", &(optind + 1).to_string());
        }
        shell.set_var(var_name, "?");
        if silent {
            shell.set_var("OPTARG", &opt_char.to_string());
        } else {
            shell.vars.remove("OPTARG");
            io.err_str(&format!("ggs-bash: illegal option -- {opt_char}\n"));
        }
        return Ok(0);
    };
    let takes_arg = spec_chars.get(pos + 1) == Some(&':');
    if !takes_arg {
        if offset + 1 < chars.len() {
            shell.getopts_char_offset = offset + 1;
        } else {
            shell.set_var("OPTIND", &(optind + 1).to_string());
        }
        shell.set_var(var_name, &opt_char.to_string());
        shell.vars.remove("OPTARG");
        return Ok(0);
    }
    if offset + 1 < chars.len() {
        let rest: String = chars[offset + 1..].iter().collect();
        shell.set_var("OPTIND", &(optind + 1).to_string());
        shell.set_var(var_name, &opt_char.to_string());
        shell.set_var("OPTARG", &rest);
        return Ok(0);
    }
    if let Some(next_val) = source_args.get(optind) {
        shell.set_var("OPTIND", &(optind + 2).to_string());
        shell.set_var(var_name, &opt_char.to_string());
        shell.set_var("OPTARG", next_val);
        return Ok(0);
    }
    shell.set_var("OPTIND", &(optind + 1).to_string());
    if silent {
        shell.set_var(var_name, ":");
        shell.set_var("OPTARG", &opt_char.to_string());
    } else {
        shell.set_var(var_name, "?");
        shell.vars.remove("OPTARG");
        io.err_str(&format!(
            "ggs-bash: option requires an argument -- {opt_char}\n"
        ));
    }
    Ok(0)
}

fn source(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let Some(path) = args.first() else {
        io.err_str("source: a file is required\n");
        return Ok(2);
    };
    let resolved = shell.resolve_working_path(path);
    let text = match std::fs::read_to_string(&resolved) {
        Ok(text) => text,
        Err(error) => {
            io.err_str(&format!("source: {path}: {error}\n"));
            return Ok(1);
        }
    };
    shell.depth += 1;
    if shell.depth > 64 {
        shell.depth -= 1;
        return Err(ExecError::Io("source nested too deeply".into()));
    }
    let saved_args = if args.len() > 1 {
        Some(std::mem::replace(&mut shell.args, args[1..].to_vec()))
    } else {
        None
    };
    let result = match parse::parse_script(&text) {
        Ok(script) => shell.exec_block(&script, io, false),
        Err(error) => {
            io.err_str(&format!("source {path}: {error:?}\n"));
            Ok(2)
        }
    };
    if let Some(prev) = saved_args {
        shell.args = prev;
    }
    shell.depth -= 1;
    match result {
        Err(ExecError::Return(code)) => Ok(code),
        other => other,
    }
}

fn eval(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let line = args.join(" ");
    if line.trim().is_empty() {
        return Ok(0);
    }
    match parse::parse_script(&line) {
        Ok(script) => shell.exec_block(&script, io, false),
        Err(error) => {
            io.err_str(&format!("eval: {error:?}\n"));
            Ok(2)
        }
    }
}

fn exec_builtin(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    if args.is_empty() {
        return Ok(0);
    }
    let code = shell.run_argv(args, io)?;
    Err(ExecError::Exit(code))
}

fn builtin_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let Some(name) = args.first() else {
        return Ok(0);
    };
    match run_builtin(shell, io, name, &args[1..]) {
        Some(result) => result,
        None => {
            io.err_str(&format!("ggs-bash: builtin: {name}: not a shell builtin\n"));
            Ok(1)
        }
    }
}

fn hash_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut status = 0;
    for arg in args {
        if arg == "-r" || arg == "-l" || arg == "-d" || arg == "-t" || arg.starts_with('-') {
            continue;
        }
        if is_builtin(arg)
            || super::applets::is_applet(arg)
            || super::exec::resolve_on_path(arg, &shell.path_var()).is_some()
        {
            continue;
        }
        io.err_str(&format!("ggs-bash: hash: {arg}: not found\n"));
        status = 1;
    }
    Ok(status)
}

fn umask_command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let symbolic = args.iter().any(|a| a == "-S");
    let operand = args.iter().find(|a| !a.starts_with('-'));
    if let Some(mode) = operand {
        if let Ok(val) = u32::from_str_radix(mode, 8) {
            shell.umask_val = val & 0o777;
            return Ok(0);
        }
        io.err_str(&format!("umask: {mode}: invalid mode\n"));
        return Ok(1);
    }
    if symbolic {
        let perms = !shell.umask_val & 0o777;
        let fmt = |bits: u32| -> String {
            let mut s = String::new();
            if bits & 4 != 0 {
                s.push('r');
            }
            if bits & 2 != 0 {
                s.push('w');
            }
            if bits & 1 != 0 {
                s.push('x');
            }
            s
        };
        io.out_str(&format!(
            "u={},g={},o={}\n",
            fmt((perms >> 6) & 7),
            fmt((perms >> 3) & 7),
            fmt(perms & 7)
        ));
    } else {
        io.out_str(&format!("{:04o}\n", shell.umask_val));
    }
    Ok(0)
}

fn ulimit_command(io: &Io, args: &[String]) -> ExecResult {
    if args.iter().any(|a| a == "-a") {
        io.out_str("open files                      (-n) 2048\n");
        io.out_str("stack size              (kbytes, -s) 8192\n");
        io.out_str("max user processes              (-u) 256\n");
        io.out_str("file size               (blocks, -f) unlimited\n");
        return Ok(0);
    }
    if args.iter().any(|a| a == "-n") {
        io.out_str("2048\n");
    } else if args.iter().any(|a| a == "-s") {
        io.out_str("8192\n");
    } else {
        io.out_str("unlimited\n");
    }
    Ok(0)
}

fn command(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut index = 0;
    let mut mode_v = false;
    let mut mode_big_v = false;
    while index < args.len() {
        match args[index].as_str() {
            "-p" => index += 1,
            "-v" => {
                mode_v = true;
                index += 1;
            }
            "-V" => {
                mode_big_v = true;
                index += 1;
            }
            "--" => {
                index += 1;
                break;
            }
            _ => break,
        }
    }
    let rest = &args[index..];
    if mode_big_v {
        return type_of(shell, io, rest);
    }
    if mode_v {
        let mut status = 0;
        for name in rest {
            if is_builtin(name) || super::applets::is_applet(name) {
                io.out_str(&format!("{name}\n"));
            } else if let Some(path) = super::exec::resolve_on_path(name, &shell.path_var()) {
                io.out_str(&format!("{}\n", path.display()));
            } else {
                status = 1;
            }
        }
        return Ok(status);
    }
    if rest.is_empty() {
        return Ok(0);
    }
    let name = rest[0].clone();
    if let Some(result) = run_builtin(shell, io, &name, &rest[1..]) {
        return result;
    }
    if let Some(result) = super::applets::run_applet(shell, io, &name, &rest[1..]) {
        return result;
    }
    shell.spawn_external(&name, &rest[1..], &[], io)
}

/* ---------- test / [ ] / [[ ]] ---------- */

fn test_command(shell: &mut Shell, io: &Io, words: &[String], patterns: bool) -> ExecResult {
    match eval_condition_in(shell, words, patterns) {
        Ok(true) => Ok(0),
        Ok(false) => Ok(1),
        Err(text) => {
            io.err_str(&format!("test: {text}\n"));
            Ok(2)
        }
    }
}

/// Evaluate a `test` / `[[ ]]` expression with full shell context: relative file paths
/// resolve against `shell.cwd`, `-v` checks variables, `=~` populates `BASH_REMATCH`,
/// and `shopt -s nocasematch` applies to `==`/`!=`/`=~`.
pub fn eval_condition_in(
    shell: &mut Shell,
    words: &[String],
    patterns: bool,
) -> Result<bool, String> {
    if words.is_empty() {
        return Ok(false);
    }
    let mut parser = CondParser {
        shell,
        words,
        at: 0,
        patterns,
    };
    let value = parser.parse_or()?;
    if parser.at != words.len() {
        let unexpected = words
            .get(parser.at)
            .cloned()
            .unwrap_or_else(|| "end of expression".to_owned());
        return Err(format!("unexpected `{unexpected}`"));
    }
    Ok(value)
}

struct CondParser<'a> {
    shell: &'a mut Shell,
    words: &'a [String],
    at: usize,
    patterns: bool,
}

impl<'a> CondParser<'a> {
    fn peek(&self) -> Option<&String> {
        self.words.get(self.at)
    }
    fn is(&self, text: &str) -> bool {
        self.peek().map(String::as_str) == Some(text)
    }

    fn parse_or(&mut self) -> Result<bool, String> {
        let mut left = self.parse_and()?;
        while self.is("||") || (!self.patterns && self.is("-o")) {
            self.at += 1;
            let right = self.parse_and()?;
            left = left || right;
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<bool, String> {
        let mut left = self.parse_unary_top()?;
        while self.is("&&") || (!self.patterns && self.is("-a")) {
            self.at += 1;
            let right = self.parse_unary_top()?;
            left = left && right;
        }
        Ok(left)
    }

    fn parse_unary_top(&mut self) -> Result<bool, String> {
        if self.is("!") {
            self.at += 1;
            return Ok(!self.parse_unary_top()?);
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<bool, String> {
        if self.is("(") {
            self.at += 1;
            let value = self.parse_or()?;
            if !self.is(")") {
                return Err("expected `)`".into());
            }
            self.at += 1;
            return Ok(value);
        }
        if let Some(word) = self.peek() {
            if word.starts_with('-') && word.len() == 2 {
                let op = word.clone();
                if matches!(
                    op.as_str(),
                    "-e" | "-a"
                        | "-f"
                        | "-d"
                        | "-L"
                        | "-h"
                        | "-r"
                        | "-w"
                        | "-x"
                        | "-s"
                        | "-z"
                        | "-n"
                        | "-v"
                        | "-t"
                        | "-p"
                        | "-S"
                        | "-b"
                        | "-c"
                        | "-O"
                        | "-G"
                ) {
                    if self.words.get(self.at + 1).is_some() {
                        self.at += 2;
                        return unary(self.shell, &op, &self.words[self.at - 1]);
                    }
                    self.at += 1;
                    return Ok(true);
                }
            }
        }
        let left = self.words.get(self.at).cloned().ok_or("missing operand")?;
        self.at += 1;
        let op = match self.peek() {
            Some(op)
                if matches!(
                    op.as_str(),
                    "=" | "=="
                        | "!="
                        | "=~"
                        | "<"
                        | ">"
                        | "-eq"
                        | "-ne"
                        | "-lt"
                        | "-le"
                        | "-gt"
                        | "-ge"
                        | "-nt"
                        | "-ot"
                        | "-ef"
                ) =>
            {
                let op = op.clone();
                self.at += 1;
                op
            }
            _ => {
                return Ok(!left.is_empty());
            }
        };
        let right = self
            .words
            .get(self.at)
            .cloned()
            .ok_or_else(|| format!("missing operand after {op}"))?;
        self.at += 1;
        binary(self.shell, &left, &op, &right, self.patterns)
    }
}

fn unary(shell: &Shell, op: &str, operand: &str) -> Result<bool, String> {
    match op {
        "-z" => Ok(operand.is_empty()),
        "-n" => Ok(!operand.is_empty()),
        "-v" => {
            if let Some((base, index)) = super::expand::split_subscript(operand) {
                if let Some(entries) = shell.assoc.get(base) {
                    return Ok(entries.iter().any(|(k, _)| k == index));
                }
                if let (Some(items), Ok(i)) = (shell.arrays.get(base), index.parse::<usize>()) {
                    return Ok(i < items.len());
                }
                return Ok(false);
            }
            Ok(shell.get_var(operand).is_some()
                || shell.arrays.contains_key(operand)
                || shell.assoc.contains_key(operand))
        }
        "-t" => {
            let fd = operand.parse::<i32>().unwrap_or(-1);
            if fd == 0 {
                Ok(super::sysinfo::stdin_is_terminal())
            } else {
                Ok(false)
            }
        }
        _ => {
            let path = shell.resolve_working_path(operand);
            let sym_meta = path.symlink_metadata();
            let meta = path.metadata();
            match op {
                "-L" | "-h" => Ok(sym_meta.map(|m| m.file_type().is_symlink()).unwrap_or(false)),
                "-e" | "-a" => Ok(meta.is_ok() || sym_meta.is_ok()),
                "-f" => Ok(meta.map(|m| m.is_file()).unwrap_or(false)),
                "-d" => Ok(meta.map(|m| m.is_dir()).unwrap_or(false)),
                "-s" => Ok(meta.map(|m| m.len() > 0).unwrap_or(false)),
                "-r" | "-x" | "-O" | "-G" => Ok(meta.is_ok()),
                "-w" => Ok(meta.map(|m| !m.permissions().readonly()).unwrap_or(false)),
                "-p" | "-S" | "-b" | "-c" => Ok(false),
                other => Err(format!("unsupported operator {other}")),
            }
        }
    }
}

fn binary(
    shell: &mut Shell,
    left: &str,
    op: &str,
    right: &str,
    patterns: bool,
) -> Result<bool, String> {
    let nocase = patterns && shell.shopt_nocasematch;
    match op {
        "=" | "==" => {
            if patterns && (right.contains('*') || right.contains('?') || right.contains('[')) {
                Ok(super::glob::glob_match_raw_icase(right, left, nocase))
            } else if nocase {
                Ok(left.eq_ignore_ascii_case(right))
            } else {
                Ok(left == right)
            }
        }
        "!=" => {
            if patterns && (right.contains('*') || right.contains('?') || right.contains('[')) {
                Ok(!super::glob::glob_match_raw_icase(right, left, nocase))
            } else if nocase {
                Ok(!left.eq_ignore_ascii_case(right))
            } else {
                Ok(left != right)
            }
        }
        "=~" => {
            let regex = super::regexlite::Regex::compile(right, true, nocase)?;
            match regex.find(left) {
                Some(found) => {
                    let mut matches = vec![left[found.start..found.end].to_owned()];
                    for group in found.groups.iter().skip(1) {
                        match group {
                            Some((s, e)) => matches.push(left[*s..*e].to_owned()),
                            None => matches.push(String::new()),
                        }
                    }
                    shell.arrays.insert("BASH_REMATCH".to_owned(), matches);
                    Ok(true)
                }
                None => {
                    shell.arrays.remove("BASH_REMATCH");
                    Ok(false)
                }
            }
        }
        "<" => Ok(left < right),
        ">" => Ok(left > right),
        "-nt" | "-ot" | "-ef" => {
            let lp = shell.resolve_working_path(left);
            let rp = shell.resolve_working_path(right);
            if op == "-ef" {
                let lc = std::fs::canonicalize(&lp).ok();
                let rc = std::fs::canonicalize(&rp).ok();
                return Ok(lc.is_some() && lc == rc);
            }
            let lm = std::fs::metadata(&lp).and_then(|m| m.modified()).ok();
            let rm = std::fs::metadata(&rp).and_then(|m| m.modified()).ok();
            match (lm, rm) {
                (Some(a), Some(b)) => Ok(if op == "-nt" { a > b } else { a < b }),
                (Some(_), None) => Ok(op == "-nt"),
                (None, Some(_)) => Ok(op == "-ot"),
                (None, None) => Ok(false),
            }
        }
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let a: i64 = left
                .parse()
                .map_err(|_| format!("{left}: integer expected"))?;
            let b: i64 = right
                .parse()
                .map_err(|_| format!("{right}: integer expected"))?;
            Ok(match op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                _ => a >= b,
            })
        }
        other => Err(format!("unsupported operator {other}")),
    }
}
