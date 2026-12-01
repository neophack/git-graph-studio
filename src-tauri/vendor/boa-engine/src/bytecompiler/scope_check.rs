//! GGS-patch: the scope-index consistency check, behind `GGS_SCOPE_INDEX_CHECK=1`.
//!
//! A compiled locator addresses its environment by an ABSOLUTE index into the runtime
//! environment stack. The number is assigned by `boa_ast`'s `ScopeIndexVisitor` (one per
//! scope it counts), and only matches the runtime when the byte compiler pushes exactly
//! the scopes the visitor counted, in the same order, with the same base. When the two
//! disagree, a binding access reads a neighbouring environment (silently wrong values) or
//! an index past the stack (`environment index must be in range` — a panic that kills the
//! job it ran in).
//!
//! The compiler already tracks its open environments (`current_open_environments_count`),
//! so the invariant is checkable while compiling, without running anything:
//!
//! - every scope the compiler pushes must carry the index the previous push carried plus
//!   one (`first + count`);
//! - the first scope a nested function pushes must be one past the numbering position of
//!   its definition site (which the enclosing compiler hands down);
//! - a locator may only name an environment this frame has pushed, or one below it.
//!
//! `GGS_SCOPE_INDEX_CHECK=trace` additionally prints every push and every elision (a
//! scope whose bindings are all register locals is never pushed). Violations are
//! collected process-wide ([`take_violations`]) and echoed to stderr.
//!
//! The switch is read once per process; the check compiles to a boolean test per push
//! and per binding access when it is off.

use std::sync::{Mutex, OnceLock};

static VIOLATIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("GGS_SCOPE_INDEX_CHECK")
            .is_some_and(|value| !value.is_empty() && value != "0")
    })
}

/// Whether the check runs on this machine.
pub(crate) fn active() -> bool {
    enabled()
}

/// Whether every push is printed too.
fn trace() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("GGS_SCOPE_INDEX_CHECK").is_ok_and(|v| v == "trace"))
}

/// Print one push or elision (the `trace` mode).
pub(crate) fn note_push(message: String) {
    if trace() {
        eprintln!("[scope-index] {message}");
    }
}

/// Record one violation.
pub(crate) fn report(message: String) {
    if let Ok(mut violations) = VIOLATIONS.lock() {
        violations.push(message.clone());
    }
    eprintln!("[scope-index] MISMATCH {message}");
}

/// Take the violations recorded so far.
pub fn take_violations() -> Vec<String> {
    VIOLATIONS
        .lock()
        .map(|mut violations| std::mem::take(&mut *violations))
        .unwrap_or_default()
}
