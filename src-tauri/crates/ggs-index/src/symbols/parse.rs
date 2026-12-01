//! The tree-sitter parser layer (plan M4.1): the structured extraction behind the symbol
//! index and the whole Code Analysis module. Where the viewer's outline scan (viewer/outline)
//! sees line prefixes, this layer sees the syntax tree — so a declaration carries its column,
//! its range, the class or impl it sits in, its visibility, its parameter count and its
//! cyclomatic complexity. It also separates the scopes: a function's parameters and local
//! variables are extracted with their enclosing function's range (2026-11-18, the owner's
//! direction: variables passed as function arguments must be recognized, and a local variable
//! shows only the local scope's definition) and ride [`ParsedFile::locals`],
//! answered per file through [`scope_definitions`]; the global declarations ride `symbols`
//! and are the only ones the workspace index stores. Each grammar is a Cargo feature
//! (plan §3.1's single sanctioned exception to the pure-Rust rule); a language whose feature
//! is off falls back to the outline scan, which stays the extractor for everything the
//! grammars do not cover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator, Tree};

/// One declaration as the syntax tree shows it. Everything the analysis layer needs; the
/// persistent store keeps the subset it can afford on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSymbol {
    pub kind: &'static str,
    pub name: String,
    /// 0-based line and byte column of the name.
    pub line: usize,
    pub column: usize,
    /// 0-based line the whole declaration ends on.
    pub end_line: usize,
    /// The enclosing type: the impl/trait for a Rust method, the class for a Python or C#
    /// method, the receiver type for Go, the `Class::` prefix of an out-of-line C++ method.
    pub container: Option<String>,
    /// Whether the declaration is reachable from outside its file: `pub` (Rust), an upper
    /// case Go name, an `export` (JS/TS), a non-underscore Python name, `public` (Java/C#),
    /// non-`static` (C/C++). The dead-code report treats the rest as candidates.
    pub exported: bool,
    pub params: usize,
    /// Decision points + 1: the cyclomatic complexity of the declaration's body.
    pub complexity: u32,
    /// How deeply control structures nest inside the body.
    pub nesting: u32,
    /// The declaration's first line, capped — what a call graph node shows on hover.
    pub signature: String,
    /// The enclosing function's 0-based line range, for the declarations that live inside
    /// one: the function's parameters and its local variables. `None` for everything
    /// file-scope or type-scope — the workspace index holds only those, and a local is
    /// resolved per file against its scope (2026-11-18, the owner's direction: a hovered
    /// local shows its own scope's definition, never a same-named global).
    pub scope: Option<(usize, usize)>,
    /// The base types a class-like declaration derives from, its `extends`/`implements`
    /// clause's simple names in source order — the relation window's Base/Derived Classes
    /// rings. Empty for everything that derives from nothing.
    pub bases: Vec<String>,
}

/// One call expression: the callee's spelling and, when the grammar names an object, the
/// receiver expression's last identifier (`self.ctx.load()` → receiver `ctx`).
#[derive(Clone, Debug, PartialEq)]
pub struct CallSite {
    pub name: String,
    pub receiver: Option<String>,
    pub line: usize,
    pub column: usize,
}

/// A file's full analysis extraction. The symbol store consumes `symbols`; the analysis
/// engine consumes all three. The scope-local declarations (a function's parameters and
/// its local variables) ride `locals` — never the workspace index, whose names are the
/// global ones; the scope-aware hover and Go-to-Definition read `locals` per file.
#[derive(Default, Clone, Debug)]
pub struct ParsedFile {
    pub symbols: Vec<ParsedSymbol>,
    pub locals: Vec<ParsedSymbol>,
    pub calls: Vec<CallSite>,
    pub imports: Vec<String>,
}

/// Slim symbol record for workspace indexing (`SymbolStore::build` / incremental updates):
/// omits `complexity`, `nesting`, `signature`, `params`, and `scope` so index builds skip
/// per-function body AST walks and 120-char signature allocations.
#[derive(Clone, Debug)]
pub struct IndexSymbol {
    pub kind: &'static str,
    pub name: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub container: Option<String>,
    pub exported: bool,
    pub bases: Vec<String>,
}

/// Slim file extraction for workspace indexing: global declarations + deduplicated callee
/// names (no locals, imports, receivers, or per-function complexity walks).
#[derive(Default, Clone, Debug)]
pub struct IndexParsedFile {
    pub symbols: Vec<IndexSymbol>,
    pub calls: Vec<String>,
}

/// A pathological file cannot stall the pipeline: the extractions stop at these caps.
const MAX_SYMBOLS: usize = 20_000;
const MAX_CALLS: usize = 100_000;

/* ---------- The languages ---------- */

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Lang {
    Rust,
    Python,
    Go,
    JavaScript,
    TypeScript,
    /// JSX-bearing TypeScript: the TS grammar has no JSX nodes, so a `.tsx` file parsed
    /// with it turns every element into an ERROR node and the extraction misses the
    /// declarations, calls and decisions inside — it parses with the TSX grammar (the
    /// same crate, the same query shapes, JSX added).
    Tsx,
    Java,
    C,
    Cpp,
    CSharp,
}

fn lang_of(ext: &str) -> Option<Lang> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "rs" => Lang::Rust,
        "py" => Lang::Python,
        "go" => Lang::Go,
        "js" | "jsx" | "mjs" | "cjs" => Lang::JavaScript,
        "ts" => Lang::TypeScript,
        "tsx" => Lang::Tsx,
        "java" => Lang::Java,
        "c" | "h" => Lang::C,
        "cpp" | "hpp" | "cc" | "hh" | "cxx" | "hxx" | "ipp" => Lang::Cpp,
        "cs" => Lang::CSharp,
        _ => return None,
    })
}

/// The grammar of a language, when its feature is compiled in.
fn language(lang: Lang) -> Option<Language> {
    #[cfg(feature = "grammar-rust")]
    if lang == Lang::Rust {
        return Some(tree_sitter_rust::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-python")]
    if lang == Lang::Python {
        return Some(tree_sitter_python::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-go")]
    if lang == Lang::Go {
        return Some(tree_sitter_go::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-javascript")]
    if lang == Lang::JavaScript {
        return Some(tree_sitter_javascript::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-typescript")]
    if lang == Lang::TypeScript {
        return Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into());
    }
    // One grammar crate serves both languages (LANGUAGE_TSX ships beside
    // LANGUAGE_TYPESCRIPT), so the same `grammar-typescript` feature covers both.
    #[cfg(feature = "grammar-typescript")]
    if lang == Lang::Tsx {
        return Some(tree_sitter_typescript::LANGUAGE_TSX.into());
    }
    #[cfg(feature = "grammar-java")]
    if lang == Lang::Java {
        return Some(tree_sitter_java::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-c")]
    if lang == Lang::C {
        return Some(tree_sitter_c::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-cpp")]
    if lang == Lang::Cpp {
        return Some(tree_sitter_cpp::LANGUAGE.into());
    }
    #[cfg(feature = "grammar-c-sharp")]
    if lang == Lang::CSharp {
        return Some(tree_sitter_c_sharp::LANGUAGE.into());
    }
    #[allow(unreachable_patterns)]
    None
}

/* ---------- The per-language queries ---------- */

const RUST_QUERY: &str = r#"
(function_item name: (identifier) @def.function)
(struct_item name: (type_identifier) @def.struct)
(enum_item name: (type_identifier) @def.enum)
(trait_item name: (type_identifier) @def.interface)
(mod_item name: (identifier) @def.module)
(type_item name: (type_identifier) @def.type)
(macro_definition name: (identifier) @def.macro)
(union_item name: (type_identifier) @def.struct)
(const_item name: (identifier) @def.constant)
(static_item name: (identifier) @def.variable)
(call_expression function: (identifier) @call)
(call_expression function: (field_expression field: (field_identifier) @call))
(call_expression function: (scoped_identifier name: (identifier) @call))
(macro_invocation macro: (identifier) @call)
(use_declaration) @import
(parameter pattern: (identifier) @def.param)
(parameter pattern: (mut_pattern (identifier) @def.param))
(closure_parameters (identifier) @def.param)
(let_declaration pattern: (identifier) @def.variable)
(let_declaration pattern: (mut_pattern (identifier) @def.variable))
"#;

const PYTHON_QUERY: &str = r#"
(function_definition name: (identifier) @def.function)
(class_definition name: (identifier) @def.class)
(call function: (identifier) @call)
(call function: (attribute attribute: (identifier) @call))
(import_statement (dotted_name) @import)
(import_from_statement module_name: (dotted_name) @import)
(import_from_statement module_name: (relative_import) @import)
(parameters (identifier) @def.param)
(parameters (default_parameter name: (identifier) @def.param))
(parameters (typed_parameter (identifier) @def.param))
(parameters (typed_default_parameter name: (identifier) @def.param))
(assignment left: (identifier) @def.variable)
(for_statement left: (identifier) @def.variable)
"#;

const GO_QUERY: &str = r#"
(function_declaration name: (identifier) @def.function)
(method_declaration name: (field_identifier) @def.method)
(type_declaration (type_spec name: (type_identifier) @def.type))
(const_declaration (const_spec name: (identifier) @def.constant))
(call_expression function: (identifier) @call)
(call_expression function: (selector_expression field: (field_identifier) @call))
(import_spec path: (interpreted_string_literal) @import)
(parameter_declaration name: (identifier) @def.param)
(short_var_declaration left: (expression_list (identifier) @def.variable))
(var_declaration (var_spec name: (identifier) @def.variable))
"#;

const JAVASCRIPT_QUERY: &str = r#"
(function_declaration name: (identifier) @def.function)
(generator_function_declaration name: (identifier) @def.function)
(class_declaration name: (identifier) @def.class)
(method_definition name: (property_identifier) @def.method)
(lexical_declaration (variable_declarator name: (identifier) @def.function value: [(arrow_function) (function_expression)]))
(import_statement source: (string) @import)
(export_statement source: (string) @import)
(call_expression function: (identifier) @call)
(call_expression function: (member_expression property: (property_identifier) @call))
(call_expression function: (identifier) @call arguments: (arguments (string) @import.req))
(new_expression constructor: (identifier) @call.new)
(formal_parameters (identifier) @def.param)
(formal_parameters (assignment_pattern left: (identifier) @def.param))
(variable_declaration (variable_declarator name: (identifier) @def.variable))
(lexical_declaration (variable_declarator name: (identifier) @def.variable))
"#;

/// TypeScript, TSX and the grammar shapes share one query (all name classes with a
/// type_identifier; the TSX grammar adds JSX nodes the query does not touch).
const TYPESCRIPT_QUERY: &str = r#"
(function_declaration name: (identifier) @def.function)
(generator_function_declaration name: (identifier) @def.function)
(class_declaration name: (type_identifier) @def.class)
(abstract_class_declaration name: (type_identifier) @def.class)
(interface_declaration name: (type_identifier) @def.interface)
(enum_declaration name: (identifier) @def.enum)
(type_alias_declaration name: (type_identifier) @def.type)
(method_definition name: (property_identifier) @def.method)
(lexical_declaration (variable_declarator name: (identifier) @def.function value: [(arrow_function) (function_expression)]))
(import_statement source: (string) @import)
(export_statement source: (string) @import)
(call_expression function: (identifier) @call)
(call_expression function: (member_expression property: (property_identifier) @call))
(call_expression function: (identifier) @call arguments: (arguments (string) @import.req))
(new_expression constructor: (identifier) @call.new)
(formal_parameters (required_parameter pattern: (identifier) @def.param))
(formal_parameters (optional_parameter pattern: (identifier) @def.param))
(variable_declaration (variable_declarator name: (identifier) @def.variable))
(lexical_declaration (variable_declarator name: (identifier) @def.variable))
"#;

const JAVA_QUERY: &str = r#"
(class_declaration name: (identifier) @def.class)
(interface_declaration name: (identifier) @def.interface)
(enum_declaration name: (identifier) @def.enum)
(record_declaration name: (identifier) @def.class)
(method_declaration name: (identifier) @def.method)
(constructor_declaration name: (identifier) @def.method)
(enum_constant name: (identifier) @def.constant)
(method_invocation name: (identifier) @call)
(object_creation_expression type: (type_identifier) @call.new)
(import_declaration (scoped_identifier) @import)
(formal_parameter name: (identifier) @def.param)
(local_variable_declaration (variable_declarator name: (identifier) @def.variable))
"#;

const C_QUERY: &str = r#"
(function_definition declarator: (function_declarator declarator: (identifier) @def.function))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @def.function)))
(function_definition declarator: (pointer_declarator declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @def.function))))
(function_definition declarator: (parenthesized_declarator (pointer_declarator declarator: (function_declarator declarator: (identifier) @def.function))))
(struct_specifier name: (type_identifier) @def.struct body: (field_declaration_list))
(union_specifier name: (type_identifier) @def.struct body: (field_declaration_list))
(enum_specifier name: (type_identifier) @def.enum body: (enumerator_list))
(enumerator name: (identifier) @def.constant)
(field_declaration declarator: (field_identifier) @def.field)
(field_declaration declarator: (pointer_declarator declarator: (field_identifier) @def.field))
(field_declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (field_identifier) @def.field)))
(field_declaration declarator: (array_declarator declarator: (field_identifier) @def.field))
(field_declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (field_identifier) @def.field)))
(field_declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (field_identifier) @def.field))))
(type_definition declarator: (type_identifier) @def.type)
(type_definition declarator: (pointer_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (pointer_declarator declarator: (pointer_declarator declarator: (type_identifier) @def.type)))
(type_definition declarator: (array_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (function_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (type_identifier) @def.type))))
(preproc_def name: (identifier) @def.macro)
(preproc_function_def name: (identifier) @def.macro)
(declaration declarator: (identifier) @def.variable)
(declaration declarator: (init_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable))))
(declaration declarator: (array_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.variable))))
(call_expression function: (identifier) @call)
(call_expression function: (field_expression field: (field_identifier) @call))
(preproc_include path: (string_literal) @import)
(parameter_declaration declarator: (identifier) @def.param)
(parameter_declaration declarator: (pointer_declarator declarator: (identifier) @def.param))
(parameter_declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.param)))
(parameter_declaration declarator: (array_declarator declarator: (identifier) @def.param))
(parameter_declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.param)))
(parameter_declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.param))))
(declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.variable))))
(declaration declarator: (init_declarator declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.variable)))))
"#;

const CPP_QUERY: &str = r#"
(function_definition declarator: (function_declarator declarator: (identifier) @def.function))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @def.function)))
(function_definition declarator: (pointer_declarator declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @def.function))))
(function_definition declarator: (reference_declarator (function_declarator declarator: (identifier) @def.function)))
(function_definition declarator: (function_declarator declarator: (field_identifier) @def.method))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (field_identifier) @def.method)))
(function_definition declarator: (reference_declarator (function_declarator declarator: (field_identifier) @def.method)))
(function_definition declarator: (function_declarator declarator: (qualified_identifier) @def.method))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (qualified_identifier) @def.method)))
(function_definition declarator: (reference_declarator (function_declarator declarator: (qualified_identifier) @def.method)))
(function_definition declarator: (function_declarator declarator: (destructor_name) @def.method))
(function_definition declarator: (function_declarator declarator: (operator_name) @def.method))
(function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (operator_name) @def.method)))
(function_definition declarator: (reference_declarator (function_declarator declarator: (operator_name) @def.method)))
(namespace_definition name: (namespace_identifier) @def.module)
(struct_specifier name: (type_identifier) @def.struct body: (field_declaration_list))
(union_specifier name: (type_identifier) @def.struct body: (field_declaration_list))
(class_specifier name: (type_identifier) @def.class body: (field_declaration_list))
(enum_specifier name: (type_identifier) @def.enum body: (enumerator_list))
(enumerator name: (identifier) @def.constant)
(field_declaration declarator: (field_identifier) @def.field)
(field_declaration declarator: (pointer_declarator declarator: (field_identifier) @def.field))
(field_declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (field_identifier) @def.field)))
(field_declaration declarator: (reference_declarator (field_identifier) @def.field))
(field_declaration declarator: (array_declarator declarator: (field_identifier) @def.field))
(field_declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (field_identifier) @def.field)))
(field_declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (field_identifier) @def.field))))
(type_definition declarator: (type_identifier) @def.type)
(type_definition declarator: (pointer_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (pointer_declarator declarator: (pointer_declarator declarator: (type_identifier) @def.type)))
(type_definition declarator: (array_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (function_declarator declarator: (type_identifier) @def.type))
(type_definition declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (type_identifier) @def.type))))
(alias_declaration name: (type_identifier) @def.type)
(preproc_def name: (identifier) @def.macro)
(preproc_function_def name: (identifier) @def.macro)
(declaration declarator: (identifier) @def.variable)
(declaration declarator: (init_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (reference_declarator (identifier) @def.variable))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.variable))))
(declaration declarator: (init_declarator declarator: (reference_declarator (identifier) @def.variable)))
(declaration declarator: (array_declarator declarator: (identifier) @def.variable))
(declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (array_declarator declarator: (identifier) @def.variable)))
(declaration declarator: (init_declarator declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.variable))))
(call_expression function: (identifier) @call)
(call_expression function: (field_expression field: (field_identifier) @call))
(call_expression function: (qualified_identifier) @call)
(preproc_include path: (string_literal) @import)
(parameter_declaration declarator: (identifier) @def.param)
(parameter_declaration declarator: (pointer_declarator declarator: (identifier) @def.param))
(parameter_declaration declarator: (pointer_declarator declarator: (pointer_declarator declarator: (identifier) @def.param)))
(parameter_declaration declarator: (reference_declarator (identifier) @def.param))
(parameter_declaration declarator: (array_declarator declarator: (identifier) @def.param))
(parameter_declaration declarator: (pointer_declarator declarator: (array_declarator declarator: (identifier) @def.param)))
(parameter_declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.param))))
(parameter_declaration declarator: (function_declarator declarator: (parenthesized_declarator (reference_declarator (identifier) @def.param))))
(declaration declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.variable))))
(declaration declarator: (init_declarator declarator: (function_declarator declarator: (parenthesized_declarator (pointer_declarator declarator: (identifier) @def.variable)))))
"#;

const CSHARP_QUERY: &str = r#"
(class_declaration name: (identifier) @def.class)
(struct_declaration name: (identifier) @def.struct)
(interface_declaration name: (identifier) @def.interface)
(enum_declaration name: (identifier) @def.enum)
(record_declaration name: (identifier) @def.class)
(namespace_declaration name: (identifier) @def.module)
(method_declaration name: (identifier) @def.method)
(constructor_declaration name: (identifier) @def.method)
(enum_member_declaration name: (identifier) @def.constant)
(invocation_expression function: (identifier) @call)
(invocation_expression function: (member_access_expression name: (identifier) @call))
(object_creation_expression type: (identifier) @call.new)
(using_directive) @import
(parameter name: (identifier) @def.param)
(local_declaration_statement (variable_declaration (variable_declarator name: (identifier) @def.variable)))
"#;

fn query_text(lang: Lang) -> &'static str {
    match lang {
        Lang::Rust => RUST_QUERY,
        Lang::Python => PYTHON_QUERY,
        Lang::Go => GO_QUERY,
        Lang::JavaScript => JAVASCRIPT_QUERY,
        Lang::TypeScript | Lang::Tsx => TYPESCRIPT_QUERY,
        Lang::Java => JAVA_QUERY,
        Lang::C => C_QUERY,
        Lang::Cpp => CPP_QUERY,
        Lang::CSharp => CSHARP_QUERY,
    }
}

fn query(lang: Lang) -> Option<&'static Query> {
    static QUERIES: OnceLock<HashMap<Lang, Query>> = OnceLock::new();
    let queries = QUERIES.get_or_init(|| {
        let mut map = HashMap::new();
        for lang in [
            Lang::Rust,
            Lang::Python,
            Lang::Go,
            Lang::JavaScript,
            Lang::TypeScript,
            Lang::Tsx,
            Lang::Java,
            Lang::C,
            Lang::Cpp,
            Lang::CSharp,
        ] {
            if let Some(language) = language(lang) {
                match Query::new(&language, query_text(lang)) {
                    // An embedded query that does not compile is a programming error caught
                    // by this module's tests; the panic keeps it loud instead of silently
                    // emptying a language's extraction.
                    Ok(query) => {
                        map.insert(lang, query);
                    }
                    Err(error) => panic!("the {lang:?} query does not compile: {error:?}"),
                }
            }
        }
        map
    });
    queries.get(&lang)
}

/* ---------- Parsers and the entry points ---------- */

thread_local! {
    /// One parser per language per rayon worker (a parser holds grammar state; sharing it
    /// across threads is neither possible nor wanted).
    static PARSERS: RefCell<HashMap<Lang, Parser>> = RefCell::new(HashMap::new());
    /// One reusable QueryCursor per rayon worker (avoids repeated internal buffer allocs).
    static QUERY_CURSOR: RefCell<QueryCursor> = RefCell::new(QueryCursor::new());
}

fn parse_tree(lang: Lang, text: &str) -> Option<Tree> {
    let language = language(lang)?;
    PARSERS.with(|parsers| {
        let mut parsers = parsers.borrow_mut();
        let parser = parsers.entry(lang).or_insert_with(|| {
            let mut parser = Parser::new();
            if parser.set_language(&language).is_err() {
                // A grammar/core ABI mismatch cannot be repaired at runtime; the empty
                // parser below yields no tree and the caller falls back.
                parser = Parser::new();
            }
            parser
        });
        parser.parse(text, None)
    })
}

/// The declarations of a file — what the symbol store indexes. Languages without a compiled
/// grammar fall back to the viewer's outline scan, with the ranges a prefix scan cannot know.
pub fn parse_symbols(text: &str, ext: &str) -> Vec<ParsedSymbol> {
    parse_file(text, ext).symbols
}

/// The scope-local declarations covering `line` whose name is `name`, the innermost
/// scope first — the per-file half of the hover and Go-to-Definition: a name declared
/// inside the enclosing function of the use site is that local or parameter, never a
/// same-named global from the index. `text` is the caller's live buffer (the editor's
/// own document, so an unsaved edit answers as written); an empty answer means the site
/// is outside every local's scope and the caller falls back to the index.
pub fn scope_definitions(text: &str, ext: &str, line: usize, name: &str) -> Vec<ParsedSymbol> {
    let mut hits: Vec<ParsedSymbol> = parse_file(text, ext)
        .locals
        .into_iter()
        .filter(|s| s.name == name && s.scope.is_some_and(|(from, to)| from <= line && line <= to))
        .collect();
    // The tightest scope leads: a parameter or local of the innermost function beats a
    // same-named one an enclosing function declares (the closure case).
    hits.sort_by_key(|s| {
        s.scope
            .map_or(usize::MAX, |(from, to)| to.saturating_sub(from))
    });
    hits.truncate(8);
    hits
}

/// The declarations, call sites and imports of a file — the Code Analysis engine's input.
pub fn parse_file(text: &str, ext: &str) -> ParsedFile {
    let Some(lang) = lang_of(ext) else {
        return ParsedFile {
            symbols: outline_fallback(text, ext),
            locals: Vec::new(),
            calls: Vec::new(),
            imports: Vec::new(),
        };
    };
    if language(lang).is_none() {
        return ParsedFile {
            symbols: outline_fallback(text, ext),
            locals: Vec::new(),
            calls: Vec::new(),
            imports: Vec::new(),
        };
    }
    let Some(tree) = parse_tree(lang, text) else {
        return ParsedFile::default();
    };
    let Some(query) = query(lang) else {
        return ParsedFile::default();
    };
    let mut out = ParsedFile::default();
    QUERY_CURSOR.with(|cell| {
        let mut cursor = cell.borrow_mut();
        let mut matches = cursor.matches(query, tree.root_node(), text.as_bytes());
        while let Some(match_) = matches.next() {
            // One match carries one def capture, or a call (with an optional require source);
            // imports are their own patterns. Copy positions out before `next()` lends the
            // match again.
            let mut call: Option<(String, Option<String>, usize, usize)> = None;
            let mut require_source: Option<String> = None;
            for cap in match_.captures {
                let node = cap.node;
                let capture = query.capture_names()[cap.index as usize];
                let text_of = |node: tree_sitter::Node| &text[node.byte_range()];
                if let Some(kind) = capture.strip_prefix("def.") {
                    // A JS/TS declarator with a function value is already indexed as the
                    // function (`const f = () => …`); the plain-variable pattern matches the
                    // same node and would double-list it.
                    if shadowed_by_function(lang, kind, node) {
                        continue;
                    }
                    let symbol = symbol_of(lang, kind, node, text);
                    if symbol.scope.is_some() {
                        if out.locals.len() < MAX_SYMBOLS {
                            out.locals.push(symbol);
                        }
                    } else if kind == "param" {
                        // A parameter never lives at file scope: one whose enclosing-function
                        // walk finds nothing sits in a TYPE position — a prototype's, a
                        // function-pointer typedef's, a callback parameter's inner list. It
                        // defines nothing anywhere (not a local, not a global); indexing it
                        // made the hover's global fallback show another function's parameter
                        // for a name the scope half could not capture (2026-11-19).
                        continue;
                    } else if out.symbols.len() < MAX_SYMBOLS {
                        out.symbols.push(symbol);
                    }
                } else if capture == "call" || capture == "call.new" {
                    let mut name = text_of(node).to_owned();
                    let mut receiver = call_receiver(lang, node, text);
                    // A C++ qualified call spells `A::f()`; the qualifier is the receiver.
                    if lang == Lang::Cpp {
                        let split = name
                            .split_once("::")
                            .map(|(q, t)| (q.to_owned(), t.to_owned()));
                        if let Some((qualifier, tail)) = split {
                            name = tail;
                            receiver = Some(qualifier);
                        }
                    }
                    call = Some((
                        name,
                        receiver,
                        node.start_position().row,
                        node.start_position().column,
                    ));
                } else if capture == "import" {
                    out.imports.push(import_of(lang, node, text));
                } else if capture == "import.req" {
                    require_source = Some(unquote(text_of(node)));
                }
            }
            if let Some((name, receiver, line, column)) = call {
                // `require('x')` is an import, not a call edge.
                if require_source.is_some() && name == "require" {
                    if let Some(source) = require_source {
                        out.imports.push(source);
                    }
                    continue;
                }
                if out.calls.len() < MAX_CALLS {
                    out.calls.push(CallSite {
                        name,
                        receiver,
                        line,
                        column,
                    });
                }
            }
        }
    });
    if matches!(lang, Lang::C | Lang::Cpp) {
        append_missing_c_macros_parsed(text, &mut out.symbols);
    }
    out
}

/// Conditional-compilation-aware wrapper around [`parse_file`]: for C/C++ sources,
/// blanks out inactive `#ifdef`/`#if` branches under `macros` (preserving exact 0-based
/// line numbers) before building the syntax tree.
pub fn parse_file_with_macros(
    text: &str,
    ext: &str,
    macros: &HashMap<String, Option<i64>>,
) -> ParsedFile {
    if matches!(lang_of(ext), Some(Lang::C | Lang::Cpp)) {
        if let Some(pruned) = crate::symbols::preprocessor::strip_inactive_lines(text, macros) {
            return parse_file(&pruned, ext);
        }
    }
    parse_file(text, ext)
}

/// Conditional-compilation-aware wrapper around [`parse_for_index`]: blanks inactive
/// C/C++ preprocessor branches under `macros` before indexing while preserving line numbers.
pub fn parse_for_index_with_macros(
    text: &str,
    ext: &str,
    macros: &HashMap<String, Option<i64>>,
) -> IndexParsedFile {
    if matches!(lang_of(ext), Some(Lang::C | Lang::Cpp)) {
        if let Some(pruned) = crate::symbols::preprocessor::strip_inactive_lines(text, macros) {
            return parse_for_index(&pruned, ext);
        }
    }
    parse_for_index(text, ext)
}

/// Project-aware conditional-compilation wrapper around [`parse_file`]: uses per-file
/// `compile_commands.json` macros, `.ggs/conditions.json` overrides, and transitive
/// `#include "..."` macro propagation to prune inactive C/C++ branches before full AST
/// extraction (used by `ggs-analysis`).
pub fn parse_file_in_project(
    root: &str,
    rel_path: &str,
    text: &str,
    ext: &str,
    db: &crate::symbols::preprocessor::CompileCommandsDb,
) -> ParsedFile {
    if matches!(lang_of(ext), Some(Lang::C | Lang::Cpp)) {
        if let Some(pruned) =
            crate::symbols::preprocessor::strip_inactive_lines_in_project(root, rel_path, text, db)
        {
            return parse_file(&pruned, ext);
        }
    }
    parse_file(text, ext)
}

/// Project-aware conditional-compilation wrapper around [`parse_for_index`]: uses per-file
/// `compile_commands.json` macros, `.ggs/conditions.json` overrides, and transitive
/// `#include "..."` macro propagation to prune inactive C/C++ branches before indexing.
pub fn parse_for_index_in_project(
    root: &str,
    rel_path: &str,
    text: &str,
    ext: &str,
    db: &crate::symbols::preprocessor::CompileCommandsDb,
) -> IndexParsedFile {
    if matches!(lang_of(ext), Some(Lang::C | Lang::Cpp)) {
        if let Some(pruned) =
            crate::symbols::preprocessor::strip_inactive_lines_in_project(root, rel_path, text, db)
        {
            return parse_for_index(&pruned, ext);
        }
    }
    parse_for_index(text, ext)
}

/// Fast-path extraction for `SymbolStore` indexing: produces the exact same global
/// declarations and deduplicated call names as [`parse_file`], while skipping per-function
/// complexity AST walks, 120-char signature allocations, parameter/local allocations,
/// import parsing, and call-receiver extraction.
pub fn parse_for_index(text: &str, ext: &str) -> IndexParsedFile {
    let Some(lang) = lang_of(ext) else {
        return IndexParsedFile {
            symbols: outline_fallback(text, ext)
                .into_iter()
                .map(|s| IndexSymbol {
                    kind: s.kind,
                    name: s.name,
                    line: s.line,
                    column: s.column,
                    end_line: s.end_line,
                    container: s.container,
                    exported: s.exported,
                    bases: s.bases,
                })
                .collect(),
            calls: Vec::new(),
        };
    };
    if language(lang).is_none() {
        return IndexParsedFile {
            symbols: outline_fallback(text, ext)
                .into_iter()
                .map(|s| IndexSymbol {
                    kind: s.kind,
                    name: s.name,
                    line: s.line,
                    column: s.column,
                    end_line: s.end_line,
                    container: s.container,
                    exported: s.exported,
                    bases: s.bases,
                })
                .collect(),
            calls: Vec::new(),
        };
    }
    let Some(tree) = parse_tree(lang, text) else {
        return IndexParsedFile::default();
    };
    let Some(query) = query(lang) else {
        return IndexParsedFile::default();
    };
    let mut out = IndexParsedFile::default();
    let mut seen_calls: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut call_count = 0usize;
    let capture_names = query.capture_names();
    QUERY_CURSOR.with(|cell| {
        let mut cursor = cell.borrow_mut();
        let mut matches = cursor.matches(query, tree.root_node(), text.as_bytes());
        while let Some(match_) = matches.next() {
            let mut call_name: Option<&str> = None;
            let mut has_require_source = false;
            for cap in match_.captures {
                let node = cap.node;
                let capture = capture_names[cap.index as usize];
                if let Some(kind) = capture.strip_prefix("def.") {
                    // Parameters are never indexed globally.
                    if kind == "param" {
                        continue;
                    }
                    if shadowed_by_function(lang, kind, node) {
                        continue;
                    }
                    // Skip function-scoped local variables before allocating anything.
                    if kind == "variable" && enclosing_scope(lang, node).is_some() {
                        continue;
                    }
                    if out.symbols.len() < MAX_SYMBOLS {
                        out.symbols.push(index_symbol_of(lang, kind, node, text));
                    }
                } else if capture == "call" || capture == "call.new" {
                    let mut raw = &text[node.byte_range()];
                    if lang == Lang::Cpp {
                        if let Some((_, tail)) = raw.split_once("::") {
                            raw = tail;
                        }
                    }
                    call_name = Some(raw);
                } else if capture == "import.req" {
                    has_require_source = true;
                }
            }
            if let Some(name) = call_name {
                if has_require_source && name == "require" {
                    continue;
                }
                if call_count < MAX_CALLS {
                    call_count += 1;
                    if seen_calls.insert(name) {
                        out.calls.push(name.to_owned());
                    }
                }
            }
        }
    });
    if is_c_cpp_header(ext) {
        append_header_prototypes(&tree, text, lang, &mut out.symbols);
    }
    if matches!(lang, Lang::C | Lang::Cpp) {
        append_missing_c_macros_index(text, &mut out.symbols);
    }
    out.calls.sort_unstable();
    out
}

/// Fallback scanner for C/C++ `#define` directives that tree-sitter drops when a macro
/// body contains inline `/* ... */` block comments or unusual preprocessor tokens.
fn scan_c_macro_defs(text: &str) -> Vec<(String, usize, usize, usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut in_block = false;
    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        if !in_block {
            let trimmed = line.trim_start();
            if let Some(after_hash) = trimmed.strip_prefix('#') {
                let after_ws = after_hash.trim_start_matches([' ', '\t']);
                if let Some(rest) = after_ws.strip_prefix("define") {
                    if rest.starts_with([' ', '\t']) {
                        let after_kw = rest.trim_start_matches([' ', '\t']);
                        let name_len = after_kw
                            .bytes()
                            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                            .count();
                        if name_len > 0 {
                            let name = &after_kw[..name_len];
                            if name
                                .as_bytes()
                                .first()
                                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                            {
                                let col = after_kw.as_ptr() as usize - line.as_ptr() as usize;
                                let mut end_line = idx;
                                while end_line + 1 < lines.len()
                                    && lines[end_line].trim_end().ends_with('\\')
                                {
                                    end_line += 1;
                                }
                                let sig: String =
                                    line.chars().take(120).collect::<String>().trim().to_owned();
                                out.push((name.to_owned(), idx, col, end_line, sig));
                            }
                        }
                    }
                }
            }
        }
        // Update block-comment state across this line (ignoring strings and // comments).
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut in_str: Option<u8> = None;
        while i < bytes.len() {
            if in_block {
                if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    in_block = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = in_str {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                in_str = Some(bytes[i]);
                i += 1;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
            i += 1;
        }
        idx += 1;
    }
    out
}

fn append_missing_c_macros_index(text: &str, out: &mut Vec<IndexSymbol>) {
    let mut existing: std::collections::HashSet<(String, usize)> = out
        .iter()
        .map(|s| (s.name.clone(), s.line))
        .collect();
    for (name, line, column, end_line, _) in scan_c_macro_defs(text) {
        if out.len() >= MAX_SYMBOLS {
            break;
        }
        if existing.insert((name.clone(), line)) {
            out.push(IndexSymbol {
                kind: "macro",
                name,
                line,
                column,
                end_line,
                container: None,
                exported: true,
                bases: Vec::new(),
            });
        }
    }
}

fn append_missing_c_macros_parsed(text: &str, out: &mut Vec<ParsedSymbol>) {
    let mut existing: std::collections::HashSet<(String, usize)> = out
        .iter()
        .map(|s| (s.name.clone(), s.line))
        .collect();
    for (name, line, column, end_line, signature) in scan_c_macro_defs(text) {
        if out.len() >= MAX_SYMBOLS {
            break;
        }
        if existing.insert((name.clone(), line)) {
            out.push(ParsedSymbol {
                kind: "macro",
                name,
                line,
                column,
                end_line,
                container: None,
                exported: true,
                params: 0,
                complexity: 1,
                nesting: 0,
                signature,
                scope: None,
                bases: Vec::new(),
            });
        }
    }
}

fn is_c_cpp_header(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "h" | "hpp" | "hh" | "hxx" | "h++" | "ipp"
    )
}

/// Extract function and method prototype declarations (`int init(int x);`, `virtual void run() = 0;`)
/// in C/C++ header files so header-only API declarations are indexed alongside definitions.
fn append_header_prototypes(
    tree: &Tree,
    text: &str,
    lang: Lang,
    out: &mut Vec<IndexSymbol>,
) {
    let mut existing: std::collections::HashSet<(String, usize)> = out
        .iter()
        .map(|s| (s.name.clone(), s.line))
        .collect();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let k = node.kind();
        if k == "declaration" || k == "field_declaration" {
            if let Some(decl) = node.child_by_field_name("declarator") {
                if let Some((name_node, is_fn)) = unwrap_fn_proto_declarator(decl) {
                    if is_fn {
                        let raw_name = &text[name_node.byte_range()];
                        let line = name_node.start_position().row;
                        if !raw_name.is_empty() && existing.insert((raw_name.to_owned(), line)) {
                            let container = container_of(lang, Some(node), text);
                            let sym_kind = if container.is_some() {
                                "method"
                            } else {
                                "function"
                            };
                            if out.len() < MAX_SYMBOLS {
                                out.push(IndexSymbol {
                                    kind: sym_kind,
                                    name: raw_name.to_owned(),
                                    line,
                                    column: name_node.start_position().column,
                                    end_line: end_row_of(node),
                                    container,
                                    exported: exported_of(lang, Some(node), raw_name, text),
                                    bases: Vec::new(),
                                });
                            }
                        }
                    }
                }
            }
        }
        if k != "function_definition" {
            let child_count = node.named_child_count();
            for i in (0..child_count).rev() {
                if let Some(ch) = node.named_child(i as u32) {
                    stack.push(ch);
                }
            }
        }
    }
}

fn unwrap_fn_proto_declarator(mut node: tree_sitter::Node) -> Option<(tree_sitter::Node, bool)> {
    let mut saw_fn = false;
    loop {
        match node.kind() {
            "function_declarator" => {
                saw_fn = true;
                node = node.child_by_field_name("declarator")?;
            }
            "pointer_declarator" | "reference_declarator" => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    node = inner;
                } else {
                    node = node.named_child(0)?;
                }
            }
            "identifier" | "field_identifier" | "destructor_name" | "operator_name" => {
                return Some((node, saw_fn));
            }
            _ => return None,
        }
    }
}

/// Slim counterpart of [`symbol_of`] for workspace indexing: omits `complexity_of`,
/// `signature`, `params`, and `scope`.
fn index_symbol_of(
    lang: Lang,
    capture_kind: &'static str,
    name_node: tree_sitter::Node,
    text: &str,
) -> IndexSymbol {
    let decl = name_node.parent();
    let scope = if matches!(lang, Lang::C | Lang::Cpp) {
        let mut node = decl;
        while let Some(current) = node {
            if current.kind().ends_with("declarator") {
                node = current.parent();
            } else {
                break;
            }
        }
        node.or(decl)
    } else {
        decl
    };
    let raw_name = &text[name_node.byte_range()];
    let (name, name_container) = if raw_name.contains("::") && matches!(lang, Lang::Cpp) {
        let head = raw_name
            .split("::")
            .find(|p| !p.is_empty())
            .unwrap_or(raw_name);
        let tail = raw_name
            .rsplit("::")
            .find(|p| !p.is_empty())
            .unwrap_or(raw_name);
        (tail.to_owned(), Some(head.to_owned()))
    } else {
        (raw_name.to_owned(), None)
    };
    let container = name_container
        .or_else(|| container_of(lang, scope, text))
        .filter(|c| !c.is_empty());
    let kind = match lang {
        Lang::Go if capture_kind == "type" => {
            let type_kind = decl
                .and_then(|d| d.child_by_field_name("type"))
                .map(|t| t.kind())
                .unwrap_or("");
            match type_kind {
                "struct_type" => "struct",
                "interface_type" => "interface",
                _ => "type",
            }
        }
        Lang::Rust | Lang::Python if capture_kind == "function" && container.is_some() => "method",
        _ => capture_kind,
    };
    let (line, column) = {
        let typedef_start = if matches!(lang, Lang::C | Lang::Cpp) && kind == "type" {
            scope
                .filter(|s| s.kind() == "type_definition")
                .map(|s| s.start_position())
        } else {
            None
        };
        let p = typedef_start.unwrap_or_else(|| name_node.start_position());
        (p.row, p.column)
    };
    let end_line = scope.map(end_row_of).unwrap_or(line);
    let exported = exported_of(lang, scope, &name, text);
    let bases = if matches!(kind, "class" | "struct" | "interface") {
        base_names(lang, decl, text)
    } else {
        Vec::new()
    };
    IndexSymbol {
        kind,
        name,
        line,
        column,
        end_line,
        container,
        exported,
        bases,
    }
}

/// The outline scan dressed as parsed symbols — the fallback for a language whose grammar
/// feature is off.
fn outline_fallback(text: &str, ext: &str) -> Vec<ParsedSymbol> {
    ggs_text::viewer::outline_symbols_for(text, ext)
        .into_iter()
        .map(|s| ParsedSymbol {
            kind: match s.kind.as_str() {
                "function" => "function",
                "method" => "method",
                "class" => "class",
                "struct" => "struct",
                "interface" => "interface",
                "enum" => "enum",
                "module" => "module",
                _ => "type",
            },
            name: s.name,
            line: s.line,
            column: 0,
            end_line: s.line,
            container: None,
            exported: true,
            params: 0,
            complexity: 1,
            nesting: 0,
            signature: String::new(),
            scope: None,
            bases: Vec::new(),
        })
        .collect()
}

/* ---------- Per-language post-processing ---------- */

fn text_last_segment(text: &str) -> String {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .rfind(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// The declaration a captured name node belongs to, its kind normalised, its container,
/// visibility and shape read off the tree around it.
fn symbol_of(
    lang: Lang,
    capture_kind: &'static str,
    name_node: tree_sitter::Node,
    text: &str,
) -> ParsedSymbol {
    let decl = name_node.parent();
    // C/C++ names sit inside declarator chains (`function_definition declarator:
    // (pointer_declarator declarator: (function_declarator declarator: name))`); the body,
    // the `static` and the end of the declaration live on the enclosing function_definition.
    let scope = if matches!(lang, Lang::C | Lang::Cpp) {
        let mut node = decl;
        while let Some(current) = node {
            if current.kind().ends_with("declarator") {
                node = current.parent();
            } else {
                break;
            }
        }
        node.or(decl)
    } else {
        decl
    };
    let raw_name = &text[name_node.byte_range()];
    // A C++ out-of-line definition spells `Class::method`; the container is in the name.
    let (name, name_container) = if raw_name.contains("::") && matches!(lang, Lang::Cpp) {
        let head = raw_name
            .split("::")
            .find(|p| !p.is_empty())
            .unwrap_or(raw_name);
        let tail = raw_name
            .rsplit("::")
            .find(|p| !p.is_empty())
            .unwrap_or(raw_name);
        (tail.to_owned(), Some(head.to_owned()))
    } else {
        (raw_name.to_owned(), None)
    };
    let container = name_container
        .or_else(|| container_of(lang, scope, text))
        .filter(|c| !c.is_empty());
    let kind = match lang {
        Lang::Go if capture_kind == "type" => {
            // Go's `type X …` is struct/interface/type by its right-hand side.
            let type_kind = decl
                .and_then(|d| d.child_by_field_name("type"))
                .map(|t| t.kind())
                .unwrap_or("");
            match type_kind {
                "struct_type" => "struct",
                "interface_type" => "interface",
                _ => "type",
            }
        }
        // A Rust or Python function with a container is a method — the grammars have no
        // separate node for it.
        Lang::Rust | Lang::Python if capture_kind == "function" && container.is_some() => "method",
        _ if capture_kind == "param" => "parameter",
        _ => capture_kind,
    };
    let (line, column) = {
        // A C/C++ typedef's name sits on its last line (`} Size;`); the definition begins
        // where the type begins — a hover of the name slices from the `typedef` keyword
        // through the end instead of the last line alone.
        let typedef_start = if matches!(lang, Lang::C | Lang::Cpp) && kind == "type" {
            scope
                .filter(|s| s.kind() == "type_definition")
                .map(|s| s.start_position())
        } else {
            None
        };
        let p = typedef_start.unwrap_or_else(|| name_node.start_position());
        (p.row, p.column)
    };
    // A preprocessor directive's node includes its trailing newline: an end at column 0
    // of the next row means the directive's own last row is one above (`#define` and its
    // `\` continuations all report the line after them otherwise).
    let end_line = scope.map(end_row_of).unwrap_or(line);
    let params = decl
        .and_then(|d| d.child_by_field_name("parameters"))
        .map(|p| p.named_child_count())
        .unwrap_or(0);
    // The complexity walk is the parse's most expensive per-declaration work — it reads
    // the whole body. Only a callable's body carries decisions; a variable, type or enum
    // answers the default without the walk (the index build parses every file, so the
    // skip is the build's own speed win).
    let complexity_scope = scope.filter(|_| matches!(kind, "function" | "method" | "macro"));
    let (complexity, nesting) = complexity_scope
        .map(|d| complexity_of(lang, d, text))
        .unwrap_or((1, 0));
    let signature = scope
        .map(|d| {
            let full = &text[d.byte_range()];
            let head = full.split('\n').next().unwrap_or(full);
            head.chars().take(120).collect::<String>().trim().to_owned()
        })
        .unwrap_or_default();
    let exported = exported_of(lang, scope, &name, text);
    // The scope a local lives in: the innermost enclosing function-like node's line
    // range. Parameters and variables are the captures this applies to — every other
    // kind is file- or type-scope by construction. `None` marks the declaration global.
    let scope = if matches!(capture_kind, "param" | "variable") {
        let f = if matches!(lang, Lang::C | Lang::Cpp) && capture_kind == "param" {
            c_family_param_scope(lang, name_node)
        } else {
            enclosing_scope(lang, name_node)
        };
        f.map(|f| (f.start_position().row, end_row_of(f)))
    } else {
        None
    };
    ParsedSymbol {
        kind,
        name,
        line,
        column,
        end_line,
        container,
        exported,
        params,
        complexity,
        nesting,
        signature,
        scope,
        bases: base_names(lang, decl, text),
    }
}

/// The last 0-based row a node's text ends on: an end at column 0 of the next row means
/// the node's own last row is one above (a node whose text carries the trailing newline).
fn end_row_of(node: tree_sitter::Node) -> usize {
    let end = node.end_position();
    if end.column == 0 {
        end.row.saturating_sub(1)
    } else {
        end.row
    }
}

/// The innermost enclosing function-like node of a declaration — the scope its local
/// names live in. The first function-like ancestor wins (a nested function's locals
/// belong to the nested function); reaching the file root finds none and the name is
/// global. Parameters always find one; a variable at file scope finds none.
fn enclosing_scope(lang: Lang, from: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut node = from.parent();
    while let Some(current) = node {
        if is_scope(lang, current.kind()) {
            return Some(current);
        }
        node = current.parent();
    }
    None
}

/// A C-family parameter's function: the declarator chains decide. The name climbs its
/// own declarators (`int a`, `char *buf`, `int (*cb)(void)`) to its
/// `parameter_declaration`, whose `parameter_list`'s parent climbs the HOST's
/// declarators — the first non-declarator node is the enclosing function definition (a
/// real parameter of it) or a declaration / typedef / field_declaration, meaning the
/// parameter names a TYPE position: a prototype's, a function-pointer typedef's, or a
/// callback parameter's inner list (`int (*cb)(void *ctx)` — `ctx` belongs to the
/// callback's own signature, not the host). Such a name owns no scope at all, and
/// [`parse_file`] drops it instead of indexing it as another function's parameter.
fn c_family_param_scope(lang: Lang, from: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut node = from.parent()?;
    while node.kind().ends_with("declarator") {
        node = node.parent()?;
    }
    if node.kind() != "parameter_declaration" {
        return None;
    }
    // parameter_declaration → parameter_list → the host's declarator chain.
    let mut host = node.parent()?.parent()?;
    while host.kind().ends_with("declarator") {
        host = host.parent()?;
    }
    is_scope(lang, host.kind()).then_some(host)
}

/// The node kinds whose bodies carry scope-local names, per language: plain functions
/// and methods, plus the lambdas/closures whose bodies are scopes of their own.
fn is_scope(lang: Lang, kind: &str) -> bool {
    match lang {
        Lang::Rust => matches!(kind, "function_item" | "closure_expression"),
        Lang::Python => matches!(kind, "function_definition" | "lambda"),
        Lang::Go => matches!(
            kind,
            "function_declaration" | "method_declaration" | "func_literal"
        ),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => matches!(
            kind,
            "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "generator_function_expression"
                | "arrow_function"
                | "method_definition"
        ),
        Lang::Java => matches!(
            kind,
            "method_declaration"
                | "constructor_declaration"
                | "compact_constructor_declaration"
                | "lambda_expression"
        ),
        Lang::C => matches!(kind, "function_definition"),
        Lang::Cpp => matches!(kind, "function_definition" | "lambda_expression"),
        Lang::CSharp => matches!(
            kind,
            "method_declaration"
                | "constructor_declaration"
                | "local_function_statement"
                | "lambda_expression"
                | "anonymous_method_expression"
                | "accessor_declaration"
                | "operator_declaration"
        ),
    }
}

/// Whether this capture names a declarator the function-valued patterns already indexed:
/// a JS/TS `const f = () => …` is the function `f`, and its plain-variable twin is noise.
fn shadowed_by_function(lang: Lang, capture_kind: &str, node: tree_sitter::Node) -> bool {
    if capture_kind != "variable"
        || !matches!(lang, Lang::JavaScript | Lang::TypeScript | Lang::Tsx)
    {
        return false;
    }
    let declarator = node.parent();
    declarator
        .filter(|d| d.kind() == "variable_declarator")
        .and_then(|d| d.child_by_field_name("value"))
        .is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function_expression"
            )
        })
}

/// Walk up from a declaration to the type that contains it. A Go method's container is its
/// own receiver, so the declaration node itself is checked before walking; the type
/// declarations are reached only from ABOVE — a class capture's own node must never count
/// as its container (a self-container made every C++/Java/C#/TS class its own member and
/// blinded the nested-class chains the contains rings walk, found 2026-11-20).
fn container_of(lang: Lang, decl: Option<tree_sitter::Node>, text: &str) -> Option<String> {
    let mut node = decl?;
    let mut started = false;
    loop {
        let container = match (lang, node.kind()) {
            (Lang::Rust, "impl_item") if started => node
                .child_by_field_name("type")
                .map(|t| text[t.byte_range()].to_owned())
                .map(|t| t.rsplit("::").next().unwrap_or(&t).to_owned()),
            (Lang::Rust, "trait_item")
            | (Lang::Python, "class_definition")
            | (Lang::JavaScript, "class_declaration")
            | (Lang::JavaScript, "abstract_class_declaration")
            | (Lang::JavaScript, "class_expression")
            | (Lang::TypeScript | Lang::Tsx, "class_declaration")
            | (Lang::TypeScript | Lang::Tsx, "abstract_class_declaration")
            | (Lang::TypeScript | Lang::Tsx, "class_expression")
            | (Lang::Java, "class_declaration")
            | (Lang::Java, "interface_declaration")
            | (Lang::Java, "enum_declaration")
            | (Lang::Java, "record_declaration")
            | (Lang::C | Lang::Cpp, "struct_specifier")
            | (Lang::C | Lang::Cpp, "union_specifier")
            | (Lang::C | Lang::Cpp, "enum_specifier")
            | (Lang::Cpp, "class_specifier")
            | (Lang::Cpp, "namespace_definition")
            | (Lang::CSharp, "class_declaration")
            | (Lang::CSharp, "struct_declaration")
            | (Lang::CSharp, "interface_declaration")
            | (Lang::CSharp, "enum_declaration")
            | (Lang::CSharp, "record_declaration") if started => node
                .child_by_field_name("name")
                .map(|n| text[n.byte_range()].to_owned())
                .or_else(|| {
                    // An anonymous C/C++ typedef struct/union/enum (`typedef struct { ... } Name;`)
                    // takes its enclosing `type_definition`'s declarator name as container.
                    if matches!(lang, Lang::C | Lang::Cpp) {
                        let parent = node.parent()?;
                        if parent.kind() == "type_definition" {
                            return parent
                                .child_by_field_name("declarator")
                                .map(|d| text_last_segment(&text[d.byte_range()]))
                                .filter(|s| !s.is_empty());
                        }
                    }
                    None
                }),
            (Lang::Go, "method_declaration") if !started => node
                .child_by_field_name("receiver")
                .map(|r| text[r.byte_range()].to_owned())
                .map(|r| text_last_segment(&r)),
            _ => None,
        };
        if container.is_some() {
            return container;
        }
        started = true;
        node = node.parent()?;
    }
}

/// The base types a class-like declaration derives from: its base clause's simple names
/// (`extends`/`implements`, the C++ `: public Base`, Python's superclass list, a Rust
/// trait's bounds), source order, deduplicated. The clause's wrapper kinds per language
/// are walked two levels deep — a clause holds the access keywords and, per base, a
/// qualified or templated spelling whose last segment is the simple name the index's
/// name-based lookup resolves. Everything that derives from nothing answers empty.
fn base_names(lang: Lang, decl: Option<tree_sitter::Node>, text: &str) -> Vec<String> {
    fn spelling(node: tree_sitter::Node, text: &str) -> Option<String> {
        // The simple name: cut template/argument lists, split the qualified spelling on
        // its separators, keep the identifier characters of the last segment.
        let raw = &text[node.byte_range()];
        let head = raw.split(['<', '(']).next().unwrap_or(raw);
        let last = head.rsplit([':', '.']).find(|part| !part.is_empty())?;
        let clean: String = last.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect();
        if clean.is_empty() { None } else { Some(clean) }
    }
    fn is_type_node(kind: &str) -> bool {
        matches!(
            kind,
            "type_identifier"
                | "identifier"
                | "attribute"
                | "member_expression"
                | "qualified_identifier"
                | "scoped_type_identifier"
                | "namespace_identifier"
                | "generic_type"
                | "template_type"
        )
    }
    fn collect(node: tree_sitter::Node, depth: u8, text: &str, out: &mut Vec<String>) {
        // The access keywords of a C++ clause and the punctuation carry no base.
        if node.kind() == "access_specifier" {
            return;
        }
        if is_type_node(node.kind()) {
            if let Some(name) = spelling(node, text) {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            return;
        }
        if depth == 0 {
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect(child, depth - 1, text, out);
        }
    }
    let Some(decl) = decl else {
        return Vec::new();
    };
    let clauses: &[&str] = match lang {
        Lang::Cpp => &["base_class_clause"],
        Lang::Java => &["superclass", "super_interfaces", "extends_interfaces"],
        Lang::CSharp => &["base_list"],
        Lang::Python => &["argument_list"],
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => &["class_heritage"],
        Lang::Rust => &["trait_bounds"],
        Lang::Go | Lang::C => &[],
    };
    if clauses.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if clauses.contains(&child.kind()) {
            collect(child, 3, text, &mut out);
        }
    }
    out
}

fn exported_of(lang: Lang, decl: Option<tree_sitter::Node>, name: &str, text: &str) -> bool {
    let Some(decl) = decl else {
        return true;
    };
    match lang {
        // `pub` is the declaration's first child when present (the grammar gives it no
        // field name).
        Lang::Rust => decl
            .child(0)
            .is_some_and(|first| first.kind() == "visibility_modifier"),
        Lang::Go => name.chars().next().is_some_and(char::is_uppercase),
        Lang::Python => !name.starts_with('_'),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
            let parent = decl.parent();
            parent.is_some_and(|p| p.kind() == "export_statement")
                || parent
                    .and_then(|p| p.parent())
                    .is_some_and(|p| p.kind() == "export_statement")
        }
        Lang::Java | Lang::CSharp => decl.child(0).is_some_and(|first| {
            first.kind() == "modifiers" && text[first.byte_range()].contains("public")
        }),
        Lang::C | Lang::Cpp => !text[decl.byte_range()].trim_start().starts_with("static"),
    }
}

/// The receiver of a call, read off the callee's parent expression: `self.svc.load()` and
/// `client.send(m)` and `fmt.Println(x)` all yield the object spelling nearest the callee
/// (its last identifier — `self.ctx.load()` reports `ctx`).
fn call_receiver(lang: Lang, name_node: tree_sitter::Node, text: &str) -> Option<String> {
    let parent = name_node.parent()?;
    let object_field = match (lang, parent.kind()) {
        (Lang::Rust, "field_expression") => "value",
        (Lang::Rust, "scoped_identifier") => "path",
        (Lang::Cpp, "field_expression") => "argument",
        (_, "attribute") => "object",                    // Python
        (_, "selector_expression") => "operand",         // Go
        (_, "member_expression") => "object",            // JavaScript / TypeScript
        (_, "method_invocation") => "object",            // Java
        (_, "member_access_expression") => "expression", // C#
        _ => return None,
    };
    parent
        .child_by_field_name(object_field)
        .map(|object| text_last_segment(&text[object.byte_range()]))
        .filter(|receiver| !receiver.is_empty())
}

/// Count the decision points and the deepest control nesting of a declaration's body: the
/// cyclomatic ingredients of the Complexity report.
fn complexity_of(lang: Lang, decl: tree_sitter::Node, text: &str) -> (u32, u32) {
    let mut decisions = 0u32;
    let mut max_nesting = 0u32;
    let mut cursor = decl.walk();
    let mut depth = 0u32;
    loop {
        let node = cursor.node();
        let kind = node.kind();
        if is_control(lang, kind) {
            decisions += 1;
            depth += 1;
            max_nesting = max_nesting.max(depth);
        } else if is_decision(lang, kind) {
            decisions += 1;
        } else if matches!(
            kind,
            "binary_expression"
                | "boolean_operator"
                | "conditional_expression"
                | "ternary_expression"
                | "conditional_expression_statement"
        ) {
            // A short-circuiting or conditional operator adds a path; the plain arithmetic
            // ones do not.
            let operator = node
                .child_by_field_name("operator")
                .map(|op| &text[op.byte_range()])
                .unwrap_or("");
            if matches!(operator, "&&" | "||" | "and" | "or" | "??" | "?")
                || kind == "conditional_expression"
                || kind == "ternary_expression"
            {
                decisions += 1;
            }
        }
        // Do not descend into nested declarations: a method's complexity is its own. The
        // root declaration itself is always entered (it is the walk's starting point, not
        // a nested one).
        let descend = node.id() == decl.id() || !is_nested_decl(lang, kind);
        if descend && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return (decisions + 1, max_nesting);
            }
            if is_control(lang, cursor.node().kind()) {
                depth = depth.saturating_sub(1);
            }
        }
    }
}

fn is_control(lang: Lang, kind: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            kind,
            "if_expression"
                | "while_expression"
                | "while_let_expression"
                | "for_expression"
                | "loop_expression"
                | "infinite_loop_expression"
        ),
        Lang::Python => matches!(
            kind,
            "if_statement"
                | "while_statement"
                | "for_statement"
                | "try_statement"
                | "match_statement"
        ),
        Lang::Go => matches!(
            kind,
            "if_statement"
                | "for_statement"
                | "expression_switch_statement"
                | "type_switch_statement"
                | "select_statement"
        ),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => matches!(
            kind,
            "if_statement"
                | "for_statement"
                | "for_in_statement"
                | "while_statement"
                | "do_statement"
                | "switch_statement"
                | "try_statement"
        ),
        Lang::Java => matches!(
            kind,
            "if_statement"
                | "while_statement"
                | "do_statement"
                | "for_statement"
                | "enhanced_for_statement"
                | "switch_expression"
                | "switch_statement"
                | "try_statement"
        ),
        Lang::C => matches!(
            kind,
            "if_statement"
                | "while_statement"
                | "do_statement"
                | "for_statement"
                | "switch_statement"
        ),
        Lang::Cpp => matches!(
            kind,
            "if_statement"
                | "while_statement"
                | "do_statement"
                | "for_statement"
                | "for_range_loop"
                | "switch_statement"
                | "try_statement"
        ),
        Lang::CSharp => matches!(
            kind,
            "if_statement"
                | "while_statement"
                | "do_statement"
                | "for_statement"
                | "for_each_statement"
                | "switch_statement"
                | "switch_expression"
                | "try_statement"
        ),
    }
}

/// Decision points that are not themselves control structures.
fn is_decision(lang: Lang, kind: &str) -> bool {
    match lang {
        Lang::Rust => matches!(kind, "match_arm" | "catch_clause"),
        Lang::Python => matches!(
            kind,
            "elif_clause" | "except_clause" | "if_clause" | "case_clause"
        ),
        Lang::Go => matches!(
            kind,
            "expression_case" | "type_case" | "comm_clause" | "default_case"
        ),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
            matches!(kind, "case_clause" | "catch_clause")
        }
        Lang::Java => matches!(
            kind,
            "switch_block_statement_group" | "switch_rule" | "catch_clause"
        ),
        Lang::C => matches!(kind, "case" | "case_clause" | "labeled_statement"),
        Lang::Cpp => matches!(kind, "case_clause" | "catch_clause"),
        Lang::CSharp => matches!(
            kind,
            "switch_section" | "switch_expression_arm" | "catch_clause" | "when_clause"
        ),
    }
}

fn is_nested_decl(lang: Lang, kind: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            kind,
            "function_item"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "mod_item"
                | "type_item"
                | "macro_definition"
        ),
        Lang::Python => matches!(kind, "function_definition" | "class_definition"),
        Lang::Go => matches!(
            kind,
            "function_declaration" | "method_declaration" | "type_declaration"
        ),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => matches!(
            kind,
            "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "abstract_class_declaration"
                | "method_definition"
                | "lexical_declaration"
                | "class_expression"
        ),
        Lang::Java => matches!(
            kind,
            "method_declaration"
                | "constructor_declaration"
                | "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
        ),
        Lang::C => matches!(
            kind,
            "function_definition" | "struct_specifier" | "enum_specifier" | "type_definition"
        ),
        Lang::Cpp => matches!(
            kind,
            "function_definition"
                | "struct_specifier"
                | "class_specifier"
                | "enum_specifier"
                | "type_definition"
        ),
        Lang::CSharp => matches!(
            kind,
            "method_declaration"
                | "constructor_declaration"
                | "class_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "namespace_declaration"
        ),
    }
}

fn import_of(lang: Lang, node: tree_sitter::Node, text: &str) -> String {
    let raw = &text[node.byte_range()];
    match lang {
        Lang::Rust => raw
            .trim_start_matches("use ")
            .trim_end_matches(';')
            .split('{')
            .next()
            .unwrap_or(raw)
            .trim()
            .to_owned(),
        Lang::Go => unquote(raw),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx | Lang::C | Lang::Cpp => unquote(raw),
        Lang::CSharp => raw
            .trim_start_matches("using ")
            .trim_end_matches(';')
            .trim()
            .to_owned(),
        _ => raw.trim().to_owned(),
    }
}

fn unquote(text: &str) -> String {
    text.trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parameter without an enclosing function is a TYPE position's name — a
    /// prototype's, a function-pointer typedef's, a callback parameter's inner list —
    /// and defines nothing anywhere: it owns no scope and no index entry. Before this,
    /// such rows rode the global index (stored as kind "function", the KINDS table's
    /// fallback) and the hover's fallback showed one as ANOTHER function's parameter
    /// whenever the hovered local's declaration form escaped the query (2026-11-19,
    /// the owner's report: the hover's local-variable answer showed another function's
    /// parameter).
    #[test]
    fn type_position_parameters_own_no_scope_and_no_index() {
        let text = "typedef int (*handler_t)(void *ctx, int code);\nint compute(int total, int n);\nstatic int run(int (*cb)(void *ctx), int code) {\n    int r = cb(0, code);\n    return r;\n}\n";
        let file = parse_file(text, "c");
        // The global index holds only the real declarations (the function-pointer typedef
        // and the function) — no parameter rows.
        assert_eq!(kinds(&file), vec![("type", "handler_t"), ("function", "run")]);
        // The scope locals: `cb` (the host's function-pointer parameter, host scope) and
        // `code` of the function — never `ctx` (the callback's own signature) and never
        // the typedef's or prototype's names.
        let locals: Vec<(&str, (usize, usize))> = file
            .locals
            .iter()
            .map(|s| (s.name.as_str(), s.scope.unwrap()))
            .collect();
        assert!(
            locals.contains(&("cb", (2, 5))),
            "{locals:?} — cb is run's own parameter"
        );
        assert!(locals.contains(&("code", (2, 5))), "{locals:?}");
        assert!(
            !file
                .locals
                .iter()
                .any(|s| s.name == "ctx" || s.name == "total" || s.name == "n"),
            "{:?} — type-position parameter names own no scope",
            locals
        );
        // A hover of `cb` inside run resolves to run's own parameter.
        let hits = scope_definitions(text, "c", 3, "cb");
        assert_eq!(
            (hits.len(), hits[0].kind, hits[0].line),
            (1, "parameter", 2)
        );
        // The prototype's `total` never answers inside run — the scope half finds none
        // and, with the index clean, the global fallback cannot show the parameter row.
        assert!(scope_definitions(text, "c", 3, "total").is_empty());
        // C++ mirrors: a class-declared method's parameters are type positions too, and
        // a callback reference parameter belongs to its host.
        let cpp = "class Ops {\n    int step(int n);\n};\nint Ops::step(int (*cb)(void *ctx)) {\n    return cb(0);\n}\n";
        let file = parse_file(cpp, "cpp");
        assert_eq!(kinds(&file), vec![("class", "Ops"), ("method", "step")]);
        let names: Vec<&str> = file.locals.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"cb"), "{names:?}");
        assert!(
            !names.contains(&"n") && !names.contains(&"ctx"),
            "{names:?}"
        );
    }

    fn kinds(file: &ParsedFile) -> Vec<(&str, &str)> {
        file.symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect()
    }

    #[test]
    fn rust_symbols_and_calls() {
        let text = r#"use std::sync::Arc;
pub struct Config { pub a: u32 }
impl Config {
    pub async fn reload(&self, n: u32) -> u32 { helper(n) + self.tune() + 1 }
    fn tune(&self) -> u32 { if n() > 1 && n() < 9 { 2 } else { 1 } }
}
pub type Alias = u32;
macro_rules! sq { ($e:expr) => { $e * $e } }
"#;
        let file = parse_file(text, "rs");
        assert_eq!(
            kinds(&file),
            vec![
                ("struct", "Config"),
                ("method", "reload"),
                ("method", "tune"),
                ("type", "Alias"),
                ("macro", "sq"),
            ]
        );
        let reload = &file.symbols[1];
        assert_eq!(
            (reload.line, reload.column),
            (3, 17),
            "4 spaces + `pub async fn `"
        );
        assert_eq!(reload.end_line, 3);
        assert_eq!(reload.container.as_deref(), Some("Config"));
        assert!(reload.exported);
        assert_eq!(reload.params, 2);
        let tune = &file.symbols[2];
        assert!(!tune.exported);
        // if + && → complexity 3; the if nests one level.
        assert_eq!(tune.complexity, 3);
        assert_eq!(tune.nesting, 1);

        let names: Vec<(&str, Option<&str>)> = file
            .calls
            .iter()
            .map(|c| (c.name.as_str(), c.receiver.as_deref()))
            .collect();
        assert!(names.contains(&("helper", None)), "{names:?}");
        assert!(names.contains(&("tune", Some("self"))), "{names:?}");
        assert_eq!(file.imports, vec!["std::sync::Arc"]);
    }

    #[test]
    fn rust_trait_default_methods_get_the_trait_as_container() {
        let file = parse_file("trait Runner { fn go(&self) {} }\n", "rs");
        assert_eq!(
            kinds(&file),
            vec![("interface", "Runner"), ("method", "go")]
        );
        assert_eq!(file.symbols[1].container.as_deref(), Some("Runner"));
    }

    #[test]
    fn python_async_def_and_class_methods() {
        let text = "import os\nfrom . import sibling\nfrom lib.helpers import tool\n\n\nclass Bot:\n    def __init__(self):\n        self.name = 'x'\n\n    async def run(self):\n        return helper()\n\n\ndef top(a, b=1):\n    return self.call()\n";
        let file = parse_file(text, "py");
        assert_eq!(
            kinds(&file),
            vec![
                ("class", "Bot"),
                ("method", "__init__"),
                ("method", "run"),
                ("function", "top")
            ]
        );
        let run = &file.symbols[2];
        assert_eq!(run.container.as_deref(), Some("Bot"));
        assert!(run.exported, "public by Python convention (no underscore)");
        let init = &file.symbols[1];
        assert!(!init.exported, "__init__ is underscore-private");
        assert_eq!(file.imports, vec!["os", ".", "lib.helpers"]);
        assert!(file.calls.iter().any(|c| c.name == "helper"));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "call" && c.receiver.as_deref() == Some("self")));
    }

    #[test]
    fn go_methods_receivers_and_type_kinds() {
        let text = "package main\n\nimport \"fmt\"\n\ntype Server struct{}\ntype Reader interface {\n\tRead() error\n}\n\nfunc (s *Server) Handle(n int) {}\nfunc main() { fmt.Println(1) }\n";
        let file = parse_file(text, "go");
        assert_eq!(
            kinds(&file),
            vec![
                ("struct", "Server"),
                ("interface", "Reader"),
                ("method", "Handle"),
                ("function", "main")
            ]
        );
        let handle = &file.symbols[2];
        assert_eq!(handle.container.as_deref(), Some("Server"));
        assert!(handle.exported, "an upper-case Go name is exported");
        assert!(!file.symbols[3].exported);
        assert_eq!(file.imports, vec!["fmt"]);
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "Println" && c.receiver.as_deref() == Some("fmt")));
    }

    #[test]
    fn typescript_symbols_calls_and_exports() {
        let text = "import { a } from './mod';\nexport const arrow = (x: number) => x + 1;\ninterface Props { n: number }\nenum Mode { A, B }\nexport default class Svc extends Base {\n  async load(): Promise<void> { this.tick(); other(); }\n  tick(): void {}\n}\n";
        let file = parse_file(text, "ts");
        assert_eq!(
            kinds(&file),
            vec![
                ("function", "arrow"),
                ("interface", "Props"),
                ("enum", "Mode"),
                ("class", "Svc"),
                ("method", "load"),
                ("method", "tick"),
            ]
        );
        assert!(file.symbols[0].exported, "export const arrow");
        let load = &file.symbols[4];
        assert_eq!(load.container.as_deref(), Some("Svc"));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "tick" && c.receiver.as_deref() == Some("this")));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "other" && c.receiver.is_none()));
        assert_eq!(file.imports, vec!["./mod"]);
    }

    #[test]
    fn class_declarations_carry_their_base_types() {
        // C++'s `: public Base` clause — the access keyword dropped, a qualified
        // template base reduced to its simple name, source order kept.
        let cpp = "class Base {};
class Derived : public Base {};
class Wide : protected ns::Templated<int>, Other {};
";
        let file = parse_file(cpp, "cpp");
        let find = |name: &str| file.symbols.iter().find(|s| s.name == name).unwrap();
        assert_eq!(find("Derived").bases, vec!["Base"]);
        assert_eq!(find("Wide").bases, vec!["Templated", "Other"]);
        assert!(find("Base").bases.is_empty());
        // Java's extends + implements.
        let java = "class Animal {}
class Dog extends Animal implements Pet {}
interface Pet {}
";
        let file = parse_file(java, "java");
        let dog = file.symbols.iter().find(|s| s.name == "Dog").unwrap();
        assert_eq!(dog.bases, vec!["Animal", "Pet"]);
        // Python's superclass list.
        let py = "class Base:
    pass
class Child(Base):
    pass
";
        let file = parse_file(py, "py");
        let child = file.symbols.iter().find(|s| s.name == "Child").unwrap();
        assert_eq!(child.bases, vec!["Base"]);
        // TypeScript's extends clause.
        let ts = "class Base {}
class Child extends Base {}
";
        let file = parse_file(ts, "ts");
        let child = file.symbols.iter().find(|s| s.name == "Child").unwrap();
        assert_eq!(child.bases, vec!["Base"]);
        // C#'s base list.
        let cs = "class Base {}
class Child : Base {}
";
        let file = parse_file(cs, "cs");
        let child = file.symbols.iter().find(|s| s.name == "Child").unwrap();
        assert_eq!(child.bases, vec!["Base"]);
        // A Rust trait's supertrait bounds.
        let rs = "trait Marker {}
trait Stream: Marker {
    fn read(&mut self);
}
";
        let file = parse_file(rs, "rs");
        let stream = file.symbols.iter().find(|s| s.name == "Stream").unwrap();
        assert_eq!(stream.bases, vec!["Marker"]);
     }

    #[test]
    fn tsx_parses_with_the_tsx_grammar_and_finds_components() {
        // Under the plain TypeScript grammar every JSX element is an ERROR node; the
        // declarations, the call inside render and the complexity must survive anyway.
        let text = "import React from 'react';\n\
                    export const Badge = (label: string) => <span>{label}</span>;\n\
                    export class Panel extends React.Component {\n\
                      render() { return <div>{this.label()}</div>; }\n\
                      label(): string { return 'p'; }\n\
                    }\n";
        let file = parse_file(text, "tsx");
        let names: Vec<(&str, &str)> = file
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("function", "Badge")), "{names:?}");
        assert!(names.contains(&("class", "Panel")), "{names:?}");
        assert!(names.contains(&("method", "render")), "{names:?}");
        assert!(names.contains(&("method", "label")), "{names:?}");
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "label" && c.receiver.as_deref() == Some("this")));
        let render = file.symbols.iter().find(|s| s.name == "render").unwrap();
        assert_eq!(render.container.as_deref(), Some("Panel"));
        assert_eq!(render.complexity, 1);
        assert_eq!(file.imports, vec!["react"]);
    }

    #[test]
    fn javascript_arrow_require_and_member_calls() {
        let text = "const util = require('./util');\nconst handler = function (e) { bus.emit(e); };\nfunction go() { plain(); obj.run(); new Thing(); }\n";
        let file = parse_file(text, "js");
        let names: Vec<(&str, &str)> = file
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("function", "handler")), "{names:?}");
        assert!(names.contains(&("function", "go")), "{names:?}");
        assert_eq!(file.imports, vec!["./util"]);
        let calls: Vec<&CallSite> = file.calls.iter().filter(|c| c.name != "require").collect();
        let names: Vec<(&str, Option<&str>)> = calls
            .iter()
            .map(|c| (c.name.as_str(), c.receiver.as_deref()))
            .collect();
        assert!(names.contains(&("emit", Some("bus"))), "{names:?}");
        assert!(names.contains(&("run", Some("obj"))), "{names:?}");
        assert!(
            names.contains(&("Thing", None)),
            "{names:?} (the new-expression call)"
        );
    }

    #[test]
    fn java_classes_methods_and_constructors() {
        let text = "import com.x.Y;\npublic class S implements Runnable {\n  private int n;\n  public S() { this(1); }\n  public void run(Task t) { t.go(); make(); Y.z(); }\n}\n";
        let file = parse_file(text, "java");
        assert_eq!(
            kinds(&file),
            vec![("class", "S"), ("method", "S"), ("method", "run")]
        );
        assert_eq!(file.symbols[1].container.as_deref(), Some("S"));
        assert!(file.symbols[2].exported);
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "go" && c.receiver.as_deref() == Some("t")));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "z" && c.receiver.as_deref() == Some("Y")));
        assert_eq!(file.imports, vec!["com.x.Y"]);
    }

    #[test]
    fn c_functions_typedefs_and_includes() {
        let text = "#include \"local.h\"\ntypedef struct Point { int x; } Point;\nstatic int helper(void) { return 1; }\nint compute(Point *p) { return helper() + p->x; }\n";
        let file = parse_file(text, "c");
        assert_eq!(
            kinds(&file),
            vec![
                ("struct", "Point"),
                ("field", "x"),
                ("type", "Point"),
                ("function", "helper"),
                ("function", "compute")
            ]
        );
        assert_eq!(file.symbols[1].container.as_deref(), Some("Point"));
        assert!(!file.symbols[3].exported, "static functions are file-local");
        assert!(file.symbols[4].exported);
        assert_eq!(file.imports, vec!["local.h"]);
        assert!(file.calls.iter().any(|c| c.name == "helper"));
    }

    #[test]
    fn c_macros_index_object_function_and_multiline_defines() {
        // A define's declaration spans its whole directive: a `\`-continued function-like
        // macro ends on its last continuation line, so a hover can slice the value off.
        let text = "#define MAX_SIZE 100\n#define CLAMP(x) ((x) < 0 ? 0 : (x))\n#define MULTI(a) \\\n    step(a); \\\n    step(a + 1)\n#define FEATURE\nstatic int helper(void) { return MAX_SIZE; }\n";
        let file = parse_file(text, "c");
        assert_eq!(
            kinds(&file),
            vec![
                ("macro", "MAX_SIZE"),
                ("macro", "CLAMP"),
                ("macro", "MULTI"),
                ("macro", "FEATURE"),
                ("function", "helper")
            ]
        );
        let max_size = &file.symbols[0];
        assert_eq!((max_size.line, max_size.end_line), (0, 0));
        assert_eq!(max_size.signature, "#define MAX_SIZE 100");
        assert!(max_size.exported, "a #define is not static");
        let multi = &file.symbols[2];
        assert_eq!(
            (multi.line, multi.end_line),
            (2, 4),
            "the continuations ride along"
        );
        let feature = &file.symbols[3];
        assert_eq!(
            feature.signature, "#define FEATURE",
            "a bare define has no value"
        );
    }

    #[test]
    fn cpp_macros_index_too() {
        let text = "#define GROW(n) ((n) * 2)\nclass Widget { void go(); };\nvoid Widget::go() { srv.call(); helper(); }\n";
        let file = parse_file(text, "cpp");
        assert_eq!(
            kinds(&file),
            vec![("macro", "GROW"), ("class", "Widget"), ("method", "go")]
        );
    }

    #[test]
    fn cpp_out_of_line_methods_and_qualified_calls() {
        let text = "class Widget { void go(); };\nvoid Widget::go() { srv.call(); helper(); }\n";
        let file = parse_file(text, "cpp");
        assert_eq!(kinds(&file), vec![("class", "Widget"), ("method", "go")]);
        let go = &file.symbols[1];
        assert_eq!(go.container.as_deref(), Some("Widget"));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "call" && c.receiver.as_deref() == Some("srv")));
        assert!(file.calls.iter().any(|c| c.name == "helper"));
    }

    #[test]
    fn csharp_namespaces_classes_and_invocations() {
        let text = "using System.IO;\nnamespace N {\n  class S {\n    public int Run() { helper(); client.Send(m); return 1; }\n  }\n}\n";
        let file = parse_file(text, "cs");
        assert_eq!(
            kinds(&file),
            vec![("module", "N"), ("class", "S"), ("method", "Run")]
        );
        assert_eq!(file.symbols[2].container.as_deref(), Some("S"));
        assert!(file
            .calls
            .iter()
            .any(|c| c.name == "Send" && c.receiver.as_deref() == Some("client")));
        assert_eq!(file.imports, vec!["System.IO"]);
    }

    #[test]
    fn complexity_counts_decisions_and_nesting() {
        let rust = parse_file("fn deep(a: u32) -> u32 {\n    if a > 0 {\n        if a > 1 {\n            for _ in 0..a { b(); }\n        }\n    }\n    match a { 1 => 1, _ => 0 }\n}\n", "rs");
        let deep = &rust.symbols[0];
        assert_eq!(deep.complexity, 6, "1 + if + if + for + two match arms");
        assert_eq!(deep.nesting, 3);

        let py = parse_file(
            "def f(x):\n    if x and x > 1:\n        return 1\n    return 0\n",
            "py",
        );
        assert_eq!(py.symbols[0].complexity, 3, "1 + if + and");
    }

    #[test]
    fn the_outline_fallback_serves_unparsed_languages() {
        // "rb" is not a grammar language: the outline scan serves nothing for it either, but
        // the fallback path itself is what this exercises (a disabled grammar feature hits
        // the same branch with a language the outline knows).
        let file = parse_file("def unseen\n", "rb");
        assert!(file.symbols.is_empty());
        assert!(file.calls.is_empty());
    }

    #[test]
    fn c_struct_bodies_and_variables() {
        // The body is what separates a struct definition from a use: `struct Point origin;`
        // declares a variable of the type and must not also index as a second "struct Point"
        // — the bodyless use entry carries no end line, so a hover ranking it first showed a
        // declaration line where the whole struct body belongs. File-scope variables —
        // plain, pointer, array — index as globals; the locals inside a function body ride
        // `locals` with the enclosing function's range instead (2026-11-18: a local's
        // definition resolves within its scope, and the index keeps only globals).
        let text = "struct Point {\n    int x;\n    int y;\n};\n\ntypedef struct {\n    int w;\n    int h;\n} Size;\n\ntypedef struct tagRect {\n    int l;\n    int r;\n} Rect;\n\nint total(int a, int b) { return a + b; }\n\nint counter = 5;\nstatic char *name = NULL;\nint arr[10];\nstruct Point origin;\n\nvoid step(void) {\n    int total = 0;\n    total = total + 1;\n    static int calls = 0;\n}\n";
        let file = parse_file(text, "c");
        assert_eq!(
            kinds(&file),
            vec![
                ("struct", "Point"),
                ("field", "x"),
                ("field", "y"),
                ("field", "w"),
                ("field", "h"),
                ("type", "Size"),
                ("struct", "tagRect"),
                ("field", "l"),
                ("field", "r"),
                ("type", "Rect"),
                ("function", "total"),
                ("variable", "counter"),
                ("variable", "name"),
                ("variable", "arr"),
                ("variable", "origin"),
                ("function", "step"),
            ]
        );
        let point = file.symbols.iter().find(|s| s.kind == "struct" && s.name == "Point").unwrap();
        assert_eq!(
            point.end_line, 3,
            "the body rides along — a hover slices it whole"
        );
        let size = file.symbols.iter().find(|s| s.kind == "type" && s.name == "Size").unwrap();
        assert_eq!(
            (size.line, size.end_line),
            (5, 8),
            "the anonymous typedef's type spans to its name"
        );
        let rect = file.symbols.iter().find(|s| s.kind == "struct" && s.name == "tagRect").unwrap();
        assert_eq!((rect.line, rect.end_line), (10, 13));
        for variable in file.symbols.iter().filter(|s| s.kind == "variable") {
            assert_eq!(
                variable.end_line, variable.line,
                "a declaration is its own line"
            );
            assert_eq!(variable.scope, None, "file-scope variables are global");
        }
        // The scope locals: the parameters of the global `total` function and the locals
        // inside step — each with its enclosing function's range. `total` the local is
        // distinct from `total` the global function above.
        let locals: Vec<(&str, (usize, usize))> = file
            .locals
            .iter()
            .map(|s| (s.name.as_str(), s.scope.unwrap()))
            .collect();
        assert_eq!(
            locals,
            vec![
                ("a", (15, 15)),
                ("b", (15, 15)),
                ("total", (22, 26)),
                ("calls", (22, 26))
            ]
        );
    }

    /// The scope-aware answers the hover and Go-to-Definition ask per file: a use inside
    /// a function resolves to that function's parameters and locals, a use outside every
    /// scope answers empty (the caller falls back to the global index).
    #[test]
    fn scope_definitions_answer_the_enclosing_function_only() {
        let text = "int total(int a, int b) { return a + b; }\nint use = total(1, 2);\nvoid step(int first) {\n    int total = 0;\n    total = total + first;\n    if (total > 0) { helper(total); }\n}\n";
        // Inside step, `total` is the local (line 4's use), never the global function.
        let hits = scope_definitions(text, "c", 4, "total");
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].kind, hits[0].line), ("variable", 3));
        // The parameter `first` is found from its use, with the whole function as reach.
        let first = scope_definitions(text, "c", 4, "first");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].kind, "parameter");
        assert_eq!(first[0].scope, Some((2, 6)));
        // The parameter's own declaration line answers too.
        assert_eq!(scope_definitions(text, "c", 2, "first").len(), 1);
        // Inside `total`'s one-line body its parameters answer; a name the scope does
        // not declare answers empty.
        assert_eq!(scope_definitions(text, "c", 0, "a").len(), 1);
        assert_eq!(scope_definitions(text, "c", 0, "helper").len(), 0);
        // A file-scope site resolves nothing locally — `total(` there is the global
        // function the index holds, and `a` reaches nowhere.
        assert!(scope_definitions(text, "c", 1, "total").is_empty());
        assert!(scope_definitions(text, "c", 1, "a").is_empty());
        // The if-block's use is still the local's scope.
        assert_eq!(scope_definitions(text, "c", 5, "total").len(), 1);
    }

    #[test]
    fn parameters_index_as_scope_locals_in_every_grammar() {
        // Rust: plain and `mut` parameters, closure parameters, `let` locals.
        let rust = parse_file(
            "fn go(mut n: u32) { let m = n; let mut k = m; }\nfn bind() { |x| x }\n",
            "rs",
        );
        let names: Vec<(&str, &str)> = rust
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("parameter", "n")), "{names:?}");
        assert!(names.contains(&("variable", "m")), "{names:?}");
        assert!(names.contains(&("variable", "k")), "{names:?}");
        assert!(
            names.contains(&("parameter", "x")),
            "{names:?} (closure parameter)"
        );

        // Python: parameters and assignment/for targets; `self.x = …` is no declaration.
        let py = parse_file(
            "def run(a, b=1):\n    total = 0\n    for item in seq:\n        pass\n",
            "py",
        );
        let names: Vec<&str> = py.locals.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"a") && names.contains(&"b"), "{names:?}");
        assert!(names.contains(&"total"), "{names:?}");
        assert!(names.contains(&"item"), "{names:?}");

        // Go: parameters, `:=` and `var` declarations.
        let go = parse_file("func f(n int) {\n    m := n\n    var k int = m\n}\n", "go");
        let names: Vec<(&str, &str)> = go
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("parameter", "n")), "{names:?}");
        assert!(names.contains(&("variable", "m")), "{names:?}");
        assert!(names.contains(&("variable", "k")), "{names:?}");

        // TypeScript: required/optional parameters and let/const locals.
        let ts = parse_file(
            "function f(x: number, y?: string) {\n  const a = x;\n  let b = a;\n}\n",
            "ts",
        );
        let names: Vec<(&str, &str)> = ts
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(
            names.contains(&("parameter", "x")) && names.contains(&("parameter", "y")),
            "{names:?}"
        );
        assert!(
            names.contains(&("variable", "a")) && names.contains(&("variable", "b")),
            "{names:?}"
        );

        // JavaScript: plain and defaulted parameters, `var` locals.
        let js = parse_file("function f(x, y = 1) {\n  var z = x;\n}\n", "js");
        let names: Vec<(&str, &str)> = js
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(
            names.contains(&("parameter", "x")) && names.contains(&("parameter", "y")),
            "{names:?}"
        );
        assert!(names.contains(&("variable", "z")), "{names:?}");

        // Java and C#: formal parameters and local declarations.
        let java = parse_file(
            "class S {\n  void run(Task t) {\n    int n = 1;\n  }\n}\n",
            "java",
        );
        let names: Vec<(&str, &str)> = java
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("parameter", "t")), "{names:?}");
        assert!(names.contains(&("variable", "n")), "{names:?}");
        let cs = parse_file(
            "class S {\n  void Run(int t) {\n    int n = 1;\n  }\n}\n",
            "cs",
        );
        let names: Vec<(&str, &str)> = cs
            .locals
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("parameter", "t")), "{names:?}");
        assert!(names.contains(&("variable", "n")), "{names:?}");

        // C++: by-value, pointer and reference parameters.
        let cpp = parse_file(
            "void f(int n, char *p, const std::string &s) { int local = n; }\n",
            "cpp",
        );
        let names: Vec<&str> = cpp.locals.iter().map(|s| s.name.as_str()).collect();
        for want in ["n", "p", "s", "local"] {
            assert!(names.contains(&want), "{names:?}");
        }
    }

    #[test]
    fn globals_stay_global_and_js_function_shorthand_is_not_doubled() {
        // File-scope assignments and declarations ride `symbols` (globals); a JS/TS
        // function-valued declarator is the function only — its plain-variable twin is
        // dropped, while a plain const (`util`) is the global variable it is.
        let py = parse_file("RATE = 5\n\ndef f():\n    local = RATE\n", "py");
        assert_eq!(kinds(&py), vec![("variable", "RATE"), ("function", "f")]);
        assert_eq!(
            py.locals
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["local"]
        );

        let js = parse_file("const util = require('./util');\nconst handler = function (e) { return e; };\nconst arrow = () => 1;\nlet plain = 2;\n", "js");
        let names: Vec<(&str, &str)> = js
            .symbols
            .iter()
            .map(|s| (s.kind, s.name.as_str()))
            .collect();
        assert!(names.contains(&("variable", "util")), "{names:?}");
        assert!(names.contains(&("variable", "plain")), "{names:?}");
        assert_eq!(
            names.iter().filter(|(_, name)| *name == "handler").count(),
            1,
            "{names:?} — the function, once"
        );
        assert_eq!(
            names.iter().filter(|(_, name)| *name == "arrow").count(),
            1,
            "{names:?} — the arrow function, once"
        );
        // The only local is the anonymous function's own parameter `e` — the
        // function-valued declarators themselves never appear twice.
        let locals: Vec<&str> = js.locals.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(locals, vec!["e"]);
    }
}
