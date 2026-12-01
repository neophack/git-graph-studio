use super::{ByteCompiler, scope_check};
use crate::vm::Constant;
use boa_ast::scope::{BindingLocator, Scope};

impl ByteCompiler<'_> {
    /// Push either a new declarative or function scope on the environment stack.
    #[must_use]
    pub(crate) fn push_scope(&mut self, scope: &Scope) -> u32 {
        self.note_scope_push(scope);
        self.current_open_environments_count += 1;

        let index = self.constants.len() as u32;
        self.constants.push(Constant::Scope(scope.clone()));

        if scope.is_function() {
            self.variable_scope = scope.clone();
        }

        self.lexical_scope = scope.clone();

        index
    }

    /// Push a declarative scope.
    ///
    /// Returns the outer scope.
    #[must_use]
    pub(crate) fn push_declarative_scope(&mut self, scope: Option<&Scope>) -> Option<Scope> {
        let mut scope = scope?.clone();
        if scope_check::active() && scope.all_bindings_local() {
            scope_check::note_push(format!(
                "{}: index {}, ELIDED (all {} bindings local), open {}",
                self.describe_for_check(),
                scope.scope_index(),
                scope.num_bindings(),
                self.current_open_environments_count,
            ));
        }
        if !scope.all_bindings_local() {
            self.note_scope_push(&scope);
            self.current_open_environments_count += 1;
            let index = self.constants.len() as u32;
            self.constants.push(Constant::Scope(scope.clone()));
            self.bytecode.emit_push_scope(index.into());
        }
        std::mem::swap(&mut self.lexical_scope, &mut scope);
        Some(scope)
    }

    /// Pop a declarative scope.
    pub(crate) fn pop_declarative_scope(&mut self, scope: Option<Scope>) {
        if let Some(mut scope) = scope {
            std::mem::swap(&mut self.lexical_scope, &mut scope);
            if !scope.all_bindings_local() {
                self.current_open_environments_count -= 1;
                self.bytecode.emit_pop_environment();
            }
        }
    }

    /// Pops the top scope.
    pub(crate) fn pop_scope(&mut self) {
        self.current_open_environments_count -= 1;
    }

    /// GGS-patch (the scope-index check): the scope-index numbering position this code
    /// block stands at — the index of its innermost pushed environment, or its definition
    /// site's position when it pushed nothing. A function defined here starts its own
    /// numbering one past it.
    pub(crate) fn current_scope_index(&self) -> Option<u32> {
        match self.scope_first {
            Some(first) if self.current_open_environments_count > 0 => {
                Some(first + self.current_open_environments_count - 1)
            }
            _ => self.scope_site,
        }
    }

    /// GGS-patch: hand a nested compiler this block's numbering position.
    pub(crate) fn scope_site(&mut self, site: Option<u32>) {
        self.scope_site = site;
    }

    /// GGS-patch (the scope-index check, see `scope_check`): one scope is about to be
    /// pushed — its compiled index must be `first + count`, and the first push of a nested
    /// function one past its definition site.
    pub(crate) fn note_scope_push(&mut self, scope: &Scope) {
        let actual = scope.scope_index();
        if scope_check::active() {
            let position = format!(
                "{}: index {actual}, push #{}, open {}, bindings {} ({} escaping)",
                self.describe_for_check(),
                u32::from(self.scope_first.is_some()),
                self.current_open_environments_count,
                scope.num_bindings(),
                scope.num_bindings_non_local(),
            );
            match self.scope_first {
                Some(first) => {
                    let expected = first + self.current_open_environments_count;
                    if actual != expected {
                        scope_check::report(format!(
                            "{position}: expected {expected} (first {first} + count {})",
                            self.current_open_environments_count
                        ));
                    } else {
                        scope_check::note_push(position);
                    }
                }
                None => {
                    match self.scope_site {
                        Some(site) if actual != site + 1 => scope_check::report(format!(
                            "{position}: expected {} (the definition site's index {site} + 1)",
                            site + 1
                        )),
                        Some(_) => scope_check::note_push(position),
                        None => {}
                    }
                }
            }
        }
        if self.scope_first.is_none() {
            self.scope_first = Some(actual);
        }
    }

    /// GGS-patch (the scope-index check): a locator is about to be compiled into an
    /// access. A locator's raw scope is the visitor's index plus one (`BindingLocator::
    /// declarative`; below 2 it names a global environment). In the visitor's numbering it
    /// may name an environment this frame pushed (`index < first + count`) or one below the
    /// frame's own (`index < first`); between those is the gap the runtime cannot reach.
    pub(crate) fn note_binding(&self, binding: BindingLocator) {
        if !scope_check::active() {
            return;
        }
        let Some(first) = self.scope_first else {
            return;
        };
        let raw = binding.scope_index();
        if raw < 2 {
            return;
        }
        let index = raw - 1;
        if index < first {
            return;
        }
        let limit = first + self.current_open_environments_count;
        if index >= limit {
            scope_check::report(format!(
                "{}: binding `{}` names scope index {index}, but this frame pushed only up \
                 to {} (first {first}, open {})",
                self.describe_for_check(),
                binding.name().to_std_string_escaped(),
                limit.saturating_sub(1),
                self.current_open_environments_count,
            ));
        }
    }

    /// GGS-patch: the code block's name and position for the scope-index check's reports.
    fn describe_for_check(&self) -> String {
        let name = if self.function_name.is_empty() {
            "<anonymous>".to_owned()
        } else {
            self.function_name.to_std_string_escaped()
        };
        format!("function `{name}`")
    }
}
