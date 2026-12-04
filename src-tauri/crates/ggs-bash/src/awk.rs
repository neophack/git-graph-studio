//! The `awk` applet — full-featured awk interpreter: patterns and actions
//! (`BEGIN`/`END`), `$n` fields with assignment, associative arrays, arithmetic &
//! string expressions, `print`/`printf` (with `>`/`>>` redirection), `sub`/`gsub`/`gensub`,
//! `match` (`RSTART`/`RLENGTH`), `split`/`substr`/`index`/`sprintf`, `if`/`while`/`do-while`/`for`/`for-in`,
//! user-defined functions (`function`/`func`: every parameter a local of its own call —
//! scalars copied in, arrays shared with the caller — recursion & `return`, and `exit` /
//! `next` inside one reaching the main loop), `getline` (`getline`, `getline var`,
//! `getline [var] < file`), `system(cmd)`, `next`, `exit`, `-F`, `-f` and `-v`.

use std::collections::HashMap;

use super::exec::{ExecResult, Io, Shell};
use super::regexlite::Regex;

/// The call depth a program may reach. gawk's ceiling is the machine stack's; one awk
/// level costs this interpreter several kilobytes of Rust stack (a call body with a few
/// nested expressions measures 4–8 KB a level, and a 1 MiB thread — the smallest a
/// shell's executor could run on — overflows between 128 and 256 such levels), and an
/// overflow takes the whole process, not the script. Past the ceiling a runaway
/// recursion is reported on stderr with status 2, never a wrong answer.
const MAX_CALL_DEPTH: usize = 64;

/* ---------- Values ---------- */

#[derive(Debug, Clone)]
pub enum Val {
    Num(f64),
    Str(String),
}

impl Val {
    fn num(value: f64) -> Val {
        Val::Num(value)
    }
    fn str(text: &str) -> Val {
        Val::Str(text.to_owned())
    }
    fn to_num(&self) -> f64 {
        match self {
            Val::Num(n) => *n,
            Val::Str(text) => numeric_prefix(text.trim()),
        }
    }
    fn to_str(&self) -> String {
        match self {
            Val::Num(n) => format_number(*n),
            Val::Str(text) => text.clone(),
        }
    }
    fn truthy(&self) -> bool {
        match self {
            Val::Num(n) => *n != 0.0,
            Val::Str(text) => !text.is_empty() && text != "0",
        }
    }
}

fn numeric_prefix(text: &str) -> f64 {
    let bytes: Vec<char> = text.chars().collect();
    let mut end = 0;
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut index = 0;
    if index < bytes.len() && (bytes[index] == '+' || bytes[index] == '-') {
        index += 1;
    }
    while index < bytes.len() {
        let c = bytes[index];
        if c.is_ascii_digit() {
            seen_digit = true;
        } else if c == '.' && !seen_dot {
            seen_dot = true;
        } else {
            break;
        }
        index += 1;
        end = index;
    }
    if !seen_digit {
        return 0.0;
    }
    // An exponent tail (1e3) belongs to the number.
    if index < bytes.len() && (bytes[index] == 'e' || bytes[index] == 'E') {
        let mut scan = index + 1;
        if scan < bytes.len() && (bytes[scan] == '+' || bytes[scan] == '-') {
            scan += 1;
        }
        let mut exponent_digits = false;
        while scan < bytes.len() && bytes[scan].is_ascii_digit() {
            scan += 1;
            exponent_digits = true;
        }
        if exponent_digits {
            end = scan;
        }
    }
    let candidate: String = bytes[..end].iter().collect();
    candidate.parse().unwrap_or(0.0)
}

fn looks_numeric(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    numeric_prefix(trimmed).to_string() == trimmed || trimmed.parse::<f64>().is_ok()
}

fn format_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e16 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/* ---------- The AST ---------- */

#[derive(Debug, Clone)]
enum Expr {
    Num(f64),
    Str(String),
    Var(String),
    Field(Box<Expr>),
    Index {
        name: String,
        key: Box<Expr>,
    },
    Regex(String),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
    },
    Assign {
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Incr {
        target: Box<Expr>,
        delta: f64,
    },
    PreIncr {
        target: Box<Expr>,
        delta: f64,
    },
    Ternary {
        cond: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    In {
        key: Box<Expr>,
        array: String,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
    Getline {
        var: Option<String>,
        file: Option<Box<Expr>>,
    },
    Group(Box<Expr>),
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    Match,
    NotMatch,
}

#[derive(Debug, Clone, Copy)]
enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone)]
enum Stmt {
    Expr(Expr),
    Print {
        args: Vec<Expr>,
        redirect: Option<(String, Expr)>,
    },
    Printf {
        format: Expr,
        args: Vec<Expr>,
        redirect: Option<(String, Expr)>,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        otherwise: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    DoWhile {
        body: Vec<Stmt>,
        cond: Expr,
    },
    For {
        init: Expr,
        cond: Option<Expr>,
        step: Expr,
        body: Vec<Stmt>,
    },
    ForIn {
        var: String,
        array: String,
        body: Vec<Stmt>,
    },
    Block(Vec<Stmt>),
    Next,
    Exit(Option<Expr>),
    Return(Option<Expr>),
    Break,
    Continue,
    Delete {
        array: String,
        key: Option<Expr>,
    },
}

#[derive(Debug, Clone)]
struct UserFunc {
    params: Vec<String>,
    body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
enum Pattern {
    Always,
    Begin,
    End,
    Expr(Expr),
}

#[derive(Debug, Clone)]
struct Rule {
    pattern: Pattern,
    body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
struct Program {
    rules: Vec<Rule>,
    funcs: HashMap<String, UserFunc>,
}

/* ---------- The interpreter state ---------- */

#[derive(Debug, Clone)]
enum Flow {
    Normal,
    Next,
    Exit(i32),
    Return(Val),
    Break,
    Continue,
}

/// What a function's formal parameter is bound to for one call.
#[derive(Debug, Clone)]
enum Binding {
    /// A scalar argument, copied in.
    Scalar(Val),
    /// An argument that named an array: the key of the array it shares in `arrays`.
    Array(String),
    /// An argument that named an untyped global — never assigned, never an array: a
    /// scalar until the function's first array use, which makes it the caller's array.
    Untyped(String),
    /// A formal parameter no argument came for (the extra locals): empty on every call.
    Local,
}

/// One call's frame: its formal parameters, by name.
type Frame = HashMap<String, Binding>;

/// The open input — the main loop's next record and a bare `getline`'s come from it.
struct Input {
    text: String,
    at: usize,
}

struct Interp<'a> {
    shell: &'a mut Shell,
    io: &'a Io,
    /// The globals. A function's parameters never live here — they are its frame's.
    vars: HashMap<String, Val>,
    /// Every array by its storage key: a global array under its own name, an array of
    /// one call's own under a key no source name spells (`\0N`, `fresh_array_key`).
    arrays: HashMap<String, HashMap<String, Val>>,
    /// The live calls' frames, the innermost last.
    frames: Vec<Frame>,
    /// The `exit` / `next` a function call parked on its way out: the expression cannot
    /// carry it, so it waits here for the statement that observes it.
    pending: Option<Flow>,
    next_array: usize,
    input: Option<Input>,
    fields: Vec<String>,
    rules: &'a [Rule],
    funcs: &'a HashMap<String, UserFunc>,
    getline_files: HashMap<String, (Vec<String>, usize)>,
    call_depth: usize,
    exiting: Option<i32>,
    rand_state: u64,
}

pub fn run_awk(shell: &mut Shell, io: &Io, args: &[String]) -> ExecResult {
    let mut separator = " ".to_owned();
    let mut assignments: Vec<(String, String)> = Vec::new();
    let mut program: Option<String> = Vec::new().pop();
    let mut files: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            index += 1;
            continue;
        }
        if let Some(body) = arg.strip_prefix("-F") {
            separator = if body.is_empty() {
                " ".to_owned()
            } else {
                unescape_common(body)
            };
        } else if arg == "-F" {
            index += 1;
            if let Some(next) = args.get(index) {
                separator = unescape_common(next);
            }
        } else if let Some(body) = arg.strip_prefix("-f") {
            let prog_file = if body.is_empty() {
                index += 1;
                args.get(index).cloned()
            } else {
                Some(body.to_owned())
            };
            if let Some(pf) = prog_file {
                let resolved = shell.resolve_working_path(&pf);
                match std::fs::read_to_string(&resolved) {
                    Ok(text) => {
                        let existing = program.get_or_insert_with(String::new);
                        if !existing.is_empty() {
                            existing.push('\n');
                        }
                        existing.push_str(&text);
                    }
                    Err(error) => {
                        io.err_str(&format!("awk: {pf}: {error}\n"));
                        return Ok(2);
                    }
                }
            }
        } else if let Some(body) = arg.strip_prefix("-v") {
            // `-v var=val` rides one argument; bare `-v` takes the next one.
            let assignment = if body.is_empty() {
                index += 1;
                args.get(index).cloned()
            } else {
                Some(body.to_owned())
            };
            if let Some((name, value)) = assignment.as_deref().and_then(|text| text.split_once('='))
            {
                assignments.push((name.to_owned(), value.to_owned()));
            }
        } else if program.is_none() && !arg.starts_with('-') {
            program = Some(arg.clone());
        } else if program.is_some() {
            files.push(arg.clone());
        }
        index += 1;
    }
    let Some(program) = program else {
        io.err_str("awk: a program is required\n");
        return Ok(2);
    };
    let parsed = match parse_program(&program) {
        Ok(parsed) => parsed,
        Err(error) => {
            io.err_str(&format!("awk: {error}\n"));
            return Ok(2);
        }
    };
    let rules = &parsed.rules;
    let mut interp = Interp {
        shell,
        io,
        vars: HashMap::new(),
        arrays: HashMap::new(),
        frames: Vec::new(),
        pending: None,
        next_array: 0,
        input: None,
        fields: vec![String::new()],
        rules,
        funcs: &parsed.funcs,
        getline_files: HashMap::new(),
        call_depth: 0,
        exiting: None,
        rand_state: 0x9e37_79b9_7f4a_7c15,
    };
    interp.vars.insert("FS".to_owned(), Val::str(&separator));
    interp.vars.insert("OFS".to_owned(), Val::str(" "));
    interp.vars.insert("ORS".to_owned(), Val::str("\n"));
    // The -v assignments ride AFTER the defaults, GNU's own order —
    // `-v OFS=:` must survive the builtin defaults.
    for (name, value) in assignments {
        interp.vars.insert(name, Val::str(&value));
    }
    interp.vars.insert("NR".to_owned(), Val::num(0.0));
    interp.vars.insert("FNR".to_owned(), Val::num(0.0));
    interp.vars.insert("FILENAME".to_owned(), Val::str(""));

    // BEGIN, the records, END — an early exit cutting straight to END.
    let mut status = 0;
    for rule in rules {
        if matches!(rule.pattern, Pattern::Begin) {
            if let Flow::Exit(code) = interp.run_body(&rule.body) {
                status = code;
                interp.exiting = Some(code);
                // `exit` ends the phase: no later BEGIN rule runs.
                break;
            }
        }
    }
    if interp.exiting.is_none() {
        if files.is_empty() {
            let mut io = interp.io.clone();
            let text = io.read_all_stdin();
            if let Some(code) = interp.run_input("-", text) {
                status = code;
            }
        } else {
            // Each file as its turn comes — one the walk cannot read is reported and
            // skipped, the run ending with status 2.
            for file in &files {
                let path = interp.shell.resolve_working_path(file);
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(error) => {
                        interp.io.err_str(&format!("awk: {file}: {error}\n"));
                        status = 2;
                        continue;
                    }
                };
                // A rule's `exit` ends the whole run, not this file alone.
                if let Some(code) = interp.run_input(file, text) {
                    status = code;
                    break;
                }
            }
        }
    }
    for rule in rules {
        if matches!(rule.pattern, Pattern::End) {
            if let Flow::Exit(code) = interp.run_body(&rule.body) {
                status = code;
                break;
            }
        }
    }
    if let Some(code) = interp.exiting {
        status = code;
    }
    Ok(status)
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    // Every line is a record — an empty one included (`awk '{print NR}'` counts
    // blank lines); split_inclusive never yields a trailing empty artifact.
    text.split_inclusive('\n')
        .map(|line| line.trim_end_matches(['\n', '\r']))
}

fn unescape_common(text: &str) -> String {
    super::builtins::unescape(text)
}

impl<'a> Interp<'a> {
    fn set_record(&mut self, line: &str) {
        self.fields = vec![line.to_owned()];
        let separator = self
            .vars
            .get("FS")
            .map(|v| v.to_str())
            .unwrap_or_else(|| " ".to_owned());
        let parts: Vec<String> = if separator == " " {
            line.split_whitespace().map(str::to_owned).collect()
        } else if separator.len() == 1 {
            line.split(separator.as_str()).map(str::to_owned).collect()
        } else {
            match Regex::compile(&separator, true, false) {
                Ok(regex) => regex.split(line),
                Err(_) => line.split_whitespace().map(str::to_owned).collect(),
            }
        };
        self.fields.extend(parts);
        self.vars
            .insert("NF".to_owned(), Val::num((self.fields.len() - 1) as f64));
    }

    fn rebuild_record(&mut self) {
        let joined = self.fields[1..].join(
            &self
                .vars
                .get("OFS")
                .map(|v| v.to_str())
                .unwrap_or_else(|| " ".to_owned()),
        );
        // `$1 = "x"` rebuilds $0 but leaves $1..$NF addressable afterwards.
        self.fields[0] = joined;
    }

    fn record(&mut self, line: &str, name: &str) -> Flow {
        self.set_record(line);
        self.count_record();
        self.vars.insert("FILENAME".to_owned(), Val::str(name));
        self.run_rules()
    }

    /// The rules over every record of one input. `Some(code)` when a rule's `exit` ended
    /// the run with that status.
    fn run_input(&mut self, name: &str, text: String) -> Option<i32> {
        self.vars.insert("FNR".to_owned(), Val::num(0.0));
        self.input = Some(Input { text, at: 0 });
        // A bare `getline` inside a rule reads ahead of this pull; the loop picks up
        // after whatever it took.
        while let Some(line) = self.pull() {
            if let Flow::Exit(code) = self.record(&line, name) {
                self.input = None;
                return Some(code);
            }
        }
        self.input = None;
        None
    }

    /// NR and FNR move together — for a record the main loop took and for one a bare
    /// `getline` read alike.
    fn count_record(&mut self) {
        for name in ["NR", "FNR"] {
            let count = self.vars.get(name).map(|v| v.to_num()).unwrap_or(0.0) + 1.0;
            self.vars.insert(name.to_owned(), Val::num(count));
        }
    }

    /// The next record of the open input — the main loop's pull, and what a bare
    /// `getline` reads ahead of it. `None` at the end of the open file.
    fn pull(&mut self) -> Option<String> {
        let input = self.input.as_mut()?;
        if input.at >= input.text.len() {
            return None;
        }
        let rest = &input.text[input.at..];
        let end = rest.find('\n').map_or(rest.len(), |at| at + 1);
        input.at += end;
        Some(rest[..end].trim_end_matches(['\n', '\r']).to_owned())
    }

    /* ---------- names: the globals, and the live calls' frames over them ---------- */

    /// The running call's binding of a name — `None` for a global. Only the innermost
    /// frame's: awk's names are two-level, a function's own parameters over the globals,
    /// so an outer call's parameter never shadows a global for a function it called.
    fn local(&self, name: &str) -> Option<&Binding> {
        self.frames.last().and_then(|frame| frame.get(name))
    }

    /// A name's scalar value: the innermost binding's, else the global's — an unassigned
    /// name, an array read as a scalar and an unbound extra parameter all read empty.
    fn scalar(&self, name: &str) -> Val {
        if let Some(binding) = self.local(name) {
            return match binding {
                Binding::Scalar(value) => value.clone(),
                _ => Val::Str(String::new()),
            };
        }
        match name {
            "NF" => Val::num((self.fields.len() - 1) as f64),
            _ => self
                .vars
                .get(name)
                .cloned()
                .unwrap_or(Val::Str(String::new())),
        }
    }

    /// A scalar assignment: to the innermost binding — a formal parameter of the
    /// running call — or, for any other name, to the global. (A parameter holding an
    /// array keeps it; awk refuses the mix, this interpreter ignores the write.)
    fn set_scalar(&mut self, name: &str, value: Val) {
        let binding = match self.frames.last_mut() {
            Some(frame) => match frame.get_mut(name) {
                Some(binding @ (Binding::Scalar(_) | Binding::Untyped(_) | Binding::Local)) => binding,
                Some(Binding::Array(_)) | None => {
                    self.vars.insert(name.to_owned(), value);
                    return;
                }
            },
            None => {
                self.vars.insert(name.to_owned(), value);
                return;
            }
        };
        *binding = Binding::Scalar(value);
    }

    /// What a bare name passed as an argument denotes here — what the callee's
    /// parameter is bound to.
    fn binding_of(&self, name: &str) -> Binding {
        if let Some(binding) = self.local(name) {
            return binding.clone();
        }
        if self.arrays.contains_key(name) {
            return Binding::Array(name.to_owned());
        }
        match self.vars.get(name) {
            Some(value) => Binding::Scalar(value.clone()),
            None => Binding::Untyped(name.to_owned()),
        }
    }

    /// A storage key no source name spells, for an array of one call's own.
    fn fresh_array_key(&mut self) -> String {
        self.next_array += 1;
        format!("\0{}", self.next_array)
    }

    /// The array a name denotes, for an array use (`a[k]`, `k in a`, `for (k in a)`,
    /// `delete a`, `split(s, a)`): the innermost binding's — a formal parameter shares
    /// the caller's array, an unbound one becomes an array here, an untyped global's
    /// name its caller's own — or the global array of that name, made on first use.
    fn array_key(&mut self, name: &str) -> String {
        let promoted = match self.local(name) {
            Some(Binding::Array(key)) => return key.clone(),
            Some(Binding::Untyped(owner)) => owner.clone(),
            // A parameter that holds a scalar (or nothing) used as an array: awk refuses
            // the mix for a scalar; this call gets an array of its own either way.
            Some(Binding::Scalar(_)) | Some(Binding::Local) => self.fresh_array_key(),
            None => return name.to_owned(),
        };
        self.arrays.entry(promoted.clone()).or_default();
        if let Some(binding) = self.frames.last_mut().and_then(|frame| frame.get_mut(name)) {
            *binding = Binding::Array(promoted.clone());
        }
        promoted
    }

    /// `Flow::Normal`, or the escape a function call parked while evaluating — taken
    /// here, so the statement or body that observes it carries it the rest of the way.
    fn escape(&mut self) -> Flow {
        self.pending.take().unwrap_or(Flow::Normal)
    }

    fn run_rules(&mut self) -> Flow {
        for rule in self.rules {
            let hit = match &rule.pattern {
                // BEGIN/END run in their own phases, never per record.
                Pattern::Begin | Pattern::End => continue,
                Pattern::Always => true,
                Pattern::Expr(expr) => match expr {
                    Expr::Regex(pattern) => self
                        .record_text()
                        .and_then(|text| {
                            Regex::compile(pattern, true, false)
                                .ok()
                                .map(|re| re.is_match(&text))
                        })
                        .unwrap_or(false),
                    other => self
                        .eval(other)
                        .map(|value| value.truthy())
                        .unwrap_or(false),
                },
            };
            // A function the pattern called may have parked an `exit` / `next`.
            let parked = self.escape();
            if !matches!(parked, Flow::Normal) {
                return parked;
            }
            if !hit {
                continue;
            }
            match self.run_body(&rule.body) {
                // Every matching rule runs per record — a normal finish falls
                // through to the next rule, only the escapes abandon it.
                Flow::Normal => {}
                // `next` abandons the RECORD, not just this rule.
                Flow::Next => return Flow::Next,
                other => return other,
            }
        }
        Flow::Normal
    }

    fn record_text(&self) -> Option<String> {
        self.fields.first().cloned()
    }

    fn run_body(&mut self, body: &[Stmt]) -> Flow {
        for stmt in body {
            // A call inside the previous statement (or a loop's condition) may have
            // parked an `exit` / `next`: nothing further runs.
            let parked = self.escape();
            if !matches!(parked, Flow::Normal) {
                return parked;
            }
            match self.run_stmt(stmt) {
                Flow::Normal => {}
                other => return other,
            }
        }
        self.escape()
    }

    fn run_stmt(&mut self, stmt: &Stmt) -> Flow {
        match stmt {
            Stmt::Expr(expr) => {
                let _ = self.eval(expr);
                Flow::Normal
            }
            Stmt::Print { args, redirect } => {
                let mut pieces = Vec::new();
                for arg in args {
                    pieces.push(self.eval(arg).map(|v| v.to_str()).unwrap_or_default());
                    // A call among the arguments parked an `exit` / `next`: nothing prints.
                    if let Some(flow) = self.pending.take() {
                        return flow;
                    }
                }
                let separator = self
                    .vars
                    .get("OFS")
                    .map(|v| v.to_str())
                    .unwrap_or_else(|| " ".to_owned());
                let terminator = self
                    .vars
                    .get("ORS")
                    .map(|v| v.to_str())
                    .unwrap_or_else(|| "\n".to_owned());
                let text = format!("{}{}", pieces.join(&separator), terminator);
                self.emit(&text, redirect);
                Flow::Normal
            }
            Stmt::Printf {
                format,
                args,
                redirect,
            } => {
                let format = self.eval(format).map(|v| v.to_str()).unwrap_or_default();
                let mut values = Vec::with_capacity(args.len());
                for arg in args {
                    values.push(self.eval(arg).unwrap_or(Val::num(0.0)));
                    if let Some(flow) = self.pending.take() {
                        return flow;
                    }
                }
                let text = sprintf(&format, &values);
                self.emit(&text, redirect);
                Flow::Normal
            }
            Stmt::If {
                cond,
                then,
                otherwise,
            } => {
                if self.eval(cond).map(|v| v.truthy()).unwrap_or(false) {
                    self.run_body(then)
                } else {
                    self.run_body(otherwise)
                }
            }
            Stmt::While { cond, body } => {
                while self.eval(cond).map(|v| v.truthy()).unwrap_or(false) {
                    match self.run_body(body) {
                        Flow::Break => break,
                        Flow::Continue | Flow::Normal => continue,
                        other => return other,
                    }
                }
                Flow::Normal
            }
            Stmt::DoWhile { body, cond } => {
                loop {
                    match self.run_body(body) {
                        Flow::Break => break,
                        Flow::Continue | Flow::Normal => {}
                        other => return other,
                    }
                    if !self.eval(cond).map(|v| v.truthy()).unwrap_or(false) {
                        break;
                    }
                }
                Flow::Normal
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
            } => {
                let _ = self.eval(init);
                loop {
                    let keep_going = cond
                        .as_ref()
                        .map(|c| self.eval(c).map(|v| v.truthy()).unwrap_or(false))
                        .unwrap_or(true);
                    if !keep_going {
                        break;
                    }
                    match self.run_body(body) {
                        Flow::Break => break,
                        Flow::Continue => {}
                        Flow::Normal => {}
                        other => return other,
                    }
                    let _ = self.eval(step);
                }
                Flow::Normal
            }
            Stmt::ForIn { var, array, body } => {
                let store = self.array_key(array);
                let keys: Vec<String> = self
                    .arrays
                    .get(&store)
                    .map(|map| map.keys().cloned().collect())
                    .unwrap_or_default();
                for key in keys {
                    self.set_scalar(var, Val::str(&key));
                    match self.run_body(body) {
                        Flow::Break => break,
                        Flow::Continue | Flow::Normal => {}
                        other => return other,
                    }
                }
                Flow::Normal
            }
            Stmt::Block(body) => self.run_body(body),
            Stmt::Next => Flow::Next,
            Stmt::Exit(code) => {
                let code = code
                    .as_ref()
                    .and_then(|expr| self.eval(expr).ok())
                    .map(|v| v.to_num() as i32)
                    .unwrap_or(0);
                self.exiting = Some(code);
                Flow::Exit(code)
            }
            Stmt::Return(expr) => {
                let val = expr
                    .as_ref()
                    .and_then(|e| self.eval(e).ok())
                    .unwrap_or(Val::Str(String::new()));
                Flow::Return(val)
            }
            Stmt::Break => Flow::Break,
            Stmt::Continue => Flow::Continue,
            Stmt::Delete { array, key } => {
                let store = self.array_key(array);
                match key {
                    Some(key) => {
                        if let Ok(value) = self.eval(key) {
                            if let Some(map) = self.arrays.get_mut(&store) {
                                map.remove(&value.to_str());
                            }
                        }
                    }
                    None => {
                        self.arrays.remove(&store);
                    }
                }
                Flow::Normal
            }
        }
    }

    fn emit(&mut self, text: &str, redirect: &Option<(String, Expr)>) {
        match redirect {
            None => self.io.out_str(text),
            Some((kind, target)) => {
                let path = self.eval(target).map(|v| v.to_str()).unwrap_or_default();
                let path = self.shell.resolve_working_path(&path);
                let append = kind == ">>";
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .append(append)
                    .truncate(!append)
                    .open(&path)
                {
                    use std::io::Write;
                    let _ = file.write_all(text.as_bytes());
                }
            }
        }
    }

    fn field(&self, index: usize) -> Val {
        if index == 0 {
            Val::str(self.fields.first().map(String::as_str).unwrap_or(""))
        } else {
            Val::str(self.fields.get(index).map(String::as_str).unwrap_or(""))
        }
    }

    fn eval(&mut self, expr: &Expr) -> Result<Val, String> {
        match expr {
            Expr::Num(n) => Ok(Val::Num(*n)),
            Expr::Str(text) => Ok(Val::Str(unescape_common(text))),
            Expr::Var(name) => Ok(self.scalar(name)),
            Expr::Field(index) => {
                let at = self.eval(index)?.to_num();
                if at < 0.0 {
                    return Err("negative field index".into());
                }
                Ok(self.field(at as usize))
            }
            Expr::Index { name, key } => {
                let key = self.eval(key)?.to_str();
                let store = self.array_key(name);
                Ok(self
                    .arrays
                    .get(&store)
                    .and_then(|map| map.get(&key))
                    .cloned()
                    .unwrap_or(Val::Str(String::new())))
            }
            Expr::Regex(pattern) => {
                let regex = Regex::compile(pattern, true, false)?;
                Ok(Val::num(f64::from(
                    regex.is_match(&self.record_text().unwrap_or_default()),
                )))
            }
            Expr::Group(inner) => self.eval(inner),
            Expr::Unary { op, operand } => {
                let value = self.eval(operand)?;
                Ok(match op {
                    UnOp::Neg => Val::num(-value.to_num()),
                    UnOp::Not => Val::num(f64::from(!value.truthy())),
                })
            }
            Expr::Incr { target, delta } => {
                let current = self.eval(target)?.to_num();
                let next = current + delta;
                self.assign(target, Val::num(next))?;
                // Postfix semantics: the expression's value is the ORIGINAL one.
                Ok(Val::num(current))
            }
            Expr::PreIncr { target, delta } => {
                let next = self.eval(target)?.to_num() + delta;
                self.assign(target, Val::num(next))?;
                Ok(Val::num(next))
            }
            Expr::Ternary {
                cond,
                then,
                otherwise,
            } => {
                if self.eval(cond)?.truthy() {
                    self.eval(then)
                } else {
                    self.eval(otherwise)
                }
            }
            Expr::In { key, array } => {
                let key = self.eval(key)?.to_str();
                let store = self.array_key(array);
                Ok(Val::num(f64::from(
                    self.arrays
                        .get(&store)
                        .map(|map| map.contains_key(&key))
                        .unwrap_or(false),
                )))
            }
            Expr::Call { name, args } => self.call(name, args),
            Expr::Getline { var, file } => self.exec_getline(var.as_deref(), file.as_deref()),
            Expr::Assign { target, value } => {
                let value = self.eval(value)?;
                self.assign(target, value.clone())?;
                Ok(value)
            }
            Expr::Binary { op, left, right } => {
                let short = match op {
                    BinOp::And => Some(self.eval(left)?.truthy()),
                    BinOp::Or => Some(!self.eval(left)?.truthy()),
                    _ => None,
                };
                if let Some(skip) = short {
                    if skip {
                        return self.eval(right);
                    }
                    return Ok(Val::num(f64::from(matches!(op, BinOp::Or))));
                }
                let l = self.eval(left)?;
                // A bare regex operand is its pattern text (`x ~ /re/`, sub(/re/,...)).
                let r = match right.as_ref() {
                    Expr::Regex(pattern) => Val::str(pattern),
                    _ => self.eval(right)?,
                };
                match op {
                    BinOp::Concat => Ok(Val::str(&format!("{}{}", l.to_str(), r.to_str()))),
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                        let (a, b) = (l.to_num(), r.to_num());
                        let value = match op {
                            BinOp::Add => a + b,
                            BinOp::Sub => a - b,
                            BinOp::Mul => a * b,
                            BinOp::Div => {
                                if b == 0.0 {
                                    return Err("division by zero in awk".into());
                                }
                                a / b
                            }
                            BinOp::Mod => {
                                if b == 0.0 {
                                    return Err("division by zero in awk".into());
                                }
                                a % b
                            }
                            _ => a.powf(b),
                        };
                        Ok(Val::num(value))
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        let hit = compare(&l, &r, *op)?;
                        Ok(Val::num(f64::from(hit)))
                    }
                    BinOp::Match | BinOp::NotMatch => {
                        let regex = Regex::compile(&r.to_str(), true, false)?;
                        let hit = regex.is_match(&l.to_str());
                        Ok(Val::num(f64::from(if matches!(op, BinOp::Match) {
                            hit
                        } else {
                            !hit
                        })))
                    }
                    BinOp::And | BinOp::Or => unreachable!("handled above"),
                }
            }
        }
    }

    fn assign(&mut self, target: &Expr, value: Val) -> Result<(), String> {
        match target {
            Expr::Var(name) => {
                self.set_scalar(name, value);
                Ok(())
            }
            Expr::Field(index) => {
                let at = self.eval(index)?.to_num() as usize;
                if self.fields.is_empty() {
                    self.fields.push(String::new());
                }
                while self.fields.len() <= at {
                    self.fields.push(String::new());
                }
                self.fields[at] = value.to_str();
                self.rebuild_record();
                Ok(())
            }
            Expr::Index { name, key } => {
                let key = self.eval(key)?.to_str();
                let store = self.array_key(name);
                self.arrays
                    .entry(store)
                    .or_default()
                    .insert(key, value);
                Ok(())
            }
            _ => Err("not assignable".into()),
        }
    }

    fn call(&mut self, name: &str, args: &[Expr]) -> Result<Val, String> {
        let value = |interp: &mut Interp, index: usize| -> Result<Val, String> {
            let value = match args.get(index) {
                Some(arg) => interp.eval(arg)?,
                None => Val::Str(String::new()),
            };
            // A function an earlier argument called parked an `exit` / `next`: the rest
            // of this call does not run for values.
            match interp.pending {
                Some(Flow::Exit(_)) | Some(Flow::Next) => Err("exit or next inside a function call".into()),
                _ => Ok(value),
            }
        };
        match name {
            "length" => {
                if args.is_empty() {
                    return Ok(Val::num(
                        self.record_text().map(|t| t.chars().count()).unwrap_or(0) as f64,
                    ));
                }
                Ok(Val::num(value(self, 0)?.to_str().chars().count() as f64))
            }
            "substr" => {
                let text = value(self, 0)?.to_str();
                let start = value(self, 1)?.to_num().max(1.0) as usize;
                let chars: Vec<char> = text.chars().collect();
                let take = if args.len() > 2 {
                    value(self, 2)?.to_num().max(0.0) as usize
                } else {
                    usize::MAX
                };
                Ok(Val::str(
                    &chars.iter().skip(start - 1).take(take).collect::<String>(),
                ))
            }
            "index" => {
                let haystack = value(self, 0)?.to_str();
                let needle = value(self, 1)?.to_str();
                Ok(Val::num(match haystack.find(&needle) {
                    Some(byte_at) => haystack[..byte_at].chars().count() as f64 + 1.0,
                    None => 0.0,
                }))
            }
            "split" => {
                let text = value(self, 0)?.to_str();
                let array = match args.get(1) {
                    Some(Expr::Var(name)) => name.clone(),
                    _ => return Err("split needs an array name".into()),
                };
                let separator = if args.len() > 2 {
                    value(self, 2)?.to_str()
                } else {
                    self.vars
                        .get("FS")
                        .map(|v| v.to_str())
                        .unwrap_or_else(|| " ".to_owned())
                };
                let parts: Vec<String> = if separator == " " {
                    text.split_whitespace().map(str::to_owned).collect()
                } else {
                    text.split(&separator).map(str::to_owned).collect()
                };
                let count = parts.len();
                let map: HashMap<String, Val> = parts
                    .into_iter()
                    .enumerate()
                    .map(|(i, part)| (format!("{}", i + 1), Val::str(&part)))
                    .collect();
                // The array is the name's — the caller's, when the name is a parameter.
                let store = self.array_key(&array);
                self.arrays.insert(store, map);
                Ok(Val::num(count as f64))
            }
            "sub" | "gsub" => {
                let pattern = match args.first() {
                    Some(Expr::Regex(pattern)) => pattern.clone(),
                    _ => value(self, 0)?.to_str(),
                };
                let replacement = value(self, 1)?.to_str();
                let target = if args.len() > 2 {
                    value(self, 2)?
                } else {
                    Val::str(&self.record_text().unwrap_or_default())
                };
                let regex = Regex::compile(&pattern, true, false)?;
                let text = target.to_str();
                let global = name == "gsub";
                // The matches are laid over the ORIGINAL text — replacing as we went
                // would rescan the replacement itself (`gsub(/a/, "aa")` would run
                // forever). Non-global keeps only the first.
                // An empty match right where the previous match ended is no match
                // (`gsub(/x*/, "-")` over `xab` is `-a-b-`).
                let mut last_end: Option<usize> = None;
                let mut found_iter: Vec<_> = regex
                    .find_iter(&text)
                    .into_iter()
                    .filter(|found| {
                        let skip = found.start == found.end && last_end == Some(found.start);
                        if !skip {
                            last_end = Some(found.end);
                        }
                        !skip
                    })
                    .collect();
                if !global {
                    found_iter.truncate(1);
                }
                let mut rebuilt = String::new();
                let mut at = 0usize;
                let mut count = 0usize;
                for found in found_iter {
                    rebuilt.push_str(&text[at..found.start]);
                    let mut expanded = String::new();
                    let mut chars = replacement.chars();
                    while let Some(c) = chars.next() {
                        if c == '\\' {
                            match chars.next() {
                                Some(digit) if digit.is_ascii_digit() => {
                                    if let Some(Some((start, end))) =
                                        found.groups.get(digit as usize - '0' as usize)
                                    {
                                        expanded.push_str(&text[*start..*end]);
                                    }
                                }
                                Some('&') => expanded.push_str(&text[found.start..found.end]),
                                // A backslash before anything else, a lone trailing one
                                // included, is that backslash (gawk's reading).
                                Some(other) => expanded.push(other),
                                None => expanded.push('\\'),
                            }
                        } else if c == '&' {
                            expanded.push_str(&text[found.start..found.end]);
                        } else {
                            expanded.push(c);
                        }
                    }
                    rebuilt.push_str(&expanded);
                    at = found.end;
                    count += 1;
                }
                rebuilt.push_str(&text[at..]);
                let text = rebuilt;
                if count > 0 {
                    if args.len() > 2 {
                        if let Some(target_expr) = args.get(2) {
                            self.assign(target_expr, Val::str(&text))?;
                        }
                    } else {
                        self.set_record(&text);
                    }
                }
                Ok(Val::num(count as f64))
            }
            "sprintf" => {
                let format = value(self, 0)?.to_str();
                // `sprintf()` with nothing past the format is legal (an empty
                // format string) — `args[1..]` would panic on the empty slice.
                let rest: Vec<Val> = args
                    .get(1..)
                    .unwrap_or(&[])
                    .iter()
                    .map(|arg| self.eval(arg))
                    .collect::<Result<_, _>>()?;
                Ok(Val::str(&sprintf(&format, &rest)))
            }
            "tolower" => Ok(Val::str(&value(self, 0)?.to_str().to_lowercase())),
            "toupper" => Ok(Val::str(&value(self, 0)?.to_str().to_uppercase())),
            "int" => Ok(Val::num(value(self, 0)?.to_num().trunc())),
            "sqrt" => Ok(Val::num(value(self, 0)?.to_num().sqrt())),
            "sin" => Ok(Val::num(value(self, 0)?.to_num().sin())),
            "cos" => Ok(Val::num(value(self, 0)?.to_num().cos())),
            "atan2" => Ok(Val::num(value(self, 0)?.to_num().atan2(value(self, 1)?.to_num()))),
            "exp" => Ok(Val::num(value(self, 0)?.to_num().exp())),
            "log" => Ok(Val::num(value(self, 0)?.to_num().ln())),
            "rand" => {
                let n = super::applets::next_random(&mut self.rand_state);
                Ok(Val::num((n as f64) / (u64::MAX as f64)))
            }
            "srand" => {
                let prev = self.rand_state as f64;
                let seed = if args.is_empty() {
                    super::localtime::now_unix() as u64
                } else {
                    value(self, 0)?.to_num() as u64
                };
                self.rand_state = seed.max(1);
                Ok(Val::num(prev))
            }
            "match" => {
                let text = value(self, 0)?.to_str();
                let pattern = match args.get(1) {
                    Some(Expr::Regex(pattern)) => pattern.clone(),
                    _ => value(self, 1)?.to_str(),
                };
                let regex = Regex::compile(&pattern, true, false)?;
                match regex.find(&text) {
                    Some(found) => {
                        // The regex answers byte offsets; awk counts characters, like
                        // `index`, `length` and `substr` do.
                        let start = text[..found.start].chars().count() as f64 + 1.0;
                        let length = text[found.start..found.end].chars().count() as f64;
                        self.vars.insert("RSTART".to_owned(), Val::num(start));
                        self.vars.insert("RLENGTH".to_owned(), Val::num(length));
                        Ok(Val::num(start))
                    }
                    None => {
                        self.vars.insert("RSTART".to_owned(), Val::num(0.0));
                        self.vars.insert("RLENGTH".to_owned(), Val::num(-1.0));
                        Ok(Val::num(0.0))
                    }
                }
            }
            "gensub" => {
                let pattern = match args.first() {
                    Some(Expr::Regex(pattern)) => pattern.clone(),
                    _ => value(self, 0)?.to_str(),
                };
                let replacement = value(self, 1)?.to_str();
                let how = value(self, 2)?.to_str();
                let text = if args.len() > 3 {
                    value(self, 3)?.to_str()
                } else {
                    self.record_text().unwrap_or_default()
                };
                let regex = Regex::compile(&pattern, true, false)?;
                let global = how.starts_with('g') || how.starts_with('G');
                let target_idx = if global {
                    0usize
                } else {
                    how.parse::<usize>().unwrap_or(1).max(1)
                };
                let mut last_end: Option<usize> = None;
                let matches: Vec<_> = regex
                    .find_iter(&text)
                    .into_iter()
                    .filter(|found| {
                        let skip = found.start == found.end && last_end == Some(found.start);
                        if !skip {
                            last_end = Some(found.end);
                        }
                        !skip
                    })
                    .collect();
                let mut rebuilt = String::new();
                let mut at = 0usize;
                for (i, found) in matches.into_iter().enumerate() {
                    if !global && i + 1 != target_idx {
                        continue;
                    }
                    rebuilt.push_str(&text[at..found.start]);
                    let mut chars = replacement.chars();
                    while let Some(c) = chars.next() {
                        if c == '\\' {
                            match chars.next() {
                                Some('0') => rebuilt.push_str(&text[found.start..found.end]),
                                Some(d) if d.is_ascii_digit() => {
                                    if let Some(Some((s, e))) =
                                        found.groups.get(d as usize - '0' as usize)
                                    {
                                        rebuilt.push_str(&text[*s..*e]);
                                    }
                                }
                                Some('&') => rebuilt.push('&'),
                                Some(other) => rebuilt.push(other),
                                None => rebuilt.push('\\'),
                            }
                        } else if c == '&' {
                            rebuilt.push_str(&text[found.start..found.end]);
                        } else {
                            rebuilt.push(c);
                        }
                    }
                    at = found.end;
                }
                rebuilt.push_str(&text[at..]);
                Ok(Val::str(&rebuilt))
            }
            "system" => {
                let cmd = value(self, 0)?.to_str();
                let argv = vec!["sh".to_owned(), "-c".to_owned(), cmd];
                let code = self.shell.run_argv(&argv, self.io).unwrap_or(1);
                Ok(Val::num(code as f64))
            }
            other => {
                if let Some(func) = self.funcs.get(other).cloned() {
                    self.call_user_func(other, &func, args)
                } else {
                    Err(format!("awk: {other}: function not supported"))
                }
            }
        }
    }

    /// Calls a user function: a frame of its own binds every formal parameter — a
    /// scalar argument by value, a bare name that denotes an array by reference, an
    /// argument that names an untyped global as promotable, a missing one as an empty
    /// local — so the body's names are its own and its other names the globals'. The
    /// frame dies with the call, its private arrays with it. `return` is the call's
    /// answer; `exit` / `next` are parked for the statement that observes them.
    fn call_user_func(
        &mut self,
        name: &str,
        func: &UserFunc,
        args: &[Expr],
    ) -> Result<Val, String> {
        if self.call_depth >= MAX_CALL_DEPTH {
            // The statement that made this call drops an `Err` on the floor, so the
            // ceiling ends the run itself: the message, status 2, nothing further.
            self.io.err_str(&format!(
                "awk: {name}: maximum recursion depth ({MAX_CALL_DEPTH}) exceeded\n"
            ));
            self.exiting = Some(2);
            self.pending = Some(Flow::Exit(2));
            return Ok(Val::Str(String::new()));
        }
        let mut frame: Frame = HashMap::with_capacity(func.params.len());
        for (index, param) in func.params.iter().enumerate() {
            // A bare name — through any parentheses — passes as what it denotes here.
            let mut actual = args.get(index);
            while let Some(Expr::Group(inner)) = actual {
                actual = Some(inner.as_ref());
            }
            let binding = match actual {
                Some(Expr::Var(var_name)) => self.binding_of(var_name),
                Some(expr) => {
                    let value = self.eval(expr)?;
                    // A call inside the argument parked an `exit` / `next`: the function
                    // never runs.
                    if self.pending.is_some() {
                        return Ok(Val::Str(String::new()));
                    }
                    Binding::Scalar(value)
                }
                None => Binding::Local,
            };
            frame.insert(param.clone(), binding);
        }
        self.frames.push(frame);
        self.call_depth += 1;
        let flow = self.run_body(&func.body);
        self.call_depth -= 1;
        if let Some(frame) = self.frames.pop() {
            // An array of this call's own dies with it; one shared with a caller — its
            // key is a global's name — lives on.
            for binding in frame.into_values() {
                if let Binding::Array(key) = binding {
                    if key.starts_with('\0') {
                        self.arrays.remove(&key);
                    }
                }
            }
        }
        match flow {
            Flow::Return(val) => Ok(val),
            Flow::Exit(_) | Flow::Next => {
                self.pending = Some(flow);
                Ok(Val::Str(String::new()))
            }
            Flow::Normal | Flow::Break | Flow::Continue => Ok(Val::Str(String::new())),
        }
    }

    fn exec_getline(&mut self, var: Option<&str>, file: Option<&Expr>) -> Result<Val, String> {
        let Some(file_expr) = file else {
            // The main input: the next record of the file being read, ahead of the main
            // loop (which resumes after it). The record counters move with it — POSIX's
            // `getline` sets NR and FNR — and at the end of the open file it answers 0.
            let Some(line) = self.pull() else {
                return Ok(Val::num(0.0));
            };
            match var {
                Some(var_name) => self.set_scalar(var_name, Val::str(&line)),
                None => self.set_record(&line),
            }
            self.count_record();
            return Ok(Val::num(1.0));
        };
        let path_str = self.eval(file_expr)?.to_str();
        if !self.getline_files.contains_key(&path_str) {
            let resolved = self.shell.resolve_working_path(&path_str);
            let Ok(content) = std::fs::read_to_string(&resolved) else {
                return Ok(Val::num(-1.0));
            };
            let file_lines: Vec<String> = lines(&content).map(str::to_owned).collect();
            self.getline_files.insert(path_str.clone(), (file_lines, 0));
        }
        let next_line = {
            let (file_lines, cursor) = self.getline_files.get_mut(&path_str).unwrap();
            if *cursor < file_lines.len() {
                let line = file_lines[*cursor].clone();
                *cursor += 1;
                Some(line)
            } else {
                None
            }
        };
        match next_line {
            Some(line) => {
                if let Some(var_name) = var {
                    self.set_scalar(var_name, Val::str(&line));
                } else {
                    self.set_record(&line);
                }
                Ok(Val::num(1.0))
            }
            None => Ok(Val::num(0.0)),
        }
    }
}

fn compare(left: &Val, right: &Val, op: BinOp) -> Result<bool, String> {
    let (ls, rs) = (left.to_str(), right.to_str());
    let numeric = matches!(left, Val::Num(_))
        || matches!(right, Val::Num(_))
        || (looks_numeric(&ls) && looks_numeric(&rs));
    Ok(if numeric {
        let (a, b) = (left.to_num(), right.to_num());
        match op {
            BinOp::Eq => a == b,
            BinOp::Ne => a != b,
            BinOp::Lt => a < b,
            BinOp::Gt => a > b,
            BinOp::Le => a <= b,
            BinOp::Ge => a >= b,
            _ => unreachable!("not a comparison"),
        }
    } else {
        match op {
            BinOp::Eq => ls == rs,
            BinOp::Ne => ls != rs,
            BinOp::Lt => ls < rs,
            BinOp::Gt => ls > rs,
            BinOp::Le => ls <= rs,
            BinOp::Ge => ls >= rs,
            _ => unreachable!("not a comparison"),
        }
    })
}

fn sprintf(format: &str, values: &[Val]) -> String {
    let mut out = String::new();
    let mut at = 0usize;
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut left = false;
        let mut zero = false;
        let mut width = 0usize;
        let mut precision: Option<usize> = None;
        let mut in_precision = false;
        let verb = loop {
            match chars.next() {
                Some('-') if width == 0 && !in_precision => left = true,
                Some('0') if width == 0 && !in_precision => zero = true,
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
                    out.push('%');
                    break '\0';
                }
                Some(verb) => break verb,
                None => break '\0',
            }
        };
        if verb == '\0' {
            continue;
        }
        let value = values.get(at).cloned().unwrap_or(Val::Str(String::new()));
        at += 1;
        let piece = match verb {
            'd' | 'i' => pad_num(&format!("{:.0}", value.to_num()), width, left, zero),
            'f' => {
                let text = format!("{:.*}", precision.unwrap_or(6), value.to_num());
                pad_num(&text, width, left, zero)
            }
            'g' => pad_num(&format_number(value.to_num()), width, left, zero),
            'e' => pad_num(&format!("{:e}", value.to_num()), width, left, zero),
            'x' => pad_num(&format!("{:x}", value.to_num() as i64), width, left, zero),
            'o' => pad_num(&format!("{:o}", value.to_num() as i64), width, left, zero),
            'c' => value
                .to_str()
                .chars()
                .next()
                .map(String::from)
                .unwrap_or_default(),
            's' => {
                let mut text: String = value
                    .to_str()
                    .chars()
                    .take(precision.unwrap_or(usize::MAX))
                    .collect();
                let len = text.chars().count();
                if len < width {
                    let pad = " ".repeat(width - len);
                    if left {
                        text = format!("{text}{pad}");
                    } else {
                        text = format!("{pad}{text}");
                    }
                }
                text
            }
            other => format!("%{other}"),
        };
        out.push_str(&piece);
    }
    out
}

fn pad_num(text: &str, width: usize, left: bool, zero: bool) -> String {
    let len = text.chars().count();
    if len >= width {
        return text.to_owned();
    }
    let fill = if zero && !left { '0' } else { ' ' };
    let pad = fill.to_string().repeat(width - len);
    let negative = text.starts_with('-');
    if zero && !left && negative {
        format!("-{}{}", pad, &text[1..])
    } else if left {
        format!("{text}{pad}")
    } else {
        format!("{pad}{text}")
    }
}

/* ---------- The parser ---------- */

fn parse_program(source: &str) -> Result<Program, String> {
    let mut parser = AwkParser {
        tokens: tokenize(source)?,
        at: 0,
        in_print: false,
        in_function: false,
    };
    let mut rules = Vec::new();
    let mut funcs = HashMap::new();
    loop {
        parser.skip_newlines();
        if parser.peek().is_none() {
            break;
        }
        if matches!(parser.peek(), Some(Tok::Word(w)) if w == "function" || w == "func") {
            let (name, func) = parser.parse_function()?;
            funcs.insert(name, func);
        } else {
            rules.push(parser.parse_rule()?);
        }
    }
    Ok(Program { rules, funcs })
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Num(f64),
    Str(String),
    Regex(String),
    Op(String),
    Newline,
}

fn tokenize(source: &str) -> Result<Vec<Tok>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        match c {
            ' ' | '\t' | '\r' => at += 1,
            '\n' => {
                tokens.push(Tok::Newline);
                at += 1;
            }
            '#' => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            }
            '"' => {
                at += 1;
                let mut text = String::new();
                while at < chars.len() && chars[at] != '"' {
                    if chars[at] == '\\' && at + 1 < chars.len() {
                        text.push(chars[at]);
                        text.push(chars[at + 1]);
                        at += 2;
                        continue;
                    }
                    text.push(chars[at]);
                    at += 1;
                }
                at += 1;
                tokens.push(Tok::Str(text));
            }
            '/' if regex_position(&tokens) => {
                at += 1;
                let mut text = String::new();
                while at < chars.len() && chars[at] != '/' {
                    if chars[at] == '\\' && at + 1 < chars.len() {
                        text.push(chars[at]);
                        at += 1;
                    }
                    text.push(chars[at]);
                    at += 1;
                }
                at += 1;
                if at < chars.len() && chars[at] == 'i' {
                    // /re/i — gawk does not have it; tolerated and dropped.
                    at += 1;
                }
                tokens.push(Tok::Regex(text));
            }
            c if c.is_ascii_digit()
                || (c == '.' && at + 1 < chars.len() && chars[at + 1].is_ascii_digit()) =>
            {
                let start = at;
                while at < chars.len() && (chars[at].is_ascii_digit() || chars[at] == '.') {
                    at += 1;
                }
                if at < chars.len() && (chars[at] == 'e' || chars[at] == 'E') {
                    at += 1;
                    if at < chars.len() && (chars[at] == '+' || chars[at] == '-') {
                        at += 1;
                    }
                    while at < chars.len() && chars[at].is_ascii_digit() {
                        at += 1;
                    }
                }
                let text: String = chars[start..at].iter().collect();
                tokens.push(Tok::Num(
                    text.parse().map_err(|_| format!("bad number {text}"))?,
                ));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = at;
                while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '_') {
                    at += 1;
                }
                tokens.push(Tok::Word(chars[start..at].iter().collect()));
            }
            '$' => {
                at += 1;
                tokens.push(Tok::Op("$".to_owned()));
            }
            other => {
                let two: String = chars[at..(at + 2).min(chars.len())].iter().collect();
                let op = [
                    "<=", ">=", "==", "!=", "&&", "||", "++", "--", "+=", "-=", "*=", "/=", "%=",
                    "^=", ">>",
                ]
                .iter()
                .find(|candidate| **candidate == two);
                match op {
                    Some(op) => {
                        tokens.push(Tok::Op((*op).to_owned()));
                        at += 2;
                    }
                    None => {
                        // `:` is the ternary's — `parse_ternary` eats it; a tokenizer
                        // without it refused every `cond ? a : b`.
                        if "+-*/%{}()<>!=,;?:[].~".contains(other) {
                            tokens.push(Tok::Op(other.to_string()));
                            at += 1;
                        } else {
                            return Err(format!("unexpected `{other}`"));
                        }
                    }
                }
            }
        }
    }
    Ok(tokens)
}

/// `/` starts a regex when a value cannot follow the previous token (after an
/// operator, at a rule start, after `(` or `,` or `&&`). After `)` or `]` an operand
/// just ended, so `/` is division there (`($1+2)/3`).
fn regex_position(tokens: &[Tok]) -> bool {
    match tokens.last() {
        None | Some(Tok::Newline) => true,
        Some(Tok::Op(op)) => !matches!(op.as_str(), ")" | "]"),
        Some(_) => false,
    }
}

struct AwkParser {
    tokens: Vec<Tok>,
    at: usize,
    /// Inside a `print` / `printf` argument list outside any parentheses, a bare `>` is
    /// the output redirection, not the comparison.
    in_print: bool,
    /// Inside a function body — the only place `return` means anything.
    in_function: bool,
}

impl AwkParser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.at)
    }
    fn next(&mut self) -> Option<Tok> {
        let token = self.tokens.get(self.at).cloned();
        if token.is_some() {
            self.at += 1;
        }
        token
    }
    fn eat(&mut self, text: &str) -> bool {
        if self.matches_op(text) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn matches_op(&self, text: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(op)) if op == text)
    }
    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Tok::Newline)) {
            self.at += 1;
        }
    }

    fn parse_function(&mut self) -> Result<(String, UserFunc), String> {
        self.at += 1; // consume `function` / `func`
        let Some(Tok::Word(name)) = self.next() else {
            return Err("expected function name".into());
        };
        if !self.eat("(") {
            return Err(format!("expected `(` after function {name}"));
        }
        let mut params = Vec::new();
        self.skip_newlines();
        if !self.matches_op(")") {
            loop {
                self.skip_newlines();
                let Some(Tok::Word(param)) = self.next() else {
                    return Err(format!("expected parameter name in function {name}"));
                };
                params.push(param);
                self.skip_newlines();
                if !self.eat(",") {
                    break;
                }
            }
        }
        if !self.eat(")") {
            return Err(format!("expected `)` after parameters of function {name}"));
        }
        self.skip_newlines();
        self.in_function = true;
        let body = self.parse_block();
        self.in_function = false;
        let body = body?;
        self.skip_newlines();
        Ok((name, UserFunc { params, body }))
    }

    fn parse_rule(&mut self) -> Result<Rule, String> {
        self.skip_newlines();
        let pattern = match self.peek() {
            Some(Tok::Word(word)) if word == "BEGIN" => {
                self.at += 1;
                Pattern::Begin
            }
            Some(Tok::Word(word)) if word == "END" => {
                self.at += 1;
                Pattern::End
            }
            Some(Tok::Op(op)) if op == "{" => Pattern::Always,
            _ => Pattern::Expr(self.parse_expr()?),
        };
        self.skip_newlines();
        let body = self.parse_block()?;
        self.skip_newlines();
        Ok(Rule { pattern, body })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        if !self.eat("{") {
            return Err("expected `{`".into());
        }
        let mut body = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek() {
                None => return Err("`{` never closed".into()),
                Some(Tok::Op(op)) if op == "}" => {
                    self.at += 1;
                    return Ok(body);
                }
                _ => body.push(self.parse_stmt()?),
            }
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        self.skip_newlines();
        match self.peek().cloned() {
            Some(Tok::Word(word)) => match word.as_str() {
                "if" => {
                    self.at += 1;
                    if !self.eat("(") {
                        return Err("expected `(` after if".into());
                    }
                    let cond = self.parse_expr()?;
                    if !self.eat(")") {
                        return Err("expected `)`".into());
                    }
                    self.skip_newlines();
                    let then = self.parse_stmt_list()?;
                    let otherwise = if matches!(self.peek(), Some(Tok::Word(word)) if word == "else")
                    {
                        self.at += 1;
                        self.skip_newlines();
                        self.parse_stmt_list()?
                    } else {
                        Vec::new()
                    };
                    Ok(Stmt::If {
                        cond,
                        then,
                        otherwise,
                    })
                }
                "while" => {
                    self.at += 1;
                    if !self.eat("(") {
                        return Err("expected `(` after while".into());
                    }
                    let cond = self.parse_expr()?;
                    if !self.eat(")") {
                        return Err("expected `)`".into());
                    }
                    let body = self.parse_stmt_list()?;
                    Ok(Stmt::While { cond, body })
                }
                "do" => {
                    self.at += 1;
                    let body = self.parse_stmt_list()?;
                    self.skip_newlines();
                    if !matches!(self.peek(), Some(Tok::Word(w)) if w == "while") {
                        return Err("expected `while` after do block".into());
                    }
                    self.at += 1;
                    if !self.eat("(") {
                        return Err("expected `(` after while".into());
                    }
                    let cond = self.parse_expr()?;
                    if !self.eat(")") {
                        return Err("expected `)`".into());
                    }
                    self.end_stmt();
                    Ok(Stmt::DoWhile { body, cond })
                }
                "for" => {
                    self.at += 1;
                    if !self.eat("(") {
                        return Err("expected `(` after for".into());
                    }
                    if let Some(Tok::Word(var)) = self.peek().cloned() {
                        if matches!(self.tokens.get(self.at + 1), Some(Tok::Word(w)) if w == "in") {
                            self.at += 2;
                            let Some(Tok::Word(array)) = self.next() else {
                                return Err("expected an array after in".into());
                            };
                            if !self.eat(")") {
                                return Err("expected `)`".into());
                            }
                            let body = self.parse_stmt_list()?;
                            return Ok(Stmt::ForIn { var, array, body });
                        }
                    }
                    let init = self.parse_expr()?;
                    if !self.eat(";") {
                        return Err("expected `;` in for".into());
                    }
                    self.skip_newlines();
                    let cond = if self.matches_op(";") {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    if !self.eat(";") {
                        return Err("expected `;` in for".into());
                    }
                    self.skip_newlines();
                    let step = if self.matches_op(")") {
                        Expr::Num(0.0)
                    } else {
                        self.parse_expr()?
                    };
                    if !self.eat(")") {
                        return Err("expected `)` in for".into());
                    }
                    let body = self.parse_stmt_list()?;
                    Ok(Stmt::For {
                        init,
                        cond,
                        step,
                        body,
                    })
                }
                "print" => {
                    self.at += 1;
                    let mut args = Vec::new();
                    while let Some(token) = self.peek() {
                        if matches!(token, Tok::Newline)
                            || matches!(token, Tok::Op(op) if op == "}" || op == ";")
                            // `print > "f"`: the redirection is not an argument.
                            || matches!(token, Tok::Op(op) if op == ">" || op == ">>")
                        {
                            break;
                        }
                        if self.eat(",") {
                            continue;
                        }
                        args.push(self.parse_print_arg()?);
                    }
                    let redirect = self.parse_redirect()?;
                    self.end_stmt();
                    if args.is_empty() {
                        args.push(Expr::Field(Box::new(Expr::Num(0.0))));
                    }
                    Ok(Stmt::Print { args, redirect })
                }
                "printf" => {
                    self.at += 1;
                    let format = self.parse_print_arg()?;
                    let mut args = Vec::new();
                    while let Some(token) = self.peek() {
                        if matches!(token, Tok::Newline)
                            || matches!(token, Tok::Op(op) if op == "}" || op == ";")
                            || matches!(token, Tok::Op(op) if op == ">" || op == ">>")
                        {
                            break;
                        }
                        if self.eat(",") {
                            continue;
                        }
                        args.push(self.parse_print_arg()?);
                    }
                    let redirect = self.parse_redirect()?;
                    self.end_stmt();
                    Ok(Stmt::Printf {
                        format,
                        args,
                        redirect,
                    })
                }
                "next" => {
                    self.at += 1;
                    self.end_stmt();
                    Ok(Stmt::Next)
                }
                "exit" => {
                    self.at += 1;
                    let code = if self.stmt_ends() {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    self.end_stmt();
                    Ok(Stmt::Exit(code))
                }
                "return" => {
                    self.at += 1;
                    if !self.in_function {
                        return Err("`return` used outside a function".into());
                    }
                    let val = if self.stmt_ends() {
                        None
                    } else {
                        Some(self.parse_expr()?)
                    };
                    self.end_stmt();
                    Ok(Stmt::Return(val))
                }
                "break" => {
                    self.at += 1;
                    self.end_stmt();
                    Ok(Stmt::Break)
                }
                "continue" => {
                    self.at += 1;
                    self.end_stmt();
                    Ok(Stmt::Continue)
                }
                "delete" => {
                    self.at += 1;
                    let Some(Tok::Word(array)) = self.next() else {
                        return Err("delete needs an array".into());
                    };
                    let key = if self.eat("[") {
                        let key = self.parse_expr()?;
                        if !self.eat("]") {
                            return Err("expected `]`".into());
                        }
                        Some(key)
                    } else {
                        None
                    };
                    self.end_stmt();
                    Ok(Stmt::Delete { array, key })
                }
                _ => {
                    let expr = self.parse_expr()?;
                    self.end_stmt();
                    Ok(Stmt::Expr(expr))
                }
            },
            Some(Tok::Op(op)) if op == "{" => Ok(Stmt::Block(self.parse_block()?)),
            _ => {
                let expr = self.parse_expr()?;
                self.end_stmt();
                Ok(Stmt::Expr(expr))
            }
        }
    }

    /// A statement is one statement or a `{ … }` block — `if` bodies may be either.
    fn parse_stmt_list(&mut self) -> Result<Vec<Stmt>, String> {
        self.skip_newlines();
        if self.matches_op("{") {
            self.parse_block()
        } else {
            Ok(vec![self.parse_stmt()?])
        }
    }

    /// One `print` argument, where an unparenthesized `>` ends the list.
    fn parse_print_arg(&mut self) -> Result<Expr, String> {
        let saved = std::mem::replace(&mut self.in_print, true);
        let expr = self.parse_expr();
        self.in_print = saved;
        expr
    }

    /// An expression inside parentheses, brackets or call arguments: `>` compares again.
    fn parse_nested_expr(&mut self) -> Result<Expr, String> {
        let saved = std::mem::replace(&mut self.in_print, false);
        let expr = self.parse_expr();
        self.in_print = saved;
        expr
    }

    fn parse_redirect(&mut self) -> Result<Option<(String, Expr)>, String> {
        for kind in [">>", ">"] {
            if self.eat(kind) {
                return Ok(Some((kind.to_owned(), self.parse_expr()?)));
            }
        }
        Ok(None)
    }

    fn stmt_ends(&self) -> bool {
        matches!(self.peek(), None | Some(Tok::Newline))
            || self.matches_op("}")
            || self.matches_op(";")
    }

    fn end_stmt(&mut self) {
        self.skip_newlines();
        if self.eat(";") {
            self.skip_newlines();
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_assign()?;
        if self.eat("?") {
            let then = self.parse_assign()?;
            if !self.eat(":") {
                return Err("expected `:`".into());
            }
            let otherwise = self.parse_assign()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then: Box::new(then),
                otherwise: Box::new(otherwise),
            });
        }
        Ok(cond)
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let target = self.parse_or()?;
        for (op, binary) in [
            ("=", None),
            ("+=", Some(BinOp::Add)),
            ("-=", Some(BinOp::Sub)),
            ("*=", Some(BinOp::Mul)),
            ("/=", Some(BinOp::Div)),
            ("%=", Some(BinOp::Mod)),
            ("^=", Some(BinOp::Pow)),
        ] {
            if self.matches_op(op) {
                self.at += 1;
                let value = self.parse_assign()?;
                let value = match binary {
                    None => value,
                    Some(op) => Expr::Binary {
                        op,
                        left: Box::new(target.clone()),
                        right: Box::new(value),
                    },
                };
                return Ok(Expr::Assign {
                    target: Box::new(target),
                    value: Box::new(value),
                });
            }
        }
        Ok(target)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.eat("||") {
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_in()?;
        while self.eat("&&") {
            let right = self.parse_in()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_in(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_match()?;
        while matches!(self.peek(), Some(Tok::Word(word)) if word == "in") {
            self.at += 1;
            let Some(Tok::Word(array)) = self.next() else {
                return Err("expected an array after in".into());
            };
            left = Expr::In {
                key: Box::new(left),
                array,
            };
        }
        Ok(left)
    }

    fn parse_match(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_compare()?;
        loop {
            let negated = if self.matches_op("!") {
                self.at += 1;
                true
            } else {
                false
            };
            if self.eat("~") {
                let right = self.parse_compare()?;
                left = Expr::Binary {
                    op: if negated {
                        BinOp::NotMatch
                    } else {
                        BinOp::Match
                    },
                    left: Box::new(left),
                    right: Box::new(right),
                };
                continue;
            }
            if negated {
                return Err("expected `~` after `!`".into());
            }
            return Ok(left);
        }
    }

    fn parse_compare(&mut self) -> Result<Expr, String> {
        let left = self.parse_concat()?;
        for (op, bin) in [
            ("<=", BinOp::Le),
            (">=", BinOp::Ge),
            ("==", BinOp::Eq),
            ("!=", BinOp::Ne),
            ("<", BinOp::Lt),
            (">", BinOp::Gt),
        ] {
            if self.in_print && op == ">" {
                continue;
            }
            if self.eat(op) {
                let right = self.parse_concat()?;
                return Ok(Expr::Binary {
                    op: bin,
                    left: Box::new(left),
                    right: Box::new(right),
                });
            }
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_add()?;
        loop {
            let joins = match self.peek() {
                // `in` is an operator keyword, not a concat operand — leaving it here
                // would swallow `(k in a)` before parse_in ever sees it.
                Some(Tok::Word(word)) => word != "in",
                Some(Tok::Num(_)) | Some(Tok::Str(_)) | Some(Tok::Regex(_)) => true,
                Some(Tok::Op(op)) => matches!(op.as_str(), "$" | "(" | "!" | "-"),
                _ => false,
            };
            if !joins {
                return Ok(left);
            }
            let right = self.parse_add()?;
            left = Expr::Binary {
                op: BinOp::Concat,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_mul()?;
        loop {
            if self.matches_op("+") {
                self.at += 1;
                let right = self.parse_mul()?;
                left = Expr::Binary {
                    op: BinOp::Add,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            } else if self.matches_op("-") {
                self.at += 1;
                let right = self.parse_mul()?;
                left = Expr::Binary {
                    op: BinOp::Sub,
                    left: Box::new(left),
                    right: Box::new(right),
                };
            } else {
                return Ok(left);
            }
        }
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_pow()?;
        loop {
            let op = if self.matches_op("*") {
                BinOp::Mul
            } else if self.matches_op("/") {
                BinOp::Div
            } else if self.matches_op("%") {
                BinOp::Mod
            } else {
                return Ok(left);
            };
            self.at += 1;
            let right = self.parse_pow()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
    }

    fn parse_pow(&mut self) -> Result<Expr, String> {
        let base = self.parse_unary()?;
        if self.eat("^") {
            let exponent = self.parse_pow()?;
            return Ok(Expr::Binary {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exponent),
            });
        }
        Ok(base)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.matches_op("!") {
            self.at += 1;
            return Ok(Expr::Unary {
                op: UnOp::Not,
                operand: Box::new(self.parse_unary()?),
            });
        }
        if self.matches_op("-") {
            self.at += 1;
            return Ok(Expr::Unary {
                op: UnOp::Neg,
                operand: Box::new(self.parse_unary()?),
            });
        }
        if self.matches_op("+") {
            self.at += 1;
            return self.parse_unary();
        }
        // Prefix ++i / --i: the expression answers the NEW value.
        if self.matches_op("++") || self.matches_op("--") {
            let delta = if self.matches_op("++") { 1.0 } else { -1.0 };
            self.at += 1;
            let operand = self.parse_unary()?;
            return Ok(Expr::PreIncr {
                target: Box::new(operand),
                delta,
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.matches_op("++") {
                self.at += 1;
                expr = Expr::Incr {
                    target: Box::new(expr),
                    delta: 1.0,
                };
            } else if self.matches_op("--") {
                self.at += 1;
                expr = Expr::Incr {
                    target: Box::new(expr),
                    delta: -1.0,
                };
            } else {
                return Ok(expr);
            }
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Tok::Num(n)) => Ok(Expr::Num(n)),
            Some(Tok::Str(text)) => Ok(Expr::Str(text)),
            Some(Tok::Regex(text)) => Ok(Expr::Regex(text)),
            Some(Tok::Op(op)) if op == "$" => {
                let index = self.parse_primary()?;
                Ok(Expr::Field(Box::new(index)))
            }
            Some(Tok::Op(op)) if op == "(" => {
                let inner = self.parse_nested_expr()?;
                if !self.eat(")") {
                    return Err("expected `)`".into());
                }
                Ok(Expr::Group(Box::new(inner)))
            }
            Some(Tok::Word(word)) if word == "getline" => {
                let var = if let Some(Tok::Word(v)) = self.peek().cloned() {
                    if v != "in" {
                        self.at += 1;
                        Some(v)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let file = if self.eat("<") {
                    Some(Box::new(self.parse_primary()?))
                } else {
                    None
                };
                Ok(Expr::Getline { var, file })
            }
            Some(Tok::Word(word)) => {
                if self.matches_op("(") {
                    self.at += 1;
                    let mut args = Vec::new();
                    if !self.matches_op(")") {
                        loop {
                            args.push(self.parse_nested_expr()?);
                            if !self.eat(",") {
                                break;
                            }
                        }
                    }
                    if !self.eat(")") {
                        return Err("expected `)`".into());
                    }
                    return Ok(Expr::Call { name: word, args });
                }
                if self.eat("[") {
                    let key = self.parse_nested_expr()?;
                    if !self.eat("]") {
                        return Err("expected `]`".into());
                    }
                    return Ok(Expr::Index {
                        name: word,
                        key: Box::new(key),
                    });
                }
                Ok(Expr::Var(word))
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{Io, Shell};

    fn run(dir: &std::path::Path, program: &str, input: &str) -> String {
        run_args(dir, &[program.to_owned()], input)
    }

    fn run_args(dir: &std::path::Path, args: &[String], input: &str) -> String {
        let (status, out, err) = run_full_args(dir, args, input);
        assert_eq!(status, 0, "awk run failed: {err}");
        out
    }

    /// A program's status, stdout and stderr — the tests whose programs end in `exit 3`
    ///  or a reported error.
    fn run_full(dir: &std::path::Path, program: &str, input: &str) -> (i32, String, String) {
        run_full_args(dir, &[program.to_owned()], input)
    }

    fn run_full_args(dir: &std::path::Path, args: &[String], input: &str) -> (i32, String, String) {
        let mut shell = Shell::new("awk");
        shell.cwd = dir.to_path_buf();
        let mut io = Io {
            stdin: crate::exec::Source::Str(std::sync::Arc::new(std::sync::Mutex::new(
                input.to_owned(),
            ))),
            stdout: crate::exec::Sink::Capture(std::sync::Arc::new(
                std::sync::Mutex::new(Vec::new()),
            )),
            stderr: crate::exec::Sink::Inherit,
        };
        let err_cell = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        io.stderr = crate::exec::Sink::Capture(err_cell.clone());
        let status = run_awk(&mut shell, &io, args);
        let err = String::from_utf8_lossy(&err_cell.lock().unwrap()).into_owned();
        let mut text = String::new();
        if let crate::exec::Sink::Capture(cell) = &io.stdout {
            text = String::from_utf8_lossy(&cell.lock().unwrap()).into_owned();
        }
        // Drain the consumed Str so repeated runs do not double-read.
        io.read_all_stdin();
        (status.unwrap_or(1), text, err)
    }

    #[test]
    fn fields_patterns_and_print() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(run(dir.path(), "{ print $2 }", "a b c\nd e f\n"), "b\ne\n");
        assert_eq!(
            run(dir.path(), "/beta/ { print $1 }", "alpha 1\nbeta 2\n"),
            "beta\n"
        );
        assert_eq!(run(dir.path(), "BEGIN { print \"hi\", 42 }", ""), "hi 42\n");
        assert_eq!(run(dir.path(), "END { print NR }", "x\ny\nz\n"), "3\n");
        assert_eq!(
            run(dir.path(), "NR > 1 { print }", "head\nbody\n"),
            "body\n"
        );
    }

    #[test]
    fn the_classic_counting_array() {
        let dir = tempfile::TempDir::new().unwrap();
        let out = run(
            dir.path(),
            "{ count[$1]++ } END { for (k in count) print k, count[k] }",
            "a\nb\na\na\nb\n",
        );
        assert!(out.contains("a 3") && out.contains("b 2"), "{out}");
    }

    #[test]
    fn field_splitting_and_reassignment() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run_args(
                dir.path(),
                &["-F,".to_owned(), "{ print $2 }".to_owned()],
                "x,y,z\n"
            ),
            "y\n"
        );
        assert_eq!(
            run(dir.path(), "{ $2 = \"RE\"; print }", "a b c\n"),
            "a RE c\n"
        );
        assert_eq!(run(dir.path(), "{ print NF }", "a b c\n"), "3\n");
    }

    #[test]
    fn conditionals_loops_and_math() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { for (i = 1; i <= 3; i++) printf \"%d \", i }",
                ""
            ),
            "1 2 3 "
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { s = 0; while (s < 10) s += 5; print s }",
                ""
            ),
            "10\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { if (2 > 1 && \"x\" != \"y\") print \"ok\" }",
                ""
            ),
            "ok\n"
        );
        assert_eq!(
            run(dir.path(), "{ sum += $1 } END { print sum }", "1\n2\n3\n"),
            "6\n"
        );
    }

    #[test]
    fn string_functions_sub_and_sprintf() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(dir.path(), "BEGIN { print substr(\"abcdef\", 2, 3) }", ""),
            "bcd\n"
        );
        assert_eq!(
            run(dir.path(), "BEGIN { print index(\"hello\", \"ll\") }", ""),
            "3\n"
        );
        assert_eq!(
            run(dir.path(), "BEGIN { print length(\"four\") }", ""),
            "4\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { s = \"a-b-c\"; n = gsub(/-/, \"+\", s); print n, s }",
                ""
            ),
            "2 a+b+c\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { printf \"%05.1f|%s|%d\\n\", 3.14159, \"x\", 7 }",
                ""
            ),
            "003.1|x|7\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { print toupper(\"ab\"), tolower(\"AB\") }",
                ""
            ),
            "AB ab\n"
        );
    }

    #[test]
    fn next_and_exit() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(dir.path(), "/skip/ { next } { print }", "skip me\nkeep\n"),
            "keep\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "{ print; exit } END { print \"end\" }",
                "1\n2\n3\n"
            ),
            "1\nend\n"
        );
    }

    #[test]
    fn files_and_the_v_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("data.txt"), "k v\nk v\n").unwrap();
        let mut shell = Shell::new("awk");
        shell.cwd = dir.path().to_path_buf();
        let io = Io::default();
        let mut args = vec![
            "-v".to_owned(),
            "label=rows".to_owned(),
            "{ n++ } END { print label, n }".to_owned(),
            "data.txt".to_owned(),
        ];
        let status = run_awk(&mut shell, &io, &args).unwrap_or(1);
        args.clear();
        assert_eq!(status, 0);
    }

    #[test]
    fn function_locals_are_the_functions_own() {
        let dir = tempfile::TempDir::new().unwrap();
        // `upto`'s `n` is a parameter — a local. `double` writes the GLOBAL `n` as its
        // temporary; in one flat namespace that write landed on the caller's loop bound,
        // and the loop stopped after one round (2 instead of 20). The global keeps
        // `double`'s last write, as a global should.
        assert_eq!(
            run(
                dir.path(),
                "function double(x) { n = x; return n + n }\n\
                 function upto(n,   i, s) { s = 0; for (i = 1; i <= n; i++) s += double(i); return s }\n\
                 BEGIN { print upto(4); print \"[\" n \"]\" }",
                ""
            ),
            "20\n[4]\n"
        );
        // A name no parameter claims is the global, from a function body too.
        assert_eq!(
            run(
                dir.path(),
                "function bump() { hits++ }\nBEGIN { for (k = 0; k < 3; k++) bump(); print hits, k }",
                ""
            ),
            "3 3\n"
        );
        // Recursion keeps each level's parameters apart.
        assert_eq!(
            run(
                dir.path(),
                "function fact(n) { return n <= 1 ? 1 : n * fact(n - 1) }\nBEGIN { print fact(10) }",
                ""
            ),
            "3628800\n"
        );
        // An extra parameter is a local that starts empty on every call.
        assert_eq!(
            run(
                dir.path(),
                "function fresh(   a) { a++; return a }\nBEGIN { print fresh(), fresh() }",
                ""
            ),
            "1 1\n"
        );
    }

    #[test]
    fn exit_and_next_inside_a_function_reach_the_main_loop() {
        let dir = tempfile::TempDir::new().unwrap();
        let (status, out, _) = run_full(
            dir.path(),
            "function skip() { next }\n\
             function stop(code) { exit code }\n\
             { print \"seen\", $1; if ($1 == \"x\") skip(); print \"kept\", $1; if ($1 == \"q\") stop(3) }\n\
             END { print \"end\", NR }",
            "a\nx\nb\nq\nc\n",
        );
        // `next` drops the rest of the record's rules (`x` is never "kept"); `exit` ends
        // the input on the spot (`c` is never seen) with its own status, END still running.
        assert_eq!(out, "seen a\nkept a\nseen x\nseen b\nkept b\nseen q\nkept q\nend 4\n");
        assert_eq!(status, 3);
    }

    #[test]
    fn an_exit_ends_its_phase() {
        let dir = tempfile::TempDir::new().unwrap();
        // The BEGIN rules after an `exit` never run; END still does.
        let (status, out, _) = run_full(dir.path(), "BEGIN { print 1; exit } BEGIN { print 2 } END { print 3 }", "");
        assert_eq!((status, out.as_str()), (0, "1\n3\n"));
        let (status, out, _) = run_full(dir.path(), "END { print 1; exit } END { print 2 }", "");
        assert_eq!((status, out.as_str()), (0, "1\n"));
    }

    #[test]
    fn arrays_are_passed_by_reference_and_local_arrays_stay_local() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(
                dir.path(),
                "function put(arr, k, v) { arr[k] = v }\n\
                 function tally(   seen) { seen[1]++; return seen[1] }\n\
                 function fill(dst,   parts, n, i) { n = split(\"a b c\", parts); for (i = 1; i <= n; i++) dst[parts[i]] = i; return n }\n\
                 BEGIN {\n\
                     put(memo, \"k\", 7); print memo[\"k\"], (\"k\" in arr)\n\
                     print tally(), tally(), tally()\n\
                     print fill(copied), copied[\"b\"], (1 in parts)\n\
                 }",
                ""
            ),
            "7 0\n1 1 1\n3 2 0\n"
        );
        // An argument that names an untyped global becomes the array the function makes of it.
        assert_eq!(
            run(
                dir.path(),
                "function init(cfg) { cfg[\"a\"] = 1 }\nBEGIN { init(conf); print conf[\"a\"] }",
                ""
            ),
            "1\n"
        );
        // A scalar argument is a copy: the function's assignment never reaches the caller.
        assert_eq!(
            run(
                dir.path(),
                "function set(x) { x = 5; return x }\nBEGIN { v = 1; print set(v), v }",
                ""
            ),
            "5 1\n"
        );
    }

    #[test]
    fn getline_reads_the_main_input_ahead_of_the_loop() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(
                dir.path(),
                "{ print \"seen\", NR, $0; if ((getline up) > 0) print \"peek\", up; n = getline; print \"pulled\", n, NR, $0 }",
                "1\n2\n3\n4\n"
            ),
            "seen 1 1\npeek 2\npulled 1 3 3\nseen 4 4\npulled 0 4 4\n"
        );
        // From a file argument the same, the per-file counter moving with it.
        std::fs::write(dir.path().join("data.txt"), "a\nb\nc\n").unwrap();
        assert_eq!(
            run_args(
                dir.path(),
                &["{ getline; print FNR, NR, NF, $0 }".to_owned(), "data.txt".to_owned()],
                ""
            ),
            "2 2 1 b\n3 3 1 c\n"
        );
    }

    #[test]
    fn a_runaway_recursion_is_reported() {
        let dir = tempfile::TempDir::new().unwrap();
        // gawk's ceiling is the stack's; this one answers with an error and status 2 —
        // never a quietly wrong number.
        let (status, out, err) = run_full(
            dir.path(),
            "function f(n) { return 1 + f(n + 1) }\nBEGIN { print f(0) }",
            "",
        );
        assert_eq!(status, 2);
        assert_eq!(out, "");
        assert!(err.contains("recursion"), "{err}");
        // A deep-but-finite recursion still completes.
        assert_eq!(
            run(
                dir.path(),
                "function f(n) { return n <= 0 ? 0 : 1 + f(n - 1) }\nBEGIN { print f(50) }",
                ""
            ),
            "50\n"
        );
    }

    #[test]
    fn a_trailing_backslash_survives_the_replacement() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(dir.path(), "BEGIN { s = \"a\"; sub(/a/, \"x\\\\\", s); print s }", ""),
            "x\\\n"
        );
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { print gensub(/a/, \"x\\\\\", \"g\", \"aa\") }",
                ""
            ),
            "x\\x\\\n"
        );
    }

    #[test]
    fn return_outside_a_function_is_a_syntax_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let (status, out, err) = run_full(dir.path(), "BEGIN { return }", "");
        assert_eq!((status, out.as_str()), (2, ""));
        assert!(err.contains("return"), "{err}");
        assert_eq!(
            run(
                dir.path(),
                "function f() { return 1 }\nBEGIN { print f() }",
                ""
            ),
            "1\n"
        );
    }

    #[test]
    fn do_while_runs_its_body_before_it_tests() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            run(
                dir.path(),
                "BEGIN { i = 5; do { print \"once\", i } while (i < 3) }",
                ""
            ),
            "once 5\n"
        );
    }

    #[test]
    fn the_ternary_conditional_parses() {
        let dir = tempfile::TempDir::new().unwrap();
        // The parser always had `? :`; the tokenizer had no `:` and refused the program.
        assert_eq!(
            run(dir.path(), "BEGIN { print 1 < 2 ? \"yes\" : \"no\", 0 ? 1 : -1 }", ""),
            "yes -1\n"
        );
        assert_eq!(run(dir.path(), "{ print NR == 2 ? $1 : \"-\" }", "a\nb\nc\n"), "-\nb\n-\n");
        assert_eq!(
            run(
                dir.path(),
                "function sign(n) { return n > 0 ? 1 : (n < 0 ? -1 : 0) }\nBEGIN { print sign(9), sign(-9), sign(0) }",
                ""
            ),
            "1 -1 0\n"
        );
    }
}
